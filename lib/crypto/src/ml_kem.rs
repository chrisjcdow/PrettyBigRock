// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! ML-KEM, the post-quantum key-encapsulation mechanism of FIPS 203, at its 768 and 1024
//! levels. TLS uses ML-KEM-768 alongside X25519 (X25519MLKEM768), so that a connection's keys
//! stay secret even from a future computer that could break X25519 (note 0039, section 4).
//!
//! A **key-encapsulation mechanism** is key agreement in one round: one side publishes an
//! *encapsulation key*; the other uses it to make a random shared secret and a *ciphertext*
//! that carries it; only the holder of the matching *decapsulation key* can get the secret back
//! out of the ciphertext.
//!
//! ML-KEM's security rests on lattices: the "module learning with errors" problem, which no
//! known method, classical or quantum, solves at these sizes. Its numbers are polynomials of
//! degree below 256 whose coefficients are taken modulo q = 3329, multiplied quickly with the
//! **number-theoretic transform** (NTT), the modular cousin of the fast Fourier transform.
//!
//! Secrets touch only arithmetic with no branches or memory look-ups on their values. In
//! particular, nothing divides a secret by q: a division instruction can take longer for some
//! values than others (the "KyberSlash" attacks of 2024 found exactly that in other libraries),
//! so reduction and compression multiply by precomputed constants instead, which a test checks
//! against true division for every possible input. Decapsulation always does all its work and
//! chooses its answer with masks (FIPS 203's "implicit rejection").
//!
//! Written from FIPS 203 (August 2024), algorithm by algorithm; the algorithm numbers are the
//! standard's.

use crate::hide::{hidden, mask};
use crate::sha3::{Sha3_256, Sha3_512, Shake128, Shake256};
use crate::wipe::{Secret, clearing_stack, wipe, wipe_u32};
use alloc::vec;
use alloc::vec::Vec;

/// The modulus.
pub(crate) const Q: u32 = 3329;
/// Coefficients of a polynomial.
const N: usize = 256;

/// A parameter set (FIPS 203, section 8, table 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Params {
    /// The module's rank: polynomials in each vector.
    k: usize,
    /// The spread of the secret's and the first error's coefficients.
    eta1: usize,
    /// Bits per coefficient of the ciphertext's two parts.
    du: u32,
    dv: u32,
}

/// ML-KEM-768 (security category 3), TLS's.
pub const ML_KEM_768: Params = Params { k: 3, eta1: 2, du: 10, dv: 4 };
/// ML-KEM-1024 (security category 5), for long-lived secrets of our own.
pub const ML_KEM_1024: Params = Params { k: 4, eta1: 2, du: 11, dv: 5 };
/// The second error's spread, the same at every level.
const ETA2: usize = 2;

impl Params {
    /// The encapsulation key's length in bytes.
    pub const fn ek_len(self) -> usize {
        384 * self.k + 32
    }
    /// The decapsulation key's length in bytes.
    pub const fn dk_len(self) -> usize {
        768 * self.k + 96
    }
    /// The ciphertext's length in bytes.
    pub const fn ct_len(self) -> usize {
        32 * (self.du as usize * self.k + self.dv as usize)
    }
}

// ---- arithmetic modulo q, without division --------------------------------------------------

/// x − q if x ≥ q, else x, with no branch (x < 2q).
fn csub(x: u32) -> u32 {
    let d = x.wrapping_sub(Q);
    // The top bit of d is 1 exactly when x < q; the mask then keeps x.
    let mask = 0u32.wrapping_sub(hidden(u64::from(d >> 31)) as u32);
    (d & !mask) | (x & mask)
}

/// x mod q for any x below 2^32, by Barrett reduction: t ≈ x / q from a multiplication by
/// ⌊2^32 / q⌋ and a shift; x − t·q is then below 2q, and one subtraction finishes it.
pub(crate) fn reduce(x: u32) -> u32 {
    const M: u64 = (1u64 << 32) / Q as u64;
    let t = ((u64::from(x) * M) >> 32) as u32;
    csub(x - t * Q)
}

