// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Which disks may be written (docs/design/0030-usb-devices-and-disks.md, section 6), how a
//! volume's identity is written (section 5), which disk the machine started from and where the
//! system volume is looked for (section 7; note 0031, section 2). The storage and users
//! services decide with these; they are here so that they are tested on the host.

use crate::OwnId;
use alloc::string::String;
use alloc::vec::Vec;

/// How a disk is attached (what its driver says, `pbr.block`'s `details`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bus {
    /// Inside the machine: a SATA disk.
    Internal,
    /// Plugged in by USB.
    Usb,
    /// A virtual machine's disk, given to it by whoever runs it.
    Virtual,
}

/// What is known about a disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    /// How it is attached.
    pub bus: Bus,
    /// The machine started from it (note 0030, section 7).
    pub boot: bool,
    /// It holds the system volume.
    pub system: bool,
    /// The disk itself refuses writes (an SD card's slider, a read-only virtual disk).
    pub write_protected: bool,
    /// It is one of two disks that both look like the one the machine started from (note
    /// 0031, section 2): exactly the disks whose writes could go to the wrong place.
    pub doubtful: bool,
}

/// Whether a disk may be written, and if not, why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// It may be written.
    Writable,
    /// A disk inside the machine that the system doesn't live on: read-only.
    OtherDisk,
    /// The disk refuses writes.
    WriteProtected,
}

/// The rule: "things you plug in can be written; disks inside the machine can't, unless the
/// system lives there." A virtual machine's disks count as plugged in: whoever runs the
/// machine chose to give them to it. A disk's own write protection wins over everything.
///
/// Two disks that both hold the boot partition are left alone, even if they were plugged in,
/// until a restart with only one of them sorts it out.
pub fn access(f: Facts) -> Access {
    if f.write_protected {
        Access::WriteProtected
    } else if f.doubtful {
        Access::OtherDisk
    } else if f.boot || f.system || f.bus != Bus::Internal {
        Access::Writable
    } else {
        Access::OtherDisk
    }
}

/// A GUID as people write it (`0FC63DAF-8483-4772-8E79-3D69D8477DE4`), from the 16 bytes GPT
/// stores: the first three fields are stored least significant byte first, the rest in order.
pub fn guid_text(g: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let order = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    let mut s = String::with_capacity(36);
    for (n, &i) in order.iter().enumerate() {
        if matches!(n, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        s.push(char::from(HEX[usize::from(g[i] >> 4)]));
        s.push(char::from(HEX[usize::from(g[i] & 0xF)]));
    }
    s
}

/// A volume's identity (note 0030, section 5), which stays the same across boots, sockets and
/// device manager restarts: `gpt GUID` for a GPT partition (`unique`), otherwise the
/// filesystem's own, `rockfs UUID` or `fat SERIAL DISKSERIAL` (the disk's serial number, if it
/// has one, since FAT's 32-bit serial alone is easily repeated). Empty if there is none. At
/// most 80 bytes, `pbr.storage`'s limit.
pub fn identity(unique: Option<[u8; 16]>, own: Option<OwnId>, disk_serial: &str) -> String {
    let mut s = match (unique, own) {
        (Some(g), _) => alloc::format!("gpt {}", guid_text(&g)),
        (None, Some(OwnId::RockFs(u))) => alloc::format!("rockfs {}", guid_text(&u)),
        (None, Some(OwnId::Fat(n))) => {
            // As DOS writes it: `1234-ABCD`. A serial number with spaces in it (many are padded
            // with them) keeps one word, so the identity still splits into its parts.
            let mut s = alloc::format!("fat {:04X}-{:04X}", n >> 16, n & 0xFFFF);
            let serial: String = disk_serial
                .trim()
                .chars()
                .map(|c| if c.is_whitespace() || c.is_control() { '_' } else { c })
                .collect();
            if !serial.is_empty() {
                s.push(' ');
                s.push_str(&serial);
            }
            s
        }
        (None, None) => String::new(),
    };
    let mut end = s.len().min(80);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s
}

/// Whether the disk the machine started from has been found: `pbr.storage`'s `BootDisk`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The loader didn't say which partition it was read from (or QEMU started the kernel
    /// itself), so no disk is looked for.
    NotExpected,
    /// Not yet: the stick may still be starting (USB takes several seconds).
    Waiting,
    /// This disk.
    Found(u32),
    /// Not within the time allowed.
    NotFound,
    /// Two disks hold the boot partition (two sticks written from one image), so neither is
    /// taken to be it.
    TwoFound,
}

