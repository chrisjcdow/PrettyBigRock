// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! The three cipher suites offered (RFC 8446, appendix B.4; note 0039, section 4), each an
//! authenticated cipher (AEAD) and a hash.

use pbr_crypto::aes::AesGcm;
use pbr_crypto::poly1305;

/// A TLS 1.3 cipher suite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suite {
    /// TLS_AES_128_GCM_SHA256 (0x1301), the one every implementation must have.
    Aes128GcmSha256,
    /// TLS_AES_256_GCM_SHA384 (0x1302).
    Aes256GcmSha384,
    /// TLS_CHACHA20_POLY1305_SHA256 (0x1303).
    ChaCha20Poly1305Sha256,
}

impl Suite {
    /// Its number on the wire.
    pub fn code(self) -> u16 {
        match self {
            Suite::Aes128GcmSha256 => 0x1301,
            Suite::Aes256GcmSha384 => 0x1302,
            Suite::ChaCha20Poly1305Sha256 => 0x1303,
        }
    }

    /// The suite with number `c`, if it is one of these.
    pub fn from_code(c: u16) -> Option<Suite> {
        match c {
            0x1301 => Some(Suite::Aes128GcmSha256),
            0x1302 => Some(Suite::Aes256GcmSha384),
            0x1303 => Some(Suite::ChaCha20Poly1305Sha256),
            _ => None,
        }
    }

    /// Its name, as RFC 8446 writes it.
    pub fn name(self) -> &'static str {
        match self {
            Suite::Aes128GcmSha256 => "TLS_AES_128_GCM_SHA256",
            Suite::Aes256GcmSha384 => "TLS_AES_256_GCM_SHA384",
            Suite::ChaCha20Poly1305Sha256 => "TLS_CHACHA20_POLY1305_SHA256",
        }
    }

    /// The hash's length (SHA-256 or SHA-384).
    pub fn hash_len(self) -> usize {
        if self == Suite::Aes256GcmSha384 { 48 } else { 32 }
    }

    /// The cipher key's length.
    pub fn key_len(self) -> usize {
        if self == Suite::Aes128GcmSha256 { 16 } else { 32 }
    }
}

/// A suite's cipher with one key.
pub enum Aead {
    /// AES-GCM (128 or 256), boxed: its round keys are much larger than ChaCha20's key.
    Aes(alloc::boxed::Box<AesGcm>),
    /// ChaCha20-Poly1305 (its key, wiped when dropped).
    ChaCha(ChaChaKey),
}

/// ChaCha20-Poly1305's key, on the heap so that moving it leaves no copy (see `wipe::Secret`).
pub struct ChaChaKey(alloc::boxed::Box<[u8; 32]>);

impl Drop for ChaChaKey {
    fn drop(&mut self) {
        pbr_crypto::wipe::wipe(&mut *self.0);
    }
}

impl Aead {
    /// The cipher for `suite` with `key`, if it is the suite's key length.
    pub fn new(suite: Suite, key: &[u8]) -> Option<Aead> {
        if key.len() != suite.key_len() {
            return None;
        }
        Some(match suite {
            Suite::ChaCha20Poly1305Sha256 => {
                let mut k = ChaChaKey(alloc::boxed::Box::new([0; 32]));
                k.0.copy_from_slice(key);
                Aead::ChaCha(k)
            }
            _ => Aead::Aes(alloc::boxed::Box::new(AesGcm::new(key)?)),
        })
    }

    /// Encrypts `data` in place, answering the tag.
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
        match self {
            Aead::Aes(a) => a.seal(nonce, aad, data),
            Aead::ChaCha(k) => poly1305::seal(&k.0, nonce, aad, data),
        }
    }

    /// Checks `tag` and decrypts `data` in place; `false` (and `data` unusable) if the tag is
    /// wrong.
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], tag: &[u8; 16]) -> bool {
        match self {
            Aead::Aes(a) => a.open(nonce, aad, data, tag),
            Aead::ChaCha(k) => poly1305::open(&k.0, nonce, aad, data, tag),
        }
    }
}
