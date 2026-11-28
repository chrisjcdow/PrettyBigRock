// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! A software AHCI controller for the host tests. It has the registers the crate uses, runs
//! the commands it is given by reading and writing the driver's DMA memory as hardware would,
//! and keeps a fake clock. It can be told to misbehave: firmware that holds on, a reset that
//! never ends, disks that stay busy, fail, hang or lie.

use crate::identify;
use core::cell::RefCell;
use pbr_devices::regs::{Heap, Registers};
use std::rc::Rc;

pub const DMA_BUS: u64 = 0x8000_0000;
pub const REGS_SIZE: usize = 0x1100;

/// A disk on a fake port.
pub struct FakeDisk {
    pub data: Vec<u8>,
    pub identify: [u8; identify::SIZE],
    pub flushes: u32,
}

impl FakeDisk {
    pub fn new(sectors: u64, model: &str, serial: &str) -> FakeDisk {
        FakeDisk {
            data: vec![0; sectors as usize * 512],
            identify: identify::make(sectors, model, serial),
            flushes: 0,
        }
    }
}

/// What a port has on it and how it behaves.
#[derive(Default)]
pub struct FakePort {
    /// Its registers, by offset / 4.
    pub regs: [u32; 32],
    pub disk: Option<FakeDisk>,
    /// The signature it reports (ATA unless set).
    pub signature: Option<u32>,
    /// The disk says it is busy until this time.
    pub busy_until: u64,
    /// After a link reset the disk is busy this long.
    pub busy_after_reset: u64,
    /// The next this many commands fail with a task-file error.
    pub fail: u32,
    /// The next this many commands never finish.
    pub hang: u32,
    /// After a failure the disk stays busy until a link reset.
    pub stuck_after_error: bool,
    /// The link reset doesn't help.
    pub reset_useless: bool,
    /// The command engine won't stop.
    pub engine_stuck: bool,
    /// Report more bytes moved than were asked for.
    pub lie_moved: bool,
    /// The link is held down (a link reset in progress).
    pub link_down: bool,
    /// The last command failed (the status's error bit).
    pub error: bool,
    /// How many commands it has run.
    pub commands: u32,
}

const P_CMD: usize = 0x18 / 4;
const P_IS: usize = 0x10 / 4;
const P_TFD: usize = 0x20 / 4;
const P_SCTL: usize = 0x2C / 4;
const P_SERR: usize = 0x30 / 4;
const P_CI: usize = 0x38 / 4;
const P_SIG: usize = 0x24 / 4;
const P_SSTS: usize = 0x28 / 4;

pub struct State {
    pub now: u64,
    pub cap: u32,
    pub cap2: u32,
    pub ghc: u32,
    pub is: u32,
    pub pi: u32,
    pub bohc: u32,
    /// When the firmware lets go after being asked (`None`: never).
    pub firmware_lets_go_after: Option<u64>,
    pub firmware_asked_at: Option<u64>,
    /// How long a reset takes (`None`: for ever).
    pub reset_takes: Option<u64>,
    pub reset_since: Option<u64>,
    pub ports: Vec<FakePort>,
    pub dma: Rc<Heap>,
    /// Every register write, as (offset, value), for tests that check what was written.
    pub writes: Vec<(usize, u32)>,
}

impl State {
    pub fn new(ports: usize) -> State {
        State {
            now: 0,
            // 64-bit addressing, staggered spin-up, 32 command slots, `ports` ports.
            cap: (1 << 31) | (1 << 27) | (31 << 8) | (ports as u32 - 1),
            cap2: 0,
            ghc: 0,
            is: 0,
            pi: (1u64 << ports).wrapping_sub(1) as u32,
            bohc: 0,
            firmware_lets_go_after: Some(0),
            firmware_asked_at: None,
            reset_takes: Some(3),
            reset_since: None,
            ports: (0..ports).map(|_| FakePort::default()).collect(),
            dma: Rc::new(Heap::new(crate::DMA_NEEDED)),
            writes: Vec::new(),
        }
    }

    fn tick(&mut self) {
        if let (Some(at), Some(after)) = (self.firmware_asked_at, self.firmware_lets_go_after)
            && self.now >= at + after
        {
            self.bohc &= !1; // the firmware no longer owns it
        }
        if let (Some(since), Some(takes)) = (self.reset_since, self.reset_takes)
            && self.now >= since + takes
        {
            self.reset_since = None;
            self.ghc = 0;
            self.is = 0;
            for p in &mut self.ports {
                p.regs = [0; 32];
            }
        }
    }