/// Which disk the machine started from (note 0030, section 7; note 0031, section 2): the disk
/// with a partition whose unique GUID is the one the loader recorded. The storage service tells
/// it of each such disk as it appears and goes, and asks it the answer.
///
/// The answer settles, and from then on doesn't change, once it is `NotFound` or `TwoFound`
/// (the users service has gone on without a system disk, so a disk turning up or going later
/// mustn't change what the others are), or once the system volume has been chosen
/// ([`BootDisk::decide`]): a second copy of the stick plugged in after that is just another
/// USB stick.
#[derive(Clone, Debug)]
pub struct BootDisk {
    expected: bool,
    /// The disks holding the boot partition now, in the order they appeared.
    holders: Vec<u32>,
    time_up: bool,
    /// The settled answer, and which disks were then doubtful.
    settled: Option<(Answer, Vec<u32>)>,
}

impl BootDisk {
    /// `expected`: whether the loader recorded a boot partition.
    pub fn new(expected: bool) -> BootDisk {
        BootDisk { expected, holders: Vec::new(), time_up: false, settled: None }
    }

    /// Disk `disk`, which has the boot partition, has appeared.
    pub fn appeared(&mut self, disk: u32) {
        if !self.holders.contains(&disk) {
            self.holders.push(disk);
        }
        self.settle_if_final();
    }

    /// Disk `disk` has gone.
    pub fn gone(&mut self, disk: u32) {
        self.holders.retain(|&d| d != disk);
    }

    /// The time allowed for the boot disk to appear has passed.
    pub fn time_up(&mut self) {
        self.time_up = true;
        self.settle_if_final();
    }

    /// The system volume has been chosen: the answer stays what it is now.
    pub fn decide(&mut self) {
        if self.settled.is_none() {
            self.settled = Some((self.now(), self.doubtful_now()));
        }
    }

    /// The answer.
    pub fn answer(&self) -> Answer {
        match &self.settled {
            Some((a, _)) => *a,
            None => self.now(),
        }
    }

    /// Whether `disk` is the disk the machine started from.
    pub fn is_boot(&self, disk: u32) -> bool {
        self.answer() == Answer::Found(disk)
    }

    /// Whether `disk` holds the partition the machine started from, whatever the answer has
    /// settled on. It is true of more than [`is_boot`](BootDisk::is_boot): of the same stick
    /// pulled out and put back, which is a new disk with a new number by then, and of a copy of it.
    pub fn holds(&self, disk: u32) -> bool {
        self.holders.contains(&disk)
    }

    /// Whether `disk` is one of two that both look like it (and so is left alone).
    pub fn doubtful(&self, disk: u32) -> bool {
        match &self.settled {
            Some((_, doubtful)) => doubtful.contains(&disk),
            None => self.doubtful_now().contains(&disk),
        }
    }

    fn now(&self) -> Answer {
        match self.holders.as_slice() {
            _ if !self.expected => Answer::NotExpected,
            [] if self.time_up => Answer::NotFound,
            [] => Answer::Waiting,
            [one] => Answer::Found(*one),
            _ => Answer::TwoFound,
        }
    }

    fn doubtful_now(&self) -> Vec<u32> {
        if self.now() == Answer::TwoFound { self.holders.clone() } else { Vec::new() }
    }

    fn settle_if_final(&mut self) {
        if matches!(self.now(), Answer::NotFound | Answer::TwoFound) {
            self.decide();
        }
    }
}

/// How long to go on looking for the disk the machine started from (note 0030, section 7 and its
/// Changes). All times are in milliseconds since the machine started.
///
/// Time alone can't say that a disk isn't coming: on a slow machine its driver may still be
/// starting when a minute is up. Giving up too soon is no small mistake, since another disk's
/// users may then be taken for this machine's, and everybody's files seem to have vanished. So
/// after [`Search::USUAL`] it is given up only when no driver that could bring a disk is
/// starting and nothing new has turned up for [`Search::QUIET`]. [`Search::MOST`] is the end
/// of it whatever happens, so that a driver that hangs can't keep everybody out.
#[derive(Clone, Copy, Debug)]
pub struct Search {
    began: u64,
    /// When the list of devices last changed.
    news: u64,
}

impl Search {
    /// How long is always allowed.
    pub const USUAL: u64 = 60_000;
    /// How long nothing may have changed before giving up.
    pub const QUIET: u64 = 10_000;
    /// The longest it can take.
    pub const MOST: u64 = 180_000;

    /// The search begins at `now`.
    pub fn new(now: u64) -> Search {
        Search { began: now, news: now }
    }

    /// The list of devices changed at `at`.
    pub fn changed(&mut self, at: u64) {
        self.news = self.news.max(at);
    }

