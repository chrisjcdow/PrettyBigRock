// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Certificates made by OpenSSL, read by this library. OpenSSL is only on the host; without it
//! these tests say so and pass.

use crate::cert::{Certificate, Error, Hash, PublicKey, SignatureAlgorithm};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::string::String;
use std::vec::Vec;
use std::{format, vec};

/// A folder of its own for one test, removed when dropped.
pub(crate) struct Scratch(pub PathBuf);

impl Scratch {
    pub(crate) fn new(name: &str) -> Scratch {
        let d = std::env::temp_dir().join(format!("pbr-x509-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Scratch(d)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs openssl in `dir`; `None` if it isn't installed. Panics if it fails.
pub(crate) fn openssl(dir: &Path, args: &[&str]) -> Option<()> {
    let out = Command::new("openssl").current_dir(dir).args(args).output().ok()?;
    assert!(out.status.success(), "openssl {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    Some(())
}

/// The kinds of key OpenSSL makes for these tests: (name, `genpkey` arguments).
pub(crate) const KEYS: &[(&str, &[&str])] = &[
    ("rsa", &["-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048"]),
    ("p256", &["-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256"]),
    ("p384", &["-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-384"]),
    ("ed25519", &["-algorithm", "ED25519"]),
];

/// Makes a CA (self-signed, `name`) and a server certificate it signs, in `dir`, with key kind
/// `kind`; `extra` are more `x509 -req` arguments for the server's (such as `-sigopt`). Returns
/// the CA's and the server's DER, or `None` without OpenSSL.
pub(crate) fn make_chain(
    dir: &Path,
    kind: &[&str],
    digest: &str,
    extra: &[&str],
    server_ext: &str,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut genkey = vec!["genpkey"];
    genkey.extend(kind);
    openssl(dir, &[genkey.clone(), vec!["-out", "ca.key"]].concat())?;
    openssl(dir, &[genkey, vec!["-out", "server.key"]].concat())?;
    std::fs::write(
        dir.join("ca.ext"),
        "basicConstraints=critical,CA:TRUE,pathlen:1\nkeyUsage=critical,keyCertSign,cRLSign\n\
         subjectKeyIdentifier=hash\nnameConstraints=critical,permitted;DNS:.test.pbr\n",
    )
    .unwrap();
    std::fs::write(dir.join("server.ext"), server_ext).unwrap();
    let mut ca = vec![
        "req",
        "-x509",
        "-new",
        "-key",
        "ca.key",
        "-out",
        "ca.der",
        "-outform",
        "DER",
        "-subj",
        "/CN=PrettyBigRock Test CA",
        "-days",
        "3650",
        "-extensions",
        "v3",
        "-config",
        "ca.cnf",
    ];
    if !digest.is_empty() {
        ca.push(digest);
    }
    std::fs::write(
        dir.join("ca.cnf"),
        "[req]\ndistinguished_name=dn\n[dn]\n[v3]\nbasicConstraints=critical,CA:TRUE,pathlen:1\n\
         keyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n\
         nameConstraints=critical,permitted;DNS:.test.pbr\n",
    )
    .unwrap();
    openssl(dir, &ca)?;
    openssl(
        dir,
        &["req", "-new", "-key", "server.key", "-out", "server.csr", "-subj", "/CN=www.test.pbr"],
    )?;
    let mut sign = vec![
        "x509",
        "-req",
        "-in",
        "server.csr",
        "-CA",
        "ca.der",
        "-CAform",
        "DER",
        "-CAkey",
        "ca.key",
        "-out",
        "server.der",
        "-outform",
        "DER",
        "-days",
        "90",
        "-extfile",
        "server.ext",
        "-set_serial",
        "4660",
    ];
    if !digest.is_empty() {
        sign.push(digest);
    }
    sign.extend(extra);
    openssl(dir, &sign)?;
    Some((
        std::fs::read(dir.join("ca.der")).unwrap(),
        std::fs::read(dir.join("server.der")).unwrap(),
    ))
}

pub(crate) const SERVER_EXT: &str = "basicConstraints=critical,CA:FALSE\n\
    keyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n\
    subjectAltName=DNS:www.test.pbr,DNS:*.media.test.pbr,IP:192.168.77.1,IP:fd77::1\n\
    authorityKeyIdentifier=keyid\n";

#[test]
fn openssl_certificates_are_read() {
    let s = Scratch::new("read");
    let cases: &[(&str, &str, &[&str], SignatureAlgorithm)] = &[
        ("rsa", "-sha256", &[], SignatureAlgorithm::RsaPkcs1(Hash::Sha256)),
        ("rsa", "-sha384", &[], SignatureAlgorithm::RsaPkcs1(Hash::Sha384)),
        (
            "rsa",
            "-sha256",
            &["-sigopt", "rsa_padding_mode:pss", "-sigopt", "rsa_pss_saltlen:digest"],
            SignatureAlgorithm::RsaPss(Hash::Sha256),
        ),
        ("p256", "-sha256", &[], SignatureAlgorithm::Ecdsa(Hash::Sha256)),
        ("p384", "-sha384", &[], SignatureAlgorithm::Ecdsa(Hash::Sha384)),
        ("ed25519", "", &[], SignatureAlgorithm::Ed25519),
    ];
    for (kind, digest, extra, alg) in cases {
        let key = KEYS.iter().find(|(k, _)| k == kind).unwrap().1;
        let Some((ca_der, server_der)) = make_chain(&s.0, key, digest, extra, SERVER_EXT) else {
            std::eprintln!("skipped: no openssl");
            return;
        };
        let ca = Certificate::parse(&ca_der).unwrap_or_else(|e| panic!("{kind} CA: {e:?}"));
        let c = Certificate::parse(&server_der).unwrap_or_else(|e| panic!("{kind}: {e:?}"));
        assert_eq!(c.signature_algorithm, *alg, "{kind} {digest} {extra:?}");
        assert_eq!(c.version, 3);
        assert_eq!(c.serial, &[0x12, 0x34]);
        assert_eq!(c.issuer, ca.subject, "the issuer's name is the CA's subject, byte for byte");
        assert!(!c.ca && ca.ca && ca.path_len == Some(1));
        assert_eq!(c.key_usage, Some(1), "digitalSignature");
        assert_eq!(ca.key_usage, Some((1 << 5) | (1 << 6)), "keyCertSign and cRLSign");
        assert_eq!(c.ext_key_usage, Some(true));
        assert_eq!(c.dns_names, vec![&b"www.test.pbr"[..], b"*.media.test.pbr"]);
        assert_eq!(c.ip_addresses.len(), 2);
        assert_eq!(c.ip_addresses[0], &[192, 168, 77, 1]);
        assert_eq!(c.ip_addresses[1].len(), 16);
        assert_eq!(c.not_after - c.not_before, 90 * 86_400);
        let nc = ca.name_constraints.as_ref().unwrap();
        assert_eq!(nc.permitted_dns, vec![&b".test.pbr"[..]]);
        assert!(nc.excluded_dns.is_empty() && !nc.other_kinds);
        assert_eq!(c.authority_key_id, ca.subject_key_id);
        let key_ok = match (kind, c.key) {
            (&"rsa", PublicKey::Rsa { n, e }) => n.len() == 256 && e == [1, 0, 1],
            (&"p256", PublicKey::P256(p)) => p.len() == 65,
            (&"p384", PublicKey::P384(p)) => p.len() == 97,
            (&"ed25519", PublicKey::Ed25519(k)) => k.len() == 32,
            _ => false,
        };
        assert!(key_ok, "{kind}'s key: {:?}", c.key);
    }
}

#[test]
fn bad_certificates_are_refused() {
    let s = Scratch::new("bad");
    let key = KEYS[1].1;
    let Some((_, good)) = make_chain(&s.0, key, "-sha256", &[], SERVER_EXT) else {
        std::eprintln!("skipped: no openssl");
        return;
    };
    assert!(Certificate::parse(&good).is_ok());
    // Something after the certificate, and a byte cut off.
    let mut longer = good.clone();
    longer.push(0);
    assert!(Certificate::parse(&longer).is_err());
    assert!(Certificate::parse(&good[..good.len() - 1]).is_err());
    // SHA-1 signatures are refused.
    let Some((_, sha1)) = make_chain(&s.0, key, "-sha1", &[], SERVER_EXT) else { return };
    assert_eq!(Certificate::parse(&sha1).err(), Some(Error::UnsupportedAlgorithm));
    // An unknown critical extension.
    let odd = format!("{SERVER_EXT}1.3.6.1.4.1.55555.1=critical,ASN1:NULL\n");
    let Some((_, odd)) = make_chain(&s.0, key, "-sha256", &[], &odd) else { return };
    assert_eq!(Certificate::parse(&odd).err(), Some(Error::UnknownCriticalExtension));
    // The same unknown extension, not critical: fine.
    let fine = format!("{SERVER_EXT}1.3.6.1.4.1.55555.1=ASN1:NULL\n");
    let Some((_, fine)) = make_chain(&s.0, key, "-sha256", &[], &fine) else { return };
    assert!(Certificate::parse(&fine).is_ok());
    // Every one-byte change either fails to parse or still parses: never a panic. (Checking
    // the signature catches the rest.)
    for i in 0..good.len() {
        let mut bent = good.clone();
        bent[i] ^= 0x01;
        let _ = Certificate::parse(&bent);
        bent[i] ^= 0xff;
        let _ = Certificate::parse(&bent);
    }
}
