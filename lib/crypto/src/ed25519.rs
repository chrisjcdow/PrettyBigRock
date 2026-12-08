// SPDX-License-Identifier: GPL-3.0-or-later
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
//! - **Numbers modulo p** ([`Fe`]) are kept as five 51-bit pieces ("limbs"), so products fit in
//!   128 bits. Every operation takes the same time whatever the numbers are: no branches or
//!   memory look-ups depend on them. Choices between two values are made with masks.
//! - **Points** are kept in *extended coordinates* (X, Y, Z, T, with x = X/Z, y = Y/Z, xy = T/Z),
//!   added with one formula that works for every pair of points, doubling included.
//! - **Scalars** (numbers modulo the group's order L) are reduced by repeated conditional
//!   subtraction, also without branches.
//!
//! Signing touches the secret key, so it is constant-time throughout. Checking a signature
//! only touches public values, but uses the same code. Checking is strict: a signature whose S
//! isn't below L, or whose points aren't encoded the one canonical way, is refused, so that no
//! signature can be changed into a second valid one for the same message.

use crate::sha2::Sha512;
use crate::wipe::wipe;

/// A number modulo p = 2^255 - 19, as five 51-bit limbs (least significant first), each
/// usually a little under 2^52 between reductions.
#[derive(Clone, Copy)]
struct Fe([u64; 5]);

const MASK51: u64 = (1 << 51) - 1;

/// d, the curve's constant: -121665/121666 modulo p (worked out with Python, and checked by the
/// tests, which would all fail with a wrong one).
const D: Fe =
    Fe([0x34dca135978a3, 0x1a8283b156ebd, 0x5e7a26001c029, 0x739c663a03cbb, 0x52036cee2b6ff]);
/// 2d.
const D2: Fe =
    Fe([0x69b9426b2f159, 0x35050762add7a, 0x3cf44c0038052, 0x6738cc7407977, 0x2406d9dc56dff]);
/// A square root of -1 modulo p.
const SQRT_M1: Fe =
    Fe([0x61b274a0ea0b0, 0x0d5a5fc8f189d, 0x7ef5e9cbd0c60, 0x78595a6804c9e, 0x2b8324804fc1d]);
/// The base point B: y = 4/5, x even (RFC 8032, section 5.1).
const B: Point = Point {
    x: Fe([0x62d608f25d51a, 0x412a4b4f6592a, 0x75b7171a4b31d, 0x1ff60527118fe, 0x216936d3cd6e5]),
    y: Fe([0x6666666666658, 0x4cccccccccccc, 0x1999999999999, 0x3333333333333, 0x6666666666666]),
    z: Fe::ONE,
    t: Fe([0x68ab3a5b7dda3, 0x00eea2a5eadbb, 0x2af8df483c27e, 0x332b375274732, 0x67875f0fd78b7]),
};

impl Fe {
    const ZERO: Fe = Fe([0; 5]);
    const ONE: Fe = Fe([1, 0, 0, 0, 0]);

    /// From 32 little-endian bytes, ignoring the top bit. Also says whether the number was
    /// below p (the canonical encoding).
    fn from_bytes(b: &[u8; 32]) -> (Fe, bool) {
        let word = |i: usize| {
            let mut w = [0u8; 8];
            w.copy_from_slice(&b[i..i + 8]);
            u64::from_le_bytes(w)
        };
        let fe = Fe([
            word(0) & MASK51,
            (word(6) >> 3) & MASK51,
            (word(12) >> 6) & MASK51,
            (word(19) >> 1) & MASK51,
            (word(24) >> 12) & MASK51,
        ]);
        let mut top_cleared = *b;
        top_cleared[31] &= 0x7f;
        let canonical = fe.to_bytes() == top_cleared;
        (fe, canonical)
    }

