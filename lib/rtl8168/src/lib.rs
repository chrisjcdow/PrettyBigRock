// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Realtek's RTL8168 gigabit Ethernet chip (docs/design/0037-network-devices.md, section 6),
//! the network card in Roxy. Its logic lives here, apart from the driver, so it is tested on
//! the host against a simulated chip (`model.rs`), as `lib/ahci` is.
//!
//! **Written from documented behaviour**: the register layout of Realtek's data sheets for this
//! family, the IEEE 802.3 PHY registers every Ethernet PHY has, and the PHY patch's file format.
//! Never from Linux's or Realtek's drivers, which are GPL-2.0 only and can't be mixed into our
//! GPL-3.0 code (decision 8). One thing that leaves out is the chip-specific PHY settings those
//! drivers write from tables of their own; Realtek's PHY patch (`patch.rs`), when given, carries
//! the chip's own settings instead, and Roxy's visits compare the link with and without it.
//!
//! **How frames move.** The chip has two rings of 16-byte *descriptors* in memory it reaches by
//! DMA: each points at a buffer (a slot of the packet area, `pbr-netdev`) and has an **own**
//! bit saying whose it is. The driver fills a descriptor and sets the bit to give it to the
//! chip; the chip sends the frame, or writes a received one into the buffer, and clears the bit
//! to give it back. The descriptors are in the driver's private DMA memory, so the network
//! service never sees them and can't point the chip anywhere (section 1).
//!
//! **Supported chips.** Only the RTL8168E (XID `0x2c0` to `0x2c7`): any other version is
//! declined with its XID logged, so a newer card is reported rather than driven wrongly.
//!
//! Nothing the chip says is trusted beyond what it can't help: a length it reports is checked
//! against the buffer it was given, and a chip that reads as all ones has gone.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

#[cfg(test)]
mod model;
pub mod patch;
#[cfg(test)]
mod tests;

use alloc::vec::Vec;
use core::sync::atomic::{Ordering, fence};
pub use patch::Patch;
use pbr_devices::regs::Registers;
use pbr_netdev::{Driver, HEADROOM, MIN_FRAME, SLOT_SIZE};

/// The chip's registers: offsets in its memory-mapped register block (BAR 2).
pub mod reg {
    /// The hardware (MAC) address, 6 bytes.
    pub const IDR0: usize = 0x00;
    /// The multicast filter, 8 bytes: one bit per hash of an address.
    pub const MAR0: usize = 0x08;
    /// Where the transmit descriptors are (64 bits).
    pub const TNPDS: usize = 0x20;
    /// The command register: reset, and the receiver and transmitter on.
    pub const CHIP_CMD: usize = 0x37;
    /// Writing [`TPPOLL_NPQ`] tells the chip there are frames to send.
    pub const TPPOLL: usize = 0x38;
    /// The interrupt mask (16 bits): which events interrupt.
    pub const IMR: usize = 0x3c;
    /// The interrupt status (16 bits): which events happened; writing a 1 clears one.
    pub const ISR: usize = 0x3e;
    /// The transmit configuration (32 bits), including the chip's version (the XID).
    pub const TX_CONFIG: usize = 0x40;
    /// The receive configuration (32 bits): which frames to accept.
    pub const RX_CONFIG: usize = 0x44;
    /// Unlocks the configuration registers while it holds [`CFG9346_UNLOCK`].
    pub const CFG9346: usize = 0x50;
    /// Reaches the PHY's registers (32 bits): see [`crate::Chip`]'s `phy_read`.
    pub const PHYAR: usize = 0x60;
    /// The PHY's state as the chip sees it (8 bits): link, speed, duplex.
    pub const PHY_STATUS: usize = 0x6c;
    /// The largest frame the receiver accepts (16 bits).
    pub const RX_MAX_SIZE: usize = 0xda;
    /// The C+ command register (16 bits): help with checksums and VLAN tags.
    pub const CPLUS_CMD: usize = 0xe0;
    /// Where the receive descriptors are (64 bits).
    pub const RDSAR: usize = 0xe4;
    /// The size of the register block the driver must be given.
    pub const SIZE: usize = 0x100;

