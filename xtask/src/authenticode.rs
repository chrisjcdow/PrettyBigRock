// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Signing the UEFI loaders for Secure Boot (docs/design/0042-releases-people-can-trust.md, section 7).
//!
//! With **Secure Boot** on, a PC's firmware starts only programs signed by a key it knows: those of
//! Microsoft and the PC's maker, and any its owner adds. So our own loader starts there once the
//! owner has added our **certificate**, a public key with a name.
//!
//! The signature is Microsoft's **Authenticode**: a hash of the program, wrapped in a message in the
//! PKCS #7 format (RFC 2315) and put at the program's end. The hash leaves out the three places that
//! adding the signature changes, so a signed program with its signature taken off is the program
//! as it was built, byte for byte: anyone can build the loader and put the published signature on
//! it (`attach`).
//!
//! Certificates and PKCS #7 are written in **DER**: every value is a tag saying what it is, its
//! length, and its bytes, which for a list are more of the same. [`der`] writes one.

use pbr_crypto::rsa::HashKind;
use pbr_crypto::rsa_key::SecretKey;
use pbr_crypto::sha2::Sha256;

type Result<T> = std::result::Result<T, String>;

const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const OCTET_STRING: u8 = 0x04;
const NULL: &[u8] = &[0x05, 0];
const OID: u8 = 0x06;
const UTF8: u8 = 0x0c;
const UTC_TIME: u8 = 0x17;
const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
/// `[0]` and `[2]`, holding more values; and `[0]` holding bytes.
const HOLDS_0: u8 = 0xa0;
const HOLDS_2: u8 = 0xa2;
const HOLDS_3: u8 = 0xa3;
const BYTES_0: u8 = 0x80;

// Object identifiers: the numbers these formats name things by, as DER writes them.
const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const SHA256_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
const SIGNED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
const CONTENT_TYPE: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x03];
const MESSAGE_DIGEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x04];
/// Microsoft's: "an Authenticode hash", and "of a PE program".
const SPC_INDIRECT_DATA: &[u8] = &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x01, 0x04];
const SPC_PE_IMAGE: &[u8] = &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x01, 0x0f];
const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
const BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const SUBJECT_KEY_ID: &[u8] = &[0x55, 0x1d, 0x0e];

/// A value in DER: `tag`, the length, and `parts` one after another.
fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = vec![tag];
    if len < 128 {
        out.push(len as u8);
    } else {
        // The length's own length first, with the top bit set, then the length.
        let bytes = len.to_be_bytes();
        let bytes = &bytes[bytes.iter().take_while(|b| **b == 0).count()..];
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    parts.iter().for_each(|p| out.extend(*p));
    out
}

/// A positive number, big-endian. DER's numbers have a sign, the top bit, so one that has that bit
/// set gets a zero before it.
fn positive(n: &[u8]) -> Vec<u8> {
    let n = &n[n.iter().take_while(|b| **b == 0).count().min(n.len() - 1)..];
    der(INTEGER, &[if n[0] & 0x80 != 0 { &[0] } else { &[] }, n])
}

/// The name of an algorithm that has no settings.
fn algorithm(oid: &[u8]) -> Vec<u8> {
    der(SEQUENCE, &[&der(OID, &[oid]), NULL])
}

/// Signs with `key`: the signature's bytes.
fn sign(key: &SecretKey, what: &[u8]) -> Result<Vec<u8>> {
    key.sign_pkcs1(HashKind::Sha256, &Sha256::digest(what)).ok_or("RSA signing failed".into())
}

/// The two parts of a certificate that say which one it is.
struct Identity {
    name: Vec<u8>,
    serial: Vec<u8>,
}

fn identity(key: &SecretKey, name: &str) -> Identity {
    let common_name = der(SEQUENCE, &[&der(OID, &[COMMON_NAME]), &der(UTF8, &[name.as_bytes()])]);
    // The serial number comes from the key, so that the same key always has the same certificate. (The
    // top bit is cleared and the next set, so that it is positive and always as long.)
    let mut serial = Sha256::digest(key.modulus());
    serial[0] = serial[0] & 0x7f | 0x40;
    Identity { name: der(SEQUENCE, &[&der(SET, &[&common_name])]), serial: positive(&serial[..16]) }
}

