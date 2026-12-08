// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Reading the entropy-coded part of a JPEG: bits, and Huffman codes.
//!
//! A JPEG's picture data is a stream of variable-length bit patterns. A *Huffman code* gives
//! frequent values short patterns and rare ones long patterns, so the reader cannot cut the
//! stream into fixed pieces: it must look at the next bits and find which pattern they start.
//! The file's `DHT` segments say which patterns exist (T.81, annex C and F.2.2.3).
//!
//! Inside the data, a byte `0xFF` is always followed by `0x00` (a "stuffed" byte, so that real
//! markers can't appear by accident). A `0xFF` followed by anything else is a *marker*: the end
//! of the data, or a restart marker. The reader stops at a marker and, if asked for more bits,
//! supplies zero bits and counts them, so the decoder can tell that the data was cut short
//! and fail cleanly, instead of reading past the end.

use crate::Error;
use alloc::vec::Vec;

/// How many bits the quick lookup table covers. Most codes in a real file are this short.
const FAST_BITS: u32 = 9;

/// A Huffman table ready for decoding.
#[derive(Clone)]
pub(crate) struct Huff {
    /// For each `FAST_BITS`-bit prefix, `(length << 8) | symbol`, or 0 if the code is longer.
    fast: [u16; 1 << FAST_BITS],
    /// For each code length 1..=16, the largest code of that length (or -1 if none).
    maxcode: [i32; 18],
    /// For each length, the first code of that length.
    mincode: [i32; 17],
    /// For each length, where its symbols start in `vals`.
    valptr: [i32; 17],
    /// The symbols, in code order.
    vals: Vec<u8>,
}

impl Huff {
    /// Builds a table from a DHT segment's 16 counts and its symbols. Refuses tables that
    /// give out more codes than fit in a length (T.81, annex C): decoding with such a table
    /// would be ambiguous.
    pub(crate) fn new(counts: &[u8; 16], symbols: &[u8]) -> Result<Huff, Error> {
        let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
        if total > 256 || total != symbols.len() {
            return Err(Error::Corrupt("a Huffman table has the wrong number of symbols"));
        }
        let mut h = Huff {
            fast: [0; 1 << FAST_BITS],
            maxcode: [-1; 18],
            mincode: [0; 17],
            valptr: [0; 17],
            vals: symbols.to_vec(),
        };
        let mut code: i32 = 0;
        let mut k: i32 = 0;
        for len in 1..=16usize {
            let n = i32::from(counts[len - 1]);
            h.valptr[len] = k;
            h.mincode[len] = code;
            if n > 0 {
                if code + n > (1 << len) {
                    return Err(Error::Corrupt("a Huffman table has too many codes"));
                }
                if len as u32 <= FAST_BITS {
                    for i in 0..n {
                        let first = ((code + i) << (FAST_BITS - len as u32)) as usize;
                        let span = 1usize << (FAST_BITS - len as u32);
                        let entry = ((len as u16) << 8) | u16::from(h.vals[(k + i) as usize]);
                        for slot in &mut h.fast[first..first + span] {
                            *slot = entry;
                        }
                    }
                }
                h.maxcode[len] = code + n - 1;
            }
            code = (code + n) << 1;
            k += n;
        }
        Ok(h)
    }

    /// Whether every symbol is a valid DC size (0 to 15).
    pub(crate) fn all_below_16(&self) -> bool {
        self.vals.iter().all(|&v| v < 16)
    }
}

/// The bit reader. `acc` holds the bits read from the file but not yet used, right-aligned,
/// `nbits` of them.
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u64,
    nbits: u32,
    /// How many of the bits in `acc` are zeros made up after the data ended.
    pad: u32,
    /// Whether the reader has met a marker (or the end of the file).
    at_marker: bool,
}

