// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! SATA disks through an AHCI controller (AHCI 1.3.1; docs/design/0030-usb-devices-and-disks.md,
//! section 4).
//!
//! **AHCI** is how SATA controllers have presented themselves since about 2006: a block of
//! memory-mapped registers (the controller's BAR 5), shared ones first and then one block for
//! each of up to 32 **ports**, one disk each. A command is given to a port by writing it into
//! memory the controller reads by **DMA** (direct memory access: the device reads and writes
//! RAM itself, without the processor): a *command list* of up to 32 headers, each pointing at
//! a *command table* holding the ATA command and the list of memory pieces to move data to or
//! from. The driver sets a bit in the port's "command issue" register, and the controller
//! clears it when the command is done. The controller also copies what the disk sends back
//! (its status, its "signature") into a *received area* the driver gives each port.
//!
//! This crate uses one command at a time per port (slot 0), with one 64 KiB buffer per port,
//! copied in and out as `virtio-blk` does. It reaches the hardware only through
//! [`pbr_devices::regs::Registers`] and waits only through [`Clock`], so the host tests run it
//! against a software controller that can lie, stall and fail (`model.rs`). Everything the
//! controller or the disk says is checked before it is used.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod identify;
#[cfg(test)]
mod model;
#[cfg(test)]
mod tests;

use alloc::vec::Vec;
use identify::{IdentifyError, Identity};
use pbr_devices::regs::Registers;

/// Bytes in a sector.
pub const SECTOR: usize = 512;
/// The most sectors in one request (64 KiB, what `pbr.block` carries).
pub const MAX_SECTORS: u32 = 128;
/// The most ports this crate drives (what fits in [`DMA_NEEDED`]).
pub const MAX_PORTS: usize = 30;

/// Where each port's things are in its share of the DMA memory. The buffer comes first so it
/// is page-aligned; the command list must be aligned to 1 KiB, the received area to 256 bytes
/// and the command table to 128.
const BUFFER_AT: usize = 0;
const BUFFER_SIZE: usize = SECTOR * MAX_SECTORS as usize;
const LIST_AT: usize = BUFFER_SIZE;
const RECEIVED_AT: usize = LIST_AT + 1024;
const TABLE_AT: usize = RECEIVED_AT + 256;
/// One port's share: the above, rounded up to a whole KiB so the next port's list is aligned.
const PORT_AREA: usize = 66 * 1024;
/// The DMA memory a controller with [`MAX_PORTS`] disks needs (the manifest asks for 2 MiB).
pub const DMA_NEEDED: usize = PORT_AREA * MAX_PORTS;

/// The shared registers.
mod ghc {
    pub const CAP: usize = 0x00;
    pub const GHC: usize = 0x04;
    pub const IS: usize = 0x08;
    pub const PI: usize = 0x0C;
    pub const CAP2: usize = 0x24;
    pub const BOHC: usize = 0x28;

    /// CAP: the controller can reach memory above 4 GiB.
    pub const CAP_S64A: u32 = 1 << 31;
    /// CAP: ports must be told to spin their disks up.
    pub const CAP_SSS: u32 = 1 << 27;
    /// GHC: reset the controller.
    pub const GHC_HR: u32 = 1 << 0;
    /// GHC: interrupts on.
    pub const GHC_IE: u32 = 1 << 1;
    /// GHC: AHCI mode (rather than the old IDE-compatible one).
    pub const GHC_AE: u32 = 1 << 31;
    /// CAP2: the firmware hand-over is supported.
    pub const CAP2_BOH: u32 = 1 << 0;
    /// BOHC: the firmware owns the controller; the system wants it; the firmware is busy.
    pub const BOHC_BOS: u32 = 1 << 0;
    pub const BOHC_OOS: u32 = 1 << 1;
    pub const BOHC_BB: u32 = 1 << 4;
}

/// A port's registers, at `0x100 + 0x80 * port`.
mod px {
    pub const CLB: usize = 0x00;
    pub const CLBU: usize = 0x04;
    pub const FB: usize = 0x08;
    pub const FBU: usize = 0x0C;
    pub const IS: usize = 0x10;
    pub const IE: usize = 0x14;
    pub const CMD: usize = 0x18;
    pub const TFD: usize = 0x20;
    pub const SIG: usize = 0x24;
    pub const SSTS: usize = 0x28;
    pub const SCTL: usize = 0x2C;
    pub const SERR: usize = 0x30;
    pub const CI: usize = 0x38;

