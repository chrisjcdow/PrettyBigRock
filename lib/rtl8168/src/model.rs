// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! A simulated RTL8168E for the host tests: its registers, a PHY behind `PHYAR`, and the two
//! descriptor rings it walks, sending from and receiving into a real packet area in test
//! memory. Knobs make it misbehave the ways a real chip or cable can.

use crate::{Host, reg};
use core::cell::RefCell;
use pbr_devices::regs::{Heap, Registers};
use std::rc::Rc;

/// Where the fake puts the private DMA memory and the packet area on its bus.
pub const DMA_BUS: u64 = 0x1_0000_0000;
pub const AREA_BUS: u64 = 0x2_0000_0000;

#[derive(Default)]
pub struct State {
    pub regs: Vec<u8>,
    pub isr: u16,
    pub imr: u16,
    pub phyar: u32,
    pub phy: [u16; 32],
    /// Every PHY write, in order.
    pub phy_writes: Vec<(u8, u16)>,
    pub xid: u16,
    pub address: [u8; 6],
    /// The private DMA memory (descriptors).
    pub dma: Option<Rc<Heap>>,
    /// The packet area, in test memory.
    pub area: usize,
    pub area_len: usize,
    /// Where the chip is in each ring.
    pub tx_at: usize,
    pub rx_at: usize,
    /// What it sent.
    pub sent: Vec<Vec<u8>>,
    /// The time, moved on by the fake host.
    pub now: u64,
    /// How many times auto-negotiation was started.
    pub negotiations: u32,
    /// The link comes up when auto-negotiation has been started this many times (never if 0).
    pub link_on_try: u32,
    pub link: bool,
    /// Knobs: the reset never finishes; the PHY never answers; the chip reads as all ones.
    pub reset_stuck: bool,
    pub phy_dead: bool,
    pub gone: bool,
}

pub type Shared = Rc<RefCell<State>>;

pub fn new(xid: u16) -> Shared {
    Rc::new(RefCell::new(State {
        regs: vec![0; reg::SIZE],
        xid,
        address: [0x00, 0xe0, 0x4c, 0x68, 0x01, 0x02],
        phy: [0; 32],
        link_on_try: 1,
        ..State::default()
    }))
}

/// The chip's register block.
pub struct Regs(pub Shared);
/// Its view of the private DMA memory.
pub struct Dma(pub Rc<Heap>);

impl Registers for Dma {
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
}

const OWN: u32 = 1 << 31;
const EOR: u32 = 1 << 30;
const FIRST: u32 = 1 << 29;
const LAST: u32 = 1 << 28;

impl State {
    fn dma(&self) -> Rc<Heap> {
        self.dma.clone().expect("no DMA memory")
    }

    fn area_ptr(&self, bus: u64, len: usize) -> *mut u8 {
        let off = bus.checked_sub(AREA_BUS).expect("DMA outside the area") as usize;
        assert!(off + len <= self.area_len, "DMA past the area's end");
        (self.area + off) as *mut u8
    }

    fn ring_base(&self, at: usize) -> usize {
        let lo = u32::from_le_bytes(self.regs[at..at + 4].try_into().unwrap());
        let hi = u32::from_le_bytes(self.regs[at + 4..at + 8].try_into().unwrap());
        let bus = u64::from(lo) | u64::from(hi) << 32;
        bus.checked_sub(DMA_BUS).expect("a ring outside the DMA memory") as usize
    }

    /// Sends every frame the driver has given it.
    fn transmit(&mut self) {
        let dma = self.dma();
        let base = self.ring_base(reg::TNPDS);
        loop {
            let at = base + self.tx_at * 16;
            let opts = dma.read32(at);
            if opts & OWN == 0 {
                break;
            }
            assert_eq!(opts & (FIRST | LAST), FIRST | LAST, "a frame in pieces");
            let len = (opts & 0x3fff) as usize;
            let p = self.area_ptr(dma.read64(at + 8), len);
            // SAFETY: inside the test's packet area (just checked).
            let frame = unsafe { std::slice::from_raw_parts(p, len) }.to_vec();
            self.sent.push(frame);
            dma.write32(at, opts & !OWN);
            self.isr |= reg::INT_TX_OK;
            self.tx_at = if opts & EOR != 0 { 0 } else { self.tx_at + 1 };
        }
    }

    /// Receives `frame` from the cable: into the next descriptor if the chip owns it, with
    /// `status` (extra bits for the descriptor, such as the error bit) and the length it
    /// reports (normally the frame's and its 4-byte checksum's). False if it had nowhere to
    /// put it.
    pub fn receive(&mut self, frame: &[u8], status: u32, reported: Option<u32>) -> bool {
        let dma = self.dma();
        let base = self.ring_base(reg::RDSAR);
        let at = base + self.rx_at * 16;
        let opts = dma.read32(at);
        if opts & OWN == 0 {
            self.isr |= reg::INT_RX_NO_DESC;
            return false;
        }
        let size = (opts & 0x3fff) as usize;
        let n = (frame.len() + 4).min(size);
        let p = self.area_ptr(dma.read64(at + 8), size);
        let mut bytes = frame.to_vec();
        bytes.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        // SAFETY: inside the area, within the buffer the descriptor gave.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, n) };
        let len = reported.unwrap_or(n as u32);
        dma.write32(at, (opts & EOR) | FIRST | LAST | status | (len & 0x3fff));
        self.isr |= reg::INT_RX_OK;
        self.rx_at = if opts & EOR != 0 { 0 } else { self.rx_at + 1 };
        true
    }

