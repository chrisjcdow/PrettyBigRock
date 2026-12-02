// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Tests against a pretend stick: one with a real (sparse, in-memory) disk behind it that can
//! also lie about tags and residues, stall, answer "unit attention", take 8 seconds to become
//! ready, and be pulled out mid-transfer. Time is the stick's own counter, which `sleep_ms`
//! moves forward, so nothing here really waits.

use super::*;
use alloc::collections::BTreeMap;

const IN: u8 = 0x81;
const OUT: u8 = 0x02;
const EP: Endpoints = Endpoints { interface: 3, bulk_in: IN, bulk_out: OUT };

/// How the pretend stick spoils a status.
#[derive(Clone, Copy, Debug)]
enum Spoil {
    WrongTag,
    WrongSignature,
    BigResidue,
    /// The device says "phase error".
    PhaseStatus,
}

/// What the pretend stick expects next on its bulk endpoints.
#[derive(Debug)]
enum Phase {
    /// A command block.
    Command,
    /// This many bytes of data to take from the host, for the command held.
    DataOut(u32),
    /// Data to give the host, then a status.
    DataIn,
    /// A status to give.
    Status,
}

struct Stick {
    // What the stick is.
    device_type: u8,
    removable: bool,
    sectors: u64,
    block: u32,
    /// What READ CAPACITY (10) says when the disk is bigger than it can say.
    saturate: bool,
    /// What READ CAPACITY (16) says the last sector is, if not the real one.
    last16: Option<u64>,
    /// Byte 2 of MODE SENSE's header: its top bit is write protect. `None`: it refuses.
    mode_byte: Option<u8>,
    /// `None`: GET_MAX_LUN stalls.
    max_lun: Option<u8>,
    /// SYNCHRONIZE CACHE is an illegal request, with this additional sense code.
    no_sync: Option<u8>,
    /// The disk: sparse, sectors never written are zero.
    disk: BTreeMap<u64, [u8; 512]>,

    // Misbehaviour, counted down as it happens.
    clock: u64,
    ready_at: u64,
    never_ready: bool,
    unit_attention: u32,
    spoil: Option<(Spoil, u32)>,
    stall_cbw: u32,
    /// The next data stage stalls; the command then fails with this sense (key, asc).
    stall_data: Option<(u8, u8)>,
    /// Writes fail with "data protect".
    protect_writes: bool,
    /// Every transfer from the n-th on finds the device gone (counts calls down).
    gone_after: Option<u32>,
    gone: bool,
    /// Every bulk call times out (30 s of the clock passes).
    time_out: bool,

    // State.
    phase: Phase,
    halted_in: bool,
    halted_out: bool,
    tag: u32,
    in_data: Vec<u8>,
    out_len: u32,
    /// The command whose data is being taken.
    held: Vec<u8>,
    status: u8,
    residue: u32,
    sense: Option<[u8; 18]>,

    // What happened.
    resets: u32,
    clears: Vec<u8>,
    commands: Vec<u8>,
}

impl Stick {
    fn new(sectors: u64) -> Stick {
        Stick {
            device_type: 0,
            removable: true,
            sectors,
            block: 512,
            saturate: false,
            last16: None,
            mode_byte: Some(0),
            max_lun: Some(0),
            no_sync: None,
            disk: BTreeMap::new(),
            clock: 1_000,
            ready_at: 0,
            never_ready: false,
            unit_attention: 0,
            spoil: None,
            stall_cbw: 0,
            stall_data: None,
            protect_writes: false,
            gone_after: None,
            gone: false,
            time_out: false,
            phase: Phase::Command,
            halted_in: false,
            halted_out: false,
            tag: 0,
            in_data: Vec::new(),
            out_len: 0,
            held: Vec::new(),
            status: 0,
            residue: 0,
            sense: None,
            resets: 0,
            clears: Vec::new(),
            commands: Vec::new(),
        }
    }

    /// Counts a call against `gone_after`, and says whether the device is gone.
    fn check_gone(&mut self) -> bool {
        if let Some(n) = self.gone_after {
            if n == 0 {
                self.gone = true;
            } else {
                self.gone_after = Some(n - 1);
            }
        }
        self.gone
    }

    fn fail_with(&mut self, key: u8, asc: u8) {
        let mut s = [0u8; 18];
        s[0] = 0x70;
        s[2] = key;
        s[7] = 10;
        s[12] = asc;
        self.sense = Some(s);
        self.status = 1;
        self.in_data.clear();
    }

