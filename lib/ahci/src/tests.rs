// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The crate against the fake controller in `model.rs`.

use crate::identify::{self, IdentifyError};
use crate::model::{DMA_BUS, FakeClock, FakeDisk, Hba, Shared, State};
use crate::{Controller, Error, Skipped};
use core::cell::RefCell;
use std::rc::Rc;

type Ahci = Controller<Hba, Shared>;
/// What [`start`] gives: the result, the fake controller's state, and its clock.
type Started = (Result<(Ahci, crate::Found), Error>, Rc<RefCell<State>>, FakeClock);

/// A controller with `ports` ports, set up by `setup`, started.
fn start(ports: usize, setup: impl FnOnce(&mut State)) -> Started {
    let mut s = State::new(ports);
    setup(&mut s);
    let dma = s.dma.clone();
    let s = Rc::new(RefCell::new(s));
    let mut clock = FakeClock(s.clone());
    let r = Controller::start(Hba(s.clone()), Shared(dma), DMA_BUS, &mut clock);
    (r, s, clock)
}

fn disk(sectors: u64, serial: &str) -> Option<FakeDisk> {
    Some(FakeDisk::new(sectors, "QEMU HARDDISK", serial))
}

#[test]
fn finds_disks_and_reads_and_writes_them() {
    let (r, s, mut clock) = start(6, |s| {
        s.ports[0].disk = disk(4096, "QM00001");
        s.ports[2].disk = disk(2048, "QM00005");
    });
    let (mut c, found) = r.unwrap();
    assert!(found.skipped.is_empty() && !found.handover_late);
    let d = c.disks();
    assert_eq!(d.len(), 2);
    assert_eq!(
        (d[0].port, d[0].identity.sectors, d[0].identity.serial.as_str()),
        (0, 4096, "QM00001")
    );
    assert_eq!((d[1].port, d[1].identity.sectors), (2, 2048));
    assert_eq!(d[1].identity.model, "QEMU HARDDISK");

    let data: Vec<u8> = (0..65536u32).map(|i| (i * 7 + i / 512) as u8).collect();
    c.write(1, 1920, &data, &mut clock).unwrap();
    assert_eq!(&s.borrow().ports[2].disk.as_ref().unwrap().data[1920 * 512..], &data[..]);
    let mut back = vec![0u8; 65536];
    c.read(1, 1920, &mut back, &mut clock).unwrap();
    assert_eq!(back, data);
    // The other disk is untouched.
    assert!(s.borrow().ports[0].disk.as_ref().unwrap().data.iter().all(|&b| b == 0));
    let mut one = [0u8; 512];
    c.read(0, 4095, &mut one, &mut clock).unwrap();
    c.flush(0, &mut clock).unwrap();
    assert_eq!(s.borrow().ports[0].disk.as_ref().unwrap().flushes, 1);
    // Interrupts were turned on at the end.
    assert_eq!(s.borrow().ghc & 0x8000_0002, 0x8000_0002);
}

#[test]
fn requests_outside_the_disk_or_malformed_are_refused() {
    let (r, s, mut clock) = start(1, |s| s.ports[0].disk = disk(100, "A"));
    let (mut c, _) = r.unwrap();
    let before = s.borrow().ports[0].commands;
    let mut b = vec![0u8; 1024];
    assert_eq!(c.read(0, 99, &mut b, &mut clock), Err(Error::OutOfRange));
    assert_eq!(c.read(0, u64::MAX, &mut b, &mut clock), Err(Error::OutOfRange));
    assert_eq!(c.read(0, 0, &mut [0u8; 100], &mut clock), Err(Error::BadArgument));
    assert_eq!(c.read(0, 0, &mut [], &mut clock), Err(Error::BadArgument));
    assert_eq!(c.write(0, 0, &vec![0u8; 65536 + 512], &mut clock), Err(Error::BadArgument));
    assert_eq!(c.read(1, 0, &mut b, &mut clock), Err(Error::NoSuchDisk));
    assert_eq!(c.flush(5, &mut clock), Err(Error::NoSuchDisk));
    assert_eq!(s.borrow().ports[0].commands, before, "nothing reached the disk");
}