/// ⌊num / q⌋ for num below 2^23 (what compression divides), by a multiplication and a shift:
/// ⌈2^35 / q⌉ is close enough to 2^35 / q that the result is exact over the whole range, which
/// `ml_kem_division_free` in the tests checks for every value.
pub(crate) fn div_q(num: u32) -> u32 {
    const M: u64 = (1u64 << 35).div_ceil(Q as u64);
    ((u64::from(num) * M) >> 35) as u32
}

/// Compress_d (FIPS 203, equation 4.7): ⌈(2^d / q) · x⌋ mod 2^d.
pub(crate) fn compress(x: u32, d: u32) -> u32 {
    div_q((x << d) + Q / 2) & ((1 << d) - 1)
}

/// Decompress_d (equation 4.8): ⌈(q / 2^d) · y⌋.
fn decompress(y: u32, d: u32) -> u32 {
    (y * Q + (1 << (d - 1))) >> d
}

/// The 7-bit reversal of i.
const fn bitrev7(i: usize) -> usize {
    let mut r = 0;
    let mut b = 0;
    while b < 7 {
        r |= ((i >> b) & 1) << (6 - b);
        b += 1;
    }
    r
}

/// a^e mod q, at compile time.
const fn pow_mod(a: u32, mut e: usize) -> u32 {
    let (mut r, mut base) = (1u64, a as u64);
    while e > 0 {
        if e & 1 == 1 {
            r = r * base % Q as u64;
        }
        base = base * base % Q as u64;
        e >>= 1;
    }
    r as u32
}

/// ζ^BitRev7(i) for i from 0 to 127, ζ = 17 being a primitive 256th root of unity mod q
/// (FIPS 203, appendix A), worked out when the program is built.
const ZETAS: [u32; 128] = {
    let mut z = [0u32; 128];
    let mut i = 0;
    while i < 128 {
        z[i] = pow_mod(17, bitrev7(i));
        i += 1;
    }
    z
};

/// ζ^(2·BitRev7(i) + 1), for multiplying in the NTT domain (appendix A).
const GAMMAS: [u32; 128] = {
    let mut g = [0u32; 128];
    let mut i = 0;
    while i < 128 {
        g[i] = pow_mod(17, 2 * bitrev7(i) + 1);
        i += 1;
    }
    g
};

/// A polynomial: 256 coefficients, each below q.
type Poly = [u32; N];

/// Algorithm 9: the NTT, in place.
fn ntt(f: &mut Poly) {
    let mut i = 1;
    let mut len = 128;
    while len >= 2 {
        for start in (0..N).step_by(2 * len) {
            let zeta = ZETAS[i];
            i += 1;
            for j in start..start + len {
                let t = reduce(zeta * f[j + len]);
                f[j + len] = csub(f[j] + Q - t);
                f[j] = csub(f[j] + t);
            }
        }
        len /= 2;
    }
}

/// Algorithm 10: the inverse NTT, in place.
fn ntt_inverse(f: &mut Poly) {
    let mut i = 127;
    let mut len = 2;
    while len <= 128 {
        for start in (0..N).step_by(2 * len) {
            let zeta = ZETAS[i];
            i -= 1;
            for j in start..start + len {
                let t = f[j];
                f[j] = csub(t + f[j + len]);
                f[j + len] = reduce(zeta * (f[j + len] + Q - t));
            }
        }
        len *= 2;
    }
    // 3303 = 128⁻¹ mod q.
    for c in f.iter_mut() {
        *c = reduce(*c * 3303);
    }
}

