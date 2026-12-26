// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Where the BIOS loader is, and how it is replaced
//! (docs/design/0042-releases-people-can-trust.md, Changes).
//!
//! A BIOS starts a computer by loading the disk's first sector and running what is in it. That is
//! room for a program of 440 bytes, the **first stage**, whose one job is to load the rest, the
//! **second stage**, from the BIOS boot partition. The build writes into the first stage where the
//! second is: its first sector, and how many sectors it has. Those six bytes are all that has to
//! change for another second stage to be the one that starts, and a disk writes a sector whole or
//! not at all.
//!
//! So the BIOS boot partition has two **places** for a second stage. A new one is written to the
//! place not in use and checked, and then the six bytes are changed. The first stage stays as it is.

use crate::SECTOR;

/// How many sectors each place has. (The partition has 8192; its last 16 are the boot state's.)
pub const PLACE_SECTORS: u32 = 4088;
/// The most sectors a second stage may have: it is loaded to 0x8000, and from 0x6D000 on the memory
/// is used for other things while it runs (`boot/bios/src/stage2.s`).
pub const MAX_SECTORS: u32 = (0x6D000 - 0x8000) / SECTOR as u32;

/// Where in the disk's first sector the second stage's own first sector is written (32 bits), and
/// after it how many it has (16 bits).
const POINTER: usize = 432;

/// The second stage in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InUse {
    /// Which place it is in: 0 or 1.
    pub place: u32,
    /// How many sectors it has.
    pub sectors: u32,
}

/// Where place `place` starts, in sectors from the start of the partition.
pub fn place_at(place: u32) -> u32 {
    place * PLACE_SECTORS
}

/// Which second stage the disk's first sector names, if it is one of the two places of a BIOS boot
/// partition that starts at sector `partition`.
pub fn in_use(first: &[u8; SECTOR], partition: u64) -> Option<InUse> {
    let p = &first[POINTER..POINTER + 6];
    let start = u64::from(u32::from_le_bytes([p[0], p[1], p[2], p[3]]));
    let sectors = u32::from(u16::from_le_bytes([p[4], p[5]]));
    let place = (0..2).find(|n| partition + u64::from(place_at(*n)) == start)?;
    (1..=MAX_SECTORS).contains(&sectors).then_some(InUse { place, sectors })
}

/// Makes the disk's first sector name `new`. Only those six bytes change: the sector also holds the
/// first stage and the partition table. `false`, with nothing changed, if `new` isn't one of the
/// places or can't be that long.
pub fn point(first: &mut [u8; SECTOR], partition: u64, new: InUse) -> bool {
    let good = new.place < 2 && (1..=MAX_SECTORS).contains(&new.sectors);
    let start = u32::try_from(partition).ok().filter(|_| good);
    let Some(start) = start.and_then(|p| p.checked_add(place_at(new.place))) else { return false };
    first[POINTER..POINTER + 4].copy_from_slice(&start.to_le_bytes());
    first[POINTER + 4..POINTER + 6].copy_from_slice(&(new.sectors as u16).to_le_bytes());
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_moves_between_the_places_and_nothing_else_changes() {
        let mut first = [0xA5; SECTOR];
        assert_eq!(in_use(&first, 2048), None);
        for new in [
            InUse { place: 0, sectors: 400 },
            InUse { place: 1, sectors: MAX_SECTORS },
            InUse { place: 0, sectors: 1 },
        ] {
            assert!(point(&mut first, 2048, new));
            assert_eq!(in_use(&first, 2048), Some(new));
            // The same bytes mean nothing for a partition that starts elsewhere.
            assert_eq!(in_use(&first, 2049), None);
        }
        assert!(first[..432].iter().chain(&first[438..]).all(|b| *b == 0xA5));
    }

    #[test]
    fn nothing_outside_the_places_can_be_named() {
        let mut first = [0; SECTOR];
        for bad in [
            InUse { place: 2, sectors: 1 },
            InUse { place: u32::MAX, sectors: 1 },
            InUse { place: 0, sectors: 0 },
            InUse { place: 1, sectors: MAX_SECTORS + 1 },
        ] {
            assert!(!point(&mut first, 2048, bad), "{bad:?}");
        }
        assert!(!point(&mut first, u64::from(u32::MAX), InUse { place: 1, sectors: 1 }));
        assert_eq!(first, [0; SECTOR]);
        // The two places and the boot state fit in the partition (4 MiB).
        assert_eq!(2 * PLACE_SECTORS + 16, 8192);
        const { assert!(MAX_SECTORS <= PLACE_SECTORS) };
    }
}
