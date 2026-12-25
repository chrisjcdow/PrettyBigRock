// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Ed25519 signatures, from RFC 8032 (section 5.1).
//!
//! A **digital signature** lets the holder of a private key prove a message is theirs: anyone
//! with the matching public key can check it, nobody without the private key can make one,
//! and changing a single bit of the message makes the signature fail. PrettyBigRock's releases
//! carry one (note 0042), and so do the certificates TLS checks.
//!
//! Ed25519 does its arithmetic on an *elliptic curve* (a twisted Edwards curve) over the
//! numbers modulo the prime p = 2^255 - 19. Points on the curve can be added, and adding a
//! point to itself n times ("multiplying" it by n) is easy, but working back from the result
//! to n is a problem nobody knows how to solve on an ordinary computer. A private key is such
//! a number; its public key is the base point B multiplied by it.
//!
//! - **Numbers modulo p** are `field25519`'s, on fiat-crypto's proven arithmetic (note 0039,
//!   Changes, 18 December 2026). Every operation takes the same time whatever the numbers are:
//!   no branches or memory look-ups depend on them. Choices between two values use masks.
//! - **Points** are kept in *extended coordinates* (X, Y, Z, T, with x = X/Z, y = Y/Z, xy = T/Z),
//!   added with one formula that works for every pair of points, doubling included.
//! - **Scalars** (numbers modulo the group's order L) are reduced by repeated conditional
//!   subtraction, also without branches.
//!
//! Signing touches the secret key, so it is constant-time throughout. Checking a signature
//! only touches public values, but uses the same code. Checking is strict: a signature whose S
//! isn't below L, or whose points aren't encoded the one canonical way, is refused, so that no
//! signature can be changed into a second valid one for the same message. So is a public key or
//! an R of *small order* (one of the eight points that become the identity when multiplied by the
//! curve's cofactor, 8): with such a key a signature can be made that checks for every message
//! (Wycheproof's "universal forgery" case), so no honest key is one, and none is taken.

use crate::field25519::Fe;
use crate::hide::hidden;
use crate::sha2::Sha512;
use crate::wipe::{Secret, clearing_stack, wipe, wipe_u64};

/// d, the curve's constant: -121665/121666 modulo p (worked out with Python, and checked by the
/// tests, which would all fail with a wrong one).
const D: Fe = Fe::from_limbs([
    0x34dca135978a3,
    0x1a8283b156ebd,
    0x5e7a26001c029,
    0x739c663a03cbb,
    0x52036cee2b6ff,
]);
/// 2d.
const D2: Fe = Fe::from_limbs([
    0x69b9426b2f159,
    0x35050762add7a,
    0x3cf44c0038052,
    0x6738cc7407977,
    0x2406d9dc56dff,
]);
/// A square root of -1 modulo p.
const SQRT_M1: Fe = Fe::from_limbs([
    0x61b274a0ea0b0,
    0x0d5a5fc8f189d,
    0x7ef5e9cbd0c60,
    0x78595a6804c9e,
    0x2b8324804fc1d,
]);
/// The base point B: y = 4/5, x even (RFC 8032, section 5.1).
const B: Point = Point {
    x: Fe::from_limbs([
        0x62d608f25d51a,
        0x412a4b4f6592a,
        0x75b7171a4b31d,
        0x1ff60527118fe,
        0x216936d3cd6e5,
    ]),
    y: Fe::from_limbs([
        0x6666666666658,
        0x4cccccccccccc,
        0x1999999999999,
        0x3333333333333,
        0x6666666666666,
    ]),
    z: Fe::ONE,
    t: Fe::from_limbs([
        0x68ab3a5b7dda3,
        0x00eea2a5eadbb,
        0x2af8df483c27e,
        0x332b375274732,
        0x67875f0fd78b7,
    ]),
};