    /// [`CHIP_CMD`]: reset the chip (reads 1 until done).
    pub const CMD_RESET: u8 = 1 << 4;
    /// [`CHIP_CMD`]: the receiver on.
    pub const CMD_RX: u8 = 1 << 3;
    /// [`CHIP_CMD`]: the transmitter on.
    pub const CMD_TX: u8 = 1 << 2;
    /// [`TPPOLL`]: frames are waiting in the normal-priority queue.
    pub const TPPOLL_NPQ: u8 = 1 << 6;
    /// [`CFG9346`]: unlock, and lock again.
    pub const CFG9346_UNLOCK: u8 = 0xc0;
    /// See [`CFG9346_UNLOCK`].
    pub const CFG9346_LOCK: u8 = 0;

    /// Interrupt bits ([`IMR`] and [`ISR`]): a frame received; a receive error; a frame
    /// sent; a send error; no descriptor to receive into; the link changed; the receive FIFO
    /// overflowed; no descriptor to send; a system (PCI) error.
    pub const INT_RX_OK: u16 = 1 << 0;
    /// See [`INT_RX_OK`].
    pub const INT_RX_ERR: u16 = 1 << 1;
    /// See [`INT_RX_OK`].
    pub const INT_TX_OK: u16 = 1 << 2;
    /// See [`INT_RX_OK`].
    pub const INT_TX_ERR: u16 = 1 << 3;
    /// See [`INT_RX_OK`].
    pub const INT_RX_NO_DESC: u16 = 1 << 4;
    /// See [`INT_RX_OK`].
    pub const INT_LINK: u16 = 1 << 5;
    /// See [`INT_RX_OK`].
    pub const INT_RX_OVERFLOW: u16 = 1 << 6;
    /// See [`INT_RX_OK`].
    pub const INT_TX_NO_DESC: u16 = 1 << 7;
    /// See [`INT_RX_OK`].
    pub const INT_SYSTEM_ERR: u16 = 1 << 15;

    /// [`TX_CONFIG`]: the standard gap between frames, and DMA bursts of any length.
    pub const TX_IFG_STANDARD: u32 = 3 << 24;
    /// [`TX_CONFIG`] and [`RX_CONFIG`]: DMA bursts of any length.
    pub const DMA_UNLIMITED: u32 = 7 << 8;
    /// [`RX_CONFIG`]: no early receive threshold (whole frames only).
    pub const RX_NO_THRESHOLD: u32 = 7 << 13;
    /// [`RX_CONFIG`]: accept broadcast frames, frames to our address, and multicast frames the
    /// filter passes.
    pub const RX_BROADCAST: u32 = 1 << 3;
    /// See [`RX_BROADCAST`].
    pub const RX_MULTICAST: u32 = 1 << 2;
    /// See [`RX_BROADCAST`].
    pub const RX_OURS: u32 = 1 << 1;

    /// [`CPLUS_CMD`]: checksum checking and VLAN tag removal on receive, both left off.
    pub const CPLUS_RX_CHECKSUM: u16 = 1 << 5;
    /// See [`CPLUS_RX_CHECKSUM`].
    pub const CPLUS_RX_VLAN: u16 = 1 << 6;

    /// [`PHY_STATUS`]: both ends may send at once; the link is up; its speed.
    pub const PHY_FULL_DUPLEX: u8 = 1 << 0;
    /// See [`PHY_FULL_DUPLEX`].
    pub const PHY_LINK: u8 = 1 << 1;
    /// See [`PHY_FULL_DUPLEX`].
    pub const PHY_10: u8 = 1 << 2;
    /// See [`PHY_FULL_DUPLEX`].
    pub const PHY_100: u8 = 1 << 3;
    /// See [`PHY_FULL_DUPLEX`].
    pub const PHY_1000: u8 = 1 << 4;

    /// [`PHYAR`]: the flag (a write when set by the driver; for a read, set by the chip when the
    /// value is there; for a write, cleared by the chip when done).
    pub const PHYAR_FLAG: u32 = 1 << 31;
}

/// The PHY's own registers (IEEE 802.3 clause 22), reached through [`reg::PHYAR`].
pub mod mii {
    /// Control: reset, auto-negotiation on, and restart it.
    pub const CONTROL: u8 = 0;
    /// What this end offers at 10 and 100 Mbit/s.
    pub const ADVERTISE: u8 = 4;
    /// What it offers at 1000 Mbit/s.
    pub const ADVERTISE_1000: u8 = 9;
    /// Realtek's page select: page 0 holds the standard registers.
    pub const PAGE: u8 = 0x1f;

