// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Making RSA keys and signatures, for one use only: signing the loaders for UEFI Secure Boot (note
//! 0042, section 7), whose firmware can check nothing better than RSA of 2048 bits. It runs on the
//! computer releases are signed on and is in no program PrettyBigRock ships.
//!
//! A key is two secret primes p and q of 1024 bits. Their product n is public. What undoes "to the
//! power e, modulo n" is "to the power d", with d = 1/e modulo (p − 1)(q − 1), which only someone who
//! knows the primes can work out: that is the signing.
//!
//! Most programs sign modulo p and q separately, which is four times as fast; but then one slip of
//! the processor gives a signature from which anyone can work out the primes. Here it is done the
//! plain way, and every signature is checked before it is handed out.
//!
//! Signing doesn't branch on the secret or look things up by it. Making a key does take a time that
//! depends on the numbers tried and thrown away, as it does everywhere; it is done once.

use crate::hide::mask;
use crate::rsa::{HashKind, Modulus, PublicKey, bytes, limbs, pkcs1, sub_in_place};
use crate::wipe::{Secret, wipe_u64};
use alloc::vec;
use alloc::vec::Vec;

/// The public exponent nearly every key has.
const E: u64 = 65537;
/// A prime's length: in bytes, and in limbs.
const PRIME_BYTES: usize = 128;
const PRIME_LIMBS: usize = PRIME_BYTES / 8;
/// How many times a number is tested before it is called a prime. A test misses a number that isn't at
/// most one time in four, and for numbers picked at random far less often: FIPS 186-5 (table B.1)
/// asks for 5.
const ROUNDS: usize = 32;

/// Limbs that are wiped when they go.
struct Hidden(Vec<u64>);

impl Drop for Hidden {
    fn drop(&mut self) {
        wipe_u64(&mut self.0);
    }
}

/// A secret RSA key of 2048 bits.
pub struct SecretKey {
    n: Vec<u8>,
    /// d, big-endian.
    d: Secret,
}

impl SecretKey {
    /// Makes a key out of random bytes, of which `fill` gives as many as it is asked for. The same
    /// bytes always give the same key.
    pub fn new(mut fill: impl FnMut(&mut [u8])) -> SecretKey {
        let p = prime(&mut fill);
        let q = loop {
            let q = prime(&mut fill);
            // Primes near each other are easy to find from n (FIPS 186-5 wants 100 bits between them).
            // Two random ones never are: this only says so.
            if q.0[PRIME_LIMBS - 1] != p.0[PRIME_LIMBS - 1] {
                break q;
            }
        };
        let n = product(&p.0, &q.0);
        // phi = (p − 1)(q − 1) = n − p − q + 1.
        let mut phi = Hidden(n.clone());
        for x in [&p, &q] {
            let mut wide = Hidden(x.0.clone());
            wide.0.resize(n.len(), 0);
            sub_in_place(&mut phi.0, &wide.0);
        }
        add_one(&mut phi.0);
        // d × E = 1 + k × phi for the k that makes the right side a multiple of E. E is prime, so
        // 1/x modulo E is x^(E − 2).
        let inverse = power_small(remainder(&phi.0, E), E - 2);
        let k = E - inverse;
        let mut d = Hidden(times(&phi.0, k));
        add_one(&mut d.0);
        divide(&mut d.0, E);
        SecretKey { n: bytes(&n, 2 * PRIME_BYTES), d: secret_bytes(&d.0) }
    }

    /// The modulus, big-endian: with the exponent 65537, the public key.
    pub fn modulus(&self) -> &[u8] {
        &self.n
    }

    /// The public key.
    pub fn public(&self) -> Option<PublicKey> {
        PublicKey::new(&self.n, &E.to_be_bytes()[5..])
    }

    /// Signs a message whose `hash` (of kind `kind`) is given, with PKCS #1 v1.5 (RFC 8017, section
    /// 8.2.1). `None` if the hash isn't as long as it should be, or the processor made a mistake.
    pub fn sign_pkcs1(&self, kind: HashKind, hash: &[u8]) -> Option<Vec<u8>> {
        let message = pkcs1(kind, hash, self.n.len())?;
        let n = Modulus::new(limbs(&self.n, 2 * PRIME_LIMBS));
        let signature =
            bytes(&power(&n, &limbs(&message, 2 * PRIME_LIMBS), &self.d).0, self.n.len());
        self.public()?.verify_pkcs1(kind, hash, &signature).then_some(signature)
    }
}

