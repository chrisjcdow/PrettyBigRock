// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Reading deflate streams (RFC 1951): "inflating".
//!
//! A deflate stream is a list of *blocks*. Each is *stored* (the bytes as they are), or
//! compressed with *Huffman codes*: short bit patterns for common symbols, long ones for rare
//! ones, so the common ones take fewer bits. A symbol is either a literal byte or a "match":
//! copy some bytes from earlier in the output. A block compressed with the *fixed* codes uses a
//! table written into the standard; a *dynamic* block carries its own tables in front.
//!
//! **A stream is hostile input** (note 0002). Every length, distance and code is checked, a
//! table that isn't a proper prefix code is refused, and the output may never grow past the
//! caller's maximum, so a tiny stream that claims to expand into gigabytes (a "decompression
//! bomb") is an error, not an allocation. Nothing here can panic or read outside its input:
//! in Rust, indexing a slice outside its bounds stops the program with a *panic*, so each
//! index is either proven in range or looked up with `get`, which gives an `Option` (`Some`
//! value, or `None`) instead. Errors are values too: a function that can fail returns a
//! `Result`, either `Ok(answer)` or `Err(why)`, and `?` after a call returns early with the
//! error if there was one, instead of carrying on with a missing answer.

use crate::InflateError as Error;
use crate::tables::{CL_ORDER, DIST_BASE, DIST_EXTRA, LEN_BASE, LEN_EXTRA, MAX_CODE_BITS, WINDOW};
use alloc::vec::Vec;

/// How many bits of a code the quick table looks at. Codes this short (nearly all of those
/// used) decode with one table look-up; longer ones take the slower canonical walk.
const FAST_BITS: usize = 10;

/// Reads a byte slice a few bits at a time, least significant bit first (deflate's order).
pub(crate) struct Bits<'a> {
    data: &'a [u8],
    /// Next byte of `data` not yet loaded into `buf`.
    pos: usize,
    /// Loaded bits, the next one in bit 0. May hold, above `count`, more bits of the data
    /// still ahead (those are real, and are loaded again, identically, by the next refill).
    buf: u64,
    /// How many bits of `buf` are counted as loaded.
    pub(crate) count: u32,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, pos: 0, buf: 0, count: 0 }
    }

    /// Tops `buf` up to at least 56 bits, unless the data ends first.
    pub(crate) fn refill(&mut self) {
        if let Some(Ok(eight)) = self.data.get(self.pos..self.pos + 8).map(<[u8; 8]>::try_from) {
            // Eight bytes at once: load them all, then count only the whole bytes that fit.
            self.buf |= u64::from_le_bytes(eight) << self.count;
            self.pos += ((63 - self.count) >> 3) as usize;
            self.count |= 56;
        } else {
            while self.count <= 56 {
                let Some(&b) = self.data.get(self.pos) else { break };
                self.buf |= u64::from(b) << self.count;
                self.pos += 1;
                self.count += 8;
            }
        }
    }

    /// The next `n` bits (at most 32) as a number, or `Truncated` if the data has fewer.
    fn take(&mut self, n: u32) -> Result<u32, Error> {
        if self.count < n {
            self.refill();
            if self.count < n {
                return Err(Error::Truncated);
            }
        }
        let v = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.count -= n;
        Ok(v)
    }

    /// Drops the bits left in the current byte, so the next read starts on a byte boundary.
    fn align(&mut self) {
        let drop = self.count % 8;
        self.buf >>= drop;
        self.count -= drop;
    }

    /// The offset of the first byte not used, once aligned: bytes loaded but unread count as
    /// not used.
    fn bytes_used(&self) -> usize {
        self.pos - (self.count / 8) as usize
    }
}

/// A Huffman code, ready for decoding.
///
/// A *canonical* Huffman code is fixed by the length of each symbol's code alone: the shortest
/// codes go to the lowest-numbered symbols, counting up (RFC 1951, section 3.2.2). So a block
/// only stores lengths. Codes are packed most significant bit first, though everything else in
/// deflate is least significant first, so a decoder reads them bit by bit or via a table
/// indexed by the next bits in stream order.
pub(crate) struct Huffman {
    /// For each pattern of the next `FAST_BITS` bits: `symbol << 4 | code length`, or 0 if the
    /// code is longer than that (or not a code at all).
    fast: [u16; 1 << FAST_BITS],
    /// How many codes there are of each length.
    count: [u16; MAX_CODE_BITS + 1],
    /// The symbols in code order: by length, then by number.
    symbols: [u16; 288],
}

