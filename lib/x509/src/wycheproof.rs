// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Wycheproof's test vectors (note 0039, section 6): thousands of inputs, valid and subtly
//! invalid, collected by Google's and the C2SP project's cryptographers from the mistakes that
//! broke other libraries: points off the curve, signatures with extra bytes or the wrong sign,
//! tags one bit wrong, keys at the edges. They live in `tests/data/crypto/wycheproof` (the
//! files, their licence, and the commit they came from), and are read here through Python's
//! `json` module, which flattens each case to a line, so no JSON parser is needed.
//!
//! These tests are in `lib/x509` because it has both `lib/crypto` and the strict DER reader:
//! ECDSA and RSA are checked through `verify::signature_ok`, the same code certificates use.
//!
//! A case is *valid* (must be accepted, with the expected answer), *invalid* (must be refused),
//! or *acceptable* (either, but an answer given must be the expected one).

use crate::cert::{Hash, PublicKey, SignatureAlgorithm};
use crate::verify::signature_ok;
use pbr_crypto::aes::{AesGcm, AesSiv};
use pbr_crypto::ecc::{p256, p384};
use pbr_crypto::hmac::{Hmac, hkdf_expand, hkdf_extract};
use pbr_crypto::sha2::{Sha256, Sha384};
use pbr_crypto::{ed25519, ml_kem, poly1305, x25519};
use std::process::Command;
use std::string::String;
use std::vec::Vec;

/// One case: its number, its result, and the fields asked for, as text.
struct Case {
    id: String,
    result: String,
    f: Vec<String>,
}

impl Case {
    fn hex(&self, i: usize) -> Vec<u8> {
        let s = &self.f[i];
        (0..s.len() / 2).map(|j| u8::from_str_radix(&s[2 * j..2 * j + 2], 16).unwrap()).collect()
    }
    fn valid(&self) -> bool {
        self.result == "valid"
    }
    fn invalid(&self) -> bool {
        self.result == "invalid"
    }
}

