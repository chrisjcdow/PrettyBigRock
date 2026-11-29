// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The device record (note 0011, section 6): the page a driver reads at start-up to learn what
//! its device is and what each of its capabilities is. The device manager writes it; the
//! driver reads it, and checks every field, because a bug in the device manager must not become
//! a crash in a driver.

/// The size of an encoded record.
pub const SIZE: usize = 360;
/// The most display buffers a record can describe.
pub const MAX_BUFFERS: usize = 8;
/// The most interrupts a record can describe.
pub const MAX_INTERRUPTS: usize = 8;
/// The most BARs.
pub const MAX_BARS: usize = 6;

/// What kind of device a record describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Kind {
    /// A PCI Express function.
    Pci = 1,
    /// A legacy device (ports and a numbered interrupt).
    Legacy = 2,
    /// The firmware's framebuffer.
    Framebuffer = 3,
    /// One interface of a USB device (note 0029, section 6): its class driver gets no device
    /// capabilities, only one to its interface on the host driver. `vendor` and `device` are the
    /// device's vendor and product; `class`, `subclass` and `prog_if` the interface's class,
    /// sub-class and protocol; `revision` its interface number; `usb_speed` its speed.
    UsbInterface = 4,
}

/// What to program into a device so it raises an interrupt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Message {
    /// The address (legacy interrupts: 0).
    pub address: u64,
    /// The data (legacy interrupts: the interrupt number).
    pub data: u32,
}

/// The framebuffer's shape (kind 3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Screen {
    /// Pixels across.
    pub width: u32,
    /// Pixels down.
    pub height: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
    /// How a pixel lies in memory, lowest byte first. 1: blue, green, red, unused; 2: red,
    /// green, blue, unused; 3: blue, green, red (three bytes a pixel); 4: red, green, blue
    /// (three bytes).
    pub format: u32,
}

/// A device record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// What kind of device.
    pub kind: Kind,
    /// PCI vendor ID.
    pub vendor: u16,
    /// PCI device ID.
    pub device: u16,
    /// PCI class code.
    pub class: u8,
    /// PCI sub-class.
    pub subclass: u8,
    /// PCI programming interface.
    pub prog_if: u8,
    /// PCI revision.
    pub revision: u8,
    /// The size of each BAR the driver was given (0: not given).
    pub bars: [u64; MAX_BARS],
    /// The interrupts the driver was given, in role order.
    pub interrupts: [Message; MAX_INTERRUPTS],
    /// How many of `interrupts` are real.
    pub interrupt_count: u8,
    /// The bus address of the DMA memory (0: none).
    pub dma_bus: u64,
    /// The size of the DMA memory.
    pub dma_size: u64,
    /// For [`Kind::Framebuffer`].
    pub screen: Screen,
    /// A display driver's buffers (note 0020, section 4): more DMA memory, each a memory
    /// object of its own so that it can be shared with the driver's client. The bus address
    /// and size of each; the first `buffer_count` are real.
    pub buffers: [(u64, u64); MAX_BUFFERS],
    /// How many of `buffers` are real.
    pub buffer_count: u8,
    /// For [`Kind::UsbInterface`]: 1 low, 2 full, 3 high speed (at byte 20; 0 otherwise).
    pub usb_speed: u8,
}

/// What was wrong with a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Shorter than [`SIZE`].
    TooShort,
    /// The magic is wrong.
    BadMagic,
    /// A version this code doesn't know.
    BadVersion,
    /// An unknown kind.
    BadKind,
    /// A count is out of range or disagrees with the fields.
    BadCount,
    /// A reserved field is not zero.
    NotZero,
}

impl Record {
    /// An empty record of this kind.
    pub fn new(kind: Kind) -> Record {
        Record {
            kind,
            vendor: 0,
            device: 0,
            class: 0,
            subclass: 0,
            prog_if: 0,
            revision: 0,
            bars: [0; MAX_BARS],
            interrupts: [Message::default(); MAX_INTERRUPTS],
            interrupt_count: 0,
            dma_bus: 0,
            dma_size: 0,
            screen: Screen::default(),
            buffers: [(0, 0); MAX_BUFFERS],
            buffer_count: 0,
            usb_speed: 0,
        }
    }

