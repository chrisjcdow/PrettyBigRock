// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! RockFS, our own filesystem (`lib/rockfs`), on a disk someone else wrote: a disk can be
//! damaged by a failing drive, cut short by a power failure, or crafted to attack whatever
//! mounts it. Mounting, listing, reading, checking, repairing and writing must give results
//! or errors, never a crash, a hang, or a read outside the volume.
//!
//! A volume is mostly checksums and offsets, which random bytes break at the first check. So
//! the fuzzer builds a real volume once (formatted by the library's own `format`, then filled
//! with folders and files, one of them in many pieces), and each input is a *change* to a
//! copy of it: its bytes laid over the first or last blocks (the two superblocks), or single
//! bytes changed in the sectors the volume really uses, with or without the checksums put
//! right again so the damage reaches the checks behind them. The first byte says which, and
//! whether the volume is mounted read-only, and whether it is then also checked with repair
//! and changed (what a repair leaves must be clean, as the library's own tests say it is).
//! `same_name` and `valid_name`, which compare and check file names, are fuzzed here too.
//!
//! `Inode::parse` and `Superblock::parse` are not public, so they are reached only through
//! mounting.

#![no_main]

#[path = "fs_walk.rs"]
mod fs_walk;

use std::sync::OnceLock;

use fs_walk::{Sparse, change, populate, walk};
use libfuzzer_sys::fuzz_target;
use pbr_rockfs::{RockFs, format, same_name, valid_name};

/// Blocks (of 4 KiB) in the volume.
const BLOCKS: u64 = 100;

/// A clock for the filesystem: it is only recorded in what is written.
fn clock() -> u64 {
    1_800_000_000
}

/// The volume everything starts from, made once; and the sectors it uses.
fn base() -> &'static (Sparse, Vec<u64>) {
    static BASE: OnceLock<(Sparse, Vec<u64>)> = OnceLock::new();
    BASE.get_or_init(|| {
        let mut disk = Sparse::new(BLOCKS * 8);
        format(&mut disk, "Fuzz", *b"0123456789abcdef", 1_700_000_000).expect("formats");
        let mut fs = RockFs::mount(disk, clock, false).expect("mounts");
        populate(&mut fs);
        let disk = fs.into_device();
        let touched = disk.touched();
        (disk, touched)
    })
}

fuzz_target!(|data: &[u8]| {
    let Some((&how, rest)) = data.split_first() else { return };
    if how & 0x80 != 0 {
        if let Ok(name) = core::str::from_utf8(rest) {
            let _ = valid_name(name);
            if let Some((a, b)) = name.split_once('/') {
                assert_eq!(
                    same_name(a.as_bytes(), b.as_bytes()),
                    same_name(b.as_bytes(), a.as_bytes()),
                    "names compare unevenly"
                );
            }
        }
        return;
    }
    let (clean, touched) = base();
    let mut disk = clean.clone();
    let last = (BLOCKS - 1) * 4096;
    match how & 3 {
        0 => disk.put(0, rest),
        1 => disk.put(last, &rest[..rest.len().min(4096)]),
        mode => {
            // Each change: which used sector (2 bytes), where in it (2), the new byte.
            for c in rest.as_chunks::<5>().0.iter().take(24) {
                let sector = touched[usize::from(u16::from_le_bytes([c[0], c[1]])) % touched.len()];
                let at = sector * 512 + u64::from(u16::from_le_bytes([c[2], c[3]])) % 512;
                disk.put(at, &c[4..5]);
            }
            if mode == 3 {
                fix_checksums(&mut disk);
            }
        }
    }
    use_volume(disk, how & 4 != 0, how & 8 != 0);
});

/// Gives the checksums in the structures every volume has their right values again: both
/// superblocks (the checksum is the last 4 bytes of the first 1024; the inode of the inode
/// table sits inside it, with its own at 512 + 252), and the inodes in the table's first
/// block (a 256-byte slot with the checksum in its last 4 bytes).
fn fix_checksums(disk: &mut Sparse) {
    for at in [0, (BLOCKS - 1) * 4096] {
        let inode = pbr_crc::crc32(&disk.get(at + 512, 252));
        disk.put(at + 512 + 252, &inode.to_le_bytes());
        let sum = pbr_crc::crc32(&disk.get(at, 1020));
        disk.put(at + 1020, &sum.to_le_bytes());
    }
    // The inode table starts right after the bitmap, which is one block for a volume this size.
    for slot in 0..16u64 {
        let at = 2 * 4096 + slot * 256;
        let raw = disk.get(at, 256);
        if raw.iter().any(|&b| b != 0) {
            disk.put(at + 252, &pbr_crc::crc32(&raw[..252]).to_le_bytes());
        }
    }
}

/// Mounts `disk` and uses the volume every way there is: listing and reading it, and checking
/// it; and, if `write` is set and it isn't read-only, repairing it and changing it, which takes
/// longer (so only some inputs do).
fn use_volume(disk: Sparse, read_only: bool, write: bool) {
    let Ok(mut fs) = RockFs::mount(disk, clock, read_only) else { return };
    let _ = fs.info();
    let files = walk(&mut fs);
    let first = fs.check(false);
    if read_only || !write {
        return;
    }
    if first.is_ok()
        && let Ok(fixed) = fs.check(true)
        && fixed.iter().all(|p| p.fixed || p.harmless)
        && let Ok(after) = fs.check(false)
    {
        assert!(after.is_empty(), "left after repair: {after:?} (was {fixed:?})");
    }
    change(&mut fs, &files);
}