/// A point on the curve, in extended coordinates.
#[derive(Clone, Copy)]
struct Point {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

impl Point {
    const IDENTITY: Point = Point { x: Fe::ZERO, y: Fe::ONE, z: Fe::ONE, t: Fe::ZERO };

    /// self + o: the complete formula for a = -1 ("add-2008-hwcd-3"), right for every pair,
    /// doubling included.
    fn add(self, o: Point) -> Point {
        let a = self.y.sub(self.x).mul(o.y.sub(o.x));
        let b = self.y.add(self.x).mul(o.y.add(o.x));
        let c = self.t.mul(D2).mul(o.t);
        let d = self.z.add(self.z).mul(o.z);
        let e = b.sub(a);
        let f = d.sub(c);
        let g = d.add(c);
        let h = b.add(a);
        Point { x: e.mul(f), y: g.mul(h), t: e.mul(h), z: f.mul(g) }
    }

    fn neg(self) -> Point {
        Point { x: self.x.neg(), y: self.y, z: self.z, t: self.t.neg() }
    }

    fn select(a: Point, b: Point, choose: bool) -> Point {
        Point {
            x: Fe::select(a.x, b.x, choose),
            y: Fe::select(a.y, b.y, choose),
            z: Fe::select(a.z, b.z, choose),
            t: Fe::select(a.t, b.t, choose),
        }
    }

    /// [n]self, for a 256-bit little-endian `n`: one doubling and one addition per bit, the
    /// addition always made and kept or not by a mask, so the time is the same for every `n`.
    fn mul(self, n: &[u8]) -> Point {
        let mut r = Point::IDENTITY;
        for i in (0..256).rev() {
            r = r.add(r);
            let bit = (n[i / 8] >> (i % 8)) & 1 == 1;
            r = Point::select(r, r.add(self), bit);
        }
        r
    }

    /// Whether 8 × this point is the identity: one of the curve's eight points of small order.
    fn is_small_order(self) -> bool {
        let p2 = self.add(self);
        let p4 = p2.add(p2);
        let p8 = p4.add(p4);
        // The identity is x = 0, y = 1.
        let mut identity = [0u8; 32];
        identity[0] = 1;
        p8.encode() == identity
    }

    /// The 32-byte encoding: y, with the top bit holding x's "sign" (RFC 8032, section 5.1.2).
    fn encode(self) -> [u8; 32] {
        let zi = self.z.invert();
        let x = self.x.mul(zi);
        let y = self.y.mul(zi);
        let mut out = y.to_bytes();
        out[31] |= u8::from(x.is_negative()) << 7;
        out
    }

