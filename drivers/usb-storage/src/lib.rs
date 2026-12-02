// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The USB mass-storage logic (docs/design/0030-usb-devices-and-disks.md, section 3): the
//! **bulk-only transport** and the **SCSI** commands a stick, card reader or USB disk needs.
//!
//! Some background for a reader new to this. A USB "stick" speaks SCSI, the command language
//! of disks, wrapped in the **bulk-only transport** ("BOT"). Each command is three steps on the
//! interface's two **bulk endpoints** (one-way pipes on the device, one in each direction):
//! 1. the host sends a 31-byte **command block wrapper** (CBW): a signature, a **tag** (a
//!    number the host picks, so the answer can be matched to the question), how much data will
//!    move and in which direction, and the SCSI **command descriptor block** (CDB), the
//!    command itself;
//! 2. the data, if any, in the direction the CBW said;
//! 3. the device sends a 13-byte **command status wrapper** (CSW): a signature, the same tag,
//!    the **residue** (how much of the promised data was *not* moved) and a status: passed,
//!    failed, or "phase error" (the device has lost track of the protocol).
//!
//! When a command *fails* the reason is not in the status: the host asks for it with a second
//! command, `REQUEST SENSE`, whose answer, the **sense data**, holds a **sense key** (not ready,
//! unit attention, data protect, ...) and finer codes. When the two sides have lost track of
//! each other the specification's **reset recovery** puts things right: a class request that
//! resets the device's side of the transport, then clearing the "halt" (stall) state of both
//! endpoints.
//!
//! This crate is written against the small trait [`Usb`], which is what the program has to
//! provide: control transfers, bulk transfers, and the time. The program implements it over the
//! `pbr.usb` capability; the tests implement it with a pretend stick that can lie, stall and be
//! pulled out (`tests.rs`). So all the logic runs, and is tested, on the build computer.
//!
//! Hardware is hostile input (note 0002): every number a stick sends is checked before use, and
//! nothing here panics because of what a device says.

#![cfg_attr(not(test), no_std)]

// `alloc` is Rust's library of growable things (`Vec`, `String`) for programs that have no
// operating system underneath them but are given memory by one.
extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

#[cfg(test)]
mod tests;

/// Bytes in a sector: the only size the storage service supports (note 0015).
pub const SECTOR: u32 = 512;
/// The most one call moves, as `pbr.block` allows: 64 KiB.
pub const MAX_BYTES: u32 = 65_536;
/// The most sectors one call moves.
pub const MAX_SECTORS: u32 = MAX_BYTES / SECTOR;

/// How long a command may take, from its command block to its status (writes to cheap sticks
/// can be slow).
const COMMAND_MS: u64 = 30_000;
/// How long a device may take to become ready, from the first look to giving up.
const READY_MS: u64 = 10_000;
/// How long to wait between asking "ready yet?".
const READY_POLL_MS: u64 = 200;

/// `USBC`, the start of a command block, as the little-endian number its bytes make.
const CBW_SIGNATURE: u32 = 0x4342_5355;
/// `USBS`, the start of a status.
const CSW_SIGNATURE: u32 = 0x5342_5355;
/// Bytes in a command block.
const CBW_LEN: usize = 31;
/// Bytes in a status.
const CSW_LEN: usize = 13;

/// A status: the command passed.
const CSW_PASSED: u8 = 0;
/// A status: the command failed; ask for the sense data.
const CSW_FAILED: u8 = 1;

/// Bulk-only mass storage reset: a class request (type `0x21`: host to device, class, to the
/// interface), no data.
const REQ_RESET: u8 = 0xFF;
/// Get max LUN: a class request (type `0xA1`: device to host, class, to the interface).
const REQ_MAX_LUN: u8 = 0xFE;

/// SCSI operation codes.
mod op {
    pub const TEST_UNIT_READY: u8 = 0x00;
    pub const REQUEST_SENSE: u8 = 0x03;
    pub const INQUIRY: u8 = 0x12;
    pub const MODE_SENSE_6: u8 = 0x1A;
    pub const READ_CAPACITY_10: u8 = 0x25;
    pub const READ_10: u8 = 0x28;
    pub const WRITE_10: u8 = 0x2A;
    pub const SYNCHRONIZE_CACHE_10: u8 = 0x35;
    pub const READ_16: u8 = 0x88;
    pub const WRITE_16: u8 = 0x8A;
    /// `READ CAPACITY (16)` is a service action of this code (`0x10`).
    pub const SERVICE_ACTION_IN_16: u8 = 0x9E;
}