#[test]
fn the_firmware_is_asked_to_let_go() {
    let (r, s, _) = start(1, |s| {
        s.cap2 = 1;
        s.bohc = 1;
        s.firmware_lets_go_after = Some(40);
        s.ports[0].disk = disk(8, "A");
    });
    let (c, found) = r.unwrap();
    assert!(!found.handover_late);
    assert_eq!(c.disks().len(), 1);
    assert!(s.borrow().firmware_asked_at.is_some());

    // Firmware that never lets go: it is taken anyway after 2 seconds, and said so.
    let (r, s, _) = start(1, |s| {
        s.cap2 = 1;
        s.bohc = 1;
        s.firmware_lets_go_after = None;
        s.ports[0].disk = disk(8, "A");
    });
    let (_, found) = r.unwrap();
    assert!(found.handover_late);
    assert!(s.borrow().now >= 2000);
}

#[test]
fn a_reset_that_never_ends_fails() {
    let (r, s, _) = start(1, |s| s.reset_takes = None);
    assert_eq!(r.err(), Some(Error::Reset));
    assert!(s.borrow().now >= 1000);
}

#[test]
fn other_devices_are_skipped_and_said_why() {
    let (r, _, _) = start(4, |s| {
        s.ports[0].signature = Some(0xEB14_0101);
        s.ports[1].signature = Some(0x9669_0101);
        s.ports[2].signature = Some(0x1234_5678);
        s.ports[3].disk = disk(64, "D");
    });
    let (c, found) = r.unwrap();
    assert_eq!(
        found.skipped,
        [(0, Skipped::Atapi), (1, Skipped::PortMultiplier), (2, Skipped::Unknown(0x1234_5678))]
    );
    assert_eq!(c.disks()[0].port, 3);
}

#[test]
fn disks_that_answer_badly_are_skipped() {
    let (r, _, _) = start(3, |s| {
        s.ports[0].disk = disk(64, "A");
        s.ports[0].disk.as_mut().unwrap().identify[40] ^= 0xFF; // checksum now wrong
        s.ports[1].disk = disk(64, "B");
        let id = &mut s.ports[1].disk.as_mut().unwrap().identify;
        id[2 * 106 + 1] |= 1 << 4;
        id[2 * 117..2 * 117 + 2].copy_from_slice(&2048u16.to_le_bytes());
        identify::seal(id);
        s.ports[2].disk = disk(64, "C");
        s.ports[2].fail = 1; // IDENTIFY fails
    });
    let (c, found) = r.unwrap();
    assert_eq!(
        found.skipped,
        [
            (0, Skipped::Identify(IdentifyError::BadChecksum)),
            (1, Skipped::Identify(IdentifyError::SectorSize(4096))),
            (2, Skipped::NoAnswer),
        ]
    );
    assert!(c.disks().is_empty());
}

#[test]
fn a_disk_spinning_up_is_waited_for_but_not_for_ever() {
    let (r, _, _) = start(2, |s| {
        s.ports[0].disk = disk(64, "slow");
        s.ports[0].busy_until = 8_000;
        s.ports[1].disk = disk(64, "never");
        s.ports[1].busy_until = u64::MAX;
    });
    let (c, found) = r.unwrap();
    assert_eq!(c.disks().len(), 1);
    assert_eq!(c.disks()[0].identity.serial, "slow");
    assert_eq!(found.skipped, [(1, Skipped::NotReady)]);
}

#[test]
fn a_port_whose_engine_wont_stop_is_left_alone() {
    let (r, s, _) = start(2, |s| {
        s.ports[0].disk = disk(64, "A");
        s.ports[0].engine_stuck = true;
        s.ports[1].disk = disk(64, "B");
    });
    let (c, found) = r.unwrap();
    assert_eq!(found.skipped, [(0, Skipped::Stuck)]);
    assert_eq!(c.disks()[0].port, 1);
    // It was never given DMA memory.
    let given = s.borrow().writes.iter().any(|&(o, _)| o == 0x100);
    assert!(!given);
}

#[test]
fn a_failed_command_is_reported_and_the_port_recovers() {
    let (r, s, mut clock) = start(1, |s| s.ports[0].disk = disk(64, "A"));
    let (mut c, _) = r.unwrap();
    s.borrow_mut().ports[0].fail = 1;
    let mut b = [0u8; 512];
    assert_eq!(c.read(0, 0, &mut b, &mut clock), Err(Error::Device));
    assert_eq!(c.read(0, 0, &mut b, &mut clock), Ok(()));
}