    /// A point from its encoding (RFC 8032, section 5.1.3), refusing anything not encoded the
    /// one canonical way or not on the curve.
    fn decode(b: &[u8; 32]) -> Option<Point> {
        let (y, canonical) = Fe::from_bytes(b);
        if !canonical {
            return None;
        }
        let sign = b[31] >> 7 == 1;
        // x^2 = (y^2 - 1) / (d y^2 + 1) = u / v.
        let y2 = y.square();
        let u = y2.sub(Fe::ONE);
        let v = D.mul(y2).add(Fe::ONE);
        let v3 = v.square().mul(v);
        let v7 = v3.square().mul(v);
        let mut x = u.mul(v3).mul(u.mul(v7).pow_p58());
        let vx2 = v.mul(x.square());
        if vx2.equals(u) {
            // x is a root.
        } else if vx2.equals(u.neg()) {
            x = x.mul(SQRT_M1);
        } else {
            return None;
        }
        if x.is_zero() && sign {
            return None;
        }
        if x.is_negative() != sign {
            x = x.neg();
        }
        Some(Point { x, y, z: Fe::ONE, t: x.mul(y) })
    }
}

// ---- Scalars modulo L, the order of the base point ------------------------------------------

/// L = 2^252 + 27742317777372353535851937790883648493, as 64-bit words, least significant first.
const L: [u64; 4] = [0x5812631a5cf5d3ed, 0x14def9dea2f79cd6, 0, 0x1000000000000000];

/// `x` (a little-endian number of up to 512 bits) reduced modulo L, as 32 bytes. For each shift
/// of L from the highest down, L is subtracted if that doesn't go below zero, the choice made
/// with a mask: the same steps whatever `x` is. The answer goes straight into `out`, and nothing
/// on the way is left behind: `x` may be a secret, or give one away. It starts at L << 259, the highest shift that
/// still fits in 512 bits; since L > 2^252, twice that is more than any `x`, which is what long
/// division needs.
fn reduce(x: &[u64; 8], out: &mut [u8]) {
    let mut r = *x;
    let mut d = [0u64; 8];
    for shift in (0..=259).rev() {
        // L << shift, as 8 words.
        let mut s = [0u64; 8];
        let (words, bits) = (shift / 64, shift % 64);
        for i in 0..4 {
            let lo = L[i] << bits;
            let hi = if bits == 0 { 0 } else { L[i] >> (64 - bits) };
            if i + words < 8 {
                s[i + words] |= lo;
            }
            if i + words + 1 < 8 {
                s[i + words + 1] |= hi;
            }
        }
        // d = r - s, and whether it went below zero.
        let mut borrow = 0u64;
        for i in 0..8 {
            let (v1, b1) = r[i].overflowing_sub(s[i]);
            let (v2, b2) = v1.overflowing_sub(borrow);
            d[i] = v2;
            borrow = u64::from(b1 | b2);
        }
        // All ones if there was no borrow: take d. (Without `hidden` the compiler made this a
        // branch, and the timing tests could see it: what is reduced here is a signature's
        // one-time secret, a few bits of which, from many signatures, give away the key.)
        let keep = hidden(borrow).wrapping_sub(1);
        for i in 0..8 {
            r[i] = (r[i] & !keep) | (d[i] & keep);
        }
    }
    for i in 0..4 {
        out[i * 8..i * 8 + 8].copy_from_slice(&r[i].to_le_bytes());
    }
    wipe_u64(&mut r);
    wipe_u64(&mut d);
}

/// A little-endian number as words, into `w` (the rest zeros).
fn words(b: &[u8], w: &mut [u64; 8]) {
    w.fill(0);
    for (i, chunk) in b.chunks(8).enumerate() {
        let mut x = [0u8; 8];
        x[..chunk.len()].copy_from_slice(chunk);
        w[i] = u64::from_le_bytes(x);
    }
}

/// The SHA-512 hash `h` modulo L, into `out`. A signature's one-time secret is made this way.
fn hash_mod_l(h: &mut Sha512, out: &mut [u8]) {
    let mut digest = h.finish();
    let mut w = [0; 8];
    words(&digest, &mut w);
    reduce(&w, out);
    wipe_u64(&mut w);
    wipe(&mut digest);
}

/// (a * b + c) modulo L, for 32-byte little-endian scalars, into `out`.
fn mul_add(a: &[u8], b: &[u8], c: &[u8], out: &mut [u8]) {
    let (mut aw, mut bw, mut cw) = ([0; 8], [0; 8], [0; 8]);
    words(a, &mut aw);
    words(b, &mut bw);
    words(c, &mut cw);
    let (a, b, c) = (&aw, &bw, &cw);
    let mut r = [0u64; 8];
    for i in 0..4 {
        let mut carry = 0u128;
        for j in 0..4 {
            let v = u128::from(r[i + j]) + u128::from(a[i]) * u128::from(b[j]) + carry;
            r[i + j] = v as u64;
            carry = v >> 64;
        }
        r[i + 4] = carry as u64;
    }
    let mut carry = 0u128;
    for i in 0..8 {
        let v = u128::from(r[i]) + u128::from(c[i]) + carry;
        r[i] = v as u64;
        carry = v >> 64;
    }
    reduce(&r, out);
    // (Before it is reduced, this gives the private key away to whoever has the signature.)
    for w in [&mut r, &mut aw, &mut bw, &mut cw] {
        wipe_u64(w);
    }
}

/// Whether the 32-byte scalar is below L (the canonical S of a signature).
fn below_l(s: &[u8; 32]) -> bool {
    let mut w = [0; 8];
    words(s, &mut w);
    for i in (0..4).rev() {
        if w[i] != L[i] {
            return w[i] < L[i];
        }
    }
    false
}

// ---- Keys and signatures --------------------------------------------------------------------

/// A private key: the 32-byte seed it is made from, wiped when dropped. It can't be printed.
pub struct SecretKey {
    seed: Secret,
}

/// The scalar (the first 32 bytes) and the prefix (the rest) that RFC 8032 derives from a seed
/// (section 5.1.5).
fn expand(seed: &[u8]) -> Secret {
    let mut digest = Sha512::digest(seed);
    let mut h = Secret::copy_of(&digest);
    wipe(&mut digest);
    h[0] &= 248;
    h[31] &= 127;
    h[31] |= 64;
    h
}

impl SecretKey {
    /// The key made from a 32-byte seed (which should come from `random`, note 0036).
    pub fn from_seed(seed: &[u8; 32]) -> SecretKey {
        SecretKey { seed: Secret::copy_of(seed) }
    }

