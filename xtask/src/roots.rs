// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! `cargo xtask roots`: turns Mozilla's root store (`data/roots/certdata.txt`, from NSS) into
//! the table `lib/x509` builds in, `lib/x509/src/roots.bin` (note 0039, section 3).
//!
//! `certdata.txt` is a list of objects in NSS's text format: each starts with
//! `CKA_CLASS CK_OBJECT_CLASS` and a kind, then one attribute a line (`CKA_NAME TYPE value`), with
//! binary values written as `MULTILINE_OCTAL`, lines of `\ooo` escapes ending at `END`.
//! *Certificate* objects carry the certificate (`CKA_VALUE`) and, for some, the date after which
//! Mozilla no longer trusts what it issues for websites (`CKA_NSS_SERVER_DISTRUST_AFTER`, a
//! UTCTime); *trust* objects, matched to their certificate by issuer and serial number, say what
//! it is trusted for. Only roots trusted to issue website certificates
//! (`CKA_TRUST_SERVER_AUTH CKT_NSS_TRUSTED_DELEGATOR`) go into the table.
//!
//! The table (read by `lib/x509/src/roots.rs`, which must agree): `PBRROOTS`, a u32 count, then
//! for each root a u8 of flags (bit 0: it has a distrust-after date; bit 1: name constraints
//! follow it), an i64 date (seconds since 1970, 0 when there is none), a u16 length and the
//! certificate's DER, then, with bit 1, a u16 length and the constraints' DER; numbers
//! little-endian.
//!
//! Mozilla limits a few government roots to their own country's names, in NSS's *code*
//! (`lib/certdb/genname.c`, `builtInNameConstraints`), not in `certdata.txt`: [`IMPOSED`] is
//! those, and must be compared with that file whenever `certdata.txt` is refreshed. The same
//! source gives the same bytes, so a test checks the checked-in table is current.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use pbr_crypto::sha2::Sha256;

use crate::Result;

/// Where the table goes.
pub const TABLE: &str = "lib/x509/src/roots.bin";

/// The roots Mozilla's code limits to some names (see above), as of the release in
/// `data/roots/VERSION`: the common name at the end of the root's subject, and the DNS names it
/// may issue for. (NSS's other entry, ANSSI's "IGC/A", is for a root no longer in the store;
/// it is here so that its return would be noticed.)
const IMPOSED: &[(&str, &[&str])] =
    &[("TUBITAK Kamu SM SSL Kok Sertifikasi - Surum 1", &[".tr"]), ("IGC/A", &[])];

/// The name constraints extension's contents permitting only `names` (RFC 5280, 4.2.1.10).
fn constraints(names: &[&str]) -> Vec<u8> {
    // (Every length here is below 128, so each fits DER's one-byte form.)
    let tlv = |tag: u8, v: &[u8]| {
        assert!(v.len() < 128, "imposed constraints too long for this short encoder");
        [&[tag, v.len() as u8], v].concat()
    };
    let trees: Vec<u8> = names.iter().flat_map(|n| tlv(0x30, &tlv(0x82, n.as_bytes()))).collect();
    tlv(0x30, &tlv(0xa0, &trees))
}

/// One object's attributes: name → (type, value). Octal values are decoded to bytes.
type Object = BTreeMap<String, (String, Vec<u8>)>;

/// The objects in `certdata.txt`.
fn objects(text: &str) -> Result<Vec<Object>> {
    let mut out = Vec::new();
    let mut cur: Option<Object> = None;
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let line = line.trim_end();
        if line.starts_with('#') || line.is_empty() || line.starts_with("BEGINDATA") {
            continue;
        }
        let mut parts = line.splitn(3, ' ');
        let (Some(name), Some(kind)) = (parts.next(), parts.next()) else {
            return Err(format!("certdata.txt: a line I can't read: {line}"));
        };
        let rest = parts.next().unwrap_or("");
        let value = if kind == "MULTILINE_OCTAL" {
            let mut bytes = Vec::new();
            for l in lines.by_ref() {
                if l.trim() == "END" {
                    break;
                }
                for esc in l.trim().split('\\').filter(|s| !s.is_empty()) {
                    bytes.push(
                        u8::from_str_radix(esc, 8)
                            .map_err(|_| format!("certdata.txt: bad octal {esc}"))?,
                    );
                }
            }
            bytes
        } else {
            rest.as_bytes().to_vec()
        };
        if name == "CKA_CLASS" {
            if let Some(o) = cur.take() {
                out.push(o);
            }
            cur = Some(Object::new());
        }
        if let Some(o) = cur.as_mut() {
            o.insert(name.to_string(), (kind.to_string(), value));
        }
    }
    if let Some(o) = cur.take() {
        out.push(o);
    }
    Ok(out)
}

fn class(o: &Object) -> &[u8] {
    o.get("CKA_CLASS").map_or(&[][..], |(_, v)| v.as_slice())
}

/// A UTCTime (YYMMDDHHMMSSZ) as seconds since 1970.
fn utc_time(b: &[u8]) -> Result<i64> {
    let s = std::str::from_utf8(b).map_err(|_| "a distrust date that isn't text")?;
    let n = |r: std::ops::Range<usize>| -> Result<i64> {
        s.get(r).and_then(|x| x.parse().ok()).ok_or_else(|| format!("a bad distrust date: {s}"))
    };
    if s.len() != 13 || !s.ends_with('Z') {
        return Err(format!("a bad distrust date: {s}"));
    }
    let yy = n(0..2)?;
    let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
    let (m, d) = (n(2..4)?, n(4..6)?);
    // Days from 1970-01-01 (Howard Hinnant's algorithm).
    let y = year - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Ok(days * 86_400 + n(6..8)? * 3600 + n(8..10)? * 60 + n(10..12)?)
}