/// Algorithms 11 and 12: the product of two polynomials in the NTT domain, added to `acc`.
fn multiply_add(acc: &mut Poly, f: &Poly, g: &Poly) {
    for i in 0..128 {
        let (a0, a1, b0, b1) = (f[2 * i], f[2 * i + 1], g[2 * i], g[2 * i + 1]);
        let c0 = reduce(a0 * b0) + reduce(reduce(a1 * b1) * GAMMAS[i]);
        let c1 = reduce(a0 * b1) + reduce(a1 * b0);
        acc[2 * i] = reduce(acc[2 * i] + c0);
        acc[2 * i + 1] = reduce(acc[2 * i + 1] + c1);
    }
}

fn add(a: &mut Poly, b: &Poly) {
    for (x, y) in a.iter_mut().zip(b) {
        *x = csub(*x + y);
    }
}

// ---- encoding ---------------------------------------------------------------------------------

/// Algorithm 5, ByteEncode_d: 256 coefficients of d bits each, packed little-endian.
fn byte_encode(f: &Poly, d: u32, out: &mut [u8]) {
    let mut acc: u64 = 0;
    let mut bits = 0;
    let mut at = 0;
    for c in f {
        acc |= u64::from(*c) << bits;
        bits += d;
        while bits >= 8 {
            out[at] = acc as u8;
            at += 1;
            acc >>= 8;
            bits -= 8;
        }
    }
}

/// Algorithm 6, ByteDecode_d. For d = 12 the values are taken modulo q, as the standard says;
/// keys with one at or above q are refused before this (see [`below_q`]).
fn byte_decode(b: &[u8], d: u32) -> Poly {
    let mut f = [0u32; N];
    let mut acc: u64 = 0;
    let mut bits = 0;
    let mut at = 0;
    let mask = (1u64 << d) - 1;
    for c in f.iter_mut() {
        while bits < d {
            acc |= u64::from(b[at]) << bits;
            at += 1;
            bits += 8;
        }
        *c = (acc & mask) as u32;
        acc >>= d;
        bits -= d;
        if d == 12 {
            *c = csub(*c);
        }
    }
    f
}

// ---- sampling ---------------------------------------------------------------------------------

/// Algorithm 7, SampleNTT: a polynomial in the NTT domain from SHAKE128(ρ ‖ j ‖ i), keeping the
/// 12-bit values below q. Only public values are involved (ρ is part of the public key), so the
/// rejections taking varying time is no leak.
fn sample_ntt(rho: &[u8], j: u8, i: u8) -> Poly {
    let mut x = Shake128::new();
    x.update(rho);
    x.update(&[j, i]);
    let mut a = [0u32; N];
    let mut have = 0;
    let mut c = [0u8; 168];
    while have < N {
        x.squeeze(&mut c);
        for t in c.chunks(3) {
            let d1 = u32::from(t[0]) | (u32::from(t[1]) & 15) << 8;
            let d2 = u32::from(t[1]) >> 4 | u32::from(t[2]) << 4;
            for d in [d1, d2] {
                if d < Q && have < N {
                    a[have] = d;
                    have += 1;
                }
            }
        }
    }
    a
}

/// Algorithm 8, SamplePolyCBD_η: coefficients from the centred binomial distribution, from
/// PRF_η(s, b) = SHAKE256(s ‖ b), 64η bytes. Into `f`, as it is a secret: a copy on its way back
/// couldn't be wiped.
fn sample_cbd(s: &[u8], b: u8, eta: usize, f: &mut Poly) {
    let mut bytes = [0u8; 64 * 3];
    let bytes = &mut bytes[..64 * eta];
    let mut x = Shake256::new();
    x.update(s);
    x.update(&[b]);
    x.squeeze(bytes);
    let bit = |i: usize| u32::from((bytes[i / 8] >> (i % 8)) & 1);
    for (i, c) in f.iter_mut().enumerate() {
        let (mut x, mut y) = (0, 0);
        for j in 0..eta {
            x += bit(2 * i * eta + j);
            y += bit(2 * i * eta + eta + j);
        }
        *c = csub(x + Q - y);
    }
    wipe(bytes);
}

