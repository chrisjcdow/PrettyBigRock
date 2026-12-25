// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! HMAC (RFC 2104) and HKDF (RFC 5869), over SHA-256, SHA-384 and SHA-512.
//!
//! **HMAC** is a keyed hash: a fingerprint of a message that only the holder of the key can make,
//! so a reader who has the key too knows the message came from them and wasn't changed. It hashes
//! the message twice, wrapped in two versions of the key, which is what makes it safe where a
//! plain hash of key and message together isn't.
//!
//! **HKDF** turns a secret that isn't evenly random (say, the result of a key agreement) into as
//! many independent keys as are needed: *extract* concentrates the secret into one hash-sized key,
//! and *expand* draws keys from it, each labelled with what it is for. TLS 1.3's whole key
//! schedule is HKDF (RFC 8446, section 7.1; note 0039, section 4).
//!
//! A **trait** (`Hash` below) is Rust's way of saying what a type can do, so that one piece of code
//! works with every type that can: `Hmac<Sha256>` and `Hmac<Sha384>` are the same code with the
//! hash filled in. Keys are wiped from memory when an `Hmac` is dropped, as the hashes wipe
//! themselves.

use crate::sha2::{Sha256, Sha384, Sha512};
use crate::wipe::wipe;

/// A hash HMAC and HKDF can be built on.
pub trait Hash: Clone {
    /// The size of the blocks it consumes, in bytes.
    const BLOCK: usize;
    /// Its output: a byte array of the hash's size.
    type Output: AsRef<[u8]> + AsMut<[u8]> + Copy;
    /// An output of zeros, to fill in.
    const ZERO: Self::Output;
    /// A fresh hash.
    fn new() -> Self;
    /// Takes more of the message.
    fn update(&mut self, data: &[u8]);
    /// The fingerprint; then it is a fresh hash again.
    fn finish(&mut self) -> Self::Output;
}

impl Hash for Sha256 {
    const BLOCK: usize = 64;
    type Output = [u8; 32];
    const ZERO: [u8; 32] = [0; 32];
    fn new() -> Self {
        Sha256::new()
    }
    fn update(&mut self, data: &[u8]) {
        Sha256::update(self, data);
    }
    fn finish(&mut self) -> [u8; 32] {
        Sha256::finish(self)
    }
}

impl Hash for Sha384 {
    const BLOCK: usize = 128;
    type Output = [u8; 48];
    const ZERO: [u8; 48] = [0; 48];
    fn new() -> Self {
        Sha384::new()
    }
    fn update(&mut self, data: &[u8]) {
        Sha384::update(self, data);
    }
    fn finish(&mut self) -> [u8; 48] {
        Sha384::finish(self)
    }
}

impl Hash for Sha512 {
    const BLOCK: usize = 128;
    type Output = [u8; 64];
    const ZERO: [u8; 64] = [0; 64];
    fn new() -> Self {
        Sha512::new()
    }
    fn update(&mut self, data: &[u8]) {
        Sha512::update(self, data);
    }
    fn finish(&mut self) -> [u8; 64] {
        Sha512::finish(self)
    }
}

/// The largest block of the hashes here (SHA-384's and SHA-512's).
const MAX_BLOCK: usize = 128;

/// An HMAC being worked out: [`Hmac::new`] with the key, [`Hmac::update`] with the message, then
/// [`Hmac::finish`].
#[derive(Clone)]
pub struct Hmac<H: Hash> {
    inner: H,
    outer: H,
    used: bool,
}

impl<H: Hash> Hmac<H> {
    /// An HMAC with `key`, of any length (one longer than a block is hashed first, as RFC 2104
    /// says).
    pub fn new(key: &[u8]) -> Hmac<H> {
        let mut block = [0u8; MAX_BLOCK];
        if key.len() > H::BLOCK {
            let mut h = H::new();
            h.update(key);
            let mut digest = h.finish();
            block[..digest.as_ref().len()].copy_from_slice(digest.as_ref());
            wipe(digest.as_mut());
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let (mut ipad, mut opad) = ([0u8; MAX_BLOCK], [0u8; MAX_BLOCK]);
        for i in 0..H::BLOCK {
            ipad[i] = block[i] ^ 0x36;
            opad[i] = block[i] ^ 0x5c;
        }
        let (mut inner, mut outer) = (H::new(), H::new());
        inner.update(&ipad[..H::BLOCK]);
        outer.update(&opad[..H::BLOCK]);
        wipe(&mut block);
        wipe(&mut ipad);
        wipe(&mut opad);
        Hmac { inner, outer, used: false }
    }

    /// Takes more of the message.
    pub fn update(&mut self, data: &[u8]) {
        self.unused();
        self.inner.update(data);
    }

    fn unused(&self) {
        assert!(!self.used, "an HMAC used after it was finished");
    }

    /// The HMAC.
    ///
    /// Only once: it has no key any more after this, so using it again panics. (It would
    /// otherwise be taken by value; see `Sha256::finish` for why not.)
    pub fn finish(&mut self) -> H::Output {
        self.unused();
        self.used = true;
        let mut inner_digest = self.inner.finish();
        self.outer.update(inner_digest.as_ref());
        wipe(inner_digest.as_mut());
        self.outer.finish()
    }

    /// The HMAC of `data` with `key`, in one step.
    pub fn mac(key: &[u8], data: &[u8]) -> H::Output {
        let mut h = Hmac::<H>::new(key);
        h.update(data);
        h.finish()
    }
}

/// HKDF-Extract (RFC 5869, section 2.2): a pseudorandom key from input keying material `ikm`
/// and a `salt` (which may be empty: then a block of zeros, as the RFC says).
pub fn hkdf_extract<H: Hash>(salt: &[u8], ikm: &[u8]) -> H::Output {
    Hmac::<H>::mac(salt, ikm)
}

/// HKDF-Expand (RFC 5869, section 2.3): fills `out` with keying material drawn from `prk`
/// (an extracted key) for the purpose `info`. Answers `false`, leaving `out` zeroed, if `out` is
/// longer than the 255 hashes HKDF can give.
pub fn hkdf_expand<H: Hash>(prk: &[u8], info: &[u8], out: &mut [u8]) -> bool {
    let size = H::ZERO.as_ref().len();
    if out.len() > 255 * size {
        out.fill(0);
        return false;
    }
    let mut previous = H::ZERO;
    for (i, chunk) in out.chunks_mut(size).enumerate() {
        let mut h = Hmac::<H>::new(prk);
        // T(0) is empty; T(n) = HMAC(PRK, T(n-1) | info | n).
        if i > 0 {
            h.update(previous.as_ref());
        }
        h.update(info);
        h.update(&[(i + 1) as u8]);
        previous = h.finish();
        chunk.copy_from_slice(&previous.as_ref()[..chunk.len()]);
    }
    wipe(previous.as_mut());
    true
}
