// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Deflate compression and decompression, with the zlib and gzip wrappers (RFC 1950, 1951 and
//! 1952; docs/design/0040-pictures-screenshots-wallpapers.md, section 1).
//!
//! *Compression* makes data smaller by writing what repeats more briefly, without losing
//! anything: the data comes back exactly. Deflate does it in two steps. First it looks for
//! stretches that appeared earlier in the data and writes "the same as 300 bytes ago, 12
//! long" instead (LZ77 matching). Then it writes everything that is left, the literal bytes
//! and those "copy" instructions, with *Huffman codes*, short bit patterns for common
//! symbols and long ones for rare. PNG pictures, gzip files and web pages all use it.
//!
//! - [`inflate`], [`zlib_decompress`] and [`gzip_decompress`] read. They are given the most
//!   output they may make, so a small hostile stream can't expand into all of memory.
//! - [`deflate`], [`zlib_compress`] and [`gzip_compress`] write, at a [`Level`]. What they
//!   write is valid for any input, and any deflate reader (zlib, gzip, a browser) can read it.
//!
//! **zlib** (RFC 1950) wraps a deflate stream in a 2-byte header and an Adler-32 checksum;
//! **gzip** (RFC 1952) in a longer header and a CRC-32 and the length. A *checksum* is a short
//! number worked out from the data and stored beside it, so damage is noticed instead of
//! trusted.
//!
//! The reader makes its whole output in memory, not in pieces as it is read (a streaming
//! reader can be added if something needs one). The writer works on the whole input at once.
//!
//! `#![no_std]` means this library uses only Rust's `core` and `alloc` libraries (not the
//! operating system's), so PrettyBigRock programs can use it; the tests use the standard
//! library.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

mod decode;
mod encode;
mod tables;
pub mod zip;

#[cfg(test)]
mod tests;

use alloc::vec::Vec;
use core::fmt;

pub use encode::{Level, deflate};

/// Why a stream can't be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InflateError {
    /// The data ends before the stream does.
    Truncated,
    /// A block says it is of the one type deflate doesn't have.
    BadBlockType,
    /// A stored block's length and its check copy don't agree.
    StoredLengthMismatch,
    /// A code table gives out more codes of some length than there are bit patterns.
    OversubscribedCode,
    /// A code table leaves some bit patterns unused (and isn't one of the allowed exceptions).
    IncompleteCode,
    /// The bits don't match any code in the table.
    BadCode,
    /// A code table has more entries than the format allows.
    TooManyCodes,
    /// The lengths of a dynamic block's codes are not well formed: a repeat with nothing to
    /// repeat, or one running past the end of the list.
    BadCodeLengths,
    /// A dynamic block's table has no end-of-block code, so the block could never end.
    NoEndOfBlock,
    /// A symbol that deflate reserves and never uses (length code 286 or 287, distance 30 or 31).
    BadSymbol,
    /// A match reaches back to before the start of the output.
    DistanceTooFar,
    /// The output would be longer than the maximum the caller gave.
    TooBig,
    /// There is no memory for the output.
    OutOfMemory,
    /// The zlib or gzip header is wrong: not that format, or a method this reader doesn't have.
    BadHeader,
    /// The zlib stream asks for a preset dictionary, which PNG and the web never use.
    PresetDictionary,
    /// The checksum (Adler-32 or CRC-32) doesn't match the data.
    BadChecksum,
    /// The gzip trailer's length doesn't match the data.
    BadSize,
    /// There are bytes after the end of the stream.
    TrailingData,
}

impl fmt::Display for InflateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            InflateError::Truncated => "the compressed data ends too soon",
            InflateError::BadBlockType => "a compressed block has an invalid type",
            InflateError::StoredLengthMismatch => "a stored block's length is damaged",
            InflateError::OversubscribedCode => "a code table has too many codes",
            InflateError::IncompleteCode => "a code table leaves bit patterns unused",
            InflateError::BadCode => "the compressed data holds a bit pattern that is no code",
            InflateError::TooManyCodes => "a code table is too long",
            InflateError::BadCodeLengths => "a code table's lengths are damaged",
            InflateError::NoEndOfBlock => "a code table has no end-of-block code",
            InflateError::BadSymbol => "the compressed data uses a reserved symbol",
            InflateError::DistanceTooFar => "a copy reaches back before the start",
            InflateError::TooBig => "the data expands to more than the allowed size",
            InflateError::OutOfMemory => "there is no memory for the data",
            InflateError::BadHeader => "the zlib or gzip header is wrong",
            InflateError::PresetDictionary => "the stream wants a preset dictionary",
            InflateError::BadChecksum => "the checksum doesn't match",
            InflateError::BadSize => "the length in the trailer doesn't match",
            InflateError::TrailingData => "there is data after the end of the stream",
        })
    }
}

