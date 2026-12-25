// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The chip's logic against the simulated chip (note 0037, "Testing"): starting, sending and
//! receiving through a real packet area, frames the chip hands back wrong, a link that comes up
//! late, never, or flaps; and the PHY patch's checks and runs.

use super::*;
use crate::model::{self, AREA_BUS, DMA_BUS, FakeHost, Regs, Shared};
use crate::patch::{PatchError, RunError};
use pbr_devices::regs::Heap;
use pbr_netdev::{Client, Layout, SLOT_SIZE};

/// The packet area the tests use: a network card's usual 2 MiB.
const AREA_SIZE: usize = 2 << 20;

/// The layout a driver makes of it.
fn layout() -> Layout {
    Layout::plan(AREA_SIZE, SLOT_SIZE).unwrap()
}
use std::rc::Rc;

/// A packet area in test memory, page-aligned.
struct Area(Vec<u8>);

impl Area {
    fn new() -> Area {
        Area(vec![0; AREA_SIZE + 4096])
    }
    fn base(&mut self) -> *mut u8 {
        let p = self.0.as_mut_ptr();
        // SAFETY: the vector has 4096 bytes to spare.
        unsafe { p.add(p.align_offset(4096)) }
    }
}

/// A chip, its fake, the driver's and the service's sides of the area, and the host.
struct Rig {
    chip: Chip<Regs, model::Dma>,
    fake: Shared,
    host: FakeHost,
    driver: Driver,
    client: Client,
    _area: Area,
}

const RTL8168E: u16 = 0x2c2;

fn fake_with_area(xid: u16, area: &mut Area) -> (Shared, Rc<Heap>) {
    let fake = model::new(xid);
    let dma = Rc::new(Heap::new(DMA_NEEDED));
    {
        let mut s = fake.borrow_mut();
        s.dma = Some(dma.clone());
        s.area = area.base() as usize;
        s.area_len = AREA_SIZE;
    }
    (fake, dma)
}

fn rig_with(patch: Option<&Patch<'_>>, set: impl FnOnce(&mut model::State)) -> Result<Rig, Error> {
    let mut area = Area::new();
    let (fake, dma) = fake_with_area(RTL8168E, &mut area);
    set(&mut fake.borrow_mut());
    let mut host = FakeHost { chip: fake.clone(), log: Vec::new() };
    let chip =
        Chip::start(Regs(fake.clone()), model::Dma(dma), DMA_BUS, AREA_BUS, patch, &mut host)?;
    let base = area.base();
    // SAFETY: test memory, page-aligned, the area's size, alive in the rig.
    let driver = unsafe { Driver::create(base, AREA_SIZE) }.unwrap();
    // SAFETY: as above.
    let mut client = unsafe { Client::attach(base, AREA_SIZE) }.unwrap();
    client.fill().unwrap();
    Ok(Rig { chip, fake, host, driver, client, _area: area })
}

fn rig() -> Rig {
    rig_with(None, |_| {}).unwrap()
}

impl Rig {
    fn pump(&mut self) -> Result<bool, Error> {
        self.chip.pump(Some(&mut self.driver), &mut self.host)
    }
    fn wait_ms(&mut self, ms: u64) {
        self.fake.borrow_mut().now += ms * 1_000_000;
    }
    fn receive(&mut self) -> Option<Vec<u8>> {
        let mut out = vec![0u8; layout().max_frame()];
        self.client.receive(&mut out).unwrap().map(|f| out[..f.len].to_vec())
    }
}

fn frame(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(7) ^ seed).collect()
}

#[test]
fn only_the_rtl8168e_is_driven() {
    for xid in [0x2c0, 0x2c2, 0x2c7] {
        assert!(supported(xid));
    }
    for xid in [0x2c8, 0x280, 0x541, 0] {
        assert!(!supported(xid));
        let mut area = Area::new();
        let (fake, dma) = fake_with_area(xid, &mut area);
        let mut host = FakeHost { chip: fake.clone(), log: Vec::new() };
        let r = Chip::start(Regs(fake), model::Dma(dma), DMA_BUS, AREA_BUS, None, &mut host);
        assert_eq!(r.err(), Some(Error::Unsupported(xid)));
    }
}

