// SPDX-License-Identifier: MPL-2.0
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
//! That is slower than tables, and far slower than the processor's own AES instructions, which
//! are used instead where it has them (`aes_x86.rs`, `aes_arm.rs`; [`fast`] says). Where it hasn't, TLS offers
//! ChaCha20-Poly1305 first.

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
use crate::aes_arm as hardware;
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
use crate::aes_x86 as hardware;
use crate::hide::mask;
use crate::wipe::{clearing_stack, wipe};
use alloc::boxed::Box;

/// What stands in for the instructions on a processor (or in a kernel) that can't use them.
/// [`available`](hardware::available) answers `false`, so the rest is never called.
#[cfg(not(any(
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(target_arch = "aarch64", target_feature = "neon")
)))]
mod hardware {
    pub(crate) const TOGETHER: usize = 1;

    pub(crate) fn available() -> bool {
        false
    }

    pub(crate) unsafe fn encrypt<const N: usize>(_: &[u128], _: &mut [u128; N]) {}

    pub(crate) unsafe fn carryless(_: u128, _: u128) -> (u128, u128) {
        (0, 0)
    }
}

/// Whether AES here uses the processor's own instructions.
pub fn fast() -> bool {
    hardware::available()
}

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
    /// On the heap, and filled in there, so that moving an `Aes` leaves no copy (see
    /// `wipe::Secret`).
    round_keys: Box<[u128; 15]>,
    rounds: usize,
    /// Whether to use the processor's instructions: only ever `true` if it has them.
    fast: bool,
}

impl Drop for Aes {
    fn drop(&mut self) {
        wipe_blocks(&mut *self.round_keys);
    }
}

/// Overwrites secret blocks with zeros.
fn wipe_blocks(blocks: &mut [u128]) {
    for b in blocks {
        // SAFETY: the pointer is to a live u128 of ours; a volatile write can't be dropped by
        // the optimiser as a store nobody reads.
        unsafe { core::ptr::write_volatile(b, 0) };
    }
}

impl Aes {
    /// The cipher with `key`: 16 bytes (AES-128) or 32 (AES-256); `None` for any other length.
    pub fn new(key: &[u8]) -> Option<Aes> {
        Self::with(key, fast())
    }

    /// The same, always in software: so that tests can compare the two.
    pub fn software(key: &[u8]) -> Option<Aes> {
        Self::with(key, false)
    }

    /// (`fast` may be `true` only if [`fast`] answered so.)
    fn with(key: &[u8], fast: bool) -> Option<Aes> {
        clearing_stack::<2048, _>(|| Self::expand(key, fast))
    }

    fn expand(key: &[u8], fast: bool) -> Option<Aes> {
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
        let mut round_keys = Box::new([0u128; 15]);
        for (r, k) in round_keys.iter_mut().enumerate().take(rounds + 1) {
            *k = (0..4).fold(0u128, |acc, j| acc | u128::from(w[4 * r + j]) << (32 * j));
        }
        // (The key schedule's own words are wiped too.)
        for x in &mut w {
            // SAFETY: as in `wipe_blocks`.
            unsafe { core::ptr::write_volatile(x, 0) };
        }
        Some(Aes { round_keys, rounds, fast })
    }

    /// Encrypts one 16-byte block.
    pub fn encrypt_block(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut b = [u128::from_le_bytes(*block)];
        self.encrypt_blocks(&mut b);
        b[0].to_le_bytes()
    }

    /// Encrypts blocks, each a number whose lowest byte is the block's first.
    fn encrypt_blocks(&self, blocks: &mut [u128]) {
        let keys = &self.round_keys[..=self.rounds];
        if self.fast {
            // As many whole groups as there are, as arrays of that size, then what is left.
            let (groups, rest) = blocks.as_chunks_mut::<{ hardware::TOGETHER }>();
            for group in groups {
                // SAFETY: `fast` is set only when the processor has the instructions.
                unsafe { hardware::encrypt(keys, group) };
            }
            for block in rest {
                // SAFETY: as above.
                unsafe { hardware::encrypt(keys, core::array::from_mut(block)) };
            }
            return;
        }
        // (The software works on whole round keys, and leaves them where it does.)
        clearing_stack::<1024, _>(|| {
            for block in blocks {
                let mut s = *block ^ keys[0];
                for key in &keys[1..self.rounds] {
                    s = mix_columns(shift_rows(sub_bytes(s))) ^ key;
                }
                *block = shift_rows(sub_bytes(s)) ^ keys[self.rounds];
            }
        });
    }

