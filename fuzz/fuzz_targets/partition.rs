// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Partition tables and the first look at a volume (`lib/partition`). A disk is written by
//! somebody else, perhaps by a hostile one, and the storage service reads its first sectors
//! before it trusts anything on it. So `scan` must answer without crashing for any disk, and
//! every volume it reports must lie inside the disk.
//!
//! The input is the disk itself, held in memory (a "disk" here is just a trait, `Disk`, with
//! two functions, so a `Vec` of bytes can stand in for a real drive). A partition table's
//! checksums make random bytes give up early, so some inputs lay the bytes of the input over a
//! valid-looking GPT header, and the first byte also picks the two sector-level checkers
//! (`rockfs_superblock`, `fat32_boot_sector`) to run on the raw bytes alone.
//!
//! `#![no_main]` says this program has no `main` of its own: libFuzzer provides it, and calls
//! the closure `fuzz_target!` is given once for every input it makes up.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_partition::{Disk, ReadError, SECTOR, scan};

/// A disk in memory. Reading past the end is a bug in the caller, so it is reported loudly:
/// `scan` is meant to check sizes itself before it reads.
struct Mem(Vec<u8>);

impl Disk for Mem {
    fn sectors(&self) -> u64 {
        (self.0.len() / SECTOR) as u64
    }
    fn read(&mut self, sector: u64, buf: &mut [u8]) -> Result<(), ReadError> {
        let count = (buf.len() / SECTOR) as u64;
        assert!(sector + count <= self.sectors(), "read past the end of the disk");
        let at = sector as usize * SECTOR;
        buf.copy_from_slice(&self.0[at..at + buf.len()]);
        Ok(())
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&which, rest)) = data.split_first() else { return };
    match which % 4 {
        0 => {
            let _ = pbr_partition::rockfs_superblock(rest);
        }
        1 => {
            // The length a boot sector's volume may have: any, from the input's next 8 bytes.
            let (len, s) = rest.split_at(rest.len().min(8));
            let mut l = [0u8; 8];
            l[..len.len()].copy_from_slice(len);
            let _ = pbr_partition::fat32_boot_sector(s, u64::from_le_bytes(l));
        }
        2 => disk(rest.to_vec()),
        _ => {
            // A disk whose second sector starts "EFI PART" with the right revision, and whose
            // last sector holds a backup of it, so the input's bytes reach the entry-table
            // checks behind the signature.
            let mut d = rest.to_vec();
            d.resize(d.len().next_multiple_of(SECTOR).max(SECTOR * 4), 0);
            d[SECTOR..SECTOR + 8].copy_from_slice(b"EFI PART");
            d[SECTOR + 8..SECTOR + 12].copy_from_slice(&[0, 0, 1, 0]);
            d[SECTOR + 12..SECTOR + 16].copy_from_slice(&92u32.to_le_bytes());
            d[510] = 0x55;
            d[511] = 0xAA;
            disk(d);
        }
    }
});

/// Scans `bytes` as a disk (cut to whole sectors) and checks what comes back.
fn disk(mut bytes: Vec<u8>) {
    bytes.truncate(bytes.len() / SECTOR * SECTOR);
    let mut mem = Mem(bytes);
    let total = mem.sectors();
    let Ok(found) = scan(&mut mem) else { return };
    for v in &found.volumes {
        assert!(
            v.start.checked_add(v.sectors).is_some_and(|end| end <= total),
            "a volume outside its disk: {v:?} of {total} sectors"
        );
    }
}
