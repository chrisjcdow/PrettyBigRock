// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The stack's random numbers: ChaCha20 with fast key erasure (`pbr_crypto::chacha20`), seeded
//! once by the service from the kernel's generator (note 0036). The stack needs unpredictable
//! numbers wherever an attacker guessing one would let them forge a packet we'd accept: DHCP
//! and DNS transaction IDs and ports (RFC 5452), the secret behind TCP's first sequence
//! numbers (RFC 6528) and IPv6's private addresses (RFC 7217, RFC 8981).
//!
//! Tests seed it with a fixed value, so a test run is the same every time.

use pbr_crypto::chacha20::{RUN, fast_key_erasure};

/// How many bytes are made at once.
const BUFFER: usize = 256;
const _: () = assert!(BUFFER <= RUN);

/// A random-number generator.
pub struct Rng {
    key: [u8; 32],
    buf: [u8; BUFFER],
    used: usize,
}

impl Rng {
    /// A generator from a 32-byte seed, which must itself be random (except in tests).
    pub fn new(seed: [u8; 32]) -> Rng {
        Rng { key: seed, buf: [0; BUFFER], used: BUFFER }
    }

    /// Fills `out` with random bytes.
    pub fn fill(&mut self, out: &mut [u8]) {
        for b in out {
            if self.used == BUFFER {
                fast_key_erasure(&mut self.key, &mut self.buf);
                self.used = 0;
            }
            *b = self.buf[self.used];
            // What was given out is wiped, so nothing later can read it back.
            self.buf[self.used] = 0;
            self.used += 1;
        }
    }

    /// A random `u16`.
    pub fn u16(&mut self) -> u16 {
        let mut b = [0; 2];
        self.fill(&mut b);
        u16::from_le_bytes(b)
    }

    /// A random `u32`.
    pub fn u32(&mut self) -> u32 {
        let mut b = [0; 4];
        self.fill(&mut b);
        u32::from_le_bytes(b)
    }

    /// A random `u64`.
    pub fn u64(&mut self) -> u64 {
        let mut b = [0; 8];
        self.fill(&mut b);
        u64::from_le_bytes(b)
    }

    /// A number in `0..n` with no bias (`n` above zero), by rejecting the top of the range
    /// that doesn't divide evenly.
    pub fn below(&mut self, n: u64) -> u64 {
        debug_assert!(n > 0);
        let zone = u64::MAX - (u64::MAX % n);
        loop {
            let x = self.u64();
            if x < zone {
                return x % n;
            }
        }
    }

    /// 32 random bytes, for a secret.
    pub fn secret(&mut self) -> [u8; 32] {
        let mut s = [0; 32];
        self.fill(&mut s);
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_seed_gives_the_same_numbers_and_others_differ() {
        let (mut a, mut b, mut c) = (Rng::new([1; 32]), Rng::new([1; 32]), Rng::new([2; 32]));
        let xs: Vec<u32> = (0..100).map(|_| a.u32()).collect();
        let ys: Vec<u32> = (0..100).map(|_| b.u32()).collect();
        let zs: Vec<u32> = (0..100).map(|_| c.u32()).collect();
        assert_eq!(xs, ys);
        assert_ne!(xs, zs);
    }

    #[test]
    fn below_stays_below_and_covers_the_range() {
        let mut r = Rng::new([3; 32]);
        let mut seen = [false; 7];
        for _ in 0..1000 {
            let x = r.below(7);
            assert!(x < 7);
            seen[x as usize] = true;
        }
        assert!(seen.iter().all(|s| *s));
    }
}
