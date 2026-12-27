// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Keeping the log on the system volume (docs/design/0032-the-log-kept-on-disk.md, section 5).
//!
//! The kernel keeps the newest records of everything printed in memory; this reads them, with a
//! copy of the kernel log that has the `READ` right (only this service is given one), and adds
//! them to this start's file, `System/logs/start-NNNN.jsonl`, in JSON Lines (one JSON object a
//! line, section 6). The kernel signals when records are added (note 0034); they are gathered
//! for a second and then written, and once more just before the computer is turned off or
//! restarted. Nothing logged, nothing written, and no waking up.
//!
//! On a stick, everything is also copied to the FAT32 partition `PBR LOGS`, which Windows shows
//! as a drive (note 0031, Changes): Windows can't read RockFS. That copy is a convenience; if
//! writing it fails it is dropped, and the system volume's copy carries on. Keeping the log must
//! never be what breaks a start, so a failure is logged once and keeping stops.
//!
//! **When the storage service, or the volume's server, is started again**, that isn't a failure:
//! the file is let go of at once ([`Keeper::let_go`]) and carried on once the volume is back
//! ([`Keeper::resume`]), after the last whole record that reached the disk. Nothing is lost
//! meanwhile, since the kernel holds the newest records.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use granite::handle::Handle;
use granite::interface::CallError;
use granite::time;
use pbr_interfaces::pbr_file::{self as file, FileError, FileRights, NodeKind};

/// Where the logs are, on the system volume.
const FOLDER: &str = "System/logs";
/// How many starts' files are kept.
const KEEP: u32 = 10;
/// The most a start's file holds.
const MAX_FILE: u64 = 4 << 20;
/// The most one `write` takes (`pbr.file`'s `bytes<65536>`).
const MAX_WRITE: usize = 65536;
/// How long new records are gathered after the kernel says some were added, before they are
/// written: one write for a burst of lines spares a USB stick (note 0032).
pub const GATHER_MS: u64 = 1000;
const READ_WRITE: FileRights = FileRights(FileRights::READ.0 | FileRights::WRITE.0);

/// This start's log file, being written.
pub struct Keeper {
    /// The kernel log, with `READ`.
    log: Handle,
    /// The next record to read.
    next: u64,
    /// The file; `None` while the volume's server is being started again, and once keeping has
    /// stopped. It isn't held longer than it is of use: a file of a service that has ended keeps
    /// that service's whole budget from being given back (note 0006, section 9).
    file: Option<file::Client>,
    /// Where the next line goes in the file.
    at: u64,
    /// The wall-clock time the start began (0 if unknown).
    wall: u64,
    /// Set once keeping has stopped: the file is full, a write failed, or the disk went.
    stopped: bool,
    /// This start's number.
    number: u32,
    /// The copy on `PBR LOGS`, once found: its file, and where its next line goes.
    mirror: Option<(file::Client, u64)>,
}

/// The file for start `n`.
fn name(n: u32) -> String {
    format!("{FOLDER}/start-{n:04}.jsonl")
}

fn fail(what: &str) -> impl Fn(CallError<FileError>) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// Empties `file` and writes the first line of start `number`'s log. Answers how long it is.
fn begin(file: &file::Client, number: u32, wall: u64) -> Result<u64, String> {
    file.set_size(0).map_err(fail("emptying it"))?;
    let mut header = String::new();
    let _ = pbr_logring::json_header(&mut header, number, pbr_manifest::VERSION, wall);
    header.push('\n');
    file.write(0, header.as_bytes()).map_err(fail("writing its first line"))?;
    Ok(header.len() as u64)
}

impl Keeper {
    /// Starts this start's file on the volume at `root`, numbered from `System/logs/next.txt`,
    /// and removes the files of all but the newest [`KEEP`] starts. `None` (and a line saying
    /// why) if that can't be done.
    pub fn start(log: Handle, root: &file::Client) -> Option<Keeper> {
        match Keeper::open(log, root) {
            Ok(k) => Some(k),
            Err(e) => {
                granite::warn!("users: the log can't be kept on the system volume ({e}).");
                None
            }
        }
    }