    /// Takes a command block and works out the answer.
    fn command(&mut self, cbw: &[u8]) {
        // The host must get the block exactly right.
        assert_eq!(cbw.len(), 31, "a command block is 31 bytes");
        assert_eq!(&cbw[0..4], b"USBC");
        self.tag = u32::from_le_bytes([cbw[4], cbw[5], cbw[6], cbw[7]]);
        let length = u32::from_le_bytes([cbw[8], cbw[9], cbw[10], cbw[11]]);
        let flags = cbw[12];
        assert_eq!(cbw[13], 0, "only logical unit 0");
        let n = usize::from(cbw[14]);
        assert!((1..=16).contains(&n));
        let cdb = cbw[15..15 + n].to_vec();
        self.commands.push(cdb[0]);
        self.status = 0;
        self.residue = 0;
        self.in_data.clear();
        self.out_len = 0;
        self.held = cdb.clone();
        let op = cdb[0];

        // Commands that work even when the unit isn't ready.
        let exempt = op == op::INQUIRY || op == op::REQUEST_SENSE;
        if !exempt && (self.never_ready || self.clock < self.ready_at) {
            self.fail_with(2, 4);
            self.finish(flags, length);
            return;
        }
        if !exempt && self.unit_attention > 0 {
            self.unit_attention -= 1;
            self.fail_with(6, 0x29);
            self.finish(flags, length);
            return;
        }
        match op {
            op::TEST_UNIT_READY => {}
            op::REQUEST_SENSE => {
                let s = self
                    .sense
                    .take()
                    .unwrap_or([0x70, 0, 0, 0, 0, 0, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
                self.in_data = s.to_vec();
            }
            op::INQUIRY => {
                let mut d = vec![0u8; 36];
                d[0] = self.device_type;
                d[1] = if self.removable { 0x80 } else { 0 };
                d[4] = 31;
                d[8..16].copy_from_slice(b"PBRTest ");
                d[16..32].copy_from_slice(b"Pretend Stick   ");
                self.in_data = d;
            }
            op::READ_CAPACITY_10 => {
                let last = if self.saturate || self.sectors > 1 << 32 {
                    0xFFFF_FFFF
                } else {
                    (self.sectors - 1) as u32
                };
                let mut d = last.to_be_bytes().to_vec();
                d.extend_from_slice(&self.block.to_be_bytes());
                self.in_data = d;
            }
            op::SERVICE_ACTION_IN_16 => {
                assert_eq!(cdb[1], 0x10);
                let mut d = self.last16.unwrap_or(self.sectors - 1).to_be_bytes().to_vec();
                d.extend_from_slice(&self.block.to_be_bytes());
                d.resize(32, 0);
                self.in_data = d;
            }
            op::MODE_SENSE_6 => match self.mode_byte {
                Some(b) => self.in_data = vec![3, 0, b, 0],
                None => self.fail_with(5, 0x24),
            },
            op::SYNCHRONIZE_CACHE_10 => {
                if let Some(asc) = self.no_sync {
                    self.fail_with(5, asc);
                }
            }
            op::READ_10 | op::READ_16 => {
                let (lba, count) = parse_rw(&cdb);
                if let Some((key, asc)) = self.stall_data.take() {
                    // The data step stalls, and the command fails with this sense.
                    self.fail_with(key, asc);
                    self.finish(flags, length);
                    return;
                }
                assert_eq!(length, count * 512);
                assert_eq!(flags, 0x80);
                let mut d = Vec::new();
                for s in lba..lba + u64::from(count) {
                    d.extend_from_slice(self.disk.get(&s).unwrap_or(&[0; 512]));
                }
                self.in_data = d;
            }
            op::WRITE_10 | op::WRITE_16 => {
                assert_eq!(flags, 0);
                if self.protect_writes {
                    self.fail_with(7, 0x27);
                    self.finish(flags, length);
                    return;
                }
                self.out_len = length;
                self.phase = Phase::DataOut(length);
                return;
            }
            other => panic!("the host sent an unexpected command {other:#x}"),
        }
        self.finish(flags, length);
    }

    /// Sets up what follows the command block. A failed command moves no data: the device
    /// stalls the endpoint the data step would have used (the usual way to say so), and the
    /// status says it failed.
    fn finish(&mut self, flags: u8, length: u32) {
        if self.status == 1 {
            self.residue = length;
            if length > 0 {
                if flags & 0x80 != 0 {
                    self.halted_in = true;
                } else {
                    self.halted_out = true;
                }
            }
            self.phase = Phase::Status;
        } else if flags & 0x80 != 0 {
            // The device may send less than the host allowed.
            let sent = (self.in_data.len() as u32).min(length);
            self.in_data.truncate(sent as usize);
            self.residue = length - sent;
            self.phase = Phase::DataIn;
        } else {
            self.phase = Phase::Status;
        }
    }

    /// The status for the command just done, spoiled if asked.
    fn csw(&mut self) -> Vec<u8> {
        let mut tag = self.tag;
        let mut sig = *b"USBS";
        let mut residue = self.residue;
        let mut status = self.status;
        if let Some((spoil, n)) = self.spoil {
            match spoil {
                Spoil::WrongTag => tag ^= 0x100,
                Spoil::WrongSignature => sig = *b"USBX",
                Spoil::BigResidue => residue = 1 << 20,
                Spoil::PhaseStatus => status = 2,
            }
            self.spoil = if n > 1 { Some((spoil, n - 1)) } else { None };
        }
        let mut c = sig.to_vec();
        c.extend_from_slice(&tag.to_le_bytes());
        c.extend_from_slice(&residue.to_le_bytes());
        c.push(status);
        c
    }
}

/// The first sector and the count of a READ or WRITE command (10- or 16-byte).
fn parse_rw(cdb: &[u8]) -> (u64, u32) {
    if cdb[0] == op::READ_10 || cdb[0] == op::WRITE_10 {
        assert_eq!(cdb.len(), 10);
        let lba = u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]);
        (u64::from(lba), u32::from(u16::from_be_bytes([cdb[7], cdb[8]])))
    } else {
        assert_eq!(cdb.len(), 16);
        let lba = u64::from_be_bytes(cdb[2..10].try_into().unwrap());
        (lba, u32::from_be_bytes(cdb[10..14].try_into().unwrap()))
    }
}

