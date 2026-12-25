// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! The NIST curves P-256 and P-384 (FIPS 186-5, SP 800-186): key agreement (ECDH, SP 800-56A)
//! and checking ECDSA signatures (FIPS 186-5, section 6.4.2), for TLS and certificates (note
//! 0039, section 1).
//!
//! Both curves are y² = x³ − 3x + b over the numbers modulo a prime p, and the same code serves
//! both: it is written once over the [`Field`] trait, and [`p256`] and [`p384`] fill in the
//! numbers. Their arithmetic is fiat-crypto's proven code (`fiat`; note 0039, Changes, 18
//! December 2026), in **Montgomery form**: each number x is kept as x × R modulo the prime
//! (R = 2^256 or 2^384), which turns the slow "modulo" step of every multiplication into shifts
//! and additions. Numbers are converted in and out at the edges, from and to big-endian bytes,
//! the order these standards write them in.
//!
//! Points are kept in **projective coordinates** (X : Y : Z, with x = X/Z and y = Y/Z), so no
//! division is needed until the end, and added with the **complete formulas** of Renes,
//! Costello and Batina (2016, algorithm 4 for a = −3): one formula that is right for every pair
//! of points, the same point twice and the point at infinity included, with no special cases
//! to branch on. Multiplying a point by a secret number (ECDH) adds and doubles for every bit,
//! choosing the result by masks, so it takes the same time whatever the number.
//!
//! Every point that arrives from outside is checked to be on the curve before anything is
//! done with it; a point that isn't would let the other side learn about our key.

/// Numbers modulo a prime, as fiat-crypto gives them for one curve's field or group order.
pub(crate) trait Field: Copy {
    /// How many bytes a number takes (32 or 48).
    const LEN: usize;
    /// The modulus, big-endian (odd, and its last byte at least 2, as all four are).
    const MODULUS: &'static [u8];
    /// From `LEN` big-endian bytes: `None` unless the number is below the modulus.
    fn from_be(b: &[u8]) -> Option<Self>;
    /// To `LEN` big-endian bytes, fully reduced.
    fn to_be(self, out: &mut [u8]);
    fn zero() -> Self;
    fn one() -> Self;
    fn add(self, o: Self) -> Self;
    fn sub(self, o: Self) -> Self;
    fn mul(self, o: Self) -> Self;
    fn square(self) -> Self;
    /// Whether it is zero, without a branch on its value.
    fn is_zero(self) -> bool;
    /// `b` if `choose`, else `a`, with no branch.
    fn select(a: Self, b: Self, choose: bool) -> Self;

    /// 1/self, as self^(modulus − 2) (Fermat's little theorem; 0 for 0). The power is public,
    /// so following its bits is no leak; the number's value never decides anything.
    fn invert(self) -> Self {
        let mut r = Self::one();
        let last = Self::MODULUS.len() - 1;
        for (i, byte) in Self::MODULUS.iter().enumerate() {
            let byte = if i == last { byte - 2 } else { *byte };
            for bit in (0..8).rev() {
                r = r.square();
                if (byte >> bit) & 1 == 1 {
                    r = r.mul(self);
                }
            }
        }
        r
    }
}