#[test]
fn a_command_that_never_finishes_times_out_and_the_port_recovers() {
    let (r, s, mut clock) = start(1, |s| s.ports[0].disk = disk(64, "A"));
    let (mut c, _) = r.unwrap();
    s.borrow_mut().ports[0].hang = 1;
    let t0 = s.borrow().now;
    let mut b = [0u8; 512];
    assert_eq!(c.read(0, 0, &mut b, &mut clock), Err(Error::Timeout));
    assert!(s.borrow().now - t0 >= 30_000);
    assert_eq!(c.write(0, 0, &b, &mut clock), Ok(()));
}

#[test]
fn a_stuck_disk_gets_a_link_reset_and_one_that_stays_stuck_is_given_up() {
    let (r, s, mut clock) = start(1, |s| s.ports[0].disk = disk(64, "A"));
    let (mut c, _) = r.unwrap();
    {
        let p = &mut s.borrow_mut().ports[0];
        p.fail = 1;
        p.stuck_after_error = true;
        p.busy_after_reset = 50;
    }
    let mut b = [0u8; 512];
    assert_eq!(c.read(0, 0, &mut b, &mut clock), Err(Error::Device));
    assert!(s.borrow().writes.iter().any(|&(o, v)| o == 0x12C && v & 0xF == 1), "a link reset");
    assert_eq!(c.read(0, 0, &mut b, &mut clock), Ok(()));

    {
        let p = &mut s.borrow_mut().ports[0];
        p.fail = 1;
        p.reset_useless = true;
    }
    assert_eq!(c.read(0, 0, &mut b, &mut clock), Err(Error::Device));
    let commands = s.borrow().ports[0].commands;
    assert_eq!(c.read(0, 0, &mut b, &mut clock), Err(Error::Broken));
    assert_eq!(s.borrow().ports[0].commands, commands, "a broken port is left alone");
}

#[test]
fn a_controller_that_says_it_moved_too_much_is_caught() {
    let (r, s, mut clock) = start(1, |s| s.ports[0].disk = disk(64, "A"));
    let (mut c, _) = r.unwrap();
    s.borrow_mut().ports[0].lie_moved = true;
    let mut b = [0u8; 512];
    assert_eq!(c.read(0, 0, &mut b, &mut clock), Err(Error::Lied));
}

#[test]
fn dma_memory_out_of_reach_is_refused() {
    let mut s = State::new(1);
    s.cap &= !(1 << 31); // no 64-bit addressing
    let dma = s.dma.clone();
    let s = Rc::new(RefCell::new(s));
    let mut clock = FakeClock(s.clone());
    let far = 0x1_0000_0000;
    let r = Controller::start(Hba(s.clone()), Shared(dma.clone()), far, &mut clock);
    assert_eq!(r.err(), Some(Error::DmaMemory));
    let r = Controller::start(Hba(s), Shared(dma), DMA_BUS + 1, &mut clock);
    assert_eq!(r.err(), Some(Error::DmaMemory), "unaligned");
}

#[test]
fn the_command_frame_is_laid_out_as_sata_says() {
    let f = crate::command_fis(0x25, 0x0102_0304_0506, 128);
    assert_eq!(f[..4], [0x27, 0x80, 0x25, 0]);
    assert_eq!(f[4..8], [0x06, 0x05, 0x04, 0x40]);
    assert_eq!(f[8..11], [0x03, 0x02, 0x01]);
    assert_eq!(f[12..14], [128, 0]);
}

#[test]
fn random_identify_answers_never_panic() {
    let mut x = 0x1234_5678_9abc_def0u64;
    for _ in 0..20_000 {
        let mut d = identify::make(1 << 20, "MODEL", "SERIAL");
        for _ in 0..8 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            d[(x % 512) as usize] = (x >> 32) as u8;
        }
        if x & 1 == 0 {
            identify::seal(&mut d);
        }
        if let Ok(id) = identify::parse(&d) {
            assert!(id.sectors > 0 && id.sectors < 1 << 48);
            assert!(id.model.chars().all(|c| c.is_ascii() && !c.is_ascii_control()));
        }
    }
}
