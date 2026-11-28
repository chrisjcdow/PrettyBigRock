// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! MSI, the older of PCI's two kinds of message-signalled interrupt (note 0010, section 4):
//! instead of a table in a BAR, as MSI-X has, the one address and data the function writes to
//! raise its interrupt are in the capability itself, in configuration space. Devices that have
//! only this, such as AHCI controllers (note 0030, section 4), are given one message.
//!
//! The capability's layout depends on two of its own bits (64-bit addresses, per-vector
//! masking), which come from the device; they are read, not assumed.

use crate::pci::{Capability, Config, cap};
use crate::record::Message;

/// Message control bits (the top half of the capability's first dword).
const ENABLE: u32 = 1 << 16;
/// How many messages are enabled, as a power of two (bits 4 to 6 of message control).
const ENABLED_MASK: u32 = 0b111 << 20;
/// The function can write a 64-bit address.
const ADDRESS_64: u32 = 1 << 23;
/// The function has a mask bit for each message.
const PER_VECTOR_MASK: u32 = 1 << 24;

/// Where a function's MSI capability is, and its shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    /// The capability's offset in configuration space.
    pub cap_offset: u16,
    /// The function can be given an address above 4 GiB.
    pub address_64: bool,
    /// It has mask bits.
    pub masking: bool,
}

/// Why MSI couldn't be set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The address is above 4 GiB and the function can only write 32-bit addresses, or the
    /// data doesn't fit MSI's 16 bits.
    Unreachable,
}

/// Reads the MSI capability, if the function has one.
pub fn info(cfg: &mut impl Config, caps: &[Capability]) -> Option<Info> {
    let c = caps.iter().find(|c| c.id == cap::MSI)?;
    let at = u16::from(c.offset);
    let head = cfg.read(at);
    Some(Info {
        cap_offset: at,
        address_64: head & ADDRESS_64 != 0,
        masking: head & PER_VECTOR_MASK != 0,
    })
}

/// Programs one message and turns MSI on, with only that message enabled and unmasked. The
/// caller turns INTx off in the command register, as for MSI-X.
pub fn enable(cfg: &mut impl Config, info: &Info, message: Message) -> Result<(), Error> {
    let at = info.cap_offset;
    if (!info.address_64 && message.address > u64::from(u32::MAX)) || message.data > 0xFFFF {
        return Err(Error::Unreachable);
    }
    // Off while it is written; one message (the "enabled" count's 0 means 2^0).
    let head = cfg.read(at) & !(ENABLE | ENABLED_MASK);
    cfg.write(at, head);
    cfg.write(at + 4, message.address as u32);
    // The data register is 16 bits, in the low half of its dword (the high half is reserved,
    // or in newer devices the extended data, which a zero leaves unused).
    let (data_at, mask_at) = if info.address_64 {
        cfg.write(at + 8, (message.address >> 32) as u32);
        (at + 12, at + 16)
    } else {
        (at + 8, at + 12)
    };
    cfg.write(data_at, message.data);
    if info.masking {
        cfg.write(mask_at, 0);
    }
    cfg.write(at, head | ENABLE);
    Ok(())
}

/// Turns MSI off.
pub fn disable(cfg: &mut impl Config, info: &Info) {
    let head = cfg.read(info.cap_offset);
    cfg.write(info.cap_offset, head & !ENABLE);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Cfg([u32; 64]);
    impl Config for Cfg {
        fn read(&mut self, o: u16) -> u32 {
            self.0[usize::from(o) / 4]
        }
        fn write(&mut self, o: u16, v: u32) {
            self.0[usize::from(o) / 4] = v;
        }
    }

    /// A capability at 0x80 with these message control bits; it says it can do 8 messages.
    fn cfg(control: u32) -> (Cfg, [Capability; 1]) {
        let mut c = Cfg([0; 64]);
        c.0[0x80 / 4] = 0x05 | (3 << 17) | control;
        (c, [Capability { id: cap::MSI, offset: 0x80 }])
    }

    #[test]
    fn a_32_bit_capability_gets_its_message() {
        // ICH9's AHCI controller: 32-bit addresses, no masking.
        let (mut c, caps) = cfg(0);
        let i = info(&mut c, &caps).unwrap();
        assert_eq!(i, Info { cap_offset: 0x80, address_64: false, masking: false });
        enable(&mut c, &i, Message { address: 0xFEE0_0000, data: 0x41 }).unwrap();
        assert_eq!(c.0[0x84 / 4], 0xFEE0_0000);
        assert_eq!(c.0[0x88 / 4], 0x41);
        let head = c.0[0x80 / 4];
        assert_eq!(head & 0xFFFF, 0x05, "the ID and next pointer are kept");
        assert_eq!(head & ENABLE, ENABLE);
        assert_eq!(head & ENABLED_MASK, 0, "one message");
        assert_eq!(head & (3 << 17), 3 << 17, "what it can do is left alone");
        let far = Message { address: 0x1_0000_0000, data: 1 };
        assert_eq!(enable(&mut c, &i, far), Err(Error::Unreachable));
        disable(&mut c, &i);
        assert_eq!(c.0[0x80 / 4] & ENABLE, 0);
        assert_eq!(info(&mut c, &[]), None);
    }

    #[test]
    fn a_64_bit_capability_with_masks() {
        let (mut c, caps) = cfg(ADDRESS_64 | PER_VECTOR_MASK | (2 << 20));
        c.0[0x90 / 4] = 0xFF; // every message masked
        let i = info(&mut c, &caps).unwrap();
        assert!(i.address_64 && i.masking);
        enable(&mut c, &i, Message { address: 0x8_0804_0040, data: 7 }).unwrap();
        assert_eq!((c.0[0x84 / 4], c.0[0x88 / 4], c.0[0x8C / 4]), (0x0804_0040, 8, 7));
        assert_eq!(c.0[0x90 / 4], 0, "unmasked");
        assert_eq!(c.0[0x80 / 4] & ENABLED_MASK, 0, "an earlier count is cleared");
        let wide = Message { address: 0xFEE0_0000, data: 0x1_0000 };
        assert_eq!(enable(&mut c, &i, wide), Err(Error::Unreachable));
    }
}