    /// [`CONTROL`] bits.
    pub const RESET: u16 = 1 << 15;
    /// See [`RESET`].
    pub const AUTONEG: u16 = 1 << 12;
    /// See [`RESET`].
    pub const RESTART_AUTONEG: u16 = 1 << 9;
    /// [`ADVERTISE`]: 10 and 100 Mbit/s, half and full duplex, and the 802.3 selector.
    pub const ADVERTISE_ALL: u16 = 0x01e1;
    /// [`ADVERTISE_1000`]: 1000 Mbit/s, full and half duplex.
    pub const ADVERTISE_1000_ALL: u16 = 0x0300;
}

/// A descriptor's first word: whose it is, the ends of the ring and of a frame, and a length.
mod desc {
    pub const OWN: u32 = 1 << 31;
    pub const END_OF_RING: u32 = 1 << 30;
    pub const FIRST: u32 = 1 << 29;
    pub const LAST: u32 = 1 << 28;
    /// On a received frame: something was wrong with it.
    pub const RX_ERROR: u32 = 1 << 21;
    pub const LENGTH: u32 = 0x3fff;
    /// Bytes in one descriptor.
    pub const SIZE: usize = 16;
}

/// Descriptors in each ring.
pub const TX_COUNT: usize = 256;
/// See [`TX_COUNT`].
pub const RX_COUNT: usize = 256;
/// Where the rings are in the driver's private DMA memory (each 4 KiB, which also meets the
/// chip's 256-byte alignment).
const TX_AT: usize = 0;
const RX_AT: usize = 4096;
/// The private DMA memory the chip needs.
pub const DMA_NEEDED: usize = 8192;
/// The size of each receive buffer, and the largest frame the receiver accepts, with its 4-byte
/// checksum: more than Ethernet's 1518 (1522 with a VLAN tag), less than a slot's room.
pub const RX_BUFFER: usize = 1536;
// Any slot holds a whole receive buffer: the smallest slot is 2 KiB with 64 bytes of headroom.
const _: () = assert!(RX_BUFFER <= SLOT_SIZE - HEADROOM);

/// The largest frame without its checksum, as `pbr.net` reports it.
pub const MAX_FRAME: usize = 1514;
/// The interrupts the driver wants.
const INTERRUPTS: u16 = reg::INT_RX_OK
    | reg::INT_RX_ERR
    | reg::INT_TX_OK
    | reg::INT_TX_ERR
    | reg::INT_RX_NO_DESC
    | reg::INT_LINK
    | reg::INT_RX_OVERFLOW
    | reg::INT_TX_NO_DESC
    | reg::INT_SYSTEM_ERR;

/// How long things may take (note 0033, rule 13: every wait is bounded).
mod limits {
    /// The chip's reset, in milliseconds.
    pub const RESET_MS: u64 = 100;
    /// One PHY register read or write, in polls of 25 µs.
    pub const PHY_POLLS: u32 = 400;
    /// The PHY's own reset, in milliseconds.
    pub const PHY_RESET_MS: u64 = 500;
    /// How long auto-negotiation has before the PHY is reset and it starts again; how many
    /// times; and how often after that (section 6).
    pub const NEGOTIATE_MS: u64 = 5_000;
    pub const QUICK_TRIES: u32 = 5;
    pub const RETRY_MS: u64 = 30_000;
}

/// The RTL8168E's XIDs (`(TxConfig >> 20) & 0xfcf`).
pub fn supported(xid: u16) -> bool {
    (0x2c0..=0x2c7).contains(&xid)
}

/// Reads the chip's version from its transmit configuration register. A register reading as all
/// ones isn't a version: the chip isn't answering (its memory decoding is off, as the device
/// manager leaves it until the driver turns it on, or it has gone), which is
/// [`Error::NotAnswering`], never a chip to decline.
pub fn xid(regs: &impl Registers) -> Result<u16, Error> {
    match regs.read32(reg::TX_CONFIG) {
        u32::MAX => Err(Error::NotAnswering),
        v => Ok(((v >> 20) & 0xfcf) as u16),
    }
}

