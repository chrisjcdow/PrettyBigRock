// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Installing an update (docs/design/0042-releases-people-can-trust.md, section 6).
//!
//! The machine has two **slots**, each with room for a whole system (`lib/slots`). An update is
//! written to the one not in use, and tried once at the next start. The power may go, or the disk
//! fail, at any moment of it, and the machine must still start. The order of the writes is what
//! makes that so, and [`install`] keeps to it:
//!
//! 1. nothing is written until the update's signatures, version and size are found good;
//! 2. the boot state says that nothing waits to be tried, **before** the slot is touched, so that a
//!    half-written system is never the one to start;
//! 3. the slot is emptied and written, then **read back** and checked against the signed manifest;
//! 4. only then does the boot state say "try it once".
//!
//! The update file belongs to whoever asked, who could change it while it is being read. So its
//! manifest and signatures are read once, into memory, and what decides whether the rest is right
//! is what was read back from the slot, not what was read from the file.
//!
//! This library does the deciding and the ordering, through two traits, [`Source`] and [`Disk`]; the
//! update service gives it the real ones, and the tests give it a disk whose power fails at every
//! write in turn.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use pbr_crypto::sha2::Sha512;
use pbr_release::{KeyList, MAX_SIGNATURES, MAX_TEXT, Manifest, NEW_KEYS};
use pbr_slots::{COPIES, SECTOR, Slot, State, Try};

/// How much is copied at a time: the most one `pbr.file` request carries.
const PIECE: usize = 65536;
/// The most files an update may hold: far more than a system has, and few enough to list.
const MAX_FILES: usize = 1024;
/// What files take on the disk is counted in blocks of this size, to be on the safe side.
const BLOCK: u64 = 4096;

/// Reading the update file, or the disk, failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failed;

/// The update file.
pub trait Source {
    /// Its size in bytes.
    fn size(&self) -> u64;
    /// Fills `buf` from `at`.
    fn read(&mut self, at: u64, buf: &mut [u8]) -> Result<(), Failed>;
}

/// The disk the machine starts from.
pub trait Disk {
    /// The boot state's two copies. One that can't be read is given as zeros.
    fn state(&mut self) -> Result<[[u8; SECTOR]; COPIES], Failed>;
    /// Writes one copy, and waits until it is on the disk.
    fn write_state(&mut self, copy: usize, sector: &[u8; SECTOR]) -> Result<(), Failed>;
    /// How many bytes the files of `slot` could take if it were emptied first.
    fn room(&mut self, slot: Slot) -> Result<u64, Failed>;
    /// Removes everything in `slot`.
    fn empty(&mut self, slot: Slot) -> Result<(), Failed>;
    /// Makes the file `path` in `slot`, and the folders it is in. What [`Disk::write`] is given next
    /// goes there.
    fn create(&mut self, slot: Slot, path: &str) -> Result<(), Failed>;
    /// Adds `data` to the end of the file being written.
    fn write(&mut self, data: &[u8]) -> Result<(), Failed>;
    /// Waits until the file being written is on the disk.
    fn finish(&mut self) -> Result<(), Failed>;
    /// The size of the file `path` in `slot`.
    fn size(&mut self, slot: Slot, path: &str) -> Result<u64, Failed>;
    /// Fills `buf` from `at` in the file `path` in `slot`.
    fn read(&mut self, slot: Slot, path: &str, at: u64, buf: &mut [u8]) -> Result<(), Failed>;
}

/// Why an update wasn't installed. Whatever it is, the system in use hasn't been touched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The file isn't an update, or is cut short.
    NotAnUpdate,
    /// Its signatures aren't right, or its manifest isn't.
    NotTrusted(pbr_release::Error),
    /// It has a flaw that the system in use doesn't have any more: its security number is lower.
    TooOld,
    /// It has no system for this computer's processor.
    WrongComputer,
    /// The system running is itself an update having its one try, or the machine fell back on it: it
    /// has to come to a good start before the other slot may be written.
    NotYet,
    /// The boot partition hasn't room for it.
    NoRoom,
    /// The update file couldn't be read.
    File,
    /// The boot disk couldn't be read or written.
    Disk,
    /// What was read back from the disk isn't what the manifest says.
    Damaged,
}

/// An update whose signatures have been checked, and where its files are.
#[derive(Debug)]
pub struct Update {
    /// What it holds.
    pub manifest: Manifest,
    /// The manifest and its signatures, as they were checked: these very bytes are written.
    text: Vec<u8>,
    signatures: Vec<u8>,
    /// The key list it brought and that list's signatures, if it did. They are written as they are:
    /// whoever needs the list checks it (`KeyList::check_system`), and a bad one adds nothing.
    keys: Option<(Vec<u8>, Vec<u8>)>,
    /// Where in the file each of the manifest's files starts, in the manifest's order.
    starts: Vec<u64>,
}