/// `key`'s certificate, signed by itself (X.509, RFC 5280): what the owner of a PC adds to its
/// firmware. The same key and name always give the same bytes.
pub fn certificate(key: &SecretKey, name: &str) -> Result<Vec<u8>> {
    let id = identity(key, name);
    // Firmware doesn't look at the dates, since its clock may be wrong and what it starts must go on
    // starting; they are the project's first year and the last this way of writing dates has.
    let dates = [b"260101000000Z", b"491231235959Z"].map(|d| der(UTC_TIME, &[d]));
    let public = der(SEQUENCE, &[&positive(key.modulus()), &der(INTEGER, &[&[1, 0, 1]])]);
    let key_info = der(SEQUENCE, &[&algorithm(RSA), &der(BIT_STRING, &[&[0], &public])]);
    // That it may sign for others too, as every self-signed certificate made with common tools
    // says, since firmware is tested with those; and a short name for the key.
    let is_true: &[u8] = &[0x01, 1, 0xff];
    let extension = |oid, critical: &[u8], value: Vec<u8>| {
        der(SEQUENCE, &[&der(OID, &[oid]), critical, &der(OCTET_STRING, &[&value])])
    };
    let key_id = &Sha256::digest(&public)[..20];
    let extensions = der(
        SEQUENCE,
        &[
            &extension(BASIC_CONSTRAINTS, is_true, der(SEQUENCE, &[is_true])),
            &extension(SUBJECT_KEY_ID, &[], der(OCTET_STRING, &[key_id])),
        ],
    );
    let body = der(
        SEQUENCE,
        &[
            &der(HOLDS_0, &[&der(INTEGER, &[&[2]])]), // version 3
            &id.serial,
            &algorithm(SHA256_WITH_RSA),
            &id.name, // who signed it
            &der(SEQUENCE, &[&dates[0], &dates[1]]),
            &id.name, // whose it is
            &key_info,
            &der(HOLDS_3, &[&extensions]),
        ],
    );
    let signature = der(BIT_STRING, &[&[0], &sign(key, &body)?]);
    Ok(der(SEQUENCE, &[&body, &algorithm(SHA256_WITH_RSA), &signature]))
}

/// Where a program (in the PE format, as Windows' and UEFI's programs are) keeps the things that
/// signing it touches.
struct Places {
    /// Its checksum, which UEFI doesn't look at: 4 bytes.
    checksum: usize,
    /// The place and size of its signatures, 4 bytes each: zeros if it has none.
    table: usize,
}

fn places(pe: &[u8]) -> Result<Places> {
    let bad = || "the loader isn't a 64-bit PE program with room for a signature".to_string();
    let long = |at: usize| -> Option<usize> {
        Some(u32::from_le_bytes(*pe.get(at..)?.first_chunk()?) as usize)
    };
    let start = long(0x3c).ok_or_else(bad)?;
    // `PE\0\0`, 20 bytes about the file, then the "optional" header, which starts with 0x20b for 64
    // bits. The signatures' entry is the fifth in a list whose length comes just before it.
    let header = start + 24;
    let entries = long(header + 108).ok_or_else(bad)?;
    let good = pe.get(..2) == Some(b"MZ")
        && pe.get(start..start + 4) == Some(b"PE\0\0")
        && pe.get(header..header + 2) == Some(&[0x0b, 0x02])
        && entries > 4
        && pe.len() >= header + 152;
    good.then_some(Places { checksum: header + 64, table: header + 144 }).ok_or_else(bad)
}

/// The Authenticode hash of an unsigned program, whose length is a multiple of 8.
fn hash(pe: &[u8]) -> Result<[u8; 32]> {
    let p = places(pe)?;
    let mut h = Sha256::new();
    h.update(&pe[..p.checksum]);
    h.update(&pe[p.checksum + 4..p.table]);
    h.update(&pe[p.table + 8..]);
    Ok(h.finish())
}

/// The program made a multiple of 8 bytes long, as the hash and the signature's place need.
fn padded(pe: &[u8]) -> Vec<u8> {
    let mut out = pe.to_vec();
    out.resize(pe.len().next_multiple_of(8), 0);
    out
}