/// Why a transfer through `pbr.usb` failed, as far as this crate needs to tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbFail {
    /// The device was unplugged, or the capability to it stopped working.
    Gone,
    /// The endpoint answered with a STALL (a refusal; the endpoint is "halted" until
    /// [`Usb::clear_halt`]).
    Stalled,
    /// No answer within the time given.
    TimedOut,
    /// Any other failure: a bus error, too much data, a bad argument.
    Other,
}

/// What this crate needs from the USB side. The program implements it with `pbr.usb` calls; the
/// tests with a pretend stick.
///
/// A **trait** is Rust's way of naming what a type can do; the functions below are *generic*
/// over any type that implements it (`<U: Usb>`), so the same code runs against both.
pub trait Usb {
    /// A control transfer on endpoint 0 that sends `data` (empty for none).
    fn control_out(
        &mut self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        data: &[u8],
    ) -> Result<(), UsbFail>;
    /// A control transfer on endpoint 0 that reads up to `len` bytes.
    fn control_in(
        &mut self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        len: u16,
    ) -> Result<Vec<u8>, UsbFail>;
    /// Sends `data` on a bulk OUT endpoint; answers how many bytes the device took.
    fn bulk_out(&mut self, endpoint: u8, data: &[u8], timeout_ms: u32) -> Result<u32, UsbFail>;
    /// Receives up to `max` bytes from a bulk IN endpoint.
    fn bulk_in(&mut self, endpoint: u8, max: u32, timeout_ms: u32) -> Result<Vec<u8>, UsbFail>;
    /// Clears a halted endpoint (and the host's side of it).
    fn clear_halt(&mut self, endpoint: u8) -> Result<(), UsbFail>;
    /// Waits `ms` milliseconds. (Through the trait so that tests can pretend.)
    fn sleep_ms(&mut self, ms: u64);
    /// A clock in milliseconds that only goes forward.
    fn now_ms(&mut self) -> u64;
}

/// What goes wrong with a request, in the terms `pbr.block` answers with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The sectors are not all on the disk.
    OutOfRange,
    /// The disk is write-protected.
    ReadOnly,
    /// The disk failed the request, or answered nonsense.
    DeviceError,
    /// The request was empty, too big, or not a whole number of sectors.
    BadArgument,
    /// The device has been unplugged (or the connection to it lost).
    Gone,
}

/// Why [`Disk::start`] did not produce a disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    /// The device is fine but is not something this driver serves (a CD drive, a disk with
    /// 2048-byte sectors): the device manager is told, and lists it as unclaimed.
    Declined(String),
    /// The device could not be started.
    Failed(Error),
}

/// Where the interface's bulk endpoints are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Endpoints {
    /// The interface's number, which class requests are addressed to.
    pub interface: u8,
    /// The bulk IN endpoint's address (the top bit is set: it means "device to host").
    pub bulk_in: u8,
    /// The bulk OUT endpoint's address.
    pub bulk_out: u8,
}

/// Walks an interface's descriptors (the bytes `describe` returns, each descriptor starting
/// with its length and type) for the interface number and its first bulk IN and bulk OUT
/// endpoints. `None` if either endpoint is missing.
///
/// The bytes come from a device that may be broken, so a length that is zero or runs past the
/// end simply ends the walk. Endpoints after a second interface descriptor (an alternate
/// setting, or the next interface) are not looked at.
pub fn find_endpoints(bytes: &[u8]) -> Option<Endpoints> {
    const INTERFACE: u8 = 4;
    const ENDPOINT: u8 = 5;
    let (mut number, mut bulk_in, mut bulk_out) = (None, None, None);
    let mut rest = bytes;
    // `while let` repeats as long as the pattern matches: here, while at least two bytes
    // (a length and a type) remain.
    while let [len, kind, ..] = rest {
        let len = usize::from(*len);
        let Some(this) = rest.get(..len).filter(|_| len >= 2) else { break };
        match *kind {
            // bLength, bDescriptorType, bInterfaceNumber, ...
            INTERFACE => {
                if number.is_some() {
                    break;
                }
                number = this.get(2).copied();
            }
            // bLength, bDescriptorType, bEndpointAddress, bmAttributes (low two bits: the
            // transfer type, 2 for bulk), ...
            ENDPOINT => {
                if let (Some(&addr), Some(&attrs)) = (this.get(2), this.get(3))
                    && attrs & 3 == 2
                {
                    let slot = if addr & 0x80 != 0 { &mut bulk_in } else { &mut bulk_out };
                    slot.get_or_insert(addr);
                }
            }
            _ => {}
        }
        rest = &rest[len..];
    }
    Some(Endpoints { interface: number?, bulk_in: bulk_in?, bulk_out: bulk_out? })
}