impl Update {
    /// Reads and checks an update file: an archive (`lib/archive`) with `manifest`, `manifest.sig`
    /// and the files the manifest lists, and perhaps a new key list. The archive's own checksum isn't looked at: it covers
    /// the whole file, which is too big to hold in memory, and the signatures say more.
    pub fn open(source: &mut impl Source, keys: &KeyList) -> Result<Update, Problem> {
        let index = index(source)?;
        let find = |name: &str| index.iter().find(|e| e.0 == name).map(|e| (e.1, e.2));
        let mut whole = |name: &str, most: usize| {
            let (start, size) = find(name).ok_or(Problem::NotAnUpdate)?;
            if size > most as u64 {
                return Err(Problem::NotAnUpdate);
            }
            let mut bytes = alloc::vec![0; size as usize];
            source.read(start, &mut bytes).map_err(|_| Problem::File)?;
            Ok(bytes)
        };
        let text = whole("manifest", MAX_TEXT)?;
        let signatures = whole("manifest.sig", MAX_SIGNATURES)?;
        let new = match NEW_KEYS.map(|name| find(name).is_some()) {
            [false, false] => None,
            _ => Some((whole(NEW_KEYS[0], MAX_TEXT)?, whole(NEW_KEYS[1], MAX_SIGNATURES)?)),
        };
        let manifest = keys
            .check_system(&text, &signatures, || new.as_ref().map(|(list, by)| (list, by)))
            .map_err(Problem::NotTrusted)?;
        let start = |f: &pbr_release::FileEntry| {
            find(&f.path).filter(|(_, size)| *size == f.size).map(|(start, _)| start)
        };
        let starts: Option<Vec<u64>> = manifest.files.iter().map(start).collect();
        let starts = starts.ok_or(Problem::NotAnUpdate)?;
        Ok(Update { starts, manifest, text, signatures, keys: new })
    }

    /// The files beside the manifest's own: what says who made it. The manifest is last, since the
    /// loader finds nothing in a slot without one.
    fn papers(&self) -> Vec<(&'static str, &[u8])> {
        let mut all = Vec::new();
        if let Some((list, by)) = &self.keys {
            all.extend([(NEW_KEYS[0], &list[..]), (NEW_KEYS[1], &by[..])]);
        }
        all.extend([("manifest.sig", &self.signatures[..]), ("manifest", &self.text[..])]);
        all
    }
}

/// The archive's list of files: name, start and size, each inside the file. Everything read here
/// comes from anybody at all: it is before the signatures are checked.
fn index(source: &mut impl Source) -> Result<Vec<(String, u64, u64)>, Problem> {
    use pbr_archive::{HEADER, MAGIC, VERSION};
    let size = source.size();
    let mut header = [0; HEADER];
    if size < HEADER as u64 {
        return Err(Problem::NotAnUpdate);
    }
    source.read(0, &mut header).map_err(|_| Problem::File)?;
    let count = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let table = count.saturating_mul(HEADER);
    if header[..8] != *MAGIC
        || header[8..10] != VERSION.0.to_le_bytes()
        || count > MAX_FILES
        || size - (HEADER as u64) < table as u64
    {
        return Err(Problem::NotAnUpdate);
    }
    let mut entries = alloc::vec![0; table];
    source.read(HEADER as u64, &mut entries).map_err(|_| Problem::File)?;
    let entry = |e: &[u8]| {
        let name = e[..48].split(|b| *b == 0).next()?;
        let number = |at: usize| e[at..].first_chunk().map(|b| u64::from_le_bytes(*b));
        let (start, length) = (number(48)?, number(56)?);
        (start.checked_add(length)? <= size).then_some(())?;
        Some((String::from(core::str::from_utf8(name).ok()?), start, length))
    };
    entries.chunks_exact(HEADER).map(entry).collect::<Option<_>>().ok_or(Problem::NotAnUpdate)
}

/// The boot state. If neither copy is whole, the slot running is taken to be the one in use, and
/// that is written down, as everything else rests on it.
fn state(disk: &mut impl Disk, running: Slot) -> Result<State, Problem> {
    let copies = disk.state().map_err(|_| Problem::Disk)?;
    if let Some(s) = State::read(&copies) {
        return Ok(s);
    }
    let new = State::new();
    let new = new.good(running).unwrap_or(new);
    write_state(disk, &new)?;
    Ok(new)
}

/// Writes the boot state and reads it back.
fn write_state(disk: &mut impl Disk, state: &State) -> Result<(), Problem> {
    let (copy, sector) = state.to_write();
    disk.write_state(copy, &sector).map_err(|_| Problem::Disk)?;
    let back = disk.state().map_err(|_| Problem::Disk)?;
    if back[copy] == sector { Ok(()) } else { Err(Problem::Damaged) }
}

/// Reads the manifest of the system in `slot`, if its signatures are right.
pub fn installed(disk: &mut impl Disk, slot: Slot, keys: &KeyList) -> Option<Manifest> {
    let mut whole = |path: &str, most: usize| {
        let size = disk.size(slot, path).ok().filter(|s| *s <= most as u64)?;
        let mut bytes = alloc::vec![0; size as usize];
        disk.read(slot, path, 0, &mut bytes).ok()?;
        Some(bytes)
    };
    let text = whole("manifest", MAX_TEXT)?;
    let signatures = whole("manifest.sig", MAX_SIGNATURES)?;
    let brought = || Some((whole(NEW_KEYS[0], MAX_TEXT)?, whole(NEW_KEYS[1], MAX_SIGNATURES)?));
    keys.check_system(&text, &signatures, brought).ok()
}

