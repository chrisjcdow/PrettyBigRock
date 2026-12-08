// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Writing deflate streams (RFC 1951): "deflating".
//!
//! Two steps (see the library's front page). **Matching** walks the input once, and at each
//! place asks "has this stretch appeared in the last 32 KiB?". To answer without comparing
//! with every earlier place, every position is filed in a *hash chain*: a *hash* is a number
//! worked out from the next three bytes, and `head[hash]` is the latest position with that
//! hash, `prev[position]` the one before it, so the places that might match are found by
//! following a short chain. A *lazy* matcher also looks one byte ahead, and takes a literal
//! now if the next place offers a longer match. The result is a list of tokens, each a
//! literal byte or a (length, distance) copy.
//!
//! **Coding** then takes the tokens in blocks, counts how often each symbol occurs, makes
//! Huffman codes from the counts (frequent symbols get short codes), and writes the block as
//! whichever is smallest of: dynamic codes (the codes written first, then the block), the
//! fixed codes of the standard, or stored bytes. So the output is never much larger than the
//! input, whatever the input is.

use crate::tables::{
    CL_ORDER, DIST_BASE, DIST_EXTRA, LEN_BASE, LEN_CODE, LEN_EXTRA, MAX_CODE_BITS, WINDOW,
    dist_code,
};
use alloc::vec::Vec;

/// How hard to try: a faster level matches less carefully and so compresses less.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// No compression at all: the bytes in stored blocks.
    Store,
    /// Quick: a short search, no looking ahead.
    Fast,
    /// A good balance, about zlib's level 6; what a screenshot is written at.
    Default,
    /// The most compression this writer offers, slowest.
    Best,
}

/// How a level searches (named after zlib's settings of the same ideas).
struct Params {
    /// A previous match this long makes the search for a better one shorter.
    good: usize,
    /// Don't look ahead for a better match if this one is at least this long (0: never look).
    lazy: usize,
    /// Stop searching at once on a match this long.
    nice: usize,
    /// The most earlier places to try for one match.
    chain: usize,
}

impl Level {
    fn params(self) -> Params {
        match self {
            Level::Store => Params { good: 0, lazy: 0, nice: 0, chain: 0 },
            Level::Fast => Params { good: 4, lazy: 0, nice: 32, chain: 8 },
            Level::Default => Params { good: 8, lazy: 16, nice: 128, chain: 128 },
            Level::Best => Params { good: 32, lazy: 258, nice: 258, chain: 4096 },
        }
    }
}

/// The shortest and longest match deflate can say.
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
/// The hash table has 2^15 slots.
const HASH_BITS: u32 = 15;
/// A block ends after this many tokens (so the codes follow the data as it changes).
const BLOCK_TOKENS: usize = 1 << 15;
/// The most a stored block holds.
const MAX_STORED: usize = 65535;
/// The end-of-block symbol.
const END_BLOCK: usize = 256;

/// A token is a literal byte (below 256), or a copy: this flag, the length in bits 16 to 24,
/// and the distance (1 to 32768) in the low 16 bits.
const MATCH_FLAG: u32 = 1 << 31;

/// Writes bits least significant first, as deflate packs them.
struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    count: u32,
}

impl BitWriter {
    /// Adds the low `bits` bits (at most 32) of `value`.
    fn put(&mut self, value: u32, bits: u32) {
        self.acc |= u64::from(value) << self.count;
        self.count += bits;
        while self.count >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.count -= 8;
        }
    }

    /// Pads with zero bits to a whole byte.
    fn align(&mut self) {
        if self.count > 0 {
            self.out.push(self.acc as u8);
            self.acc = 0;
            self.count = 0;
        }
    }
}