/// What a command's data step is.
enum Data<'a> {
    /// None.
    None,
    /// `len` bytes from the device. With `exact`, a passed command that moved fewer is a
    /// protocol error (a read must give all it was asked for).
    In { len: u32, exact: bool },
    /// These bytes to the device.
    Out(&'a [u8]),
}

/// What went wrong with one try of a command, below the level of SCSI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    /// The device has gone.
    Gone,
    /// The transport is out of step: a stall on the command block, a bad status, a time limit.
    /// Fixed by reset recovery.
    Phase,
}

impl From<UsbFail> for Fault {
    fn from(f: UsbFail) -> Fault {
        match f {
            UsbFail::Gone => Fault::Gone,
            _ => Fault::Phase,
        }
    }
}

/// How a command that reached its status ended.
enum Status {
    Passed,
    Failed,
}

/// What a command moved, and how it ended.
struct Done {
    status: Status,
    data: Vec<u8>,
}

/// What the sense data of a failed command says, boiled down to what is acted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sense {
    /// "Not ready" or "unit attention" (the medium changed, or the device was reset): wait
    /// until `TEST UNIT READY` passes, then try the command again.
    Retry,
    /// "Data protect": the medium is write-protected.
    DataProtect,
    /// "Illegal request": the device refuses the command as it was asked, whatever the
    /// reason it gives (an unknown command, a field in the command block or its parameters).
    Invalid,
    /// Anything else: a medium or hardware error.
    Other,
}

/// Reads the sense key and codes out of `REQUEST SENSE`'s answer. Two layouts exist: "fixed"
/// (response codes `0x70` and `0x71`) and "descriptor" (`0x72` and `0x73`).
fn classify_sense(sense: &[u8]) -> Sense {
    let (key, asc) = match sense.first().map(|b| b & 0x7F) {
        Some(0x70 | 0x71) => (sense.get(2).map(|b| b & 0x0F), sense.get(12).copied()),
        Some(0x72 | 0x73) => (sense.get(1).map(|b| b & 0x0F), sense.get(2).copied()),
        _ => (None, None),
    };
    match (key, asc) {
        // 2: not ready. 6: unit attention.
        (Some(2 | 6), _) => Sense::Retry,
        (Some(7), _) => Sense::DataProtect,
        // 5: illegal request, whatever the additional sense code: 0x20 is "invalid command
        // operation code" and 0x24 "invalid field in CDB", but a stick on Roxy answers
        // `SYNCHRONIZE CACHE` with 0x26, "invalid field in parameter list". Linux, too, takes
        // any illegal request to that command as a device with no cache to flush.
        (Some(5), _) => Sense::Invalid,
        _ => Sense::Other,
    }
}

/// Makes a printable name of the fixed-width, space-padded ASCII a SCSI device reports:
/// anything unprintable becomes a space.
fn text(bytes: &[u8]) -> String {
    let s: String = bytes
        .iter()
        .map(|&b| if (0x20..0x7F).contains(&b) { char::from(b) } else { ' ' })
        .collect();
    String::from(s.trim())
}

/// Reads a big-endian number (SCSI puts the most significant byte first) from `bytes`.
fn be32(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?))
}

/// The same, 64 bits.
fn be64(bytes: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(bytes.get(..8)?.try_into().ok()?))
}