/// Makes a [`Field`] from one of fiat-crypto's Montgomery-form modules: `$name` is the type,
/// `$limbs` its 64-bit words, `$len` its bytes, and the rest fiat-crypto's types and functions.
macro_rules! montgomery_field {
    ($name:ident, $limbs:expr, $len:expr, $modulus:expr, $mont:path, $plain:path,
     $mul:path, $square:path, $add:path, $sub:path, $from_m:path, $to_m:path,
     $nonzero:path, $select:path, $to_bytes:path, $from_bytes:path, $one:path) => {
        #[derive(Clone, Copy)]
        pub(crate) struct $name([u64; $limbs]);

        impl Field for $name {
            const LEN: usize = $len;
            const MODULUS: &'static [u8] = &$modulus;

            fn from_be(b: &[u8]) -> Option<Self> {
                // Refused before fiat-crypto sees it: its functions are proven for numbers below
                // the modulus.
                if b.len() != $len || super::at_least(b, Self::MODULUS) {
                    return None;
                }
                let mut le = [0u8; $len];
                for (i, v) in b.iter().rev().enumerate() {
                    le[i] = *v;
                }
                let mut plain = [0u64; $limbs];
                $from_bytes(&mut plain, &le);
                let mut m = $mont([0; $limbs]);
                $to_m(&mut m, &$plain(plain));
                Some($name(m.0))
            }

            fn to_be(self, out: &mut [u8]) {
                let mut plain = $plain([0; $limbs]);
                $from_m(&mut plain, &$mont(self.0));
                let mut le = [0u8; $len];
                $to_bytes(&mut le, &plain.0);
                for (i, v) in le.iter().rev().enumerate() {
                    out[i] = *v;
                }
            }

            fn zero() -> Self {
                $name([0; $limbs])
            }

            fn one() -> Self {
                let mut m = $mont([0; $limbs]);
                $one(&mut m);
                $name(m.0)
            }

            fn add(self, o: Self) -> Self {
                let mut r = $mont([0; $limbs]);
                $add(&mut r, &$mont(self.0), &$mont(o.0));
                $name(r.0)
            }

            fn sub(self, o: Self) -> Self {
                let mut r = $mont([0; $limbs]);
                $sub(&mut r, &$mont(self.0), &$mont(o.0));
                $name(r.0)
            }

            fn mul(self, o: Self) -> Self {
                let mut r = $mont([0; $limbs]);
                $mul(&mut r, &$mont(self.0), &$mont(o.0));
                $name(r.0)
            }

            fn square(self) -> Self {
                let mut r = $mont([0; $limbs]);
                $square(&mut r, &$mont(self.0));
                $name(r.0)
            }

            fn is_zero(self) -> bool {
                let mut nz = 0u64;
                $nonzero(&mut nz, &self.0);
                nz == 0
            }

            fn select(a: Self, b: Self, choose: bool) -> Self {
                let mut r = [0u64; $limbs];
                $select(&mut r, crate::hide::hidden(u64::from(choose)) as u8, &a.0, &b.0);
                $name(r)
            }
        }
    };
}

/// One hexadecimal digit's value (at compile time: a bad digit stops the build).
const fn digit(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => panic!("not hexadecimal"),
    }
}

/// Big-endian bytes from hexadecimal, for the curves' constants (at compile time, so a constant
/// of the wrong length stops the build too).
const fn hex<const N: usize>(s: &str) -> [u8; N] {
    let s = s.as_bytes();
    assert!(s.len() == 2 * N, "a constant of the wrong length");
    let mut out = [0u8; N];
    let mut i = 0;
    while i < N {
        out[i] = digit(s[2 * i]) << 4 | digit(s[2 * i + 1]);
        i += 1;
    }
    out
}

/// A curve: its field, its group order's field, and its constants (big-endian).
pub(crate) trait Curve {
    type F: Field;
    type S: Field;
    /// b, in y² = x³ − 3x + b.
    const B: &'static [u8];
    /// The generator's coordinates.
    const GX: &'static [u8];
    const GY: &'static [u8];
    /// The group's order, n.
    const N: &'static [u8];
}

/// A point in projective coordinates; (0 : 1 : 0) is the point at infinity.
#[derive(Clone, Copy)]
struct Point<F: Field> {
    x: F,
    y: F,
    z: F,
}

impl<F: Field> Point<F> {
    fn infinity() -> Self {
        Point { x: F::zero(), y: F::one(), z: F::zero() }
    }

    /// Renes, Costello and Batina's complete addition for a = −3 (2016, algorithm 4), step by
    /// step as the paper gives it: right for every pair of points, doubling included.
    fn add(self, o: Self, b: F) -> Self {
        let (x1, y1, z1, x2, y2, z2) = (self.x, self.y, self.z, o.x, o.y, o.z);
        let mut t0 = x1.mul(x2);
        let mut t1 = y1.mul(y2);
        let mut t2 = z1.mul(z2);
        let mut t3 = x1.add(y1);
        let mut t4 = x2.add(y2);
        t3 = t3.mul(t4);
        t4 = t0.add(t1);
        t3 = t3.sub(t4);
        t4 = y1.add(z1);
        let mut x3 = y2.add(z2);
        t4 = t4.mul(x3);
        x3 = t1.add(t2);
        t4 = t4.sub(x3);
        x3 = x1.add(z1);
        let mut y3 = x2.add(z2);
        x3 = x3.mul(y3);
        y3 = t0.add(t2);
        y3 = x3.sub(y3);
        let mut z3 = b.mul(t2);
        x3 = y3.sub(z3);
        z3 = x3.add(x3);
        x3 = x3.add(z3);
        z3 = t1.sub(x3);
        x3 = t1.add(x3);
        y3 = b.mul(y3);
        t1 = t2.add(t2);
        t2 = t1.add(t2);
        y3 = y3.sub(t2);
        y3 = y3.sub(t0);
        t1 = y3.add(y3);
        y3 = t1.add(y3);
        t1 = t0.add(t0);
        t0 = t1.add(t0);
        t0 = t0.sub(t2);
        t1 = t4.mul(y3);
        t2 = t0.mul(y3);
        y3 = x3.mul(z3);
        y3 = y3.add(t2);
        x3 = t3.mul(x3);
        x3 = x3.sub(t1);
        z3 = t4.mul(z3);
        t1 = t3.mul(t0);
        z3 = z3.add(t1);
        Point { x: x3, y: y3, z: z3 }
    }

