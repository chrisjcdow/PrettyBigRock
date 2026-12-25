// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What the three texts share: lines of fields one space apart, numbers, hex and base64.
//!
//! Each of these has exactly one spelling here (no leading zeros, small letters in hex, no
//! spare bits in base64). With two spellings of one thing, two programs could read one signed
//! text differently, which is how signature checks are often got round.

use crate::Error;
use alloc::string::String;
use alloc::vec::Vec;

/// Reads a text line by line, counting lines for error messages.
pub struct Lines<'a> {
    // `'a` says that what this hands out points into the text it was given, which must
    // outlive it: nothing is copied.
    rest: &'a str,
    number: usize,
}

impl<'a> Lines<'a> {
    /// Starts on `text`, which must be plain ASCII, whole lines, and at most `max` long.
    pub fn new(text: &'a [u8], max: usize) -> Result<Lines<'a>, Error> {
        if text.len() > max {
            return Err(Error::TooLong);
        }
        let good = |b: &u8| *b == b'\n' || (b' '..=b'~').contains(b);
        if let Some(bad) = text.iter().position(|b| !good(b)) {
            return Err(Error::Line(1 + text[..bad].iter().filter(|&&b| b == b'\n').count()));
        }
        // It is ASCII, so it is UTF-8 too.
        let rest = core::str::from_utf8(text).map_err(|_| Error::Line(1))?;
        if !rest.is_empty() && !rest.ends_with('\n') {
            return Err(Error::Line(rest.split('\n').count()));
        }
        Ok(Lines { rest, number: 0 })
    }

    /// The error for the line last read.
    pub fn bad(&self) -> Error {
        Error::Line(self.number)
    }

    /// How many lines have been read.
    pub(crate) fn count(&self) -> usize {
        self.number
    }

    /// The next line's fields, which must be exactly `N`; `None` at the end of the text.
    // `N` is a constant the caller chooses by the shape it wants, as in `let [a, b] = ...`.
    pub fn fields<const N: usize>(&mut self) -> Result<Option<[&'a str; N]>, Error> {
        let Some((line, rest)) = self.rest.split_once('\n') else { return Ok(None) };
        self.rest = rest;
        self.number += 1;
        let mut out = [""; N];
        let mut parts = line.split(' ');
        for slot in &mut out {
            // An empty field means two spaces together, or one at an end.
            *slot = parts.next().filter(|p| !p.is_empty()).ok_or(self.bad())?;
        }
        if parts.next().is_some() { Err(self.bad()) } else { Ok(Some(out)) }
    }

    /// The value of the next line, which must be `key value`.
    pub fn value(&mut self, key: &str) -> Result<&'a str, Error> {
        match self.fields::<2>()? {
            Some([k, v]) if k == key => Ok(v),
            Some(_) => Err(self.bad()),
            // The text ended: the line after the last is what's missing.
            None => Err(Error::Line(self.number + 1)),
        }
    }

    /// The same, for a number.
    pub fn number(&mut self, key: &str) -> Result<u32, Error> {
        let v = self.value(key)?;
        number(v).and_then(|n| u32::try_from(n).ok()).ok_or(self.bad())
    }
}

/// A decimal number without a sign or leading zeros.
pub fn number(s: &str) -> Option<u64> {
    let plain = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !plain || (s.len() > 1 && s.starts_with('0')) {
        return None;
    }
    s.parse().ok()
}

/// Adds `bytes` to `out` in hex.
pub fn put_hex(out: &mut String, bytes: &[u8]) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 15)]));
    }
}

/// `N` bytes in hex, in small letters.
pub fn hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    if s.len() != 2 * N {
        return None;
    }
    let mut out = [0; N];
    for (o, pair) in out.iter_mut().zip(s.as_bytes().chunks_exact(2)) {
        *o = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(out)
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Adds `bytes` to `out` in base64 (RFC 4648, section 4): three bytes become four characters of
/// six bits each, and `=` fills up the last four.
pub fn put_base64(out: &mut String, bytes: &[u8]) {
    for part in bytes.chunks(3) {
        let at = |i: usize| u32::from(part.get(i).copied().unwrap_or(0));
        let bits = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            if i <= part.len() {
                out.push(char::from(BASE64[(bits >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
}

/// Reads base64, which must be written as [`put_base64`] would write it.
pub fn base64(s: &str) -> Option<Vec<u8>> {
    let (fours, []) = s.as_bytes().as_chunks::<4>() else { return None };
    let mut out = Vec::with_capacity(fours.len() * 3);
    for (i, four) in fours.iter().enumerate() {
        let fill = four.iter().rev().take_while(|&&b| b == b'=').count();
        if fill > 2 || (fill > 0 && i + 1 != fours.len()) {
            return None;
        }
        let mut bits = 0u32;
        for &b in &four[..4 - fill] {
            let v = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            bits = bits << 6 | u32::from(v);
        }
        bits <<= 6 * fill;
        let [_, bytes @ ..] = bits.to_be_bytes();
        // The bits of the last character that belong to no byte must be zero.
        if bytes[3 - fill..].iter().any(|&b| b != 0) {
            return None;
        }
        out.extend_from_slice(&bytes[..3 - fill]);
    }
    Some(out)
}