    /// When to give up, as things stand; `starting`: whether a driver that could bring a disk
    /// is still starting.
    pub fn ends(&self, starting: bool) -> u64 {
        let most = self.began + Self::MOST;
        if starting {
            return most;
        }
        (self.began + Self::USUAL).max(self.news + Self::QUIET).min(most)
    }
}

/// A volume, as far as choosing the system volume goes.
#[derive(Clone, Copy, Debug)]
pub struct Candidate<'a> {
    /// The storage service's number for it.
    pub id: u32,
    /// It holds RockFS and is served (only such a volume can hold `System/users.txt`).
    pub usable: bool,
    /// It is on the disk the machine started from.
    pub boot_disk: bool,
    /// Its identity ([`identity`]).
    pub identity: &'a str,
}

/// The volumes to look in for `System/users.txt`, in order (note 0030, section 7): the one
/// chosen before the storage service restarted (identity `again`), then those on the disk the
/// machine started from, then the rest in the storage service's order (a development machine's
/// separate data disk, or the Windows launcher's `data.img`). None at all if two disks look like
/// the boot disk (note 0031, section 2): the first anywhere would likely be one of the two.
pub fn system_candidates(volumes: &[Candidate<'_>], boot: Answer, again: &str) -> Vec<u32> {
    if boot == Answer::TwoFound {
        return Vec::new();
    }
    let mut v: Vec<&Candidate<'_>> = volumes.iter().filter(|c| c.usable).collect();
    // `sort_by_key` is stable: volumes that compare equal keep the storage service's order.
    v.sort_by_key(|c| (again.is_empty() || c.identity != again, !c.boot_disk));
    v.into_iter().map(|c| c.id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(bus: Bus) -> Facts {
        Facts { bus, boot: false, system: false, write_protected: false, doubtful: false }
    }

    #[test]
    fn two_copies_of_the_boot_disk_are_left_alone() {
        let f = Facts { doubtful: true, ..facts(Bus::Usb) };
        assert_eq!(access(f), Access::OtherDisk);
        assert_eq!(access(Facts { write_protected: true, ..f }), Access::WriteProtected);
    }

    #[test]
    fn identities() {
        let g = [1u8; 16];
        let own = Some(OwnId::RockFs([2; 16]));
        assert_eq!(identity(Some(g), own, "X"), "gpt 01010101-0101-0101-0101-010101010101");
        assert_eq!(identity(None, own, "X"), "rockfs 02020202-0202-0202-0202-020202020202");
        let fat = Some(OwnId::Fat(0x1234_ABCD));
        assert_eq!(identity(None, fat, ""), "fat 1234-ABCD");
        assert_eq!(identity(None, fat, "  AB 12\t"), "fat 1234-ABCD AB_12");
        assert_eq!(identity(None, None, "X"), "");
        let long = "Z".repeat(200);
        assert_eq!(identity(None, fat, &long).len(), 80);
    }

    #[test]
    fn no_boot_partition_means_none_is_looked_for() {
        let mut b = BootDisk::new(false);
        b.appeared(3);
        b.time_up();
        assert_eq!(b.answer(), Answer::NotExpected);
        assert!(!b.is_boot(3) && !b.doubtful(3));
    }

    #[test]
    fn the_boot_stick_put_back_still_holds_the_boot_partition() {
        let mut b = BootDisk::new(true);
        b.appeared(7);
        b.decide();
        b.gone(7);
        assert!(!b.holds(7));
        // Put back: a new disk, which isn't the one started from, but its loaders are as they were.
        b.appeared(9);
        assert!(b.holds(9) && !b.is_boot(9));
        // Any other stick holds nothing.
        assert!(!b.holds(8));
    }

    #[test]
    fn the_boot_disk_is_waited_for_then_found() {
        let mut b = BootDisk::new(true);
        assert_eq!(b.answer(), Answer::Waiting);
        b.appeared(7);
        assert_eq!(b.answer(), Answer::Found(7));
        assert!(b.is_boot(7) && !b.is_boot(8));
        // Time running out afterwards changes nothing.
        b.time_up();
        assert_eq!(b.answer(), Answer::Found(7));
    }

    #[test]
    fn a_slow_machine_is_given_longer_to_find_its_disk() {
        let mut s = Search::new(1_000);
        // Nothing going on: the usual minute, and news early on doesn't lengthen it.
        assert_eq!(s.ends(false), 61_000);
        s.changed(40_000);
        assert_eq!(s.ends(false), 61_000);
        // A driver still starting is waited for, but not for ever.
        assert_eq!(s.ends(true), 181_000);
        // Something new just before the minute is up: what it brings has time to appear.
        s.changed(60_500);
        assert_eq!(s.ends(false), 70_500);
        // Older news doesn't take that back.
        s.changed(50_000);
        assert_eq!(s.ends(false), 70_500);
        // Something plugged in and out again and again can't keep it going.
        s.changed(180_500);
        assert_eq!(s.ends(false), 181_000);
    }

    #[test]
    fn a_boot_disk_that_never_comes_is_not_found_for_good() {
        let mut b = BootDisk::new(true);
        b.time_up();
        assert_eq!(b.answer(), Answer::NotFound);
        b.appeared(7);
        assert_eq!(b.answer(), Answer::NotFound);
        assert!(!b.is_boot(7));
    }

    #[test]
    fn two_copies_before_the_choice_are_neither() {
        let mut b = BootDisk::new(true);
        b.appeared(7);
        b.appeared(9);
        assert_eq!(b.answer(), Answer::TwoFound);
        assert!(!b.is_boot(7) && !b.is_boot(9));
        assert!(b.doubtful(7) && b.doubtful(9));
        // Taking one out doesn't sort it out until a restart.
        b.gone(9);
        assert_eq!(b.answer(), Answer::TwoFound);
        assert!(b.doubtful(7) && b.doubtful(9));
        b.decide();
        assert_eq!(b.answer(), Answer::TwoFound);
    }

    #[test]
    fn a_second_copy_after_the_choice_is_just_another_stick() {
        let mut b = BootDisk::new(true);
        b.appeared(7);
        b.decide();
        b.appeared(9);
        assert_eq!(b.answer(), Answer::Found(7));
        assert!(b.is_boot(7) && !b.is_boot(9) && !b.doubtful(9));
        // The boot disk pulled out: still the one the machine started from.
        b.gone(7);
        assert_eq!(b.answer(), Answer::Found(7));
    }

    #[test]
    fn a_boot_disk_pulled_out_before_the_choice_is_waited_for_again() {
        let mut b = BootDisk::new(true);
        b.appeared(7);
        b.gone(7);
        assert_eq!(b.answer(), Answer::Waiting);
    }

    fn c(id: u32, usable: bool, boot_disk: bool, identity: &str) -> Candidate<'_> {
        Candidate { id, usable, boot_disk, identity }
    }

    #[test]
    fn the_system_volume_is_looked_for_on_the_boot_disk_first() {
        let v = [c(1, true, false, "a"), c(2, false, true, "b"), c(3, true, true, "c")];
        assert_eq!(system_candidates(&v, Answer::Found(5), ""), [3, 1]);
        // Without a boot disk, in the storage service's order.
        let v = [c(1, true, false, "a"), c(3, true, false, "c")];
        assert_eq!(system_candidates(&v, Answer::NotExpected, ""), [1, 3]);
        assert_eq!(system_candidates(&v, Answer::NotFound, ""), [1, 3]);
    }

    #[test]
    fn the_volume_chosen_before_comes_first() {
        let v = [c(1, true, false, "a"), c(3, true, true, "c"), c(4, true, false, "d")];
        assert_eq!(system_candidates(&v, Answer::Found(5), "d"), [4, 3, 1]);
    }

    #[test]
    fn two_boot_disks_mean_no_system_volume() {
        let v = [c(1, true, false, "a"), c(3, true, true, "c")];
        assert!(system_candidates(&v, Answer::TwoFound, "").is_empty());
    }

    #[test]
    fn internal_disks_are_left_alone_unless_the_system_is_on_them() {
        assert_eq!(access(facts(Bus::Internal)), Access::OtherDisk);
        assert_eq!(access(Facts { boot: true, ..facts(Bus::Internal) }), Access::Writable);
        assert_eq!(access(Facts { system: true, ..facts(Bus::Internal) }), Access::Writable);
    }

    #[test]
    fn plugged_in_and_virtual_disks_can_be_written() {
        assert_eq!(access(facts(Bus::Usb)), Access::Writable);
        assert_eq!(access(facts(Bus::Virtual)), Access::Writable);
    }

    #[test]
    fn write_protection_wins() {
        for bus in [Bus::Internal, Bus::Usb, Bus::Virtual] {
            let f = Facts { write_protected: true, boot: true, system: true, bus, doubtful: false };
            assert_eq!(access(f), Access::WriteProtected);
        }
    }

    #[test]
    fn guids_are_written_as_people_write_them() {
        // The GPT type of a Linux filesystem, as stored on disk.
        let stored = [
            0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47,
            0x7D, 0xE4,
        ];
        assert_eq!(guid_text(&stored), "0FC63DAF-8483-4772-8E79-3D69D8477DE4");
    }
}
