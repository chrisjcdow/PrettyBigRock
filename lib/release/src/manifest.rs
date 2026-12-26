// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The release manifest (note 0042, section 2).

use crate::text::{self, Lines};
use crate::{Error, MAX_TEXT};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use pbr_crypto::sha2::Sha512;

/// The first line, which also keeps a signature of a manifest from passing for one of any other
/// kind of text.
const HEADER: [&str; 2] = ["pbr-manifest", "1"];
const PRODUCT: &str = "PrettyBigRock";

/// One file of a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    /// Its path, from the top of what the manifest describes, with `/` between folders.
    pub path: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its SHA-512.
    pub sha512: [u8; 64],
}

/// What a release holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// Its version, such as `2.0.0-beta.1`.
    pub version: String,
    /// The security number. An update with a lower one than the installed system's is refused, so
    /// nobody can bring back an old release for the sake of a flaw it had (decision 6).
    pub security: u32,
    /// The day it was made, as `2026-12-20`.
    pub date: String,
    /// The version of the key list whose keys sign it (section 4).
    pub keys: u32,
    /// The files, sorted by path.
    pub files: Vec<FileEntry>,
}

impl Manifest {
    /// Reads a manifest. **It says nothing about who wrote it**: use
    /// [`crate::KeyList::check_manifest`] for that, unless you are about to sign it.
    pub fn parse(text: &[u8]) -> Result<Manifest, Error> {
        let mut lines = Lines::new(text, MAX_TEXT)?;
        if lines.value(HEADER[0])? != HEADER[1] || lines.value("product")? != PRODUCT {
            return Err(lines.bad());
        }
        let version = lines.value("version")?;
        if !good_name(version) {
            return Err(lines.bad());
        }
        let security = lines.number("security")?;
        let date = lines.value("date")?;
        if !good_date(date) {
            return Err(lines.bad());
        }
        let keys = lines.number("keys")?;
        let mut files: Vec<FileEntry> = Vec::new();
        while let Some([kind, algorithm, hash, size, path]) = lines.fields::<5>()? {
            // `then_some(())?` turns "is it so?" into "stop here if it isn't".
            let entry = (|| {
                (kind == "file" && algorithm == "sha512" && good_path(path)).then_some(())?;
                files.last().is_none_or(|l| before(&l.path, path)).then_some(())?;
                let (sha512, size) = (text::hex(hash)?, text::number(size)?);
                Some(FileEntry { path: path.into(), size, sha512 })
            })();
            files.push(entry.ok_or(lines.bad())?);
        }
        Ok(Manifest { version: version.into(), security, date: date.into(), keys, files })
    }

    /// The manifest as text, to be signed. An error if it can't be written so that
    /// [`Manifest::parse`] reads the same back (a path with a space in it, say).
    pub fn to_text(&self) -> Result<String, Error> {
        let mut out = format!(
            "{} {}\nproduct {PRODUCT}\nversion {}\nsecurity {}\ndate {}\nkeys {}\n",
            HEADER[0], HEADER[1], self.version, self.security, self.date, self.keys
        );
        for f in &self.files {
            out.push_str("file sha512 ");
            text::put_hex(&mut out, &f.sha512);
            out.push_str(&format!(" {} {}\n", f.size, f.path));
        }
        // Reading it back is the simplest check that covers every rule.
        if Manifest::parse(out.as_bytes())? == *self { Ok(out) } else { Err(Error::Line(1)) }
    }

    /// The entry for `path`. Capital letters don't matter, as on the boot partition.
    pub fn file(&self, path: &str) -> Option<&FileEntry> {
        self.files.iter().find(|f| f.path.eq_ignore_ascii_case(path))
    }

    /// Whether `bytes` is what the file at `path` should hold.
    pub fn check_file(&self, path: &str, bytes: &[u8]) -> Result<(), Error> {
        let f = self.file(path).ok_or(Error::WrongFile)?;
        // The size first: it costs nothing, and hashing does.
        if f.size == bytes.len() as u64 && f.sha512 == Sha512::digest(bytes) {
            Ok(())
        } else {
            Err(Error::WrongFile)
        }
    }
}

impl FileEntry {
    /// The entry for a file holding `bytes`.
    pub fn of(path: &str, bytes: &[u8]) -> FileEntry {
        FileEntry { path: path.into(), size: bytes.len() as u64, sha512: Sha512::digest(bytes) }
    }
}

/// Whether path `a` comes before `b` in a manifest, which also means they aren't the same file.
/// FAT, the boot partition's filesystem, holds `KERNEL.ELF` and `kernel.elf` to be one file, so
/// capital letters don't count: otherwise a manifest could give one file two hashes.
pub(crate) fn before(a: &str, b: &str) -> bool {
    let small = |s: &'_ str| s.bytes().map(|b| b.to_ascii_lowercase()).collect::<Vec<u8>>();
    small(a) < small(b)
}

/// One part of a path, or a version: letters, digits, `.`, `_`, `-` and `+`, starting with a
/// letter or digit and not ending in a dot. So no part can be `..`, which would lead out of
/// the folder an update is written to, or `A.`, which FAT stores as `A`.
fn good_name(s: &str) -> bool {
    let good = |b: u8| b.is_ascii_alphanumeric() || b"._-+".contains(&b);
    s.len() <= 100
        && s.bytes().all(good)
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !s.ends_with('.')
}

/// A path in a system. Not one of the files that say who made it, which lie beside the others: a
/// manifest can't list itself, and none may be written over.
fn good_path(s: &str) -> bool {
    let ours = ["manifest", "manifest.sig", crate::NEW_KEYS[0], crate::NEW_KEYS[1]];
    s.len() <= 255 && s.split('/').all(good_name) && !ours.iter().any(|o| o.eq_ignore_ascii_case(s))
}

/// A day written `YYYY-MM-DD`. It is shown to people; nothing is decided by it.
fn good_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let digits = |r: core::ops::Range<usize>| {
        b[r].iter().try_fold(0u32, |n, d| d.is_ascii_digit().then(|| n * 10 + u32::from(d - b'0')))
    };
    let (Some(y), Some(m), Some(d)) = (digits(0..4), digits(5..7), digits(8..10)) else {
        return false;
    };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        4 | 6 | 9 | 11 => 30,
        2 => 28 + u32::from(leap),
        1..=12 => 31,
        _ => 0,
    };
    (1..=days).contains(&d)
}