    fn select(a: Self, b: Self, choose: bool) -> Self {
        Point {
            x: F::select(a.x, b.x, choose),
            y: F::select(a.y, b.y, choose),
            z: F::select(a.z, b.z, choose),
        }
    }

    /// `k` (big-endian, `F::LEN` bytes) times this point: a double and an add for every bit,
    /// the add's result kept or not by a mask, so the time doesn't depend on `k`.
    fn mul(self, k: &[u8], b: F) -> Self {
        let mut r = Point::infinity();
        for byte in k {
            for bit in (0..8).rev() {
                r = r.add(r, b);
                let with = r.add(self, b);
                r = Point::select(r, with, (byte >> bit) & 1 == 1);
            }
        }
        r
    }

    /// The affine x and y as big-endian bytes, or `None` for the point at infinity.
    fn affine(self, x: &mut [u8], y: &mut [u8]) -> Option<()> {
        if self.z.is_zero() {
            return None;
        }
        let zi = self.z.invert();
        self.x.mul(zi).to_be(x);
        self.y.mul(zi).to_be(y);
        Some(())
    }
}

/// The largest number of bytes a coordinate takes (P-384's).
const MAX: usize = 48;

/// The curve's b and generator.
fn constants<C: Curve>() -> (C::F, Point<C::F>) {
    let f = |b: &[u8]| C::F::from_be(b).unwrap_or_else(C::F::zero);
    (f(C::B), Point { x: f(C::GX), y: f(C::GY), z: C::F::one() })
}

/// A point from its uncompressed encoding (SEC 1, section 2.3.4: 0x04, then x and y), if it is
/// one, with coordinates below p, on the curve. The point at infinity has no such encoding.
fn decode<C: Curve>(bytes: &[u8]) -> Option<Point<C::F>> {
    let len = C::F::LEN;
    if bytes.len() != 1 + 2 * len || bytes[0] != 4 {
        return None;
    }
    let x = C::F::from_be(&bytes[1..1 + len])?;
    let y = C::F::from_be(&bytes[1 + len..])?;
    let (b, _) = constants::<C>();
    // y² = x³ − 3x + b
    let three_x = x.add(x).add(x);
    let right = x.square().mul(x).sub(three_x).add(b);
    if !y.square().sub(right).is_zero() {
        return None;
    }
    Some(Point { x, y, z: C::F::one() })
}

/// The uncompressed encoding of a point that isn't at infinity, into `out` (1 + 2 × LEN bytes).
fn encode<C: Curve>(p: Point<C::F>, out: &mut [u8]) -> Option<()> {
    let len = C::F::LEN;
    out[0] = 4;
    let (xs, ys) = out[1..1 + 2 * len].split_at_mut(len);
    p.affine(xs, ys)
}

/// Whether big-endian `a` ≥ `b` (same length; public values only: it stops at the first
/// difference).
fn at_least(a: &[u8], b: &[u8]) -> bool {
    for (x, y) in a.iter().zip(b) {
        if x != y {
            return x > y;
        }
    }
    true
}

/// `a` − `b`, big-endian, in place (a ≥ b).
fn subtract(a: &mut [u8], b: &[u8]) {
    let mut borrow = 0i16;
    for i in (0..a.len()).rev() {
        let d = i16::from(a[i]) - i16::from(b[i]) - borrow;
        borrow = i16::from(d < 0);
        a[i] = (d + (borrow << 8)) as u8;
    }
}

/// A number below 2n reduced modulo n, as a scalar (both curves' p and 2^(8 LEN) are below 2n,
/// so one subtraction is enough).
fn reduce_once<C: Curve>(mut be: [u8; MAX]) -> Option<C::S> {
    let len = C::S::LEN;
    if at_least(&be[..len], C::N) {
        subtract(&mut be[..len], C::N);
    }
    C::S::from_be(&be[..len])
}

