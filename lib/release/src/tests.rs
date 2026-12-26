// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

use super::*;
use pbr_crypto::{ed25519, slhdsa};
use std::sync::LazyLock;

/// Keys that are only ever used here, made from one number.
fn signing_keys(n: u8) -> SigningKeys {
    SigningKeys {
        ed25519: ed25519::SecretKey::from_seed(&[n; 32]),
        slhdsa: slhdsa::SecretKey::from_seeds(&[n; 32], &[n ^ 0x55; 32], &[n ^ 0xAA; 32]),
    }
}

fn list(version: u32, release: u8, root: u8) -> KeyList {
    let mut keys = signing_keys(release).public(Trust::Release).to_vec();
    keys.extend(signing_keys(root).public(Trust::Root));
    KeyList { version, keys }
}

fn manifest() -> Manifest {
    Manifest {
        version: "2.0.0-beta.1".into(),
        security: 1,
        date: "2026-12-20".into(),
        keys: 1,
        files: vec![
            FileEntry::of("PBR/aarch64/kernel.elf", b"an ARM64 kernel"),
            FileEntry::of("PBR/x86_64/kernel.elf", b"a PC kernel"),
            FileEntry::of("PBR/x86_64/startup.arc", b""),
        ],
    }
}

/// A manifest and its signatures. An SLH-DSA signature takes seconds, so the tests share one:
/// a `LazyLock` is worked out by whichever test needs it first.
static SIGNED: LazyLock<(String, String, KeyList)> = LazyLock::new(|| {
    let text = manifest().to_text().unwrap();
    let sig = signing_keys(1).sign(text.as_bytes()).unwrap().to_text();
    (text, sig, list(1, 1, 2))
});

#[test]
fn a_manifest_is_written_as_the_note_says() {
    let text = manifest().to_text().unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[..6],
        [
            "pbr-manifest 1",
            "product PrettyBigRock",
            "version 2.0.0-beta.1",
            "security 1",
            "date 2026-12-20",
            "keys 1"
        ]
    );
    // SHA-512 of nothing, from FIPS 180's examples.
    assert_eq!(
        lines[8],
        "file sha512 cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
         47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e 0 PBR/x86_64/startup.arc"
    );
    assert_eq!(Manifest::parse(text.as_bytes()), Ok(manifest()));
}

#[test]
fn files_are_checked_against_the_manifest() {
    let m = manifest();
    assert_eq!(m.check_file("PBR/x86_64/kernel.elf", b"a PC kernel"), Ok(()));
    assert_eq!(m.check_file("pbr/X86_64/KERNEL.ELF", b"a PC kernel"), Ok(()));
    assert_eq!(m.check_file("PBR/x86_64/kernel.elf", b"a PC kernem"), Err(Error::WrongFile));
    assert_eq!(m.check_file("PBR/x86_64/kernel.elf", b"a PC kernel "), Err(Error::WrongFile));
    assert_eq!(m.check_file("PBR/x86_64/other", b"a PC kernel"), Err(Error::WrongFile));
}

