// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Which slot to start (note 0042, section 5): what `lib/slots` decides, with the disk it needs.
//!
//! The boot state is in the last 8 KiB of the BIOS boot partition, in plain sectors that both
//! loaders can write through the firmware (UEFI can write files too, but a BIOS can't). Its two
//! copies are 4 KiB apart: a USB stick or a modern disk rewrites at least 4 KiB at a time, and a
//! power cut in the middle must not take both.

use crate::bootpart::{self, MAX_ENTRIES_BYTES};
use crate::fat32::{SECTOR, Sectors};
use pbr_slots::{Slot, State};

/// A disk that can be written too.
pub trait Writable: Sectors {
    /// Writes one sector, and waits until it is on the disk. Answers whether it worked.
    fn write(&mut self, at: u64, sector: &[u8; SECTOR]) -> bool;
}

/// How far from the end of the BIOS boot partition the two copies are, in sectors.
pub const COPIES_FROM_END: [u64; pbr_slots::COPIES] = [16, 8];

/// What to start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    /// The slot to try first.
    pub first: Slot,
    /// The slot to fall back on if the first isn't whole.
    pub second: Option<Slot>,
    /// The first is an update having its one try.
    pub trying: bool,
    /// The last update was tried and never came to a good start.
    pub failed: bool,
}

/// Without a state that can be read: the system every disk is made with, then the other.
pub const UNKNOWN: Choice =
    Choice { first: Slot::A, second: Some(Slot::B), trying: false, failed: false };

/// Finds the boot state on `disk` and decides what to start; if that is an update's one try, it is
/// written down as used first. `entries` is room for the disk's partition list.
pub fn choose(disk: &mut impl Writable, entries: &mut [u8; MAX_ENTRIES_BYTES]) -> Choice {
    let Some((at, state)) = state(disk, entries) else { return UNKNOWN };
    let start = state.start();
    let other = Some(start.slot.other());
    let failed = start.failed;
    let Some(used) = start.write_first else {
        return Choice { first: start.slot, second: other, trying: false, failed };
    };
    // Written, and read back: a disk may say it wrote and not have.
    let (copy, sector) = used.to_write();
    let mut back = [0; SECTOR];
    let written = disk.write(at[copy], &sector) && disk.read(at[copy], &mut back) && back == sector;
    if written {
        Choice { first: start.slot, second: other, trying: true, failed }
    } else {
        // An update is never started without its try being written down, or one that hangs would be
        // started for ever.
        Choice { first: state.in_use, second: None, trying: false, failed }
    }
}

/// Where the state's two copies are, and what they say.
fn state(
    disk: &mut impl Writable,
    entries: &mut [u8; MAX_ENTRIES_BYTES],
) -> Option<([u64; pbr_slots::COPIES], State)> {
    let mut header = [0; SECTOR];
    disk.read(1, &mut header).then_some(())?;
    disk.read(bootpart::gpt_entries_at(&header)?, entries).then_some(())?;
    let (first, sectors) = bootpart::bios_boot_partition(&header, entries)?;
    let end = (sectors >= COPIES_FROM_END[0]).then_some(first + sectors)?;
    let at = COPIES_FROM_END.map(|back| end - back);
    let mut copies = [[0; SECTOR]; pbr_slots::COPIES];
    for (at, copy) in at.iter().zip(&mut copies) {
        // (One that can't be read is as good as damaged: the other may do.)
        if !disk.read(*at, copy) {
            copy.fill(0);
        }
    }
    Some((at, State::read(&copies)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A disk with a GPT and a BIOS boot partition of 32 sectors at 40; `broken` ones can't be
    /// written, or pretend.
    struct Disk {
        sectors: Vec<[u8; SECTOR]>,
        refuses: bool,
        lies: bool,
        writes: usize,
    }

    impl Sectors for Disk {
        fn read(&mut self, at: u64, buf: &mut [u8]) -> bool {
            for (i, b) in buf.chunks_mut(SECTOR).enumerate() {
                let Some(s) = self.sectors.get(at as usize + i) else { return false };
                b.copy_from_slice(s);
            }
            true
        }
    }

    impl Writable for Disk {
        fn write(&mut self, at: u64, sector: &[u8; SECTOR]) -> bool {
            self.writes += 1;
            if !self.refuses && !self.lies {
                self.sectors[at as usize] = *sector;
            }
            !self.refuses
        }
    }

    fn disk(states: &[State]) -> Disk {
        let (header, entries) = bootpart::tests::bios_boot(40, 32);
        let mut sectors = vec![[0; SECTOR]; 80];
        sectors[1] = header;
        for (i, e) in entries.chunks(SECTOR).enumerate() {
            sectors[2 + i][..e.len()].copy_from_slice(e);
        }
        for s in states {
            let (copy, bytes) = s.to_write();
            sectors[72 - COPIES_FROM_END[copy] as usize] = bytes;
        }
        Disk { sectors, refuses: false, lies: false, writes: 0 }
    }

    fn go(d: &mut Disk) -> Choice {
        choose(d, &mut [0; MAX_ENTRIES_BYTES])
    }

    #[test]
    fn an_update_is_tried_once() {
        let new = State::new();
        let mut d = disk(&[new, new.installed()]);
        let b = Choice { first: Slot::B, second: Some(Slot::A), trying: true, failed: false };
        assert_eq!(go(&mut d), b);
        assert_eq!(d.writes, 1);
        let a = Choice { first: Slot::A, second: Some(Slot::B), trying: false, failed: true };
        assert_eq!(go(&mut d), a);
        assert_eq!((go(&mut d), d.writes), (a, 1));
    }

    #[test]
    fn a_try_that_cant_be_written_down_isnt_made() {
        for (refuses, lies) in [(true, false), (false, true)] {
            let new = State::new();
            let mut d = disk(&[new, new.installed()]);
            (d.refuses, d.lies) = (refuses, lies);
            let a = Choice { first: Slot::A, second: None, trying: false, failed: false };
            assert_eq!(go(&mut d), a);
        }
    }

    #[test]
    fn without_a_state_a_is_started_then_b() {
        assert_eq!(go(&mut disk(&[])), UNKNOWN);
        let mut no_gpt = disk(&[State::new()]);
        no_gpt.sectors[1] = [0; SECTOR];
        assert_eq!(go(&mut no_gpt), UNKNOWN);
        assert_eq!(go(&mut disk(&[State::new()])), UNKNOWN, "and that is what a new disk says");
    }
}