/// The Adler-32 checksum of `data`, which ends every zlib stream.
///
/// Like a CRC it is a short number worked out from the data. It is two 16-bit sums side by
/// side: `a` is 1 plus every byte, and `b` is the sum of every value `a` has had; both are kept
/// below 65521, the largest prime under 65536. It is simpler and faster than a CRC.
pub fn adler32(data: &[u8]) -> u32 {
    adler32_update(1, data)
}

/// Continues an Adler-32 over more data: `adler32_update(adler32(a), b)` is the Adler-32 of `a`
/// followed by `b`. Start from 1.
pub fn adler32_update(adler: u32, data: &[u8]) -> u32 {
    const PRIME: u32 = 65_521;
    let (mut a, mut b) = (adler & 0xFFFF, adler >> 16);
    // The `%` is only needed now and then: 5552 bytes is the most that can be added before `b`
    // could pass what a `u32` holds, so pieces of that size keep the sums exact while doing the
    // slow division rarely.
    for piece in data.chunks(5552) {
        for &byte in piece {
            a += u32::from(byte);
            b += a;
        }
        a %= PRIME;
        b %= PRIME;
    }
    b << 16 | a
}

/// How much output to set aside before reading `data`: four times the input, at most 16 MiB.
fn guess(data: &[u8], max_output: usize) -> usize {
    max_output.min(data.len().saturating_mul(4)).min(1 << 24)
}

/// Reads a raw deflate stream (RFC 1951), which must be all of `data`, and gives what it
/// holds. At most `max_output` bytes are made: a stream that would make more is `TooBig`.
pub fn inflate(data: &[u8], max_output: usize) -> Result<Vec<u8>, InflateError> {
    let (out, used) = decode::inflate_prefix(data, max_output, guess(data, max_output))?;
    if used != data.len() {
        return Err(InflateError::TrailingData);
    }
    Ok(out)
}

/// Reads a zlib stream (RFC 1950) at the start of `data`: gives what it holds and how many
/// bytes of `data` it took. Bytes after the stream are left alone, which is what PNG wants.
pub fn zlib_decompress_prefix(
    data: &[u8],
    max_output: usize,
) -> Result<(Vec<u8>, usize), InflateError> {
    zlib_prefix(data, max_output, guess(data, max_output))
}

fn zlib_prefix(
    data: &[u8],
    max_output: usize,
    hint: usize,
) -> Result<(Vec<u8>, usize), InflateError> {
    let (&cmf, &flg) = match data {
        [a, b, ..] => (a, b),
        _ => return Err(InflateError::Truncated),
    };
    // CMF's low nibble 8 is "deflate", its high nibble the window size (at most 7, 32 KiB).
    // The two header bytes read as one number must divide by 31, to catch a damaged header.
    if cmf & 0x0F != 8 || cmf >> 4 > 7 || (u32::from(cmf) << 8 | u32::from(flg)) % 31 != 0 {
        return Err(InflateError::BadHeader);
    }
    if flg & 0x20 != 0 {
        return Err(InflateError::PresetDictionary);
    }
    let body = &data[2..];
    let (out, used) = decode::inflate_prefix(body, max_output, hint)?;
    let end = 2 + used;
    let trailer: [u8; 4] =
        data.get(end..end + 4).and_then(|t| t.try_into().ok()).ok_or(InflateError::Truncated)?;
    if u32::from_be_bytes(trailer) != adler32(&out) {
        return Err(InflateError::BadChecksum);
    }
    Ok((out, end + 4))
}

