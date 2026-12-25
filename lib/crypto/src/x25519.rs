// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! X25519 key agreement, from RFC 7748 (section 5).
//!
//! **Key agreement** lets two sides that have never met agree a secret over a connection anyone
//! can read: each makes a private number, sends the other a public value made from it, and each
//! combines its own private number with the other's public value. Both get the same result,
//! and nobody watching can. TLS 1.3 does this at the start of every connection (note 0039,
//! section 4), here alongside ML-KEM.
//!
//! X25519 works on the Montgomery curve that Ed25519's curve is a twin of, using only the
//! x-coordinate ("u") of points, over the numbers modulo 2^255 - 19 (`field25519`, on
//! fiat-crypto's proven arithmetic). Multiplying a point by the private number is the
//! **Montgomery ladder**: one step for each of the number's bits, each step the same work
//! whatever the bit, with the bit choosing only which of two values to swap, by masks. So it
//! takes the same time for every key.

use crate::field25519::Fe;
use crate::hide::hidden;
use crate::wipe::{Secret, clearing_stack, wipe};

/// The u-coordinate of the base point (RFC 7748, section 4.1).
const BASE: [u8; 32] = {
    let mut b = [0u8; 32];
    b[0] = 9;
    b
};

/// `scalar` × the point with u-coordinate `u`: RFC 7748's X25519 function (section 5). The
/// scalar is "clamped" first (its low three bits cleared, bit 254 set, bit 255 cleared), which
/// keeps it a multiple of the curve's cofactor and gives every key the same number of steps;
/// the top bit of `u` is ignored, as the RFC says.
pub fn x25519(scalar: &[u8; 32], u: &[u8; 32]) -> [u8; 32] {
    let mut out = [0; 32];
    ladder(scalar, u, &mut out);
    out
}

/// [`x25519`], its answer (which may be a secret) written straight to where it is wanted. Both
/// `scalar` and `out` are 32 bytes.
fn ladder(scalar: &[u8], u: &[u8; 32], out: &mut [u8]) {
    let mut k = [0; 32];
    k.copy_from_slice(scalar);
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    let (x1, _) = Fe::from_bytes(u);
    let (mut x2, mut z2, mut x3, mut z3) = (Fe::ONE, Fe::ZERO, x1, Fe::ONE);
    let mut swap = false;
    // From bit 254 down to bit 0 (RFC 7748's ladder, with its formulas).
    for t in (0..255).rev() {
        let bit = (k[t / 8] >> (t % 8)) & 1 == 1;
        swap ^= bit;
        Fe::swap(&mut x2, &mut x3, swap);
        Fe::swap(&mut z2, &mut z3, swap);
        swap = bit;
        let a = x2.add(z2);
        let aa = a.square();
        let b = x2.sub(z2);
        let bb = b.square();
        let e = aa.sub(bb);
        let c = x3.add(z3);
        let d = x3.sub(z3);
        let da = d.mul(a);
        let cb = c.mul(b);
        x3 = da.add(cb).square();
        z3 = x1.mul(da.sub(cb).square());
        x2 = aa.mul(bb);
        // z2 = E × (AA + a24 × E), with a24 = 121665: the same as E × (BB + 121666 × E).
        z2 = e.mul(bb.add(e.mul_121666()));
    }
    Fe::swap(&mut x2, &mut x3, swap);
    Fe::swap(&mut z2, &mut z3, swap);
    let mut x = x2.mul(z2.invert()).to_bytes();
    out.copy_from_slice(&x);
    wipe(&mut x);
    wipe(&mut k);
}

/// A private key for X25519: 32 random bytes, wiped from memory when dropped.
pub struct SecretKey(Secret);

impl SecretKey {
    /// The key made of a copy of `bytes`, which must be random (from the kernel's generator, note 0036).
    pub fn from_bytes(bytes: &[u8; 32]) -> SecretKey {
        SecretKey(Secret::copy_of(bytes))
    }

    /// The public value to send the other side.
    pub fn public_key(&self) -> [u8; 32] {
        let mut out = [0; 32];
        clearing_stack::<4096, _>(|| ladder(&self.0, &BASE, &mut out));
        out
    }

    /// The secret shared with the side whose public value is `theirs`, or `None` if it is
    /// all zeros: their value was one of the few points of small order, which would make the
    /// "secret" the same whatever our key, and TLS must refuse it (RFC 7748, section 6.1; RFC
    /// 8446, section 7.4.2). The check takes the same time whatever the result.
    pub fn agree(&self, theirs: &[u8; 32]) -> Option<Secret> {
        let mut shared = Secret::zeros(32);
        let zero = clearing_stack::<4096, _>(|| {
            ladder(&self.0, theirs, &mut shared);
            hidden(u64::from(shared.iter().fold(0u8, |a, b| a | b))) == 0
        });
        if zero { None } else { Some(shared) }
    }
}