/// The command descriptor block for reading or writing `count` sectors from `lba`: the
/// 10-byte form while the last sector's number fits in 32 bits, else the 16-byte form.
fn rw_cdb(write: bool, lba: u64, count: u32) -> Vec<u8> {
    let end = lba.saturating_add(u64::from(count));
    if end <= 1 << 32 {
        let code = if write { op::WRITE_10 } else { op::READ_10 };
        let mut cdb = vec![code, 0];
        cdb.extend_from_slice(&(lba as u32).to_be_bytes());
        // Group number, then the 16-bit count, then the control byte.
        cdb.push(0);
        cdb.extend_from_slice(&(count as u16).to_be_bytes());
        cdb.push(0);
        cdb
    } else {
        let code = if write { op::WRITE_16 } else { op::READ_16 };
        let mut cdb = vec![code, 0];
        cdb.extend_from_slice(&lba.to_be_bytes());
        cdb.extend_from_slice(&count.to_be_bytes());
        // Group number, control byte.
        cdb.extend_from_slice(&[0, 0]);
        cdb
    }
}

/// A disk behind a bulk-only mass-storage interface, started and ready to read and write.
///
/// It holds what the device said about itself and the little state the transport needs (the
/// next tag, whether the device has gone). The USB side is passed in to each call rather than
/// kept, so that the program can give it a new connection after the host driver restarts.
#[derive(Debug)]
pub struct Disk {
    ep: Endpoints,
    /// The number given to the next command block.
    tag: u32,
    /// The device is known to be unplugged: every request fails with `Gone`, without trying.
    gone: bool,
    /// The transport may be out of step (the connection was lost mid-command): reset recovery
    /// comes before the next command.
    needs_reset: bool,
    sectors: u64,
    read_only: bool,
    removable: bool,
    vendor: String,
    product: String,
    /// How many logical units the device said it has.
    luns: u32,
    /// What went wrong last, step by step, in words: the errors `pbr.block` answers with are
    /// broad, and a real device's log needs to say which step failed and how.
    fault: String,
}

impl Disk {
    /// Starts the device (note 0030, section 3): asks how many logical units it has, what it
    /// is, waits until it is ready, and asks its size and whether it is write-protected.
    ///
    /// Only the first **logical unit** (LUN 0) is used. A LUN is one of the separate disks a
    /// device may present on one interface; a card reader with several slots has one for each.
    pub fn start<U: Usb>(usb: &mut U, ep: Endpoints) -> Result<Disk, StartError> {
        let mut disk = Disk {
            ep,
            tag: 0,
            gone: false,
            needs_reset: false,
            fault: String::new(),
            sectors: 0,
            read_only: false,
            removable: false,
            vendor: String::new(),
            product: String::new(),
            luns: 1,
        };
        disk.begin(usb)?;
        Ok(disk)
    }

