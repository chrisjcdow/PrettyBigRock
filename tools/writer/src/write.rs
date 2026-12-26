// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Writing an image to a drive, and making sure it is there (note 0042, section 8).
//!
//! The order matters, because sticks get pulled out. A computer finds what is on a drive by the
//! partition table at its start (or the copy at its end), so the old tables go first and the new one
//! comes last: a drive that was left halfway has nothing on it that could be taken for a system.

use crate::{MIB, ids};
use pbr_crypto::sha2::{Sha256, Sha512};
use std::io::Read;

/// A drive to write to. A trait says what a type can do: the real ones are in `linux.rs` and
/// `windows.rs`, and the tests have one that fails when it is told to.
///
/// Everything is in whole MiB from the start, except that the last piece of a drive may be shorter.
pub trait Drive {
    /// How many bytes it holds.
    fn size(&self) -> u64;
    /// Writes `data` at byte `at`.
    fn write(&mut self, at: u64, data: &[u8]) -> Result<(), String>;
    /// Waits until everything written is on the drive itself, not on its way there.
    fn flush(&mut self) -> Result<(), String>;
    /// Reads from byte `at`: **from the drive**, not from what this computer remembers of it.
    fn read(&mut self, at: u64, into: &mut [u8]) -> Result<(), String>;
}

/// What is being done, for whoever is watching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The image is being written.
    Writing,
    /// The drive is being read back.
    Checking,
}

const STOPPED: &str = "stopped; the drive has been left empty";

/// Writes the `length` bytes of `image` to `drive`, with new IDs from `random`, and reads them back.
///
/// `sha512` is the image's, from the signed list. It was checked before anyone was asked about the
/// drive, but the file could have changed since, so it is checked again as it is written, before the
/// partition table is. `progress` is told how far each step is, in bytes of `length`, and says whether
/// to go on: a drive that was stopped halfway is left empty, like one that failed.
pub fn write(
    drive: &mut impl Drive,
    image: &mut impl Read,
    length: u64,
    sha512: &[u8; 64],
    random: impl FnMut(&mut [u8]) -> Result<(), String>,
    mut progress: impl FnMut(Step, u64) -> bool,
) -> Result<(), String> {
    let mib = MIB as u64;
    if !length.is_multiple_of(mib) || length < 3 * mib {
        return Err("the image isn't a whole number of MiB, so it isn't one of ours".into());
    }
    if drive.size() < length {
        return Err(format!(
            "the drive is too small: it holds {} MiB, and the image is {} MiB",
            drive.size() / mib,
            length / mib
        ));
    }
    let mut hash = Sha512::new();
    let mut next = |into: &mut [u8]| {
        image.read_exact(into).map_err(|e| format!("reading the image: {e}"))?;
        hash.update(into);
        Ok::<(), String>(())
    };

    // The old partition tables: at the start, and at the very end of the drive, where a GPT keeps
    // its copy, wherever the image ends.
    let mut buffer = vec![0; MIB];
    drive.write(0, &buffer)?;
    let end = (drive.size() - 1) / mib * mib;
    let rest = (drive.size() - end) as usize;
    drive.write(end, &buffer[..rest])?;
    // A table's copy starts 33 sectors from the end, so with little after the last whole MiB it
    // starts before that.
    if rest < MIB {
        drive.write(end - mib, &buffer)?;
    }
    drive.flush()?;

    let mut head = vec![0; MIB];
    next(&mut head)?;
    // The fingerprint of each MiB as it should be on the drive, to say where one isn't. (SHA-256
    // here only keeps us from holding the whole image in memory twice.)
    let pieces = (length / mib) as usize;
    let mut should = vec![[0; 32]; pieces];
    for (i, should) in should.iter_mut().enumerate().take(pieces - 1).skip(1) {
        next(&mut buffer)?;
        *should = Sha256::digest(&buffer);
        drive.write(i as u64 * mib, &buffer)?;
        if !progress(Step::Writing, (i as u64 + 1) * mib) {
            return Err(STOPPED.into());
        }
    }
    let mut tail = vec![0; MIB];
    next(&mut tail)?;
    if hash.finish() != *sha512 {
        return Err(
            "the image changed while it was being written; the drive has been left empty".into()
        );
    }
    ids::renew(&mut head, &mut tail, length / 512, random)?;
    should[0] = Sha256::digest(&head);
    should[pieces - 1] = Sha256::digest(&tail);
    drive.write(length - mib, &tail)?;
    drive.flush()?;
    // Now it becomes a disk with something on it.
    drive.write(0, &head)?;
    drive.flush()?;
    // (From here on, stopping has to empty the drive: it could be taken for one that was checked.)
    let mut go_on = progress(Step::Writing, length);

    for (i, should) in should.iter().enumerate() {
        if !go_on {
            buffer.fill(0);
            drive
                .write(0, &buffer)
                .and_then(|()| drive.flush())
                .map_err(|e| format!("stopped, but {e}; don't use what is on it"))?;
            return Err(STOPPED.into());
        }
        drive
            .read(i as u64 * mib, &mut buffer)
            .map_err(|e| format!("reading the drive back: {e}; don't use what is on it"))?;
        if Sha256::digest(&buffer) != *should {
            // It must not be taken for a good one.
            buffer.fill(0);
            let emptied = drive.write(0, &buffer).and_then(|()| drive.flush());
            let left = if emptied.is_ok() { "it has been left empty" } else { "don't use it" };
            return Err(format!(
                "the drive is faulty: what it holds {i} MiB from its start isn't what was written \
                 there; {left}"
            ));
        }
        go_on = progress(Step::Checking, (i as u64 + 1) * mib);
    }
    Ok(())
}
