// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! AES (FIPS 197) and AES-GCM (SP 800-38D), with 128- and 256-bit keys, in constant time.
//!
//! AES is a **block cipher**: with a key, it scrambles 16 bytes into 16 others, reversibly, in
//! rounds of four steps (SubBytes, ShiftRows, MixColumns, AddRoundKey). **GCM** turns it into an
//! authenticated cipher for messages of any length: AES of a counter, XORed with the message,
//! encrypts it ("counter mode"), and a keyed hash over the result, GHASH, gives a 16-byte tag
//! that proves nobody changed a bit. TLS 1.3's one required cipher is AES-128-GCM (note 0039,
//! section 1).
//!
//! The usual AES code looks bytes up in tables, and which part of a table it reads depends on
//! the key, which another program on the same processor can measure through the cache. Note
//! 0039 (section 2) forbids that, so here nothing indexes memory or branches on a secret:
//!
//! - **SubBytes** computes AES's S-box rather than looking it up: the inverse of each byte in
//!   the field GF(2^8) (as x^254, by multiplications), then the standard's affine map. All 16
//!   bytes are worked on at once, packed in one 128-bit number, with shifts, ANDs and XORs
//!   ("SWAR": SIMD within a register).
//! - **GHASH** multiplies in GF(2^128) one bit at a time, each step's choice made with a mask.
//!
//! That is slower than tables or the processor's own AES instructions (which come later, as
//! separate paths), so TLS offers ChaCha20-Poly1305 first where they are missing.

use crate::wipe::wipe;

/// Each byte of a u128 with only its low bit set.
const LOW_BITS: u128 = 0x0101_0101_0101_0101_0101_0101_0101_0101;

/// Every byte of `x` multiplied by 2 in GF(2^8) (AES's "xtime"): shifted left, and the
/// polynomial 0x1b added back to the bytes whose top bit fell off.
fn xtime(x: u128) -> u128 {
    let top = (x >> 7) & LOW_BITS;
    ((x << 1) & !LOW_BITS) ^ (top * 0x1b)
}

/// Every byte of `a` multiplied by the matching byte of `b` in GF(2^8): eight steps, each
/// adding `a` (doubled so far) where `b` has that bit, chosen by a mask of whole bytes.
fn gf_mul(mut a: u128, b: u128) -> u128 {
    let mut r = 0;
    for i in 0..8 {
        let mask = ((b >> i) & LOW_BITS) * 0xff;
        r ^= a & mask;
        a = xtime(a);
    }
    r
}

/// Every byte rotated left by `n` bits.
fn rotl_bytes(x: u128, n: u32) -> u128 {
    let keep_low = LOW_BITS * ((1u128 << (8 - n)) - 1);
    ((x & keep_low) << n) | ((x >> (8 - n)) & (LOW_BITS * ((1u128 << n) - 1)))
}

/// AES's S-box on every byte: the inverse in GF(2^8) (0 for 0), as x^254 = (x^127)², then
/// the affine map b ⊕ (b <<< 1) ⊕ (b <<< 2) ⊕ (b <<< 3) ⊕ (b <<< 4) ⊕ 0x63 (FIPS 197, 5.1.1).
pub(crate) fn sub_bytes(x: u128) -> u128 {
    // x^(2^k − 1) for k = 1 … 7: each step squares and multiplies by x once more.
    let mut t = x;
    for _ in 0..6 {
        t = gf_mul(gf_mul(t, t), x);
    }
    let inv = gf_mul(t, t);
    inv ^ rotl_bytes(inv, 1)
        ^ rotl_bytes(inv, 2)
        ^ rotl_bytes(inv, 3)
        ^ rotl_bytes(inv, 4)
        ^ (LOW_BITS * 0x63)
}

/// ShiftRows (FIPS 197, 5.1.2): row r of the state (bytes r, r + 4, r + 8, r + 12) moves left
/// by r. The positions are fixed, so moving the bytes reveals nothing about them.
fn shift_rows(x: u128) -> u128 {
    let b = x.to_le_bytes();
    let mut o = [0u8; 16];
    for c in 0..4 {
        for r in 0..4 {
            o[r + 4 * c] = b[r + 4 * ((c + r) % 4)];
        }
    }
    u128::from_le_bytes(o)
}