/// `base` to the power `exponent` (big-endian) modulo n. The exponent is taken four bits at a time:
/// four squarings, then a multiplication by one of 16 powers worked out before. Every one of them is
/// read each time, and the right one kept by a mask, so neither the time nor what is in the
/// processor's cache afterwards tells which it was.
fn power(n: &Modulus, base: &[u64], exponent: &[u8]) -> Hidden {
    let mut table = vec![Hidden(n.enter(&n.one())), Hidden(n.enter(base))];
    for i in 2..16 {
        let next = n.mul(&table[i - 1].0, &table[1].0);
        table.push(Hidden(next));
    }
    let mut acc = Hidden(n.enter(&n.one()));
    for four in exponent.iter().flat_map(|b| [b >> 4, b & 15]) {
        for _ in 0..4 {
            acc = Hidden(n.mul(&acc.0, &acc.0));
        }
        let mut chosen = Hidden(vec![0; n.n.len()]);
        for (i, entry) in table.iter().enumerate() {
            let keep = mask(i == usize::from(four));
            for (c, e) in chosen.0.iter_mut().zip(&entry.0) {
                *c |= e & keep;
            }
        }
        acc = Hidden(n.mul(&acc.0, &chosen.0));
    }
    Hidden(n.leave(&acc.0))
}

/// A random prime of 1024 bits whose two top bits are set, so that two of them make 2048 bits.
fn prime(fill: &mut impl FnMut(&mut [u8])) -> Hidden {
    let mut raw = Secret::zeros(PRIME_BYTES);
    loop {
        fill(&mut raw);
        raw[0] |= 0xC0;
        raw[PRIME_BYTES - 1] |= 1;
        let c = Hidden(limbs(&raw, PRIME_LIMBS));
        // Most numbers have a small divisor, which is quicker to find. And E must have an inverse.
        let divided = (3..2000).step_by(2).any(|s| remainder(&c.0, s) == 0);
        if !divided && remainder(&c.0, E) != 1 && is_prime(&c, fill) {
            return c;
        }
    }
}

/// The Miller-Rabin test. If c is prime, then for any a, a^(c − 1) is 1 modulo c; and on the way there,
/// squaring, the number before the first 1 is −1, as a prime allows 1 no other square roots. A
/// number that isn't prime fails one or the other for at least three in four values of a.
fn is_prime(c: &Hidden, fill: &mut impl FnMut(&mut [u8])) -> bool {
    let n = Modulus::new(c.0.clone());
    // c − 1 = odd × 2^twos. (c is odd, so clearing its lowest bit takes 1 away.)
    let mut minus_one = Hidden(c.0.clone());
    minus_one.0[0] &= !1;
    let mut odd = Hidden(minus_one.0.clone());
    let mut twos = 0;
    while odd.0[0] & 1 == 0 {
        halve(&mut odd.0);
        twos += 1;
    }
    let odd = secret_bytes(&odd.0);
    let one = n.one();
    let mut raw = Secret::zeros(PRIME_BYTES);
    (0..ROUNDS).all(|_| {
        fill(&mut raw);
        // Below c, whose top bit is set; and not 0 or 1.
        raw[0] &= 0x7f;
        raw[PRIME_BYTES - 1] |= 2;
        let mut x = power(&n, &limbs(&raw, PRIME_LIMBS), &odd);
        if x.0 == one || x.0 == minus_one.0 {
            return true;
        }
        (1..twos).any(|_| {
            let m = Hidden(n.enter(&x.0));
            x = Hidden(n.leave(&n.mul(&m.0, &m.0)));
            x.0 == minus_one.0
        })
    })
}

// ---- small sums on limbs

/// a × b.
fn product(a: &[u64], b: &[u64]) -> Vec<u64> {
    let mut out = vec![0u64; a.len() + b.len()];
    for (i, x) in a.iter().enumerate() {
        let mut carry = 0u128;
        for (j, y) in b.iter().enumerate() {
            let v = u128::from(out[i + j]) + u128::from(*x) * u128::from(*y) + carry;
            out[i + j] = v as u64;
            carry = v >> 64;
        }
        out[i + b.len()] = carry as u64;
    }
    out
}

/// a × k, one limb longer.
fn times(a: &[u64], k: u64) -> Vec<u64> {
    product(a, &[k])
}

fn add_one(a: &mut [u64]) {
    for x in a {
        let (sum, over) = x.overflowing_add(1);
        *x = sum;
        if !over {
            break;
        }
    }
}

fn halve(a: &mut [u64]) {
    for i in 0..a.len() {
        a[i] = a[i] >> 1 | a.get(i + 1).map_or(0, |next| next << 63);
    }
}

