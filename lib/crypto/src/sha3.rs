// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! SHA-3 and SHAKE, from FIPS 202 ("SHA-3 Standard").
//!
//! SHA-3 is built differently from SHA-2: a **sponge**. A state of 1600 bits (25 words of 64)
//! is stirred by the Keccak-f[1600] permutation, 24 rounds of mixing. A message is *absorbed*
//! a piece at a time into the first part of the state (the *rate*), stirring after each piece;
//! then output is *squeezed* out of the same part, stirring between pieces. The rest of the
//! state (the *capacity*) is never touched directly, and is what makes it secure.
//!
//! - **SHA3-256 and SHA3-512** give a fixed-length hash.
//! - **SHAKE128 and SHAKE256** are *extendable-output functions*: they give as many bytes as
//!   asked for. SLH-DSA (note 0039) and ML-KEM are built on them.
//!
//! The permutation uses only XORs, ANDs, NOTs and rotations, so its timing doesn't depend on
//! the data.

/// The round constants (FIPS 202, section 3.2.5), one per round.
const RC: [u64; 24] = [
    0x0000000000000001,
    0x0000000000008082,
    0x800000000000808a,
    0x8000000080008000,
    0x000000000000808b,
    0x0000000080000001,
    0x8000000080008081,
    0x8000000000008009,
    0x000000000000008a,
    0x0000000000000088,
    0x0000000080008009,
    0x000000008000000a,
    0x000000008000808b,
    0x800000000000008b,
    0x8000000000008089,
    0x8000000000008003,
    0x8000000000008002,
    0x8000000000000080,
    0x000000000000800a,
    0x800000008000000a,
    0x8000000080008081,
    0x8000000000008080,
    0x0000000080000001,
    0x8000000080008008,
];

/// How far each lane is rotated in the ρ step, by its position (x + 5y).
const ROTATIONS: [u32; 25] =
    [0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56, 14];

/// Keccak-f[1600]: 24 rounds of θ, ρ, π, χ and ι (FIPS 202, section 3.3) over the 25 lanes,
/// lane (x, y) being `a[x + 5 * y]`.
pub(crate) fn keccak_f(a: &mut [u64; 25]) {
    for rc in RC {
        // θ: each column's parity mixed into its neighbours.
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                a[x + 5 * y] ^= d;
            }
        }
        // ρ and π: each lane rotated and moved to (y, 2x + 3y).
        let mut b = [0u64; 25];
        for x in 0..5 {
            for y in 0..5 {
                b[y + 5 * ((2 * x + 3 * y) % 5)] = a[x + 5 * y].rotate_left(ROTATIONS[x + 5 * y]);
            }
        }
        // χ: the only non-linear step, along each row.
        for y in 0..5 {
            for x in 0..5 {
                a[x + 5 * y] = b[x + 5 * y] ^ (!b[(x + 1) % 5 + 5 * y] & b[(x + 2) % 5 + 5 * y]);
            }
        }
        // ι: the round's constant, so no two rounds are alike.
        a[0] ^= rc;
    }
}

/// The sponge: `RATE` bytes absorbed or squeezed between permutations, and the byte that marks
/// which function this is (`0x06` for SHA-3, `0x1F` for SHAKE).
#[derive(Clone)]
struct Sponge<const RATE: usize> {
    state: [u64; 25],
    /// Where in the rate the next byte goes (absorbing) or comes from (squeezing).
    at: usize,
    squeezing: bool,
    suffix: u8,
}

impl<const RATE: usize> Sponge<RATE> {
    const fn new(suffix: u8) -> Self {
        Sponge { state: [0; 25], at: 0, squeezing: false, suffix }
    }

    fn xor_byte(&mut self, i: usize, b: u8) {
        self.state[i / 8] ^= u64::from(b) << (8 * (i % 8));
    }

    fn absorb(&mut self, data: &[u8]) {
        assert!(!self.squeezing, "absorbing after squeezing");
        for &b in data {
            self.xor_byte(self.at, b);
            self.at += 1;
            if self.at == RATE {
                keccak_f(&mut self.state);
                self.at = 0;
            }
        }
    }

    /// Ends absorbing: the suffix, the "10*1" padding, and the last permutation.
    fn pad(&mut self) {
        self.xor_byte(self.at, self.suffix);
        self.xor_byte(RATE - 1, 0x80);
        keccak_f(&mut self.state);
        self.at = 0;
        self.squeezing = true;
    }

    fn squeeze(&mut self, out: &mut [u8]) {
        if !self.squeezing {
            self.pad();
        }
        for o in out.iter_mut() {
            if self.at == RATE {
                keccak_f(&mut self.state);
                self.at = 0;
            }
            *o = (self.state[self.at / 8] >> (8 * (self.at % 8))) as u8;
            self.at += 1;
        }
    }

    fn wipe(&mut self) {
        for w in self.state.iter_mut() {
            // SAFETY: a valid, aligned, exclusive reference to one `u64`; volatile only stops the
            // compiler leaving the write out (see `wipe`).
            unsafe { core::ptr::write_volatile(w, 0) };
        }
    }
}

/// Declares a fixed-length SHA-3 hash. (`macro_rules!` writes the same code for each size, as a
/// function can't declare types.)
macro_rules! sha3 {
    ($name:ident, $rate:expr, $len:expr, $doc:expr) => {
        #[doc = $doc]
        #[derive(Clone)]
        pub struct $name(Sponge<$rate>);

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl $name {
            /// A fresh hash.
            pub const fn new() -> Self {
                $name(Sponge::new(0x06))
            }
            /// The hash of `data` in one step.
            pub fn digest(data: &[u8]) -> [u8; $len] {
                let mut h = Self::new();
                h.update(data);
                h.finish()
            }
            /// Adds `data` to what is hashed.
            pub fn update(&mut self, data: &[u8]) {
                self.0.absorb(data);
            }
            /// The hash of everything added.
            pub fn finish(mut self) -> [u8; $len] {
                let mut out = [0u8; $len];
                self.0.squeeze(&mut out);
                self.0.wipe();
                out
            }
        }
    };
}

sha3!(Sha3_256, 136, 32, "SHA3-256: a 32-byte hash (rate 136 bytes, capacity 512 bits).");
sha3!(Sha3_512, 72, 64, "SHA3-512: a 64-byte hash (rate 72 bytes, capacity 1024 bits).");

/// Declares a SHAKE function.
macro_rules! shake {
    ($name:ident, $rate:expr, $doc:expr) => {
        #[doc = $doc]
        #[derive(Clone)]
        pub struct $name(Sponge<$rate>);

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl $name {
            /// A fresh one.
            pub const fn new() -> Self {
                $name(Sponge::new(0x1F))
            }
            /// Adds `data` to what is absorbed. Only before the first [`Self::squeeze`].
            pub fn update(&mut self, data: &[u8]) {
                self.0.absorb(data);
            }
            /// Fills `out` with the next bytes of output; can be called again for more.
            pub fn squeeze(&mut self, out: &mut [u8]) {
                self.0.squeeze(out);
            }
            /// `out.len()` bytes of output for `data`, in one step.
            pub fn digest(data: &[u8], out: &mut [u8]) {
                let mut s = Self::new();
                s.update(data);
                s.squeeze(out);
                s.0.wipe();
            }
        }
    };
}

shake!(Shake128, 168, "SHAKE128: as many bytes as asked for (rate 168 bytes, 128-bit security).");
shake!(Shake256, 136, "SHAKE256: as many bytes as asked for (rate 136 bytes, 256-bit security).");