impl Usb for Stick {
    fn control_out(
        &mut self,
        request_type: u8,
        request: u8,
        _value: u16,
        index: u16,
        data: &[u8],
    ) -> Result<(), UsbFail> {
        self.clock += 1;
        if self.check_gone() {
            return Err(UsbFail::Gone);
        }
        assert_eq!((request_type, request, index), (0x21, 0xFF, 3), "only the reset");
        assert!(data.is_empty());
        // A reset puts the device back to waiting for a command; halts stay until cleared.
        self.resets += 1;
        self.phase = Phase::Command;
        Ok(())
    }

    fn control_in(
        &mut self,
        request_type: u8,
        request: u8,
        _value: u16,
        index: u16,
        len: u16,
    ) -> Result<Vec<u8>, UsbFail> {
        self.clock += 1;
        if self.check_gone() {
            return Err(UsbFail::Gone);
        }
        assert_eq!((request_type, request, index, len), (0xA1, 0xFE, 3, 1));
        self.max_lun.map(|n| vec![n]).ok_or(UsbFail::Stalled)
    }

    fn bulk_out(&mut self, endpoint: u8, data: &[u8], _timeout_ms: u32) -> Result<u32, UsbFail> {
        self.clock += 1;
        assert_eq!(endpoint, OUT);
        if self.check_gone() {
            return Err(UsbFail::Gone);
        }
        if self.time_out {
            self.clock += 30_000;
            return Err(UsbFail::TimedOut);
        }
        if self.halted_out {
            return Err(UsbFail::Stalled);
        }
        match self.phase {
            Phase::Command => {
                if self.stall_cbw > 0 {
                    self.stall_cbw -= 1;
                    self.halted_out = true;
                    return Err(UsbFail::Stalled);
                }
                self.command(data);
                Ok(data.len() as u32)
            }
            Phase::DataOut(n) => {
                assert_eq!(data.len() as u32, n, "the data step has the promised length");
                let (lba, count) = parse_rw(&self.held);
                assert_eq!(count * 512, n);
                for (i, chunk) in data.chunks(512).enumerate() {
                    let mut sector = [0u8; 512];
                    sector.copy_from_slice(chunk);
                    self.disk.insert(lba + i as u64, sector);
                }
                self.phase = Phase::Status;
                Ok(n)
            }
            _ => panic!("the host sent bulk OUT data when the stick expected {:?}", self.phase),
        }
    }

    fn bulk_in(&mut self, endpoint: u8, max: u32, _timeout_ms: u32) -> Result<Vec<u8>, UsbFail> {
        self.clock += 1;
        assert_eq!(endpoint, IN);
        if self.check_gone() {
            return Err(UsbFail::Gone);
        }
        if self.time_out {
            self.clock += 30_000;
            return Err(UsbFail::TimedOut);
        }
        if self.halted_in {
            return Err(UsbFail::Stalled);
        }
        match self.phase {
            Phase::DataIn => {
                self.phase = Phase::Status;
                let n = (max as usize).min(self.in_data.len());
                Ok(self.in_data[..n].to_vec())
            }
            Phase::Status => {
                assert_eq!(max, 13);
                self.phase = Phase::Command;
                Ok(self.csw())
            }
            _ => panic!("the host read bulk IN when the stick expected {:?}", self.phase),
        }
    }

    fn clear_halt(&mut self, endpoint: u8) -> Result<(), UsbFail> {
        self.clock += 1;
        if self.check_gone() {
            return Err(UsbFail::Gone);
        }
        self.clears.push(endpoint);
        match endpoint {
            IN => self.halted_in = false,
            OUT => self.halted_out = false,
            other => panic!("clear_halt on {other:#x}"),
        }
        Ok(())
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.clock += ms;
    }

    fn now_ms(&mut self) -> u64 {
        self.clock
    }
}

/// A started disk on a stick of `sectors` sectors.
fn started(sectors: u64) -> (Stick, Disk) {
    let mut stick = Stick::new(sectors);
    let disk = Disk::start(&mut stick, EP).expect("starts");
    (stick, disk)
}

fn pattern(sector: u64, count: u32) -> Vec<u8> {
    (0..count * 512).map(|i| (u64::from(i) + sector * 7) as u8 ^ 0xA5).collect()
}

#[test]
fn starts_and_says_what_it_is() {
    let (stick, disk) = started(2048);
    assert_eq!(disk.sectors(), 2048);
    assert!(!disk.read_only());
    assert!(disk.removable());
    assert_eq!(disk.vendor(), "PBRTest");
    assert_eq!(disk.product(), "Pretend Stick");
    assert_eq!(disk.model(), "PBRTest Pretend Stick");
    assert_eq!(disk.logical_units(), 1);
    assert_eq!(stick.resets, 0);
}

