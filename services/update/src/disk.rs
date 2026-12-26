// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What `lib/update` works through, made real: the update file somebody chose ([`File`]), and the
//! disk the machine starts from ([`BootDisk`]).
//!
//! The systems are files on the EFI system partition, a FAT32 volume. Only its filesystem server
//! writes to that, since two programs writing one FAT would ruin it, so this service goes through
//! the server like anybody else, but with a folder that may be written, which nobody else has. The
//! boot state is not a file: both loaders have to find it with next to no code, so it is in two
//! sectors of a partition of its own, reached as a small disk (`pbr.storage.boot`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use granite::interface::CallError;
use pbr_interfaces::pbr_block as block;
use pbr_interfaces::pbr_file::{self as file, FileError, FileRights, NodeKind};
use pbr_slots::{COPIES, SECTOR, Slot};
use pbr_update::{Disk, Failed, Source};

const READ: FileRights = FileRights::READ;
const READ_WRITE: FileRights = FileRights(FileRights::READ.0 | FileRights::WRITE.0);
/// Which sectors of the state's little disk the two copies are in: the start of each of its two
/// 4 KiB halves (note 0042, Changes), where the loaders look.
const COPY_AT: [u64; COPIES] = [0, 8];
/// The most one `pbr.file` or `pbr.block` request carries.
const PIECE: u32 = 65536;
/// How deep folders are followed when a slot is measured or emptied. A slot has two levels.
const DEPTH: u32 = 8;

/// How long to wait for one answer. A slow stick may take many seconds to save.
pub const CALL_MS: u64 = 120_000;

/// Logs what failed, for the person reading the log: the one who asked is told only that the
/// disk failed.
fn failed<E: core::fmt::Debug>(what: &str) -> impl FnOnce(CallError<E>) -> Failed {
    move |e| {
        granite::warn!("update: {what}: {e:?}");
        Failed
    }
}

/// Fills `buf` from `at` in `f`. A file that ends before that has failed.
fn fill(f: &file::Client, mut at: u64, buf: &mut [u8], what: &str) -> Result<(), Failed> {
    let mut done = 0;
    while done < buf.len() {
        let max = (buf.len() - done).min(PIECE as usize) as u32;
        let got = f.read(at, max).map_err(failed(what))?;
        if got.is_empty() || got.len() > max as usize {
            granite::warn!("update: {what}: it ends too soon.");
            return Err(Failed);
        }
        buf[done..done + got.len()].copy_from_slice(&got);
        done += got.len();
        at += got.len() as u64;
    }
    Ok(())
}

/// The update file.
pub struct File {
    file: file::Client,
    size: u64,
}

impl File {
    /// `None` if it can't be asked how big it is, or is a folder.
    pub fn new(mut file: file::Client) -> Option<File> {
        // It may be anybody's: one that never answers mustn't hold this service for long.
        file.set_timeout_ms(30_000);
        let info = file.info().ok()?;
        (info.kind == NodeKind::File).then_some(File { file, size: info.size })
    }
}

impl Source for File {
    fn size(&self) -> u64 {
        self.size
    }

    fn read(&mut self, at: u64, buf: &mut [u8]) -> Result<(), Failed> {
        fill(&self.file, at, buf, "reading the update file")
    }
}

/// The disk the machine starts from.
pub struct BootDisk {
    /// The EFI system partition's root folder.
    system: file::Client,
    /// The boot state's sectors.
    state: block::Client,
    /// The file being written, and how much of it has been.
    writing: Option<(file::Client, u64)>,
    /// The file last read, kept open for the next piece.
    reading: Option<(String, file::Client)>,
}

impl BootDisk {
    /// From what `pbr.storage.boot` gives.
    pub fn new(mut system: file::Client, mut state: block::Client) -> BootDisk {
        system.set_timeout_ms(CALL_MS);
        state.set_timeout_ms(CALL_MS);
        BootDisk { system, state, writing: None, reading: None }
    }

    fn open(&self, path: &str, rights: FileRights) -> Result<file::Client, CallError<FileError>> {
        self.system.open(path, rights).map(|o| {
            let mut c = o.node;
            c.set_timeout_ms(CALL_MS);
            c
        })
    }

    /// The folder at `path`, or `None` if it isn't there.
    fn folder(&self, path: &str) -> Result<Option<file::Client>, Failed> {
        match self.open(path, READ_WRITE) {
            Ok(c) => Ok(Some(c)),
            Err(CallError::Service(FileError::NotFound)) => Ok(None),
            Err(e) => Err(failed(path)(e)),
        }
    }

    /// Makes the folder at `path`, unless it is there.
    fn make_folder(&self, path: &str) -> Result<(), Failed> {
        match self.system.create(path, NodeKind::Folder, READ) {
            Ok(_) | Err(CallError::Service(FileError::AlreadyExists)) => Ok(()),
            Err(e) => Err(failed(path)(e)),
        }
    }