/// Works out Huffman code lengths for symbols used `freq` times each, none longer than
/// `max_len` bits; fills `lengths` (0 for a symbol never used).
///
/// A Huffman code is found by repeatedly joining the two least-used items into one, which makes
/// a binary tree; a symbol's code length is its depth in it. The tree can come out deeper than
/// the format allows, so too-long codes are cut to `max_len` and then others lengthened until
/// the codes fit again (the method miniz uses). At least two symbols are always given codes
/// (inventing one if need be), so the code is complete, which every reader accepts.
fn code_lengths(freq: &[u32], max_len: usize, lengths: &mut [u8]) {
    lengths.fill(0);
    let mut syms: Vec<(u32, usize)> =
        freq.iter().enumerate().filter(|&(_, &f)| f > 0).map(|(s, &f)| (f, s)).collect();
    let mut spare = 0;
    while syms.len() < 2 {
        if freq[spare] == 0 {
            syms.push((1, spare));
        }
        spare += 1;
    }
    syms.sort_unstable();
    let n = syms.len();
    // Nodes 0..n are the leaves in order of use; the joins made are n..2n-1, made in order of
    // weight too, so the two least are always at the front of one of the two lists.
    let mut weight: Vec<u64> = syms.iter().map(|&(f, _)| u64::from(f)).collect();
    let mut parent = alloc::vec![0usize; 2 * n - 1];
    let (mut leaf, mut join) = (0, n);
    for node in n..2 * n - 1 {
        let mut pair = [0usize; 2];
        for slot in &mut pair {
            if leaf < n && (join >= node || weight[leaf] <= weight[join]) {
                *slot = leaf;
                leaf += 1;
            } else {
                *slot = join;
                join += 1;
            }
        }
        weight.push(weight[pair[0]] + weight[pair[1]]);
        parent[pair[0]] = node;
        parent[pair[1]] = node;
    }
    // Depths, from the root (the last node) down; parents come after their children.
    let mut depth = alloc::vec![0usize; 2 * n - 1];
    for node in (0..2 * n - 2).rev() {
        depth[node] = depth[parent[node]] + 1;
    }
    // How many codes there are of each length, with the too-long ones cut down to `max_len`.
    let mut num = [0u32; MAX_CODE_BITS + 1];
    for &d in &depth[..n] {
        num[d.min(max_len)] += 1;
    }
    // Cutting made the code oversubscribed. `total` counts, in units of the smallest code, how
    // much of the code space is used; it must be exactly the whole. Each step lengthens one
    // code, which frees some space.
    let whole = 1u64 << max_len;
    let mut total: u64 = (1..=max_len).map(|l| u64::from(num[l]) << (max_len - l)).sum();
    while total > whole {
        num[max_len] -= 1;
        for l in (1..max_len).rev() {
            if num[l] > 0 {
                num[l] -= 1;
                num[l + 1] += 2;
                break;
            }
        }
        total -= 1;
    }
    // The least used symbols (the front of the list) get the longest codes.
    let mut next = 0;
    for len in (1..=max_len).rev() {
        for _ in 0..num[len] {
            lengths[syms[next].1] = len as u8;
            next += 1;
        }
    }
}

/// The codes for `lengths`, ready to write: canonical (RFC 1951, section 3.2.2) and reversed,
/// because Huffman codes are packed most significant bit first into a stream that is
/// otherwise least significant first.
fn make_codes(lengths: &[u8], codes: &mut [u16]) {
    let mut count = [0u32; MAX_CODE_BITS + 2];
    for &l in lengths {
        count[usize::from(l)] += 1;
    }
    count[0] = 0;
    let mut next = [0u32; MAX_CODE_BITS + 2];
    let mut code = 0;
    for len in 1..=MAX_CODE_BITS {
        code = (code + count[len - 1]) << 1;
        next[len] = code;
    }
    for (sym, &l) in lengths.iter().enumerate() {
        if l > 0 {
            let c = next[usize::from(l)];
            next[usize::from(l)] += 1;
            codes[sym] = (c.reverse_bits() >> (32 - u32::from(l))) as u16;
        }
    }
}

/// The fixed code's lengths for the 288 literal/length symbols.
fn fixed_lit_lengths() -> [u8; 288] {
    let mut l = [8u8; 288];
    l[144..256].fill(9);
    l[256..280].fill(7);
    l
}

/// A step in writing a dynamic block's code lengths: symbol 0 to 18, and its extra bits.
struct LenOp {
    sym: u8,
    extra_bits: u8,
    extra: u8,
}

/// Turns a list of code lengths into the symbols that spell it: 0 to 15 are lengths, 16
/// repeats the one before 3 to 6 times, 17 and 18 write runs of zeros (3 to 10, 11 to 138).
fn spell_lengths(all: &[u8]) -> Vec<LenOp> {
    let mut ops = Vec::new();
    let mut i = 0;
    while i < all.len() {
        let v = all[i];
        let mut run = 1;
        while i + run < all.len() && all[i + run] == v {
            run += 1;
        }
        i += run;
        if v == 0 {
            while run >= 3 {
                let take = run.min(138);
                if take >= 11 {
                    ops.push(LenOp { sym: 18, extra_bits: 7, extra: (take - 11) as u8 });
                } else {
                    ops.push(LenOp { sym: 17, extra_bits: 3, extra: (take - 3) as u8 });
                }
                run -= take;
            }
        } else {
            ops.push(LenOp { sym: v, extra_bits: 0, extra: 0 });
            run -= 1;
            while run >= 3 {
                let take = run.min(6);
                ops.push(LenOp { sym: 16, extra_bits: 2, extra: (take - 3) as u8 });
                run -= take;
            }
        }
        // What is left (under 3) is written one at a time.
        for _ in 0..run {
            ops.push(LenOp { sym: v, extra_bits: 0, extra: 0 });
        }
    }
    ops
}