    /// CMD: start the command engine; spin up; take received information; the engines'
    /// "running" bits.
    pub const CMD_ST: u32 = 1 << 0;
    pub const CMD_SUD: u32 = 1 << 1;
    pub const CMD_FRE: u32 = 1 << 4;
    pub const CMD_FR: u32 = 1 << 14;
    pub const CMD_CR: u32 = 1 << 15;

    /// TFD: the disk's status byte: error, data request, busy.
    pub const TFD_ERR: u32 = 1 << 0;
    pub const TFD_DRQ: u32 = 1 << 3;
    pub const TFD_BSY: u32 = 1 << 7;

    /// IS: a register answer arrived (a command finished).
    pub const IS_DHRS: u32 = 1 << 0;
    /// IS: the errors: task file, host bus fatal, host bus data, interface fatal.
    pub const IS_ERRORS: u32 = (1 << 30) | (1 << 29) | (1 << 28) | (1 << 27);

    /// SSTS: what the link says (bits 0 to 3): 3 is "a device is there and talking".
    pub const DET_MASK: u32 = 0xF;
    pub const DET_ESTABLISHED: u32 = 3;
}

const PORTS_AT: usize = 0x100;
const PORT_REGS: usize = 0x80;

/// The signatures a port's device gives (`PxSIG`).
mod sig {
    pub const ATA: u32 = 0x0000_0101;
    pub const ATAPI: u32 = 0xEB14_0101;
    pub const ENCLOSURE: u32 = 0xC33C_0101;
    pub const PORT_MULTIPLIER: u32 = 0x9669_0101;
}

/// ATA commands.
mod ata {
    pub const IDENTIFY: u8 = 0xEC;
    pub const READ_DMA_EXT: u8 = 0x25;
    pub const WRITE_DMA_EXT: u8 = 0x35;
    pub const FLUSH_CACHE_EXT: u8 = 0xEA;
}

/// Time limits, in milliseconds.
mod limit {
    /// The firmware hand-over.
    pub const HANDOVER: u64 = 2_000;
    /// The controller's reset.
    pub const RESET: u64 = 1_000;
    /// A command engine stopping.
    pub const ENGINE: u64 = 500;
    /// A link coming up after spin-up or a link reset.
    pub const LINK: u64 = 100;
    /// A disk becoming ready (it may be spinning up).
    pub const READY: u64 = 10_000;
    /// One command.
    pub const COMMAND: u64 = 30_000;
}

/// How the crate waits. The driver's waits sleep until the controller's interrupt or the time
/// given, whichever is first; the tests' move a fake clock on.
pub trait Clock {
    /// Milliseconds since some fixed moment.
    fn now_ms(&mut self) -> u64;
    /// Waits about `ms` milliseconds, or less if something happens.
    fn wait(&mut self, ms: u64);
}

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The controller didn't finish resetting.
    Reset,
    /// The DMA memory is too small, unaligned, or out of the controller's reach.
    DmaMemory,
    /// The register block is too small for the ports the controller says it has.
    Registers,
    /// The request isn't on the disk.
    OutOfRange,
    /// The request is empty, too big or not whole sectors.
    BadArgument,
    /// The disk failed the command.
    Device,
    /// The command didn't finish in time.
    Timeout,
    /// The controller's answer is impossible (more bytes moved than asked for).
    Lied,
    /// The port couldn't be brought back after an error: every request fails.
    Broken,
    /// No such disk.
    NoSuchDisk,
}

/// Why a port with something on it isn't used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skipped {
    /// A CD or DVD drive.
    Atapi,
    /// A port multiplier (several disks behind one port: not in M7).
    PortMultiplier,
    /// An enclosure management bridge.
    Enclosure,
    /// A signature nobody knows.
    Unknown(u32),
    /// The command engine wouldn't stop, so the port can't be set up safely.
    Stuck,
    /// The disk stayed busy.
    NotReady,
    /// `IDENTIFY DEVICE` failed.
    NoAnswer,
    /// Its answer can't be used.
    Identify(IdentifyError),
    /// More disks than [`MAX_PORTS`].
    TooMany,
}

/// A disk on a port.
#[derive(Debug)]
pub struct Disk {
    /// The port's number (0 to 31).
    pub port: u8,
    /// What it said about itself.
    pub identity: Identity,
    /// Which share of the DMA memory is its.
    area: usize,
    /// Recovery after an error failed: requests fail at once.
    broken: bool,
}

