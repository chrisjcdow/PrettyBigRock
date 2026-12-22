// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Poly1305 and ChaCha20-Poly1305, from RFC 8439, sections 2.5 and 2.8.
//!
//! Encryption alone hides a message but doesn't stop someone changing it: flipping a bit of
//! ChaCha20's output flips the same bit of what is decrypted. A **message authentication code**
//! (MAC) is a short tag, worked out from the message and a secret key, that only the key's
//! holder can make: change one bit and the tag no longer matches. Poly1305 is one: it treats the
//! message as the coefficients of a polynomial and evaluates it at a secret point, modulo the
//! prime 2^130 - 5, then adds a second secret.
//!
//! **ChaCha20-Poly1305** puts the two together as an *AEAD* ("authenticated encryption with
//! associated data"): [`seal`] encrypts and appends a tag over the ciphertext and any extra
//! data sent in the clear ("associated data"); [`open`] checks the tag first and decrypts only
//! if it matches. A Poly1305 key must never be used twice, so each message's is made fresh from
//! ChaCha20 block 0 under its nonce.
//!
//! The arithmetic uses five 26-bit limbs and never branches on secret values; the tag is
//! compared in constant time.

use crate::chacha20;
use crate::hide::hidden;
use crate::wipe::wipe;

/// A Poly1305 computation: `r` (the point, "clamped" as the RFC says), `s` (added at the end),
/// and the accumulator `h`, each as 26-bit limbs.
struct Poly1305 {
    r: [u32; 5],
    s: [u32; 4],
    h: [u32; 5],
    buffer: [u8; 16],
    buffered: usize,
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

impl Poly1305 {
    fn new(key: &[u8; 32]) -> Poly1305 {
        // Clamping clears the bits RFC 8439 section 2.5.1 says must be zero.
        let r = [
            le32(&key[0..]) & 0x03ff_ffff,
            (le32(&key[3..]) >> 2) & 0x03ff_ff03,
            (le32(&key[6..]) >> 4) & 0x03ff_c0ff,
            (le32(&key[9..]) >> 6) & 0x03f0_3fff,
            (le32(&key[12..]) >> 8) & 0x000f_ffff,
        ];
        let s = [le32(&key[16..]), le32(&key[20..]), le32(&key[24..]), le32(&key[28..])];
        Poly1305 { r, s, h: [0; 5], buffer: [0; 16], buffered: 0 }
    }

    /// Adds one 16-byte block (with its high bit `hibit`: 1 << 24 for a full block, 0 for the
    /// padded last one) and multiplies by r, modulo 2^130 - 5.
    fn block(&mut self, m: &[u8; 16], hibit: u32) {
        let [r0, r1, r2, r3, r4] = self.r.map(u64::from);
        let (s1, s2, s3, s4) = (r1 * 5, r2 * 5, r3 * 5, r4 * 5);
        let mut h = self.h.map(u64::from);
        h[0] += u64::from(le32(&m[0..]) & 0x03ff_ffff);
        h[1] += u64::from((le32(&m[3..]) >> 2) & 0x03ff_ffff);
        h[2] += u64::from((le32(&m[6..]) >> 4) & 0x03ff_ffff);
        h[3] += u64::from((le32(&m[9..]) >> 6) & 0x03ff_ffff);
        h[4] += u64::from((le32(&m[12..]) >> 8) | hibit);
        // h * r, where a limb that would pass 2^130 wraps round times 5 (since 2^130 = 5).
        let d0 = h[0] * r0 + h[1] * s4 + h[2] * s3 + h[3] * s2 + h[4] * s1;
        let d1 = h[0] * r1 + h[1] * r0 + h[2] * s4 + h[3] * s3 + h[4] * s2;
        let d2 = h[0] * r2 + h[1] * r1 + h[2] * r0 + h[3] * s4 + h[4] * s3;
        let d3 = h[0] * r3 + h[1] * r2 + h[2] * r1 + h[3] * r0 + h[4] * s4;
        let d4 = h[0] * r4 + h[1] * r3 + h[2] * r2 + h[3] * r1 + h[4] * r0;
        // Carry back down to 26-bit limbs.
        let mut c = d0 >> 26;
        let mut h0 = d0 & 0x03ff_ffff;
        let d1 = d1 + c;
        c = d1 >> 26;
        let h1 = d1 & 0x03ff_ffff;
        let d2 = d2 + c;
        c = d2 >> 26;
        let h2 = d2 & 0x03ff_ffff;
        let d3 = d3 + c;
        c = d3 >> 26;
        let h3 = d3 & 0x03ff_ffff;
        let d4 = d4 + c;
        c = d4 >> 26;
        let h4 = d4 & 0x03ff_ffff;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x03ff_ffff;
        let h1 = h1 + c;
        self.h = [h0 as u32, h1 as u32, h2 as u32, h3 as u32, h4 as u32];
    }