/// Writes tokens as blocks into `w`.
struct Coder {
    w: BitWriter,
}

impl Coder {
    /// Writes `tokens` (which stand for exactly `raw`) as one block, in whichever form is
    /// smallest. `last` marks the final block of the stream.
    fn block(&mut self, tokens: &[u32], raw: &[u8], last: bool) {
        let mut lit_freq = [0u32; 286];
        let mut dist_freq = [0u32; 30];
        let mut extra_bits = 0u64;
        for &t in tokens {
            if t & MATCH_FLAG == 0 {
                lit_freq[t as usize] += 1;
            } else {
                let len = ((t >> 16) & 0x1FF) as usize;
                let dist = (t & 0xFFFF) as usize;
                let lc = usize::from(LEN_CODE[len - MIN_MATCH]);
                let dc = dist_code(dist);
                lit_freq[257 + lc] += 1;
                dist_freq[dc] += 1;
                extra_bits += u64::from(LEN_EXTRA[lc]) + u64::from(DIST_EXTRA[dc]);
            }
        }
        lit_freq[END_BLOCK] = 1;

        // Dynamic: the lengths of the codes, and the cost of spelling them.
        let mut lit_len = [0u8; 286];
        let mut dist_len = [0u8; 30];
        code_lengths(&lit_freq, MAX_CODE_BITS, &mut lit_len);
        code_lengths(&dist_freq, MAX_CODE_BITS, &mut dist_len);
        let hlit = lit_len.iter().rposition(|&l| l > 0).map_or(257, |p| p + 1).max(257);
        let hdist = dist_len.iter().rposition(|&l| l > 0).map_or(1, |p| p + 1);
        let mut all = Vec::with_capacity(hlit + hdist);
        all.extend_from_slice(&lit_len[..hlit]);
        all.extend_from_slice(&dist_len[..hdist]);
        let ops = spell_lengths(&all);
        let mut cl_freq = [0u32; 19];
        for op in &ops {
            cl_freq[usize::from(op.sym)] += 1;
        }
        let mut cl_len = [0u8; 19];
        code_lengths(&cl_freq, 7, &mut cl_len);
        let hclen = (4..=19).rev().find(|&n| cl_len[usize::from(CL_ORDER[n - 1])] > 0).unwrap_or(4);
        let mut dynamic = 3 + 14 + 3 * hclen as u64 + extra_bits;
        for op in &ops {
            dynamic += u64::from(cl_len[usize::from(op.sym)]) + u64::from(op.extra_bits);
        }
        for (s, &f) in lit_freq.iter().enumerate() {
            dynamic += u64::from(f) * u64::from(lit_len[s]);
        }
        for (s, &f) in dist_freq.iter().enumerate() {
            dynamic += u64::from(f) * u64::from(dist_len[s]);
        }

        // Fixed: the standard's codes.
        let fixed_lit = fixed_lit_lengths();
        let mut fixed = 3 + extra_bits;
        for (s, &f) in lit_freq.iter().enumerate() {
            fixed += u64::from(f) * u64::from(fixed_lit[s]);
        }
        fixed += 5 * dist_freq.iter().map(|&f| u64::from(f)).sum::<u64>();

        // Stored: 3 header bits, padding (counted as the worst, 7), 32 bits of lengths, and
        // the bytes, for each piece of at most 65535.
        let pieces = raw.len().div_ceil(MAX_STORED).max(1) as u64;
        let stored = pieces * 42 + 8 * raw.len() as u64;

        if stored <= dynamic.min(fixed) {
            self.stored(raw, last);
        } else if fixed <= dynamic {
            self.w.put(u32::from(last) | 1 << 1, 3);
            let mut lit_code = [0u16; 288];
            make_codes(&fixed_lit, &mut lit_code);
            // Fixed distance codes are 5 bits, written most significant bit first: reversed.
            let mut dist_code_table = [0u16; 30];
            for (i, c) in dist_code_table.iter_mut().enumerate() {
                *c = ((i as u32).reverse_bits() >> 27) as u16;
            }
            self.symbols(tokens, &fixed_lit, &lit_code, &[5; 30], &dist_code_table);
        } else {
            self.w.put(u32::from(last) | 2 << 1, 3);
            self.w.put((hlit - 257) as u32, 5);
            self.w.put((hdist - 1) as u32, 5);
            self.w.put((hclen - 4) as u32, 4);
            for &slot in CL_ORDER.iter().take(hclen) {
                self.w.put(u32::from(cl_len[usize::from(slot)]), 3);
            }
            let mut cl_code = [0u16; 19];
            make_codes(&cl_len, &mut cl_code);
            for op in &ops {
                let s = usize::from(op.sym);
                self.w.put(u32::from(cl_code[s]), u32::from(cl_len[s]));
                self.w.put(u32::from(op.extra), u32::from(op.extra_bits));
            }
            let mut lit_code = [0u16; 286];
            let mut dist_codes = [0u16; 30];
            make_codes(&lit_len, &mut lit_code);
            make_codes(&dist_len, &mut dist_codes);
            self.symbols(tokens, &lit_len, &lit_code, &dist_len, &dist_codes);
        }
    }