#[test]
fn a_fixed_disk_is_not_removable() {
    let mut stick = Stick::new(100);
    stick.removable = false;
    let disk = Disk::start(&mut stick, EP).expect("starts");
    assert!(!disk.removable());
}

#[test]
fn reads_back_what_was_written() {
    let (mut stick, mut disk) = started(2048);
    let data = pattern(10, 4);
    disk.write(&mut stick, 10, &data).expect("write");
    assert_eq!(disk.read(&mut stick, 10, 4).expect("read"), data);
    // One sector inside, and the neighbours untouched.
    assert_eq!(disk.read(&mut stick, 11, 1).expect("read"), data[512..1024]);
    assert_eq!(disk.read(&mut stick, 9, 1).expect("read"), vec![0; 512]);
    disk.flush(&mut stick).expect("flush");
    assert_eq!(stick.resets, 0);
}

#[test]
fn moves_64_kib_at_a_time_and_no_more() {
    let (mut stick, mut disk) = started(1024);
    let data = pattern(100, 128);
    assert_eq!(data.len(), 65_536);
    disk.write(&mut stick, 100, &data).expect("write 64 KiB");
    assert_eq!(disk.read(&mut stick, 100, 128).expect("read 64 KiB"), data);
    assert_eq!(disk.read(&mut stick, 100, 129), Err(Error::BadArgument));
    assert_eq!(disk.write(&mut stick, 0, &vec![0; 65_536 + 512]), Err(Error::BadArgument));
}

#[test]
fn refuses_bad_requests_without_asking_the_stick() {
    let (mut stick, mut disk) = started(100);
    let before = stick.commands.len();
    assert_eq!(disk.read(&mut stick, 0, 0), Err(Error::BadArgument));
    assert_eq!(disk.write(&mut stick, 0, &[]), Err(Error::BadArgument));
    assert_eq!(disk.write(&mut stick, 0, &[0; 513]), Err(Error::BadArgument));
    assert_eq!(disk.read(&mut stick, 99, 2), Err(Error::OutOfRange));
    assert_eq!(disk.read(&mut stick, 100, 1), Err(Error::OutOfRange));
    assert_eq!(disk.read(&mut stick, u64::MAX, 2), Err(Error::OutOfRange));
    assert_eq!(disk.write(&mut stick, 99, &[0; 1024]), Err(Error::OutOfRange));
    assert_eq!(stick.commands.len(), before);
    // The last sector is fine.
    disk.read(&mut stick, 99, 1).expect("the last sector");
}

#[test]
fn a_bad_status_is_reset_recovery_and_one_more_try() {
    for spoil in [Spoil::WrongTag, Spoil::WrongSignature, Spoil::BigResidue, Spoil::PhaseStatus] {
        let (mut stick, mut disk) = started(100);
        disk.write(&mut stick, 5, &pattern(5, 1)).expect("write");
        stick.spoil = Some((spoil, 1));
        let got = disk.read(&mut stick, 5, 1).unwrap_or_else(|e| panic!("{spoil:?}: {e:?}"));
        assert_eq!(got, pattern(5, 1), "{spoil:?}");
        assert_eq!(stick.resets, 1, "{spoil:?}: one reset recovery");
        assert!(stick.clears.contains(&IN) && stick.clears.contains(&OUT), "{spoil:?}");
    }
}

#[test]
fn a_bad_status_twice_is_a_device_error_and_the_disk_recovers() {
    for spoil in [Spoil::WrongTag, Spoil::WrongSignature, Spoil::BigResidue, Spoil::PhaseStatus] {
        let (mut stick, mut disk) = started(100);
        stick.spoil = Some((spoil, 2));
        assert_eq!(disk.read(&mut stick, 5, 1), Err(Error::DeviceError), "{spoil:?}");
        // The fault says the status wasn't understood, and that it was tried twice.
        let fault = disk.fault();
        assert!(fault.starts_with("status"), "{spoil:?}: {fault}");
        assert!(fault.ends_with("(twice, with reset recovery between)"), "{spoil:?}: {fault}");
        // Reset recovery after each failed try, so the device is left in order.
        assert_eq!(stick.resets, 2, "{spoil:?}");
        disk.read(&mut stick, 5, 1).unwrap_or_else(|e| panic!("{spoil:?}: later read: {e:?}"));
        assert!(!disk.is_gone());
    }
}

#[test]
fn a_stall_on_the_command_block_is_reset_recovery() {
    let (mut stick, mut disk) = started(100);
    stick.stall_cbw = 1;
    disk.read(&mut stick, 0, 1).expect("read after recovery");
    assert_eq!(stick.resets, 1);
    // The halted OUT endpoint was cleared.
    assert!(stick.clears.contains(&OUT));
}

#[test]
fn a_stall_on_the_command_block_twice_is_a_device_error() {
    let (mut stick, mut disk) = started(100);
    stick.stall_cbw = 2;
    assert_eq!(disk.read(&mut stick, 0, 1), Err(Error::DeviceError));
    assert_eq!(stick.resets, 2);
    disk.read(&mut stick, 0, 1).expect("later read");
}