impl<'a> BitReader<'a> {
    /// Starts reading at `pos`.
    pub(crate) fn new(data: &'a [u8], pos: usize) -> BitReader<'a> {
        BitReader { data, pos, acc: 0, nbits: 0, pad: 0, at_marker: false }
    }

    /// Where the next unread byte is (at a marker's `0xFF` once one has been met).
    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    fn next_byte(&mut self) -> u8 {
        if self.at_marker || self.pos >= self.data.len() {
            self.at_marker = true;
            self.pad += 8;
            return 0;
        }
        let b = self.data[self.pos];
        if b != 0xFF {
            self.pos += 1;
            return b;
        }
        // 0xFF may be followed by more 0xFF fill bytes, then 0x00 (a data byte 0xFF) or a
        // marker number.
        let mut p = self.pos + 1;
        while p < self.data.len() && self.data[p] == 0xFF {
            p += 1;
        }
        if p < self.data.len() && self.data[p] == 0 {
            self.pos = p + 1;
            return 0xFF;
        }
        self.pos = p - 1;
        self.at_marker = true;
        self.pad += 8;
        0
    }

    fn fill(&mut self) {
        while self.nbits <= 56 {
            let b = self.next_byte();
            self.acc = (self.acc << 8) | u64::from(b);
            self.nbits += 8;
        }
    }

    /// Whether more bits were used than the file really had.
    pub(crate) fn overrun(&self) -> bool {
        self.nbits < self.pad
    }

    /// Reads `n` bits (0 to 16), most significant first.
    pub(crate) fn bits(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.nbits < n {
            self.fill();
        }
        self.nbits -= n;
        ((self.acc >> self.nbits) & ((1u64 << n) - 1)) as u32
    }

    /// Reads one bit.
    pub(crate) fn bit(&mut self) -> u32 {
        self.bits(1)
    }

    /// Reads a Huffman-coded symbol.
    pub(crate) fn symbol(&mut self, t: &Huff) -> Result<u8, Error> {
        if self.nbits < 16 {
            self.fill();
        }
        let look = ((self.acc >> (self.nbits - FAST_BITS)) & ((1 << FAST_BITS) - 1)) as usize;
        let e = t.fast[look];
        if e != 0 {
            self.nbits -= u32::from(e >> 8);
            return Ok(e as u8);
        }
        for len in (FAST_BITS + 1)..=16 {
            let code = ((self.acc >> (self.nbits - len)) & ((1 << len) - 1)) as i32;
            if code <= t.maxcode[len as usize] {
                // `maxcode` is -1 when no code has this length, so `code` can't pass here
                // for such a length; and codes are assigned in order, so this is a symbol.
                let idx = t.valptr[len as usize] + code - t.mincode[len as usize];
                self.nbits -= len;
                return t.vals.get(idx as usize).copied().ok_or(Error::Corrupt("bad Huffman code"));
            }
        }
        Err(Error::Corrupt("a bit pattern that is no Huffman code"))
    }

    /// Reads `s` bits and turns them into a signed value, as T.81's EXTEND does: values with
    /// a leading 1 are positive, those with a leading 0 are negative.
    pub(crate) fn signed(&mut self, s: u32) -> i32 {
        if s == 0 {
            return 0;
        }
        let v = self.bits(s) as i32;
        if v < (1 << (s - 1)) { v - (1 << s) + 1 } else { v }
    }

    /// At a restart point: drops the bits left in the current byte, expects the marker
    /// `RSTn` next, steps over it and starts afresh.
    pub(crate) fn restart(&mut self, n: u8) -> Result<(), Error> {
        if self.overrun() {
            return Err(Error::CutShort);
        }
        self.acc = 0;
        self.nbits = 0;
        self.pad = 0;
        let d = self.data;
        let mut p = self.pos;
        // Whole bytes still unread in the stream before the marker are not ours: skip them.
        while p + 1 < d.len() && !(d[p] == 0xFF && d[p + 1] != 0 && d[p + 1] != 0xFF) {
            p += 1;
        }
        if p + 1 >= d.len() {
            return Err(Error::CutShort);
        }
        if d[p + 1] != 0xD0 + (n & 7) {
            return Err(Error::Corrupt("a restart marker is missing or out of order"));
        }
        self.pos = p + 2;
        self.at_marker = false;
        Ok(())
    }
}
