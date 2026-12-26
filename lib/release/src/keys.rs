// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The trusted keys (note 0042, section 4), and checking signatures against them.
//!
//! There are two kinds, as in TUF, the update framework designed for Python's package index.
//! **Release keys** sign releases. **Root keys** sign only new lists of keys, so a release key
//! that is lost or stolen can be replaced by an update. The root keys are used so rarely that
//! they can be kept on paper.

use crate::manifest::Manifest;
use crate::signatures::{Algorithm, KeyId, Signature, Signatures};
use crate::text::{self, Lines};
use crate::{Error, MAX_TEXT};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use pbr_crypto::sha3::Shake256;
use pbr_crypto::wipe::Secret;
use pbr_crypto::{ed25519, slhdsa};

const HEADER: [&str; 2] = ["pbr-keys", "1"];

/// What a key is trusted to sign.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Trust {
    /// Releases.
    Release,
    /// New key lists, and nothing else.
    Root,
}

impl Trust {
    fn name(self) -> &'static str {
        match self {
            Trust::Release => "release",
            Trust::Root => "root",
        }
    }
}

/// A public key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    /// What it may sign.
    pub trust: Trust,
    /// The algorithm it is for.
    pub algorithm: Algorithm,
    /// The key itself.
    pub public: Vec<u8>,
}

/// The keys that are trusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyList {
    /// Goes up by at least one with every new list, so an old one can't be brought back.
    pub version: u32,
    /// The keys.
    pub keys: Vec<Key>,
}

impl KeyList {
    /// Reads a key list. **It says nothing about who wrote it**: this is for the list built into
    /// a program. One that came from anywhere else goes through [`KeyList::check_new_list`].
    pub fn parse(text: &[u8]) -> Result<KeyList, Error> {
        let mut lines = Lines::new(text, MAX_TEXT)?;
        if lines.value(HEADER[0])? != HEADER[1] {
            return Err(lines.bad());
        }
        let version = lines.number("version")?;
        let mut keys: Vec<Key> = Vec::new();
        while let Some([trust, algorithm, id, public]) = lines.fields::<4>()? {
            let key = (|| {
                let trust =
                    [Trust::Release, Trust::Root].into_iter().find(|t| t.name() == trust)?;
                let algorithm = Algorithm::by_name(algorithm)?;
                let public = text::base64(public)?;
                let good = public.len() == algorithm.key_bytes()
                    && KeyId(text::hex(id)?) == KeyId::of(&public)
                    // One key can't have both kinds of trust, or be listed twice.
                    && !keys.iter().any(|k| k.public == public);
                good.then_some(Key { trust, algorithm, public })
            })();
            keys.push(key.ok_or(lines.bad())?);
        }
        // A list without a key of each kind could never accept a release, or be replaced: the
        // machine that took it could not be updated again.
        for trust in [Trust::Release, Trust::Root] {
            for a in Algorithm::ALL {
                if !keys.iter().any(|k| (k.trust, k.algorithm) == (trust, a)) {
                    return Err(Error::Line(lines.count() + 1));
                }
            }
        }
        Ok(KeyList { version, keys })
    }

    /// The list as text.
    pub fn to_text(&self) -> String {
        let mut out = format!("{} {}\nversion {}\n", HEADER[0], HEADER[1], self.version);
        for k in &self.keys {
            out.push_str(&format!("{} {} ", k.trust.name(), k.algorithm.name()));
            text::put_hex(&mut out, &KeyId::of(&k.public).0);
            out.push(' ');
            text::put_base64(&mut out, &k.public);
            out.push('\n');
        }
        out
    }

    /// Whether `text` carries, for every algorithm, a good signature by a key trusted for
    /// `trust`.
    fn check(&self, trust: Trust, text: &[u8], signatures: &Signatures) -> Result<(), Error> {
        for a in Algorithm::ALL {
            let signed =
                self.keys.iter().filter(|k| (k.trust, k.algorithm) == (trust, a)).any(|k| {
                    let id = KeyId::of(&k.public);
                    let mut by_it = signatures.0.iter().filter(|s| (s.algorithm, s.key) == (a, id));
                    by_it.any(|s| a.verify(&k.public, text, &s.bytes))
                });
            if !signed {
                return Err(Error::NotSigned(a));
            }
        }
        Ok(())
    }

