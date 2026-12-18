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

// ---- paths ------------------------------------------------------------------------------------

use crate::path::{Context, Error as PathError, ServerName, TrustAnchor, verify_server};

/// A small PKI made with OpenSSL in a folder: keys of one kind, certificates issued by name.
struct Pki<'k> {
    dir: Scratch,
    key: &'k [&'k str],
    digest: &'k str,
}

impl Pki<'_> {
    /// Makes key `name.key`; `None` without OpenSSL.
    fn key(&self, name: &str) -> Option<()> {
        let mut args = vec!["genpkey"];
        args.extend(self.key);
        let out = format!("{name}.key");
        args.extend(["-out", &out]);
        openssl(&self.dir.0, &args)
    }

    /// A self-signed root `name` with extensions `ext`.
    fn root(&self, name: &str, ext: &str) -> Option<Vec<u8>> {
        self.key(name)?;
        std::fs::write(
            self.dir.0.join(format!("{name}.cnf")),
            format!("[req]\ndistinguished_name=dn\n[dn]\n[v3]\n{ext}"),
        )
        .unwrap();
        let (key, der, cnf, subj) = (
            format!("{name}.key"),
            format!("{name}.der"),
            format!("{name}.cnf"),
            format!("/CN={name}"),
        );
        let mut args = vec![
            "req",
            "-x509",
            "-new",
            "-key",
            &key,
            "-out",
            &der,
            "-outform",
            "DER",
            "-subj",
            &subj,
            "-days",
            "3650",
            "-extensions",
            "v3",
            "-config",
            &cnf,
        ];
        if !self.digest.is_empty() {
            args.push(self.digest);
        }
        openssl(&self.dir.0, &args)?;
        Some(std::fs::read(self.dir.0.join(der)).unwrap())
    }

    /// A certificate for `name` issued by `issuer`, with extensions `ext`.
    fn issue(&self, name: &str, issuer: &str, ext: &str) -> Option<Vec<u8>> {
        self.key(name)?;
        std::fs::write(self.dir.0.join(format!("{name}.ext")), ext).unwrap();
        let (key, csr, der, extf, subj) = (
            format!("{name}.key"),
            format!("{name}.csr"),
            format!("{name}.der"),
            format!("{name}.ext"),
            format!("/CN={name}"),
        );
        let (ica, ikey) = (format!("{issuer}.der"), format!("{issuer}.key"));
        openssl(&self.dir.0, &["req", "-new", "-key", &key, "-out", &csr, "-subj", &subj])?;
        let mut args = vec![
            "x509",
            "-req",
            "-in",
            &csr,
            "-CA",
            &ica,
            "-CAform",
            "DER",
            "-CAkey",
            &ikey,
            "-out",
            &der,
            "-outform",
            "DER",
            "-days",
            "90",
            "-extfile",
            &extf,
            "-set_serial",
            "7",
        ];
        if !self.digest.is_empty() {
            args.push(self.digest);
        }
        openssl(&self.dir.0, &args)?;
        Some(std::fs::read(self.dir.0.join(der)).unwrap())
    }
}

const ROOT_EXT: &str = "basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n\
    nameConstraints=critical,permitted;DNS:test.pbr,permitted;IP:192.168.77.0/255.255.255.0,\
    permitted;IP:fd77::/ffff:ffff:ffff:ffff::\n";
const CA_EXT: &str = "basicConstraints=critical,CA:TRUE,pathlen:0\nkeyUsage=critical,keyCertSign\n";

