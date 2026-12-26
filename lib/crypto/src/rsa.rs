// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Checking RSA signatures (RFC 8017): PKCS #1 v1.5 (section 8.2.2) and PSS (section 8.1.2),
//! with SHA-256, SHA-384 and SHA-512, for keys of 2048 to 8192 bits. Most certificates on the
//! web are still signed with RSA (note 0039, section 3).
//!
//! An RSA public key is two numbers, a modulus n (the product of two secret primes) and an
//! exponent e (almost always 65537). A signature s is checked by working out s^e modulo n and
//! seeing whether the result is the expected encoding of the message's hash. Only public values
//! are involved, so nothing here needs to take the same time for every input. Making signatures,
//! which needs a secret, is in `rsa_key` and used only to sign the loaders for Secure Boot; the
//! arithmetic both share ([`Modulus`]) is written so as not to give a secret away.
//!
//! The numbers are thousands of bits long, so they are kept as arrays of 64-bit words ("limbs",
//! least significant first) and multiplied in **Montgomery form** (as `ecc` does with
//! fiat-crypto's code, here written out for any size): x is kept as x × R modulo n, with R a
//! power of two, which makes each multiplication's reduction a matter of shifts and additions.

use crate::hide::{hidden, mask};
use crate::hmac::Hash;
use crate::sha2::{Sha256, Sha384, Sha512};
use crate::wipe::wipe_u64;
use alloc::vec;
use alloc::vec::Vec;

/// The smallest and largest moduli taken, in bits.
const MIN_BITS: usize = 2048;
const MAX_BITS: usize = 8192;

/// Which hash a signature was made over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashKind {
    /// SHA-256 (32 bytes).
    Sha256,
    /// SHA-384 (48 bytes).
    Sha384,
    /// SHA-512 (64 bytes).
    Sha512,
}

impl HashKind {
    pub(crate) fn len(self) -> usize {
        match self {
            HashKind::Sha256 => 32,
            HashKind::Sha384 => 48,
            HashKind::Sha512 => 64,
        }
    }

    /// The DER of PKCS #1 v1.5's DigestInfo up to the hash itself (RFC 8017, section 9.2,
    /// note 1).
    fn digest_info(self) -> &'static [u8] {
        match self {
            HashKind::Sha256 => &[
                0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x01, 0x05, 0x00, 0x04, 0x20,
            ],
            HashKind::Sha384 => &[
                0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x02, 0x05, 0x00, 0x04, 0x30,
            ],
            HashKind::Sha512 => &[
                0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x03, 0x05, 0x00, 0x04, 0x40,
            ],
        }
    }

    /// The hash of the pieces of `parts`, joined.
    fn hash(self, parts: &[&[u8]]) -> Vec<u8> {
        fn run<H: Hash>(parts: &[&[u8]]) -> Vec<u8> {
            let mut h = H::new();
            for p in parts {
                h.update(p);
            }
            h.finish().as_ref().to_vec()
        }
        match self {
            HashKind::Sha256 => run::<Sha256>(parts),
            HashKind::Sha384 => run::<Sha384>(parts),
            HashKind::Sha512 => run::<Sha512>(parts),
        }
    }
}

/// An odd number to work modulo, with what Montgomery multiplication needs to know about it.
pub(crate) struct Modulus {
    /// The number, as limbs.
    pub n: Vec<u64>,
    /// −1/n modulo 2^64, for Montgomery reduction.
    n0: u64,
    /// R² modulo n, to bring numbers into Montgomery form.
    rr: Vec<u64>,
}

/// An RSA public key, ready to check signatures with.
pub struct PublicKey {
    n: Modulus,
    e: Vec<u8>,
    /// The modulus's length in bytes (signatures are exactly this long).
    len: usize,
    /// And in bits.
    bits: usize,
}

/// Big-endian bytes to limbs (`count` of them).
pub(crate) fn limbs(be: &[u8], count: usize) -> Vec<u64> {
    let mut out = vec![0u64; count];
    for (i, b) in be.iter().rev().enumerate() {
        out[i / 8] |= u64::from(*b) << (8 * (i % 8));
    }
    out
}

/// Limbs to `len` big-endian bytes.
pub(crate) fn bytes(l: &[u64], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    for (i, v) in out.iter_mut().rev().enumerate() {
        *v = (l[i / 8] >> (8 * (i % 8))) as u8;
    }
    out
}

