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

use crate::choose::Choice;
use alloc::format;
use alloc::string::{String, ToString};
use pbr_release::{KeyList, MAX_SIGNATURES, MAX_TEXT, Manifest};
use pbr_slots::Slot;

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
    let keys =
        KeyList::parse(pbr_release::TRUSTED).map_err(|e| format!("this loader's own keys: {e}"))?;
    // An update may bring the key list that names the keys it is signed with, itself signed by the
    // root keys this loader knows.
    let mut brought = || {
        let [list, by] = pbr_release::NEW_KEYS;
        Some((read(list, MAX_TEXT).ok()?, read(by, MAX_SIGNATURES).ok()?))
    };
    let manifest: Manifest = keys
        .check_system(text, signatures, &mut brought)
        .map_err(|e| format!("its manifest: {e}"))?;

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

/// Loads the system `choice` says, or the one to fall back on. `say` tells the person what
/// happens. `None`: nothing may be started.
pub fn start(
    choice: &Choice,
    mut read: impl FnMut(&str, usize) -> Option<&'static [u8]>,
    arch: &str,
    microcode: Option<&str>,
    mut say: impl FnMut(&str),
) -> Option<(System, Started)> {
    let mut failed = choice.failed;
    if failed {
        let other = choice.first.other().name();
        say(&format!("The update in slot {other} didn't come to a good start."));
    }
    for (slot, trying) in [(Some(choice.first), choice.trying), (choice.second, false)] {
        let Some(slot) = slot else { continue };
        let name = slot.name();
        match load(&mut read, name, arch, microcode) {
            Ok(system) => {
                let what = if trying {
                    "an update, signed and whole; trying it once"
                } else {
                    "signed and whole"
                };
                say(&format!("Slot {name}: PrettyBigRock {}, {what}.", system.version));
                return Some((system, Started { slot, trying, failed }));
            }
            Err(why) => {
                say(&format!("Slot {name} can't be started: {why}."));
                failed |= trying;
            }
        }
    }
    None
}

/// Which slot was started, and what became of the last update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Started {
    /// The slot.
    pub slot: Slot,
    /// It is an update, having its one try.
    pub trying: bool,
    /// The last update couldn't be started, or never came to a good start.
    pub failed: bool,
}

impl Started {
    /// As the kernel is told (`BootInfo::system`).
    pub fn word(&self) -> u32 {
        let slot = match self.slot {
            Slot::A => pbr_bootinfo::SYSTEM_SLOT_A,
            Slot::B => pbr_bootinfo::SYSTEM_SLOT_B,
        };
        let flag = |on: bool, bit| if on { bit } else { 0 };
        slot | flag(self.trying, pbr_bootinfo::SYSTEM_TRYING)
            | flag(self.failed, pbr_bootinfo::SYSTEM_UPDATE_FAILED)
    }
}