/// The signature of an unsigned loader, to be [`attach`]ed to it. `name` is the certificate's.
pub fn signature(pe: &[u8], key: &SecretKey, name: &str) -> Result<Vec<u8>> {
    let id = identity(key, name);
    let sha256 = algorithm(SHA256);
    // What is signed: "the Authenticode hash of a PE program is ...". (The first part would name
    // what else was hashed; nobody uses it, and everybody writes it.)
    let nothing = der(HOLDS_0, &[&der(HOLDS_2, &[&der(BYTES_0, &[])])]);
    let kind = der(SEQUENCE, &[&der(BIT_STRING, &[&[0]]), &nothing]);
    let kind = der(SEQUENCE, &[&der(OID, &[SPC_PE_IMAGE]), &kind]);
    let digest = der(SEQUENCE, &[&sha256, &der(OCTET_STRING, &[&hash(&padded(pe))?])]);
    let said = [kind, digest].concat();
    let content = der(HOLDS_0, &[&der(SEQUENCE, &[&said])]);
    let content = der(SEQUENCE, &[&der(OID, &[SPC_INDIRECT_DATA]), &content]);
    // RSA signs not that, but two statements about it: what kind of thing it is, and its hash (without
    // its tag and length). No date, which would make every signature different.
    let attribute = |oid, value: Vec<u8>| der(SEQUENCE, &[&der(OID, &[oid]), &der(SET, &[&value])]);
    let attributes = [
        attribute(CONTENT_TYPE, der(OID, &[SPC_INDIRECT_DATA])),
        attribute(MESSAGE_DIGEST, der(OCTET_STRING, &[&Sha256::digest(&said)])),
    ]
    .concat();
    // (Signed as a set, and written down under another tag: RFC 2315, section 9.3.)
    let signed = sign(key, &der(SET, &[&attributes]))?;
    let one = der(INTEGER, &[&[1]]);
    let signer = der(
        SEQUENCE,
        &[
            &one,
            &der(SEQUENCE, &[&id.name, &id.serial]),
            &sha256,
            &der(HOLDS_0, &[&attributes]),
            &algorithm(RSA),
            &der(OCTET_STRING, &[&signed]),
        ],
    );
    let message = der(
        SEQUENCE,
        &[
            &one,
            &der(SET, &[&sha256]),
            &content,
            &der(HOLDS_0, &[&certificate(key, name)?]),
            &der(SET, &[&signer]),
        ],
    );
    let message = der(SEQUENCE, &[&der(OID, &[SIGNED_DATA]), &der(HOLDS_0, &[&message])]);
    // The program's list of signatures, with this one: its length, the version of the list, 2 for
    // PKCS #7, and the message, filled up to a multiple of 8.
    let mut entry = (8 + message.len() as u32).to_le_bytes().to_vec();
    entry.extend([0x00, 0x02, 0x02, 0x00]);
    entry.extend(message);
    Ok(padded(&entry))
}

/// Puts a signature on the unsigned loader it was made for.
pub fn attach(pe: &[u8], signature: &[u8]) -> Result<Vec<u8>> {
    let table = places(pe)?.table;
    if pe[table..table + 8] != [0; 8] {
        return Err("the loader is signed already".into());
    }
    let mut out = padded(pe);
    let at = u32::try_from(out.len()).map_err(|_| "a loader of 4 GiB")?;
    out[table..table + 4].copy_from_slice(&at.to_le_bytes());
    out[table + 4..table + 8].copy_from_slice(&(signature.len() as u32).to_le_bytes());
    out.extend(signature);
    Ok(out)
}

