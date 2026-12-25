// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The file of signatures beside a manifest or a key list (note 0042, section 2).

use crate::Error;
use crate::text::{self, Lines};
use alloc::string::String;
use alloc::vec::Vec;
use pbr_crypto::{ed25519, sha2::Sha512, slhdsa};

/// The longest signature file read. An SLH-DSA signature is some 40,000 characters, so this
/// holds several: an old key's and a new one's, and those of algorithms yet to come.
pub const MAX_SIGNATURES: usize = 512 << 10;

/// The most signatures of known algorithms one file may hold.
const MAX_KNOWN: usize = 16;

/// A way of signing. Each release carries a signature of **both** kinds, so it can still be
/// trusted if one of them is ever broken (decision 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Algorithm {
    /// Ed25519 (RFC 8032): small, fast and well tried, but a large quantum computer would
    /// break it.
    Ed25519,
    /// SLH-DSA-SHAKE-256s (FIPS 205): rests on nothing but a hash function, which no known
    /// computer to come would break. Its signatures are 29 KB.
    SlhDsa,
}

impl Algorithm {
    /// Every algorithm: a good signature of each is needed.
    pub const ALL: [Algorithm; 2] = [Algorithm::Ed25519, Algorithm::SlhDsa];

    /// Its name in the texts.
    pub fn name(self) -> &'static str {
        match self {
            Algorithm::Ed25519 => "ed25519",
            Algorithm::SlhDsa => "slh-dsa-shake-256s",
        }
    }

    pub(crate) fn by_name(name: &str) -> Option<Algorithm> {
        Algorithm::ALL.into_iter().find(|a| a.name() == name)
    }

    pub(crate) fn key_bytes(self) -> usize {
        match self {
            Algorithm::Ed25519 => 32,
            Algorithm::SlhDsa => slhdsa::PUBLIC_KEY_BYTES,
        }
    }

    pub(crate) fn verify(self, public: &[u8], message: &[u8], signature: &[u8]) -> bool {
        match self {
            Algorithm::Ed25519 => {
                // `try_into` gives an array only if the slice is exactly its length.
                let (Ok(p), Ok(s)) = (public.try_into(), signature.try_into()) else {
                    return false;
                };
                ed25519::verify(p, message, s)
            }
            Algorithm::SlhDsa => {
                let Ok(p) = public.try_into() else { return false };
                slhdsa::verify(p, message, b"", signature)
            }
        }
    }
}

/// Which key made a signature: the first 8 bytes of the public key's SHA-512. It only says which
/// key to try. A key made to have another's ID gains nothing, as the whole key does the checking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct KeyId(pub [u8; 8]);

impl KeyId {
    /// The ID of a public key.
    pub fn of(public: &[u8]) -> KeyId {
        let mut id = [0; 8];
        id.copy_from_slice(&Sha512::digest(public)[..8]);
        KeyId(id)
    }
}

/// One signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    /// How it was made.
    pub algorithm: Algorithm,
    /// The key it says it was made with.
    pub key: KeyId,
    /// The signature itself.
    pub bytes: Vec<u8>,
}

/// The signatures of one text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Signatures(pub Vec<Signature>);

impl Signatures {
    /// Reads a signature file. Lines of algorithms this program doesn't know are passed over, so
    /// a later release can add one without locking out the systems already installed.
    pub fn parse(text: &[u8]) -> Result<Signatures, Error> {
        let mut lines = Lines::new(text, MAX_SIGNATURES)?;
        let mut out: Vec<Signature> = Vec::new();
        while let Some([name, key, bytes]) = lines.fields::<3>()? {
            let key = KeyId(text::hex(key).ok_or(lines.bad())?);
            let Some(algorithm) = Algorithm::by_name(name) else { continue };
            // One signature a key, and not many: this is read before anything is known to be
            // signed, so nobody may make it cost much.
            if out.len() == MAX_KNOWN
                || out.iter().any(|s| (s.algorithm, s.key) == (algorithm, key))
            {
                return Err(lines.bad());
            }
            let bytes = text::base64(bytes).ok_or(lines.bad())?;
            out.push(Signature { algorithm, key, bytes });
        }
        Ok(Signatures(out))
    }

    /// The signatures as text.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for s in &self.0 {
            out.push_str(s.algorithm.name());
            out.push(' ');
            text::put_hex(&mut out, &s.key.0);
            out.push(' ');
            text::put_base64(&mut out, &s.bytes);
            out.push('\n');
        }
        out
    }
}