/// What [`Controller::start`] found: the disks, and the ports with something on them that
/// isn't used, and why.
#[derive(Debug)]
pub struct Found {
    /// Ports with a device that isn't used.
    pub skipped: Vec<(u8, Skipped)>,
    /// The firmware didn't let go of the controller in time (it was taken anyway).
    pub handover_late: bool,
}

/// A controller, started.
pub struct Controller<R: Registers, M: Registers> {
    regs: R,
    dma: M,
    bus: u64,
    disks: Vec<Disk>,
}

/// Waits until `done` is true, or `ms` milliseconds have passed; true if it became true.
fn wait_for(clock: &mut impl Clock, ms: u64, mut done: impl FnMut() -> bool) -> bool {
    let end = clock.now_ms().saturating_add(ms);
    loop {
        if done() {
            return true;
        }
        if clock.now_ms() >= end {
            return done();
        }
        clock.wait(1);
    }
}

impl<R: Registers, M: Registers> Controller<R, M> {
    /// Takes the controller from the firmware, resets it, and sets up every port with a disk
    /// on it, asking each disk what it is (note 0030, section 4, steps 1 to 4). `bus` is the
    /// address the controller knows the DMA memory's first byte by.
    pub fn start(
        regs: R,
        dma: M,
        bus: u64,
        clock: &mut impl Clock,
    ) -> Result<(Self, Found), Error> {
        if regs.len() < PORTS_AT || dma.len() < PORT_AREA || !bus.is_multiple_of(4096) {
            return Err(if regs.len() < PORTS_AT { Error::Registers } else { Error::DmaMemory });
        }
        let mut found = Found { skipped: Vec::new(), handover_late: false };

        // 1. The hand-over: ask for the controller, and wait for the firmware to let go.
        if regs.read32(ghc::CAP2) & ghc::CAP2_BOH != 0 {
            let bohc = regs.read32(ghc::BOHC);
            regs.write32(ghc::BOHC, bohc | ghc::BOHC_OOS);
            found.handover_late = !wait_for(clock, limit::HANDOVER, || {
                regs.read32(ghc::BOHC) & (ghc::BOHC_BOS | ghc::BOHC_BB) == 0
            });
        }

        // 2. AHCI mode, reset, AHCI mode again (a reset clears it). Some firmware sets
        // registers that a reset clears (which ports exist, staggered spin-up), so they are
        // read first and written back, as Linux does; on most controllers they are read-only
        // and the writes do nothing.
        let cap = regs.read32(ghc::CAP);
        let pi = regs.read32(ghc::PI);
        regs.write32(ghc::GHC, regs.read32(ghc::GHC) | ghc::GHC_AE);
        regs.write32(ghc::GHC, regs.read32(ghc::GHC) | ghc::GHC_HR);
        if !wait_for(clock, limit::RESET, || regs.read32(ghc::GHC) & ghc::GHC_HR == 0) {
            return Err(Error::Reset);
        }
        regs.write32(ghc::GHC, ghc::GHC_AE);
        regs.write32(ghc::CAP, cap);
        regs.write32(ghc::PI, pi);
        let cap = regs.read32(ghc::CAP);
        let pi = match regs.read32(ghc::PI) {
            0 => pi,
            p => p,
        };

        // The controller must reach every byte of the DMA memory.
        let end = bus.checked_add(dma.len() as u64).ok_or(Error::DmaMemory)?;
        if cap & ghc::CAP_S64A == 0 && end > 1 << 32 {
            return Err(Error::DmaMemory);
        }
        // The register block must hold every port that exists.
        let last = 31 - pi.leading_zeros().min(31) as usize;
        if pi != 0 && regs.len() < PORTS_AT + PORT_REGS * (last + 1) {
            return Err(Error::Registers);
        }

        let mut c = Controller { regs, dma, bus, disks: Vec::new() };
        // 3 and 4. Each port that exists, in order.
        for port in (0..32u8).filter(|p| pi & (1 << p) != 0) {
            let area = c.disks.len();
            match c.start_port(port, area, cap, clock) {
                Ok(Some(identity)) => {
                    c.disks.push(Disk { port, identity, area, broken: false });
                }
                Ok(None) => {} // nothing there
                Err(why) => {
                    c.stop_port(port, clock);
                    found.skipped.push((port, why));
                }
            }
        }
        c.clear_interrupts();
        c.regs.write32(ghc::GHC, ghc::GHC_AE | ghc::GHC_IE);
        Ok((c, found))
    }

