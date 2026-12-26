// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What goes in a slot of the boot partition (docs/design/0042-releases-people-can-trust.md,
//! sections 2 and 5): a whole system's files, the manifest that lists them, and its signatures. The
//! loader starts nothing from a slot whose signatures or files aren't right.
//!
//! What is built here is signed with the public test keys (`keys/test`), which say only that the
//! files are whole. A release's manifest is signed with the release keys, by a person (`cargo
//! xtask sign`).

use crate::{keys, repeat, write_out};
use pbr_crypto::sha2::Sha256;
use pbr_release::{FileEntry, KeyList, Manifest, NEW_KEYS, TRUSTED};
use std::fs;
use std::path::Path;

/// The security number (note 0042, decision 6): it goes up when an older version must not be put
/// back, because of a flaw it had or because it can't read what this one writes.
const SECURITY: u32 = 1;

/// Files by their paths in a slot.
pub type Files<'a> = Vec<(String, &'a [u8])>;

/// An update file (`.pbu`, note 0042, section 6) of `version` with these files: an archive of the
/// manifest, its signatures, and what it lists. With `new_keys` it is signed with the second pair of
/// test keys, which nothing trusts yet, and brings the list that names them, as the first release
/// after the release keys are replaced will.
pub fn update(
    root: &Path,
    version: &str,
    files: &[(String, &[u8])],
    new_keys: bool,
) -> Result<Vec<u8>, String> {
    let now = trusted()?;
    let next = keys::next_test_list(&now);
    let list = if new_keys { &next } else { &now };
    let sign = if new_keys { keys::sign_with_next_test_keys } else { keys::sign_with_test_keys };
    let (files, manifest, signatures) = signed_by(root, version, files, list, sign)?;
    let mut all = vec![("manifest", manifest.as_bytes()), ("manifest.sig", signatures.as_bytes())];
    let text = next.to_text();
    let by;
    if new_keys {
        by = kept(
            root,
            &text,
            |s| now.check_new_list(text.as_bytes(), s.as_bytes()).is_ok(),
            || keys::sign_list_with_test_keys(&text, &now),
        )?;
        all.extend([(NEW_KEYS[0], text.as_bytes()), (NEW_KEYS[1], by.as_bytes())]);
    }
    all.extend(files.iter().map(|(p, d)| (p.as_str(), *d)));
    pbr_archive::build(&all).map_err(|e| format!("the update file: {e}"))
}

/// The keys everything built here trusts.
fn trusted() -> Result<KeyList, String> {
    KeyList::parse(TRUSTED).map_err(|e| format!("keys/test/keys.txt: {e}"))
}

/// A system's files, sorted, with their manifest and the test keys' signatures of it.
pub fn signed<'a>(
    root: &Path,
    version: &str,
    files: &[(String, &'a [u8])],
) -> Result<(Files<'a>, String, String), String> {
    signed_by(root, version, files, &trusted()?, keys::sign_with_test_keys)
}

/// The same, signed by `sign`, whose keys are in `list`.
fn signed_by<'a>(
    root: &Path,
    version: &str,
    files: &[(String, &'a [u8])],
    list: &KeyList,
    sign: impl Fn(&[u8], &KeyList) -> Result<String, String>,
) -> Result<(Files<'a>, String, String), String> {
    let mut files = files.to_vec();
    // As a manifest lists them: by path, capitals and small letters alike.
    files.sort_by_key(|(p, _)| p.to_ascii_lowercase());
    let manifest = Manifest {
        version: version.into(),
        security: SECURITY,
        date: date(repeat::source_time()),
        keys: list.version,
        files: files.iter().map(|(p, d)| FileEntry::of(p, d)).collect(),
    };
    let text = manifest.to_text().map_err(|e| format!("a slot's manifest: {e}"))?;
    let signatures = kept(
        root,
        &text,
        |s| list.check_manifest(text.as_bytes(), s.as_bytes()).is_ok(),
        || sign(text.as_bytes(), list),
    )?;
    Ok((files, text, signatures))
}

/// The signatures of `text`: those in `build/signatures` if they are `good`, or else what `make`
/// makes, kept there for the next build. SLH-DSA takes seconds to sign, and always gives the same
/// signature for the same text.
fn kept(
    root: &Path,
    text: &str,
    good: impl Fn(&str) -> bool,
    make: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    let name: String = Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let rel = format!("build/signatures/{name}.sig");
    if let Ok(kept) = fs::read_to_string(root.join(&rel))
        && good(&kept)
    {
        return Ok(kept);
    }
    let made = make()?;
    write_out(root, &rel, made.as_bytes())?;
    Ok(made)
}

/// A time in seconds since 1970 as its day, `2026-12-20`.
fn date(seconds: u64) -> String {
    // Days since 1 March of year 0, which puts the leap day at a year's end: 400 years are always
    // 146,097 days (the usual "civil from days" sum).
    let z = seconds / 86_400 + 719_468;
    let (era, day) = (z / 146_097, z % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let m = (5 * day + 2) / 153;
    let (d, m) = (day - (153 * m + 2) / 5 + 1, if m < 10 { m + 3 } else { m - 9 });
    let y = year + era * 400 + u64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_named_right() {
        for (s, d) in [
            (0, "1970-01-01"),
            (951_782_400, "2000-02-29"),
            (951_868_800, "2000-03-01"),
            (1_798_156_799, "2026-12-24"),
            (1_798_156_800, "2026-12-25"),
            (4_107_542_400, "2100-03-01"),
        ] {
            assert_eq!(date(s), d);
        }
    }

    #[test]
    fn a_slot_is_what_the_loader_accepts() {
        let root = std::env::temp_dir().join(format!("pbr-slot-{}", std::process::id()));
        let files: Vec<(String, &[u8])> = vec![
            ("x86_64/startup.arc".into(), b"programs"),
            ("aarch64/kernel.elf".into(), b"one kernel"),
            ("x86_64/kernel.elf".into(), b"another"),
        ];
        let (sorted, text, sig) = signed(&root, "1.0", &files).unwrap();
        assert_eq!(sorted[0].0, "aarch64/kernel.elf");
        let list = KeyList::parse(TRUSTED).unwrap();
        let m = list.check_manifest(text.as_bytes(), sig.as_bytes()).unwrap();
        for (p, d) in &files {
            assert_eq!(m.check_file(p, d), Ok(()));
        }
        // The second time it is found, not made again.
        assert_eq!(fs::read_dir(root.join("build/signatures")).unwrap().count(), 1);
        assert_eq!(signed(&root, "1.0", &files).unwrap().2, sig);
        let _ = fs::remove_dir_all(root);
    }
}