    /// The cable is plugged in or out.
    pub fn set_link(&mut self, up: bool) {
        if self.link != up {
            self.link = up;
            self.isr |= reg::INT_LINK;
        }
    }

    fn phy_access(&mut self, v: u32) {
        let r = ((v >> 16) & 0x1f) as usize;
        if self.phy_dead {
            // Never answers: the flag stays as written.
            self.phyar = v;
            return;
        }
        if v & reg::PHYAR_FLAG != 0 {
            let value = v as u16;
            self.phy_writes.push((r as u8, value));
            // The reset bit clears itself at once; starting auto-negotiation may bring the
            // link up.
            self.phy[r] = if r == 0 { value & !crate::mii::RESET } else { value };
            if r == 0 && value & crate::mii::RESTART_AUTONEG != 0 {
                self.negotiations += 1;
                if self.link_on_try != 0 && self.negotiations >= self.link_on_try {
                    self.set_link(true);
                }
            }
            self.phyar = v & !reg::PHYAR_FLAG;
        } else {
            self.phyar = reg::PHYAR_FLAG | (v & 0x1f_0000) | u32::from(self.phy[r]);
        }
    }

    fn reset(&mut self) {
        self.isr = 0;
        self.imr = 0;
        self.tx_at = 0;
        self.rx_at = 0;
        let keep = self.regs.clone();
        self.regs = vec![0; reg::SIZE];
        // The address survives a reset.
        self.regs[..6].copy_from_slice(&keep[..6]);
    }
}

impl Registers for Regs {
    fn len(&self) -> usize {
        reg::SIZE
    }
    fn read8(&self, o: usize) -> u8 {
        let s = self.0.borrow();
        if s.gone {
            return 0xff;
        }
        match o {
            reg::IDR0..=5 => s.address[o],
            reg::CHIP_CMD if s.reset_stuck => s.regs[o] | reg::CMD_RESET,
            reg::PHY_STATUS => {
                if s.link {
                    reg::PHY_LINK | reg::PHY_1000 | reg::PHY_FULL_DUPLEX
                } else {
                    0
                }
            }
            _ => s.regs[o],
        }
    }
    fn read16(&self, o: usize) -> u16 {
        let s = self.0.borrow();
        if s.gone {
            return 0xffff;
        }
        match o {
            reg::ISR => s.isr,
            reg::IMR => s.imr,
            _ => u16::from_le_bytes([s.regs[o], s.regs[o + 1]]),
        }
    }
    fn read32(&self, o: usize) -> u32 {
        let s = self.0.borrow();
        if s.gone {
            return u32::MAX;
        }
        match o {
            reg::TX_CONFIG => {
                u32::from(s.xid) << 20
                    | u32::from_le_bytes(s.regs[o..o + 4].try_into().unwrap()) & 0xfffff
            }
            reg::PHYAR => s.phyar,
            _ => u32::from_le_bytes(s.regs[o..o + 4].try_into().unwrap()),
        }
    }
    fn read64(&self, o: usize) -> u64 {
        u64::from(self.read32(o)) | u64::from(self.read32(o + 4)) << 32
    }
    fn write8(&self, o: usize, v: u8) {
        let mut s = self.0.borrow_mut();
        match o {
            reg::CHIP_CMD if v & reg::CMD_RESET != 0 => s.reset(),
            reg::TPPOLL if v & reg::TPPOLL_NPQ != 0 => s.transmit(),
            _ => s.regs[o] = v,
        }
    }
    fn write16(&self, o: usize, v: u16) {
        let mut s = self.0.borrow_mut();
        match o {
            reg::ISR => s.isr &= !v,
            reg::IMR => s.imr = v,
            _ => s.regs[o..o + 2].copy_from_slice(&v.to_le_bytes()),
        }
    }
    fn write32(&self, o: usize, v: u32) {
        let mut s = self.0.borrow_mut();
        match o {
            reg::PHYAR => s.phy_access(v),
            _ => s.regs[o..o + 4].copy_from_slice(&v.to_le_bytes()),
        }
    }
    fn write64(&self, o: usize, v: u64) {
        self.write32(o, v as u32);
        self.write32(o + 4, (v >> 32) as u32);
    }
}

/// The fake host: waiting moves the chip's clock on; the log is kept.
pub struct FakeHost {
    pub chip: Shared,
    pub log: Vec<String>,
}

impl Host for FakeHost {
    fn now_ns(&mut self) -> u64 {
        self.chip.borrow().now
    }
    fn wait_us(&mut self, us: u64) {
        self.chip.borrow_mut().now += us.max(1) * 1000;
    }
    fn debug(&mut self, what: core::fmt::Arguments<'_>) {
        self.log.push(what.to_string());
    }
}