    /// The disks found.
    pub fn disks(&self) -> &[Disk] {
        &self.disks
    }

    fn port_at(port: u8, reg: usize) -> usize {
        PORTS_AT + PORT_REGS * usize::from(port) + reg
    }

    fn read_port(&self, port: u8, reg: usize) -> u32 {
        self.regs.read32(Self::port_at(port, reg))
    }

    fn write_port(&self, port: u8, reg: usize, value: u32) {
        self.regs.write32(Self::port_at(port, reg), value)
    }

    /// Stops a port's command engine and its taking of received information. False if it
    /// wouldn't stop.
    fn stop_port(&self, port: u8, clock: &mut impl Clock) -> bool {
        let cmd = self.read_port(port, px::CMD);
        self.write_port(port, px::CMD, cmd & !px::CMD_ST);
        let engine =
            wait_for(clock, limit::ENGINE, || self.read_port(port, px::CMD) & px::CMD_CR == 0);
        let cmd = self.read_port(port, px::CMD);
        self.write_port(port, px::CMD, cmd & !px::CMD_FRE);
        let received =
            wait_for(clock, limit::ENGINE, || self.read_port(port, px::CMD) & px::CMD_FR == 0);
        engine && received
    }

    /// The disk's status is neither busy nor asking for data.
    fn idle(&self, port: u8) -> bool {
        self.read_port(port, px::TFD) & (px::TFD_BSY | px::TFD_DRQ) == 0
    }

    /// Sets a port up, and if a disk is there asks it what it is. `Ok(None)`: nothing there.
    fn start_port(
        &mut self,
        port: u8,
        area: usize,
        cap: u32,
        clock: &mut impl Clock,
    ) -> Result<Option<Identity>, Skipped> {
        if !self.stop_port(port, clock) {
            return Err(Skipped::Stuck);
        }
        // Is anything there? (Before the DMA memory is given: a port with nothing on it gets
        // none, so ports beyond the 30th matter only if they have disks.)
        let mut cmd = self.read_port(port, px::CMD);
        if cap & ghc::CAP_SSS != 0 {
            cmd |= px::CMD_SUD;
            self.write_port(port, px::CMD, cmd);
        }
        let linked = |c: &Self| c.read_port(port, px::SSTS) & px::DET_MASK == px::DET_ESTABLISHED;
        if !wait_for(clock, limit::LINK, || linked(self)) {
            return Ok(None);
        }
        if area >= MAX_PORTS || (area + 1) * PORT_AREA > self.dma.len() {
            return Err(Skipped::TooMany);
        }
        let base = self.bus + (area * PORT_AREA) as u64;
        let (list, received) = (base + LIST_AT as u64, base + RECEIVED_AT as u64);
        self.write_port(port, px::CLB, list as u32);
        self.write_port(port, px::CLBU, (list >> 32) as u32);
        self.write_port(port, px::FB, received as u32);
        self.write_port(port, px::FBU, (received >> 32) as u32);
        // Clear the link's error bits and any interrupt left over (both are cleared by writing
        // ones).
        self.write_port(port, px::SERR, u32::MAX);
        self.write_port(port, px::IS, u32::MAX);
        self.write_port(port, px::CMD, self.read_port(port, px::CMD) | px::CMD_FRE);

        if !wait_for(clock, limit::READY, || self.idle(port)) {
            return Err(Skipped::NotReady);
        }
        match self.read_port(port, px::SIG) {
            sig::ATA => {}
            sig::ATAPI => return Err(Skipped::Atapi),
            sig::PORT_MULTIPLIER => return Err(Skipped::PortMultiplier),
            sig::ENCLOSURE => return Err(Skipped::Enclosure),
            other => return Err(Skipped::Unknown(other)),
        }
        self.write_port(port, px::SERR, u32::MAX);
        self.write_port(port, px::IE, px::IS_DHRS | px::IS_ERRORS);
        self.write_port(port, px::CMD, self.read_port(port, px::CMD) | px::CMD_ST);

        let fis = command_fis(ata::IDENTIFY, 0, 0);
        if self.issue(port, area, &fis, identify::SIZE, false, clock).is_err() {
            return Err(Skipped::NoAnswer);
        }
        let mut answer = [0u8; identify::SIZE];
        self.dma.read_bytes(area * PORT_AREA + BUFFER_AT, &mut answer);
        identify::parse(&answer).map(Some).map_err(Skipped::Identify)
    }