/// What the chip's logic needs from the program around it: a clock, a way to wait, and the log.
/// The driver's sleeps through the kernel; the tests' move a fake clock on.
pub trait Host {
    /// Nanoseconds since the machine started.
    fn now_ns(&mut self) -> u64;
    /// Waits about `us` microseconds.
    fn wait_us(&mut self, us: u64);
    /// Says something at `debug` level (note 0032), so a Roxy visit with `log=debug` shows each
    /// step of bringing the link up.
    fn debug(&mut self, what: core::fmt::Arguments<'_>);
}

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not an RTL8168E: its XID.
    Unsupported(u16),
    /// The chip's registers read as all ones: its memory decoding is off, or it isn't there.
    NotAnswering,
    /// The DMA memory or register block is too small, or the memory isn't aligned.
    Memory,
    /// The chip didn't finish resetting.
    Reset,
    /// The chip's address isn't one card's (zero, or a group address).
    BadAddress,
    /// The PHY didn't answer.
    Phy,
    /// The chip reads as all ones: it has gone (or the bus broke).
    Gone,
    /// The chip reported a system error on the bus.
    SystemError,
    /// The service broke the packet area.
    Ring(pbr_netdev::Error),
}

impl From<pbr_netdev::Error> for Error {
    fn from(e: pbr_netdev::Error) -> Self {
        Error::Ring(e)
    }
}

/// The link, as the chip reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Link {
    /// Connected and working.
    pub up: bool,
    /// Megabits a second (0 while down).
    pub megabits: u32,
    /// Both ends may send at once.
    pub full_duplex: bool,
}

/// Counters since the driver started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Frames sent.
    pub sent: u64,
    /// Frames received and given to the service.
    pub received: u64,
    /// Times the chip had nowhere to put a frame (each counts at least one frame lost).
    pub dropped: u64,
    /// Frames the chip marked as bad, or whose length couldn't be right.
    pub errors: u64,
}

/// An RTL8168E, started.
pub struct Chip<R: Registers, M: Registers> {
    regs: R,
    dma: M,
    dma_bus: u64,
    /// The packet area's bus address: a slot's frame is that plus the layout's `frame_offset`.
    area_bus: u64,
    xid: u16,
    address: [u8; 6],
    /// The slot each transmit descriptor holds, and the counts of descriptors filled and
    /// finished (wrapping; the index is the count modulo the ring's size).
    tx_slot: [Option<u16>; TX_COUNT],
    tx_head: u32,
    tx_tail: u32,
    /// The same for receiving.
    rx_slot: [Option<u16>; RX_COUNT],
    rx_fill: u32,
    rx_next: u32,
    /// Slots the driver holds for receiving but hasn't given the chip (one whose frame was bad
    /// goes back to the chip, not to the service).
    spare: Vec<u16>,
    link: Link,
    /// When to reset the PHY and start auto-negotiation again, while the link is down.
    retry_at: Option<u64>,
    /// How many times auto-negotiation has been started since the link was last up.
    tries: u32,
    /// Every multicast frame is received (`set_multicast`).
    multicast: bool,
    counters: Counters,
}

impl<R: Registers, M: Registers> Chip<R, M> {
    /// Resets the chip and starts it: its address read, the rings set up empty, the PHY patch
    /// run if given, and auto-negotiation started. The link comes up later, told by an
    /// interrupt (see [`pump`](Chip::pump)).
    pub fn start(
        regs: R,
        dma: M,
        dma_bus: u64,
        area_bus: u64,
        patch: Option<&Patch<'_>>,
        host: &mut impl Host,
    ) -> Result<Self, Error> {
        if regs.len() < reg::SIZE || dma.len() < DMA_NEEDED || !dma_bus.is_multiple_of(4096) {
            return Err(Error::Memory);
        }
        let xid = xid(&regs)?;
        if !supported(xid) {
            return Err(Error::Unsupported(xid));
        }
        let mut c = Chip {
            regs,
            dma,
            dma_bus,
            area_bus,
            xid,
            address: [0; 6],
            tx_slot: [None; TX_COUNT],
            tx_head: 0,
            tx_tail: 0,
            rx_slot: [None; RX_COUNT],
            rx_fill: 0,
            rx_next: 0,
            spare: Vec::new(),
            link: Link::default(),
            retry_at: None,
            tries: 0,
            multicast: true,
            counters: Counters::default(),
        };
        c.reset(host)?;
        for (i, b) in c.address.iter_mut().enumerate() {
            *b = c.regs.read8(reg::IDR0 + i);
        }
        if c.address == [0; 6] || c.address[0] & 1 != 0 {
            return Err(Error::BadAddress);
        }
        c.set_up();
        host.debug(format_args!("rtl8168: XID {xid:#x}, the chip is reset and set up"));
        c.phy_write(mii::PAGE, 0, host)?;
        match patch {
            Some(p) => {
                let steps = p.run(&mut PhyPort { chip: &c, host }).map_err(|_| Error::Phy)?;
                host.debug(format_args!(
                    "rtl8168: the PHY patch ran ({} instructions, {steps} steps)",
                    p.len()
                ));
                // The patch may leave another page chosen.
                c.phy_write(mii::PAGE, 0, host)?;
            }
            None => host.debug(format_args!("rtl8168: no PHY patch")),
        }
        c.negotiate(host)?;
        Ok(c)
    }