    /// XORs `data` with the keystream: the encryption of `counter`, then of what `next` makes
    /// of it, and so on.
    fn xor_keystream(&self, mut counter: u128, next: impl Fn(u128) -> u128, data: &mut [u8]) {
        for chunk in data.chunks_mut(16 * hardware::TOGETHER) {
            let mut keystream = [0u128; hardware::TOGETHER];
            let keystream = &mut keystream[..chunk.len().div_ceil(16)];
            for k in keystream.iter_mut() {
                // (Counters count as big-endian numbers.)
                *k = u128::from_le_bytes(counter.to_be_bytes());
                counter = next(counter);
            }
            self.encrypt_blocks(keystream);
            for (piece, k) in chunk.chunks_mut(16).zip(keystream.iter()) {
                match <&mut [u8; 16]>::try_from(&mut *piece) {
                    Ok(block) => *block = (u128::from_le_bytes(*block) ^ *k).to_le_bytes(),
                    Err(_) => {
                        for (d, k) in piece.iter_mut().zip(k.to_le_bytes()) {
                            *d ^= k;
                        }
                    }
                }
            }
            wipe_blocks(keystream);
        }
    }
}

/// All ones if `choose`, else 0, without a branch (`hide.rs`).
fn wide_mask(choose: bool) -> u128 {
    let half = u128::from(mask(choose));
    (half << 64) | half
}

/// GF(2^128) as GCM defines it (SP 800-38D, 6.3): bits in the reflected order, the polynomial
/// x^128 + x^7 + x^2 + x + 1. `x` and `y` are blocks read as big-endian numbers.
pub(crate) fn gf128_mul(x: u128, y: u128) -> u128 {
    const R: u128 = 0xe1 << 120;
    let mut z = 0u128;
    let mut v = y;
    for i in (0..128).rev() {
        // Bit i of x, counting from the most significant, chooses whether v is added.
        let mask = wide_mask((x >> i) & 1 == 1);
        z ^= v & mask;
        let carry = wide_mask(v & 1 == 1);
        v = (v >> 1) ^ (R & carry);
    }
    z
}

/// The same product with the processor's carry-less multiplication.
///
/// # Safety
///
/// `hardware::available` must have answered `true`.
pub(crate) unsafe fn gf128_mul_fast(x: u128, y: u128) -> u128 {
    // SAFETY: the caller's promise.
    let (high, low) = unsafe { hardware::carryless(x, y) };
    // GCM's numbers have their bits reflected: the top bit is the coefficient of x^0. The
    // product of two reflected numbers comes out one place too low, so it moves up by one.
    let (high, low) = ((high << 1) | (low >> 127), low << 1);
    // Now `high` holds the coefficients of x^0 to x^127, and `low` those of x^128 on, which
    // must be brought down: x^128 is x^7 + x^2 + x + 1, and multiplying by x^n is a shift
    // *right* by n here. What those shifts push out is x^128 and up again, so it is added to
    // `low` first (it is at most 7 bits long, so once is enough).
    let low = low ^ (low << 127) ^ (low << 126) ^ (low << 121);
    high ^ low ^ (low >> 1) ^ (low >> 2) ^ (low >> 7)
}

/// GHASH (SP 800-38D, 6.4) over the additional data and the ciphertext, each padded to whole
/// blocks, then their lengths in bits.
fn ghash(h: u128, fast: bool, aad: &[u8], ct: &[u8]) -> u128 {
    let mul = |x, y| {
        if fast {
            // SAFETY: `fast` comes from an [`Aes`], which sets it only when the processor has
            // the instructions.
            unsafe { gf128_mul_fast(x, y) }
        } else {
            gf128_mul(x, y)
        }
    };
    let mut y = 0u128;
    for part in [aad, ct] {
        for chunk in part.chunks(16) {
            let mut b = [0u8; 16];
            b[..chunk.len()].copy_from_slice(chunk);
            y = mul(y ^ u128::from_be_bytes(b), h);
        }
    }
    let lengths = (u128::from(aad.len() as u64 * 8) << 64) | u128::from(ct.len() as u64 * 8);
    mul(y ^ lengths, h)
}

/// AES-GCM with a 12-byte nonce and a 16-byte tag, as TLS uses it.
pub struct AesGcm {
    aes: Aes,
    /// The hash key, E(K, 0). On the heap, as the round keys are.
    h: Box<u128>,
}

impl AesGcm {
    /// With a 16- or 32-byte key.
    pub fn new(key: &[u8]) -> Option<AesGcm> {
        Aes::new(key).map(Self::with)
    }

    /// The same, always in software: so that tests can compare the two.
    pub fn software(key: &[u8]) -> Option<AesGcm> {
        Aes::software(key).map(Self::with)
    }

    fn with(aes: Aes) -> AesGcm {
        let h = Box::new(u128::from_be_bytes(aes.encrypt_block(&[0; 16])));
        AesGcm { aes, h }
    }