    fn begin<U: Usb>(&mut self, usb: &mut U) -> Result<(), StartError> {
        // 1. GET_MAX_LUN. A device with one unit may stall it, which is no trouble.
        match usb.control_in(0xA1, REQ_MAX_LUN, 0, u16::from(self.ep.interface), 1) {
            Ok(v) => {
                let last = v.first().copied().unwrap_or(0);
                self.luns = u32::from(last) + 1;
            }
            Err(UsbFail::Gone) => return Err(self.lost()),
            Err(_) => {}
        }

        // 2. INQUIRY: what kind of device. Byte 0's low five bits are the peripheral device
        // type (0 is a disk, 5 a CD drive), byte 1's top bit says the medium is removable,
        // then 8 bytes of vendor name and 16 of product name.
        let inquiry = [op::INQUIRY, 0, 0, 0, 36, 0];
        let answer = self
            .command(usb, &inquiry, &Data::In { len: 36, exact: false }, false)
            .map_err(StartError::Failed)?;
        let Some(&first) = answer.first() else {
            return Err(StartError::Failed(Error::DeviceError));
        };
        let kind = first & 0x1F;
        if kind != 0 {
            return Err(StartError::Declined(format!("not a disk (SCSI device type {kind})")));
        }
        self.removable = answer.get(1).is_some_and(|b| b & 0x80 != 0);
        self.vendor = answer.get(8..16).map(text).unwrap_or_default();
        self.product = answer.get(16..32).map(text).unwrap_or_default();

        // 3. Wait until ready.
        let started = usb.now_ms();
        self.wait_ready(usb, started).map_err(StartError::Failed)?;

        // 4. The size. READ CAPACITY (10) answers the last sector's number and the sector
        // size, 4 bytes each; a last sector of 0xFFFFFFFF means "too big for this command".
        let cap10 = [op::READ_CAPACITY_10, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let answer = self
            .command(usb, &cap10, &Data::In { len: 8, exact: true }, false)
            .map_err(StartError::Failed)?;
        let (Some(last), Some(mut block)) = (be32(&answer), answer.get(4..).and_then(be32)) else {
            return Err(StartError::Failed(Error::DeviceError));
        };
        let mut last = u64::from(last);
        if last == 0xFFFF_FFFF {
            // READ CAPACITY (16), a "service action" 0x10 of operation 0x9E; its answer has
            // the last sector in 8 bytes then the sector size in 4. The allocation length (how
            // much the host will take) is bytes 10 to 13.
            let mut cap16 = vec![op::SERVICE_ACTION_IN_16, 0x10];
            cap16.extend_from_slice(&[0; 8]);
            cap16.extend_from_slice(&32u32.to_be_bytes());
            cap16.extend_from_slice(&[0, 0]);
            let answer = self
                .command(usb, &cap16, &Data::In { len: 32, exact: false }, false)
                .map_err(StartError::Failed)?;
            let (Some(l), Some(b)) = (be64(&answer), answer.get(8..).and_then(be32)) else {
                return Err(StartError::Failed(Error::DeviceError));
            };
            last = l;
            block = b;
        }
        if block != SECTOR {
            return Err(StartError::Declined(format!("sectors are {block} bytes, not {SECTOR}")));
        }
        // The count is one more than the last sector's number; a disk claiming 2^64 sectors
        // is lying.
        self.sectors = last.checked_add(1).ok_or(StartError::Failed(Error::DeviceError))?;

        // 5. Write protection. MODE SENSE (6) with all pages (0x3F) and 4 bytes asked for: the
        // header's third byte is the "device-specific parameter", whose top bit is write
        // protect. A device that refuses is taken as writable.
        let mode = [op::MODE_SENSE_6, 0, 0x3F, 0, 4, 0];
        match self.command(usb, &mode, &Data::In { len: 4, exact: false }, false) {
            Ok(h) => self.read_only = h.get(2).is_some_and(|b| b & 0x80 != 0),
            Err(Error::Gone) => return Err(StartError::Failed(Error::Gone)),
            Err(_) => {}
        }
        Ok(())
    }

    /// The error for a device that has gone, remembered.
    fn lost(&mut self) -> StartError {
        self.gone = true;
        StartError::Failed(Error::Gone)
    }

    /// How many sectors the disk has.
    pub fn sectors(&self) -> u64 {
        self.sectors
    }

    /// Whether the disk is write-protected.
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// Whether the medium can be taken out (INQUIRY's removable bit).
    pub fn removable(&self) -> bool {
        self.removable
    }

    /// The vendor name INQUIRY gave, trimmed.
    pub fn vendor(&self) -> &str {
        &self.vendor
    }

    /// The product name INQUIRY gave, trimmed.
    pub fn product(&self) -> &str {
        &self.product
    }

    /// How many logical units the device said it has (only the first is used).
    pub fn logical_units(&self) -> u32 {
        self.luns
    }

    /// Vendor and product together, as a name for people ("USB disk" if the device gave none).
    pub fn model(&self) -> String {
        let name = format!("{} {}", self.vendor, self.product);
        let name = name.trim();
        if name.is_empty() { String::from("USB disk") } else { String::from(name) }
    }

    /// Whether the device has been found to be gone.
    pub fn is_gone(&self) -> bool {
        self.gone
    }

    /// Called when the program has a working connection again after the host driver restarted
    /// (note 0029, section 6): requests are tried again. The command that was under way when
    /// the connection dropped may have left the device mid-transfer, so the next command
    /// begins with reset recovery.
    pub fn revive(&mut self) {
        self.gone = false;
        self.needs_reset = true;
    }

    /// Checks `count` sectors from `sector` are inside the disk and in the limit.
    fn check_range(&self, sector: u64, count: u32) -> Result<(), Error> {
        if count == 0 || count > MAX_SECTORS {
            return Err(Error::BadArgument);
        }
        match sector.checked_add(u64::from(count)) {
            Some(end) if end <= self.sectors => Ok(()),
            _ => Err(Error::OutOfRange),
        }
    }

    /// What went wrong with the last request that failed, in words (empty if none has).
    pub fn fault(&self) -> &str {
        &self.fault
    }

    /// Reads `count` sectors (at most 128, so at most 64 KiB) from `sector`.
    pub fn read<U: Usb>(&mut self, usb: &mut U, sector: u64, count: u32) -> Result<Vec<u8>, Error> {
        if self.gone {
            return Err(Error::Gone);
        }
        self.check_range(sector, count)?;
        let cdb = rw_cdb(false, sector, count);
        let len = count * SECTOR;
        self.command(usb, &cdb, &Data::In { len, exact: true }, false)
    }

    /// Writes whole sectors from `sector`: `data` is a non-empty multiple of the sector size
    /// and at most 64 KiB.
    pub fn write<U: Usb>(&mut self, usb: &mut U, sector: u64, data: &[u8]) -> Result<(), Error> {
        if self.gone {
            return Err(Error::Gone);
        }
        let len = u32::try_from(data.len()).map_err(|_| Error::BadArgument)?;
        if len == 0 || len % SECTOR != 0 {
            return Err(Error::BadArgument);
        }
        let count = len / SECTOR;
        self.check_range(sector, count)?;
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let cdb = rw_cdb(true, sector, count);
        self.command(usb, &cdb, &Data::Out(data), false).map(|_| ())
    }

    /// Does not return until the device says what was written is on the medium
    /// (`SYNCHRONIZE CACHE`). A device that doesn't know the command has no cache to flush, so
    /// that counts as success.
    pub fn flush<U: Usb>(&mut self, usb: &mut U) -> Result<(), Error> {
        if self.gone {
            return Err(Error::Gone);
        }
        let cdb = [op::SYNCHRONIZE_CACHE_10, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        self.command(usb, &cdb, &Data::None, true).map(|_| ())
    }

    /// Runs one SCSI command to its end, as far as SCSI goes: waits out "not ready" and "unit
    /// attention" (up to 10 seconds), and turns the other sense results into errors. Answers
    /// the data received. With `invalid_ok`, a device saying it doesn't know the command is
    /// success with no data.
    fn command<U: Usb>(
        &mut self,
        usb: &mut U,
        cdb: &[u8],
        data: &Data<'_>,
        invalid_ok: bool,
    ) -> Result<Vec<u8>, Error> {
        let started = usb.now_ms();
        loop {
            match self.command_sense(usb, cdb, data)? {
                Ok(d) => return Ok(d),
                Err(Sense::Retry) => self.wait_ready(usb, started)?,
                Err(Sense::DataProtect) => {
                    self.read_only = true;
                    return Err(Error::ReadOnly);
                }
                Err(Sense::Invalid) if invalid_ok => return Ok(Vec::new()),
                Err(_) => return Err(Error::DeviceError),
            }
        }
    }

    /// Asks `TEST UNIT READY` until it passes, for up to 10 seconds from `started`.
    fn wait_ready<U: Usb>(&mut self, usb: &mut U, started: u64) -> Result<(), Error> {
        let cdb = [op::TEST_UNIT_READY, 0, 0, 0, 0, 0];
        loop {
            match self.command_sense(usb, &cdb, &Data::None)? {
                Ok(_) => return Ok(()),
                Err(Sense::Retry) => {}
                Err(_) => return Err(Error::DeviceError),
            }
            if usb.now_ms().saturating_sub(started) >= READY_MS {
                return Err(Error::DeviceError);
            }
            usb.sleep_ms(READY_POLL_MS);
        }
    }

    /// Runs a command and, if it failed, asks why. The outer `Result` is the transport's
    /// (the device gone, or too confused to go on); the inner one is SCSI's: the data, or the
    /// sense.
    fn command_sense<U: Usb>(
        &mut self,
        usb: &mut U,
        cdb: &[u8],
        data: &Data<'_>,
    ) -> Result<Result<Vec<u8>, Sense>, Error> {
        let done = self.run(usb, cdb, data)?;
        match done.status {
            Status::Passed => Ok(Ok(done.data)),
            Status::Failed => {
                let ask = [op::REQUEST_SENSE, 0, 0, 0, 18, 0];
                let sense = self.run(usb, &ask, &Data::In { len: 18, exact: false })?;
                self.fault = match sense.status {
                    Status::Passed => format!("failed; sense {:02x?}", sense.data),
                    Status::Failed => String::from("failed; its sense can't be read"),
                };
                Ok(Err(match sense.status {
                    Status::Passed => classify_sense(&sense.data),
                    // Can't even say why it failed.
                    Status::Failed => Sense::Other,
                }))
            }
        }
    }

    /// Runs a command through the transport, with the recovery the specification asks for: if
    /// the transport is out of step, reset recovery, then one more try; if that fails too,
    /// reset recovery again (so the device is left in order) and `DeviceError`.
    fn run<U: Usb>(&mut self, usb: &mut U, cdb: &[u8], data: &Data<'_>) -> Result<Done, Error> {
        if self.gone {
            return Err(Error::Gone);
        }
        if self.needs_reset {
            self.recover(usb)?;
        }
        for _ in 0..2 {
            match self.transfer(usb, cdb, data) {
                Ok(done) => return Ok(done),
                Err(Fault::Gone) => {
                    self.gone = true;
                    return Err(Error::Gone);
                }
                Err(Fault::Phase) => self.recover(usb)?,
            }
        }
        self.fault.push_str(" (twice, with reset recovery between)");
        Err(Error::DeviceError)
    }

    /// Reset recovery: the bulk-only reset request to the interface, then `clear_halt` on both
    /// endpoints. Only a vanished device is an error here; if the device refuses the reset the
    /// next command will show it.
    fn recover<U: Usb>(&mut self, usb: &mut U) -> Result<(), Error> {
        let mut gone = usb.control_out(0x21, REQ_RESET, 0, u16::from(self.ep.interface), &[])
            == Err(UsbFail::Gone);
        for endpoint in [self.ep.bulk_in, self.ep.bulk_out] {
            gone |= usb.clear_halt(endpoint) == Err(UsbFail::Gone);
        }
        if gone {
            self.gone = true;
            return Err(Error::Gone);
        }
        self.needs_reset = false;
        Ok(())
    }

    /// The time left of the command's 30 seconds, for one transfer's limit; none left is a
    /// transport fault.
    fn budget<U: Usb>(usb: &mut U, deadline: u64) -> Result<u32, Fault> {
        let left = deadline.saturating_sub(usb.now_ms());
        if left == 0 { Err(Fault::Phase) } else { Ok(u32::try_from(left).unwrap_or(u32::MAX)) }
    }

    /// Notes which step of a transfer went wrong, and passes the fault on.
    fn step(&mut self, what: String, fault: Fault) -> Fault {
        self.fault = what;
        fault
    }

    /// One try of a command on the wire: command block, data, status.
    fn transfer<U: Usb>(
        &mut self,
        usb: &mut U,
        cdb: &[u8],
        data: &Data<'_>,
    ) -> Result<Done, Fault> {
        self.tag = self.tag.wrapping_add(1);
        let tag = self.tag;
        let deadline = usb.now_ms().saturating_add(COMMAND_MS);
        let (length, flags) = match data {
            Data::None => (0, 0),
            Data::In { len, .. } => (*len, 0x80),
            Data::Out(d) => (u32::try_from(d.len()).map_err(|_| Fault::Phase)?, 0),
        };

        // 1. The command block: signature, tag, data length, flags (top bit: device to host),
        // LUN (always 0), the CDB's length, and the CDB padded to 16 bytes.
        let mut cbw = [0u8; CBW_LEN];
        cbw[0..4].copy_from_slice(&CBW_SIGNATURE.to_le_bytes());
        cbw[4..8].copy_from_slice(&tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&length.to_le_bytes());
        cbw[12] = flags;
        cbw[13] = 0;
        let n = cdb.len().min(16);
        cbw[14] = n as u8;
        cbw[15..15 + n].copy_from_slice(&cdb[..n]);
        // A stall here is a phase error like any other failure of the command block.
        let limit = Self::budget(usb, deadline)?;
        match usb.bulk_out(self.ep.bulk_out, &cbw, limit) {
            Ok(n) if n as usize == CBW_LEN => {}
            Ok(n) => {
                return Err(
                    self.step(format!("command block: {n} of 31 bytes taken"), Fault::Phase)
                );
            }
            Err(f) => return Err(self.step(format!("command block: {f:?}"), f.into())),
        }

        // 2. The data. A stall in this step needs only `clear_halt` on that endpoint; the
        // status follows as usual.
        let mut received = Vec::new();
        match data {
            Data::None => {}
            Data::In { len, .. } => {
                let limit = Self::budget(usb, deadline)?;
                match usb.bulk_in(self.ep.bulk_in, *len, limit) {
                    Ok(d) if d.len() as u64 <= u64::from(*len) => received = d,
                    // More than was asked for: the device is lying.
                    Ok(d) => {
                        let what = format!("data in: {} bytes for {len}", d.len());
                        return Err(self.step(what, Fault::Phase));
                    }
                    Err(UsbFail::Stalled) => {
                        usb.clear_halt(self.ep.bulk_in).map_err(Fault::from)?;
                    }
                    Err(f) => {
                        return Err(self.step(format!("data in ({len} bytes): {f:?}"), f.into()));
                    }
                }
            }
            Data::Out(d) => {
                let limit = Self::budget(usb, deadline)?;
                match usb.bulk_out(self.ep.bulk_out, d, limit) {
                    Ok(_) => {}
                    Err(UsbFail::Stalled) => {
                        usb.clear_halt(self.ep.bulk_out).map_err(Fault::from)?;
                    }
                    Err(f) => {
                        let what = format!("data out ({} bytes): {f:?}", d.len());
                        return Err(self.step(what, f.into()));
                    }
                }
            }
        }

        // 3. The status. A stall while reading it is cleared and the status read again, once.
        let limit = Self::budget(usb, deadline)?;
        let csw = match usb.bulk_in(self.ep.bulk_in, CSW_LEN as u32, limit) {
            Err(UsbFail::Stalled) => {
                usb.clear_halt(self.ep.bulk_in).map_err(Fault::from)?;
                let limit = Self::budget(usb, deadline)?;
                usb.bulk_in(self.ep.bulk_in, CSW_LEN as u32, limit)
            }
            other => other,
        };
        let csw = match csw {
            Ok(c) => c,
            Err(f) => {
                let what = format!("status, after {} bytes of data: {f:?}", received.len());
                return Err(self.step(what, f.into()));
            }
        };
        // Everything in it is checked: the length, the signature, that it answers this
        // command, a residue no bigger than the data promised, and a status we know.
        let (Some(sig), Some(csw_tag), Some(residue)) =
            (csw.get(0..4), csw.get(4..8), csw.get(8..12))
        else {
            return Err(Fault::Phase);
        };
        let le = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if csw.len() != CSW_LEN
            || le(sig) != CSW_SIGNATURE
            || le(csw_tag) != tag
            || le(residue) > length
        {
            let what = format!("status not understood: {csw:02x?} (tag {tag})");
            return Err(self.step(what, Fault::Phase));
        }
        let residue = le(residue);
        match csw[12] {
            CSW_PASSED => {
                // A passed write moved everything; a passed read that must be whole did too.
                let whole = match data {
                    Data::Out(_) => residue == 0,
                    Data::In { len, exact: true } => received.len() as u64 == u64::from(*len),
                    _ => true,
                };
                if !whole {
                    let what = format!(
                        "passed, but {} of {length} bytes moved (residue {residue})",
                        received.len()
                    );
                    return Err(self.step(what, Fault::Phase));
                }
                Ok(Done { status: Status::Passed, data: received })
            }
            CSW_FAILED => Ok(Done { status: Status::Failed, data: received }),
            // 2 (phase error) and anything else.
            s => Err(self.step(format!("status {s} (residue {residue})"), Fault::Phase)),
        }
    }
}