    /// The chip's version.
    pub fn xid(&self) -> u16 {
        self.xid
    }

    /// The chip's hardware address.
    pub fn address(&self) -> [u8; 6] {
        self.address
    }

    /// The link as last seen.
    pub fn link(&self) -> Link {
        self.link
    }

    /// The counters.
    pub fn counters(&self) -> Counters {
        self.counters
    }

    /// When the chip next needs [`pump`](Chip::pump) without an interrupt: a link that hasn't
    /// come up, to be tried again (nanoseconds since start).
    pub fn next_wake(&self) -> Option<u64> {
        self.retry_at
    }

    /// Receives every multicast frame, or none: the chip's 64-bit hash filter isn't used yet,
    /// so any address asked for opens it fully, which receives more than asked (allowed by
    /// `pbr.net`) and never less.
    pub fn set_multicast(&mut self, any: bool) {
        self.multicast = any;
        let fill = if any { 0xffff_ffff } else { 0 };
        self.regs.write32(reg::MAR0, fill);
        self.regs.write32(reg::MAR0 + 4, fill);
    }

    /// Resets the chip's MAC (the part that moves frames; the PHY and its link are left
    /// alone), waiting for it to finish.
    fn reset(&mut self, host: &mut impl Host) -> Result<(), Error> {
        self.regs.write16(reg::IMR, 0);
        self.regs.write16(reg::ISR, 0xffff);
        self.regs.write8(reg::CHIP_CMD, reg::CMD_RESET);
        let end = host.now_ns() + limits::RESET_MS * 1_000_000;
        while self.regs.read8(reg::CHIP_CMD) & reg::CMD_RESET != 0 {
            if host.now_ns() >= end {
                return Err(Error::Reset);
            }
            host.wait_us(100);
        }
        Ok(())
    }

    /// Sets the chip up after a reset: empty rings, what to receive, the receiver and
    /// transmitter on, and the interrupts wanted.
    fn set_up(&mut self) {
        // Empty rings: no descriptor is the chip's, and the last of each says so.
        for i in 0..TX_COUNT {
            self.put_desc(TX_AT, i, 0, 0);
        }
        for i in 0..RX_COUNT {
            self.put_desc(RX_AT, i, 0, 0);
        }
        self.tx_slot = [None; TX_COUNT];
        self.rx_slot = [None; RX_COUNT];
        (self.tx_head, self.tx_tail, self.rx_fill, self.rx_next) = (0, 0, 0, 0);
        self.spare.clear();

        let r = &self.regs;
        r.write8(reg::CFG9346, reg::CFG9346_UNLOCK);
        let cplus = r.read16(reg::CPLUS_CMD) & !(reg::CPLUS_RX_CHECKSUM | reg::CPLUS_RX_VLAN);
        r.write16(reg::CPLUS_CMD, cplus);
        r.write16(reg::RX_MAX_SIZE, RX_BUFFER as u16);
        let tx = self.dma_bus + TX_AT as u64;
        let rx = self.dma_bus + RX_AT as u64;
        // The high half first: the chip takes the address when the low half is written.
        r.write32(reg::TNPDS + 4, (tx >> 32) as u32);
        r.write32(reg::TNPDS, tx as u32);
        r.write32(reg::RDSAR + 4, (rx >> 32) as u32);
        r.write32(reg::RDSAR, rx as u32);
        r.write32(reg::TX_CONFIG, reg::TX_IFG_STANDARD | reg::DMA_UNLIMITED);
        r.write32(
            reg::RX_CONFIG,
            reg::RX_NO_THRESHOLD
                | reg::DMA_UNLIMITED
                | reg::RX_BROADCAST
                | reg::RX_MULTICAST
                | reg::RX_OURS,
        );
        r.write8(reg::CHIP_CMD, reg::CMD_RX | reg::CMD_TX);
        r.write8(reg::CFG9346, reg::CFG9346_LOCK);
        self.set_multicast(self.multicast);
        self.regs.write16(reg::ISR, 0xffff);
        self.regs.write16(reg::IMR, INTERRUPTS);
    }