    fn read(&mut self, o: usize) -> u32 {
        self.tick();
        match o {
            0x00 => self.cap,
            0x04 => self.ghc | u32::from(self.reset_since.is_some()),
            0x08 => self.is,
            0x0C => self.pi,
            0x24 => self.cap2,
            0x28 => self.bohc,
            o if o >= 0x100 => {
                let (n, r) = ((o - 0x100) / 0x80, (o - 0x100) % 0x80 / 4);
                let now = self.now;
                let p = &mut self.ports[n];
                match r {
                    P_CMD => {
                        let c = p.regs[P_CMD];
                        let st = c & 1 != 0 || p.engine_stuck;
                        let fre = c & (1 << 4) != 0 || p.engine_stuck;
                        c | (u32::from(st) << 15) | (u32::from(fre) << 14)
                    }
                    P_TFD => {
                        let busy = now < p.busy_until && p.disk.is_some();
                        0x50 | (u32::from(busy) << 7) | u32::from(p.error)
                    }
                    // The signature.
                    P_SIG => p.signature.unwrap_or(0x101),
                    // The link: a device, at 3 Gb/s, active.
                    P_SSTS => {
                        let there = (p.disk.is_some() || p.signature.is_some()) && !p.link_down;
                        if there { 0x123 } else { 0 }
                    }
                    _ => p.regs[r],
                }
            }
            _ => 0,
        }
    }

    fn write(&mut self, o: usize, v: u32) {
        self.tick();
        self.writes.push((o, v));
        match o {
            0x04 => {
                if v & 1 != 0 {
                    self.reset_since = Some(self.now);
                }
                self.ghc = v & !1;
            }
            0x08 => self.is &= !v,
            0x28 => {
                if v & 2 != 0 && self.firmware_asked_at.is_none() {
                    self.firmware_asked_at = Some(self.now);
                }
                self.bohc = (self.bohc & 1) | (v & !1);
            }
            o if o >= 0x100 => {
                let (n, r) = ((o - 0x100) / 0x80, (o - 0x100) % 0x80 / 4);
                match r {
                    P_IS | P_SERR => self.ports[n].regs[r] &= !v,
                    P_SCTL => {
                        let p = &mut self.ports[n];
                        let det = v & 0xF;
                        if det == 1 {
                            p.link_down = true;
                        } else if det == 0 && p.link_down {
                            p.link_down = false;
                            if !p.reset_useless {
                                p.error = false;
                                p.busy_until = self.now + p.busy_after_reset;
                            }
                        }
                        p.regs[r] = v;
                    }
                    P_CMD => {
                        let p = &mut self.ports[n];
                        // Stopping the engine drops whatever was issued.
                        if v & 1 == 0 {
                            p.regs[P_CI] = 0;
                        }
                        p.regs[r] = v & !((1 << 15) | (1 << 14));
                    }
                    P_CI => {
                        self.ports[n].regs[P_CI] |= v;
                        if v & 1 != 0 {
                            self.run(n);
                        }
                    }
                    _ => self.ports[n].regs[r] = v,
                }
            }
            _ => {}
        }
    }

