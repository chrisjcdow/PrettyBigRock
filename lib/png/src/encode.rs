// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Writing a PNG: 8-bit RGB or RGBA, not interlaced.
//!
//! Each row of pixels is first *filtered* (the decoder's file explains what a filter is): there
//! are five ways to do it, and the best differs row by row. The usual rule, which the PNG
//! standard recommends, is used here: try all five, and keep the one whose output bytes, read as
//! small positive and negative numbers, add up (ignoring sign) to the least, since a row of
//! small numbers squeezes well.

use crate::decode::paeth;
use crate::{Picture, SIGNATURE};
use alloc::vec::Vec;
use pbr_deflate::Level;

/// Which pixel format to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colour {
    /// Red, green and blue; the pictures's alpha is dropped. 3 bytes a pixel.
    Rgb,
    /// Red, green, blue and alpha. 4 bytes a pixel.
    Rgba,
}

/// The most data put in one `IDAT` chunk.
const IDAT_SIZE: usize = 1 << 20;

/// Appends a chunk: its length, type, bytes and CRC-32.
fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out.extend_from_slice(&pbr_crc::update(pbr_crc::crc32(kind), body).to_be_bytes());
}

/// How good a filtered row is: the sum of its bytes' sizes taken as signed numbers. Less is
/// better.
fn cost(row: &[u8]) -> u64 {
    row.iter().map(|&b| u64::from((b as i8).unsigned_abs())).sum()
}

/// Writes `picture` as a PNG of the given format, compressed at `level`.
pub fn encode(picture: &Picture, colour: Colour, level: Level) -> Vec<u8> {
    let (width, height) = (picture.width() as usize, picture.height() as usize);
    let bpp = match colour {
        Colour::Rgb => 3,
        Colour::Rgba => 4,
    };
    let stride = width * bpp;

    // The filtered data: each row is its filter byte and its bytes.
    let mut data = Vec::with_capacity((stride + 1) * height);
    let mut current = alloc::vec![0u8; stride];
    let mut prior = alloc::vec![0u8; stride];
    let mut tries: [Vec<u8>; 5] = core::array::from_fn(|_| alloc::vec![0u8; stride]);
    for line in picture.pixels().chunks_exact(width) {
        for (bytes, &p) in current.chunks_exact_mut(bpp).zip(line) {
            bytes[0] = (p >> 16) as u8;
            bytes[1] = (p >> 8) as u8;
            bytes[2] = p as u8;
            if bpp == 4 {
                bytes[3] = (p >> 24) as u8;
            }
        }
        for i in 0..stride {
            let left = if i >= bpp { current[i - bpp] } else { 0 };
            let up_left = if i >= bpp { prior[i - bpp] } else { 0 };
            let (x, up) = (current[i], prior[i]);
            tries[0][i] = x;
            tries[1][i] = x.wrapping_sub(left);
            tries[2][i] = x.wrapping_sub(up);
            tries[3][i] = x.wrapping_sub(((u16::from(left) + u16::from(up)) / 2) as u8);
            tries[4][i] = x.wrapping_sub(paeth(left, up, up_left));
        }
        let best = (0..5).min_by_key(|&f| cost(&tries[f])).unwrap_or(0);
        data.push(best as u8);
        data.extend_from_slice(&tries[best]);
        core::mem::swap(&mut current, &mut prior);
    }

    let squeezed = pbr_deflate::zlib_compress(&data, level);
    let mut out = Vec::with_capacity(squeezed.len() + 64);
    out.extend_from_slice(&SIGNATURE);
    let mut header = [0u8; 13];
    header[..4].copy_from_slice(&picture.width().to_be_bytes());
    header[4..8].copy_from_slice(&picture.height().to_be_bytes());
    // 8 bits a sample; colour type 2 is RGB and 6 is RGBA; deflate, filter method 0, no interlace.
    header[8] = 8;
    header[9] = if colour == Colour::Rgb { 2 } else { 6 };
    chunk(&mut out, b"IHDR", &header);
    for piece in squeezed.chunks(IDAT_SIZE) {
        chunk(&mut out, b"IDAT", piece);
    }
    chunk(&mut out, b"IEND", &[]);
    out
}

/// Writes `picture` as an RGB PNG (its alpha dropped) at the default level.
pub fn encode_rgb(picture: &Picture) -> Vec<u8> {
    encode(picture, Colour::Rgb, Level::Default)
}

/// Writes `picture` as an RGBA PNG at the default level.
pub fn encode_rgba(picture: &Picture) -> Vec<u8> {
    encode(picture, Colour::Rgba, Level::Default)
}