    fn open(log: Handle, root: &file::Client) -> Result<Keeper, String> {
        match root.create(FOLDER, NodeKind::Folder, READ_WRITE) {
            Ok(_) | Err(CallError::Service(FileError::AlreadyExists)) => {}
            Err(e) => return Err(format!("making {FOLDER}: {e}")),
        }
        let next_path = format!("{FOLDER}/next.txt");
        let number = crate::read_file(root, &next_path, 64)
            .ok()
            .and_then(|b| core::str::from_utf8(&b).ok().and_then(|s| s.trim().parse::<u32>().ok()))
            .unwrap_or(1)
            .max(1);
        crate::write_file(root, &next_path, format!("{}\n", number + 1).as_bytes(), true)?;
        // The oldest starts' files go. (One that isn't there is fine.)
        for old in number.saturating_sub(KEEP + 20)..=number.saturating_sub(KEEP) {
            if old > 0 {
                let _ = root.remove(&name(old));
            }
        }
        let path = name(number);
        let made = match root.create(&path, NodeKind::File, READ_WRITE) {
            Ok(r) => r.node,
            Err(CallError::Service(FileError::AlreadyExists)) => {
                crate::open(root, &path, READ_WRITE).map_err(fail("opening it"))?
            }
            Err(e) => return Err(format!("making {path}: {e}")),
        };
        let mut file = made;
        file.set_timeout_ms(10_000);
        let wall = granite::sys::wall_clock_start();
        let at = begin(&file, number, wall)?;
        granite::info!("users: keeping this start's log in {path}.");
        Ok(Keeper {
            log,
            next: 0,
            file: Some(file),
            at,
            wall,
            stopped: false,
            number,
            mirror: None,
        })
    }

    /// Asks the kernel to signal `bits` on `note` when records are added (note 0034).
    pub fn watch(&mut self, note: &granite::notification::Notification, bits: u64) {
        if let Err(e) = granite::sys::log_watch(self.log.raw(), note.0.raw(), bits) {
            self.stop(&format!("the kernel won't say when records are added: {e}"));
        }
    }

    /// Writes every record that is new since the last time.
    pub fn save(&mut self) {
        if self.stopped || self.file.is_none() {
            return;
        }
        // (`append` lets go of the file if its server has gone: then it is waited for.)
        if let Err(e) = self.save_new()
            && self.file.is_some()
        {
            self.stop(&e);
        }
    }

    /// Lets go of the files, because what serves them has gone. Nothing is written until
    /// [`resume`](Self::resume).
    pub fn let_go(&mut self) {
        self.file = None;
        self.mirror = None;
    }

    /// The system volume is back, at `root`: this start's file is carried on.
    pub fn resume(&mut self, root: &file::Client) {
        self.let_go();
        if self.stopped {
            return;
        }
        match self.reopen(root) {
            Ok(()) => {
                granite::info!("users: keeping this start's log again, from record {}.", self.next);
                self.save();
            }
            Err(e) => self.stop(&e),
        }
    }

    /// Opens this start's file again and finds where to go on: a crash can lose what was written
    /// last, or cut a line off, so the file itself says which record it ends with.
    fn reopen(&mut self, root: &file::Client) -> Result<(), String> {
        let mut file =
            crate::open(root, &name(self.number), READ_WRITE).map_err(fail("opening it"))?;
        file.set_timeout_ms(10_000);
        let size = file.info().map_err(fail("asking its size"))?.size;
        let from = size.saturating_sub(MAX_WRITE as u64);
        let tail = file.read(from, MAX_WRITE as u32).map_err(fail("reading its end"))?;
        match pbr_logring::last_record(&tail) {
            Some((keep, seq)) => {
                self.at = from + keep as u64;
                self.next = seq + 1;
                file.set_size(self.at).map_err(fail("cutting off its last line"))?;
            }
            // Nothing of it was saved: from the beginning, as far as the kernel still has it.
            None => {
                self.at = begin(&file, self.number, self.wall)?;
                self.next = 0;
            }
        }
        self.file = Some(file);
        Ok(())
    }