/// a ≥ b (same length).
pub(crate) fn ge(a: &[u64], b: &[u64]) -> bool {
    for i in (0..a.len()).rev() {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    true
}

/// a −= b, answering the borrow out.
pub(crate) fn sub_in_place(a: &mut [u64], b: &[u64]) -> bool {
    let mut borrow = false;
    for (x, y) in a.iter_mut().zip(b) {
        let (d, b1) = x.overflowing_sub(*y);
        let (d, b2) = d.overflowing_sub(u64::from(borrow));
        *x = d;
        borrow = b1 || b2;
    }
    borrow
}

impl Modulus {
    /// For the odd number `n`.
    pub fn new(n: Vec<u64>) -> Modulus {
        let count = n.len();
        // −1/n mod 2^64 by Newton's method: each step doubles the bits that are right.
        let mut inv: u64 = 1;
        for _ in 0..6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(n[0].wrapping_mul(inv)));
        }
        let n0 = inv.wrapping_neg();
        // R² mod n, by doubling 1 modulo n, 2 × 64 × count times.
        let mut rr = vec![0u64; count];
        rr[0] = 1;
        for _ in 0..2 * 64 * count {
            let carry = rr[count - 1] >> 63;
            for i in (1..count).rev() {
                rr[i] = rr[i] << 1 | rr[i - 1] >> 63;
            }
            rr[0] <<= 1;
            if carry == 1 || ge(&rr, &n) {
                sub_in_place(&mut rr, &n);
            }
        }
        Modulus { n, n0, rr }
    }

    /// x × R mod n: x in Montgomery form, for x below n.
    pub fn enter(&self, x: &[u64]) -> Vec<u64> {
        self.mul(x, &self.rr)
    }

    /// And back.
    pub fn leave(&self, x: &[u64]) -> Vec<u64> {
        self.mul(x, &self.one())
    }

    /// The number 1 (not in Montgomery form).
    pub fn one(&self) -> Vec<u64> {
        let mut one = vec![0u64; self.n.len()];
        one[0] = 1;
        one
    }

    /// a × b × R⁻¹ mod n (Montgomery multiplication, the "CIOS" way: one limb of a at a time,
    /// reducing as it goes).
    pub fn mul(&self, a: &[u64], b: &[u64]) -> Vec<u64> {
        let k = self.n.len();
        let mut t = vec![0u64; k + 2];
        for &ai in a {
            let mut carry: u128 = 0;
            for j in 0..k {
                let v = u128::from(t[j]) + u128::from(ai) * u128::from(b[j]) + carry;
                t[j] = v as u64;
                carry = v >> 64;
            }
            let v = u128::from(t[k]) + carry;
            t[k] = v as u64;
            t[k + 1] = (v >> 64) as u64;
            let m = t[0].wrapping_mul(self.n0);
            let mut carry = (u128::from(t[0]) + u128::from(m) * u128::from(self.n[0])) >> 64;
            for j in 1..k {
                let v = u128::from(t[j]) + u128::from(m) * u128::from(self.n[j]) + carry;
                t[j - 1] = v as u64;
                carry = v >> 64;
            }
            let v = u128::from(t[k]) + carry;
            t[k - 1] = v as u64;
            t[k] = t[k + 1] + (v >> 64) as u64;
        }
        // The answer is t or t − n, whichever is below n. Both are worked out and one is chosen by a
        // mask, so that the time doesn't say which.
        let mut out = t[..k].to_vec();
        let below = sub_in_place(&mut out, &self.n);
        let keep = mask(below) & mask(hidden(t[k]) == 0);
        for (o, t) in out.iter_mut().zip(&t) {
            *o = (*t & keep) | (*o & !keep);
        }
        wipe_u64(&mut t);
        out
    }
}

/// What a PKCS #1 v1.5 signature of `hash` is a power of: 0, 1, a run of 0xff, 0, and the hash with its
/// name, `len` bytes in all (RFC 8017, section 9.2). `None` if that is too short.
pub(crate) fn pkcs1(kind: HashKind, hash: &[u8], len: usize) -> Option<Vec<u8>> {
    let info = kind.digest_info();
    let t_len = info.len() + hash.len();
    if hash.len() != kind.len() || len < t_len + 11 {
        return None;
    }
    let mut out = vec![0xffu8; len];
    out[0] = 0;
    out[1] = 1;
    out[len - t_len - 1] = 0;
    out[len - t_len..len - hash.len()].copy_from_slice(info);
    out[len - hash.len()..].copy_from_slice(hash);
    Some(out)
}