    /// Writes the tokens and the end-of-block symbol with the given codes.
    fn symbols(
        &mut self,
        tokens: &[u32],
        lit_len: &[u8],
        lit_code: &[u16],
        dist_len: &[u8],
        dist_codes: &[u16],
    ) {
        for &t in tokens {
            if t & MATCH_FLAG == 0 {
                let s = t as usize;
                self.w.put(u32::from(lit_code[s]), u32::from(lit_len[s]));
            } else {
                let len = ((t >> 16) & 0x1FF) as usize;
                let dist = (t & 0xFFFF) as usize;
                let lc = usize::from(LEN_CODE[len - MIN_MATCH]);
                let s = 257 + lc;
                self.w.put(u32::from(lit_code[s]), u32::from(lit_len[s]));
                self.w.put((len - usize::from(LEN_BASE[lc])) as u32, u32::from(LEN_EXTRA[lc]));
                let dc = dist_code(dist);
                self.w.put(u32::from(dist_codes[dc]), u32::from(dist_len[dc]));
                self.w.put((dist - usize::from(DIST_BASE[dc])) as u32, u32::from(DIST_EXTRA[dc]));
            }
        }
        self.w.put(u32::from(lit_code[END_BLOCK]), u32::from(lit_len[END_BLOCK]));
    }

    /// Writes `raw` as stored blocks (an empty one if `raw` is empty).
    fn stored(&mut self, raw: &[u8], last: bool) {
        let mut pieces = raw.chunks(MAX_STORED).peekable();
        if pieces.peek().is_none() {
            self.stored_piece(&[], last);
        }
        while let Some(piece) = pieces.next() {
            self.stored_piece(piece, last && pieces.peek().is_none());
        }
    }

    fn stored_piece(&mut self, piece: &[u8], last: bool) {
        self.w.put(u32::from(last), 3);
        self.w.align();
        let len = piece.len() as u16;
        self.w.out.extend_from_slice(&len.to_le_bytes());
        self.w.out.extend_from_slice(&(!len).to_le_bytes());
        self.w.out.extend_from_slice(piece);
    }
}

/// The hash chains: where earlier places that might match the next three bytes are.
struct Matcher {
    /// For each hash, the latest position with it, plus 1 (0: none).
    head: Vec<usize>,
    /// For each position (modulo the window), the position before it with the same hash, plus 1.
    prev: Vec<usize>,
    /// Bits of hash used: fewer for short inputs, so a small input doesn't pay to clear big tables.
    hash_bits: u32,
    /// `prev.len() - 1`: the window's size, or for an input shorter than that, a power of two
    /// that covers it (so no position is ever reused).
    mask: usize,
}

impl Matcher {
    /// Chains for an input of `len` bytes.
    fn new(len: usize) -> Matcher {
        let hash_bits = (usize::BITS - len.leading_zeros()).clamp(8, HASH_BITS);
        let size = len.next_power_of_two().clamp(1, WINDOW);
        Matcher {
            head: alloc::vec![0; 1 << hash_bits],
            prev: alloc::vec![0; size],
            hash_bits,
            mask: size - 1,
        }
    }

