// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Which disks may be written (docs/design/0030-usb-devices-and-disks.md, section 6), and
//! how a volume's identity is written (section 5). The storage service decides with these;
//! they are here so that they are tested on the host.

use alloc::string::String;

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
pub fn access(f: Facts) -> Access {
    if f.write_protected {
        Access::WriteProtected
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

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(bus: Bus) -> Facts {
        Facts { bus, boot: false, system: false, write_protected: false }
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
            let f = Facts { write_protected: true, boot: true, system: true, bus };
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