/// The table's bytes from `certdata.txt`'s text.
pub fn table(text: &str) -> Result<(Vec<u8>, usize)> {
    let objs = objects(text)?;
    let mut distrusted = 0;
    // Trust objects for websites, by (issuer, serial).
    let mut trusted: BTreeMap<(Vec<u8>, Vec<u8>), bool> = BTreeMap::new();
    for o in objs.iter().filter(|o| class(o) == b"CKO_NSS_TRUST") {
        // Mozilla distrusts a certificate by name only when it must be refused wherever it turns
        // up, which nothing here could do: it would have to be built first.
        if o.values().any(|(_, v)| v.as_slice() == b"CKT_NSS_NOT_TRUSTED") {
            distrusted += 1;
        }
        let key = |k: &str| o.get(k).map(|(_, v)| v.clone()).unwrap_or_default();
        let server = o
            .get("CKA_TRUST_SERVER_AUTH")
            .is_some_and(|(_, v)| v.as_slice() == b"CKT_NSS_TRUSTED_DELEGATOR");
        trusted.insert((key("CKA_ISSUER"), key("CKA_SERIAL_NUMBER")), server);
    }
    let mut out = b"PBRROOTS".to_vec();
    out.extend(0u32.to_le_bytes());
    let mut count = 0usize;
    let mut used = vec![false; IMPOSED.len()];
    for o in objs.iter().filter(|o| class(o) == b"CKO_CERTIFICATE") {
        let key = |k: &str| o.get(k).map(|(_, v)| v.clone()).unwrap_or_default();
        if trusted.get(&(key("CKA_ISSUER"), key("CKA_SERIAL_NUMBER"))) != Some(&true) {
            continue;
        }
        let der = key("CKA_VALUE");
        if der.is_empty() || der.len() > u16::MAX as usize {
            return Err(String::from("certdata.txt: a trusted root without a usable certificate"));
        }
        // The subject ends with its common name, so what it says is the end of the subject.
        let subject = key("CKA_SUBJECT");
        let limit = IMPOSED.iter().position(|(cn, _)| subject.ends_with(cn.as_bytes()));
        let limits = match limit.map(|i| IMPOSED[i]) {
            Some((cn, [])) => return Err(format!("certdata.txt: {cn} is back: give its names")),
            Some((_, names)) => {
                used[limit.unwrap_or(0)] = true;
                // 2.5.29.30: with constraints of its own, both would have to be met.
                if der.windows(5).any(|w| w == [6, 3, 0x55, 0x1d, 0x1e]) {
                    return Err(String::from("a root with both its own and imposed constraints"));
                }
                Some(constraints(names))
            }
            None => None,
        };
        // Anything but a date or "none" is an error: a limit missed would be trust given.
        let date = match o.get("CKA_NSS_SERVER_DISTRUST_AFTER") {
            Some((kind, v)) if kind == "MULTILINE_OCTAL" => Some(utc_time(v)?),
            Some((_, v)) if v.as_slice() == b"CK_FALSE" => None,
            None => None,
            Some(_) => return Err(String::from("certdata.txt: a distrust date I can't read")),
        };
        out.push(u8::from(date.is_some()) | u8::from(limits.is_some()) << 1);
        out.extend(date.unwrap_or(0).to_le_bytes());
        out.extend((der.len() as u16).to_le_bytes());
        out.extend(&der);
        if let Some(nc) = limits {
            out.extend((nc.len() as u16).to_le_bytes());
            out.extend(nc);
        }
        count += 1;
    }
    if distrusted > 0 {
        return Err(format!("certdata.txt: {distrusted} certificates distrusted by name"));
    }
    for ((cn, names), used) in IMPOSED.iter().zip(used) {
        if !names.is_empty() && !used {
            return Err(format!("certdata.txt: no root called {cn}: is it still limited?"));
        }
    }
    out[8..12].copy_from_slice(&(count as u32).to_le_bytes());
    Ok((out, count))
}

/// Checks `certdata.txt` against `SHA256SUMS`, and reads it.
fn source(root: &Path) -> Result<String> {
    let dir = root.join("data/roots");
    let bytes = fs::read(dir.join("certdata.txt")).map_err(|e| format!("certdata.txt: {e}"))?;
    let sums =
        fs::read_to_string(dir.join("SHA256SUMS")).map_err(|e| format!("SHA256SUMS: {e}"))?;
    let want = sums
        .lines()
        .find_map(|l| l.strip_suffix("  certdata.txt"))
        .ok_or("SHA256SUMS doesn't list certdata.txt")?;
    let got: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        return Err(format!("certdata.txt's SHA-256 is {got}, not the {want} recorded"));
    }
    String::from_utf8(bytes).map_err(|_| String::from("certdata.txt isn't UTF-8"))
}

/// `cargo xtask roots`.
pub fn run(root: &Path) -> Result {
    let (bytes, count) = table(&source(root)?)?;
    fs::write(root.join(TABLE), &bytes).map_err(|e| format!("{TABLE}: {e}"))?;
    println!("roots: {count} roots trusted for websites, {} bytes, in {TABLE}", bytes.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checked_in_table_is_current() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let (bytes, count) = table(&source(&root).unwrap()).unwrap();
        assert!(count > 100, "only {count} roots");
        let checked_in = fs::read(root.join(TABLE)).unwrap();
        assert!(checked_in == bytes, "{TABLE} is out of date: run cargo xtask roots");
    }

    #[test]
    fn distrust_dates() {
        assert_eq!(utc_time(b"191130000000Z"), Ok(1_575_072_000));
        assert_eq!(utc_time(b"700101000000Z"), Ok(0));
        assert!(utc_time(b"1911300000Z").is_err());
    }
}
