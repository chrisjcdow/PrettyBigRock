// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! TLS's encoding (RFC 8446, section 3): big-endian numbers, and lists written after their
//! length in 1, 2 or 3 bytes. [`Reader`] reads a message strictly (a length running past the
//! end, or bytes left over, is an error); [`put_u16`] and friends write one.

use alloc::vec::Vec;

/// A message that doesn't decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError;

/// Reads a TLS structure from a slice, front to back.
#[derive(Clone, Copy, Debug)]
pub struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    /// A reader over `data`.
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data }
    }

    /// Whether everything has been read.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Fails unless everything has been read.
    pub fn finish(&self) -> Result<(), DecodeError> {
        if self.data.is_empty() { Ok(()) } else { Err(DecodeError) }
    }

    /// The next `n` bytes.
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.data.len() < n {
            return Err(DecodeError);
        }
        let (head, rest) = self.data.split_at(n);
        self.data = rest;
        Ok(head)
    }

    /// A byte.
    pub fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.bytes(1)?[0])
    }

    /// A 16-bit number.
    pub fn u16(&mut self) -> Result<u16, DecodeError> {
        let b = self.bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    /// A 24-bit number.
    pub fn u24(&mut self) -> Result<usize, DecodeError> {
        let b = self.bytes(3)?;
        Ok((b[0] as usize) << 16 | (b[1] as usize) << 8 | b[2] as usize)
    }

    /// Bytes after a one-byte length.
    pub fn vec8(&mut self) -> Result<&'a [u8], DecodeError> {
        let n = self.u8()? as usize;
        self.bytes(n)
    }

    /// Bytes after a two-byte length.
    pub fn vec16(&mut self) -> Result<&'a [u8], DecodeError> {
        let n = self.u16()? as usize;
        self.bytes(n)
    }

    /// Bytes after a three-byte length.
    pub fn vec24(&mut self) -> Result<&'a [u8], DecodeError> {
        let n = self.u24()?;
        self.bytes(n)
    }
}

/// Appends a 16-bit number.
pub fn put_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

/// Appends a 24-bit number (which must fit).
pub fn put_u24(out: &mut Vec<u8>, v: usize) {
    out.extend_from_slice(&(v as u32).to_be_bytes()[1..]);
}

/// Appends whatever `f` writes, after its length in `width` bytes (1, 2 or 3). Panics
/// if the length doesn't fit: everything we send is of our own making, or bounded when it came.
pub fn with_length(out: &mut Vec<u8>, width: usize, f: impl FnOnce(&mut Vec<u8>)) {
    let at = out.len();
    out.extend(core::iter::repeat_n(0, width));
    f(out);
    let n = out.len() - at - width;
    assert!(n < 1 << (8 * width), "too long for its length to be written");
    let be = (n as u32).to_be_bytes();
    out[at..at + width].copy_from_slice(&be[4 - width..]);
}