    /// Writes descriptor `i` of the ring at `ring`: its buffer's address first, then its first
    /// word, so the chip never sees a descriptor it owns with an old address.
    fn put_desc(&self, ring: usize, i: usize, opts: u32, addr: u64) {
        let at = ring + i * desc::SIZE;
        let last = if i == if ring == TX_AT { TX_COUNT } else { RX_COUNT } - 1 {
            desc::END_OF_RING
        } else {
            0
        };
        self.dma.write64(at + 8, addr);
        self.dma.write32(at + 4, 0);
        // The address must reach memory before the own bit does: a *fence* stops the processor
        // (and the compiler) moving the writes before it after the ones after it.
        fence(Ordering::Release);
        self.dma.write32(at, opts | last);
    }

    /// Stops the chip using any slot (section 3, at each `open`): a reset empties its rings.
    pub fn forget_slots(&mut self, host: &mut impl Host) -> Result<(), Error> {
        self.reset(host)?;
        self.set_up();
        Ok(())
    }

    /// Resets the chip and leaves it quiet, before the driver ends.
    pub fn stop(&mut self, host: &mut impl Host) {
        let _ = self.reset(host);
    }

    /// Reads PHY register `phy_reg`: write its number with the flag clear, then wait for the
    /// chip to set the flag, when the value is in the low 16 bits.
    pub fn phy_read(&self, phy_reg: u8, host: &mut impl Host) -> Result<u16, Error> {
        self.regs.write32(reg::PHYAR, u32::from(phy_reg & 0x1f) << 16);
        for _ in 0..limits::PHY_POLLS {
            host.wait_us(25);
            let v = self.regs.read32(reg::PHYAR);
            if v & reg::PHYAR_FLAG != 0 {
                return Ok(v as u16);
            }
        }
        Err(Error::Phy)
    }

    /// Writes PHY register `phy_reg`: write it with the flag set, then wait for the chip to
    /// clear the flag.
    pub fn phy_write(&self, phy_reg: u8, value: u16, host: &mut impl Host) -> Result<(), Error> {
        let v = reg::PHYAR_FLAG | u32::from(phy_reg & 0x1f) << 16 | u32::from(value);
        self.regs.write32(reg::PHYAR, v);
        for _ in 0..limits::PHY_POLLS {
            host.wait_us(25);
            if self.regs.read32(reg::PHYAR) & reg::PHYAR_FLAG == 0 {
                return Ok(());
            }
        }
        Err(Error::Phy)
    }

    /// Resets the PHY and starts auto-negotiation (agreeing a speed with the other end),
    /// offering every speed up to 1000 Mbit/s.
    fn negotiate(&mut self, host: &mut impl Host) -> Result<(), Error> {
        self.tries += 1;
        host.debug(format_args!("rtl8168: resetting the PHY (try {})", self.tries));
        self.phy_write(mii::PAGE, 0, host)?;
        self.phy_write(mii::CONTROL, mii::RESET, host)?;
        let end = host.now_ns() + limits::PHY_RESET_MS * 1_000_000;
        while self.phy_read(mii::CONTROL, host)? & mii::RESET != 0 {
            if host.now_ns() >= end {
                return Err(Error::Phy);
            }
            host.wait_us(1000);
        }
        self.phy_write(mii::ADVERTISE, mii::ADVERTISE_ALL, host)?;
        self.phy_write(mii::ADVERTISE_1000, mii::ADVERTISE_1000_ALL, host)?;
        self.phy_write(mii::CONTROL, mii::AUTONEG | mii::RESTART_AUTONEG, host)?;
        let wait =
            if self.tries <= limits::QUICK_TRIES { limits::NEGOTIATE_MS } else { limits::RETRY_MS };
        self.retry_at = Some(host.now_ns() + wait * 1_000_000);
        host.debug(format_args!(
            "rtl8168: auto-negotiation started; trying again in {wait} ms if no link"
        ));
        Ok(())
    }