    fn update(&mut self, mut data: &[u8]) {
        if self.buffered > 0 {
            let take = (16 - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered < 16 {
                return;
            }
            let b = self.buffer;
            self.block(&b, 1 << 24);
            self.buffered = 0;
        }
        let mut chunks = data.chunks_exact(16);
        for c in &mut chunks {
            let mut b = [0u8; 16];
            b.copy_from_slice(c);
            self.block(&b, 1 << 24);
        }
        let rest = chunks.remainder();
        self.buffer[..rest.len()].copy_from_slice(rest);
        self.buffered = rest.len();
    }

    fn finish(mut self) -> [u8; 16] {
        if self.buffered > 0 {
            // The last, short block: a 1 byte after it, then zeros, and no high bit.
            let mut b = [0u8; 16];
            b[..self.buffered].copy_from_slice(&self.buffer[..self.buffered]);
            b[self.buffered] = 1;
            self.block(&b, 0);
        }
        // Carry fully, then reduce modulo 2^130 - 5: work out h - p, and keep it if it didn't
        // go below zero, chosen with a mask rather than a branch.
        let mut h = self.h;
        let mut c = h[1] >> 26;
        h[1] &= 0x03ff_ffff;
        for limb in &mut h[2..5] {
            *limb += c;
            c = *limb >> 26;
            *limb &= 0x03ff_ffff;
        }
        h[0] += c * 5;
        c = h[0] >> 26;
        h[0] &= 0x03ff_ffff;
        h[1] += c;
        let mut g = [0u32; 5];
        let mut carry = 5u32;
        for i in 0..4 {
            let v = h[i].wrapping_add(carry);
            carry = v >> 26;
            g[i] = v & 0x03ff_ffff;
        }
        // The top limb keeps its carry: subtracting 2^26 from it is subtracting 2^130.
        g[4] = h[4].wrapping_add(carry).wrapping_sub(1 << 26);
        // If g didn't go negative (its top bit clear), h >= p: use g.
        let keep_g = (hidden(u64::from(g[4] >> 31)) as u32).wrapping_sub(1);
        for i in 0..5 {
            h[i] = (h[i] & !keep_g) | (g[i] & keep_g);
        }
        // h as 128 bits, plus s, modulo 2^128.
        let h0 = (h[0] | (h[1] << 26)) as u64;
        let h1 = ((h[1] >> 6) | (h[2] << 20)) as u64;
        let h2 = ((h[2] >> 12) | (h[3] << 14)) as u64;
        let h3 = ((h[3] >> 18) | (h[4] << 8)) as u64;
        let mut f = h0 + u64::from(self.s[0]);
        let t0 = f as u32;
        f = h1 + u64::from(self.s[1]) + (f >> 32);
        let t1 = f as u32;
        f = h2 + u64::from(self.s[2]) + (f >> 32);
        let t2 = f as u32;
        f = h3 + u64::from(self.s[3]) + (f >> 32);
        let t3 = f as u32;
        let mut tag = [0u8; 16];
        for (i, t) in [t0, t1, t2, t3].iter().enumerate() {
            tag[i * 4..i * 4 + 4].copy_from_slice(&t.to_le_bytes());
        }
        crate::wipe::wipe_u32(&mut self.r);
        crate::wipe::wipe_u32(&mut self.s);
        crate::wipe::wipe_u32(&mut self.h);
        tag
    }
}

/// The Poly1305 tag of `message` under the one-time `key` (RFC 8439, section 2.5).
pub fn poly1305(key: &[u8; 32], message: &[u8]) -> [u8; 16] {
    let mut p = Poly1305::new(key);
    p.update(message);
    p.finish()
}

/// Whether `a` and `b` are equal, taking the same time whatever they hold (a comparison that
/// stopped at the first difference would tell an attacker how many bytes of a forged tag were
/// right).
pub fn equal(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    // Hidden, so that the compiler can't turn the loop back into one that stops early.
    hidden(u64::from(diff)) == 0
}

/// The tag over `aad` and `ciphertext` (RFC 8439, section 2.8): each padded to 16 bytes, then
/// both lengths.
fn tag(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let mut otk = [0u8; 32];
    let mut block0 = chacha20::block(key, 0, nonce);
    otk.copy_from_slice(&block0[..32]);
    wipe(&mut block0);
    let mut p = Poly1305::new(&otk);
    wipe(&mut otk);
    let zeros = [0u8; 16];
    p.update(aad);
    p.update(&zeros[..(16 - aad.len() % 16) % 16]);
    p.update(ciphertext);
    p.update(&zeros[..(16 - ciphertext.len() % 16) % 16]);
    p.update(&(aad.len() as u64).to_le_bytes());
    p.update(&(ciphertext.len() as u64).to_le_bytes());
    p.finish()
}

/// Encrypts `data` in place with ChaCha20-Poly1305 under `key` and `nonce` (which must never
/// be used twice with the same key), and answers the 16-byte tag over it and `aad`.
pub fn seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
    chacha20::xor(key, 1, nonce, data);
    tag(key, nonce, aad, data)
}

/// Checks `tag` over `aad` and the ciphertext `data`, and only if it matches decrypts `data` in
/// place and answers `true`. If it doesn't match, `data` is left as it was and nothing is
/// decrypted.
pub fn open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    data: &mut [u8],
    tag_in: &[u8; 16],
) -> bool {
    let mut want = tag(key, nonce, aad, data);
    let ok = equal(&want, tag_in);
    wipe(&mut want);
    if ok {
        chacha20::xor(key, 1, nonce, data);
    }
    ok
}