impl Huffman {
    /// Builds the code for `lengths` (0 means the symbol isn't used). It must be a proper
    /// prefix code: not oversubscribed (more codes than bit patterns), and complete (every bit
    /// pattern used), with the two exceptions zlib allows: no codes at all, and, if
    /// `allow_single`, one code one bit long (a distance code for a block that has only one
    /// distance).
    pub(crate) fn new(lengths: &[u8], allow_single: bool) -> Result<Huffman, Error> {
        let mut h =
            Huffman { fast: [0; 1 << FAST_BITS], count: [0; MAX_CODE_BITS + 1], symbols: [0; 288] };
        if lengths.len() > h.symbols.len() {
            return Err(Error::TooManyCodes);
        }
        for &l in lengths {
            if usize::from(l) > MAX_CODE_BITS {
                return Err(Error::BadCodeLengths);
            }
            h.count[usize::from(l)] += 1;
        }
        let total = lengths.len() as u16 - h.count[0];
        h.count[0] = 0;
        // Count the unused bit patterns, level by level: at each length there are twice as
        // many patterns as at the one before, less the codes handed out.
        let mut left: i32 = 1;
        for len in 1..=MAX_CODE_BITS {
            left = (left << 1) - i32::from(h.count[len]);
            if left < 0 {
                return Err(Error::OversubscribedCode);
            }
        }
        if left > 0 && total != 0 && !(allow_single && total == 1 && h.count[1] == 1) {
            return Err(Error::IncompleteCode);
        }
        // Where each length's codes start in `symbols`, and the first code of each length.
        let mut offset = [0u16; MAX_CODE_BITS + 2];
        let mut next_code = [0u32; MAX_CODE_BITS + 2];
        let mut code = 0u32;
        for len in 1..=MAX_CODE_BITS {
            offset[len + 1] = offset[len] + h.count[len];
            code = (code + u32::from(h.count[len - 1])) << 1;
            next_code[len] = code;
        }
        for (sym, &l) in lengths.iter().enumerate() {
            let len = usize::from(l);
            if len == 0 {
                continue;
            }
            h.symbols[usize::from(offset[len])] = sym as u16;
            offset[len] += 1;
            let code = next_code[len];
            next_code[len] += 1;
            if len <= FAST_BITS {
                // The stream gives a code's first bit first, so the table is indexed by the
                // code reversed; every pattern that starts with this code gets the entry.
                let mut index = (code.reverse_bits() >> (32 - len)) as usize;
                while index < h.fast.len() {
                    h.fast[index] = (sym as u16) << 4 | len as u16;
                    index += 1 << len;
                }
            }
        }
        Ok(h)
    }

    /// Reads one symbol.
    pub(crate) fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, Error> {
        let entry = self.fast[(bits.buf as usize) & ((1 << FAST_BITS) - 1)];
        if entry != 0 {
            let len = u32::from(entry & 15);
            if len > bits.count {
                return Err(Error::Truncated);
            }
            bits.buf >>= len;
            bits.count -= len;
            return Ok(entry >> 4);
        }
        self.decode_slow(bits)
    }