    /// Carries every limb down to 51 bits (the value may still be up to p + a little).
    fn carry(self) -> Fe {
        let mut l = self.0;
        for _ in 0..2 {
            let c0 = l[0] >> 51;
            let c1 = l[1] >> 51;
            let c2 = l[2] >> 51;
            let c3 = l[3] >> 51;
            let c4 = l[4] >> 51;
            l[0] = (l[0] & MASK51) + c4 * 19;
            l[1] = (l[1] & MASK51) + c0;
            l[2] = (l[2] & MASK51) + c1;
            l[3] = (l[3] & MASK51) + c2;
            l[4] = (l[4] & MASK51) + c3;
        }
        Fe(l)
    }

    /// The canonical 32 bytes: fully reduced below p.
    fn to_bytes(self) -> [u8; 32] {
        let mut l = self.carry().0;
        // Subtract p if the value is p or more: q is 1 exactly then (worked out by adding 19 and
        // seeing whether it carries past 2^255).
        let mut q = (l[0] + 19) >> 51;
        q = (l[1] + q) >> 51;
        q = (l[2] + q) >> 51;
        q = (l[3] + q) >> 51;
        q = (l[4] + q) >> 51;
        l[0] += 19 * q;
        l[1] += l[0] >> 51;
        l[0] &= MASK51;
        l[2] += l[1] >> 51;
        l[1] &= MASK51;
        l[3] += l[2] >> 51;
        l[2] &= MASK51;
        l[4] += l[3] >> 51;
        l[3] &= MASK51;
        l[4] &= MASK51;
        let mut out = [0u8; 32];
        let words = [
            l[0] | l[1] << 51,
            l[1] >> 13 | l[2] << 38,
            l[2] >> 26 | l[3] << 25,
            l[3] >> 39 | l[4] << 12,
        ];
        for (i, w) in words.iter().enumerate() {
            out[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        out
    }

    fn add(self, o: Fe) -> Fe {
        let mut r = [0u64; 5];
        for (i, v) in r.iter_mut().enumerate() {
            *v = self.0[i] + o.0[i];
        }
        Fe(r).carry()
    }

    /// self - o: 4p is added first, so no limb goes below zero.
    fn sub(self, o: Fe) -> Fe {
        const FOUR_P: [u64; 5] = [
            0x1f_ffff_ffff_ffb4,
            0x1f_ffff_ffff_fffc,
            0x1f_ffff_ffff_fffc,
            0x1f_ffff_ffff_fffc,
            0x1f_ffff_ffff_fffc,
        ];
        let mut r = [0u64; 5];
        for (i, v) in r.iter_mut().enumerate() {
            *v = self.0[i] + FOUR_P[i] - o.0[i];
        }
        Fe(r).carry()
    }

    fn neg(self) -> Fe {
        Fe::ZERO.sub(self)
    }

    fn mul(self, o: Fe) -> Fe {
        let a = self.0.map(u128::from);
        let b = o.0.map(u128::from);
        // A limb product that passes 2^255 comes back round times 19 (since 2^255 = 19 mod p).
        let b19 = [b[0], b[1] * 19, b[2] * 19, b[3] * 19, b[4] * 19];
        let r0 = a[0] * b[0] + a[1] * b19[4] + a[2] * b19[3] + a[3] * b19[2] + a[4] * b19[1];
        let r1 = a[0] * b[1] + a[1] * b[0] + a[2] * b19[4] + a[3] * b19[3] + a[4] * b19[2];
        let r2 = a[0] * b[2] + a[1] * b[1] + a[2] * b[0] + a[3] * b19[4] + a[4] * b19[3];
        let r3 = a[0] * b[3] + a[1] * b[2] + a[2] * b[1] + a[3] * b[0] + a[4] * b19[4];
        let r4 = a[0] * b[4] + a[1] * b[3] + a[2] * b[2] + a[3] * b[1] + a[4] * b[0];
        let m = u128::from(MASK51);
        let c = r0 >> 51;
        let r1 = r1 + c;
        let c1 = r1 >> 51;
        let r2 = r2 + c1;
        let c2 = r2 >> 51;
        let r3 = r3 + c2;
        let c3 = r3 >> 51;
        let r4 = r4 + c3;
        let c4 = r4 >> 51;
        let l0 = (r0 & m) + c4 * 19;
        Fe([l0 as u64, (r1 & m) as u64, (r2 & m) as u64, (r3 & m) as u64, (r4 & m) as u64]).carry()
    }

    fn square(self) -> Fe {
        self.mul(self)
    }

    /// self^(2^k).
    fn pow2k(self, k: u32) -> Fe {
        let mut r = self;
        for _ in 0..k {
            r = r.square();
        }
        r
    }

    /// (self^(2^250 - 1), self^11): the shared start of inversion and square roots, the
    /// standard addition chain.
    fn pow22501(self) -> (Fe, Fe) {
        let t0 = self.square(); // 2
        let t1 = t0.square().square(); // 8
        let t1 = self.mul(t1); // 9
        let t0 = t0.mul(t1); // 11
        let t2 = t0.square(); // 22
        let t1 = t1.mul(t2); // 31 = 2^5 - 1
        let t2 = t1.pow2k(5).mul(t1); // 2^10 - 1
        let t3 = t2.pow2k(10).mul(t2); // 2^20 - 1
        let t3 = t3.pow2k(20).mul(t3); // 2^40 - 1
        let t3 = t3.pow2k(10).mul(t2); // 2^50 - 1
        let t4 = t3.pow2k(50).mul(t3); // 2^100 - 1
        let t4 = t4.pow2k(100).mul(t4); // 2^200 - 1
        let t4 = t4.pow2k(50).mul(t3); // 2^250 - 1
        (t4, t0)
    }

    /// 1/self, as self^(p-2) (0 for 0).
    fn invert(self) -> Fe {
        let (t, eleven) = self.pow22501();
        t.pow2k(5).mul(eleven) // 2^255 - 21 = p - 2
    }

    /// self^((p-5)/8), used to take square roots.
    fn pow_p58(self) -> Fe {
        let (t, _) = self.pow22501();
        t.pow2k(2).mul(self) // 2^252 - 3 = (p - 5) / 8
    }

    fn is_zero(self) -> bool {
        self.to_bytes().iter().fold(0u8, |a, b| a | b) == 0
    }

    /// The low bit of the canonical value: RFC 8032's "negative".
    fn is_negative(self) -> bool {
        self.to_bytes()[0] & 1 == 1
    }

    fn equals(self, o: Fe) -> bool {
        crate::poly1305::equal(&self.to_bytes(), &o.to_bytes())
    }

    /// `b` if `choose`, else `a`, with no branch.
    fn select(a: Fe, b: Fe, choose: bool) -> Fe {
        let mask = 0u64.wrapping_sub(u64::from(choose));
        let mut r = [0u64; 5];
        for (i, v) in r.iter_mut().enumerate() {
            *v = (a.0[i] & !mask) | (b.0[i] & mask);
        }
        Fe(r)
    }
}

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
    fn mul(self, n: &[u8; 32]) -> Point {
        let mut r = Point::IDENTITY;
        for i in (0..256).rev() {
            r = r.add(r);
            let bit = (n[i / 8] >> (i % 8)) & 1 == 1;
            r = Point::select(r, r.add(self), bit);
        }
        r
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
/// with a mask: the same steps whatever `x` is. It starts at L << 259, the highest shift that
/// still fits in 512 bits; since L > 2^252, twice that is more than any `x`, which is what long
/// division needs.
fn reduce(x: &[u64; 8]) -> [u8; 32] {
    let mut r = *x;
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
        let mut d = [0u64; 8];
        let mut borrow = 0u64;
        for i in 0..8 {
            let (v1, b1) = r[i].overflowing_sub(s[i]);
            let (v2, b2) = v1.overflowing_sub(borrow);
            d[i] = v2;
            borrow = u64::from(b1 | b2);
        }
        let keep = borrow.wrapping_sub(1); // all ones if no borrow: take d
        for i in 0..8 {
            r[i] = (r[i] & !keep) | (d[i] & keep);
        }
    }
    let mut out = [0u8; 32];
    for i in 0..4 {
        out[i * 8..i * 8 + 8].copy_from_slice(&r[i].to_le_bytes());
    }
    out
}

fn words(b: &[u8]) -> [u64; 8] {
    let mut w = [0u64; 8];
    for (i, chunk) in b.chunks(8).enumerate() {
        let mut x = [0u8; 8];
        x[..chunk.len()].copy_from_slice(chunk);
        w[i] = u64::from_le_bytes(x);
    }
    w
}

/// (a * b + c) modulo L, for 32-byte little-endian scalars.
fn mul_add(a: &[u8; 32], b: &[u8; 32], c: &[u8; 32]) -> [u8; 32] {
    let (a, b, c) = (words(a), words(b), words(c));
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
    reduce(&r)
}

/// Whether the 32-byte scalar is below L (the canonical S of a signature).
fn below_l(s: &[u8; 32]) -> bool {
    let w = words(s);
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
    seed: [u8; 32],
}

impl Drop for SecretKey {
    fn drop(&mut self) {
        wipe(&mut self.seed);
    }
}

/// The scalar and the prefix RFC 8032 derives from a seed (section 5.1.5).
fn expand(seed: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let mut h = Sha512::digest(seed);
    let mut a = [0u8; 32];
    a.copy_from_slice(&h[..32]);
    a[0] &= 248;
    a[31] &= 127;
    a[31] |= 64;
    let mut prefix = [0u8; 32];
    prefix.copy_from_slice(&h[32..]);
    wipe(&mut h);
    (a, prefix)
}

impl SecretKey {
    /// The key made from a 32-byte seed (which should come from `random`, note 0036).
    pub fn from_seed(seed: &[u8; 32]) -> SecretKey {
        SecretKey { seed: *seed }
    }

    /// The seed, for keeping the key (locked, note 0042): handle with care.
    pub fn seed(&self) -> &[u8; 32] {
        &self.seed
    }

    /// The public key that checks this key's signatures.
    pub fn public(&self) -> [u8; 32] {
        let (mut a, mut prefix) = expand(&self.seed);
        let public = B.mul(&a).encode();
        wipe(&mut a);
        wipe(&mut prefix);
        public
    }

    /// The 64-byte signature of `message` (RFC 8032, section 5.1.6). Ed25519 needs no random
    /// numbers to sign: the same key and message always give the same signature.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        let (mut a, mut prefix) = expand(&self.seed);
        let public = B.mul(&a).encode();
        let mut h = Sha512::new();
        h.update(&prefix);
        h.update(message);
        let mut r = reduce(&words(&h.finish()));
        let big_r = B.mul(&r).encode();
        let mut h = Sha512::new();
        h.update(&big_r);
        h.update(&public);
        h.update(message);
        let k = reduce(&words(&h.finish()));
        let s = mul_add(&k, &a, &r);
        let mut sig = [0u8; 64];
        sig[..32].copy_from_slice(&big_r);
        sig[32..].copy_from_slice(&s);
        wipe(&mut a);
        wipe(&mut prefix);
        wipe(&mut r);
        sig
    }
}

/// Whether `signature` is `public`'s signature of `message` (RFC 8032, section 5.1.7), checked
/// strictly: S must be below L, and the public key and R must be canonical encodings of points
/// on the curve; then [S]B must equal R + [k]A exactly.
pub fn verify(public: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let Some(a) = Point::decode(public) else { return false };
    let mut r_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&signature[..32]);
    let mut s = [0u8; 32];
    s.copy_from_slice(&signature[32..]);
    if !below_l(&s) || Point::decode(&r_bytes).is_none() {
        return false;
    }
    let mut h = Sha512::new();
    h.update(&r_bytes);
    h.update(public);
    h.update(message);
    let k = reduce(&words(&h.finish()));
    // [S]B - [k]A must be R.
    let check = B.mul(&s).add(a.mul(&k).neg());
    crate::poly1305::equal(&check.encode(), &r_bytes)
}