/// Each 32-bit column's bytes moved down by one (byte r takes byte r + 1, the last the first).
fn rot_columns(x: u128) -> u128 {
    const LOW3: u128 = 0x00ff_ffff_00ff_ffff_00ff_ffff_00ff_ffff;
    ((x >> 8) & LOW3) | ((x << 24) & !LOW3)
}

/// MixColumns (FIPS 197, 5.1.3): b_r = 2a_r ⊕ 3a_(r+1) ⊕ a_(r+2) ⊕ a_(r+3) in each column,
/// which is xtime(a_r ⊕ a_(r+1)) ⊕ a_(r+1) ⊕ a_(r+2) ⊕ a_(r+3).
fn mix_columns(x: u128) -> u128 {
    let r1 = rot_columns(x);
    let r2 = rot_columns(r1);
    let r3 = rot_columns(r2);
    xtime(x ^ r1) ^ r1 ^ r2 ^ r3
}

/// An AES key expanded into its round keys (10 rounds for 128 bits, 14 for 256), wiped from
/// memory when dropped.
pub struct Aes {
    round_keys: [u128; 15],
    rounds: usize,
}

impl Drop for Aes {
    fn drop(&mut self) {
        for k in &mut self.round_keys {
            // SAFETY: the pointer is to a live u128 of ours; a volatile write can't be dropped
            // by the optimiser as a store nobody reads.
            unsafe { core::ptr::write_volatile(k, 0) };
        }
    }
}

impl Aes {
    /// The cipher with `key`: 16 bytes (AES-128) or 32 (AES-256); `None` for any other length.
    pub fn new(key: &[u8]) -> Option<Aes> {
        let nk = match key.len() {
            16 => 4,
            32 => 8,
            _ => return None,
        };
        let rounds = nk + 6;
        // Key expansion (FIPS 197, 5.2), a 32-bit word at a time. SubWord uses the same S-box as
        // the rounds: the key is secret too.
        let mut w = [0u32; 60];
        for (i, word) in key.chunks(4).enumerate() {
            w[i] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        }
        let sub_word = |x: u32| sub_bytes(u128::from(x)) as u32;
        let mut rcon: u32 = 1;
        for i in nk..4 * (rounds + 1) {
            let mut t = w[i - 1];
            if i % nk == 0 {
                t = sub_word(t.rotate_right(8)) ^ rcon;
                rcon = (rcon << 1) ^ (((rcon >> 7) & 1) * 0x11b);
            } else if nk > 6 && i % nk == 4 {
                t = sub_word(t);
            }
            w[i] = w[i - nk] ^ t;
        }
        let mut round_keys = [0u128; 15];
        for (r, k) in round_keys.iter_mut().enumerate().take(rounds + 1) {
            *k = (0..4).fold(0u128, |acc, j| acc | u128::from(w[4 * r + j]) << (32 * j));
        }
        // (The key schedule's own words are wiped too.)
        for x in &mut w {
            // SAFETY: as in `drop`.
            unsafe { core::ptr::write_volatile(x, 0) };
        }
        Some(Aes { round_keys, rounds })
    }

    /// Encrypts one 16-byte block.
    pub fn encrypt_block(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut s = u128::from_le_bytes(*block) ^ self.round_keys[0];
        for r in 1..self.rounds {
            s = mix_columns(shift_rows(sub_bytes(s))) ^ self.round_keys[r];
        }
        s = shift_rows(sub_bytes(s)) ^ self.round_keys[self.rounds];
        s.to_le_bytes()
    }
}

/// GF(2^128) as GCM defines it (SP 800-38D, 6.3): bits in the reflected order, the polynomial
/// x^128 + x^7 + x^2 + x + 1. `x` and `y` are blocks read as big-endian numbers.
fn gf128_mul(x: u128, y: u128) -> u128 {
    const R: u128 = 0xe1 << 120;
    let mut z = 0u128;
    let mut v = y;
    for i in (0..128).rev() {
        // Bit i of x, counting from the most significant, chooses whether v is added.
        let mask = 0u128.wrapping_sub((x >> i) & 1);
        z ^= v & mask;
        let carry = 0u128.wrapping_sub(v & 1);
        v = (v >> 1) ^ (R & carry);
    }
    z
}