/// A chip whose registers read as all ones (memory decoding off, as the device manager leaves
/// every device until its driver turns it on; found on Roxy) isn't answering. It is never read
/// as a version to decline: all ones would read as XID 0xfcf.
#[test]
fn a_chip_not_answering_is_not_an_unknown_chip() {
    let mut area = Area::new();
    let (fake, dma) = fake_with_area(RTL8168E, &mut area);
    fake.borrow_mut().gone = true;
    assert_eq!(xid(&Regs(fake.clone())), Err(Error::NotAnswering));
    let mut host = FakeHost { chip: fake.clone(), log: Vec::new() };
    let r = Chip::start(Regs(fake), model::Dma(dma), DMA_BUS, AREA_BUS, None, &mut host);
    assert_eq!(r.err(), Some(Error::NotAnswering));
}

#[test]
fn starting_reads_the_address_and_negotiates() {
    let mut r = rig();
    assert_eq!(r.chip.address(), [0x00, 0xe0, 0x4c, 0x68, 0x01, 0x02]);
    assert_eq!(r.chip.xid(), RTL8168E);
    let writes = r.fake.borrow().phy_writes.clone();
    // The PHY was reset, offered every speed, and told to negotiate.
    for w in [
        (mii::CONTROL, mii::RESET),
        (mii::ADVERTISE, mii::ADVERTISE_ALL),
        (mii::ADVERTISE_1000, mii::ADVERTISE_1000_ALL),
        (mii::CONTROL, mii::AUTONEG | mii::RESTART_AUTONEG),
    ] {
        assert!(writes.contains(&w), "{w:?} not in {writes:?}");
    }
    assert!(r.host.log.iter().any(|l| l == "rtl8168: no PHY patch"));
    // The link came up (the fake's comes up at the first try); the interrupt tells of it.
    assert!(r.pump().unwrap());
    assert_eq!(r.chip.link(), Link { up: true, megabits: 1000, full_duplex: true });
    assert_eq!(r.chip.next_wake(), None);
    assert!(!r.pump().unwrap(), "no change, no news");
    // The receiver takes broadcast, ours and multicast; its limit is the buffer.
    let rx = r.fake.borrow().regs[reg::RX_CONFIG];
    assert_eq!(u32::from(rx) & 0xe, reg::RX_BROADCAST | reg::RX_MULTICAST | reg::RX_OURS);
}

#[test]
fn frames_go_both_ways() {
    let mut r = rig();
    r.pump().unwrap();
    // Sending: the chip reads each frame from its slot, as the service wrote it.
    for i in 0..300 {
        r.client.send(&frame(60 + i, i as u8)).unwrap();
        if i % 50 == 49 {
            r.pump().unwrap();
            r.client.collect_sent().unwrap();
        }
    }
    r.pump().unwrap();
    r.client.collect_sent().unwrap();
    let sent = r.fake.borrow().sent.clone();
    assert_eq!(sent.len(), 300);
    for (i, f) in sent.iter().enumerate() {
        assert_eq!(*f, frame(60 + i, i as u8));
    }
    assert_eq!(r.chip.counters().sent, 300);

    // Receiving, several times round the ring: the service gets each frame without its
    // checksum.
    for round in 0..4u8 {
        for i in 0..200 {
            let f = frame(64 + i * 7 % 1400, round ^ i as u8);
            assert!(r.fake.borrow_mut().receive(&f, 0, None));
            if i % 64 == 63 {
                r.pump().unwrap();
                for j in i - 63..=i {
                    assert_eq!(r.receive(), Some(frame(64 + j * 7 % 1400, round ^ j as u8)));
                }
            }
        }
        r.pump().unwrap();
        while r.receive().is_some() {}
    }
    assert_eq!(r.chip.counters().received, 800);
    assert_eq!(r.chip.counters().errors, 0);
}