/// The loader `pe`, signed.
pub fn signed(pe: &[u8], key: &SecretKey, name: &str) -> Result<Vec<u8>> {
    attach(pe, &signature(pe, key, name)?)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::keys;
    use std::fs;
    use std::process::Command;

    /// The smallest thing with a PE program's headers, and something in it.
    pub fn program(len: usize) -> Vec<u8> {
        let mut pe = vec![0; len];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3c] = 0x80;
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes()); // x86-64
        pe[0x86] = 1; // sections
        pe[0x94..0x96].copy_from_slice(&240u16.to_le_bytes()); // the next header's length
        let h = 0x98;
        pe[h..h + 2].copy_from_slice(&[0x0b, 0x02]);
        pe[h + 32] = 0x10; // alignments
        pe[h + 36] = 0x10;
        pe[h + 60..h + 64].copy_from_slice(&512u32.to_le_bytes()); // the headers' length
        pe[h + 108] = 16; // the list of tables
        let s = h + 240;
        pe[s..s + 5].copy_from_slice(b".text");
        let size = (len as u32 - 512).to_le_bytes();
        pe[s + 8..s + 12].copy_from_slice(&size);
        pe[s + 13] = 0x10;
        pe[s + 16..s + 20].copy_from_slice(&size);
        pe[s + 20..s + 24].copy_from_slice(&512u32.to_le_bytes());
        for (i, b) in pe[512..].iter_mut().enumerate() {
            *b = i as u8;
        }
        pe
    }

    #[test]
    fn numbers_and_lengths_in_der() {
        assert_eq!(positive(&[0, 0, 5]), [2, 1, 5]);
        assert_eq!(positive(&[0x80]), [2, 2, 0, 0x80]);
        assert_eq!(positive(&[0, 0]), [2, 1, 0]);
        assert_eq!(der(4, &[&[7; 127]])[..3], [4, 127, 7]);
        assert_eq!(der(4, &[&[7; 128]])[..4], [4, 0x81, 128, 7]);
        assert_eq!(der(4, &[&[7; 200], &[8; 100]])[..5], [4, 0x82, 1, 44, 7]);
    }

    /// `sbverify` (sbsigntool, from Ubuntu's Secure Boot tools) and OpenSSL accept what is made, and
    /// refuse it changed.
    #[test]
    fn others_accept_the_signature() {
        let dir = std::env::temp_dir().join(format!("pbr-sb-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = |n: &str| dir.join(n).to_str().unwrap().to_string();
        let key = keys::test_secure_boot_key();
        let cert = certificate(&key, "A test").unwrap();
        assert_eq!(cert, certificate(&key, "A test").unwrap());
        fs::write(path("c.der"), &cert).unwrap();
        let openssl = |args: &[&str]| Command::new("openssl").args(args).output().unwrap();
        let (der, pem) = (path("c.der"), path("c.pem"));
        let said = openssl(&["x509", "-inform", "DER", "-in", &der, "-text", "-noout"]);
        let said = String::from_utf8(said.stdout).unwrap();
        for part in ["CN = A test", "Public-Key: (2048 bit)", "Exponent: 65537", "CA:TRUE"] {
            assert!(said.replace("CN=", "CN = ").contains(part), "{part} in {said}");
        }
        assert!(openssl(&["x509", "-inform", "DER", "-in", &der, "-out", &pem]).status.success());
        // Signed by itself: OpenSSL checks the signature with the key inside.
        let ok = openssl(&["verify", "-check_ss_sig", "-CAfile", &pem, &pem]);
        assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));

        // (A length that isn't a multiple of 8 too.)
        for len in [4096, 4093] {
            let pe = program(len);
            let one = signed(&pe, &key, "A test").unwrap();
            assert_eq!(one, signed(&pe, &key, "A test").unwrap());
            assert!(attach(&one, &[0; 8]).is_err(), "signed twice");
            // Without the signature and the two numbers that say where it is, it is what it was.
            let mut back = one[..len].to_vec();
            let table = places(&pe).unwrap().table;
            back[table..table + 8].fill(0);
            assert_eq!(back, pe);

            let check = |bytes: &[u8]| {
                fs::write(path("p.efi"), bytes).unwrap();
                match Command::new("sbverify").args(["--cert", &pem, &path("p.efi")]).output() {
                    Ok(o) => Some(o.status.success()),
                    Err(_) => None,
                }
            };
            let Some(good) = check(&one) else {
                eprintln!("(sbverify isn't installed: `sbsigntool`; its half is skipped)");
                break;
            };
            assert!(good, "sbverify refuses it");
            for at in [600, len - 1, one.len() - 100] {
                let mut bad = one.clone();
                bad[at] ^= 1;
                assert_eq!(check(&bad), Some(false), "byte {at} changed");
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_isnt_a_program_is_refused() {
        let pe = program(4096);
        assert!(places(&pe).is_ok());
        for (at, len) in [(0, 4096), (0x80, 4096), (0x98, 4096), (0x98 + 108, 4096)] {
            let mut bad = pe[..len].to_vec();
            bad[at] = 0;
            assert!(places(&bad).is_err(), "{at:#x}");
        }
        for len in [0, 2, 0x40, 0x90, 0x120] {
            assert!(places(&pe[..len]).is_err(), "{len} bytes");
        }
    }
}