/// Reads a zlib stream at the start of `data` that must make exactly `size` bytes (PNG knows
/// how big its pixel data is). The memory is set aside at once, so it is `size` and no more
/// even for a moment; bytes after the stream are left alone. Too much output is `TooBig`, too
/// little `BadSize`.
pub fn zlib_decompress_known_size(data: &[u8], size: usize) -> Result<Vec<u8>, InflateError> {
    let out = zlib_prefix(data, size, size)?.0;
    if out.len() != size {
        return Err(InflateError::BadSize);
    }
    Ok(out)
}

/// Reads a zlib stream that is all of `data`.
pub fn zlib_decompress(data: &[u8], max_output: usize) -> Result<Vec<u8>, InflateError> {
    let (out, used) = zlib_decompress_prefix(data, max_output)?;
    if used != data.len() {
        return Err(InflateError::TrailingData);
    }
    Ok(out)
}

/// Reads a gzip file (RFC 1952) that is all of `data` (one member). Its CRC-32 and its
/// recorded length (modulo 2^32, as the format has it) are both checked.
pub fn gzip_decompress(data: &[u8], max_output: usize) -> Result<Vec<u8>, InflateError> {
    // The fixed part: 1F 8B, method 8 (deflate), flags, time, extra flags, operating system.
    if data.len() < 10 || data[0] != 0x1F || data[1] != 0x8B || data[2] != 8 {
        return Err(InflateError::BadHeader);
    }
    let flags = data[3];
    // Flag bits: 1 text, 2 header CRC, 4 extra field, 8 name, 16 comment; the rest are reserved.
    if flags & 0xE0 != 0 {
        return Err(InflateError::BadHeader);
    }
    let mut at = 10usize;
    if flags & 4 != 0 {
        let len = data.get(at..at + 2).ok_or(InflateError::Truncated)?;
        at += 2 + usize::from(u16::from_le_bytes([len[0], len[1]]));
    }
    for flag in [8, 16] {
        if flags & flag != 0 {
            // A name or comment is text ending with a zero byte.
            let rest = data.get(at..).ok_or(InflateError::Truncated)?;
            let end = rest.iter().position(|&b| b == 0).ok_or(InflateError::Truncated)?;
            at += end + 1;
        }
    }
    if flags & 2 != 0 {
        // The low 16 bits of the CRC-32 of everything in the header before this.
        let want = data.get(at..at + 2).ok_or(InflateError::Truncated)?;
        if u16::from_le_bytes([want[0], want[1]]) != pbr_crc::crc32(&data[..at]) as u16 {
            return Err(InflateError::BadChecksum);
        }
        at += 2;
    }
    let body = data.get(at..).ok_or(InflateError::Truncated)?;
    let (out, used) = decode::inflate_prefix(body, max_output, guess(body, max_output))?;
    let end = at + used;
    let trailer = data.get(end..end + 8).ok_or(InflateError::Truncated)?;
    let crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let size = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
    if crc != pbr_crc::crc32(&out) {
        return Err(InflateError::BadChecksum);
    }
    if size != out.len() as u32 {
        return Err(InflateError::BadSize);
    }
    if end + 8 != data.len() {
        return Err(InflateError::TrailingData);
    }
    Ok(out)
}

/// Compresses `data` into a zlib stream (RFC 1950) at `level`.
pub fn zlib_compress(data: &[u8], level: Level) -> Vec<u8> {
    // CMF 0x78: deflate with the full 32 KiB window. FLG's top two bits say how hard the
    // compressor tried (a hint only), and its low five make the pair divide by 31.
    let flg: u8 = match level {
        Level::Store | Level::Fast => 0x01,
        Level::Default => 0x9C,
        Level::Best => 0xDA,
    };
    let mut out = alloc::vec![0x78, flg];
    out.extend_from_slice(&deflate(data, level));
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// Compresses `data` into a gzip file (RFC 1952) at `level`, with no name or time recorded.
pub fn gzip_compress(data: &[u8], level: Level) -> Vec<u8> {
    let xfl = match level {
        Level::Best => 2,
        Level::Fast | Level::Store => 4,
        Level::Default => 0,
    };
    // 1F 8B, deflate, no flags, no time, extra flags, operating system 255 ("unknown").
    let mut out = alloc::vec![0x1F, 0x8B, 8, 0, 0, 0, 0, 0, xfl, 255];
    out.extend_from_slice(&deflate(data, level));
    out.extend_from_slice(&pbr_crc::crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}