    /// The seed, for keeping the key (locked, note 0042): handle with care.
    pub fn seed(&self) -> &[u8; 32] {
        self.seed.first_chunk().expect("made this long")
    }

    /// The public key that checks this key's signatures.
    pub fn public(&self) -> [u8; 32] {
        clearing_stack::<4096, _>(|| B.mul(&expand(&self.seed)[..32]).encode())
    }

    /// The 64-byte signature of `message` (RFC 8032, section 5.1.6). Ed25519 needs no random
    /// numbers to sign: the same key and message always give the same signature.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        clearing_stack::<8192, _>(|| self.sign_with(message))
    }

    fn sign_with(&self, message: &[u8]) -> [u8; 64] {
        let secret = expand(&self.seed);
        let (a, prefix) = secret.split_at(32);
        let public = B.mul(a).encode();
        let mut h = Sha512::new();
        h.update(prefix);
        h.update(message);
        let mut r = Secret::zeros(32);
        hash_mod_l(&mut h, &mut r);
        let big_r = B.mul(&r).encode();
        let mut h = Sha512::new();
        h.update(&big_r);
        h.update(&public);
        h.update(message);
        let mut k = [0; 32];
        hash_mod_l(&mut h, &mut k);
        let mut sig = [0u8; 64];
        sig[..32].copy_from_slice(&big_r);
        mul_add(&k, a, &r, &mut sig[32..]);
        sig
    }
}

/// Whether `signature` is `public`'s signature of `message` (RFC 8032, section 5.1.7), checked
/// strictly: S must be below L, and the public key and R must be canonical encodings of points
/// on the curve, and not of small order; then [S]B must equal R + [k]A, with k reduced modulo L.
/// (That is RFC 8032's equation without its factor of 8. The two differ only for a key or an R
/// with a small-order part added, which only the key's own owner could make; every signature
/// made as the RFC says passes both.)
pub fn verify(public: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let Some(a) = Point::decode(public) else { return false };
    let mut r_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&signature[..32]);
    let mut s = [0u8; 32];
    s.copy_from_slice(&signature[32..]);
    let Some(r) = Point::decode(&r_bytes) else { return false };
    if !below_l(&s) || a.is_small_order() || r.is_small_order() {
        return false;
    }
    let mut h = Sha512::new();
    h.update(&r_bytes);
    h.update(public);
    h.update(message);
    let mut k = [0; 32];
    hash_mod_l(&mut h, &mut k);
    // [S]B - [k]A must be R.
    let check = B.mul(&s).add(a.mul(&k).neg());
    crate::poly1305::equal(&check.encode(), &r_bytes)
}