    /// The canonical walk: for each length in turn, is the code so far one of that length's?
    /// (The method of zlib's `puff.c`.) Used for the codes longer than the table covers, and to
    /// find that a bit pattern is no code at all.
    fn decode_slow(&self, bits: &mut Bits<'_>) -> Result<u16, Error> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..=MAX_CODE_BITS {
            code |= ((bits.buf >> (len - 1)) & 1) as i32;
            let count = i32::from(self.count[len]);
            if code - count < first {
                if len as u32 > bits.count {
                    return Err(Error::Truncated);
                }
                bits.buf >>= len;
                bits.count -= len as u32;
                let at = (index + code - first) as usize;
                return self.symbols.get(at).copied().ok_or(Error::BadCode);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        // No code matches. A complete code always matches (within 15 bits, counting the
        // zeros past the data's end), so this is a bit pattern the table leaves unused.
        Err(Error::BadCode)
    }
}

/// The two codes of the fixed blocks (RFC 1951, section 3.2.6).
fn fixed_codes() -> Result<(Huffman, Huffman), Error> {
    let mut lit = [8u8; 288];
    lit[144..256].fill(9);
    lit[256..280].fill(7);
    Ok((Huffman::new(&lit, false)?, Huffman::new(&[5u8; 32], false)?))
}

/// Makes room for `extra` more bytes of output, refusing to pass `max` in all. Memory is asked
/// for with `try_reserve`, which reports failure instead of stopping the program.
fn make_room(out: &mut Vec<u8>, extra: usize, max: usize) -> Result<(), Error> {
    let want = out.len().checked_add(extra).filter(|&n| n <= max).ok_or(Error::TooBig)?;
    if want > out.capacity() {
        // Grow by doubling (so growth costs little overall) but never past the maximum.
        let target = want.max(out.capacity().saturating_mul(2)).min(max);
        out.try_reserve_exact(target - out.len()).map_err(|_| Error::OutOfMemory)?;
    }
    Ok(())
}

/// Reads the dynamic block's tables (RFC 1951, section 3.2.7).
fn read_tables(bits: &mut Bits<'_>) -> Result<(Huffman, Huffman), Error> {
    let hlit = bits.take(5)? as usize + 257;
    let hdist = bits.take(5)? as usize + 1;
    let hclen = bits.take(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err(Error::TooManyCodes);
    }
    // The lengths of the 19 "code length" symbols, which in turn spell out the real lengths.
    let mut cl = [0u8; 19];
    for &slot in CL_ORDER.iter().take(hclen) {
        cl[usize::from(slot)] = bits.take(3)? as u8;
    }
    let cl_code = Huffman::new(&cl, false)?;
    let mut lengths = [0u8; 286 + 30];
    let total = hlit + hdist;
    let mut i = 0;
    while i < total {
        bits.refill();
        let sym = cl_code.decode(bits)?;
        let (value, repeat) = match sym {
            0..=15 => (sym as u8, 1),
            16 => {
                // Repeat the previous length 3 to 6 times.
                let prev = if i == 0 { return Err(Error::BadCodeLengths) } else { lengths[i - 1] };
                (prev, 3 + bits.take(2)? as usize)
            }
            17 => (0, 3 + bits.take(3)? as usize),
            _ => (0, 11 + bits.take(7)? as usize),
        };
        if i + repeat > total {
            return Err(Error::BadCodeLengths);
        }
        lengths[i..i + repeat].fill(value);
        i += repeat;
    }
    if lengths[256] == 0 {
        return Err(Error::NoEndOfBlock);
    }
    Ok((Huffman::new(&lengths[..hlit], true)?, Huffman::new(&lengths[hlit..total], true)?))
}

/// Reads one compressed block's symbols until its end-of-block symbol.
fn read_symbols(
    bits: &mut Bits<'_>,
    lit: &Huffman,
    dist: &Huffman,
    out: &mut Vec<u8>,
    max: usize,
) -> Result<(), Error> {
    loop {
        // The longest symbol (15 bits, 5 extra, 15 bits, 13 extra) takes 48 bits: one refill
        // covers a whole symbol, so the reads below don't each have to check.
        bits.refill();
        let sym = lit.decode(bits)?;
        if sym < 256 {
            if out.len() >= out.capacity().min(max) {
                make_room(out, 1, max)?;
            }
            out.push(sym as u8);
            continue;
        }
        if sym == 256 {
            return Ok(());
        }
        let code = usize::from(sym) - 257;
        let (Some(&base), Some(&extra)) = (LEN_BASE.get(code), LEN_EXTRA.get(code)) else {
            return Err(Error::BadSymbol);
        };
        let len = usize::from(base) + bits.take(u32::from(extra))? as usize;
        let dsym = usize::from(dist.decode(bits)?);
        let (Some(&dbase), Some(&dextra)) = (DIST_BASE.get(dsym), DIST_EXTRA.get(dsym)) else {
            return Err(Error::BadSymbol);
        };
        let distance = usize::from(dbase) + bits.take(u32::from(dextra))? as usize;
        if distance > out.len() || distance > WINDOW {
            return Err(Error::DistanceTooFar);
        }
        make_room(out, len, max)?;
        let start = out.len() - distance;
        if distance >= len {
            out.extend_from_within(start..start + len);
        } else {
            // The copy overlaps what it is writing (distance 1, length 10 repeats one byte ten
            // times), so it goes a byte at a time. Room is made, so `push` never reallocates.
            for k in 0..len {
                let b = out[start + k];
                out.push(b);
            }
        }
    }
}

/// Inflates a raw deflate stream; gives the output and how many bytes of `data` the stream
/// took. `max` is the most output allowed; `hint` how much to set aside first.
pub(crate) fn inflate_prefix(
    data: &[u8],
    max: usize,
    hint: usize,
) -> Result<(Vec<u8>, usize), Error> {
    let mut bits = Bits::new(data);
    // A first guess at the size (the caller's, if it knows), so a typical stream grows its
    // output few times; the real limit is `max`, and `make_room` grows it past the guess as
    // needed.
    let mut out = Vec::new();
    out.try_reserve_exact(max.min(hint)).map_err(|_| Error::OutOfMemory)?;
    loop {
        let last = bits.take(1)? == 1;
        match bits.take(2)? {
            0 => {
                bits.align();
                let len = bits.take(16)? as usize;
                let nlen = bits.take(16)? as usize;
                if len != !nlen & 0xFFFF {
                    return Err(Error::StoredLengthMismatch);
                }
                // The bytes follow directly: give back any loaded ahead, and copy from `data`.
                let at = bits.bytes_used();
                let body = data.get(at..at + len).ok_or(Error::Truncated)?;
                make_room(&mut out, len, max)?;
                out.extend_from_slice(body);
                bits = Bits { pos: at + len, ..Bits::new(data) };
            }
            1 => {
                let (lit, dist) = fixed_codes()?;
                read_symbols(&mut bits, &lit, &dist, &mut out, max)?;
            }
            2 => {
                let (lit, dist) = read_tables(&mut bits)?;
                read_symbols(&mut bits, &lit, &dist, &mut out, max)?;
            }
            _ => return Err(Error::BadBlockType),
        }
        if last {
            bits.align();
            return Ok((out, bits.bytes_used()));
        }
    }
}