    /// XORs `data` with the keystream from counter block `j0` + 1 on.
    fn ctr(&self, j0: &[u8; 16], data: &mut [u8]) {
        // Only the last 32 bits count, and wrap round (SP 800-38D, 6.2).
        const COUNT: u128 = 0xffff_ffff;
        let next = |c: u128| (c & !COUNT) | (c.wrapping_add(1) & COUNT);
        self.aes.xor_keystream(next(u128::from_be_bytes(*j0)), next, data);
    }

    fn tag(&self, j0: &[u8; 16], aad: &[u8], ct: &[u8]) -> [u8; 16] {
        let s = ghash(*self.h, self.aes.fast, aad, ct);
        (u128::from_be_bytes(self.aes.encrypt_block(j0)) ^ s).to_be_bytes()
    }

    /// The counter block J0 for a 12-byte nonce: the nonce, then 1.
    fn j0(nonce: &[u8; 12]) -> [u8; 16] {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        j0
    }

    /// The longest message, in bytes (SP 800-38D, 5.2.1.1): one byte more and the 32-bit block
    /// counter would come round again, and the keystream repeat.
    const LONGEST: u64 = (1 << 36) - 32;

    /// Encrypts `data` in place and answers the tag over it and `aad`. A nonce must never be
    /// used twice with one key. Panics if `data` is longer than GCM allows (64 GiB).
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
        assert!(data.len() as u64 <= Self::LONGEST, "too long a message for AES-GCM");
        let j0 = Self::j0(nonce);
        self.ctr(&j0, data);
        self.tag(&j0, aad, data)
    }

    /// Checks `tag` over `data` (the ciphertext) and `aad`, and only then decrypts `data` in
    /// place. Answers whether the tag was right; if it wasn't, `data` is left as it was, so
    /// nothing unauthenticated is ever handed on.
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], tag: &[u8; 16]) -> bool {
        if data.len() as u64 > Self::LONGEST {
            return false;
        }
        let j0 = Self::j0(nonce);
        let want = self.tag(&j0, aad, data);
        if !crate::poly1305::equal(&want, tag) {
            return false;
        }
        self.ctr(&j0, data);
        true
    }
}

/// With the hash key and one message, others can be forged; so it goes as the key itself does
/// (which `Aes` sees to).
impl Drop for AesGcm {
    fn drop(&mut self) {
        // SAFETY: a valid, aligned, exclusive reference to one `u128`; the volatile write only
        // stops the compiler leaving it out (see `wipe`).
        unsafe { core::ptr::write_volatile(&mut *self.h, 0) };
    }
}

// ---- AES-SIV-CMAC-256 (RFC 5297), for NTS (RFC 8915) ----------------------------------------

/// Doubling in GF(2^128) as CMAC and S2V define it (RFC 4493, 2.3; RFC 5297, 2.3): a shift
/// left, and 0x87 added if the top bit fell off, chosen by a mask.
fn dbl(x: u128) -> u128 {
    (x << 1) ^ (0x87 & wide_mask(x >> 127 == 1))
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

    /// The same, always in software: so that tests can compare the two.
    pub fn software(key: &[u8]) -> Option<AesSiv> {
        if key.len() != 32 {
            return None;
        }
        Some(AesSiv { mac: Aes::software(&key[..16])?, ctr: Aes::software(&key[16..])? })
    }

    /// The most pieces of associated data: S2V's proof covers 127 inputs, of which the plaintext
    /// is one (RFC 5297, 2.6 and 7).
    const MOST_PIECES: usize = 126;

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
        let q = v & !(1u128 << 63) & !(1u128 << 31);
        self.ctr.xor_keystream(q, |c| c.wrapping_add(1), data);
    }

    /// Encrypts `data` in place and answers the synthetic IV (the 16-byte tag), over `ad` (each
    /// piece of associated data, in order: NTS gives its nonce as the last) and `data`.
    /// Panics if there are more than 126 pieces.
    pub fn seal(&self, ad: &[&[u8]], data: &mut [u8]) -> [u8; 16] {
        assert!(ad.len() <= Self::MOST_PIECES, "too many pieces for AES-SIV");
        let v = self.s2v(ad, data);
        self.ctr(v, data);
        v.to_be_bytes()
    }

    /// Decrypts `data` in place and checks `iv` over it; if the check fails, `data` is zeroed
    /// (RFC 5297, 2.7, which must decrypt before it can check) and the answer is `false`.
    pub fn open(&self, ad: &[&[u8]], data: &mut [u8], iv: &[u8; 16]) -> bool {
        if ad.len() > Self::MOST_PIECES {
            wipe(data);
            return false;
        }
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
    //! For the tests: the S-box, checked against FIPS 197's table, and both multiplications.
    pub(crate) use super::{gf128_mul, gf128_mul_fast, sub_bytes};
}
