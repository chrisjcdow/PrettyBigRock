// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! BLAKE2b, from RFC 7693: a hash as strong as SHA-3 and faster than SHA-2 on 64-bit machines,
//! giving from 1 to 64 bytes. Argon2 (RFC 9106) is built on it, which is why it is here.
//!
//! It reads 128-byte blocks into a state of eight 64-bit words with 12 rounds of the "G"
//! mixing function, which uses only additions, XORs and rotations, so its timing doesn't
//! depend on the data.

const IV: [u64; 8] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
];

/// The order message words are used in, for each round (RFC 7693, section 2.7).
const SIGMA: [[usize; 16]; 12] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
];

/// The mixing function G (section 3.1).
#[inline(always)]
fn g(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
    v[d] = (v[d] ^ v[a]).rotate_right(32);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(24);
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
    v[d] = (v[d] ^ v[a]).rotate_right(16);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(63);
}

/// A BLAKE2b hash being worked out (unkeyed), giving `out_len` bytes.
#[derive(Clone)]
pub struct Blake2b {
    h: [u64; 8],
    buffer: [u8; 128],
    buffered: usize,
    /// Bytes compressed so far.
    t: u128,
    out_len: usize,
}

/// What is hashed may be a secret (Argon2id's password), so nothing is left.
impl Drop for Blake2b {
    fn drop(&mut self) {
        crate::wipe::wipe(&mut self.buffer);
        crate::wipe::wipe_u64(&mut self.h);
    }
}

impl Blake2b {
    /// A fresh hash giving `out_len` bytes (1 to 64).
    pub fn new(out_len: usize) -> Blake2b {
        assert!((1..=64).contains(&out_len), "BLAKE2b gives 1 to 64 bytes");
        let mut h = IV;
        // The parameter block's first word: digest length, no key, fan-out 1, depth 1.
        h[0] ^= 0x0101_0000 ^ out_len as u64;
        Blake2b { h, buffer: [0; 128], buffered: 0, t: 0, out_len }
    }

    /// The compression function F (section 3.2), on the buffer.
    fn compress(&mut self, last: bool) {
        let mut m = [0u64; 16];
        for (i, w) in self.buffer.chunks_exact(8).enumerate() {
            let mut b = [0u8; 8];
            b.copy_from_slice(w);
            m[i] = u64::from_le_bytes(b);
        }
        let mut v = [0u64; 16];
        v[..8].copy_from_slice(&self.h);
        v[8..].copy_from_slice(&IV);
        v[12] ^= self.t as u64;
        v[13] ^= (self.t >> 64) as u64;
        if last {
            v[14] = !v[14];
        }
        for s in &SIGMA {
            g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
            g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
            g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
            g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
            g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
            g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
            g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
            g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
        }
        for i in 0..8 {
            self.h[i] ^= v[i] ^ v[i + 8];
        }
        crate::wipe::wipe_u64(&mut m);
        crate::wipe::wipe_u64(&mut v);
    }

    /// Adds `data` to what is hashed.
    pub fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            // A full buffer is only compressed once more data comes: the last block must be
            // compressed with the "last" flag, so it is kept back until `finish`.
            if self.buffered == 128 {
                self.t += 128;
                self.compress(false);
                self.buffered = 0;
            }
            let take = (128 - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
        }
    }

    /// The hash: `out_len` bytes, written to the start of `out`.
    pub fn finish_into(mut self, out: &mut [u8]) {
        self.finish_here(out);
    }

    /// [`Blake2b::finish_into`] without moving the hash (see `Sha256`'s).
    fn finish_here(&mut self, out: &mut [u8]) {
        self.t += self.buffered as u128;
        self.buffer[self.buffered..].fill(0);
        self.compress(true);
        let mut bytes = [0u8; 64];
        for (i, w) in self.h.iter().enumerate() {
            bytes[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        out[..self.out_len].copy_from_slice(&bytes[..self.out_len]);
        crate::wipe::wipe(&mut bytes);
    }

    /// The `out.len()`-byte hash (1 to 64) of `data`, in one step.
    pub fn digest(data: &[u8], out: &mut [u8]) {
        let mut h = Blake2b::new(out.len());
        h.update(data);
        h.finish_here(out);
    }
}