/// `k` secret polynomials in the NTT domain, sampled with the numbers from 0 on. The caller wipes
/// them.
fn secret_vector(p: Params, seed: &[u8]) -> Vec<Poly> {
    let mut v = vec![[0u32; N]; p.k];
    for (n, f) in v.iter_mut().enumerate() {
        sample_cbd(seed, n as u8, p.eta1, f);
        ntt(f);
    }
    v
}

// ---- K-PKE, the encryption scheme underneath (section 5) ------------------------------------

/// The matrix Â (or its transpose) from ρ, row by row: Â[i][j] is SampleNTT(ρ ‖ j ‖ i)
/// (algorithm 13, line 6), so its transpose's [i][j] is SampleNTT(ρ ‖ i ‖ j).
fn matrix(p: Params, rho: &[u8], transpose: bool) -> Vec<Poly> {
    let mut a = Vec::with_capacity(p.k * p.k);
    for i in 0..p.k {
        for j in 0..p.k {
            let (first, second) = if transpose { (i, j) } else { (j, i) };
            a.push(sample_ntt(rho, first as u8, second as u8));
        }
    }
    a
}

/// Algorithm 13, K-PKE.KeyGen: the encryption key, and the decryption key into `dk`, from seed d.
fn pke_keygen(p: Params, d: &[u8; 32], dk: &mut [u8]) -> Vec<u8> {
    let mut g = Sha3_512::new();
    g.update(d);
    g.update(&[p.k as u8]);
    let mut seeds = g.finish();
    let (rho, sigma) = seeds.split_at(32);
    let a = matrix(p, rho, false);
    let mut s = secret_vector(p, sigma);
    let mut ek = vec![0u8; p.ek_len()];
    let mut e = [0u32; N];
    for i in 0..p.k {
        sample_cbd(sigma, (p.k + i) as u8, p.eta1, &mut e);
        ntt(&mut e);
        let mut t = [0u32; N];
        for j in 0..p.k {
            multiply_add(&mut t, &a[i * p.k + j], &s[j]);
        }
        add(&mut t, &e);
        byte_encode(&t, 12, &mut ek[384 * i..384 * (i + 1)]);
        byte_encode(&s[i], 12, &mut dk[384 * i..384 * (i + 1)]);
    }
    ek[384 * p.k..].copy_from_slice(rho);
    for f in s.iter_mut().chain([&mut e]) {
        wipe_u32(f);
    }
    wipe(&mut seeds);
    ek
}

/// Algorithm 14, K-PKE.Encrypt: message m under encryption key ek, with randomness r.
fn pke_encrypt(p: Params, ek: &[u8], m: &[u8; 32], r: &[u8]) -> Vec<u8> {
    let rho = &ek[384 * p.k..];
    let t: Vec<Poly> = (0..p.k).map(|i| byte_decode(&ek[384 * i..384 * (i + 1)], 12)).collect();
    let a_t = matrix(p, rho, true);
    let mut y = secret_vector(p, r);
    let mut n = p.k as u8;
    let (mut e1, mut e2, mut u) = ([0u32; N], [0u32; N], [0u32; N]);
    let mut c = vec![0u8; p.ct_len()];
    let du_len = 32 * p.du as usize;
    for i in 0..p.k {
        sample_cbd(r, n, ETA2, &mut e1);
        n += 1;
        u.fill(0);
        for j in 0..p.k {
            multiply_add(&mut u, &a_t[i * p.k + j], &y[j]);
        }
        ntt_inverse(&mut u);
        add(&mut u, &e1);
        for x in u.iter_mut() {
            *x = compress(*x, p.du);
        }
        byte_encode(&u, p.du, &mut c[du_len * i..du_len * (i + 1)]);
    }
    sample_cbd(r, n, ETA2, &mut e2);
    let mut v = [0u32; N];
    for j in 0..p.k {
        multiply_add(&mut v, &t[j], &y[j]);
    }
    ntt_inverse(&mut v);
    add(&mut v, &e2);
    // Each secret bit of the message becomes 0 or q/2: hidden, so that this can't become a
    // branch on it (which is the one compilers have been seen to make).
    let mut mu = [0u32; N];
    for (i, x) in mu.iter_mut().enumerate() {
        *x = decompress(hidden(u64::from(m[i / 8] >> (i % 8) & 1)) as u32, 1);
    }
    add(&mut v, &mu);
    for x in v.iter_mut() {
        *x = compress(*x, p.dv);
    }
    byte_encode(&v, p.dv, &mut c[du_len * p.k..]);
    // (`u` and `v` too: when this is done again to check a ciphertext that turns out not to be
    // ours, what it gives is a secret.)
    for f in y.iter_mut().chain([&mut e1, &mut e2, &mut mu, &mut u, &mut v]) {
        wipe_u32(f);
    }
    c
}

