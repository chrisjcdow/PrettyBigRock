// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Signed releases (docs/design/0042-releases-people-can-trust.md, sections 2 and 4).
//!
//! A **digital signature** is a number that only the holder of a secret key can make for a given
//! file, and that anyone can check with the matching public key. What PrettyBigRock signs is a
//! short text, the **release manifest**, which lists every file of a release with its size and
//! its **hash** (a fingerprint: nobody can make two files with the same SHA-512). So one
//! signature answers for all the files, and a file is checked by hashing it.
//!
//! Three kinds of text, one item per line:
//!
//! - [`Manifest`]: a release, or what one slot of the boot partition holds;
//! - [`Signatures`]: signatures of a text, each naming its algorithm and key;
//! - [`KeyList`]: the public keys that are trusted, and the root keys that may replace them.
//!
//! The way in is [`KeyList::check_manifest`], for a manifest, and [`KeyList::check_new_list`],
//! for a new key list (or [`KeyList::check_system`], where one may have come with the other). All check the signatures **before** reading the text, so whatever an
//! attacker could do with a cleverly broken manifest needs a signature first.
//!
//! The loaders, the update service, the image writer and the build tool all use this, so it
//! needs only `alloc` (a heap), not an operating system. The readers are strict: each text has
//! exactly one way to be written, and anything else is refused.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod keys;
mod manifest;
mod signatures;
pub mod text;

pub use keys::{Key, KeyList, SigningKeys, Trust};
pub use manifest::{FileEntry, Manifest};
pub use signatures::{Algorithm, KeyId, MAX_SIGNATURES, Signature, Signatures};

/// The key list that both loaders and the update service trust.
///
/// In everything built from this repository they are the public test keys, so a signature says only
/// that the files are whole, and the system says it is a development build. A build for a release
/// (`cargo xtask build --for-release`) trusts the release keys, and **only** those: `#[cfg]` leaves
/// the other line out of the program altogether.
#[cfg(not(pbr_release_build))]
pub const TRUSTED: &[u8] = include_bytes!("../../../keys/test/keys.txt");
/// The key list that both loaders and the update service trust: the release keys.
#[cfg(pbr_release_build)]
pub const TRUSTED: &[u8] = include_bytes!("../../../keys/release/keys.txt");

/// The file beside a system's manifest that holds a new key list, if it came with one, and the root
/// keys' signatures of it (see [`KeyList::check_system`]).
pub const NEW_KEYS: [&str; 2] = ["keys", "keys.sig"];

/// The longest manifest or key list read, in bytes.
pub const MAX_TEXT: usize = 64 << 10;

/// Why something wasn't accepted. The words are for a person; nothing decides by them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Longer than [`MAX_TEXT`] (or, for signatures, their own limit).
    TooLong,
    /// The text isn't written as it must be, first at this line (counting from 1).
    Line(usize),
    /// No good signature by a trusted key, for an algorithm that must have one.
    NotSigned(Algorithm),
    /// A key list no newer than the one in use.
    OldKeys,
    /// A file isn't in the manifest, or isn't what the manifest says.
    WrongFile,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::TooLong => write!(f, "it is too long"),
            Error::Line(n) => write!(f, "line {n} isn't written as it must be"),
            Error::NotSigned(a) => {
                write!(f, "it has no good {} signature by a trusted key", a.name())
            }
            Error::OldKeys => write!(f, "its key list is no newer than the one in use"),
            Error::WrongFile => write!(f, "a file isn't what the manifest says"),
        }
    }
}

#[cfg(test)]
mod tests;
