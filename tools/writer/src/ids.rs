// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! New IDs for a disk about to be written (note 0042, decision 10). Its partition table, a GPT,
//! gives the disk and each partition a GUID, a number of 16 bytes that is meant to be unlike any
//! other in the world. Every copy of one image has the same ones, so a computer with two such sticks
//! couldn't tell which it was started from (note 0031, section 2).
//!
//! A GPT is there twice, at the start and at the end, and each copy has two checksums: one of its
//! list of partitions, and one of its header, which holds the first.

use crate::MIB;
use pbr_crc::crc32;

const SECTOR: usize = 512;
/// The header's length: what its own checksum covers.
const HEADER: usize = 92;
/// How long the list of partitions is: 128 entries of 128 bytes, the only size our images have.
const ENTRIES: usize = 128;
const ENTRY: usize = 128;

fn long(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn longer(b: &[u8], at: usize) -> u64 {
    u64::from(long(b, at)) | u64::from(long(b, at + 4)) << 32
}

/// Gives the image whose first and last MiB are `head` and `tail`, and which has `sectors` sectors,
/// a new disk GUID and new partition GUIDs, from `random`, which fills what it is given with
/// random bytes. The image must have a good GPT, both copies alike.
pub fn renew(
    head: &mut [u8],
    tail: &mut [u8],
    sectors: u64,
    mut random: impl FnMut(&mut [u8]) -> Result<(), String>,
) -> Result<(), String> {
    let bad = |why: &str| format!("the image's partition table isn't one this writes: {why}");
    if head.len() != MIB || tail.len() != MIB || sectors < 2 * (MIB / SECTOR) as u64 {
        return Err(bad("it is too short"));
    }
    let tail_starts = sectors - (MIB / SECTOR) as u64;
    let list = |b: &[u8], at: usize| crc32(&b[at..at + ENTRIES * ENTRY]);
    // Where each copy's header and list are, in `head` and in `tail`.
    let mut at = [(SECTOR, 0), (MIB - SECTOR, 0)];
    for (copy, (b, from, own)) in
        [(&*head, 0, 1), (&*tail, tail_starts, sectors - 1)].into_iter().enumerate()
    {
        let h = &b[at[copy].0..at[copy].0 + HEADER];
        let mut plain = h.to_vec();
        plain[16..20].fill(0);
        if &h[..8] != b"EFI PART" || long(h, 12) as usize != HEADER || long(h, 16) != crc32(&plain)
        {
            return Err(bad("no good header"));
        }
        if longer(h, 24) != own || long(h, 80) as usize != ENTRIES || long(h, 84) as usize != ENTRY
        {
            return Err(bad("an unusual header"));
        }
        let start = longer(h, 72).checked_sub(from).filter(|s| *s < (MIB / SECTOR) as u64);
        let start = start.ok_or_else(|| bad("its list is somewhere else"))? as usize * SECTOR;
        if start + ENTRIES * ENTRY > MIB || long(h, 88) != list(b, start) {
            return Err(bad("no good list"));
        }
        at[copy].1 = start;
    }
    let same = |a: usize, b: usize, n: usize| head[a..a + n] == tail[b..b + n];
    if !same(at[0].1, at[1].1, ENTRIES * ENTRY) || !same(at[0].0 + 56, at[1].0 + 56, 16) {
        return Err(bad("its two copies differ"));
    }

    let mut guid = || -> Result<[u8; 16], String> {
        let mut g = [0; 16];
        random(&mut g)?;
        // Marked as a random GUID (version 4) of the usual kind. A GPT stores the third group with
        // its low byte first, so the version is in byte 7.
        g[7] = g[7] & 0x0F | 0x40;
        g[8] = g[8] & 0x3F | 0x80;
        Ok(g)
    };
    let disk = guid()?;
    let mut entries = head[at[0].1..at[0].1 + ENTRIES * ENTRY].to_vec();
    for e in entries.chunks_exact_mut(ENTRY).filter(|e| e[..16] != [0; 16]) {
        e[16..32].copy_from_slice(&guid()?);
    }
    for (b, (header, start)) in [head, tail].into_iter().zip(at) {
        b[start..start + entries.len()].copy_from_slice(&entries);
        let h = &mut b[header..header + HEADER];
        h[56..72].copy_from_slice(&disk);
        h[88..92].copy_from_slice(&crc32(&entries).to_le_bytes());
        h[16..20].fill(0);
        let sum = crc32(h).to_le_bytes();
        h[16..20].copy_from_slice(&sum);
    }
    Ok(())
}
