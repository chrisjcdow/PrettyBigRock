// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! SHA-256, SHA-384 and SHA-512, from FIPS 180-4 ("Secure Hash Standard"), sections 6.2, 6.4
//! and 6.5. SHA-512 is the same idea as SHA-256 with 64-bit words, 128-byte blocks and 80
//! rounds; SHA-384 is SHA-512 with other starting values, cut short.
//!
//! A hash reads a message in 64-byte blocks, stirring each into a state of eight 32-bit words
//! with 64 rounds of additions, rotations and bit mixing; the final state is the 32-byte
//! fingerprint. The message is first padded: a 1 bit, zeros, and its length in bits, so that two
//! different messages never pad to the same blocks.
//!
//! Everything here takes the same time whatever the data is (there are no branches or table
//! look-ups on its value), so a hash of a secret gives nothing away by its timing.

/// The first 32 bits of the fractional parts of the cube roots of the first 64 primes
/// (FIPS 180-4, section 4.2.2): "nothing up my sleeve" numbers, chosen so nobody could have
/// picked them to hide a weakness.
const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// The starting state: the first 32 bits of the fractional parts of the square roots of the
/// first 8 primes (section 5.3.3).
const H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// A SHA-256 hash being worked out: [`Sha256::update`] with the message, in as many pieces as
/// suit, then [`Sha256::finish`].
#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    /// Bytes not yet making a whole block.
    buffer: [u8; 64],
    buffered: usize,
    /// Bytes hashed so far, all together.
    length: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    /// A fresh hash.
    pub const fn new() -> Sha256 {
        Sha256 { state: H0, buffer: [0; 64], buffered: 0, length: 0 }
    }

    /// The hash of `data` in one step.
    pub fn digest(data: &[u8]) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(data);
        h.finish_here()
    }

    /// Adds `data` to what is hashed.
    pub fn update(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        if self.buffered > 0 {
            let take = (64 - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered < 64 {
                return;
            }
            compress(&mut self.state, &self.buffer);
            self.buffered = 0;
        }
        // `chunks_exact` gives whole 64-byte pieces and leaves the rest for the buffer.
        let mut blocks = data.chunks_exact(64);
        for block in &mut blocks {
            compress(&mut self.state, block.try_into().unwrap_or(&[0; 64]));
        }
        let rest = blocks.remainder();
        self.buffer[..rest.len()].copy_from_slice(rest);
        self.buffered = rest.len();
    }

    /// The 32-byte hash of everything added. The hash can't be added to after this (it takes
    /// `self` by value: the old one is used up).
    pub fn finish(mut self) -> [u8; 32] {
        self.finish_here()
    }

    /// [`Sha256::finish`] without moving the hash, which would leave a copy of its state, perhaps
    /// a secret, where it was (see `wipe::Secret`). Start another hash after this.
    pub(crate) fn finish_here(&mut self) -> [u8; 32] {
        let bits = self.length.wrapping_mul(8);
        // The padding: a 1 bit, then zeros up to 8 bytes short of a block's end, then the
        // length in bits, big-endian.
        let mut pad = [0u8; 72];
        pad[0] = 0x80;
        let zeros = (55usize.wrapping_sub(self.buffered)) % 64;
        let end = 1 + zeros;
        pad[end..end + 8].copy_from_slice(&bits.to_be_bytes());
        // `update` would count the padding into the length, so feed it through a copy of the
        // length that is put back.
        let length = self.length;
        self.update(&pad[..end + 8]);
        self.length = length;
        let mut out = [0u8; 32];
        for (chunk, word) in out.chunks_exact_mut(4).zip(self.state) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

/// `drop` is what Rust runs when a value goes away. What is hashed may be a secret, or keyed with
/// one (HMAC's state is as good as its key), so a finished or abandoned hash leaves nothing.
impl Drop for Sha256 {
    fn drop(&mut self) {
        crate::wipe::wipe(&mut self.buffer);
        crate::wipe::wipe_u32(&mut self.state);
    }
}

/// Stirs one 64-byte block into the state: section 6.2.2.
fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    // The message schedule: the block's 16 words, stretched to 64.
    let mut w = [0u32; 64];
    for (i, word) in block.chunks_exact(4).enumerate() {
        w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ (!e & g);
        let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *s = s.wrapping_add(v);
    }
    crate::wipe::wipe_u32(&mut w);
}

// ---- SHA-512 and SHA-384 (FIPS 180-4, sections 6.4 and 6.5) ----------------------------------

/// The 64-bit "nothing up my sleeve" constants: the first 64 bits of the fractional parts of
/// the cube roots of the first 80 primes (section 4.2.3).
const K512: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];

/// SHA-512's starting state (section 5.3.5).
const H512: [u64; 8] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
];