/// GHASH (SP 800-38D, 6.4) over the additional data and the ciphertext, each padded to whole
/// blocks, then their lengths in bits.
fn ghash(h: u128, aad: &[u8], ct: &[u8]) -> u128 {
    let mut y = 0u128;
    for part in [aad, ct] {
        for chunk in part.chunks(16) {
            let mut b = [0u8; 16];
            b[..chunk.len()].copy_from_slice(chunk);
            y = gf128_mul(y ^ u128::from_be_bytes(b), h);
        }
    }
    let lengths = (u128::from(aad.len() as u64 * 8) << 64) | u128::from(ct.len() as u64 * 8);
    gf128_mul(y ^ lengths, h)
}

/// AES-GCM with a 12-byte nonce and a 16-byte tag, as TLS uses it.
pub struct AesGcm {
    aes: Aes,
    /// The hash key, E(K, 0).
    h: u128,
}

impl AesGcm {
    /// With a 16- or 32-byte key.
    pub fn new(key: &[u8]) -> Option<AesGcm> {
        let aes = Aes::new(key)?;
        let h = u128::from_be_bytes(aes.encrypt_block(&[0; 16]));
        Some(AesGcm { aes, h })
    }

    /// XORs `data` with the keystream from counter block `j0` + 1 on.
    fn ctr(&self, j0: &[u8; 16], data: &mut [u8]) {
        let mut counter = *j0;
        for chunk in data.chunks_mut(16) {
            let c = u32::from_be_bytes([counter[12], counter[13], counter[14], counter[15]]);
            counter[12..].copy_from_slice(&c.wrapping_add(1).to_be_bytes());
            let mut ks = self.aes.encrypt_block(&counter);
            for (d, k) in chunk.iter_mut().zip(&ks) {
                *d ^= k;
            }
            wipe(&mut ks);
        }
    }

    fn tag(&self, j0: &[u8; 16], aad: &[u8], ct: &[u8]) -> [u8; 16] {
        let s = ghash(self.h, aad, ct);
        (u128::from_be_bytes(self.aes.encrypt_block(j0)) ^ s).to_be_bytes()
    }

    /// The counter block J0 for a 12-byte nonce: the nonce, then 1.
    fn j0(nonce: &[u8; 12]) -> [u8; 16] {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        j0
    }

    /// Encrypts `data` in place and answers the tag over it and `aad`. A nonce must never be
    /// used twice with one key.
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
        let j0 = Self::j0(nonce);
        self.ctr(&j0, data);
        self.tag(&j0, aad, data)
    }

    /// Checks `tag` over `data` (the ciphertext) and `aad`, and only then decrypts `data` in
    /// place. Answers whether the tag was right; if it wasn't, `data` is left as it was, so
    /// nothing unauthenticated is ever handed on.
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], tag: &[u8; 16]) -> bool {
        let j0 = Self::j0(nonce);
        let want = self.tag(&j0, aad, data);
        if !crate::poly1305::equal(&want, tag) {
            return false;
        }
        self.ctr(&j0, data);
        true
    }
}

// ---- AES-SIV-CMAC-256 (RFC 5297), for NTS (RFC 8915) ----------------------------------------

/// Doubling in GF(2^128) as CMAC and S2V define it (RFC 4493, 2.3; RFC 5297, 2.3): a shift
/// left, and 0x87 added if the top bit fell off, chosen by a mask.
fn dbl(x: u128) -> u128 {
    (x << 1) ^ (0x87 & 0u128.wrapping_sub(x >> 127))
}