    fn hash(&self, data: &[u8], i: usize) -> usize {
        let v = u32::from(data[i]) | u32::from(data[i + 1]) << 8 | u32::from(data[i + 2]) << 16;
        (v.wrapping_mul(0x9E37_79B1) >> (32 - self.hash_bits)) as usize
    }

    /// Files position `i` in its chain (nothing to do within 2 bytes of the end).
    fn insert(&mut self, data: &[u8], i: usize) {
        if i + MIN_MATCH <= data.len() {
            let h = self.hash(data, i);
            self.prev[i & self.mask] = self.head[h];
            self.head[h] = i + 1;
        }
    }

    /// Files position `i` and looks for the longest earlier match for the bytes from `i`:
    /// `(length, distance)`, or length 0 if none is longer than `better_than` (and at least 3).
    fn find(&mut self, data: &[u8], i: usize, better_than: usize, p: &Params) -> (usize, usize) {
        if i + MIN_MATCH > data.len() {
            return (0, 0);
        }
        let max_len = MAX_MATCH.min(data.len() - i);
        let mut cand = self.head[self.hash(data, i)];
        // Filing `i` waits until the walk is done: its slot in `prev` may belong to the
        // position a whole window back, which the walk might still need.
        let mut best = better_than.max(MIN_MATCH - 1);
        let mut best_dist = 0;
        let mut chain = if better_than >= p.good { p.chain >> 2 } else { p.chain };
        while cand != 0 && chain > 0 && best < max_len {
            let pos = cand - 1;
            if pos >= i || i - pos > WINDOW {
                break;
            }
            // Cheap test first: a longer match must at least agree at the byte just past the
            // best so far.
            if data[pos + best] == data[i + best] {
                let len = data[pos..pos + max_len]
                    .iter()
                    .zip(&data[i..i + max_len])
                    .take_while(|(a, b)| a == b)
                    .count();
                if len > best {
                    best = len;
                    best_dist = i - pos;
                    if len >= p.nice {
                        break;
                    }
                }
            }
            let next = self.prev[pos & self.mask];
            // Chains only go back in time; anything else is a slot reused by a later position.
            if next == 0 || next > pos {
                break;
            }
            cand = next;
            chain -= 1;
        }
        self.insert(data, i);
        // A 3-byte match from far away costs more bits than three literals: not worth it.
        if best_dist == 0 || (best == MIN_MATCH && best_dist > 4096) {
            return (0, 0);
        }
        (best, best_dist)
    }
}

/// Compresses `data` into a raw deflate stream (RFC 1951) at `level`. Valid for any input,
/// including none.
pub fn deflate(data: &[u8], level: Level) -> Vec<u8> {
    let mut coder =
        Coder { w: BitWriter { out: Vec::with_capacity(data.len() / 2 + 16), acc: 0, count: 0 } };
    if level == Level::Store {
        coder.stored(data, true);
        return coder.w.out;
    }
    let p = level.params();
    let mut matcher = Matcher::new(data.len());
    let mut tokens: Vec<u32> = Vec::with_capacity(BLOCK_TOKENS);
    let mut block_start = 0;
    let mut i = 0;
    // A match already found for position `i` by looking ahead from the one before.
    let mut carried: Option<(usize, usize)> = None;
    while i < data.len() {
        if tokens.len() == BLOCK_TOKENS {
            coder.block(&tokens, &data[block_start..i], false);
            tokens.clear();
            block_start = i;
        }
        let (len, dist) = carried.take().unwrap_or_else(|| matcher.find(data, i, 0, &p));
        if len == 0 {
            tokens.push(u32::from(data[i]));
            i += 1;
            continue;
        }
        if p.lazy > 0 && len < p.lazy && i + 1 < data.len() {
            let (len2, dist2) = matcher.find(data, i + 1, len, &p);
            if len2 > 0 {
                // The next place has a longer match: this byte goes out as a literal.
                tokens.push(u32::from(data[i]));
                i += 1;
                carried = Some((len2, dist2));
                continue;
            }
            // Position i + 1 is filed already.
            tokens.push(MATCH_FLAG | (len as u32) << 16 | dist as u32);
            for j in i + 2..i + len {
                matcher.insert(data, j);
            }
        } else {
            tokens.push(MATCH_FLAG | (len as u32) << 16 | dist as u32);
            for j in i + 1..i + len {
                matcher.insert(data, j);
            }
        }
        i += len;
    }
    coder.block(&tokens, &data[block_start..], true);
    coder.w.align();
    coder.w.out
}