#[test]
fn bad_frames_are_counted_and_their_slots_reused() {
    let mut r = rig();
    r.pump().unwrap();
    let good = frame(100, 1);
    let cases: [(u32, Option<u32>); 4] = [
        (desc::RX_ERROR, None),          // the chip marked it bad
        (0, Some(RX_BUFFER as u32 + 1)), // longer than the buffer it was given
        (0, Some(10)),                   // shorter than an Ethernet header and its checksum
        (0, Some(0x3fff)),               // the longest the field holds
    ];
    for (status, len) in cases {
        assert!(r.fake.borrow_mut().receive(&good, status, len));
    }
    r.pump().unwrap();
    assert_eq!(r.receive(), None);
    assert_eq!(r.chip.counters().errors, 4);
    // The good one after still arrives, and the chip still has buffers for every slot lent.
    assert!(r.fake.borrow_mut().receive(&good, 0, None));
    r.pump().unwrap();
    assert_eq!(r.receive(), Some(good));
    for _ in 0..layout().receive_slots().min(RX_COUNT) - 1 {
        assert!(r.fake.borrow_mut().receive(&frame(80, 2), 0, None));
    }
}

#[test]
fn no_buffers_means_dropped() {
    let mut r = rig();
    r.pump().unwrap();
    // The service lent 512 slots, of which the chip holds 256; send 257 without pumping.
    for _ in 0..RX_COUNT {
        assert!(r.fake.borrow_mut().receive(&frame(60, 0), 0, None));
    }
    assert!(!r.fake.borrow_mut().receive(&frame(60, 0), 0, None));
    r.pump().unwrap();
    assert_eq!(r.chip.counters().dropped, 1);
    assert_eq!(r.chip.counters().received, RX_COUNT as u64);
}

#[test]
fn a_link_that_comes_late_or_never() {
    // Up only at the third try: tries at 0, 5 and 10 seconds.
    let mut r = rig_with(None, |s| s.link_on_try = 3).unwrap();
    assert!(!r.pump().unwrap());
    assert!(r.chip.next_wake().is_some());
    r.wait_ms(5_000);
    assert!(!r.pump().unwrap());
    assert_eq!(r.fake.borrow().negotiations, 2);
    r.wait_ms(4_000);
    r.pump().unwrap();
    assert_eq!(r.fake.borrow().negotiations, 2, "not yet due");
    r.wait_ms(1_000);
    assert!(r.pump().unwrap());
    assert!(r.chip.link().up);
    assert_eq!(r.chip.next_wake(), None);

    // Never: five quick tries 5 seconds apart, then every 30 seconds.
    let mut r = rig_with(None, |s| s.link_on_try = 0).unwrap();
    for _ in 0..4 {
        r.wait_ms(5_000);
        r.pump().unwrap();
    }
    assert_eq!(r.fake.borrow().negotiations, 5);
    r.wait_ms(5_000);
    r.pump().unwrap();
    assert_eq!(r.fake.borrow().negotiations, 6);
    r.wait_ms(29_000);
    r.pump().unwrap();
    assert_eq!(r.fake.borrow().negotiations, 6);
    r.wait_ms(1_000);
    r.pump().unwrap();
    assert_eq!(r.fake.borrow().negotiations, 7);
    assert!(!r.chip.link().up);
    assert!(r.host.log.iter().any(|l| l.contains("try 7")));
}

#[test]
fn a_link_that_flaps() {
    let mut r = rig();
    assert!(r.pump().unwrap());
    for up in [false, true, false, true] {
        r.fake.borrow_mut().set_link(up);
        assert!(r.pump().unwrap());
        assert_eq!(r.chip.link().up, up);
    }
    // Down for long enough: the driver starts negotiating again by itself.
    r.fake.borrow_mut().set_link(false);
    r.fake.borrow_mut().link_on_try = 0;
    r.pump().unwrap();
    let before = r.fake.borrow().negotiations;
    r.wait_ms(5_000);
    r.pump().unwrap();
    assert_eq!(r.fake.borrow().negotiations, before + 1);
}

