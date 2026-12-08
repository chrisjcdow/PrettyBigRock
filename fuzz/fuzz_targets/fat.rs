// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! FAT32 (`lib/fat`): the filesystem of memory cards, USB sticks and the firmware's boot
//! partition, written by cameras, other operating systems and anyone. Mounting (which reads
//! the boot sector, `Geometry::parse` in the library, and the "FSInfo" sector of free-space
//! hints), listing, reading and writing a damaged or crafted volume must give results or
//! errors, never a crash or a hang (a chain of clusters that loops is the classic one).
//!
//! The library has no formatter (formatting is not its job; its tests have a small one), so
//! this fuzzer has the same one: a volume of 72000 sectors with one sector to a cluster and
//! two FATs, built once, and filled with folders and files through the library. Each input is
//! a change to a copy of it, as in the `rockfs` fuzzer: its bytes laid over the boot sectors,
//! the start of the FAT, or the root folder; or single bytes changed in the sectors the volume
//! uses. The first byte says which, whether the volume is mounted read-only, and whether it is then
//! also changed (writing is slower, so only some inputs do).

#![no_main]

#[path = "fs_walk.rs"]
mod fs_walk;

use std::sync::OnceLock;

use fs_walk::{Sparse, change, populate, walk};
use libfuzzer_sys::fuzz_target;
use pbr_fat::{Fat, same_name, valid_name};

/// Sectors in the volume (the smallest FAT32 allows is about 32 MiB).
const TOTAL: u32 = 72_000;
/// Sectors reserved before the first FAT, and in each FAT.
const RESERVED: u64 = 32;

fn clock() -> u64 {
    1_800_000_000
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// A new empty volume, laid out as `mkfs.fat` does: boot sector and FSInfo with backups at
/// sectors 6 and 7, two FATs, the root folder in cluster 2.
fn blank() -> (Sparse, u64) {
    let mut fat_sectors = 1u32;
    loop {
        let clusters = TOTAL - RESERVED as u32 - 2 * fat_sectors;
        if (clusters + 2).div_ceil(128) <= fat_sectors {
            break;
        }
        fat_sectors = (clusters + 2).div_ceil(128);
    }
    let mut d = Sparse::new(u64::from(TOTAL));
    let mut boot = [0u8; 512];
    boot[..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    boot[3..11].copy_from_slice(b"mkfs.fat");
    put16(&mut boot, 11, 512);
    boot[13] = 1;
    put16(&mut boot, 14, RESERVED as u16);
    boot[16] = 2;
    boot[21] = 0xF8;
    put16(&mut boot, 24, 32);
    put16(&mut boot, 26, 64);
    put32(&mut boot, 32, TOTAL);
    put32(&mut boot, 36, fat_sectors);
    put32(&mut boot, 44, 2);
    put16(&mut boot, 48, 1);
    put16(&mut boot, 50, 6);
    boot[64] = 0x80;
    boot[66] = 0x29;
    put32(&mut boot, 67, 0xCAFE_F00D);
    boot[71..82].copy_from_slice(b"FUZZVOL    ");
    boot[82..90].copy_from_slice(b"FAT32   ");
    boot[510] = 0x55;
    boot[511] = 0xAA;
    let clusters = TOTAL - RESERVED as u32 - 2 * fat_sectors;
    let mut info = [0u8; 512];
    put32(&mut info, 0, 0x4161_5252);
    put32(&mut info, 484, 0x6141_7272);
    put32(&mut info, 488, clusters - 1);
    put32(&mut info, 492, 3);
    put32(&mut info, 508, 0xAA55_0000);
    for (sector, bytes) in [(0, boot), (1, info), (6, boot), (7, info)] {
        d.put(sector * 512, &bytes);
    }
    for copy in 0..2u64 {
        let at = (RESERVED + copy * u64::from(fat_sectors)) * 512;
        d.put(at, &0x0FFF_FFF8u32.to_le_bytes());
        d.put(at + 4, &0x0FFF_FFFFu32.to_le_bytes());
        d.put(at + 8, &0x0FFF_FFFFu32.to_le_bytes());
    }
    (d, RESERVED + 2 * u64::from(fat_sectors))
}

/// The volume everything starts from, made once; the sectors it uses; and where its data
/// starts.
fn base() -> &'static (Sparse, Vec<u64>, u64) {
    static BASE: OnceLock<(Sparse, Vec<u64>, u64)> = OnceLock::new();
    BASE.get_or_init(|| {
        let (disk, data_start) = blank();
        let mut fs = Fat::mount(disk, clock, false).expect("mounts");
        populate(&mut fs);
        let disk = fs.into_device();
        let touched = disk.touched();
        (disk, touched, data_start)
    })
}

fuzz_target!(|data: &[u8]| {
    let Some((&how, rest)) = data.split_first() else { return };
    if how & 0x80 != 0 {
        if let Ok(name) = core::str::from_utf8(rest) {
            let _ = valid_name(name);
            if let Some((a, b)) = name.split_once('/') {
                assert_eq!(same_name(a, b), same_name(b, a), "names compare unevenly");
            }
        }
        return;
    }
    let (clean, touched, data_start) = base();
    let mut disk = clean.clone();
    match how & 3 {
        0 => disk.put(0, rest),
        1 => disk.put(RESERVED * 512, rest),
        2 => disk.put(data_start * 512, rest),
        _ => {
            // Each change: which used sector (2 bytes), where in it (2), the new byte.
            for c in rest.as_chunks::<5>().0.iter().take(24) {
                let sector = touched[usize::from(u16::from_le_bytes([c[0], c[1]])) % touched.len()];
                let at = sector * 512 + u64::from(u16::from_le_bytes([c[2], c[3]])) % 512;
                disk.put(at, &c[4..5]);
            }
        }
    }
    let read_only = how & 4 != 0;
    let Ok(mut fs) = Fat::mount(disk, clock, read_only) else { return };
    let _ = fs.info();
    let files = walk(&mut fs);
    if !read_only && how & 8 != 0 {
        change(&mut fs, &files);
    }
});