    /// Reads the link from the chip. Returns whether it changed.
    fn check_link(&mut self, host: &mut impl Host) -> bool {
        let s = self.regs.read8(reg::PHY_STATUS);
        let up = s & reg::PHY_LINK != 0;
        let link = Link {
            up,
            megabits: match (up, s) {
                (false, _) => 0,
                (true, s) if s & reg::PHY_1000 != 0 => 1000,
                (true, s) if s & reg::PHY_100 != 0 => 100,
                (true, s) if s & reg::PHY_10 != 0 => 10,
                _ => 0,
            },
            full_duplex: up && s & reg::PHY_FULL_DUPLEX != 0,
        };
        if link == self.link {
            return false;
        }
        match (self.link.up, link.up) {
            (false, true) => {
                host.debug(format_args!(
                    "rtl8168: link up, {} Mbit/s, {} duplex, after {} tries",
                    link.megabits,
                    if link.full_duplex { "full" } else { "half" },
                    self.tries
                ));
                self.retry_at = None;
                self.tries = 0;
            }
            (true, false) => {
                host.debug(format_args!("rtl8168: link down"));
                // The PHY negotiates again by itself; give it the usual time first.
                self.retry_at = Some(host.now_ns() + limits::NEGOTIATE_MS * 1_000_000);
            }
            _ => {}
        }
        self.link = link;
        true
    }

    /// Does whatever the chip needs (note 0037, section 6): takes its interrupt status, gives
    /// back what it finished, gives it what the service has lent (with `ring`, while a service
    /// has the card open), and looks at the link, trying auto-negotiation again if it is due.
    /// The chip's interrupts stay masked meanwhile, so a flood of frames costs one wake-up per
    /// batch. Returns whether the link changed.
    pub fn pump(
        &mut self,
        mut ring: Option<&mut Driver>,
        host: &mut impl Host,
    ) -> Result<bool, Error> {
        let status = self.regs.read16(reg::ISR);
        if status == 0xffff {
            return Err(Error::Gone);
        }
        self.regs.write16(reg::IMR, 0);
        self.regs.write16(reg::ISR, status);
        if status & reg::INT_SYSTEM_ERR != 0 {
            return Err(Error::SystemError);
        }
        if status & (reg::INT_RX_NO_DESC | reg::INT_RX_OVERFLOW) != 0 {
            self.counters.dropped += 1;
        }
        let now = host.now_ns();
        // If the ring is broken the chip goes on without it, so its interrupts come back on.
        if let Err(e) = self.move_frames(&mut ring, now) {
            self.regs.write16(reg::IMR, INTERRUPTS);
            return Err(e);
        }
        let mut changed = self.check_link(host);
        if !self.link.up && self.retry_at.is_some_and(|t| now >= t) {
            self.negotiate(host)?;
            changed |= self.check_link(host);
        }
        self.regs.write16(reg::IMR, INTERRUPTS);
        Ok(changed)
    }

    fn move_frames(&mut self, ring: &mut Option<&mut Driver>, now: u64) -> Result<(), Error> {
        self.finish_sends(ring.as_deref_mut())?;
        self.finish_receives(ring.as_deref_mut(), now)?;
        if let Some(r) = ring {
            self.start_sends(r)?;
            self.give_buffers(r)?;
        }
        Ok(())
    }

    fn finish_sends(&mut self, mut ring: Option<&mut Driver>) -> Result<(), Error> {
        while self.tx_tail != self.tx_head {
            let i = self.tx_tail as usize % TX_COUNT;
            if self.dma.read32(TX_AT + i * desc::SIZE) & desc::OWN != 0 {
                break;
            }
            fence(Ordering::Acquire);
            self.tx_tail = self.tx_tail.wrapping_add(1);
            let Some(slot) = self.tx_slot[i].take() else { continue };
            self.counters.sent += 1;
            if let Some(r) = ring.as_deref_mut() {
                r.sent(slot, true)?;
            }
        }
        Ok(())
    }