/// Algorithm 15, K-PKE.Decrypt: the message in ciphertext c, with decryption key dk, into `m`.
fn pke_decrypt(p: Params, dk: &[u8], c: &[u8], m: &mut [u8; 32]) {
    let du_len = 32 * p.du as usize;
    let mut w = [0u32; N];
    for i in 0..p.k {
        let mut u =
            byte_decode(&c[du_len * i..du_len * (i + 1)], p.du).map(|x| decompress(x, p.du));
        ntt(&mut u);
        let mut s = byte_decode(&dk[384 * i..384 * (i + 1)], 12);
        multiply_add(&mut w, &s, &u);
        wipe_u32(&mut s);
    }
    ntt_inverse(&mut w);
    let v = byte_decode(&c[du_len * p.k..], p.dv).map(|x| decompress(x, p.dv));
    for (w, v) in w.iter_mut().zip(&v) {
        *w = compress(csub(v + Q - *w), 1);
    }
    byte_encode(&w, 1, m);
    wipe_u32(&mut w);
}

// ---- ML-KEM (section 6 and 7) ---------------------------------------------------------------

/// More than making a key, encapsulating or decapsulating uses of the stack.
const STACK: usize = 32 * 1024;

/// A decapsulation key, wiped from memory when dropped.
pub struct DecapsulationKey {
    params: Params,
    bytes: Secret,
}

/// Algorithm 16, ML-KEM.KeyGen_internal: the encapsulation key and the decapsulation key from
/// the two 32-byte seeds d and z, which must be random (the kernel's generator, note 0036).
pub fn keygen(p: Params, d: &[u8; 32], z: &[u8; 32]) -> (Vec<u8>, DecapsulationKey) {
    clearing_stack::<STACK, _>(|| keygen_with(p, d, z))
}

fn keygen_with(p: Params, d: &[u8; 32], z: &[u8; 32]) -> (Vec<u8>, DecapsulationKey) {
    // The whole key's space at once: a `Vec` that grows leaves its old bytes behind, unwiped.
    let mut dk = Secret::zeros(p.dk_len());
    let (dk_pke, rest) = dk.split_at_mut(384 * p.k);
    let ek = pke_keygen(p, d, dk_pke);
    let (inside, rest) = rest.split_at_mut(ek.len());
    inside.copy_from_slice(&ek);
    rest[..32].copy_from_slice(&Sha3_256::digest(&ek));
    rest[32..].copy_from_slice(z);
    (ek, DecapsulationKey { params: p, bytes: dk })
}

/// Section 7.2's check of an encapsulation key: the right length, and every coefficient below
/// q.
fn ek_ok(p: Params, ek: &[u8]) -> bool {
    ek.len() == p.ek_len() && below_q(&ek[..384 * p.k])
}

/// Whether every 12-bit number in `bytes` is below q: a number's top bits are 1 after taking q
/// away only if it was. All are looked at, whatever the first ones are.
fn below_q(bytes: &[u8]) -> bool {
    let mut all = 1;
    for b in bytes.chunks_exact(3) {
        let (x, y, z) = (u32::from(b[0]), u32::from(b[1]), u32::from(b[2]));
        for c in [x | (y & 15) << 8, y >> 4 | z << 4] {
            all &= c.wrapping_sub(Q) >> 31;
        }
    }
    all == 1
}

