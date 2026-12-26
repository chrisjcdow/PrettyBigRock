// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The machine description page the kernel gives the root program (note 0011, section 2), as
//! the device manager reads it.

/// The size of the fixed part.
pub const HEADER: usize = 64;
/// The most framebuffers.
pub const MAX_FRAMEBUFFERS: u32 = 8;

/// Flag bits.
pub mod flags {
    /// The legacy PS/2 controller is present (x86-64, from the FADT).
    pub const PS2: u32 = 1 << 0;
    /// The message-signalled interrupt pool is present.
    pub const MSI: u32 = 1 << 1;
}

/// The size of one framebuffer record: the boot information's `Framebuffer`.
pub const FRAMEBUFFER_RECORD: usize = 40;

/// A framebuffer the firmware set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    /// Physical address of the first pixel.
    pub base: u64,
    /// Bytes of pixel memory.
    pub len: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
    /// Bits per pixel.
    pub bits_per_pixel: u8,
    /// Lowest bit of the red channel.
    pub red_shift: u8,
    /// Lowest bit of the blue channel.
    pub blue_shift: u8,
}

impl Screen {
    /// The format as the device record numbers it (1 and 2: four bytes a pixel, blue or red
    /// lowest; 3 and 4: the same with three bytes a pixel), if it is one of the layouts the
    /// framebuffer driver knows and the numbers are sane.
    pub fn format(&self) -> Option<u32> {
        let bytes = match self.bits_per_pixel {
            32 => 4,
            24 => 3,
            _ => return None,
        };
        let sane = self.width != 0
            && self.height != 0
            && u64::from(self.stride) >= u64::from(self.width) * bytes
            && u64::from(self.stride) * u64::from(self.height) <= self.len;
        match (sane, bytes, self.red_shift, self.blue_shift) {
            (true, 4, 16, 0) => Some(1),
            (true, 4, 0, 16) => Some(2),
            (true, 3, 16, 0) => Some(3),
            (true, 3, 0, 16) => Some(4),
            _ => None,
        }
    }
}

impl Screen {
    /// Whether this screen's memory starts inside the `size` bytes of device memory at `base`:
    /// that is, whether the firmware's screen is drawn by the device those bytes belong to. The
    /// device manager uses it so that one device never gets two drivers (note 0020, section 5).
    pub fn inside(&self, base: u64, size: u64) -> bool {
        self.base >= base && self.base - base < size
    }
}

/// What the page says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    /// See [`flags`].
    pub flags: u32,
    /// The ACPI root pointer's physical address, or 0.
    pub rsdp: u64,
    /// The device tree's physical address, or 0.
    pub device_tree: u64,
    /// The device tree's length.
    pub device_tree_len: u64,
    /// How many interrupt numbers the interrupt controllers have.
    pub interrupts: u32,
    /// The number of framebuffer records after the header.
    pub framebuffers: u32,
    /// The framebuffers, when `decode` was given their record size.
    pub screens: alloc::vec::Vec<Screen>,
    /// (1.1) The unique GUID of the GPT partition the loader read the kernel from, as the GPT
    /// stores it; all zero if not known, or from a version 1.0 page (note 0027, section 4).
    pub boot_partition: [u8; 16],
    /// (1.2) Which of the boot partition's two systems this is, and how it came to start: the boot
    /// information's `system` word (`pbr_bootinfo::SYSTEM_SLOT_A` and so on; note 0042, section 5).
    /// 0 if not known, or from an older page.
    pub system: u32,
}

/// What was wrong with the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Shorter than the fixed part, or than its framebuffer records need.
    TooShort,
    /// The magic is wrong.
    BadMagic,
    /// A major version this code doesn't know.
    BadVersion,
    /// More framebuffers than allowed.
    TooMany,
}