    /// Runs the command in slot 0 of port `n`.
    fn run(&mut self, n: usize) {
        let dma = self.dma.clone();
        let at = |bus: u64| (bus - DMA_BUS) as usize;
        let p = &mut self.ports[n];
        assert!(p.regs[P_CMD] & 1 != 0, "a command issued with the engine stopped");
        p.commands += 1;
        if p.hang > 0 {
            p.hang -= 1;
            return;
        }
        let list = at(u64::from(p.regs[0]) | u64::from(p.regs[1]) << 32);
        let header = dma.read32(list);
        let table = at(u64::from(dma.read32(list + 8)) | u64::from(dma.read32(list + 12)) << 32);
        assert_eq!(header & 0x1F, 5, "a command frame is 5 dwords");
        assert_eq!(dma.read8(table), 0x27);
        let command = dma.read8(table + 2);
        let mut l = [0u8; 8];
        dma.read_bytes(table + 4, &mut l[0..3]);
        dma.read_bytes(table + 8, &mut l[3..6]);
        let sector = u64::from_le_bytes(l) as usize;
        let count = usize::from(dma.read16(table + 12));
        let pieces = header >> 16;
        let (buffer, length) = if pieces == 1 {
            let b =
                at(u64::from(dma.read32(table + 0x80)) | u64::from(dma.read32(table + 0x84)) << 32);
            (b, (dma.read32(table + 0x8C) & 0x3F_FFFF) as usize + 1)
        } else {
            (0, 0)
        };
        let write = header & (1 << 6) != 0;
        let failed = if p.fail > 0 {
            p.fail -= 1;
            true
        } else {
            match (command, &mut p.disk) {
                (0xEC, Some(d)) => {
                    assert_eq!(length, 512);
                    dma.write_bytes(buffer, &d.identify);
                    false
                }
                (0x25 | 0x35, Some(d)) => {
                    assert_eq!(length, count * 512, "the buffer matches the count");
                    assert_eq!(write, command == 0x35);
                    let range = sector * 512..(sector + count) * 512;
                    if range.end > d.data.len() {
                        true
                    } else {
                        if write {
                            let mut b = vec![0; length];
                            dma.read_bytes(buffer, &mut b);
                            d.data[range].copy_from_slice(&b);
                        } else {
                            dma.write_bytes(buffer, &d.data[range]);
                        }
                        false
                    }
                }
                (0xEA, Some(d)) => {
                    d.flushes += 1;
                    false
                }
                _ => true,
            }
        };
        let moved = if p.lie_moved {
            length as u32 + 512
        } else if failed {
            0
        } else {
            length as u32
        };
        dma.write32(list + 4, moved);
        p.regs[P_CI] &= !1;
        p.error = failed;
        if failed {
            p.regs[P_IS] |= 1 << 30;
            if p.stuck_after_error {
                p.busy_until = u64::MAX;
            }
        } else {
            p.regs[P_IS] |= 1;
        }
        self.is |= 1 << n;
    }
}

/// The controller's registers, as the crate sees them.
pub struct Hba(pub Rc<RefCell<State>>);

impl Registers for Hba {
    fn len(&self) -> usize {
        REGS_SIZE
    }
    fn read8(&self, _: usize) -> u8 {
        panic!("AHCI registers are read 32 bits at a time")
    }
    fn read16(&self, _: usize) -> u16 {
        panic!("AHCI registers are read 32 bits at a time")
    }
    fn read32(&self, o: usize) -> u32 {
        assert!(o.is_multiple_of(4) && o + 4 <= REGS_SIZE, "bad access at {o:#x}");
        self.0.borrow_mut().read(o)
    }
    fn read64(&self, _: usize) -> u64 {
        panic!("AHCI registers are read 32 bits at a time")
    }
    fn write8(&self, _: usize, _: u8) {
        panic!("AHCI registers are written 32 bits at a time")
    }
    fn write16(&self, _: usize, _: u16) {
        panic!("AHCI registers are written 32 bits at a time")
    }
    fn write32(&self, o: usize, v: u32) {
        assert!(o.is_multiple_of(4) && o + 4 <= REGS_SIZE, "bad access at {o:#x}");
        self.0.borrow_mut().write(o, v)
    }
    fn write64(&self, _: usize, _: u64) {
        panic!("AHCI registers are written 32 bits at a time")
    }
}

/// The DMA memory, shared between the crate and the fake controller.
pub struct Shared(pub Rc<Heap>);

impl Registers for Shared {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn read8(&self, o: usize) -> u8 {
        self.0.read8(o)
    }
    fn read16(&self, o: usize) -> u16 {
        self.0.read16(o)
    }
    fn read32(&self, o: usize) -> u32 {
        self.0.read32(o)
    }
    fn read64(&self, o: usize) -> u64 {
        self.0.read64(o)
    }
    fn write8(&self, o: usize, v: u8) {
        self.0.write8(o, v)
    }
    fn write16(&self, o: usize, v: u16) {
        self.0.write16(o, v)
    }
    fn write32(&self, o: usize, v: u32) {
        self.0.write32(o, v)
    }
    fn write64(&self, o: usize, v: u64) {
        self.0.write64(o, v)
    }
    fn read_bytes(&self, o: usize, out: &mut [u8]) {
        self.0.read_bytes(o, out)
    }
    fn write_bytes(&self, o: usize, data: &[u8]) {
        self.0.write_bytes(o, data)
    }
}

/// The fake clock: waiting moves it on.
pub struct FakeClock(pub Rc<RefCell<State>>);

impl crate::Clock for FakeClock {
    fn now_ms(&mut self) -> u64 {
        self.0.borrow().now
    }
    fn wait(&mut self, ms: u64) {
        self.0.borrow_mut().now += ms.max(1);
    }
}