/// a = a / by, answering the remainder.
fn divide(a: &mut [u64], by: u64) -> u64 {
    a.iter_mut().rev().fold(0, |rest, x| {
        let v = u128::from(rest) << 64 | u128::from(*x);
        *x = (v / u128::from(by)) as u64;
        (v % u128::from(by)) as u64
    })
}

/// a modulo `by`.
fn remainder(a: &[u64], by: u64) -> u64 {
    a.iter()
        .rev()
        .fold(0, |rest, x| ((u128::from(rest) << 64 | u128::from(*x)) % u128::from(by)) as u64)
}

/// x to the power `n`, modulo E.
fn power_small(x: u64, n: u64) -> u64 {
    (0..64).rev().fold(1, |acc, bit| {
        let square = acc * acc % E;
        if n >> bit & 1 == 1 { square * x % E } else { square }
    })
}

/// Limbs as big-endian bytes, wiped when they go.
fn secret_bytes(a: &[u64]) -> Secret {
    let mut out = Secret::zeros(8 * a.len());
    for (i, b) in out.iter_mut().rev().enumerate() {
        *b = (a[i / 8] >> (8 * (i % 8))) as u8;
    }
    out
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::sha2::Sha256;
    use crate::sha3::Shake256;
    use std::process::Command;
    use std::string::String;

    fn key(seed: &[u8]) -> SecretKey {
        let mut h = Shake256::new();
        h.update(seed);
        SecretKey::new(|out| h.squeeze(out))
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|b| std::format!("{b:02x}")).collect()
    }

    #[test]
    fn small_sums() {
        let mut a = vec![u64::MAX, 5, 0];
        add_one(&mut a);
        assert_eq!(a, [0, 6, 0]);
        halve(&mut a);
        assert_eq!(a, [0, 3, 0]);
        let mut b = times(&[7, u64::MAX], 65537);
        assert_eq!(remainder(&b, 65537), 0);
        add_one(&mut b);
        assert_eq!(divide(&mut b, 65537), 1);
        assert_eq!(b, [7, u64::MAX, 0]);
        for x in [1, 2, 3, 40_000, 65_536] {
            assert_eq!(x * power_small(x, E - 2) % E, 1);
        }
    }

    /// OpenSSL agrees that they are, and what isn't one is found out without a small divisor.
    #[test]
    fn primes_are_prime() {
        let mut h = Shake256::new();
        h.update(b"primes");
        let mut fill = |out: &mut [u8]| h.squeeze(out);
        let p = prime(&mut fill);
        let q = prime(&mut fill);
        assert!(p.0[PRIME_LIMBS - 1] >> 62 == 3 && p.0 != q.0);
        for x in [&p, &q] {
            let x = hex(&secret_bytes(&x.0));
            let said = Command::new("openssl").args(["prime", "-hex", &x]).output().unwrap();
            assert!(String::from_utf8(said.stdout).unwrap().contains("is prime"));
        }
        // 2^127 − 1 and 2^521 − 1 are primes (Mersenne's). Their product isn't, though no small number
        // divides it.
        let mut small = Hidden(vec![0; PRIME_LIMBS]);
        let m127 = [u64::MAX, u64::MAX >> 1];
        let mut m521 = vec![u64::MAX; 8];
        m521.push(0x1ff);
        let both = product(&m127, &m521);
        small.0[..both.len()].copy_from_slice(&both);
        assert!(!is_prime(&small, &mut |o: &mut [u8]| {
            o.fill(0);
            o[PRIME_BYTES - 1] = 3;
        }));
    }

    #[test]
    fn a_key_signs_what_its_public_half_checks() {
        let k = key(b"a test key");
        assert_eq!(k.public().unwrap().bits(), 2048);
        // The same bytes, the same key; others, another.
        assert_eq!(k.modulus(), key(b"a test key").modulus());
        assert_ne!(k.modulus(), key(b"a tesT key").modulus());
        let hash = Sha256::digest(b"a loader");
        let s = k.sign_pkcs1(HashKind::Sha256, &hash).unwrap();
        // (`sign_pkcs1` has checked it, with the code Wycheproof's vectors test.) It is one of a kind:
        // this padding has nothing random in it.
        assert_eq!(k.sign_pkcs1(HashKind::Sha256, &hash).unwrap(), s);
        let other = Sha256::digest(b"another");
        assert!(!k.public().unwrap().verify_pkcs1(HashKind::Sha256, &other, &s));
        assert!(k.sign_pkcs1(HashKind::Sha256, &hash[..31]).is_none());
    }
}