#[test]
fn only_one_spelling_is_read() {
    let good = manifest().to_text().unwrap();
    let hash = &good.lines().nth(6).unwrap()[12..140];
    let kernel = good.lines().nth(6).unwrap();
    for (from, to) in [
        ("pbr-manifest 1", "pbr-manifest 2"),
        ("pbr-manifest 1", "pbr-keys 1"),
        ("PrettyBigRock", "PrettySmallRock"),
        ("security 1", "security 01"),
        ("security 1", "security +1"),
        ("security 1", "security -1"),
        ("security 1", "security 4294967296"),
        ("security 1", "security  1"),
        ("security 1", "security 1 "),
        ("security 1", "security\t1"),
        ("security 1\n", "security 1\r\n"),
        ("security 1\n", "security 1\n\n"),
        ("security 1\n", ""),
        ("security 1\n", "security 1\nsecurity 2\n"),
        ("2026-12-20", "2026-02-29"),
        ("2026-12-20", "2026-13-01"),
        ("2026-12-20", "2026-12-00"),
        ("2026-12-20", "20 December"),
        ("file sha512", "file sha256"),
        ("file sha512", "link sha512"),
        (hash, &hash.to_uppercase()),
        (hash, &hash[1..]),
        ("PBR/aarch64/kernel.elf", "PBR/../kernel.elf"),
        ("PBR/aarch64/kernel.elf", "/PBR/kernel.elf"),
        ("PBR/aarch64/kernel.elf", "PBR//kernel.elf"),
        ("PBR/aarch64/kernel.elf", "PBR/kernel.elf/"),
        ("PBR/aarch64/kernel.elf", "PBR/kernel.elf."),
        ("PBR/aarch64/kernel.elf", "PBR\\kernel.elf"),
        ("PBR/aarch64/kernel.elf", "PBR/k\u{e9}rnel"),
        // Out of order, the same twice, and the same but for capitals (one file, on FAT).
        ("PBR/aarch64/kernel.elf", "PBR/zebra"),
        ("PBR/aarch64/kernel.elf", "PBR/x86_64/kernel.elf"),
        ("PBR/aarch64/kernel.elf", "PBR/X86_64/KERNEL.ELF"),
        (kernel, ""),
        ("startup.arc\n", "startup.arc"),
    ] {
        assert!(good.contains(from), "{from}");
        let bad = good.replacen(from, to, 1);
        assert!(Manifest::parse(bad.as_bytes()).is_err(), "{from:?} -> {to:?}");
    }
    assert_eq!(Manifest::parse(b""), Err(Error::Line(1)));
    assert_eq!(Manifest::parse(&[b'\n'; MAX_TEXT + 1]), Err(Error::TooLong));
    assert_eq!(
        Manifest::parse(good.replace("date 2026", "date x026").as_bytes()),
        Err(Error::Line(5))
    );
}

#[test]
fn a_manifest_that_would_not_read_back_is_not_written() {
    for path in ["a b", "a\nfile", "..", ""] {
        let mut m = manifest();
        m.files = vec![FileEntry::of(path, b"")];
        assert!(m.to_text().is_err(), "{path:?}");
    }
    let mut m = manifest();
    m.version = "2.0\nsecurity 9".into();
    assert!(m.to_text().is_err());
}

#[test]
fn hex_and_base64() {
    // RFC 4648, section 10.
    for (plain, coded) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ] {
        let mut out = String::new();
        text::put_base64(&mut out, plain.as_bytes());
        assert_eq!(out, coded);
        assert_eq!(text::base64(coded).as_deref(), Some(plain.as_bytes()));
    }
    let all: Vec<u8> = (0..=255).collect();
    let mut out = String::new();
    text::put_base64(&mut out, &all);
    assert_eq!(text::base64(&out), Some(all));
    // Not whole, filled in the wrong place, and with bits set that belong to no byte.
    for bad in ["Z", "Zg", "Zg=", "Z===", "====", "Zg==Zg==", "=Zg=", "Zh==", "Zm9=", "Zm-v"] {
        assert_eq!(text::base64(bad), None, "{bad}");
    }
    assert_eq!(text::hex::<2>("0aff"), Some([0x0A, 0xFF]));
    for bad in ["0af", "0afff", "0aFF", "0ag0"] {
        assert_eq!(text::hex::<2>(bad), None, "{bad}");
    }
}

#[test]
fn a_signed_manifest_is_accepted() {
    let (text, sig, keys) = &*SIGNED;
    assert_eq!(keys.check_manifest(text.as_bytes(), sig.as_bytes()), Ok(manifest()));
    // A line of an algorithm yet to be invented changes nothing.
    let more = format!("ml-dsa-9000 0011223344556677 something-else\n{sig}");
    assert_eq!(keys.check_manifest(text.as_bytes(), more.as_bytes()), Ok(manifest()));
    assert_eq!(Signatures::parse(sig.as_bytes()).unwrap().to_text(), *sig);
}