#[test]
fn a_chip_that_fails() {
    let stuck = rig_with(None, |s| s.reset_stuck = true);
    assert_eq!(stuck.err(), Some(Error::Reset));
    let deaf = rig_with(None, |s| s.phy_dead = true);
    assert_eq!(deaf.err(), Some(Error::Phy));
    let mut r = rig();
    r.fake.borrow_mut().gone = true;
    assert_eq!(r.pump(), Err(Error::Gone));
    let mut r = rig();
    r.fake.borrow_mut().isr |= reg::INT_SYSTEM_ERR;
    assert_eq!(r.pump(), Err(Error::SystemError));
    // An address that isn't one card's.
    let bad = rig_with(None, |s| s.address = [1, 2, 3, 4, 5, 6]);
    assert_eq!(bad.err(), Some(Error::BadAddress));
}

#[test]
fn forgetting_slots_empties_the_chip() {
    let mut r = rig();
    r.pump().unwrap();
    r.client.send(&frame(60, 0)).unwrap();
    // The chip holds receive buffers and, until it is told, a frame to send.
    r.chip.pump(Some(&mut r.driver), &mut r.host).unwrap();
    r.chip.forget_slots(&mut r.host).unwrap();
    // The service opens again: fresh rings, and everything works as before.
    let base = r._area.base();
    // SAFETY: test memory, as in `rig_with`.
    r.driver = unsafe { Driver::create(base, AREA_SIZE) }.unwrap();
    // SAFETY: as above.
    r.client = unsafe { Client::attach(base, AREA_SIZE) }.unwrap();
    r.client.fill().unwrap();
    r.pump().unwrap();
    assert!(r.fake.borrow_mut().receive(&frame(70, 3), 0, None));
    r.pump().unwrap();
    assert_eq!(r.receive(), Some(frame(70, 3)));
    // The chip's position in its rings went back to the start with the reset.
    assert_eq!(r.fake.borrow().rx_at, 1);
}

#[test]
fn a_broken_area_stops_the_ring_not_the_chip() {
    let mut r = rig();
    r.pump().unwrap();
    // A hostile service asks to send from a slot that doesn't exist.
    let base = r._area.base();
    let send = layout().ring_offset(pbr_netdev::Ring::Send);
    // SAFETY: the send ring is inside the test memory, where the layout puts it.
    let mut p =
        unsafe { granite::ring::Producer::new(base.add(send), layout().ring_bytes()) }.unwrap();
    let mut e = [0u8; 16];
    e[0..2].copy_from_slice(&u16::MAX.to_le_bytes());
    e[2..4].copy_from_slice(&60u16.to_le_bytes());
    p.push(&e).unwrap();
    let r2 = r.pump();
    assert!(matches!(r2, Err(Error::Ring(_))), "{r2:?}");
    // Without the ring, the chip carries on (frames it receives are kept for the next open).
    assert!(r.fake.borrow_mut().receive(&frame(60, 0), 0, None));
    assert!(r.chip.pump(None, &mut r.host).is_ok());
}

// The PHY patch.

/// One instruction.
fn op(op: u32, reg: u32, data: u32) -> [u8; 4] {
    (op << 28 | reg << 16 | data).to_le_bytes()
}

fn patch(ops: &[[u8; 4]]) -> Vec<u8> {
    ops.concat()
}

/// A fake PHY that records what the patch did; reads of register 5 return `answers` in turn.
#[derive(Default)]
struct Phy {
    regs: [u16; 32],
    writes: Vec<(u8, u16)>,
    answers: Vec<u16>,
    waited: u32,
}