impl Machine {
    /// Reads the page. `record_size` is the size of one framebuffer record.
    pub fn decode(b: &[u8], record_size: usize) -> Result<Machine, Error> {
        if b.len() < HEADER {
            return Err(Error::TooShort);
        }
        if &b[0..8] != b"PBRMACH\0" {
            return Err(Error::BadMagic);
        }
        if u16::from_le_bytes([b[8], b[9]]) != 1 {
            return Err(Error::BadVersion);
        }
        let u32_at = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let u64_at = |o: usize| {
            let mut a = [0u8; 8];
            a.copy_from_slice(&b[o..o + 8]);
            u64::from_le_bytes(a)
        };
        let framebuffers = u32_at(44);
        if framebuffers > MAX_FRAMEBUFFERS {
            return Err(Error::TooMany);
        }
        let needed = HEADER.saturating_add(record_size.saturating_mul(framebuffers as usize));
        if b.len() < needed {
            return Err(Error::TooShort);
        }
        let mut screens = alloc::vec::Vec::new();
        if record_size >= FRAMEBUFFER_RECORD {
            for i in 0..framebuffers as usize {
                let o = HEADER + i * record_size;
                screens.push(Screen {
                    base: u64_at(o),
                    len: u64_at(o + 8),
                    width: u32_at(o + 16),
                    height: u32_at(o + 20),
                    stride: u32_at(o + 24),
                    bits_per_pixel: b[o + 28],
                    red_shift: b[o + 29],
                    blue_shift: b[o + 33],
                });
            }
        }
        let mut boot_partition = [0u8; 16];
        boot_partition.copy_from_slice(&b[48..64]);
        Ok(Machine {
            boot_partition,
            flags: u32_at(12) & 0xFFFF,
            system: u32_at(12) >> 16,
            rsdp: u64_at(16),
            device_tree: u64_at(24),
            device_tree_len: u64_at(32),
            interrupts: u32_at(40),
            framebuffers,
            screens,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(fbs: u32) -> alloc::vec::Vec<u8> {
        let mut b = alloc::vec![0u8; HEADER + 40 * fbs as usize];
        b[..8].copy_from_slice(b"PBRMACH\0");
        b[8] = 1;
        b[12] = 3;
        b[16..24].copy_from_slice(&0xE_0000u64.to_le_bytes());
        b[40..44].copy_from_slice(&24u32.to_le_bytes());
        b[44..48].copy_from_slice(&fbs.to_le_bytes());
        b
    }

    #[test]
    fn reads_a_page() {
        let m = Machine::decode(&page(1), 40).unwrap();
        assert_eq!((m.flags, m.rsdp, m.interrupts, m.framebuffers), (3, 0xE_0000, 24, 1));
        assert_eq!(m.flags & flags::PS2, flags::PS2);
        assert_eq!(m.flags & flags::MSI, flags::MSI);
        // A newer minor version, with fields added at the end, is fine.
        let mut b = page(0);
        b[10] = 5;
        b.extend_from_slice(&[9; 100]);
        assert!(Machine::decode(&b, 40).is_ok());
    }

    #[test]
    fn reads_which_system_started() {
        let mut b = page(0);
        assert_eq!(Machine::decode(&b, 40).unwrap().system, 0);
        b[14..16].copy_from_slice(&0x0102u16.to_le_bytes());
        let m = Machine::decode(&b, 40).unwrap();
        assert_eq!((m.system, m.flags), (0x0102, 3));
    }

    #[test]
    fn reads_the_boot_partition() {
        let mut b = page(0);
        assert_eq!(Machine::decode(&b, 40).unwrap().boot_partition, [0; 16]);
        b[10] = 1;
        b[48..64].copy_from_slice(&[0xAB; 16]);
        assert_eq!(Machine::decode(&b, 40).unwrap().boot_partition, [0xAB; 16]);
    }

    #[test]
    fn reads_a_framebuffer() {
        let mut b = page(1);
        let o = HEADER;
        b[o..o + 8].copy_from_slice(&0xFD00_0000u64.to_le_bytes());
        b[o + 8..o + 16].copy_from_slice(&(1280u64 * 800 * 4).to_le_bytes());
        b[o + 16..o + 20].copy_from_slice(&1280u32.to_le_bytes());
        b[o + 20..o + 24].copy_from_slice(&800u32.to_le_bytes());
        b[o + 24..o + 28].copy_from_slice(&5120u32.to_le_bytes());
        b[o + 28] = 32;
        b[o + 29] = 16; // red at bit 16
        b[o + 33] = 0; // blue at bit 0
        let m = Machine::decode(&b, FRAMEBUFFER_RECORD).unwrap();
        let s = m.screens[0];
        assert_eq!((s.base, s.width, s.height, s.stride), (0xFD00_0000, 1280, 800, 5120));
        assert_eq!(s.format(), Some(1));
        let mut rgb = s;
        (rgb.red_shift, rgb.blue_shift) = (0, 16);
        assert_eq!(rgb.format(), Some(2));
        // Nonsense is refused, not passed on.
        assert_eq!(Screen { stride: 100, ..s }.format(), None);
        assert_eq!(Screen { len: 1000, ..s }.format(), None);
        // Three bytes a pixel, which 1.3's VESA modes can be: a stride of three bytes a pixel is
        // enough for those.
        assert_eq!(Screen { bits_per_pixel: 24, ..s }.format(), Some(3));
        assert_eq!(Screen { bits_per_pixel: 24, stride: 3840, ..rgb }.format(), Some(4));
        assert_eq!(Screen { bits_per_pixel: 24, stride: 3839, ..s }.format(), None);
        assert_eq!(Screen { bits_per_pixel: 16, ..s }.format(), None);
        assert_eq!(Screen { red_shift: 8, ..s }.format(), None);
        assert!(Machine::decode(&b, 0).unwrap().screens.is_empty());
        // Whose memory the screen is in: a device's 16 MiB BAR at 0xFD00_0000, and not others.
        assert!(s.inside(0xFD00_0000, 16 << 20));
        assert!(s.inside(0xFC00_0000, 32 << 20));
        assert!(!s.inside(0xFE00_0000, 16 << 20));
        assert!(!s.inside(0xFC00_0000, 16 << 20));
        assert!(!s.inside(0xFD00_0000, 0));
        assert!(!s.inside(u64::MAX, u64::MAX));
    }

    #[test]
    fn refuses_what_is_wrong() {
        assert_eq!(Machine::decode(&page(0)[..63], 40), Err(Error::TooShort));
        assert_eq!(Machine::decode(&page(2)[..HEADER + 40], 40), Err(Error::TooShort));
        let mut b = page(0);
        b[0] = b'X';
        assert_eq!(Machine::decode(&b, 40), Err(Error::BadMagic));
        let mut b = page(0);
        b[8] = 2;
        assert_eq!(Machine::decode(&b, 40), Err(Error::BadVersion));
        let mut b = page(0);
        b[44] = 9;
        assert_eq!(Machine::decode(&b, 40), Err(Error::TooMany));
        let mut b = page(0);
        b[44..48].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Machine::decode(&b, usize::MAX), Err(Error::TooMany));
    }
}