/// CMAC with AES (RFC 4493).
fn cmac(aes: &Aes, data: &[u8]) -> u128 {
    let l = u128::from_be_bytes(aes.encrypt_block(&[0; 16]));
    let (k1, k2) = (dbl(l), dbl(dbl(l)));
    let mut x = 0u128;
    let full = !data.is_empty() && data.len().is_multiple_of(16);
    let last = if data.is_empty() { 0 } else { (data.len() - 1) / 16 };
    for (i, chunk) in data.chunks(16).enumerate() {
        let mut b = [0u8; 16];
        b[..chunk.len()].copy_from_slice(chunk);
        let mut m = u128::from_be_bytes(b);
        if i == last {
            if full {
                m ^= k1;
            } else {
                // Padded with a 1 bit and zeros.
                m ^= (0x80u128 << (8 * (15 - chunk.len()))) ^ k2;
            }
        }
        x = u128::from_be_bytes(aes.encrypt_block(&(x ^ m).to_be_bytes()));
    }
    if data.is_empty() {
        x = u128::from_be_bytes(aes.encrypt_block(&((0x80u128 << 120) ^ k2).to_be_bytes()));
    }
    x
}

/// AES-SIV-CMAC-256 (RFC 5297): a 32-byte key, the first half for S2V, the second for counter
/// mode. It stays safe even if a nonce is repeated (it then only shows that two messages were
/// the same), which is why NTS uses it.
pub struct AesSiv {
    mac: Aes,
    ctr: Aes,
}

impl AesSiv {
    /// With a 32-byte key.
    pub fn new(key: &[u8]) -> Option<AesSiv> {
        if key.len() != 32 {
            return None;
        }
        Some(AesSiv { mac: Aes::new(&key[..16])?, ctr: Aes::new(&key[16..])? })
    }

    /// S2V (RFC 5297, 2.4) over the associated data, in order, then the plaintext.
    fn s2v(&self, ad: &[&[u8]], plaintext: &[u8]) -> u128 {
        let mut d = cmac(&self.mac, &[0; 16]);
        for a in ad {
            d = dbl(d) ^ cmac(&self.mac, a);
        }
        if plaintext.len() >= 16 {
            // T = plaintext with D XORed into its last 16 bytes.
            let mut t = plaintext.to_vec();
            let end = t.len() - 16;
            for (x, y) in t[end..].iter_mut().zip(d.to_be_bytes()) {
                *x ^= y;
            }
            let v = cmac(&self.mac, &t);
            wipe(&mut t);
            v
        } else {
            let mut padded = [0u8; 16];
            padded[..plaintext.len()].copy_from_slice(plaintext);
            padded[plaintext.len()] = 0x80;
            let v = cmac(&self.mac, &(dbl(d) ^ u128::from_be_bytes(padded)).to_be_bytes());
            wipe(&mut padded);
            v
        }
    }

    /// Counter mode from the synthetic IV `v`, with its bits 63 and 31 (from the right) cleared
    /// (RFC 5297, 2.5), counting as a 128-bit big-endian number.
    fn ctr(&self, v: u128, data: &mut [u8]) {
        let mut q = v & !(1u128 << 63) & !(1u128 << 31);
        for chunk in data.chunks_mut(16) {
            let mut ks = self.ctr.encrypt_block(&q.to_be_bytes());
            for (d, k) in chunk.iter_mut().zip(&ks) {
                *d ^= k;
            }
            wipe(&mut ks);
            q = q.wrapping_add(1);
        }
    }

    /// Encrypts `data` in place and answers the synthetic IV (the 16-byte tag), over `ad` (each
    /// piece of associated data, in order: NTS gives its nonce as the last) and `data`.
    pub fn seal(&self, ad: &[&[u8]], data: &mut [u8]) -> [u8; 16] {
        let v = self.s2v(ad, data);
        self.ctr(v, data);
        v.to_be_bytes()
    }

    /// Decrypts `data` in place and checks `iv` over it; if the check fails, `data` is zeroed
    /// (RFC 5297, 2.7, which must decrypt before it can check) and the answer is `false`.
    pub fn open(&self, ad: &[&[u8]], data: &mut [u8], iv: &[u8; 16]) -> bool {
        let v = u128::from_be_bytes(*iv);
        self.ctr(v, data);
        let t = self.s2v(ad, data);
        if !crate::poly1305::equal(&t.to_be_bytes(), iv) {
            wipe(data);
            return false;
        }
        true
    }
}

#[cfg(test)]
pub(crate) mod internals {
    //! For the tests: the S-box, checked against FIPS 197's table.
    pub(crate) use super::sub_bytes;
}