/// The cases of `file`, with `fields` (a test's own, or its group's with a `g.` prefix; dotted
/// for nested ones). `None` without python3.
fn cases(file: &str, fields: &[&str]) -> Option<Vec<Case>> {
    let path =
        std::format!("{}/../../tests/data/crypto/wycheproof/{file}", env!("CARGO_MANIFEST_DIR"));
    let script = "import json, sys\n\
        d = json.load(open(sys.argv[1]))\n\
        def get(o, path):\n\
        \x20   for p in path.split('.'):\n\
        \x20       o = o.get(p, '') if isinstance(o, dict) else ''\n\
        \x20   return str(o)\n\
        for g in d['testGroups']:\n\
        \x20   for t in g['tests']:\n\
        \x20       vals = [get(g, f[2:]) if f.startswith('g.') else get(t, f) for f in sys.argv[2:]]\n\
        \x20       print('|'.join([str(t['tcId']), t['result']] + vals))\n";
    let out = Command::new("python3")
        .arg("-I")
        .arg("-c")
        .arg(script)
        .arg(&path)
        .args(fields)
        .output()
        .ok()?;
    assert!(out.status.success(), "reading {file}: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8(out.stdout).unwrap();
    Some(
        text.lines()
            .map(|l| {
                let mut parts = l.split('|').map(String::from);
                let id = parts.next().unwrap();
                let result = parts.next().unwrap();
                Case { id, result, f: parts.collect() }
            })
            .collect(),
    )
}

/// Runs `check` on every case of `file`, which answers whether it ran it (false: a case of a
/// kind this library doesn't offer, such as a 96-bit IV's absence); at least `min` must run.
fn each(file: &str, fields: &[&str], min: usize, mut check: impl FnMut(&Case) -> bool) {
    let Some(all) = cases(file, fields) else {
        std::eprintln!("skipped: no python3");
        return;
    };
    let ran = all.iter().filter(|c| check(c)).count();
    assert!(ran >= min, "{file}: only {ran} of {} cases ran", all.len());
}

fn hash_of(name: &str) -> Hash {
    match name {
        "SHA-256" => Hash::Sha256,
        "SHA-384" => Hash::Sha384,
        _ => Hash::Sha512,
    }
}

#[test]
fn aes_gcm() {
    let fields = ["g.keySize", "g.ivSize", "g.tagSize", "key", "iv", "aad", "msg", "ct", "tag"];
    each("aes_gcm_test.json", &fields, 120, |c| {
        if !matches!(c.f[0].as_str(), "128" | "256") || c.f[1] != "96" || c.f[2] != "128" {
            return false;
        }
        let nonce: [u8; 12] = c.hex(4).try_into().unwrap();
        let (aad, msg, ct, tag) = (c.hex(5), c.hex(6), c.hex(7), c.hex(8));
        let tag: [u8; 16] = tag.try_into().unwrap();
        // The processor's instructions (if it has them), then the software.
        for new in [AesGcm::new, AesGcm::software] {
            let gcm = new(&c.hex(3)).unwrap();
            let mut data = ct.clone();
            let opened = gcm.open(&nonce, &aad, &mut data, &tag);
            if c.valid() {
                let mut sealed = msg.clone();
                assert_eq!(gcm.seal(&nonce, &aad, &mut sealed), tag, "case {}", c.id);
                assert_eq!(sealed, ct, "case {}", c.id);
                assert!(opened && data == msg, "case {}", c.id);
            } else if c.invalid() {
                assert!(!opened, "case {}: a forgery opened", c.id);
            }
        }
        true
    });
}

#[test]
fn chacha20_poly1305() {
    let fields = ["g.keySize", "g.ivSize", "g.tagSize", "key", "iv", "aad", "msg", "ct", "tag"];
    each("chacha20_poly1305_test.json", &fields, 200, |c| {
        if c.f[0] != "256" || c.f[1] != "96" || c.f[2] != "128" {
            return false;
        }
        let key: [u8; 32] = c.hex(3).try_into().unwrap();
        let nonce: [u8; 12] = c.hex(4).try_into().unwrap();
        let (aad, msg, ct) = (c.hex(5), c.hex(6), c.hex(7));
        let tag: [u8; 16] = c.hex(8).try_into().unwrap();
        let mut data = ct.clone();
        let opened = poly1305::open(&key, &nonce, &aad, &mut data, &tag);
        if c.valid() {
            let mut sealed = msg.clone();
            assert_eq!(poly1305::seal(&key, &nonce, &aad, &mut sealed), tag, "case {}", c.id);
            assert!(sealed == ct && opened && data == msg, "case {}", c.id);
        } else if c.invalid() {
            assert!(!opened, "case {}: a forgery opened", c.id);
        }
        true
    });
}

#[test]
fn aes_siv() {
    each("aes_siv_cmac_test.json", &["g.keySize", "key", "aad", "msg", "ct"], 100, |c| {
        if c.f[0] != "256" {
            return false;
        }
        let (aad, msg, ct) = (c.hex(2), c.hex(3), c.hex(4));
        for new in [AesSiv::new, AesSiv::software] {
            let siv = new(&c.hex(1)).unwrap();
            if c.valid() {
                let mut data = msg.clone();
                let iv = siv.seal(&[&aad], &mut data);
                let mut whole = iv.to_vec();
                whole.extend(&data);
                assert_eq!(whole, ct, "case {}", c.id);
            }
            if ct.len() >= 16 {
                let iv: [u8; 16] = ct[..16].try_into().unwrap();
                let mut data = ct[16..].to_vec();
                let opened = siv.open(&[&aad], &mut data, &iv);
                assert_eq!(opened, !c.invalid(), "case {}", c.id);
            } else {
                assert!(c.invalid(), "case {}", c.id);
            }
        }
        true
    });
}

/// A private scalar as `len` bytes (Wycheproof writes some with a leading zero byte).
fn scalar(mut b: Vec<u8>, len: usize) -> Option<Vec<u8>> {
    while b.len() > len && b[0] == 0 {
        b.remove(0);
    }
    if b.len() > len {
        return None;
    }
    let mut out = std::vec![0u8; len - b.len()];
    out.extend(b);
    Some(out)
}

fn ecdh(file: &str, len: usize, min: usize) {
    each(file, &["public", "private", "shared"], min, |c| {
        let (public, shared) = (c.hex(0), c.hex(2));
        let Some(d) = scalar(c.hex(1), len) else { return false };
        let got = if len == 32 {
            p256::SecretKey::from_bytes(d.try_into().unwrap())
                .and_then(|k| k.agree(&public).map(|s| s.to_vec()))
        } else {
            p384::SecretKey::from_bytes(d.try_into().unwrap())
                .and_then(|k| k.agree(&public).map(|s| s.to_vec()))
        };
        match (c.result.as_str(), got) {
            ("valid", Some(s)) => assert_eq!(s, shared, "case {}", c.id),
            ("valid", None) => panic!("case {}: a valid exchange refused", c.id),
            ("invalid", Some(_)) => panic!("case {}: an invalid public key taken", c.id),
            (_, Some(s)) => assert_eq!(s, shared, "case {}", c.id),
            _ => {}
        }
        true
    });
}

#[test]
fn ecdh_p256() {
    ecdh("ecdh_secp256r1_ecpoint_test.json", 32, 300);
}

#[test]
fn ecdh_p384() {
    ecdh("ecdh_secp384r1_ecpoint_test.json", 48, 300);
}

fn ecdsa(file: &str, p384: bool, min: usize) {
    each(file, &["g.publicKey.uncompressed", "g.sha", "msg", "sig"], min, |c| {
        let point = c.hex(0);
        let key = if p384 { PublicKey::P384(&point) } else { PublicKey::P256(&point) };
        let ok =
            signature_ok(&key, SignatureAlgorithm::Ecdsa(hash_of(&c.f[1])), &c.hex(2), &c.hex(3));
        assert_eq!(ok, c.valid(), "case {} ({})", c.id, c.result);
        true
    });
}

#[test]
fn ecdsa_p256_sha256() {
    ecdsa("ecdsa_secp256r1_sha256_test.json", false, 400);
}

#[test]
fn ecdsa_p256_sha512() {
    ecdsa("ecdsa_secp256r1_sha512_test.json", false, 400);
}

#[test]
fn ecdsa_p384_sha384() {
    ecdsa("ecdsa_secp384r1_sha384_test.json", true, 400);
}

#[test]
fn ed25519() {
    each("ed25519_test.json", &["g.publicKey.pk", "msg", "sig", "flags"], 150, |c| {
        let (pk, msg, sig) = (c.hex(0), c.hex(1), c.hex(2));
        let ok = match (<[u8; 32]>::try_from(pk), <[u8; 64]>::try_from(sig)) {
            (Ok(pk), Ok(sig)) => ed25519::verify(&pk, &msg, &sig),
            _ => false,
        };
        if c.f[3].contains("SmallOrderPublicKey") {
            // Acceptable to RFC 8032's cofactored equation, but a key that signs everything:
            // refused (see `ed25519`'s module comment).
            assert!(!ok, "case {}: a small-order key taken", c.id);
        } else if !c.f[3].contains("MixedOrderPublicKey") {
            // (A key with a small-order part added: no forgery without the honest part's
            // secret, so either answer is allowed.)
            assert_eq!(ok, c.valid(), "case {} ({})", c.id, c.result);
        }
        true
    });
}

fn rsa(file: &str, pss: bool, min: usize) {
    each(
        file,
        &["g.publicKey.modulus", "g.publicKey.publicExponent", "g.sha", "msg", "sig"],
        min,
        |c| {
            let (n, e) = (c.hex(0), c.hex(1));
            let key = PublicKey::Rsa { n: &n, e: &e };
            let h = hash_of(&c.f[2]);
            let alg =
                if pss { SignatureAlgorithm::RsaPss(h) } else { SignatureAlgorithm::RsaPkcs1(h) };
            let ok = signature_ok(&key, alg, &c.hex(3), &c.hex(4));
            assert_eq!(ok, c.valid(), "case {} ({})", c.id, c.result);
            true
        },
    );
}

#[test]
fn rsa_pkcs1() {
    rsa("rsa_signature_2048_sha256_test.json", false, 200);
    rsa("rsa_signature_3072_sha384_test.json", false, 200);
}

#[test]
fn rsa_pss() {
    rsa("rsa_pss_2048_sha256_mgf1_32_test.json", true, 80);
    rsa("rsa_pss_3072_sha256_mgf1_32_test.json", true, 80);
}

#[test]
fn hkdf() {
    for (file, sha384) in [("hkdf_sha256_test.json", false), ("hkdf_sha384_test.json", true)] {
        each(file, &["ikm", "salt", "info", "size", "okm"], 80, |c| {
            let size: usize = c.f[3].parse().unwrap();
            let mut out = std::vec![0u8; size];
            let ok = if sha384 {
                let prk = hkdf_extract::<Sha384>(&c.hex(1), &c.hex(0));
                hkdf_expand::<Sha384>(&prk, &c.hex(2), &mut out)
            } else {
                let prk = hkdf_extract::<Sha256>(&c.hex(1), &c.hex(0));
                hkdf_expand::<Sha256>(&prk, &c.hex(2), &mut out)
            };
            assert_eq!(ok, c.valid(), "{file} case {}", c.id);
            if ok {
                assert_eq!(out, c.hex(4), "{file} case {}", c.id);
            }
            true
        });
    }
}

#[test]
fn hmac() {
    for (file, sha384) in [("hmac_sha256_test.json", false), ("hmac_sha384_test.json", true)] {
        each(file, &["g.tagSize", "key", "msg", "tag"], 150, |c| {
            let bytes = c.f[0].parse::<usize>().unwrap() / 8;
            let full = if sha384 {
                Hmac::<Sha384>::mac(&c.hex(1), &c.hex(2)).to_vec()
            } else {
                Hmac::<Sha256>::mac(&c.hex(1), &c.hex(2)).to_vec()
            };
            assert_eq!(full[..bytes] == c.hex(3)[..], c.valid(), "{file} case {}", c.id);
            true
        });
    }
}

#[test]
fn x25519() {
    each("x25519_test.json", &["public", "private", "shared"], 500, |c| {
        let public: [u8; 32] = c.hex(0).try_into().unwrap();
        let k = x25519::SecretKey::from_bytes(c.hex(1).try_into().unwrap());
        match (c.valid(), k.agree(&public)) {
            (_, Some(s)) => assert_eq!(s.to_vec(), c.hex(2), "case {}", c.id),
            // Refused: the result was all zeros, which must then be what was expected.
            (true, None) => panic!("case {}: a valid exchange refused", c.id),
            (false, None) => assert!(c.hex(2).iter().all(|b| *b == 0), "case {}", c.id),
        }
        true
    });
}

#[test]
fn ml_kem_768() {
    each("mlkem_768_test.json", &["seed", "ek", "c", "K"], 150, |c| {
        let seed = c.hex(0);
        if c.invalid() && seed.len() != 64 {
            // A seed of the wrong length, which this library's types can't even be given.
            return true;
        }
        if c.invalid() {
            // A ciphertext of the wrong length: refused.
            let (d, z): ([u8; 32], [u8; 32]) =
                (seed[..32].try_into().unwrap(), seed[32..].try_into().unwrap());
            let (_, dk) = ml_kem::keygen(ml_kem::ML_KEM_768, &d, &z);
            assert!(dk.decapsulate(&c.hex(2)).is_none(), "case {}", c.id);
            return true;
        }
        let (d, z): ([u8; 32], [u8; 32]) =
            (seed[..32].try_into().unwrap(), seed[32..].try_into().unwrap());
        let (ek, dk) = ml_kem::keygen(ml_kem::ML_KEM_768, &d, &z);
        assert_eq!(ek, c.hex(1), "case {}", c.id);
        assert_eq!(dk.decapsulate(&c.hex(2)).map(|k| k.to_vec()), Some(c.hex(3)), "case {}", c.id);
        true
    });
}
