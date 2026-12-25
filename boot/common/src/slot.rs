// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Checking a system before it is started: **verified boot** (note 0042, decision 5).
//!
//! A slot's manifest lists its files with their hashes, and two signatures say who made the
//! manifest. The public keys they are checked with are built into the loader. So nothing runs
//! that wasn't signed: if a file was changed, by a failing disk or by someone, its hash is
//! wrong; if the manifest was changed to match, its signatures are.
//!
//! Each file is read into memory once, checked there, and used from there: reading it again
//! afterwards would let a disk that lies give something else the second time.

use alloc::format;
use alloc::string::{String, ToString};
use pbr_release::{KeyList, MAX_SIGNATURES, MAX_TEXT, Manifest};

/// The keys that are trusted: the public test keys, in everything built from the repository.
static KEYS: &[u8] = include_bytes!("../../../keys/test/keys.txt");

/// A system read from a slot, every file of it checked. (`'static`: the memory is never given back
/// while the loader runs.)
#[derive(Debug)]
pub struct System {
    /// Its version.
    pub version: String,
    /// The kernel.
    pub kernel: &'static [u8],
    /// The start-up archive (note 0009): the kernel says so if there is none.
    pub startup: Option<&'static [u8]>,
    /// The processor's microcode update, if the system has one for it.
    pub microcode: Option<&'static [u8]>,
}

/// Loads the system in slot `name` for processor `arch`, or says what is wrong with it. `read` reads
/// a whole file of the boot partition, by its path with `/` between folders, if it is no larger
/// than the size given. `microcode` names this processor's microcode file, if there might be one
/// (note 0027, section 1e).
pub fn load(
    mut read: impl FnMut(&str, usize) -> Option<&'static [u8]>,
    name: &str,
    arch: &str,
    microcode: Option<&str>,
) -> Result<System, String> {
    let mut read = |path: &str, most: usize| {
        read(&format!("PBR/{name}/{path}"), most).ok_or_else(|| format!("{path} can't be read"))
    };
    let text = read("manifest", MAX_TEXT)?;
    let signatures = read("manifest.sig", MAX_SIGNATURES)?;
    let keys = KeyList::parse(KEYS).map_err(|e| format!("this loader's own keys: {e}"))?;
    let manifest: Manifest =
        keys.check_manifest(text, signatures).map_err(|e| format!("its manifest: {e}"))?;

    // A file the manifest lists has to be there, and right; one it doesn't list isn't used.
    let mut file = |path: String| -> Result<Option<&'static [u8]>, String> {
        let Some(entry) = manifest.file(&path) else { return Ok(None) };
        let bytes = read(&path, usize::try_from(entry.size).unwrap_or(usize::MAX))?;
        manifest.check_file(&path, bytes).map_err(|e| format!("{path}: {e}"))?;
        Ok(Some(bytes))
    };
    let kernel = file(format!("{arch}/kernel.elf"))?;
    Ok(System {
        kernel: kernel.ok_or("it has no kernel for this processor".to_string())?,
        startup: file(format!("{arch}/startup.arc"))?,
        microcode: match microcode {
            Some(name) => file(format!("{arch}/ucode/{name}"))?,
            None => None,
        },
        version: manifest.version,
    })
}