/// Algorithm 17, ML-KEM.Encaps_internal: the ciphertext and the shared secret for encapsulation
/// key `ek`, from 32 random bytes `m` (the kernel's generator). `None` if `ek` fails section
/// 7.2's check.
pub fn encapsulate(p: Params, ek: &[u8], m: &[u8; 32]) -> Option<(Vec<u8>, Secret)> {
    clearing_stack::<STACK, _>(|| encapsulate_with(p, ek, m))
}

fn encapsulate_with(p: Params, ek: &[u8], m: &[u8; 32]) -> Option<(Vec<u8>, Secret)> {
    if !ek_ok(p, ek) {
        return None;
    }
    let mut g = Sha3_512::new();
    g.update(m);
    g.update(&Sha3_256::digest(ek));
    let mut kr = g.finish();
    let c = pke_encrypt(p, ek, m, &kr[32..]);
    let k = Secret::copy_of(&kr[..32]);
    wipe(&mut kr);
    Some((c, k))
}

impl DecapsulationKey {
    /// A decapsulation key from its bytes, if they are the right length and the hash of the
    /// encapsulation key inside it matches (section 7.3's check), and every number in it is
    /// below q (which the standard doesn't ask, but no key made as it says is otherwise).
    pub fn from_bytes(p: Params, bytes: &[u8]) -> Option<DecapsulationKey> {
        if bytes.len() != p.dk_len() {
            return None;
        }
        let ek = &bytes[384 * p.k..768 * p.k + 32];
        let h = &bytes[768 * p.k + 32..768 * p.k + 64];
        (Sha3_256::digest(ek) == *h && below_q(&bytes[..384 * p.k]) && ek_ok(p, ek))
            .then(|| DecapsulationKey { params: p, bytes: Secret::copy_of(bytes) })
    }

    /// The key's bytes (to keep it), which are secret.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Algorithm 18, ML-KEM.Decaps_internal: the shared secret in ciphertext `c`, or `None` if
    /// it is the wrong length. A ciphertext that wasn't made for this key gives a secret all the
    /// same, a pseudorandom one derived from it and the key's z ("implicit rejection"), so that
    /// a forger learns nothing from the answer; the work done is the same either way.
    pub fn decapsulate(&self, c: &[u8]) -> Option<Secret> {
        clearing_stack::<STACK, _>(|| self.decapsulate_with(c))
    }

    fn decapsulate_with(&self, c: &[u8]) -> Option<Secret> {
        let p = self.params;
        if c.len() != p.ct_len() {
            return None;
        }
        let dk = &self.bytes;
        let (dk_pke, rest) = dk.split_at(384 * p.k);
        let (ek, rest) = rest.split_at(384 * p.k + 32);
        let (h, z) = rest.split_at(32);
        let mut m = [0; 32];
        pke_decrypt(p, dk_pke, c, &mut m);
        let mut g = Sha3_512::new();
        g.update(&m);
        g.update(h);
        let mut kr = g.finish();
        let mut rejected = [0u8; 32];
        let mut j = Shake256::new();
        j.update(z);
        j.update(c);
        j.squeeze(&mut rejected);
        let mut again = pke_encrypt(p, ek, &m, &kr[32..]);
        // Equal without a branch on where they differ.
        let same = crate::poly1305::equal(&again, c);
        let mask = mask(same) as u8;
        let mut k = Secret::zeros(32);
        for i in 0..32 {
            k[i] = (kr[i] & mask) | (rejected[i] & !mask);
        }
        wipe(&mut again);
        wipe(&mut kr);
        wipe(&mut m);
        wipe(&mut rejected);
        Some(k)
    }
}

#[cfg(test)]
pub(crate) mod internals {
    //! For the tests: the pieces checked on their own.
    pub(crate) use super::{Q, compress, div_q, reduce};
}