#[test]
fn a_stall_in_the_data_step_clears_that_endpoint_only() {
    let (mut stick, mut disk) = started(100);
    disk.write(&mut stick, 2, &pattern(2, 1)).expect("write");
    // The data step stalls and the command fails with "unit attention": the status is read as
    // usual, the sense asked for, and the read tried again, with no reset.
    stick.stall_data = Some((6, 0x28));
    let got = disk.read(&mut stick, 2, 1).expect("read");
    assert_eq!(got, pattern(2, 1));
    assert_eq!(stick.resets, 0);
    assert_eq!(stick.clears, vec![IN]);
}

#[test]
fn a_stall_in_the_data_step_with_a_medium_error_fails_the_read() {
    let (mut stick, mut disk) = started(100);
    // Sense key 3: medium error.
    stick.stall_data = Some((3, 0x11));
    assert_eq!(disk.read(&mut stick, 2, 1), Err(Error::DeviceError));
    assert!(disk.fault().starts_with("failed; sense [70, 00, 03,"), "{}", disk.fault());
    assert_eq!(stick.resets, 0);
    assert!(!stick.halted_in);
    disk.read(&mut stick, 2, 1).expect("the next read is fine");
}

#[test]
fn unit_attention_once_is_waited_out_and_the_command_tried_again() {
    let (mut stick, mut disk) = started(100);
    disk.write(&mut stick, 1, &pattern(1, 1)).expect("write");
    stick.unit_attention = 1;
    assert_eq!(disk.read(&mut stick, 1, 1).expect("read"), pattern(1, 1));
    assert_eq!(stick.resets, 0);
    // Also for writes and flushes.
    stick.unit_attention = 1;
    disk.write(&mut stick, 1, &pattern(9, 1)).expect("write");
    stick.unit_attention = 1;
    disk.flush(&mut stick).expect("flush");
    assert_eq!(disk.read(&mut stick, 1, 1).expect("read"), pattern(9, 1));
}

#[test]
fn a_stick_that_takes_8_seconds_to_be_ready_starts() {
    let mut stick = Stick::new(100);
    stick.ready_at = stick.clock + 8_000;
    let started_at = stick.clock;
    let mut disk = Disk::start(&mut stick, EP).expect("starts");
    let took = stick.clock - started_at;
    assert!((8_000..10_000).contains(&took), "took {took} ms");
    assert_eq!(disk.sectors(), 100);
    disk.read(&mut stick, 0, 1).expect("read");
}

#[test]
fn a_stick_that_is_never_ready_fails_after_10_seconds() {
    let mut stick = Stick::new(100);
    stick.never_ready = true;
    let started_at = stick.clock;
    assert_eq!(Disk::start(&mut stick, EP).unwrap_err(), StartError::Failed(Error::DeviceError));
    let took = stick.clock - started_at;
    assert!((10_000..11_000).contains(&took), "took {took} ms");
}

#[test]
fn a_stick_that_stops_being_ready_is_waited_for_in_a_command() {
    let (mut stick, mut disk) = started(100);
    stick.ready_at = stick.clock + 3_000;
    let before = stick.clock;
    disk.read(&mut stick, 0, 1).expect("read once ready");
    assert!(stick.clock - before >= 3_000);
    stick.never_ready = true;
    assert_eq!(disk.read(&mut stick, 0, 1), Err(Error::DeviceError));
}

#[test]
fn write_protect_in_mode_sense_makes_the_disk_read_only() {
    let mut stick = Stick::new(100);
    stick.mode_byte = Some(0x80);
    let mut disk = Disk::start(&mut stick, EP).expect("starts");
    assert!(disk.read_only());
    assert_eq!(disk.write(&mut stick, 0, &[0; 512]), Err(Error::ReadOnly));
    // Refused without asking the stick.
    let before = stick.commands.len();
    assert_eq!(disk.write(&mut stick, 0, &[0; 512]), Err(Error::ReadOnly));
    assert_eq!(stick.commands.len(), before);
    disk.read(&mut stick, 0, 1).expect("reading is fine");
}

#[test]
fn a_stick_that_refuses_mode_sense_is_writable() {
    let mut stick = Stick::new(100);
    stick.mode_byte = None;
    let mut disk = Disk::start(&mut stick, EP).expect("starts");
    assert!(!disk.read_only());
    disk.write(&mut stick, 0, &[7; 512]).expect("write");
}

#[test]
fn data_protect_sense_is_read_only() {
    let (mut stick, mut disk) = started(100);
    stick.protect_writes = true;
    assert_eq!(disk.write(&mut stick, 0, &[0; 512]), Err(Error::ReadOnly));
    assert!(disk.read_only());
    assert_eq!(stick.resets, 0);
}

#[test]
fn a_stick_pulled_out_mid_transfer_is_gone_for_good() {
    let (mut stick, mut disk) = started(100);
    // The command block goes, the data step finds the stick gone.
    stick.gone_after = Some(1);
    assert_eq!(disk.read(&mut stick, 0, 1), Err(Error::Gone));
    assert!(disk.is_gone());
    let seen = stick.commands.len();
    assert_eq!(disk.read(&mut stick, 0, 1), Err(Error::Gone));
    assert_eq!(disk.write(&mut stick, 0, &[0; 512]), Err(Error::Gone));
    assert_eq!(disk.flush(&mut stick), Err(Error::Gone));
    // Not even tried.
    assert_eq!(stick.commands.len(), seen);
}