    /// The layout of note 0011, section 6.
    pub fn encode(&self) -> [u8; SIZE] {
        let mut b = [0u8; SIZE];
        b[0..4].copy_from_slice(b"PBRD");
        b[4..6].copy_from_slice(&1u16.to_le_bytes());
        b[6..8].copy_from_slice(&(self.kind as u16).to_le_bytes());
        b[8..10].copy_from_slice(&self.vendor.to_le_bytes());
        b[10..12].copy_from_slice(&self.device.to_le_bytes());
        b[12..16].copy_from_slice(&[self.class, self.subclass, self.prog_if, self.revision]);
        b[16] = self.bars.iter().filter(|&&s| s != 0).count() as u8;
        b[17] = self.interrupt_count;
        b[18] = self.buffer_count;
        b[20] = self.usb_speed;
        for (i, s) in self.bars.iter().enumerate() {
            b[24 + 8 * i..32 + 8 * i].copy_from_slice(&s.to_le_bytes());
        }
        for (i, m) in self.interrupts.iter().enumerate() {
            b[72 + 16 * i..80 + 16 * i].copy_from_slice(&m.address.to_le_bytes());
            b[80 + 16 * i..84 + 16 * i].copy_from_slice(&m.data.to_le_bytes());
        }
        b[200..208].copy_from_slice(&self.dma_bus.to_le_bytes());
        b[208..216].copy_from_slice(&self.dma_size.to_le_bytes());
        b[216..220].copy_from_slice(&self.screen.width.to_le_bytes());
        b[220..224].copy_from_slice(&self.screen.height.to_le_bytes());
        b[224..228].copy_from_slice(&self.screen.stride.to_le_bytes());
        b[228..232].copy_from_slice(&self.screen.format.to_le_bytes());
        for (i, (bus, size)) in self.buffers.iter().enumerate() {
            b[232 + 16 * i..240 + 16 * i].copy_from_slice(&bus.to_le_bytes());
            b[240 + 16 * i..248 + 16 * i].copy_from_slice(&size.to_le_bytes());
        }
        b
    }

