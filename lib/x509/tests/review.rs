// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Stage 8b's review: certificates built by hand, byte by byte, and signed with Ed25519, each
//! wrong in one way OpenSSL's tools won't write.

use pbr_crypto::ed25519::SecretKey;
use pbr_x509::cert::{Certificate, NameConstraints, PublicKey};
use pbr_x509::path::{Context, Error, ServerName, TrustAnchor, verify_server};

/// One DER element.
fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match value.len() {
        n if n < 0x80 => out.push(n as u8),
        n if n < 0x100 => out.extend([0x81, n as u8]),
        n => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend(value);
    out
}

fn seq(parts: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

/// A name with one part, a common name.
fn cn(name: &str) -> Vec<u8> {
    seq(&[&tlv(0x31, &seq(&[&[6, 3, 0x55, 4, 3], &tlv(0x0c, name.as_bytes())]))])
}

/// A name with one part, an organisation.
fn org(name: &str) -> Vec<u8> {
    seq(&[&tlv(0x31, &seq(&[&[6, 3, 0x55, 4, 10], &tlv(0x0c, name.as_bytes())]))])
}

fn key(n: u8) -> SecretKey {
    SecretKey::from_seed(&[n; 32])
}

const ED25519: &[u8] = &[0x30, 5, 6, 3, 0x2b, 0x65, 0x70];
/// The certificates are valid from 2026-01-01 to 2027-01-01, and it is 2026-06-01 or so.
const START: i64 = 1_767_225_600;
const NOW: i64 = START + 150 * 86_400;
const YEAR: i64 = 365 * 86_400;

/// What a test's certificate says; `Default` is an ordinary one, version 3.
#[derive(Clone)]
struct Cert {
    version: Vec<u8>,
    serial: Vec<u8>,
    issuer: Vec<u8>,
    subject: Vec<u8>,
    dates: (&'static str, &'static str),
    key: u8,
    signer: u8,
    /// Extensions: the last byte of 2.5.29.x, whether critical, the contents.
    ext: Vec<(u8, bool, Vec<u8>)>,
}

impl Cert {
    fn new(subject: &str, key: u8, issuer: &str, signer: u8) -> Cert {
        Cert {
            version: vec![0xa0, 3, 2, 1, 2],
            serial: vec![2, 1, 7],
            issuer: cn(issuer),
            subject: cn(subject),
            dates: ("260101000000Z", "270101000000Z"),
            key,
            signer,
            ext: Vec::new(),
        }
    }

    fn with(mut self, id: u8, critical: bool, value: Vec<u8>) -> Cert {
        self.ext.push((id, critical, value));
        self
    }

    /// A CA: basic constraints and keyCertSign.
    fn ca(self) -> Cert {
        self.with(19, true, seq(&[&[1, 1, 0xff]])).with(15, true, vec![3, 2, 2, 4])
    }

    /// A server for the DNS names given.
    fn server(self, names: &[&str]) -> Cert {
        let names: Vec<u8> = names.iter().flat_map(|n| tlv(0x82, n.as_bytes())).collect();
        self.with(17, false, tlv(0x30, &names))
    }

    fn der(&self) -> Vec<u8> {
        let time = |s: &str| tlv(if s.len() == 13 { 0x17 } else { 0x18 }, s.as_bytes());
        let mut bits = vec![0];
        bits.extend(key(self.key).public());
        let mut ext = Vec::new();
        for (id, critical, value) in &self.ext {
            let flag: &[u8] = if *critical { &[1, 1, 0xff] } else { &[] };
            ext.extend(seq(&[&[6, 3, 0x55, 0x1d, *id], flag, &tlv(4, value)]));
        }
        let ext = if ext.is_empty() { ext } else { tlv(0xa3, &tlv(0x30, &ext)) };
        let tbs = seq(&[
            &self.version,
            &self.serial,
            ED25519,
            &self.issuer,
            &seq(&[&time(self.dates.0), &time(self.dates.1)]),
            &self.subject,
            &seq(&[ED25519, &tlv(3, &bits)]),
            &ext,
        ]);
        let mut sig = vec![0];
        sig.extend(key(self.signer).sign(&tbs));
        seq(&[&tbs, ED25519, &tlv(3, &sig)])
    }
}

/// The verdict on `chain` for `host`, trusting `root`.
fn verdict_at(root: &[u8], chain: &[&[u8]], host: &str, now: i64, built: i64) -> Result<(), Error> {
    let c = Certificate::parse(root).expect("the root reads");
    let roots = [TrustAnchor::from_certificate(&c)];
    verify_server(chain, ServerName::Dns(host), &Context { roots: &roots, now, built })
}

fn verdict(root: &[u8], chain: &[&[u8]], host: &str) -> Result<(), Error> {
    verdict_at(root, chain, host, NOW, START)
}

fn root() -> Vec<u8> {
    Cert::new("root", 1, "root", 1).ca().der()
}

/// Name constraints: GeneralSubtrees of one (tag, value) each.
fn constraints(permitted: &[(u8, &[u8])], excluded: &[(u8, &[u8])]) -> Vec<u8> {
    let trees = |t: u8, l: &[(u8, &[u8])]| {
        let all: Vec<u8> = l.iter().flat_map(|(k, v)| tlv(0x30, &tlv(*k, v))).collect();
        if all.is_empty() { all } else { tlv(t, &all) }
    };
    seq(&[&trees(0xa0, permitted), &trees(0xa1, excluded)])
}

#[test]
fn the_ordinary_chain_is_trusted() {
    let ca = Cert::new("ca", 2, "root", 1).ca().der();
    let leaf = Cert::new("leaf", 3, "ca", 2).server(&["www.test.pbr"]).der();
    assert_eq!(verdict(&root(), &[&leaf, &ca], "www.test.pbr"), Ok(()));
}

/// RFC 5280, 6.1.4 (k): a version 1 certificate can't say it is a CA, so must not act as one.
#[test]
fn a_version_1_certificate_is_not_an_intermediate_ca() {
    let v1 = Cert { version: Vec::new(), ..Cert::new("an old server", 2, "root", 1) }.der();
    let leaf = Cert::new("leaf", 3, "an old server", 2).server(&["www.bank.example"]).der();
    assert_eq!(verdict(&root(), &[&leaf, &v1], "www.bank.example"), Err(Error::NotCa));
}

#[test]
fn a_final_dot_does_not_escape_an_exclusion() {
    let nc = constraints(&[], &[(0x82, b"bank.example")]);
    let ca = Cert::new("ca", 2, "root", 1).ca().with(30, true, nc).der();
    let plain = Cert::new("leaf", 3, "ca", 2).server(&["www.bank.example"]).der();
    assert_eq!(verdict(&root(), &[&plain, &ca], "www.bank.example"), Err(Error::NameConstraints));
    let dot = Cert::new("leaf", 3, "ca", 2).server(&["www.bank.example."]).der();
    let got = verdict(&root(), &[&dot, &ca], "www.bank.example");
    assert!(got.is_err(), "the same name with a final dot: {got:?}");
}

#[test]
fn a_wildcard_does_not_escape_an_exclusion() {
    let nc = constraints(&[], &[(0x82, b"secret.corp.example")]);
    let ca = Cert::new("ca", 2, "root", 1).ca().with(30, true, nc).der();
    let leaf = Cert::new("leaf", 3, "ca", 2).server(&["*.corp.example"]).der();
    let got = verdict(&root(), &[&leaf, &ca], "secret.corp.example");
    assert_eq!(got, Err(Error::NameConstraints));
}

/// Everything "*.test.pbr" can stand for is below ".test.pbr", so it is permitted.
#[test]
fn a_wildcard_just_below_a_permitted_subtree_is_permitted() {
    let nc = constraints(&[(0x82, b".test.pbr")], &[]);
    let ca = Cert::new("ca", 2, "root", 1).ca().with(30, true, nc).der();
    let leaf = Cert::new("leaf", 3, "ca", 2).server(&["*.test.pbr"]).der();
    assert_eq!(verdict(&root(), &[&leaf, &ca], "www.test.pbr"), Ok(()));
}

/// RFC 5280, 4.2.1.10: a critical constraint of a kind that isn't processed must refuse a
/// certificate with such a name; a directory name constrains the subject itself.
#[test]
fn a_directory_name_constraint_is_not_ignored() {
    let nc = constraints(&[(0xa4, &org("Allowed Ltd"))], &[]);
    let ca = Cert::new("ca", 2, "root", 1).ca().with(30, true, nc).der();
    let mut leaf = Cert::new("leaf", 3, "ca", 2).server(&["www.bank.example"]);
    leaf.subject = org("Somebody Else");
    let got = verdict(&root(), &[&leaf.der(), &ca], "www.bank.example");
    assert_eq!(got, Err(Error::NameConstraints));
    // Its own subject, in capitals and with more after it, is within.
    leaf.subject = {
        let part =
            |oid: u8, v: &str| tlv(0x31, &seq(&[&[6, 3, 0x55, 4, oid], &tlv(0x13, v.as_bytes())]));
        seq(&[&part(10, "ALLOWED  Ltd"), &part(3, "a server")])
    };
    assert_eq!(verdict(&root(), &[&leaf.der(), &ca], "www.bank.example"), Ok(()));
    // The other way round: an exclusion isn't escaped by capitals, nor by an old encoding.
    let nc = constraints(&[], &[(0xa4, &org("Allowed Ltd"))]);
    let ca = Cert::new("ca", 2, "root", 1).ca().with(30, true, nc).der();
    for (tag, value) in [(0x0c, "allowed ltd".as_bytes()), (0x14, b"Allowed Ltd")] {
        leaf.subject = seq(&[&tlv(0x31, &seq(&[&[6, 3, 0x55, 4, 10], &tlv(tag, value)]))]);
        let got = verdict(&root(), &[&leaf.der(), &ca], "www.bank.example");
        assert_eq!(got, Err(Error::NameConstraints), "{tag:#x}");
    }
}

/// A kind of name that isn't compared (here e-mail) refuses only certificates that have one.
#[test]
fn a_constraint_on_a_kind_not_compared_refuses_that_kind() {
    let nc = constraints(&[(0x81, b"allowed.example")], &[]);
    let ca = Cert::new("ca", 2, "root", 1).ca().with(30, true, nc).der();
    let leaf = Cert::new("leaf", 3, "ca", 2);
    let plain = leaf.clone().server(&["www.test.pbr"]).der();
    assert_eq!(verdict(&root(), &[&plain, &ca], "www.test.pbr"), Ok(()));
    let both = [tlv(0x82, b"www.test.pbr"), tlv(0x81, b"a@bank.example")].concat();
    let mail = leaf.with(17, false, tlv(0x30, &both)).der();
    assert_eq!(verdict(&root(), &[&mail, &ca], "www.test.pbr"), Err(Error::NameConstraints));
}

/// Constraints and names by the thousand are too much work, not a long wait.
#[test]
fn the_work_name_constraints_make_is_bounded() {
    let many: Vec<String> = (0..1000).map(|i| format!("n{i}.example")).collect();
    let trees: Vec<(u8, &[u8])> = many.iter().map(|n| (0x82, n.as_bytes())).collect();
    let ca = Cert::new("ca", 2, "root", 1).ca().with(30, true, constraints(&[], &trees)).der();
    let mut names: Vec<String> = (0..500).map(|i| format!("m{i}.test.pbr")).collect();
    names.push("www.test.pbr".into());
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let leaf = Cert::new("leaf", 3, "ca", 2).server(&names).der();
    assert_eq!(verdict(&root(), &[&leaf, &ca], "www.test.pbr"), Err(Error::TooMuchWork));
}

/// Eight certificates that could each have issued any other: every pair's signature is checked
/// at most once, and the search gives up soon.
#[test]
fn a_tangle_of_look_alikes_is_given_up_on() {
    let ca = |n: u8| Cert { serial: vec![2, 1, n], ..Cert::new("x", 2, "x", 2) }.ca().der();
    let cas: Vec<Vec<u8>> = (1..8).map(ca).collect();
    let leaf = Cert::new("leaf", 3, "x", 2).server(&["www.test.pbr"]).der();
    let chain: Vec<&[u8]> = [&leaf].into_iter().chain(&cas).map(Vec::as_slice).collect();
    assert_eq!(verdict(&root(), &chain, "www.test.pbr"), Err(Error::TooMuchWork));
}

/// A root's own path length counts too (two of Mozilla's roots have one, and the test CA).
#[test]
fn a_roots_path_length_counts() {
    let root = Cert::new("root", 1, "root", 1)
        .with(19, true, seq(&[&[1, 1, 0xff], &[2, 1, 0]]))
        .with(15, true, vec![3, 2, 2, 4])
        .der();
    let ca = Cert::new("ca", 2, "root", 1).ca().der();
    let leaf = Cert::new("leaf", 3, "ca", 2).server(&["www.test.pbr"]).der();
    assert_eq!(verdict(&root, &[&leaf, &ca], "www.test.pbr"), Err(Error::PathTooLong));
}

#[test]
fn an_expired_root_is_not_trusted() {
    let mut r = Cert::new("root", 1, "root", 1).ca();
    r.dates = ("200101000000Z", "250101000000Z");
    let leaf = Cert::new("leaf", 3, "root", 1).server(&["www.test.pbr"]).der();
    assert_eq!(verdict(&r.der(), &[&leaf], "www.test.pbr"), Err(Error::Expired));
}

/// Note 0039, section 3: a clock earlier than the build hasn't been set, so it can't show that
/// a certificate is in date, any more than that it isn't.
#[test]
fn an_unset_clock_does_not_revive_an_expired_certificate() {
    let leaf = Cert::new("leaf", 3, "root", 1).server(&["www.test.pbr"]).der();
    // Built two years after the certificate expired; the battery clock says 2026.
    let got = verdict_at(&root(), &[&leaf], "www.test.pbr", NOW, START + 3 * YEAR);
    assert_eq!(got, Err(Error::ClockNotSet));
}

/// Servers send extra certificates (an old SHA-1 root, a cross-sign on P-521); one that can't be
/// read is only a certificate the path can't use.
#[test]
fn an_unusable_extra_certificate_does_not_spoil_a_good_chain() {
    let ca = Cert::new("ca", 2, "root", 1).ca().der();
    let leaf = Cert::new("leaf", 3, "ca", 2).server(&["www.test.pbr"]).der();
    // One of Mozilla's own SHA-1 self-signed roots, as a server might send it.
    let (sha1, _) = pbr_x509::roots::certificates()
        .into_iter()
        .find(|(d, _)| Certificate::parse(d).is_err() && Certificate::parse_root(d).is_ok())
        .unwrap();
    assert_eq!(verdict(&root(), &[&leaf, &ca, sha1], "www.test.pbr"), Ok(()));
}

/// The signature covers only the inner algorithm; RFC 5280, 4.1.1.2 wants the outer the same.
/// This changes unsigned bytes of a good certificate and it still reads.
#[test]
fn unsigned_bytes_cannot_be_changed() {
    let (der, _) = pbr_x509::roots::certificates()
        .into_iter()
        .find(|(d, _)| Certificate::parse(d).is_ok_and(|c| matches!(c.key, PublicKey::Rsa { .. })))
        .unwrap();
    let c = Certificate::parse(der).unwrap();
    // The same, without the outer algorithm's NULL.
    let oid = &der[4 + c.tbs.len() + 2..][..11];
    let mut sig = vec![0];
    sig.extend(c.signature);
    let other = seq(&[c.tbs, &tlv(0x30, oid), &tlv(3, &sig)]);
    assert_ne!(der, other);
    assert!(Certificate::parse(&other).is_err(), "two encodings of one certificate both read");
}

#[test]
fn der_is_strict_everywhere() {
    let base = || Cert::new("leaf", 3, "root", 1);
    let reads = |c: Cert| Certificate::parse(&c.der()).is_ok();
    assert!(reads(base()));
    let mut wrong = Vec::new();
    if reads(Cert { serial: vec![2, 2, 0, 7], ..base() }) {
        wrong.push("a serial number with a needless zero byte");
    }
    if reads(Cert { issuer: tlv(0x30, &tlv(0x31, &[])), ..base() }) {
        wrong.push("a name part with no attributes (an empty SET)");
    }
    if reads(base().with(19, true, seq(&[&[2, 1, 0]]))) {
        wrong.push("a path length without cA (RFC 5280, 4.2.1.9)");
    }
    if reads(base().with(17, false, vec![0x30, 0])) {
        wrong.push("no names in the subject alternative names");
    }
    let mut empty = base();
    empty.issuer = vec![0x30, 0];
    if reads(empty) {
        wrong.push("an empty issuer (RFC 5280, 4.1.2.4)");
    }
    assert!(wrong.is_empty(), "read, and shouldn't be: {wrong:#?}");
}

/// Mozilla's code (NSS's lib/certdb/genname.c, builtInNameConstraints) holds TUBITAK's root to
/// ".tr". certdata.txt doesn't say so, so the table must.
#[test]
fn tubitaks_root_is_held_to_tr() {
    let roots = pbr_x509::roots::mozilla();
    let is = |a: &&TrustAnchor<'_>| a.subject.windows(17).any(|w| w == b"TUBITAK Kamu SM S");
    let r = roots.iter().find(is).expect("TUBITAK's root is in the store");
    let want = NameConstraints { permitted_dns: vec![b".tr"], ..NameConstraints::default() };
    assert_eq!(r.name_constraints, Some(want));
}

/// An address is only ever matched against IP entries, however it is written.
#[test]
fn an_address_is_not_a_dns_name() {
    let leaf = Cert::new("leaf", 3, "root", 1).server(&["192.168.77.1"]).der();
    assert_eq!(verdict(&root(), &[&leaf], "192.168.77.1"), Err(Error::NameMismatch));
    assert_eq!(verdict(&root(), &[&leaf], "192.168.77.1."), Err(Error::NameMismatch));
}

#[test]
fn self_issued_certificates_do_not_count_towards_path_length() {
    // RFC 5280, 6.1.4 (l): a CA's new key signed by its old one (same name) isn't one more CA.
    let ca = Cert::new("ca", 2, "root", 1)
        .with(19, true, seq(&[&[1, 1, 0xff], &[2, 1, 0]]))
        .with(15, true, vec![3, 2, 2, 4])
        .der();
    let renewed = Cert::new("ca", 4, "ca", 2).ca().der();
    let leaf = Cert::new("leaf", 3, "ca", 4).server(&["www.test.pbr"]).der();
    assert_eq!(verdict(&root(), &[&leaf, &renewed, &ca], "www.test.pbr"), Ok(()));
}

/// FIPS 186-5, 5.4 (and the CA/Browser Forum) keep e below 2^256. An e as long as n makes each
/// check of an 8192-bit signature take about 0.7 s, and a server nobody trusts can ask for 65.
#[test]
fn an_rsa_exponent_is_bounded() {
    let n = [0xffu8; 1024];
    let mut e = [0xffu8; 1024];
    e[0] = 0x7f;
    assert!(pbr_crypto::rsa::PublicKey::new(&n, &e).is_none());
}

/// A name with `n` attributes, `per` to a part (a SET), each of its own two-byte value.
fn wide(n: usize, per: usize) -> Vec<u8> {
    let one = |i: usize| {
        let digits = b"0123456789abcdefghijklmnopqrstuvwxyz-+";
        let v = [digits[i / 38], digits[i % 38]];
        seq(&[&[6, 1, 0x2a], &tlv(0x0c, &v)])
    };
    let all: Vec<Vec<u8>> = (0..n).map(one).collect();
    tlv(0x30, &all.chunks(per).flat_map(|p| tlv(0x31, &p.concat())).collect::<Vec<u8>>())
}

/// The most that reads: 64 parts of 16. (Hundreds in one part, which made one comparison
/// millions, don't.)
const MOST: (usize, usize) = (1024, 16);

/// One comparison with a constraint may itself be a million: a name's part may have any number
/// of attributes, each looked for among all of the other's.
#[test]
fn comparing_directory_names_is_bounded() {
    let parsed = |c: Cert| Certificate::parse(&c.der()).is_ok();
    let named = |name| Cert { subject: name, ..Cert::new("leaf", 3, "ca", 2) };
    assert!(parsed(named(wide(16, 16))) && !parsed(named(wide(17, 17))));
    let big = wide(MOST.0, MOST.1);
    let nc = constraints(&[(0xa4, &big)], &[]);
    let ca = Cert::new("ca", 2, "root", 1).ca().with(30, true, nc).der();
    let mut leaf = Cert::new("leaf", 3, "ca", 2).server(&["www.test.pbr"]);
    leaf.subject = big;
    let leaf = leaf.der();
    assert!(leaf.len() <= 16384 && ca.len() <= 16384, "{} {}", leaf.len(), ca.len());
    let t = std::time::Instant::now();
    let got = verdict(&root(), &[&leaf, &ca], "www.test.pbr");
    let took = t.elapsed();
    assert_eq!(got, Err(Error::TooMuchWork));
    assert!(took.as_millis() < 250, "{took:?}");
}

/// The same with seven certificates for one CA (one key), one from the root and six the CA made
/// for itself: every path is walked to its end, compared with all its constraints, and fails
/// only at the last.
#[test]
fn comparing_directory_names_on_many_paths_is_bounded() {
    let big = wide(MOST.0, MOST.1);
    let ca = |n: u8, issuer: &str, signer: u8, nc: Vec<u8>| {
        Cert { serial: vec![2, 1, n], ..Cert::new("ca", 2, issuer, signer) }
            .ca()
            .with(30, true, nc)
            .der()
    };
    let mut cas = vec![ca(1, "root", 1, constraints(&[], &[(0x82, b"bank.example")]))];
    cas.extend((2..8).map(|n| ca(n, "ca", 2, constraints(&[(0xa4, &big)], &[]))));
    let mut leaf = Cert::new("leaf", 3, "ca", 2).server(&["www.bank.example"]);
    leaf.subject = big;
    let leaf = leaf.der();
    let chain: Vec<&[u8]> = [&leaf].into_iter().chain(&cas).map(Vec::as_slice).collect();
    let t = std::time::Instant::now();
    let got = verdict(&root(), &chain, "www.bank.example");
    let took = t.elapsed();
    assert_eq!(got, Err(Error::TooMuchWork));
    assert!(took.as_millis() < 250, "{took:?}");
}

/// RFC 4518, 2.2 (which RFC 5280, 7.1 compares names by) makes a tab a space and drops other
/// control characters, and OpenSSL does the first: an exclusion mustn't be escaped by one.
#[test]
fn a_control_character_does_not_escape_a_directory_exclusion() {
    let nc = constraints(&[], &[(0xa4, &org("Bank Ltd"))]);
    let ca = Cert::new("ca", 2, "root", 1).ca().with(30, true, nc).der();
    let mut escaped = Vec::new();
    for o in ["Bank Ltd", "bank  ltd", "Bank\tLtd", "Bank\nLtd", "Bank\t Ltd", "Ba\u{1}nk Ltd"] {
        let mut leaf = Cert::new("leaf", 3, "ca", 2).server(&["www.test.pbr"]);
        leaf.subject = org(o);
        if verdict(&root(), &[&leaf.der(), &ca], "www.test.pbr").is_ok() {
            escaped.push(o);
        }
    }
    assert!(escaped.is_empty(), "not excluded: {escaped:?}");
}

/// Every GeneralName kind has one tag in DER. A constraint with a wrong one (constructed where
/// it is primitive, or of the private class) must not be read and then never compared.
#[test]
fn a_constraint_with_a_wrong_tag_is_not_silently_dropped() {
    let leaf = Cert::new("leaf", 3, "ca", 2).server(&["www.bank.example"]).der();
    let mut dropped = Vec::new();
    for tag in [0x82, 0xa2, 0xc2, 0xe2] {
        let nc = constraints(&[(tag, b"test.pbr")], &[]);
        let ca = Cert::new("ca", 2, "root", 1).ca().with(30, true, nc).der();
        if verdict(&root(), &[&leaf, &ca], "www.bank.example").is_ok() {
            dropped.push(format!("permitted DNS test.pbr, tag {tag:#x}"));
        }
    }
    let mut leaf = Cert::new("leaf", 3, "ca", 2).server(&["www.bank.example"]);
    leaf.subject = org("Bank Ltd");
    let leaf = leaf.der();
    for tag in [0xa4, 0x84, 0xc4, 0xe4] {
        let nc = constraints(&[], &[(tag, &org("Bank Ltd"))]);
        let ca = Cert::new("ca", 2, "root", 1).ca().with(30, true, nc).der();
        if verdict(&root(), &[&leaf, &ca], "www.bank.example").is_ok() {
            dropped.push(format!("excluded directory name, tag {tag:#x}"));
        }
    }
    assert!(dropped.is_empty(), "no longer constraints: {dropped:#?}");
}

/// RFC 5280, 4.2.1.10: a CA mustn't write empty constraints, and GeneralSubtrees has at least one
/// (SIZE (1..MAX)). "Permitted: nothing" read as "no constraint" is the wrong way to fail.
#[test]
fn empty_constraints_are_not_no_constraints() {
    let leaf = Cert::new("leaf", 3, "ca", 2).server(&["www.bank.example"]).der();
    let mut read = Vec::new();
    for nc in [&[0x30u8, 0][..], &[0x30, 2, 0xa0, 0], &[0x30, 2, 0xa1, 0]] {
        let ca = Cert::new("ca", 2, "root", 1).ca().with(30, true, nc.to_vec()).der();
        if verdict(&root(), &[&leaf, &ca], "www.bank.example").is_ok() {
            read.push(nc);
        }
    }
    assert!(read.is_empty(), "no constraints at all: {read:02x?}");
}

/// Some CAs' software writes every key usage as two bytes, the second zero: two public roots do
/// ("Trustwave Global ECC P256 (and P384) Certification Authority", in Ubuntu's store), and the
/// Linux Vendor Firmware Service's CA. DER leaves the zero byte out (X.690, 11.2.2), but OpenSSL
/// reads it, it is under the signature, and it can't mean anything else.
#[test]
fn a_key_usage_with_a_zero_byte_after_it_is_read() {
    let root = Cert::new("root", 1, "root", 1).ca().der();
    let ca = Cert::new("ca", 2, "root", 1)
        .with(19, true, seq(&[&[1, 1, 0xff]]))
        .with(15, true, vec![3, 3, 7, 6, 0])
        .der();
    let leaf = Cert::new("leaf", 3, "ca", 2)
        .server(&["www.test.pbr"])
        .with(15, true, vec![3, 3, 7, 0x80, 0])
        .der();
    assert_eq!(verdict(&root, &[&leaf, &ca], "www.test.pbr"), Ok(()));
}

/// Seven CAs and no root: the reason is the unknown issuer, not a path length.
#[test]
fn a_full_chain_to_an_unknown_root_says_so() {
    let mut chain = vec![Cert::new("leaf", 20, "c1", 1).server(&["www.test.pbr"]).der()];
    for i in 1..8u8 {
        chain.push(Cert::new(&format!("c{i}"), i, &format!("c{}", i + 1), i + 1).ca().der());
    }
    let slices: Vec<&[u8]> = chain.iter().map(Vec::as_slice).collect();
    assert_eq!(verdict(&root(), &slices[..7], "www.test.pbr"), Err(Error::UnknownIssuer));
    assert_eq!(verdict(&root(), &slices, "www.test.pbr"), Err(Error::UnknownIssuer));
}

/// What a comparison of two attributes costs grows with their length, and so must what it counts
/// as.
#[test]
fn comparing_long_directory_names_is_bounded() {
    let attr = |v: &str| seq(&[&tlv(0x31, &seq(&[&[6, 1, 0x2a], &tlv(0x0c, v.as_bytes())]))]);
    let trees: Vec<Vec<u8>> = (0..650)
        .map(|i: usize| attr(&char::from(b'0' + (i % 75) as u8).to_string().repeat(1 + i / 75)))
        .collect();
    let list: Vec<(u8, &[u8])> = trees.iter().map(|t| (0xa4, &t[..])).collect();
    let many = constraints(&[], &list);
    let ca = |n: u8, issuer: &str, signer: u8, nc: Vec<u8>| {
        Cert { serial: vec![2, 1, n], ..Cert::new("ca", 2, issuer, signer) }
            .ca()
            .with(30, true, nc)
            .der()
    };
    let mut cas = vec![ca(1, "root", 1, constraints(&[], &[(0x82, b"bank.example")]))];
    cas.extend((2..8).map(|n| ca(n, "ca", 2, many.clone())));
    let mut leaf = Cert::new("leaf", 3, "ca", 2).server(&["www.bank.example"]);
    leaf.subject = attr(&"a ".repeat(7900));
    let leaf = leaf.der();
    assert!(leaf.len() <= 16384 && cas[1].len() <= 16384, "{} {}", leaf.len(), cas[1].len());
    let chain: Vec<&[u8]> = [&leaf].into_iter().chain(&cas).map(Vec::as_slice).collect();
    assert!(chain.iter().all(|c| Certificate::parse(c).is_ok()));
    let t = std::time::Instant::now();
    let got = verdict(&root(), &chain, "www.bank.example");
    let took = t.elapsed();
    assert!(took.as_millis() < 250, "{got:?} after {took:?}");
}
