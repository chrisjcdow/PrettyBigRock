// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The fixed tables of RFC 1951 that reading and writing share.
//!
//! A deflate stream says "copy `length` bytes from `distance` bytes back". Rather than store
//! those numbers whole, it stores a small *code* (a symbol) and some *extra bits* that finish
//! the number: code 265 means a length of 11 or 12, and one extra bit says which. These tables
//! are that arrangement, straight from section 3.2.5 of the RFC.

/// The smallest length each of the 29 length codes (symbols 257 to 285) stands for.
pub(crate) const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];

/// How many extra bits follow each length code.
pub(crate) const LEN_EXTRA: [u8; 29] =
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];

/// The smallest distance each of the 30 distance codes stands for.
pub(crate) const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];

/// How many extra bits follow each distance code.
pub(crate) const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// The order in which a dynamic block lists the lengths of the 19 "code length" codes.
pub(crate) const CL_ORDER: [u8; 19] =
    [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// The longest a Huffman code may be.
pub(crate) const MAX_CODE_BITS: usize = 15;

/// The largest distance a match may reach back (the window's size).
pub(crate) const WINDOW: usize = 32768;

/// The length code (0 to 28) for each match length from 3 to 258, indexed by `length - 3`.
/// Worked out when the program is compiled (`const` blocks run at compile time).
pub(crate) const LEN_CODE: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut code = 0;
    while code < 29 {
        let base = LEN_BASE[code] as usize;
        let span = 1usize << LEN_EXTRA[code];
        let mut k = 0;
        while k < span {
            let len = base + k;
            // Length 258 has its own code (28) and code 27 would also reach it: 258 wins.
            if len <= 258 && (len != 258 || code == 28) {
                t[len - 3] = code as u8;
            }
            k += 1;
        }
        code += 1;
    }
    t
};

/// The distance code (0 to 29) for a distance from 1 to 32768.
pub(crate) fn dist_code(dist: usize) -> usize {
    let d = dist - 1;
    if d < 4 {
        d
    } else {
        // `n` is the position of d's top bit; the code is twice that, plus the bit below it.
        let n = (usize::BITS - 1 - d.leading_zeros()) as usize;
        2 * n + ((d >> (n - 1)) & 1)
    }
}