/// SHA-384's starting state (section 5.3.4): SHA-384 is SHA-512 started here and cut to 48
/// bytes.
const H384: [u64; 8] = [
    0xcbbb9d5dc1059ed8,
    0x629a292a367cd507,
    0x9159015a3070dd17,
    0x152fecd8f70e5939,
    0x67332667ffc00b31,
    0x8eb44a8768581511,
    0xdb0c2e0d64f98fa7,
    0x47b5481dbefa4fa4,
];

/// The engine SHA-512 and SHA-384 share: 128-byte blocks, 64-bit words, 80 rounds.
#[derive(Clone)]
struct Engine512 {
    state: [u64; 8],
    buffer: [u8; 128],
    buffered: usize,
    /// Bytes hashed so far. (The standard counts in a 128-bit field; 2^64 bytes is more than
    /// anything will ever hash, so the upper half is written as zero.)
    length: u64,
}

impl Engine512 {
    const fn new(h: [u64; 8]) -> Engine512 {
        Engine512 { state: h, buffer: [0; 128], buffered: 0, length: 0 }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        if self.buffered > 0 {
            let take = (128 - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered < 128 {
                return;
            }
            compress512(&mut self.state, &self.buffer);
            self.buffered = 0;
        }
        let mut blocks = data.chunks_exact(128);
        for block in &mut blocks {
            compress512(&mut self.state, block.try_into().unwrap_or(&[0; 128]));
        }
        let rest = blocks.remainder();
        self.buffer[..rest.len()].copy_from_slice(rest);
        self.buffered = rest.len();
    }

    /// The final state, as bytes: the caller keeps as many as its hash is long.
    fn finish(&mut self) -> [u8; 64] {
        let bits = self.length.wrapping_mul(8);
        // A 1 bit, zeros to 16 bytes short of a block's end, then the 128-bit length.
        let mut pad = [0u8; 144];
        pad[0] = 0x80;
        let zeros = (111usize.wrapping_sub(self.buffered)) % 128;
        let end = 1 + zeros;
        pad[end + 8..end + 16].copy_from_slice(&bits.to_be_bytes());
        let length = self.length;
        self.update(&pad[..end + 16]);
        self.length = length;
        let mut out = [0u8; 64];
        for (chunk, word) in out.chunks_exact_mut(8).zip(self.state) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

/// As [`Sha256`]'s.
impl Drop for Engine512 {
    fn drop(&mut self) {
        crate::wipe::wipe(&mut self.buffer);
        crate::wipe::wipe_u64(&mut self.state);
    }
}

/// Stirs one 128-byte block into the state: section 6.4.2.
fn compress512(state: &mut [u64; 8], block: &[u8; 128]) {
    let mut w = [0u64; 80];
    for (i, word) in block.chunks_exact(8).enumerate() {
        let mut b = [0u8; 8];
        b.copy_from_slice(word);
        w[i] = u64::from_be_bytes(b);
    }
    for i in 16..80 {
        let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
        let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..80 {
        let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
        let ch = (e & f) ^ (!e & g);
        let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K512[i]).wrapping_add(w[i]);
        let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *s = s.wrapping_add(v);
    }
    crate::wipe::wipe_u64(&mut w);
}

/// A SHA-512 hash being worked out: 64 bytes out.
#[derive(Clone)]
pub struct Sha512(Engine512);

impl Default for Sha512 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha512 {
    /// A fresh hash.
    pub const fn new() -> Sha512 {
        Sha512(Engine512::new(H512))
    }
    /// The hash of `data` in one step.
    pub fn digest(data: &[u8]) -> [u8; 64] {
        let mut h = Sha512::new();
        h.update(data);
        h.finish_here()
    }
    /// Adds `data` to what is hashed.
    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }
    /// The 64-byte hash of everything added.
    pub fn finish(mut self) -> [u8; 64] {
        self.finish_here()
    }
    /// As `Sha256`'s.
    pub(crate) fn finish_here(&mut self) -> [u8; 64] {
        self.0.finish()
    }
}

/// A SHA-384 hash being worked out: 48 bytes out.
#[derive(Clone)]
pub struct Sha384(Engine512);

impl Default for Sha384 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha384 {
    /// A fresh hash.
    pub const fn new() -> Sha384 {
        Sha384(Engine512::new(H384))
    }
    /// The hash of `data` in one step.
    pub fn digest(data: &[u8]) -> [u8; 48] {
        let mut h = Sha384::new();
        h.update(data);
        h.finish_here()
    }
    /// Adds `data` to what is hashed.
    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }
    /// The 48-byte hash of everything added.
    pub fn finish(mut self) -> [u8; 48] {
        self.finish_here()
    }
    /// As `Sha256`'s.
    pub(crate) fn finish_here(&mut self) -> [u8; 48] {
        let mut full = self.0.finish();
        let mut out = [0u8; 48];
        out.copy_from_slice(&full[..48]);
        crate::wipe::wipe(&mut full);
        out
    }
}