    fn finish_receives(&mut self, mut ring: Option<&mut Driver>, now: u64) -> Result<(), Error> {
        while self.rx_next != self.rx_fill {
            let i = self.rx_next as usize % RX_COUNT;
            let opts = self.dma.read32(RX_AT + i * desc::SIZE);
            if opts & desc::OWN != 0 {
                break;
            }
            // Read the rest of what the chip wrote only after seeing it gave the descriptor
            // back.
            fence(Ordering::Acquire);
            self.rx_next = self.rx_next.wrapping_add(1);
            let Some(slot) = self.rx_slot[i].take() else { continue };
            // The length includes the frame's 4-byte checksum. A frame in more than one
            // descriptor can't happen with buffers bigger than the receiver's limit.
            let len = (opts & desc::LENGTH) as usize;
            let whole = opts & (desc::FIRST | desc::LAST) == desc::FIRST | desc::LAST;
            if !whole || opts & desc::RX_ERROR != 0 || !(MIN_FRAME + 4..=RX_BUFFER).contains(&len) {
                self.counters.errors += 1;
                self.spare.push(slot);
                continue;
            }
            match ring.as_deref_mut() {
                Some(r) => {
                    r.received(slot, len - 4, 0, now)?;
                    self.counters.received += 1;
                }
                // The service broke the area since this slot was given: keep it until the next
                // `open` empties everything.
                None => self.spare.push(slot),
            }
        }
        Ok(())
    }

    /// Gives the chip the frames the service asked to send. A frame shorter than Ethernet's
    /// 60 bytes is sent as it is: padding it is the network stack's job, since the slot is the
    /// service's memory and the driver writes nothing into it.
    fn start_sends(&mut self, ring: &mut Driver) -> Result<(), Error> {
        let mut any = false;
        while (self.tx_head.wrapping_sub(self.tx_tail) as usize) < TX_COUNT {
            let Some(s) = ring.next_send()? else { break };
            let i = self.tx_head as usize % TX_COUNT;
            let addr = self.area_bus + ring.layout().frame_offset(s.slot) as u64;
            self.tx_slot[i] = Some(s.slot);
            self.put_desc(TX_AT, i, desc::OWN | desc::FIRST | desc::LAST | u32::from(s.len), addr);
            self.tx_head = self.tx_head.wrapping_add(1);
            any = true;
        }
        if any {
            self.regs.write8(reg::TPPOLL, reg::TPPOLL_NPQ);
        }
        Ok(())
    }

    /// Gives the chip empty slots to receive into: first any it gave back with a bad frame,
    /// then those the service lent.
    fn give_buffers(&mut self, ring: &mut Driver) -> Result<(), Error> {
        while (self.rx_fill.wrapping_sub(self.rx_next) as usize) < RX_COUNT {
            let slot = match self.spare.pop() {
                Some(s) => s,
                None => match ring.next_empty()? {
                    Some(s) => s,
                    None => break,
                },
            };
            let i = self.rx_fill as usize % RX_COUNT;
            let addr = self.area_bus + ring.layout().frame_offset(slot) as u64;
            self.rx_slot[i] = Some(slot);
            self.put_desc(RX_AT, i, desc::OWN | RX_BUFFER as u32, addr);
            self.rx_fill = self.rx_fill.wrapping_add(1);
        }
        Ok(())
    }
}

/// The chip's PHY as the patch sees it.
struct PhyPort<'a, R: Registers, M: Registers, H: Host> {
    chip: &'a Chip<R, M>,
    host: &'a mut H,
}

impl<R: Registers, M: Registers, H: Host> patch::Phy for PhyPort<'_, R, M, H> {
    fn read(&mut self, reg: u8) -> Result<u16, patch::RunError> {
        self.chip.phy_read(reg, self.host).map_err(|_| patch::RunError::Phy)
    }
    fn write(&mut self, reg: u8, value: u16) -> Result<(), patch::RunError> {
        self.chip.phy_write(reg, value, self.host).map_err(|_| patch::RunError::Phy)
    }
    fn delay_ms(&mut self, ms: u16) {
        self.host.wait_us(u64::from(ms) * 1000);
    }
}