/// Writes `update` to the slot not in use, to be tried at the next start. `running` is the slot of the
/// system now running, `security` its security number, and `arch` the processor's folder.
pub fn install(
    update: &Update,
    source: &mut impl Source,
    disk: &mut impl Disk,
    running: Slot,
    security: u32,
    arch: &str,
) -> Result<(), Problem> {
    let m = &update.manifest;
    // 1. Everything that can be known without writing.
    if m.security < security {
        return Err(Problem::TooOld);
    }
    if ["kernel.elf", "startup.arc"].iter().any(|f| m.file(&format!("{arch}/{f}")).is_none()) {
        return Err(Problem::WrongComputer);
    }
    let blocks = |size: u64| size.div_ceil(BLOCK).saturating_mul(BLOCK);
    let ours = update.papers();
    let sizes = m.files.iter().map(|f| f.size).chain(ours.iter().map(|(_, b)| b.len() as u64));
    let need = sizes.map(blocks).fold(0, u64::saturating_add);
    let mut now = state(disk, running)?;
    let slot = now.target(running).ok_or(Problem::NotYet)?;
    if disk.room(slot).map_err(|_| Problem::Disk)? < need {
        return Err(Problem::NoRoom);
    }
    // 2. Nothing waits to be tried any more.
    if let Some(cleared) = now.clear() {
        write_state(disk, &cleared)?;
        now = cleared;
    }
    // 3. The slot. Its manifest comes last: until then the loader finds nothing there to start.
    disk.empty(slot).map_err(|_| Problem::Disk)?;
    let mut piece = alloc::vec![0; PIECE];
    for (f, start) in m.files.iter().zip(&update.starts) {
        disk.create(slot, &f.path).map_err(|_| Problem::Disk)?;
        let mut at = 0;
        while at < f.size {
            let n = (f.size - at).min(PIECE as u64) as usize;
            source.read(start + at, &mut piece[..n]).map_err(|_| Problem::File)?;
            disk.write(&piece[..n]).map_err(|_| Problem::Disk)?;
            at += n as u64;
        }
        disk.finish().map_err(|_| Problem::Disk)?;
    }
    for &(path, bytes) in &ours {
        disk.create(slot, path).map_err(|_| Problem::Disk)?;
        for part in bytes.chunks(PIECE) {
            disk.write(part).map_err(|_| Problem::Disk)?;
        }
        disk.finish().map_err(|_| Problem::Disk)?;
    }
    // ... and read back.
    let own = ours.iter().map(|(path, bytes)| (*path, bytes.len() as u64, Sha512::digest(bytes)));
    let files = m.files.iter().map(|f| (f.path.as_str(), f.size, f.sha512));
    for (path, size, sha512) in files.chain(own) {
        if disk.size(slot, path).map_err(|_| Problem::Disk)? != size {
            return Err(Problem::Damaged);
        }
        let mut hash = Sha512::default();
        let mut at = 0;
        while at < size {
            let n = (size - at).min(PIECE as u64) as usize;
            disk.read(slot, path, at, &mut piece[..n]).map_err(|_| Problem::Disk)?;
            hash.update(&piece[..n]);
            at += n as u64;
        }
        if hash.finish() != sha512 {
            return Err(Problem::Damaged);
        }
    }
    // 4. It may be tried.
    write_state(disk, &now.installed())
}

/// What the boot disk holds.
#[derive(Debug)]
pub struct Status {
    /// The system running, if its manifest can be read and is signed.
    pub running: Option<Manifest>,
    /// Whether the slot running is the one in use: a start of it has been good.
    pub good: bool,
    /// The update to be tried at the next start, if there is one and its manifest is right.
    pub waiting: Option<Manifest>,
}

/// Reads what the boot disk holds. It writes nothing.
pub fn status(disk: &mut impl Disk, running: Slot, keys: &KeyList) -> Result<Status, Problem> {
    let state = State::read(&disk.state().map_err(|_| Problem::Disk)?);
    let waits = state.filter(|s| s.update == Try::Waiting).map(|s| s.in_use.other());
    Ok(Status {
        running: installed(disk, running, keys),
        good: state.is_some_and(|s| s.in_use == running),
        waiting: waits.and_then(|slot| installed(disk, slot, keys)),
    })
}

/// The system running from `running` has come to a good start: from now on it is the one in use.
/// Answers whether that was news.
pub fn good(disk: &mut impl Disk, running: Slot) -> Result<bool, Problem> {
    match state(disk, running)?.good(running) {
        Some(next) => write_state(disk, &next).map(|()| true),
        None => Ok(false),
    }
}

mod loaders;
pub use loaders::{Loaders, replace_loaders};

#[cfg(test)]
mod tests;
