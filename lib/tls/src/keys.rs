// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! TLS 1.3's key schedule (RFC 8446, section 7).
//!
//! Every key of a connection comes from one shared secret (the key exchange's result) through
//! a chain of HKDF steps: an *early* secret, then a *handshake* secret mixed with the shared
//! secret, then a *master* secret. From each, labelled secrets are drawn for each direction,
//! each bound to the **transcript** so far (the hash of every handshake message sent and
//! received), so that a change to any message changes every key after it. From each traffic
//! secret come the cipher's key and IV, and the *finished* key that proves both sides saw the
//! same handshake.
//!
//! Each comes as a [`Secret`], which wipes itself when dropped.

use crate::suite::Suite;
use alloc::vec::Vec;
use pbr_crypto::hmac::{Hmac, hkdf_expand, hkdf_extract};
use pbr_crypto::sha2::{Sha256, Sha384};
use pbr_crypto::wipe::{Secret, wipe};

/// HKDF-Expand-Label (section 7.1): `len` bytes from `secret` for `label` (to which "tls13 " is
/// prefixed) and `context`.
pub fn expand_label(
    suite: Suite,
    secret: &[u8],
    label: &[u8],
    context: &[u8],
    len: usize,
) -> Secret {
    let mut info = Vec::with_capacity(10 + label.len() + context.len());
    info.extend_from_slice(&(len as u16).to_be_bytes());
    info.push((6 + label.len()) as u8);
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label);
    info.push(context.len() as u8);
    info.extend_from_slice(context);
    let mut out = Secret::zeros(len);
    // `len` is never more than a hash's worth here, well within HKDF's limit.
    let _ = match suite.hash_len() {
        32 => hkdf_expand::<Sha256>(secret, &info, &mut out),
        _ => hkdf_expand::<Sha384>(secret, &info, &mut out),
    };
    out
}

/// `bytes` as a [`Secret`], and wiped where they were.
fn kept<const N: usize>(mut bytes: [u8; N]) -> Secret {
    let s = Secret::copy_of(&bytes);
    wipe(&mut bytes);
    s
}

/// HKDF-Extract with the suite's hash.
pub fn extract(suite: Suite, salt: &[u8], ikm: &[u8]) -> Secret {
    match suite.hash_len() {
        32 => kept(hkdf_extract::<Sha256>(salt, ikm)),
        _ => kept(hkdf_extract::<Sha384>(salt, ikm)),
    }
}

/// Derive-Secret (section 7.1): a hash's worth from `secret` for `label` and a transcript hash.
pub fn derive_secret(suite: Suite, secret: &[u8], label: &[u8], transcript_hash: &[u8]) -> Secret {
    expand_label(suite, secret, label, transcript_hash, suite.hash_len())
}

/// The hash of nothing, for the "derived" steps.
fn empty_hash(suite: Suite) -> Vec<u8> {
    match suite.hash_len() {
        32 => Sha256::digest(b"").to_vec(),
        _ => Sha384::digest(b"").to_vec(),
    }
}

/// The handshake secret, from the key exchange's shared secret (no pre-shared key: the early
/// secret is extracted from zeros).
pub fn handshake_secret(suite: Suite, shared: &[u8]) -> Secret {
    let zeros = alloc::vec![0u8; suite.hash_len()];
    let early = extract(suite, &[], &zeros);
    let salt = derive_secret(suite, &early, b"derived", &empty_hash(suite));
    extract(suite, &salt, shared)
}

/// The master secret, from the handshake secret.
pub fn master_secret(suite: Suite, handshake: &[u8]) -> Secret {
    let salt = derive_secret(suite, handshake, b"derived", &empty_hash(suite));
    let zeros = alloc::vec![0u8; suite.hash_len()];
    extract(suite, &salt, &zeros)
}

/// The cipher key and IV for a traffic secret (section 7.3).
pub fn traffic_keys(suite: Suite, secret: &[u8]) -> (Secret, Secret) {
    (
        expand_label(suite, secret, b"key", b"", suite.key_len()),
        expand_label(suite, secret, b"iv", b"", 12),
    )
}

/// A Finished message's verify_data (section 4.4.4): HMAC, with the finished key drawn from
/// `base` (a handshake traffic secret), of the transcript hash.
pub fn finished(suite: Suite, base: &[u8], transcript_hash: &[u8]) -> Secret {
    let key = expand_label(suite, base, b"finished", b"", suite.hash_len());
    match suite.hash_len() {
        32 => kept(Hmac::<Sha256>::mac(&key, transcript_hash)),
        _ => kept(Hmac::<Sha384>::mac(&key, transcript_hash)),
    }
}

/// Bytes for another protocol, from the exporter master secret (section 7.5).
pub fn export(suite: Suite, secret: &[u8], label: &[u8], context: &[u8], len: usize) -> Secret {
    let mine = derive_secret(suite, secret, label, &empty_hash(suite));
    let context = match suite.hash_len() {
        32 => Sha256::digest(context).to_vec(),
        _ => Sha384::digest(context).to_vec(),
    };
    expand_label(suite, &mine, b"exporter", &context, len)
}

/// The next traffic secret after a key update (section 7.2).
pub fn next_secret(suite: Suite, secret: &[u8]) -> Secret {
    expand_label(suite, secret, b"traffic upd", b"", suite.hash_len())
}