#[test]
fn a_stick_gone_at_each_step_is_gone() {
    // The stick disappears after any number of calls: always `Gone`, never a panic or a hang.
    // (A write is three transfers: the command block, the data, the status.)
    for n in 0..3 {
        let (mut stick, mut disk) = started(100);
        stick.gone_after = Some(n);
        assert_eq!(disk.write(&mut stick, 3, &pattern(3, 1)), Err(Error::Gone), "after {n}");
        assert_eq!(disk.read(&mut stick, 3, 1), Err(Error::Gone), "after {n}");
        let (mut stick, mut disk) = started(100);
        stick.gone_after = Some(n);
        assert_eq!(disk.read(&mut stick, 3, 1), Err(Error::Gone), "read after {n}");
    }
}

#[test]
fn a_stick_gone_during_start_fails_to_start() {
    for n in 0..4 {
        let mut stick = Stick::new(100);
        stick.gone_after = Some(n);
        assert_eq!(Disk::start(&mut stick, EP).unwrap_err(), StartError::Failed(Error::Gone));
    }
}

#[test]
fn a_connection_that_comes_back_starts_with_reset_recovery() {
    let (mut stick, mut disk) = started(100);
    stick.gone_after = Some(0);
    assert_eq!(disk.read(&mut stick, 0, 1), Err(Error::Gone));
    // The host driver restarted: the program has a new connection.
    stick.gone_after = None;
    stick.gone = false;
    disk.revive();
    disk.read(&mut stick, 0, 1).expect("read again");
    assert_eq!(stick.resets, 1);
}