impl patch::Phy for Phy {
    fn read(&mut self, reg: u8) -> Result<u16, RunError> {
        if reg == 5 && !self.answers.is_empty() {
            return Ok(self.answers.remove(0));
        }
        Ok(self.regs[usize::from(reg)])
    }
    fn write(&mut self, reg: u8, value: u16) -> Result<(), RunError> {
        self.writes.push((reg, value));
        self.regs[usize::from(reg)] = value;
        Ok(())
    }
    fn delay_ms(&mut self, ms: u16) {
        self.waited += u32::from(ms);
    }
}

#[test]
fn patches_are_checked_whole() {
    let ok = op(0x8, 0x1f, 0);
    let cases: Vec<(Vec<u8>, PatchError)> = vec![
        (vec![], PatchError::Size),
        (vec![1, 2, 3], PatchError::NotWords),
        (patch(&[ok; 4097]), PatchError::Size),
        (patch(&[op(0, 0, 0), ok]), PatchError::NewerFormat),
        (patch(&[ok, op(0x4, 0, 0)]), PatchError::Unknown { at: 1 }),
        (patch(&[ok, op(0xf, 0, 0)]), PatchError::Unknown { at: 1 }),
        (patch(&[ok, op(0x8, 32, 0)]), PatchError::Register { at: 1 }),
        (patch(&[ok, op(0x0, 0x123, 0)]), PatchError::Register { at: 1 }),
        (patch(&[ok, op(0x3, 2, 0)]), PatchError::Jump { at: 1 }),
        (patch(&[ok, op(0x3, 0, 0)]), PatchError::Jump { at: 1 }),
        (patch(&[ok, op(0xd, 1, 0)]), PatchError::Jump { at: 1 }),
        (patch(&[ok, op(0xa, 5, 0), ok]), PatchError::Jump { at: 1 }),
        (patch(&[ok, op(0x9, 0, 0)]), PatchError::Jump { at: 1 }),
        (patch(&[ok, op(0xe, 0, 101)]), PatchError::Delay { at: 1 }),
    ];
    for (bytes, want) in cases {
        assert_eq!(Patch::check(&bytes).err(), Some(want), "{bytes:02x?}");
    }
    // Skips may land exactly at the end, which finishes the patch.
    let fine = patch(&[ok, op(0xd, 1, 0), ok, op(0x9, 0, 3), ok]);
    assert_eq!(Patch::check(&fine).unwrap().len(), 5);
}

#[test]
fn patches_run_as_written() {
    // Write, read-modify-write, and a polling loop like the RTL8168E's: read register 5 until
    // its low bits are 0xc, at most 3 times, waiting 1 ms between.
    let bytes = patch(&[
        op(0x8, 0x1f, 7),      // 0: write page 7
        op(0x0, 0x1f, 0),      // 1: value = reg 31 (7)
        op(0x1, 0, 0x100),     // 2: value |= 0x100
        op(0xc, 0x10, 0),      // 3: reg 16 = value (0x107)
        op(0x7, 0, 0),         // 4: count = 0
        op(0xe, 0, 1),         // 5: wait 1 ms
        op(0x0, 5, 0),         // 6: value = reg 5
        op(0x2, 0, 0xf),       // 7: value &= 0xf
        op(0xa, 2, 0xc),       // 8: if value == 0xc, skip 2 (to 11)
        op(0x9, 0, 3),         // 9: if count == 3, skip 1 (to 11)
        op(0x3, 5, 0),         // 10: back to 5
        op(0xb, 1, 0xc),       // 11: if value != 0xc, skip 1 (to 13)
        op(0x8, 0x11, 0xaaaa), // 12: reg 17 = 0xaaaa (only when it was found)
        op(0x8, 0x1f, 0),      // 13: page 0
    ]);
    let p = Patch::check(&bytes).unwrap();
    // Found at the second read.
    let mut phy = Phy { answers: vec![0x30, 0x3c], ..Phy::default() };
    p.run(&mut phy).unwrap();
    assert_eq!(phy.writes, [(0x1f, 7), (0x10, 0x107), (0x11, 0xaaaa), (0x1f, 0)]);
    assert_eq!(phy.waited, 2);
    // Never found: three reads, then on without writing register 17.
    let mut phy = Phy { answers: vec![1, 2, 3, 4, 5], ..Phy::default() };
    p.run(&mut phy).unwrap();
    assert_eq!(phy.writes, [(0x1f, 7), (0x10, 0x107), (0x1f, 0)]);
    assert_eq!((phy.waited, phy.answers.len()), (3, 2));
}

