// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Checking a signature made by a certificate's key, with `lib/crypto`: an issuer's signature
//! over a certificate it issued.

use crate::cert::{Hash, PublicKey, SignatureAlgorithm};
use crate::der::Reader;
use pbr_crypto::ecc::{p256, p384};
use pbr_crypto::rsa;
use pbr_crypto::sha2::{Sha256, Sha384, Sha512};

fn digest(h: Hash, data: &[u8], out: &mut [u8; 64]) -> usize {
    match h {
        Hash::Sha256 => {
            out[..32].copy_from_slice(&Sha256::digest(data));
            32
        }
        Hash::Sha384 => {
            out[..48].copy_from_slice(&Sha384::digest(data));
            48
        }
        Hash::Sha512 => {
            out[..64].copy_from_slice(&Sha512::digest(data));
            64
        }
    }
}

/// An ECDSA signature's r and s (a DER SEQUENCE of two INTEGERs), each left-padded to `len`
/// bytes, into `r` and `s`.
fn ecdsa_parts(sig: &[u8], len: usize, r: &mut [u8], s: &mut [u8]) -> Option<()> {
    let mut outer = Reader::new(sig);
    let mut seq = outer.sequence().ok()?;
    let (rv, sv) = (seq.unsigned().ok()?, seq.unsigned().ok()?);
    seq.finish().ok()?;
    outer.finish().ok()?;
    if rv.len() > len || sv.len() > len {
        return None;
    }
    r[len - rv.len()..len].copy_from_slice(rv);
    s[len - sv.len()..len].copy_from_slice(sv);
    Some(())
}

/// Whether `signature` over `data` was made by `key` with `alg`. An algorithm that doesn't go
/// with the key (ECDSA by an RSA key, say), or an RSA key smaller than 2048 bits, is a "no".
pub fn signature_ok(
    key: &PublicKey<'_>,
    alg: SignatureAlgorithm,
    data: &[u8],
    signature: &[u8],
) -> bool {
    let mut hash = [0u8; 64];
    match (alg, key) {
        (
            SignatureAlgorithm::RsaPkcs1(h) | SignatureAlgorithm::RsaPss(h),
            PublicKey::Rsa { n, e },
        ) => {
            let Some(k) = rsa::PublicKey::new(n, e) else { return false };
            let len = digest(h, data, &mut hash);
            let kind = match h {
                Hash::Sha256 => rsa::HashKind::Sha256,
                Hash::Sha384 => rsa::HashKind::Sha384,
                Hash::Sha512 => rsa::HashKind::Sha512,
            };
            if matches!(alg, SignatureAlgorithm::RsaPss(_)) {
                k.verify_pss(kind, &hash[..len], signature)
            } else {
                k.verify_pkcs1(kind, &hash[..len], signature)
            }
        }
        (SignatureAlgorithm::Ecdsa(h), PublicKey::P256(point)) => {
            let (mut r, mut s) = ([0u8; 32], [0u8; 32]);
            let len = digest(h, data, &mut hash);
            ecdsa_parts(signature, 32, &mut r, &mut s).is_some()
                && p256::verify(point, &hash[..len], &r, &s)
        }
        (SignatureAlgorithm::Ecdsa(h), PublicKey::P384(point)) => {
            let (mut r, mut s) = ([0u8; 48], [0u8; 48]);
            let len = digest(h, data, &mut hash);
            ecdsa_parts(signature, 48, &mut r, &mut s).is_some()
                && p384::verify(point, &hash[..len], &r, &s)
        }
        (SignatureAlgorithm::Ed25519, PublicKey::Ed25519(k)) => {
            let (Ok(k), Ok(sig)) = (<&[u8; 32]>::try_from(*k), <&[u8; 64]>::try_from(signature))
            else {
                return false;
            };
            pbr_crypto::ed25519::verify(k, data, sig)
        }
        _ => false,
    }
}