#[test]
fn a_cd_drive_is_declined() {
    let mut stick = Stick::new(100);
    stick.device_type = 5;
    match Disk::start(&mut stick, EP) {
        Err(StartError::Declined(why)) => assert!(why.contains("type 5"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_disk_with_2048_byte_sectors_is_declined() {
    let mut stick = Stick::new(100);
    stick.block = 2048;
    match Disk::start(&mut stick, EP) {
        Err(StartError::Declined(why)) => assert!(why.contains("2048"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn read_capacity_16_is_used_when_10_says_too_big() {
    let mut stick = Stick::new(100);
    stick.saturate = true;
    let disk = Disk::start(&mut stick, EP).expect("starts");
    assert_eq!(disk.sectors(), 100);
    assert!(stick.commands.contains(&op::SERVICE_ACTION_IN_16));
    // And not otherwise.
    let (stick, _) = started(100);
    assert!(!stick.commands.contains(&op::SERVICE_ACTION_IN_16));
}

#[test]
fn a_disk_beyond_2_tib_uses_the_16_byte_commands_for_far_sectors() {
    let sectors = (1u64 << 32) + 1000;
    let (mut stick, mut disk) = started(sectors);
    assert_eq!(disk.sectors(), sectors);
    // Low sectors keep the 10-byte commands.
    disk.write(&mut stick, 5, &pattern(5, 2)).expect("write low");
    assert_eq!(*stick.commands.last().unwrap(), op::WRITE_10);
    // The last sector of the 10-byte range still fits it, and the next does not.
    disk.read(&mut stick, (1 << 32) - 1, 1).expect("read at the edge");
    assert_eq!(*stick.commands.last().unwrap(), op::READ_10);
    disk.read(&mut stick, (1 << 32) - 1, 2).expect("read across the edge");
    assert_eq!(*stick.commands.last().unwrap(), op::READ_16);
    let far = (1u64 << 32) + 500;
    disk.write(&mut stick, far, &pattern(far, 3)).expect("write far");
    assert_eq!(*stick.commands.last().unwrap(), op::WRITE_16);
    assert_eq!(disk.read(&mut stick, far, 3).expect("read far"), pattern(far, 3));
    assert_eq!(disk.read(&mut stick, sectors - 1, 2), Err(Error::OutOfRange));
}

#[test]
fn a_capacity_of_2_to_the_64_sectors_is_a_lie() {
    let mut stick = Stick::new(100);
    stick.saturate = true;
    // READ CAPACITY (16) saying the last sector is the biggest number there is.
    stick.last16 = Some(u64::MAX);
    assert_eq!(Disk::start(&mut stick, EP).unwrap_err(), StartError::Failed(Error::DeviceError));
}

#[test]
fn a_stick_that_stalls_get_max_lun_has_one_unit() {
    let mut stick = Stick::new(100);
    stick.max_lun = None;
    let disk = Disk::start(&mut stick, EP).expect("starts");
    assert_eq!(disk.logical_units(), 1);
}

#[test]
fn a_card_reader_with_slots_uses_the_first() {
    let mut stick = Stick::new(100);
    stick.max_lun = Some(3);
    let mut disk = Disk::start(&mut stick, EP).expect("starts");
    assert_eq!(disk.logical_units(), 4);
    // (The pretend stick checks every command block says LUN 0.)
    disk.read(&mut stick, 0, 1).expect("read");
}

#[test]
fn a_stick_that_does_not_know_synchronize_cache_flushes_fine() {
    // 0x20: an unknown command; 0x24: a bad field in it; 0x26: a bad field in its parameters
    // (Roxy's "Generic Flash Disk", 058f:6387, says this).
    for asc in [0x20, 0x24, 0x26] {
        let mut stick = Stick::new(100);
        stick.no_sync = Some(asc);
        let mut disk = Disk::start(&mut stick, EP).expect("starts");
        disk.flush(&mut stick).unwrap_or_else(|e| panic!("{asc:#x}: {e:?}"));
        assert_eq!(stick.resets, 0);
    }
}

#[test]
fn a_read_refused_as_an_illegal_request_fails() {
    // Only a flush takes "illegal request" for success.
    let (mut stick, mut disk) = started(100);
    stick.stall_data = Some((5, 0x21));
    assert_eq!(disk.read(&mut stick, 2, 1), Err(Error::DeviceError));
}

#[test]
fn a_command_that_times_out_is_reset_recovery_and_then_a_device_error() {
    let (mut stick, mut disk) = started(100);
    stick.time_out = true;
    let before = stick.clock;
    assert_eq!(disk.read(&mut stick, 0, 1), Err(Error::DeviceError));
    assert!(disk.fault().contains("TimedOut"), "{}", disk.fault());
    assert!(stick.clock - before >= 30_000);
    stick.time_out = false;
    disk.read(&mut stick, 0, 1).expect("later read");
    assert!(stick.resets >= 2);
}

#[test]
fn a_short_read_is_not_taken_for_a_whole_one() {
    // A stick that sends half a sector and says it passed.
    struct Short(Stick);
    impl Usb for Short {
        fn control_out(&mut self, a: u8, b: u8, c: u16, d: u16, e: &[u8]) -> Result<(), UsbFail> {
            self.0.control_out(a, b, c, d, e)
        }
        fn control_in(&mut self, a: u8, b: u8, c: u16, d: u16, e: u16) -> Result<Vec<u8>, UsbFail> {
            self.0.control_in(a, b, c, d, e)
        }
        fn bulk_out(&mut self, e: u8, d: &[u8], t: u32) -> Result<u32, UsbFail> {
            self.0.bulk_out(e, d, t)
        }
        fn bulk_in(&mut self, e: u8, max: u32, t: u32) -> Result<Vec<u8>, UsbFail> {
            let mut got = self.0.bulk_in(e, max, t)?;
            if max == 512 {
                got.truncate(256);
            }
            Ok(got)
        }
        fn clear_halt(&mut self, e: u8) -> Result<(), UsbFail> {
            self.0.clear_halt(e)
        }
        fn sleep_ms(&mut self, ms: u64) {
            self.0.sleep_ms(ms);
        }
        fn now_ms(&mut self) -> u64 {
            self.0.now_ms()
        }
    }
    let mut short = Short(Stick::new(100));
    let mut disk = Disk::start(&mut short, EP).expect("starts");
    assert_eq!(disk.read(&mut short, 0, 1), Err(Error::DeviceError));
    assert!(disk.fault().starts_with("passed, but 256 of 512 bytes moved"), "{}", disk.fault());
    assert_eq!(short.0.resets, 2);
}

#[test]
fn the_tags_differ_from_command_to_command() {
    // The pretend stick checks the tag it sends back against the one it was given, so a driver
    // that reused one tag would pass; this checks they move on.
    let (mut stick, mut disk) = started(100);
    disk.read(&mut stick, 0, 1).expect("read");
    let first = stick.tag;
    disk.read(&mut stick, 0, 1).expect("read");
    assert_ne!(stick.tag, first);
}

#[test]
fn sense_data_in_both_layouts_is_understood() {
    let fixed = |key: u8, asc: u8| {
        let mut s = [0u8; 18];
        s[0] = 0x70;
        s[2] = key;
        s[12] = asc;
        s
    };
    assert_eq!(classify_sense(&fixed(2, 4)), Sense::Retry);
    assert_eq!(classify_sense(&fixed(6, 0x28)), Sense::Retry);
    assert_eq!(classify_sense(&fixed(7, 0x27)), Sense::DataProtect);
    assert_eq!(classify_sense(&fixed(5, 0x20)), Sense::Invalid);
    assert_eq!(classify_sense(&fixed(5, 0x26)), Sense::Invalid);
    // Roxy's stick, word for word: fixed layout with the "valid" bit, key 5, code 0x26.
    let roxy = [0xF0, 0, 5, 0, 0, 0, 0, 0x0A, 0, 0, 0, 0, 0x26, 0, 0, 0, 0, 0];
    assert_eq!(classify_sense(&roxy), Sense::Invalid);
    assert_eq!(classify_sense(&fixed(3, 0x11)), Sense::Other);
    // The descriptor layout has the key in byte 1, the codes after it. The "valid" bit (0x80)
    // in byte 0 is ignored.
    assert_eq!(classify_sense(&[0xF2, 7, 0x27, 0]), Sense::DataProtect);
    // Rubbish and short answers are "something else", never a panic.
    assert_eq!(classify_sense(&[]), Sense::Other);
    assert_eq!(classify_sense(&[0x70]), Sense::Other);
    assert_eq!(classify_sense(&[0x70, 0, 6]), Sense::Retry);
    assert_eq!(classify_sense(&[0x13; 18]), Sense::Other);
}

#[test]
fn names_are_made_printable() {
    assert_eq!(text(b"SanDisk "), "SanDisk");
    assert_eq!(text(b"Cru\x00zer\xFF  "), "Cru zer");
    assert_eq!(text(b"        "), "");
}

#[test]
fn a_stick_with_no_name_is_a_usb_disk() {
    let mut stick = Stick::new(100);
    // (The pretend stick's name is fixed; this checks the fallback on its own.)
    let disk = Disk::start(&mut stick, EP).expect("starts");
    let mut blank = disk;
    blank.vendor.clear();
    blank.product.clear();
    assert_eq!(blank.model(), "USB disk");
}

/// An interface descriptor and endpoints as a mass-storage stick has them.
fn stick_descriptors() -> Vec<u8> {
    vec![
        9, 4, 2, 0, 2, 8, 6, 0x50, 0, // interface 2, two endpoints
        7, 5, 0x81, 2, 0, 2, 0, // bulk IN 1, 512 bytes
        7, 5, 0x02, 2, 0, 2, 0, // bulk OUT 2
    ]
}

#[test]
fn finds_the_bulk_endpoints() {
    let found = find_endpoints(&stick_descriptors()).expect("found");
    assert_eq!(found, Endpoints { interface: 2, bulk_in: 0x81, bulk_out: 0x02 });
    // OUT before IN is the same.
    let mut swapped = stick_descriptors();
    swapped.swap(11, 18);
    let found = find_endpoints(&swapped).expect("found");
    assert_eq!((found.bulk_in, found.bulk_out), (0x81, 0x02));
}

#[test]
fn skips_endpoints_that_are_not_bulk_and_class_descriptors() {
    let d = vec![
        9, 4, 0, 0, 3, 8, 6, 0x50, 0, //
        5, 0x24, 1, 2, 3, // a class-specific descriptor
        7, 5, 0x83, 3, 8, 0, 10, // interrupt IN
        7, 5, 0x84, 2, 0, 2, 0, // bulk IN
        7, 5, 0x05, 2, 0, 2, 0, // bulk OUT
    ];
    let found = find_endpoints(&d).expect("found");
    assert_eq!(found, Endpoints { interface: 0, bulk_in: 0x84, bulk_out: 0x05 });
}

#[test]
fn no_pair_of_bulk_endpoints_is_none() {
    assert_eq!(find_endpoints(&[]), None);
    assert_eq!(find_endpoints(&stick_descriptors()[..16]), None);
    // Only IN.
    assert_eq!(find_endpoints(&stick_descriptors()[..23 - 7]), None);
    // No interface descriptor.
    assert_eq!(find_endpoints(&stick_descriptors()[9..]), None);
}

#[test]
fn broken_descriptors_end_the_walk_without_a_panic() {
    let good = stick_descriptors();
    // Every prefix and every single-byte corruption must give an answer, not a panic.
    for n in 0..=good.len() {
        let _ = find_endpoints(&good[..n]);
    }
    for i in 0..good.len() {
        for v in [0u8, 1, 2, 0x7F, 0xFF] {
            let mut bad = good.clone();
            bad[i] = v;
            let _ = find_endpoints(&bad);
        }
    }
    // A zero length stops the walk (it would otherwise never advance).
    assert_eq!(find_endpoints(&[0, 4, 9, 4, 2, 0, 2, 8, 6, 0x50, 0]), None);
    // A second interface's endpoints are not taken.
    let mut two = vec![9, 4, 0, 0, 0, 8, 6, 0x50, 0];
    two.extend_from_slice(&[
        9, 4, 1, 0, 2, 8, 6, 0x50, 0, 7, 5, 0x81, 2, 0, 2, 0, 7, 5, 0x02, 2, 0, 2, 0,
    ]);
    assert_eq!(find_endpoints(&two), None);
}

#[test]
fn read_and_write_commands_are_laid_out_right() {
    // READ (10): operation, flags, 4-byte sector, group, 2-byte count, control.
    assert_eq!(rw_cdb(false, 0x0102_0304, 0x20), [0x28, 0, 1, 2, 3, 4, 0, 0, 0x20, 0]);
    assert_eq!(rw_cdb(true, 0, 128), [0x2A, 0, 0, 0, 0, 0, 0, 0, 128, 0]);
    // The last sector number that fits in 32 bits is still the short form.
    assert_eq!(rw_cdb(false, 0xFFFF_FFFF, 1)[0], 0x28);
    // READ (16): operation, flags, 8-byte sector, 4-byte count, group, control.
    assert_eq!(
        rw_cdb(false, 0x1_0000_0000, 3),
        [0x88, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0]
    );
    assert_eq!(rw_cdb(true, 0xFFFF_FFFF, 2)[0], 0x8A);
}
