// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Replacing the loaders (docs/design/0042-releases-people-can-trust.md, Changes).
//!
//! Both slots are started by the same loaders, so a loader has nothing to fall back on. Three rules
//! make replacing one as safe as it can be:
//!
//! 1. only the system **in use** brings its loaders: one that has come to a good start. An update
//!    that fails never touches them;
//! 2. only a loader that **differs** from the one in place is written, so most updates write none, and
//!    a replacement that was cut short is found and done at the next good start;
//! 3. the switch is **one sector**: whenever the power goes, the whole old loader is there or the
//!    whole new one. For UEFI the filesystem does that ([`Loaders::replace_uefi`]); for a BIOS the
//!    new one is written beside the old and read back first (`pbr_slots::bios`).

use crate::{Disk, Failed, Problem};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use pbr_release::{KeyList, Manifest};
use pbr_slots::bios::{InUse, MAX_SECTORS};
use pbr_slots::{SECTOR, Slot, State};

/// The largest loader read into memory, in bytes.
const MAX_LOADER: u64 = 2 << 20;
/// The UEFI loaders' names, on the EFI system partition's `EFI/BOOT` and in a slot's `loader`.
const UEFI: [&str; 2] = ["BOOTX64.EFI", "BOOTAA64.EFI"];

/// The loaders on the boot disk.
pub trait Loaders {
    /// The UEFI loader `name` as it is now. `None` if there is none.
    fn uefi(&mut self, name: &str) -> Result<Option<Vec<u8>>, Failed>;
    /// Replaces it, in one step through a power cut, and waits until that is on the disk.
    fn replace_uefi(&mut self, name: &str, data: &[u8]) -> Result<(), Failed>;
    /// The BIOS loader's second stage in use. `None` if this disk has no BIOS loader, or one that
    /// isn't in either of the places.
    fn bios_in_use(&mut self) -> Result<Option<InUse>, Failed>;
    /// The second stage in a place.
    fn read_bios(&mut self, at: InUse) -> Result<Vec<u8>, Failed>;
    /// Writes one, whole sectors, to the place not in use, and waits until it is on the disk.
    fn write_bios(&mut self, place: u32, data: &[u8]) -> Result<(), Failed>;
    /// Makes it the one in use, in one write, and waits until that is on the disk.
    fn use_bios(&mut self, new: InUse) -> Result<(), Failed>;
}

/// Puts the loaders of the system in `running` in place, where they differ from what is there.
/// Answers what was replaced. `NotYet` if that system hasn't come to a good start. If one can't
/// be replaced the others still are, and the first problem is answered.
pub fn replace_loaders<D: Disk + Loaders>(
    disk: &mut D,
    running: Slot,
    keys: &KeyList,
) -> Result<Vec<String>, Problem> {
    let state = State::read(&disk.state().map_err(|_| Problem::Disk)?);
    if state.is_none_or(|s| s.in_use != running) {
        return Err(Problem::NotYet);
    }
    let manifest = crate::installed(disk, running, keys).ok_or(Problem::Disk)?;
    let mut done = Vec::new();
    let mut problem = None;
    let mut note = |name: &str, r: Result<bool, Problem>| match r {
        Ok(true) => done.push(name.to_string()),
        Ok(false) => {}
        Err(p) => problem = problem.or(Some(p)),
    };
    for name in UEFI {
        note(name, uefi(disk, running, &manifest, name));
    }
    note("the BIOS loader", bios(disk, running, &manifest));
    problem.map_or(Ok(done), Err)
}

/// The loader `path` of the system in `slot`, checked against its manifest. `None` if it brings none
/// (a system from before loaders were in updates).
fn brought<D: Disk>(
    disk: &mut D,
    slot: Slot,
    manifest: &Manifest,
    path: &str,
) -> Result<Option<Vec<u8>>, Problem> {
    let Some(entry) = manifest.file(path) else { return Ok(None) };
    if entry.size > MAX_LOADER {
        return Err(Problem::NoRoom);
    }
    let mut data = alloc::vec![0; entry.size as usize];
    disk.read(slot, path, 0, &mut data).map_err(|_| Problem::Disk)?;
    // Checked here, in memory, and used from here.
    manifest.check_file(path, &data).map_err(|_| Problem::Damaged)?;
    Ok(Some(data))
}

fn uefi<D: Disk + Loaders>(
    disk: &mut D,
    slot: Slot,
    manifest: &Manifest,
    name: &str,
) -> Result<bool, Problem> {
    let Some(new) = brought(disk, slot, manifest, &format!("loader/{name}"))? else {
        return Ok(false);
    };
    // One that isn't there was taken away by somebody, who may have had a reason.
    let Some(old) = disk.uefi(name).map_err(|_| Problem::Disk)? else { return Ok(false) };
    if old == new {
        return Ok(false);
    }
    disk.replace_uefi(name, &new).map_err(|_| Problem::Disk)?;
    match disk.uefi(name) {
        Ok(Some(now)) if now == new => Ok(true),
        Ok(_) => Err(Problem::Damaged),
        Err(_) => Err(Problem::Disk),
    }
}

fn bios<D: Disk + Loaders>(disk: &mut D, slot: Slot, manifest: &Manifest) -> Result<bool, Problem> {
    let Some(new) = brought(disk, slot, manifest, "loader/bios.bin")? else { return Ok(false) };
    let sectors = (new.len() / SECTOR) as u32;
    if !new.len().is_multiple_of(SECTOR) || !(1..=MAX_SECTORS).contains(&sectors) {
        return Err(Problem::NoRoom);
    }
    let Some(now) = disk.bios_in_use().map_err(|_| Problem::Disk)? else { return Ok(false) };
    if now.sectors == sectors && disk.read_bios(now).map_err(|_| Problem::Disk)? == new {
        return Ok(false);
    }
    let next = InUse { place: 1 - now.place, sectors };
    disk.write_bios(next.place, &new).map_err(|_| Problem::Disk)?;
    if disk.read_bios(next).map_err(|_| Problem::Disk)? != new {
        return Err(Problem::Damaged);
    }
    disk.use_bios(next).map_err(|_| Problem::Disk)?;
    Ok(true)
}