    /// Reads and checks a record. Extra bytes after [`SIZE`] are ignored (later versions only
    /// add fields at the end); a newer minor version is fine, a different major is not.
    pub fn decode(b: &[u8]) -> Result<Record, Error> {
        if b.len() < SIZE {
            return Err(Error::TooShort);
        }
        if &b[0..4] != b"PBRD" {
            return Err(Error::BadMagic);
        }
        if u16::from_le_bytes([b[4], b[5]]) != 1 {
            return Err(Error::BadVersion);
        }
        let kind = match u16::from_le_bytes([b[6], b[7]]) {
            1 => Kind::Pci,
            2 => Kind::Legacy,
            3 => Kind::Framebuffer,
            4 => Kind::UsbInterface,
            _ => return Err(Error::BadKind),
        };
        let u32_at = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let u64_at = |o: usize| {
            let mut a = [0u8; 8];
            a.copy_from_slice(&b[o..o + 8]);
            u64::from_le_bytes(a)
        };
        let mut r = Record::new(kind);
        r.vendor = u16::from_le_bytes([b[8], b[9]]);
        r.device = u16::from_le_bytes([b[10], b[11]]);
        (r.class, r.subclass, r.prog_if, r.revision) = (b[12], b[13], b[14], b[15]);
        for i in 0..MAX_BARS {
            r.bars[i] = u64_at(24 + 8 * i);
        }
        if usize::from(b[16]) != r.bars.iter().filter(|&&s| s != 0).count() {
            return Err(Error::BadCount);
        }
        r.interrupt_count = b[17];
        if usize::from(r.interrupt_count) > MAX_INTERRUPTS {
            return Err(Error::BadCount);
        }
        r.buffer_count = b[18];
        if usize::from(r.buffer_count) > MAX_BUFFERS {
            return Err(Error::BadCount);
        }
        // Byte 20 is a USB interface's speed; the rest are reserved.
        if b[19] != 0 || b[21..24].iter().any(|&x| x != 0) {
            return Err(Error::NotZero);
        }
        r.usb_speed = b[20];
        match (kind, r.usb_speed) {
            (Kind::UsbInterface, 1..=3) | (Kind::Pci | Kind::Legacy | Kind::Framebuffer, 0) => {}
            (Kind::UsbInterface, _) => return Err(Error::BadCount),
            _ => return Err(Error::NotZero),
        }
        for i in 0..MAX_INTERRUPTS {
            r.interrupts[i] = Message { address: u64_at(72 + 16 * i), data: u32_at(80 + 16 * i) };
        }
        r.dma_bus = u64_at(200);
        r.dma_size = u64_at(208);
        r.screen = Screen {
            width: u32_at(216),
            height: u32_at(220),
            stride: u32_at(224),
            format: u32_at(228),
        };
        for i in 0..MAX_BUFFERS {
            r.buffers[i] = (u64_at(232 + 16 * i), u64_at(240 + 16 * i));
        }
        // The buffers that are real have a size; the rest are empty.
        let real = usize::from(r.buffer_count);
        if r.buffers[..real].iter().any(|&(_, size)| size == 0)
            || r.buffers[real..].iter().any(|&b| b != (0, 0))
        {
            return Err(Error::BadCount);
        }
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rng;

    fn sample() -> Record {
        let mut r = Record::new(Kind::Pci);
        r.vendor = 0x1af4;
        r.device = 0x1042;
        (r.class, r.subclass, r.prog_if, r.revision) = (1, 0, 0, 2);
        r.bars[1] = 0x1000;
        r.bars[4] = 0x4000;
        r.interrupts[0] = Message { address: 0xFEE0_0000, data: 0x31 };
        r.interrupt_count = 1;
        r.dma_bus = 0x1234_5000;
        r.dma_size = 0x10_0000;
        r.buffers[0] = (0x4000_0000, 0xA0_0000);
        r.buffers[1] = (0x4100_0000, 0xA0_0000);
        r.buffer_count = 2;
        r
    }

    #[test]
    fn round_trips() {
        let r = sample();
        let b = r.encode();
        assert_eq!(&b[0..4], b"PBRD");
        assert_eq!(b[16], 2, "two BARs given");
        assert_eq!(Record::decode(&b), Ok(r));
        let mut f = Record::new(Kind::Framebuffer);
        f.screen = Screen { width: 1280, height: 800, stride: 5120, format: 1 };
        assert_eq!(Record::decode(&f.encode()), Ok(f));
        let mut u = Record::new(Kind::UsbInterface);
        (u.vendor, u.device, u.class, u.subclass, u.prog_if, u.revision) = (0x0627, 1, 3, 1, 2, 0);
        u.usb_speed = 3;
        let b = u.encode();
        assert_eq!((b[6], b[20]), (4, 3));
        assert_eq!(Record::decode(&b), Ok(u.clone()));
        // A USB interface has a speed; nothing else has one.
        u.usb_speed = 0;
        assert_eq!(Record::decode(&u.encode()), Err(Error::BadCount));
        let mut p = sample();
        p.usb_speed = 3;
        assert_eq!(Record::decode(&p.encode()), Err(Error::NotZero));
    }

    #[test]
    fn refuses_what_is_wrong() {
        let good = sample().encode();
        assert_eq!(Record::decode(&good[..SIZE - 1]), Err(Error::TooShort));
        let mut b = good;
        b[0] = b'X';
        assert_eq!(Record::decode(&b), Err(Error::BadMagic));
        let mut b = good;
        b[4] = 2;
        assert_eq!(Record::decode(&b), Err(Error::BadVersion));
        let mut b = good;
        b[6] = 9;
        assert_eq!(Record::decode(&b), Err(Error::BadKind));
        let mut b = good;
        b[16] = 5;
        assert_eq!(Record::decode(&b), Err(Error::BadCount));
        let mut b = good;
        b[17] = 9;
        assert_eq!(Record::decode(&b), Err(Error::BadCount));
        let mut b = good;
        b[20] = 1;
        assert_eq!(Record::decode(&b), Err(Error::NotZero));
        // More buffers than there can be; a real buffer with no size; one past the count.
        let mut b = good;
        b[18] = 9;
        assert_eq!(Record::decode(&b), Err(Error::BadCount));
        let mut b = good;
        b[240..248].fill(0);
        assert_eq!(Record::decode(&b), Err(Error::BadCount));
        let mut b = good;
        b[232 + 32] = 1;
        assert_eq!(Record::decode(&b), Err(Error::BadCount));
        // Longer is fine.
        let mut long = good.to_vec();
        long.extend_from_slice(&[0xAA; 64]);
        assert!(Record::decode(&long).is_ok());
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut rng = Rng(7);
        for _ in 0..2000 {
            let mut b = sample().encode();
            for _ in 0..1 + rng.below(8) {
                b[rng.below(SIZE as u64) as usize] = rng.next() as u8;
            }
            if let Ok(r) = Record::decode(&b) {
                assert!(usize::from(r.interrupt_count) <= MAX_INTERRUPTS);
                assert!(usize::from(r.buffer_count) <= MAX_BUFFERS);
            }
        }
    }
}