/// Checks an ECDSA signature (r, s) by the key `public` (uncompressed) over the message's hash
/// (FIPS 186-5, section 6.4.2). The hash may be of any length: its leftmost bits are taken,
/// as many as the group order has. Only public values are involved.
pub(crate) fn verify<C: Curve>(public: &[u8], hash: &[u8], r: &[u8], s: &[u8]) -> bool {
    let len = C::S::LEN;
    let Some(q) = decode::<C>(public) else { return false };
    let (Some(rs), Some(ss)) = (C::S::from_be(r), C::S::from_be(s)) else { return false };
    if rs.is_zero() || ss.is_zero() {
        return false;
    }
    // e: the hash's leftmost LEN bytes (padded with zeros in front if it is shorter), reduced.
    let mut e = [0u8; MAX];
    let take = hash.len().min(len);
    e[len - take..len].copy_from_slice(&hash[..take]);
    let Some(e) = reduce_once::<C>(e) else { return false };
    let w = ss.invert();
    let (mut u1, mut u2) = ([0u8; MAX], [0u8; MAX]);
    e.mul(w).to_be(&mut u1[..len]);
    rs.mul(w).to_be(&mut u2[..len]);
    let (b, g) = constants::<C>();
    let point = g.mul(&u1[..len], b).add(q.mul(&u2[..len], b), b);
    let (mut x, mut y) = ([0u8; MAX], [0u8; MAX]);
    if point.affine(&mut x[..len], &mut y[..len]).is_none() {
        return false;
    }
    let Some(v) = reduce_once::<C>(x) else { return false };
    let mut v_be = [0u8; MAX];
    v.to_be(&mut v_be[..len]);
    v_be[..len] == *r
}

/// The public key for private scalar `d` (1 ≤ d < n, big-endian), uncompressed, into `out`.
fn public_key<C: Curve>(d: &[u8], out: &mut [u8]) {
    let (b, g) = constants::<C>();
    // d is never 0, so the result is never at infinity.
    let _ = encode::<C>(g.mul(d, b), out);
}

/// ECDH (SP 800-56A, section 5.7.1.2): the x-coordinate of d × the other side's point, into
/// `out`, if their point is on the curve and the result isn't at infinity.
fn agree<C: Curve>(d: &[u8], theirs: &[u8], out: &mut [u8]) -> Option<()> {
    let q = decode::<C>(theirs)?;
    let (b, _) = constants::<C>();
    let mut y = [0u8; MAX];
    let answer = q.mul(d, b).affine(out, &mut y[..C::F::LEN]);
    crate::wipe::wipe(&mut y);
    answer
}

/// Whether `d` (LEN bytes) is a valid private scalar, 1 ≤ d < n: by working out d − n and
/// looking only at whether that borrows at the end, so the time says nothing about d.
fn valid_scalar<C: Curve>(d: &[u8]) -> bool {
    let (mut borrow, mut any) = (0i16, 0u8);
    for (d, n) in d.iter().zip(C::N).rev() {
        borrow = ((i16::from(*d) - i16::from(*n) - borrow) >> 8) & 1;
        any |= d;
    }
    (borrow == 1) & (any != 0)
}

/// Defines a curve's public module: its field types, constants, ECDSA checking and ECDH.
macro_rules! curve_module {
    ($len:expr, $marker:ident) => {
        use crate::wipe::clearing_stack;

        /// A private key for ECDH: a number from 1 to n − 1, wiped from memory when dropped.
        pub struct SecretKey(crate::wipe::Secret);

        impl SecretKey {
            /// The key whose number is a copy of `bytes` (big-endian), if it is from 1 to n − 1. From
            /// random bytes (the kernel's generator, note 0036), this fails about once in 2^32
            /// tries; ask for more bytes and try again.
            pub fn from_bytes(bytes: &[u8; $len]) -> Option<SecretKey> {
                super::valid_scalar::<$marker>(bytes)
                    .then(|| SecretKey(crate::wipe::Secret::copy_of(bytes)))
            }

            /// The public key to send, uncompressed (0x04, x, y).
            pub fn public_key(&self) -> [u8; 1 + 2 * $len] {
                let mut out = [0u8; 1 + 2 * $len];
                clearing_stack::<8192, _>(|| super::public_key::<$marker>(&self.0, &mut out));
                out
            }

            /// The shared secret (the x-coordinate) with the side whose public key is `theirs`
            /// (uncompressed), or `None` if it isn't a point on the curve.
            pub fn agree(&self, theirs: &[u8]) -> Option<crate::wipe::Secret> {
                let mut out = crate::wipe::Secret::zeros($len);
                clearing_stack::<8192, _>(|| super::agree::<$marker>(&self.0, theirs, &mut out))
                    .map(|()| out)
            }
        }

        /// Checks the ECDSA signature (`r`, `s`, each big-endian) by `public` (uncompressed)
        /// over a message whose hash is `hash`.
        pub fn verify(public: &[u8], hash: &[u8], r: &[u8], s: &[u8]) -> bool {
            super::verify::<$marker>(public, hash, r, s)
        }
    };
}