#[test]
fn runs_are_bounded() {
    // A loop with no way out: stopped after the step limit.
    let spin = patch(&[op(0x8, 0x1f, 1), op(0x1, 0, 1), op(0x3, 1, 0)]);
    let p = Patch::check(&spin).unwrap();
    assert_eq!(p.run(&mut Phy::default()), Err(RunError::TooLong));
    // A loop that waits: stopped when it has waited too long in all.
    let slow = patch(&[op(0x8, 0x1f, 1), op(0xe, 0, 100), op(0x3, 1, 0)]);
    let p = Patch::check(&slow).unwrap();
    let mut phy = Phy::default();
    assert_eq!(p.run(&mut phy), Err(RunError::TooSlow));
    assert!(phy.waited <= patch::MAX_TOTAL_DELAY_MS);
}

#[test]
fn the_patch_runs_when_the_chip_starts() {
    let bytes = patch(&[op(0x8, 0x1f, 5), op(0x8, 0x05, 0xfff6), op(0x8, 0x1f, 0)]);
    let p = Patch::check(&bytes).unwrap();
    let r = rig_with(Some(&p), |_| {}).unwrap();
    let writes = r.fake.borrow().phy_writes.clone();
    let at = writes.iter().position(|w| *w == (5, 0xfff6)).expect("the patch's write");
    let reset = writes.iter().position(|w| *w == (mii::CONTROL, mii::RESET)).unwrap();
    assert!(at < reset, "the patch runs before the PHY is reset and negotiates");
    assert!(r.host.log.iter().any(|l| l.contains("the PHY patch ran (3 instructions")));
}

/// Realtek's own patch for the RTL8168E, if this machine has linux-firmware: it passes the
/// checks and runs to its end against a PHY that never reads as it hopes. (It isn't in the
/// repository, so the test is skipped without it.)
#[test]
fn realteks_patch_if_present() {
    let path = "/lib/firmware/rtl_nic/rtl8168e-2.fw";
    let bytes = std::fs::read(path).ok().or_else(|| {
        let out = std::process::Command::new("zstd").args(["-dc", &format!("{path}.zst")]).output();
        out.ok().filter(|o| o.status.success()).map(|o| o.stdout)
    });
    let Some(bytes) = bytes else {
        eprintln!("skipped: no {path} here");
        return;
    };
    let p = Patch::check(&bytes).unwrap();
    let mut phy = Phy::default();
    let steps = p.run(&mut phy).unwrap();
    assert!(steps as usize >= p.len() - 50 && !phy.writes.is_empty());
}

/// The review of 25 December 2026 (note 0037, Changes): `pump` masks the chip's interrupts, and used
/// to return early for a broken ring, before unmasking them.
#[test]
fn interrupts_come_back_on_after_a_broken_ring() {
    let mut r = rig();
    r.pump().unwrap();
    let base = r._area.base();
    let send = layout().ring_offset(pbr_netdev::Ring::Send);
    // SAFETY: the send ring is inside the test memory, where the layout puts it.
    let mut p =
        unsafe { granite::ring::Producer::new(base.add(send), layout().ring_bytes()) }.unwrap();
    let mut e = [0u8; 16];
    e[0..2].copy_from_slice(&u16::MAX.to_le_bytes());
    e[2..4].copy_from_slice(&60u16.to_le_bytes());
    p.push(&e).unwrap();
    assert!(matches!(r.pump(), Err(Error::Ring(_))));
    assert_ne!(r.fake.borrow().imr, 0, "every interrupt is still masked");
}