    /// Gives a port one command in slot 0 and waits for it. `bytes` of data move between the
    /// disk and the port's buffer (`write`: from the buffer to the disk).
    fn issue(
        &mut self,
        port: u8,
        area: usize,
        fis: &[u8; 20],
        bytes: usize,
        write: bool,
        clock: &mut impl Clock,
    ) -> Result<(), Error> {
        if self.read_port(port, px::CI) & 1 != 0 {
            return Err(Error::Lied); // slot 0 is ours, and nothing should be in it
        }
        let at = area * PORT_AREA;
        let table = self.bus + (at + TABLE_AT) as u64;
        // The command header: the command's length in dwords (5), whether it writes, and how
        // many pieces of memory it moves data through (one: the buffer, or none).
        let pieces = u32::from(bytes != 0);
        let header = 5 | (u32::from(write) << 6) | (pieces << 16);
        self.dma.write32(at + LIST_AT, header);
        self.dma.write32(at + LIST_AT + 4, 0); // bytes moved, which the controller fills in
        self.dma.write32(at + LIST_AT + 8, table as u32);
        self.dma.write32(at + LIST_AT + 12, (table >> 32) as u32);
        // The command table: the command itself, then the one piece of memory.
        self.dma.write_bytes(at + TABLE_AT, &[0u8; 0x80]);
        self.dma.write_bytes(at + TABLE_AT, fis);
        if bytes != 0 {
            let buffer = self.bus + (at + BUFFER_AT) as u64;
            self.dma.write32(at + TABLE_AT + 0x80, buffer as u32);
            self.dma.write32(at + TABLE_AT + 0x84, (buffer >> 32) as u32);
            self.dma.write32(at + TABLE_AT + 0x88, 0);
            // The byte count less one (bit 31 would ask for an interrupt for this piece
            // alone; the command's own is enough).
            self.dma.write32(at + TABLE_AT + 0x8C, (bytes - 1) as u32);
        }
        self.write_port(port, px::IS, u32::MAX);
        self.write_port(port, px::CI, 1);

        let end = clock.now_ms().saturating_add(limit::COMMAND);
        let outcome = loop {
            let is = self.read_port(port, px::IS);
            if is & px::IS_ERRORS != 0 {
                break Err(Error::Device);
            }
            if self.read_port(port, px::CI) & 1 == 0 {
                break if self.read_port(port, px::TFD) & px::TFD_ERR != 0 {
                    Err(Error::Device)
                } else {
                    Ok(())
                };
            }
            if clock.now_ms() >= end {
                break Err(Error::Timeout);
            }
            clock.wait(10);
        };
        self.write_port(port, px::IS, u32::MAX);
        self.regs.write32(ghc::IS, 1 << port);
        if outcome.is_ok() {
            let moved = self.dma.read32(at + LIST_AT + 4) as usize;
            if moved > bytes {
                return Err(Error::Lied);
            }
        }
        outcome
    }

    /// After an error: stops the port, clears its errors, resets the link if the disk is
    /// stuck, and starts it again. False if it couldn't be brought back.
    fn recover(&mut self, port: u8, clock: &mut impl Clock) -> bool {
        let stopped = self.stop_port(port, clock);
        self.write_port(port, px::SERR, u32::MAX);
        self.write_port(port, px::IS, u32::MAX);
        if !stopped {
            return false;
        }
        self.write_port(port, px::CMD, self.read_port(port, px::CMD) | px::CMD_FRE);
        if !self.idle(port) {
            // A link reset: DET = 1 for at least a millisecond, then 0.
            let sctl = self.read_port(port, px::SCTL) & !px::DET_MASK;
            self.write_port(port, px::SCTL, sctl | 1);
            clock.wait(2);
            self.write_port(port, px::SCTL, sctl);
            let linked = |c: &Self| {
                c.read_port(port, px::SSTS) & px::DET_MASK == px::DET_ESTABLISHED && c.idle(port)
            };
            if !wait_for(clock, limit::READY, || linked(self)) {
                return false;
            }
            self.write_port(port, px::SERR, u32::MAX);
        }
        self.write_port(port, px::CMD, self.read_port(port, px::CMD) | px::CMD_ST);
        true
    }