/// P-256 (secp256r1).
pub mod p256 {
    use super::{Curve, Field, hex};
    use crate::fiat::{p256 as f, p256_scalar as s};

    montgomery_field!(
        Fp,
        4,
        32,
        hex::<32>("ffffffff00000001000000000000000000000000ffffffffffffffffffffffff"),
        f::fiat_p256_montgomery_domain_field_element,
        f::fiat_p256_non_montgomery_domain_field_element,
        f::fiat_p256_mul,
        f::fiat_p256_square,
        f::fiat_p256_add,
        f::fiat_p256_sub,
        f::fiat_p256_from_montgomery,
        f::fiat_p256_to_montgomery,
        f::fiat_p256_nonzero,
        f::fiat_p256_selectznz,
        f::fiat_p256_to_bytes,
        f::fiat_p256_from_bytes,
        f::fiat_p256_set_one
    );
    montgomery_field!(
        Fs,
        4,
        32,
        hex::<32>("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551"),
        s::fiat_p256_scalar_montgomery_domain_field_element,
        s::fiat_p256_scalar_non_montgomery_domain_field_element,
        s::fiat_p256_scalar_mul,
        s::fiat_p256_scalar_square,
        s::fiat_p256_scalar_add,
        s::fiat_p256_scalar_sub,
        s::fiat_p256_scalar_from_montgomery,
        s::fiat_p256_scalar_to_montgomery,
        s::fiat_p256_scalar_nonzero,
        s::fiat_p256_scalar_selectznz,
        s::fiat_p256_scalar_to_bytes,
        s::fiat_p256_scalar_from_bytes,
        s::fiat_p256_scalar_set_one
    );

    /// P-256's constants (RFC 5903, section 3.1; SP 800-186, section 3.2.1.3).
    pub(crate) struct P256;
    impl Curve for P256 {
        type F = Fp;
        type S = Fs;
        const B: &'static [u8] =
            &hex::<32>("5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b");
        const GX: &'static [u8] =
            &hex::<32>("6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296");
        const GY: &'static [u8] =
            &hex::<32>("4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5");
        const N: &'static [u8] =
            &hex::<32>("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551");
    }

    curve_module!(32, P256);
}

/// P-384 (secp384r1).
pub mod p384 {
    use super::{Curve, Field, hex};
    use crate::fiat::{p384 as f, p384_scalar as s};

    montgomery_field!(
        Fp,
        6,
        48,
        hex::<48>(
            "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff"
        ),
        f::fiat_p384_montgomery_domain_field_element,
        f::fiat_p384_non_montgomery_domain_field_element,
        f::fiat_p384_mul,
        f::fiat_p384_square,
        f::fiat_p384_add,
        f::fiat_p384_sub,
        f::fiat_p384_from_montgomery,
        f::fiat_p384_to_montgomery,
        f::fiat_p384_nonzero,
        f::fiat_p384_selectznz,
        f::fiat_p384_to_bytes,
        f::fiat_p384_from_bytes,
        f::fiat_p384_set_one
    );
    montgomery_field!(
        Fs,
        6,
        48,
        hex::<48>(
            "ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973"
        ),
        s::fiat_p384_scalar_montgomery_domain_field_element,
        s::fiat_p384_scalar_non_montgomery_domain_field_element,
        s::fiat_p384_scalar_mul,
        s::fiat_p384_scalar_square,
        s::fiat_p384_scalar_add,
        s::fiat_p384_scalar_sub,
        s::fiat_p384_scalar_from_montgomery,
        s::fiat_p384_scalar_to_montgomery,
        s::fiat_p384_scalar_nonzero,
        s::fiat_p384_scalar_selectznz,
        s::fiat_p384_scalar_to_bytes,
        s::fiat_p384_scalar_from_bytes,
        s::fiat_p384_scalar_set_one
    );

    /// P-384's constants (RFC 5903, section 3.2; SP 800-186, section 3.2.1.4).
    pub(crate) struct P384;
    impl Curve for P384 {
        type F = Fp;
        type S = Fs;
        const B: &'static [u8] = &hex::<48>(
            "b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef",
        );
        const GX: &'static [u8] = &hex::<48>(
            "aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7",
        );
        const GY: &'static [u8] = &hex::<48>(
            "3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f",
        );
        const N: &'static [u8] = &hex::<48>(
            "ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973",
        );
    }

    curve_module!(48, P384);
}