    fn save_new(&mut self) -> Result<(), String> {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let from = self.next;
            let (next, lost) = granite::sys::log_read(self.log.raw(), from, &mut buf)
                .map_err(|e| format!("reading the log: {e}"))?;
            // Whole records were copied: as many as the sequence numbers moved on, less those
            // lost (the rest of the buffer is left over, not records).
            let count = next.saturating_sub(from.saturating_add(lost)) as usize;
            if count == 0 && lost == 0 {
                return Ok(());
            }
            let mut text = String::new();
            if lost > 0 {
                let _ = pbr_logring::json_lost(&mut text, lost);
                text.push('\n');
            }
            for r in pbr_logring::records(&buf).take(count) {
                let _ = pbr_logring::json_record(&mut text, &r, self.wall);
                text.push('\n');
            }
            self.next = next;
            if self.at + text.len() as u64 > MAX_FILE {
                self.full()?;
                return Ok(());
            }
            self.append(text.as_bytes())?;
            if count == 0 {
                return Ok(());
            }
        }
    }

    /// Adds `data` at the end of the file, in pieces `pbr.file`'s `write` takes (64 KiB), and
    /// to the copy on `PBR LOGS` if there is one.
    fn append(&mut self, data: &[u8]) -> Result<(), String> {
        for piece in data.chunks(MAX_WRITE) {
            let Some(file) = &self.file else { return Err("it isn't open".into()) };
            let written = match file.write(self.at, piece) {
                Ok(n) => n,
                Err(e) => {
                    if crate::lost(&e) {
                        self.let_go();
                    }
                    return Err(format!("writing the log: {e}"));
                }
            };
            if written as usize != piece.len() {
                return Err(format!("writing the log: {written} of {} bytes taken", piece.len()));
            }
            self.at += piece.len() as u64;
        }
        // Then saved for good, each time: until a file is synced (or closed) what was written to
        // it isn't part of it on the disk, and the log is wanted most after a start that ended with
        // nobody closing anything.
        if let Some(file) = &self.file
            && let Err(e) = file.sync()
        {
            // A slow disk may still be at it; that is no reason to stop.
            if !matches!(e, CallError::Call(granite::Error::TimedOut)) {
                if crate::lost(&e) {
                    self.let_go();
                }
                return Err(format!("saving the log: {e}"));
            }
        }
        if let Some((f, at)) = &mut self.mirror {
            let mut copied = Ok(());
            for piece in data.chunks(MAX_WRITE) {
                match f.write(*at, piece) {
                    Ok(n) if n as usize == piece.len() => *at += piece.len() as u64,
                    Ok(n) => copied = Err(format!("{n} of {} bytes taken", piece.len())),
                    Err(e) => copied = Err(format!("{e}")),
                }
                if copied.is_err() {
                    break;
                }
            }
            if copied.is_ok()
                && let Err(e) = f.sync()
                && !matches!(e, CallError::Call(granite::Error::TimedOut))
            {
                copied = Err(format!("{e}"));
            }
            if let Err(e) = copied {
                self.mirror = None;
                granite::warn!("users: the log is no longer copied to PBR LOGS ({e}).");
            }
        }
        Ok(())
    }

    /// Whether the log is already being copied to `PBR LOGS`.
    pub fn copying(&self) -> bool {
        self.mirror.is_some()
    }

    /// Copies this start's log, so far and from now on, to the FAT32 volume `PBR LOGS` at
    /// `root` (note 0031, Changes): Windows can read it. The files of all but the newest
    /// [`KEEP`] starts there are removed. A failure is logged, and only the copy is given up.
    pub fn copy_to(&mut self, root: &file::Client) {
        if self.mirror.is_some() || self.stopped {
            return;
        }
        // (While the system volume is waited for, there is nothing to copy from. This is asked
        // again once it is back.)
        let Some(own) = &self.file else { return };
        match self.start_copy(own, root) {
            Ok(m) => {
                self.mirror = Some(m);
                granite::info!("users: copying this start's log to PBR LOGS as well.");
            }
            Err(e) => granite::warn!("users: the log can't be copied to PBR LOGS ({e})."),
        }
    }

    fn start_copy(
        &self,
        own: &file::Client,
        root: &file::Client,
    ) -> Result<(file::Client, u64), String> {
        for old in self.number.saturating_sub(KEEP + 20)..=self.number.saturating_sub(KEEP) {
            if old > 0 {
                let _ = root.remove(&format!("start-{old:04}.jsonl"));
            }
        }
        let path = format!("start-{:04}.jsonl", self.number);
        let mut f = match root.create(&path, NodeKind::File, READ_WRITE) {
            Ok(r) => r.node,
            Err(CallError::Service(FileError::AlreadyExists)) => {
                crate::open(root, &path, READ_WRITE).map_err(fail("opening it"))?
            }
            Err(e) => return Err(format!("making {path}: {e}")),
        };
        f.set_timeout_ms(10_000);
        f.set_size(0).map_err(fail("emptying it"))?;
        // What has been written so far, read back from the system volume's copy.
        let mut at = 0;
        while at < self.at {
            let piece = own.read(at, MAX_WRITE as u32).map_err(fail("reading the log"))?;
            if piece.is_empty() {
                break;
            }
            f.write(at, &piece).map_err(fail("copying the log"))?;
            at += piece.len() as u64;
        }
        // Saved at once, as `append` does: the next record may never come.
        f.sync().map_err(fail("saving the copy"))?;
        Ok((f, at))
    }

    /// The file has reached its size: a last line says so, and keeping stops.
    fn full(&mut self) -> Result<(), String> {
        let note = pbr_logring::Record {
            seq: self.next,
            up_ns: time::now(),
            process: 0,
            level: pbr_logring::Level::Warning,
            name: "users",
            text: "the rest of this start isn't kept: its log has reached 4 MiB",
        };
        let mut line = String::new();
        let _ = pbr_logring::json_record(&mut line, &note, self.wall);
        line.push('\n');
        self.append(line.as_bytes())?;
        self.stopped = true;
        self.let_go();
        granite::warn!("users: this start's log has reached 4 MiB; the rest isn't kept.");
        Ok(())
    }

    /// Stops keeping the log, saying why (once).
    pub fn stop(&mut self, why: &str) {
        if !self.stopped {
            self.stopped = true;
            self.let_go();
            granite::warn!("users: the log is no longer kept on the system volume ({why}).");
        }
    }
}