    /// The file `path` in `slot`, opened for reading.
    fn reader(&mut self, slot: Slot, path: &str) -> Result<&file::Client, Failed> {
        let whole = format!("{}/{path}", place(slot));
        if self.reading.as_ref().is_none_or(|(p, _)| *p != whole) {
            let f = self.open(&whole, READ).map_err(failed(&whole))?;
            self.reading = Some((whole, f));
        }
        self.reading.as_ref().map(|(_, f)| f).ok_or(Failed)
    }
}

/// The folder of `slot`.
fn place(slot: Slot) -> String {
    format!("PBR/{}", slot.name())
}

/// Everything in `folder`.
fn entries(folder: &file::Client) -> Result<Vec<file::Entry>, Failed> {
    let mut all = Vec::new();
    let mut cursor = 0;
    loop {
        let r = folder.list(cursor, 56).map_err(failed("listing a folder"))?;
        all.extend(r.entries);
        // (No slot has thousands of files: a filesystem that says so is damaged.)
        if all.len() > 10_000 {
            return Err(Failed);
        }
        if r.next == 0 {
            return Ok(all);
        }
        cursor = r.next;
    }
}

/// The sizes of the files in `folder` and below it, added up.
fn size_of(folder: &file::Client, depth: u32) -> Result<u64, Failed> {
    let mut sum = 0u64;
    for e in entries(folder)? {
        sum = sum.saturating_add(if e.kind == NodeKind::File {
            e.size
        } else if depth == 0 {
            return Err(Failed);
        } else {
            let inner = folder.open(&e.name, READ).map_err(failed("opening a folder"))?;
            size_of(&inner.node, depth - 1)?
        });
    }
    Ok(sum)
}

/// Removes everything in `folder`.
fn clear(folder: &file::Client, depth: u32) -> Result<(), Failed> {
    for e in entries(folder)? {
        if e.kind != NodeKind::File {
            if depth == 0 {
                return Err(Failed);
            }
            let inner = folder.open(&e.name, READ_WRITE).map_err(failed("opening a folder"))?;
            clear(&inner.node, depth - 1)?;
        }
        folder.remove(&e.name).map_err(failed("removing the system before"))?;
    }
    Ok(())
}

impl Disk for BootDisk {
    fn state(&mut self) -> Result<[[u8; SECTOR]; COPIES], Failed> {
        Ok(COPY_AT.map(|at| match self.state.read(at, 1) {
            Ok(d) => <[u8; SECTOR]>::try_from(&d[..]).unwrap_or([0; SECTOR]),
            Err(e) => {
                granite::warn!("update: reading the boot state: {e:?}");
                [0; SECTOR]
            }
        }))
    }

    fn write_state(&mut self, copy: usize, sector: &[u8; SECTOR]) -> Result<(), Failed> {
        let at = *COPY_AT.get(copy).ok_or(Failed)?;
        self.state.write(at, sector).map_err(failed("writing the boot state"))?;
        self.state.flush().map_err(failed("saving the boot state"))
    }

    fn room(&mut self, slot: Slot) -> Result<u64, Failed> {
        let free = self.system.space().map_err(failed("asking for the free space"))?.free;
        let there = match self.folder(&place(slot))? {
            Some(f) => size_of(&f, DEPTH)?,
            None => 0,
        };
        Ok(free.saturating_add(there))
    }

    fn empty(&mut self, slot: Slot) -> Result<(), Failed> {
        self.reading = None;
        self.make_folder("PBR")?;
        match self.folder(&place(slot))? {
            Some(f) => clear(&f, DEPTH),
            None => self.make_folder(&place(slot)),
        }
    }

    fn create(&mut self, slot: Slot, path: &str) -> Result<(), Failed> {
        // Each folder on the way: "x86_64", then "x86_64/ucode".
        for (i, _) in path.match_indices('/') {
            self.make_folder(&format!("{}/{}", place(slot), &path[..i]))?;
        }
        let whole = format!("{}/{path}", place(slot));
        let made = self
            .system
            .create(&whole, NodeKind::File, READ_WRITE)
            .map_err(failed("making a file"))?;
        let mut f = made.node;
        f.set_timeout_ms(CALL_MS);
        self.writing = Some((f, 0));
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> Result<(), Failed> {
        let (f, at) = self.writing.as_mut().ok_or(Failed)?;
        for piece in data.chunks(PIECE as usize) {
            let n = f.write(*at, piece).map_err(failed("writing the update"))?;
            if n as usize != piece.len() {
                return Err(Failed);
            }
            *at += u64::from(n);
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), Failed> {
        let (f, _) = self.writing.take().ok_or(Failed)?;
        f.sync().map_err(failed("saving the update"))
    }

    fn size(&mut self, slot: Slot, path: &str) -> Result<u64, Failed> {
        let info = self.reader(slot, path)?.info().map_err(failed("asking a file's size"))?;
        if info.kind == NodeKind::File { Ok(info.size) } else { Err(Failed) }
    }

    fn read(&mut self, slot: Slot, path: &str, at: u64, buf: &mut [u8]) -> Result<(), Failed> {
        fill(self.reader(slot, path)?, at, buf, "reading the update back")
    }
}