#[test]
fn chains_are_checked() {
    let digests = ["-sha256", "-sha256", "-sha384", ""];
    for ((kind, key), digest) in KEYS.iter().zip(digests) {
        let pki = Pki { dir: Scratch::new(&format!("path-{kind}")), key, digest };
        let Some(root) = pki.root("root", ROOT_EXT) else {
            std::eprintln!("skipped: no openssl");
            return;
        };
        let ca = pki.issue("ca", "root", CA_EXT).unwrap();
        let leaf = pki.issue("leaf", "ca", SERVER_EXT).unwrap();
        let other_root = pki.root("other", "basicConstraints=critical,CA:TRUE\n").unwrap();
        let root_cert = Certificate::parse(&root).unwrap();
        let other_cert = Certificate::parse(&other_root).unwrap();
        let roots =
            [TrustAnchor::from_certificate(&other_cert), TrustAnchor::from_certificate(&root_cert)];
        let made = Certificate::parse(&leaf).unwrap().not_before;
        let ctx = Context { roots: &roots, now: made + 3600, built: made - 86_400 };
        let www = ServerName::Dns("www.test.pbr");
        // The chain as sent, and in other orders, with an unrelated certificate besides.
        assert_eq!(verify_server(&[&leaf, &ca], www, &ctx), Ok(()), "{kind}");
        assert_eq!(verify_server(&[&leaf, &other_root, &ca], www, &ctx), Ok(()), "{kind}");
        assert_eq!(verify_server(&[&leaf, &ca], ServerName::Dns("WWW.test.pbr."), &ctx), Ok(()));
        assert_eq!(
            verify_server(&[&leaf, &ca], ServerName::Dns("img.media.test.pbr"), &ctx),
            Ok(())
        );
        assert_eq!(verify_server(&[&leaf, &ca], ServerName::Ip(&[192, 168, 77, 1]), &ctx), Ok(()));
        // Names it doesn't have.
        let wrong = ServerName::Dns("mail.test.pbr");
        assert_eq!(verify_server(&[&leaf, &ca], wrong, &ctx), Err(PathError::NameMismatch));
        assert_eq!(
            verify_server(&[&leaf, &ca], ServerName::Ip(&[192, 168, 77, 2]), &ctx),
            Err(PathError::NameMismatch)
        );
        // The intermediate missing; only the other root trusted.
        assert_eq!(verify_server(&[&leaf], www, &ctx), Err(PathError::UnknownIssuer));
        let only_other = [TrustAnchor::from_certificate(&other_cert)];
        let elsewhere = Context { roots: &only_other, ..ctx };
        assert_eq!(verify_server(&[&leaf, &ca], www, &elsewhere), Err(PathError::UnknownIssuer));
        // Dates: after the end, before the start, and a clock that was never set.
        let later = Context { now: made + 91 * 86_400, ..ctx };
        assert_eq!(verify_server(&[&leaf, &ca], www, &later), Err(PathError::Expired));
        let earlier = Context { now: made - 3600, built: made - 86_400 * 30, ..ctx };
        assert_eq!(verify_server(&[&leaf, &ca], www, &earlier), Err(PathError::NotYetValid));
        let unset = Context { now: 0, ..ctx };
        assert_eq!(verify_server(&[&leaf, &ca], www, &unset), Err(PathError::ClockNotSet));
        // A changed signature.
        let mut bent = leaf.clone();
        let at = bent.len() - 5;
        bent[at] ^= 1;
        assert_eq!(verify_server(&[&bent, &ca], www, &ctx), Err(PathError::BadSignature), "{kind}");
    }
}

#[test]
fn what_issuers_may_do_is_enforced() {
    let pki = Pki { dir: Scratch::new("issuers"), key: KEYS[1].1, digest: "-sha256" };
    let Some(root) = pki.root("root", ROOT_EXT) else {
        std::eprintln!("skipped: no openssl");
        return;
    };
    let root_cert = Certificate::parse(&root).unwrap();
    let roots = [TrustAnchor::from_certificate(&root_cert)];
    let ctx = |c: &[u8]| {
        let made = Certificate::parse(c).unwrap().not_before;
        Context { roots: &roots, now: made + 60, built: 0 }
    };
    let www = ServerName::Dns("www.test.pbr");
    let ca = pki.issue("ca", "root", CA_EXT).unwrap();
    // A server certificate for clients, and one that is itself a CA.
    let client =
        pki.issue("client", "ca", &SERVER_EXT.replace("serverAuth", "clientAuth")).unwrap();
    assert_eq!(verify_server(&[&client, &ca], www, &ctx(&client)), Err(PathError::NotForServers));
    let as_ca = pki.issue("asca", "ca", &SERVER_EXT.replace("CA:FALSE", "CA:TRUE")).unwrap();
    assert_eq!(verify_server(&[&as_ca, &ca], www, &ctx(&as_ca)), Err(PathError::BadEndEntity));
    // An "intermediate" that isn't a CA.
    let not_ca = pki.issue("notca", "root", "basicConstraints=critical,CA:FALSE\n").unwrap();
    let under = pki.issue("under", "notca", SERVER_EXT).unwrap();
    assert_eq!(verify_server(&[&under, &not_ca], www, &ctx(&under)), Err(PathError::NotCa));
    // Path length: a CA with pathlen 0 may not have another CA below it.
    let sub = pki.issue("sub", "ca", CA_EXT).unwrap();
    let deep = pki.issue("deep", "sub", SERVER_EXT).unwrap();
    assert_eq!(verify_server(&[&deep, &sub, &ca], www, &ctx(&deep)), Err(PathError::PathTooLong));
    // A name outside the root's constraints.
    let outside = SERVER_EXT.replace("DNS:www.test.pbr", "DNS:www.example.com");
    let outside = pki.issue("outside", "ca", &outside).unwrap();
    let there = ServerName::Dns("www.example.com");
    assert_eq!(
        verify_server(&[&outside, &ca], there, &ctx(&outside)),
        Err(PathError::NameConstraints)
    );
    // Mozilla's "distrust after": certificates the root issued after the date aren't trusted.
    let leaf = pki.issue("leaf", "ca", SERVER_EXT).unwrap();
    let made = Certificate::parse(&leaf).unwrap().not_before;
    let distrusted = [TrustAnchor {
        distrust_after: Some(made - 1),
        ..TrustAnchor::from_certificate(&root_cert)
    }];
    let c = Context { roots: &distrusted, now: made + 60, built: 0 };
    assert_eq!(verify_server(&[&leaf, &ca], www, &c), Err(PathError::Distrusted));
    // Too many certificates.
    let many: Vec<&[u8]> = (0..9).map(|_| leaf.as_slice()).collect();
    assert_eq!(verify_server(&many, www, &ctx(&leaf)), Err(PathError::BadChain));
}