#[test]
fn both_signatures_must_be_good() {
    let (text, sig, keys) = &*SIGNED;
    let check = |s: &Signatures| keys.check_manifest(text.as_bytes(), s.to_text().as_bytes());
    let good = Signatures::parse(sig.as_bytes()).unwrap();
    let not_signed = |a| Err(Error::NotSigned(a));
    assert_eq!(check(&Signatures::default()), not_signed(Algorithm::Ed25519));
    for (i, a) in Algorithm::ALL.into_iter().enumerate() {
        assert_eq!(good.0[i].algorithm, a);
        let mut s = good.clone();
        s.0.remove(i);
        assert_eq!(check(&s), not_signed(a), "one missing");
        for change in [0, good.0[i].bytes.len() / 2, good.0[i].bytes.len() - 1] {
            let mut s = good.clone();
            s.0[i].bytes[change] ^= 1;
            assert_eq!(check(&s), not_signed(a), "one byte changed");
        }
        let mut s = good.clone();
        s.0[i].bytes.pop();
        assert_eq!(check(&s), not_signed(a), "cut short");
        let mut s = good.clone();
        s.0[i].key.0[0] ^= 1;
        assert_eq!(check(&s), not_signed(a), "a key nobody trusts");
    }
    // The same signature twice.
    let twice = format!("{sig}{sig}");
    assert_eq!(keys.check_manifest(text.as_bytes(), twice.as_bytes()), Err(Error::Line(3)));
}

#[test]
fn any_change_to_the_text_is_refused() {
    let (text, sig, keys) = &*SIGNED;
    for i in 0..text.len() {
        let mut bad = text.clone().into_bytes();
        bad[i] ^= 1;
        assert_eq!(
            keys.check_manifest(&bad, sig.as_bytes()),
            Err(Error::NotSigned(Algorithm::Ed25519)),
            "byte {i}"
        );
    }
}

/// Each kind of key signs its own kind of text and nothing else.
#[test]
fn root_keys_do_not_sign_releases_nor_release_keys_lists() {
    let (text, sig, _) = &*SIGNED;
    // The keys that signed, trusted as root keys only.
    let other = list(1, 2, 1);
    let refused = Error::NotSigned(Algorithm::Ed25519);
    assert_eq!(other.check_manifest(text.as_bytes(), sig.as_bytes()), Err(refused));

    let new = list(2, 3, 2).to_text();
    let by_root = signing_keys(2).sign(new.as_bytes()).unwrap();
    let keys = list(1, 1, 2);
    let check = |s: &Signatures| keys.check_new_list(new.as_bytes(), s.to_text().as_bytes());
    assert_eq!(check(&by_root), Ok(list(2, 3, 2)));
    // A list whose release key made the signature.
    assert_eq!(
        list(1, 2, 1).check_new_list(new.as_bytes(), by_root.to_text().as_bytes()),
        Err(refused)
    );
    // Signed by one root key only.
    let one = Signatures(by_root.0[..1].to_vec());
    assert_eq!(check(&one), Err(Error::NotSigned(Algorithm::SlhDsa)));
    // The new list, once in use, doesn't accept itself or its forerunner again.
    let again = list(2, 3, 2);
    let sig = by_root.to_text();
    assert_eq!(again.check_new_list(new.as_bytes(), sig.as_bytes()), Err(Error::OldKeys));
    // A signed list isn't a manifest, even to someone who trusts its keys for releases.
    assert_eq!(list(1, 2, 1).check_manifest(new.as_bytes(), sig.as_bytes()), Err(Error::Line(1)));
}

