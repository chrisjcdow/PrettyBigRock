// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Taking USB controllers from the firmware (docs/design/0029-usb.md, section 2).
//!
//! Until the operating system takes over, the firmware drives the USB controllers itself, and
//! pretends a USB keyboard is a PS/2 one, from *system management mode*: a part of the
//! processor the operating system can't see, entered through interrupts the controller raises.
//! An EHCI controller has a pair of **legacy support** registers in its PCI configuration space,
//! where the two hand it over: the system sets "OS owned" and waits for the firmware to clear
//! "BIOS owned", then turns off the controller's system-management interrupts.
//!
//! The device manager does this during its PCI scan, before it switches the controller off,
//! so that the firmware's hidden code never finds a controller that no longer answers.

use crate::pci::Config;

/// An EHCI controller's class, sub-class and programming interface.
pub const EHCI_CLASS: (u8, u8, u8) = (0x0C, 0x03, 0x20);
/// The legacy-support capability's ID, in bits 0 to 7 of its first register (`USBLEGSUP`).
const LEGACY_ID: u32 = 1;
/// USBLEGSUP: the firmware owns the controller.
pub const BIOS_OWNED: u32 = 1 << 16;
/// USBLEGSUP: the system wants it.
pub const OS_OWNED: u32 = 1 << 24;
/// What is written to the register after it (`USBLEGCTLSTS`): every system-management
/// interrupt turned off (the low half all zeros), and the status bits that are cleared by
/// writing 1 written (29 to 31; 16 to 21 only mirror other registers, and ignore writes).
pub const CONTROL_OFF: u32 = 0xE03F_0000;
/// How long the firmware has to let go.
pub const WAIT_MS: u32 = 1000;
/// How often to look whether it has.
const STEP_MS: u32 = 10;
/// The most extended capabilities followed (a list that loops is broken).
const MAX_CAPABILITIES: usize = 16;

/// What happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handover {
    /// The controller has no legacy-support capability: nothing to hand over.
    NoCapability,
    /// The firmware let go (or never had it).
    Taken,
    /// The firmware didn't let go within [`WAIT_MS`]; its interrupts were turned off anyway,
    /// as Linux does.
    Late,
}

/// Takes the EHCI controller whose configuration space is `cfg` from the firmware.
/// `hccparams` is its `HCCPARAMS` register (from its memory-mapped registers), whose bits 8 to
/// 15 (`EECP`) say where its extended capabilities start. `wait` sleeps the milliseconds given.
pub fn ehci(cfg: &mut impl Config, hccparams: u32, mut wait: impl FnMut(u32)) -> Handover {
    let mut at = (hccparams >> 8) & 0xFF;
    for _ in 0..MAX_CAPABILITIES {
        // Extended capabilities are after the standard header (0x40), dword aligned.
        if !(0x40..=0xF8).contains(&at) || !at.is_multiple_of(4) {
            return Handover::NoCapability;
        }
        let offset = at as u16;
        let first = cfg.read(offset);
        if first & 0xFF == LEGACY_ID {
            return take(cfg, offset, first, &mut wait);
        }
        at = (first >> 8) & 0xFF;
    }
    Handover::NoCapability
}

fn take(cfg: &mut impl Config, offset: u16, first: u32, wait: &mut impl FnMut(u32)) -> Handover {
    let mut result = Handover::Taken;
    if first & BIOS_OWNED != 0 {
        cfg.write(offset, first | OS_OWNED);
        let mut waited = 0;
        while cfg.read(offset) & BIOS_OWNED != 0 {
            if waited >= WAIT_MS {
                result = Handover::Late;
                break;
            }
            wait(STEP_MS);
            waited += STEP_MS;
        }
    } else {
        cfg.write(offset, first | OS_OWNED);
    }
    cfg.write(offset + 4, CONTROL_OFF);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    /// A configuration space whose firmware lets go after `lets_go` reads of USBLEGSUP once
    /// asked (or never).
    struct Firmware {
        space: Vec<u32>,
        legsup: u16,
        lets_go: Option<u32>,
        asked: bool,
        reads: u32,
    }

    impl Config for Firmware {
        fn read(&mut self, offset: u16) -> u32 {
            if offset == self.legsup && self.asked {
                self.reads += 1;
                if self.lets_go.is_some_and(|n| self.reads >= n) {
                    self.space[usize::from(offset) / 4] &= !BIOS_OWNED;
                }
            }
            self.space[usize::from(offset) / 4]
        }
        fn write(&mut self, offset: u16, value: u32) {
            if offset == self.legsup && value & OS_OWNED != 0 {
                self.asked = true;
            }
            self.space[usize::from(offset) / 4] = value;
        }
    }

    fn firmware(lets_go: Option<u32>, owned: bool) -> Firmware {
        let mut space = vec![0u32; 64];
        // A capability of another kind (ID 0x0A, a debug port) at 0x60, then legacy support
        // at 0x68; the firmware owns the controller and has its interrupts on.
        space[0x60 / 4] = 0x68 << 8 | 0x0A;
        space[0x68 / 4] = 1 | if owned { BIOS_OWNED } else { 0 };
        space[0x6C / 4] = 0x0000_003F;
        Firmware { space, legsup: 0x68, lets_go, asked: false, reads: 0 }
    }

    #[test]
    fn the_firmware_lets_go_and_its_interrupts_are_turned_off() {
        let mut f = firmware(Some(3), true);
        let mut waited = 0;
        assert_eq!(ehci(&mut f, 0x60 << 8, |ms| waited += ms), Handover::Taken);
        assert_eq!(f.space[0x68 / 4] & (BIOS_OWNED | OS_OWNED), OS_OWNED);
        assert_eq!(f.space[0x6C / 4], CONTROL_OFF);
        assert!(waited > 0 && waited < WAIT_MS);
    }

    #[test]
    fn firmware_that_never_lets_go_is_given_a_second_then_overruled() {
        let mut f = firmware(None, true);
        let mut waited = 0;
        assert_eq!(ehci(&mut f, 0x60 << 8, |ms| waited += ms), Handover::Late);
        assert_eq!(waited, WAIT_MS);
        assert_eq!(f.space[0x6C / 4], CONTROL_OFF);
    }

    #[test]
    fn a_controller_the_firmware_doesnt_own_is_taken_at_once() {
        let mut f = firmware(None, false);
        assert_eq!(ehci(&mut f, 0x60 << 8, |_| panic!("no wait")), Handover::Taken);
        assert_ne!(f.space[0x68 / 4] & OS_OWNED, 0);
    }

    #[test]
    fn no_capability_or_a_broken_list_hands_nothing_over() {
        let mut f = firmware(Some(1), true);
        assert_eq!(ehci(&mut f, 0, |_| {}), Handover::NoCapability);
        assert_eq!(ehci(&mut f, 0x20 << 8, |_| {}), Handover::NoCapability);
        assert_eq!(ehci(&mut f, 0x62 << 8, |_| {}), Handover::NoCapability);
        // A list that loops back on itself.
        f.space[0x60 / 4] = 0x60 << 8 | 0x0A;
        assert_eq!(ehci(&mut f, 0x60 << 8, |_| {}), Handover::NoCapability);
        assert!(!f.asked);
    }
}