    /// Checks a manifest's signatures against the release keys, and only then reads it.
    pub fn check_manifest(&self, text: &[u8], signatures: &[u8]) -> Result<Manifest, Error> {
        if text.len() > MAX_TEXT {
            return Err(Error::TooLong);
        }
        self.check(Trust::Release, text, &Signatures::parse(signatures)?)?;
        Manifest::parse(text)
    }

    /// As [`KeyList::check_manifest`], for a system that may have a key list with it, [`NEW_KEYS`]
    /// and its signatures: if this list's release keys didn't sign the manifest, a newer list signed
    /// by this one's root keys may say who else can. `brought` reads the two, and is called
    /// only then.
    ///
    /// The list speaks only for the system it came with, not for others on the disk. A stolen
    /// key stops being trusted when the program checking has the new list built in.
    pub fn check_system<B: AsRef<[u8]>>(
        &self,
        text: &[u8],
        signatures: &[u8],
        brought: impl FnOnce() -> Option<(B, B)>,
    ) -> Result<Manifest, Error> {
        let first = self.check_manifest(text, signatures);
        // (A manifest that is signed but can't be read isn't helped by other keys.)
        let Err(Error::NotSigned(_)) = first else { return first };
        let Some((list, by)) = brought() else { return first };
        // An old list, or this very one, has nothing to add to what was found already.
        match self.check_new_list(list.as_ref(), by.as_ref()) {
            Err(Error::OldKeys) => first,
            new => new?.check_manifest(text, signatures),
        }
    }

    /// Checks a new key list against this one's root keys. It must be newer than this one.
    pub fn check_new_list(&self, text: &[u8], signatures: &[u8]) -> Result<KeyList, Error> {
        if text.len() > MAX_TEXT {
            return Err(Error::TooLong);
        }
        self.check(Trust::Root, text, &Signatures::parse(signatures)?)?;
        let list = KeyList::parse(text)?;
        if list.version > self.version { Ok(list) } else { Err(Error::OldKeys) }
    }
}

/// A secret key of each algorithm: what signs a release, or a key list.
pub struct SigningKeys {
    /// The Ed25519 key.
    pub ed25519: ed25519::SecretKey,
    /// The SLH-DSA key.
    pub slhdsa: slhdsa::SecretKey,
}

impl SigningKeys {
    /// The pair of keys for `trust` that come from `seed`, 32 random bytes. So a pair is kept by
    /// keeping its seed, which is short enough to copy onto paper by hand. Each key gets bytes of
    /// its own out of SHAKE256, a hash function that can't be run backwards: whoever learns
    /// one key (by breaking its algorithm, say) learns nothing about the seed or the other.
    pub fn from_seed(trust: Trust, seed: &[u8; 32]) -> SigningKeys {
        // On the heap, and wiped when it goes.
        let mut out = Secret::zeros(32 + 3 * 32);
        let mut h = Shake256::new();
        h.update(b"PrettyBigRock signing keys 1 ");
        h.update(trust.name().as_bytes());
        h.update(b" ");
        h.update(seed);
        h.squeeze(&mut out);
        let part = |i: usize| -> &[u8; 32] {
            out[32 * i..].first_chunk().expect("four times 32 bytes were made")
        };
        SigningKeys {
            ed25519: ed25519::SecretKey::from_seed(part(0)),
            slhdsa: slhdsa::SecretKey::from_seeds(part(1), part(2), part(3)),
        }
    }

    /// The public halves, trusted for `trust`.
    pub fn public(&self, trust: Trust) -> [Key; 2] {
        [
            Key { trust, algorithm: Algorithm::Ed25519, public: self.ed25519.public().into() },
            Key { trust, algorithm: Algorithm::SlhDsa, public: self.slhdsa.public().into() },
        ]
    }

    /// Signs `text` with both. Signing with SLH-DSA takes seconds. `None` only if that fails,
    /// which it doesn't with the empty context used here.
    pub fn sign(&self, text: &[u8]) -> Option<Signatures> {
        let signature = |algorithm, public: &[u8], bytes| Signature {
            algorithm,
            key: KeyId::of(public),
            bytes,
        };
        Some(Signatures(alloc::vec![
            signature(Algorithm::Ed25519, &self.ed25519.public(), self.ed25519.sign(text).to_vec()),
            signature(Algorithm::SlhDsa, &self.slhdsa.public(), self.slhdsa.sign(text, b"")?),
        ]))
    }
}