#[test]
fn a_key_list_holds_every_kind_of_key_once() {
    let good = list(7, 1, 2);
    let text = good.to_text();
    assert_eq!(KeyList::parse(text.as_bytes()), Ok(good));
    let lines: Vec<&str> = text.lines().collect();
    for missing in 2..6 {
        let mut l = lines.clone();
        l.remove(missing);
        assert!(KeyList::parse((l.join("\n") + "\n").as_bytes()).is_err(), "without {missing}");
    }
    let both = text.clone() + &lines[2].replace("release", "root") + "\n";
    assert_eq!(KeyList::parse(both.as_bytes()), Err(Error::Line(7)));
    // An ID that isn't the key's.
    let id = lines[2].split(' ').nth(2).unwrap();
    let wrong = text.replacen(id, "0011223344556677", 1);
    assert_eq!(KeyList::parse(wrong.as_bytes()), Err(Error::Line(3)));
}

/// A pair of keys is kept as its seed, so what a seed gives may never change.
#[test]
fn keys_from_a_seed_stay_the_same() {
    let id =
        |trust| SigningKeys::from_seed(trust, &[7; 32]).public(trust).map(|k| KeyId::of(&k.public));
    let hex = |k: KeyId| {
        let mut out = String::new();
        text::put_hex(&mut out, &k.0);
        out
    };
    let all: Vec<String> =
        [Trust::Release, Trust::Root].into_iter().flat_map(id).map(hex).collect();
    assert_eq!(all, KNOWN);
}
/// (The Ed25519 ones checked against OpenSSL, from SHAKE256 as Python has it.)
const KNOWN: [&str; 4] =
    ["1b1474e69c3a12ea", "933e00699e245d1b", "80bb11e0b1ca7673", "8aad2b8b97755ff8"];

/// Replacing the release keys, as when one is stolen: what the new keys sign is accepted by a program
/// that knows only the old ones, if the list with it is signed by the root keys it knows.
#[test]
fn a_system_may_bring_the_keys_it_is_signed_with() {
    let (text, sig, _) = &*SIGNED; // by release keys 1
    let old = list(1, 4, 2);
    let new = list(2, 1, 2).to_text();
    let by = signing_keys(2).sign(new.as_bytes()).unwrap().to_text();
    let check = |keys: &KeyList, new: &str, by: &str| {
        keys.check_system(text.as_bytes(), sig.as_bytes(), || {
            Some((new.to_string(), by.to_string()))
        })
    };
    let nobody = Err(Error::NotSigned(Algorithm::Ed25519));
    assert_eq!(check(&old, &new, &by), Ok(manifest()));
    // Without the list, or with one that isn't the root keys', or was changed.
    assert_eq!(
        old.check_system(text.as_bytes(), sig.as_bytes(), || None::<(String, String)>),
        nobody
    );
    assert_eq!(check(&list(1, 4, 3), &new, &by), nobody);
    assert_eq!(check(&old, &new.replace("version 2", "version 3"), &by), nobody);
    assert_eq!(check(&old, &new, sig), nobody);
    // A program with the new list, or a later one, doesn't go back to it.
    assert_eq!(check(&list(2, 4, 2), &new, &by), nobody);
    // One that trusts the signer already doesn't ask for the list.
    let not_asked = || -> Option<(String, String)> { panic!("asked for the list") };
    let known = list(1, 1, 2).check_system(text.as_bytes(), sig.as_bytes(), not_asked);
    assert_eq!(known, Ok(manifest()));
}

#[test]
fn a_manifest_does_not_list_what_says_who_made_it() {
    for name in ["manifest", "Manifest.sig", "keys", "KEYS.SIG"] {
        let mut m = manifest();
        m.files = vec![FileEntry::of(name, b"")];
        assert!(m.to_text().is_err(), "{name}");
        m.files = vec![FileEntry::of(&format!("a/{name}"), b"")];
        assert!(m.to_text().is_ok(), "{name}");
    }
}