    /// Runs a command on disk `i`, recovering the port if it fails.
    fn run(
        &mut self,
        i: usize,
        fis: &[u8; 20],
        bytes: usize,
        write: bool,
        clock: &mut impl Clock,
    ) -> Result<(), Error> {
        let d = self.disks.get(i).ok_or(Error::NoSuchDisk)?;
        if d.broken {
            return Err(Error::Broken);
        }
        let (port, area) = (d.port, d.area);
        let r = self.issue(port, area, fis, bytes, write, clock);
        if r.is_err() && !self.recover(port, clock) {
            self.disks[i].broken = true;
        }
        r
    }

    /// Checks a request against disk `i`'s size.
    fn check(&self, i: usize, sector: u64, count: u32) -> Result<usize, Error> {
        let d = self.disks.get(i).ok_or(Error::NoSuchDisk)?;
        if count == 0 || count > MAX_SECTORS {
            return Err(Error::BadArgument);
        }
        match sector.checked_add(u64::from(count)) {
            Some(end) if end <= d.identity.sectors => Ok(count as usize * SECTOR),
            _ => Err(Error::OutOfRange),
        }
    }

    /// Reads `out.len()` bytes (whole sectors, at most 64 KiB) from `sector` of disk `i`.
    pub fn read(
        &mut self,
        i: usize,
        sector: u64,
        out: &mut [u8],
        clock: &mut impl Clock,
    ) -> Result<(), Error> {
        if !out.len().is_multiple_of(SECTOR) {
            return Err(Error::BadArgument);
        }
        let count = (out.len() / SECTOR) as u32;
        let bytes = self.check(i, sector, count)?;
        self.run(i, &command_fis(ata::READ_DMA_EXT, sector, count as u16), bytes, false, clock)?;
        let at = self.disks[i].area * PORT_AREA + BUFFER_AT;
        self.dma.read_bytes(at, out);
        Ok(())
    }

    /// Writes `data` (whole sectors, at most 64 KiB) to disk `i` from `sector`.
    pub fn write(
        &mut self,
        i: usize,
        sector: u64,
        data: &[u8],
        clock: &mut impl Clock,
    ) -> Result<(), Error> {
        if !data.len().is_multiple_of(SECTOR) {
            return Err(Error::BadArgument);
        }
        let count = (data.len() / SECTOR) as u32;
        let bytes = self.check(i, sector, count)?;
        let at = self.disks[i].area * PORT_AREA + BUFFER_AT;
        self.dma.write_bytes(at, data);
        self.run(i, &command_fis(ata::WRITE_DMA_EXT, sector, count as u16), bytes, true, clock)
    }

    /// Asks disk `i` to put everything it has cached onto the medium.
    pub fn flush(&mut self, i: usize, clock: &mut impl Clock) -> Result<(), Error> {
        self.run(i, &command_fis(ata::FLUSH_CACHE_EXT, 0, 0), 0, false, clock)
    }

    /// Clears every port's interrupt bits and the controller's summary of them. The driver
    /// calls it after an interrupt with no command waiting.
    pub fn clear_interrupts(&self) {
        for d in &self.disks {
            self.write_port(d.port, px::IS, u32::MAX);
        }
        self.regs.write32(ghc::IS, u32::MAX);
    }

    /// Stops every port and turns interrupts off, before the driver ends.
    pub fn stop(&mut self, clock: &mut impl Clock) {
        self.regs.write32(ghc::GHC, ghc::GHC_AE);
        for d in &self.disks {
            self.stop_port(d.port, clock);
        }
    }
}

/// A "register, host to device" frame (type 0x27) carrying an ATA command with a 48-bit sector
/// number and a sector count, in the layout SATA defines: 20 bytes.
fn command_fis(command: u8, sector: u64, count: u16) -> [u8; 20] {
    let l = sector.to_le_bytes();
    let c = count.to_le_bytes();
    let mut f = [0u8; 20];
    f[0] = 0x27;
    f[1] = 0x80; // this frame carries a command
    f[2] = command;
    f[4..7].copy_from_slice(&l[0..3]);
    f[7] = 0x40; // the sector is a number (LBA), not a cylinder, head and sector
    f[8..11].copy_from_slice(&l[3..6]);
    f[12..14].copy_from_slice(&c);
    f
}