impl PublicKey {
    /// The key with modulus `n` and exponent `e` (both big-endian, as certificates carry them),
    /// if n is odd and 2048 to 8192 bits long, and e is odd, at least 3 and at most 32 bits long
    /// (nearly every key's is 65537). The standard allows e up to 256 bits (FIPS 186-5, 5.4), but
    /// checking a signature takes time in proportion to e's length, and whoever makes the key
    /// chooses it: a stranger's key mustn't be able to keep us busy.
    pub fn new(n: &[u8], e: &[u8]) -> Option<PublicKey> {
        let n = &n[n.iter().position(|b| *b != 0)?..];
        let e = &e[e.iter().position(|b| *b != 0)?..];
        let bits = 8 * n.len() - n[0].leading_zeros() as usize;
        if !(MIN_BITS..=MAX_BITS).contains(&bits) || n[n.len() - 1] & 1 == 0 {
            return None;
        }
        if e[e.len() - 1] & 1 == 0 || e.len() > 4 || (e.len() == 1 && e[0] < 3) {
            return None;
        }
        let modulus = Modulus::new(limbs(n, n.len().div_ceil(8)));
        Some(PublicKey { n: modulus, e: e.to_vec(), len: n.len(), bits })
    }

    /// The modulus's length in bits.
    pub fn bits(&self) -> usize {
        self.bits
    }

    /// s^e mod n, as `len` big-endian bytes, or `None` unless s < n.
    fn public_op(&self, s: &[u8]) -> Option<Vec<u8>> {
        if s.len() != self.len {
            return None;
        }
        let sl = limbs(s, self.n.n.len());
        if ge(&sl, &self.n.n) {
            return None;
        }
        let base = self.n.enter(&sl);
        let mut acc = self.n.enter(&self.n.one());
        for byte in &self.e {
            for bit in (0..8).rev() {
                acc = self.n.mul(&acc, &acc);
                if (byte >> bit) & 1 == 1 {
                    acc = self.n.mul(&acc, &base);
                }
            }
        }
        Some(bytes(&self.n.leave(&acc), self.len))
    }

    /// Checks a PKCS #1 v1.5 signature over a message whose `hash` (of kind `kind`) is given
    /// (RFC 8017, section 8.2.2): the expected encoding is built and compared whole, so no
    /// parsing of what the signature decrypts to can be fooled.
    pub fn verify_pkcs1(&self, kind: HashKind, hash: &[u8], signature: &[u8]) -> bool {
        if hash.len() != kind.len() {
            return false;
        }
        let Some(em) = self.public_op(signature) else { return false };
        pkcs1(kind, hash, self.len).is_some_and(|want| em == want)
    }

    /// Checks a PSS signature over a message whose `hash` (of kind `kind`) is given, with MGF1
    /// over the same hash and a salt as long as the hash, as TLS 1.3 requires (RFC 8017,
    /// section 9.1.2; RFC 8446, section 4.2.3).
    pub fn verify_pss(&self, kind: HashKind, hash: &[u8], signature: &[u8]) -> bool {
        let h_len = kind.len();
        if hash.len() != h_len {
            return false;
        }
        let Some(m) = self.public_op(signature) else { return false };
        // The encoded message is the low emBits = modBits − 1 bits.
        let em_bits = self.bits - 1;
        let em_len = em_bits.div_ceil(8);
        let em = &m[self.len - em_len..];
        if m[..self.len - em_len].iter().any(|b| *b != 0) {
            return false;
        }
        let s_len = h_len;
        if em_len < h_len + s_len + 2 || em[em_len - 1] != 0xbc {
            return false;
        }
        let (masked_db, h) = em[..em_len - 1].split_at(em_len - h_len - 1);
        // The bits above emBits must be zero.
        let top_mask = 0xffu8 >> (8 * em_len - em_bits);
        if masked_db[0] & !top_mask != 0 {
            return false;
        }
        // DB = maskedDB xor MGF1(H).
        let mut db = masked_db.to_vec();
        let mut counter: u32 = 0;
        let mut at = 0;
        while at < db.len() {
            let mask = kind.hash(&[h, &counter.to_be_bytes()]);
            for (d, m) in db[at..].iter_mut().zip(&mask) {
                *d ^= m;
            }
            at += mask.len();
            counter += 1;
        }
        db[0] &= top_mask;
        // DB = 00 … 00 01 salt.
        let ps_len = em_len - h_len - s_len - 2;
        if db[..ps_len].iter().any(|b| *b != 0) || db[ps_len] != 1 {
            return false;
        }
        let salt = &db[ps_len + 1..];
        let h2 = kind.hash(&[&[0u8; 8], hash, salt]);
        h2 == h
    }
}
