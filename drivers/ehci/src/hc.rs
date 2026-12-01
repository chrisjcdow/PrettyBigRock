// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The EHCI controller: its registers, its two schedules in DMA memory, and transfers
//! (docs/design/0029-usb.md, section 3).
//!
//! **DMA memory** (1 MiB, below 4 GiB, so every address is 32 bits): the frame list's 4 KiB
//! first, then 64 KiB of 128-byte *slots* for queue heads, transfer descriptors and setup
//! packets, then 4 KiB *pages* for data. A transfer copies its data in or out of pages; the
//! class drivers never see a bus address.
//!
//! **One queue head per endpoint in use**, kept in its schedule while the endpoint is used: the
//! asynchronous circle for control and bulk endpoints, the periodic tree for interrupt ones.
//! One transfer at a time per endpoint: a transfer is a chain of transfer descriptors (qTDs)
//! linked into its queue head's overlay while the queue head is idle. A transfer that must be
//! abandoned (a time limit, a device gone) takes its queue head out of the schedule; its memory
//! is freed only once the controller has certainly finished with it (`pbr_usb::pool`).

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{Ordering, fence};
use pbr_devices::regs::Registers;
use pbr_driver::Dma;
use pbr_usb::bus::{Outcome, Target};
use pbr_usb::desc::{PortStatus, Speed};
use pbr_usb::ehci::{
    self, Finished, Pid, Qh, QhEndpoint, Qtd, TERMINATE, cap, op, periodic_masks, qh_link, qh_word,
};
use pbr_usb::periodic::Periodic;
use pbr_usb::pool::{Pool, Release};

/// Where things are in the DMA memory.
const FRAME_LIST: usize = 0;
const FRAMES: usize = 1024;
const SLOTS: usize = 4096;
/// A slot holds a queue head (68 bytes in a controller's 64-bit form), a transfer descriptor or
/// a setup packet.
const SLOT: usize = 128;
const SLOT_COUNT: u16 = 512;
const PAGES: usize = SLOTS + SLOT * SLOT_COUNT as usize;
const PAGE: usize = 4096;
/// The DMA memory the manifest gives.
pub const DMA_SIZE: usize = 1 << 20;

/// What kind of endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Control,
    Bulk,
    Interrupt,
}

/// An endpoint to make a transfer on.
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub target: Target,
    /// Its address with the direction bit (0 for endpoint 0).
    pub endpoint: u8,
    pub kind: Kind,
    pub max_packet: u16,
    /// Interrupt endpoints: how often to poll (1 to 32 ms) and extra packets per microframe.
    pub interval_ms: u32,
    pub extra: u8,
}

/// A finished transfer.
pub struct Done {
    pub id: u64,
    pub outcome: Outcome,
    /// What an IN transfer read (or, for OUT, nothing).
    pub data: Vec<u8>,
    /// How many bytes an OUT transfer sent.
    pub sent: usize,
    /// For a transfer that failed on the bus: the failing qTD's token as the controller left
    /// it, which of the transfer's qTDs it was, and how many bytes it was asked to move. It is
    /// for the log: a real machine's failures need more than "device error" to be understood.
    pub fault: Option<QtdFault>,
}

/// A failed qTD: its token, its place in the transfer, and the bytes it was asked to move.
pub type QtdFault = (u32, usize, usize);

/// Why a transfer couldn't be started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// A transfer on that endpoint is under way.
    Busy,
    /// Not enough memory free just now, or the periodic schedule is full.
    NoRoom,
    /// Too long.
    TooBig,
}

type Key = (u8, u8);

/// An endpoint in use: its queue head.
struct Ep {
    qh: u16,
    periodic: bool,
    /// How the queue head reaches the device: if this changes (address 0, used by each new
    /// device in turn), the queue head is made again.
    reach: (Speed, u16, Option<(u8, u8)>),
    /// The transfer under way, if any.
    busy: Option<u64>,
    /// Transfer descriptors of the last transfer the queue head's overlay may still name; freed
    /// when the next one finishes.
    spent: Vec<u16>,
}

/// A transfer under way.
struct Transfer {
    key: Key,
    /// Its qTDs in order, with how many bytes each was asked to move and its direction.
    qtds: Vec<(u16, usize, Pid)>,
    /// The setup packet's slot (control) and the "stop" qTD (bulk and interrupt IN).
    extra: Vec<u16>,
    pages: Vec<u16>,
    /// Which qTDs carry data (not a control transfer's setup and status stages).
    data: core::ops::Range<usize>,
    input: bool,
    control: bool,
    deadline: Option<u64>,
}

/// The controller.
pub struct Hc<R: Registers> {
    regs: R,
    op: usize,
    dma: Dma,
    bus: u32,
    slots: Pool,
    pages: Pool,
    ports: u8,
    power_control: bool,
    async_head: u16,
    /// The asynchronous circle after its head, in order.
    async_order: Vec<u16>,
    eps: BTreeMap<Key, Ep>,
    transfers: BTreeMap<u64, Transfer>,
    periodic: Periodic,
    /// Queue heads taken out for addresses that have gone, until their memory is freed.
    retired: Vec<(u8, u16)>,
    /// The data toggle a bulk endpoint had when its queue head was taken out, for the next.
    toggles: BTreeMap<Key, bool>,
}

/// What can stop the controller from starting.
#[derive(Clone, Copy, Debug)]
pub enum StartError {
    /// It didn't halt, or didn't come out of reset, in time.
    Stuck(&'static str),
    /// The DMA memory is too small, or above 4 GiB.
    Memory,
}

fn slot_at(s: u16) -> usize {
    SLOTS + SLOT * usize::from(s)
}

fn page_at(p: u16) -> usize {
    PAGES + PAGE * usize::from(p)
}

impl<R: Registers> Hc<R> {
    /// Stops and resets the controller, builds the schedules and starts it (EHCI 1.0, section
    /// 4.1). `wait` sleeps the milliseconds given; `interrupts` turns its interrupts on.
    pub fn start(
        regs: R,
        dma: Dma,
        interrupts: bool,
        mut wait: impl FnMut(u64),
    ) -> Result<Hc<R>, StartError> {
        let bus = u32::try_from(dma.bus()).map_err(|_| StartError::Memory)?;
        if dma.len() < DMA_SIZE || u64::from(bus) + DMA_SIZE as u64 > 1 << 32 {
            return Err(StartError::Memory);
        }
        let op = usize::from(regs.read8(cap::CAPLENGTH));
        let hcs = regs.read32(cap::HCSPARAMS);
        let hcc = regs.read32(cap::HCCPARAMS);
        let w = |r: &R, o: usize, v: u32| r.write32(op + o, v);
        let rd = |r: &R, o: usize| r.read32(op + o);
        // Stop it, and wait for it to say it has halted.
        w(&regs, op::USBCMD, rd(&regs, op::USBCMD) & !op::CMD_RUN);
        let mut t = 0;
        while rd(&regs, op::USBSTS) & op::STS_HALTED == 0 {
            if t >= 20 {
                return Err(StartError::Stuck("it doesn't halt"));
            }
            wait(1);
            t += 1;
        }
        w(&regs, op::USBCMD, op::CMD_RESET);
        let mut t = 0;
        while rd(&regs, op::USBCMD) & op::CMD_RESET != 0 {
            if t >= 250 {
                return Err(StartError::Stuck("it doesn't come out of reset"));
            }
            wait(1);
            t += 1;
        }
        // Zero all of the memory: every structure starts from nothing.
        for at in (0..DMA_SIZE).step_by(4) {
            dma.write32(at, 0);
        }
        let mut hc = Hc {
            regs,
            op,
            dma,
            bus,
            slots: Pool::new(SLOT_COUNT),
            pages: Pool::new(((DMA_SIZE - PAGES) / PAGE) as u16),
            ports: cap::ports(hcs),
            power_control: cap::port_power_control(hcs),
            async_head: 0,
            async_order: Vec::new(),
            eps: BTreeMap::new(),
            transfers: BTreeMap::new(),
            periodic: Periodic::new(),
            retired: Vec::new(),
            toggles: BTreeMap::new(),
        };
        let head = hc.slots.take().ok_or(StartError::Memory)?;
        hc.async_head = head;
        hc.write_qh(head, &Qh::async_head(hc.slot_bus(head)));
        for f in 0..FRAMES {
            hc.dma.write32(FRAME_LIST + 4 * f, TERMINATE);
        }
        if cap::addresses_64(hcc) {
            hc.w(op::CTRLDSSEGMENT, 0);
        }
        hc.w(op::PERIODICLISTBASE, bus + FRAME_LIST as u32);
        hc.w(op::ASYNCLISTADDR, hc.slot_bus(head));
        let enable = op::STS_USBINT
            | op::STS_ERROR
            | op::STS_PORT_CHANGE
            | op::STS_HOST_ERROR
            | op::STS_DOORBELL;
        hc.w(op::USBINTR, if interrupts { enable } else { 0 });
        fence(Ordering::SeqCst);
        hc.w(op::USBCMD, op::CMD_RUN | op::CMD_PERIODIC | op::CMD_ASYNC | op::CMD_ITC_1);
        // Every port is this controller's, not a companion's.
        hc.w(op::CONFIGFLAG, 1);
        wait(5);
        if hc.r(op::USBSTS) & op::STS_HALTED != 0 {
            return Err(StartError::Stuck("it doesn't run"));
        }
        Ok(hc)
    }

    /// How many companion controllers the controller says it has (not supported in M7).
    pub fn companions(&self) -> u8 {
        cap::companions(self.regs.read32(cap::HCSPARAMS))
    }

    pub fn ports(&self) -> u8 {
        self.ports
    }

    fn r(&self, o: usize) -> u32 {
        self.regs.read32(self.op + o)
    }

    fn w(&self, o: usize, v: u32) {
        self.regs.write32(self.op + o, v)
    }

    fn slot_bus(&self, s: u16) -> u32 {
        self.bus + slot_at(s) as u32
    }

    fn page_bus(&self, p: u16) -> u32 {
        self.bus + page_at(p) as u32
    }

    fn write_words(&self, at: usize, words: &[u32]) {
        for (i, w) in words.iter().enumerate() {
            self.dma.write32(at + 4 * i, *w);
        }
    }

    fn write_qh(&self, s: u16, q: &Qh) {
        self.write_words(slot_at(s), &q.0);
    }

    fn qh_word(&self, s: u16, word: usize) -> u32 {
        self.dma.read32(slot_at(s) + 4 * word)
    }

    fn set_qh_word(&self, s: u16, word: usize, v: u32) {
        self.dma.write32(slot_at(s) + 4 * word, v)
    }

    // ---- interrupts and housekeeping ----

    /// Reads and clears the controller's status: the bits that were set (`USBSTS`).
    pub fn status(&mut self) -> u32 {
        let s = self.r(op::USBSTS);
        let handled = s & op::STS_ACK;
        if handled != 0 {
            self.w(op::USBSTS, handled);
        }
        if s & op::STS_DOORBELL != 0 {
            self.slots.doorbell_answered();
            self.pages.doorbell_answered();
        }
        if s & op::STS_HOST_ERROR != 0 {
            // It has stopped, and touches nothing any more.
            self.slots.controller_stopped();
            self.pages.controller_stopped();
        }
        s
    }

    /// Frees what waits for frames to pass, and rings the doorbell for what waits for it.
    pub fn housekeeping(&mut self) {
        let frame = ((self.r(op::FRINDEX) >> 3) & 0x7FF) as u16;
        self.slots.frame(frame);
        self.pages.frame(frame);
        // One doorbell at a time for both pools: a second ring while the first is unanswered
        // could be answered by the first.
        if !self.slots.ringing() && !self.pages.ringing() {
            let a = self.slots.ring();
            let b = self.pages.ring();
            if a || b {
                self.w(op::USBCMD, self.r(op::USBCMD) | op::CMD_DOORBELL);
            }
        }
        let slots = &self.slots;
        self.retired.retain(|&(_, s)| slots.is_waiting(s));
    }

    /// True if housekeeping has more to do soon: memory waiting for frames or the doorbell.
    pub fn waiting(&self) -> bool {
        self.slots.waiting_for_frames()
            || self.pages.waiting_for_frames()
            || self.slots.ringing()
            || self.pages.ringing()
            || !self.retired.is_empty()
    }

    // ---- root ports ----

    fn portsc(&self, port: u8) -> u32 {
        self.r(op::portsc(port))
    }

    /// Writes a port's register without clearing its change bits by accident (they are cleared
    /// by writing 1s).
    fn set_portsc(&self, port: u8, f: impl FnOnce(u32) -> u32) {
        let v = self.portsc(port) & !op::PORT_CHANGES;
        self.w(op::portsc(port), f(v));
    }

    pub fn root_status(&self, port: u8) -> PortStatus {
        let v = self.portsc(port);
        PortStatus {
            connected: v & op::PORT_CONNECT != 0,
            enabled: v & op::PORT_ENABLED != 0,
            over_current: v & op::PORT_OVER_CURRENT != 0,
            resetting: v & op::PORT_RESET != 0,
            powered: v & op::PORT_POWER != 0 || !self.power_control,
            speed: Some(Speed::High),
            connect_changed: v & op::PORT_CONNECT_CHANGE != 0,
            enable_changed: v & op::PORT_ENABLE_CHANGE != 0,
            over_current_changed: v & op::PORT_OVER_CURRENT_CHANGE != 0,
            reset_changed: false,
        }
    }

    pub fn root_clear_changes(&self, port: u8) {
        let v = self.portsc(port);
        // Writing the change bits that are set clears them; the rest is written as it was.
        self.w(op::portsc(port), v);
    }

    pub fn root_reset(&self, port: u8, on: bool, mut wait: impl FnMut(u64)) {
        if on {
            self.set_portsc(port, |v| (v | op::PORT_RESET) & !op::PORT_ENABLED);
        } else {
            self.set_portsc(port, |v| v & !op::PORT_RESET);
            // The controller takes up to 2 ms to finish the reset.
            for _ in 0..4 {
                if self.portsc(port) & op::PORT_RESET == 0 {
                    break;
                }
                wait(1);
            }
        }
    }

    pub fn root_power(&self, port: u8, on: bool) {
        if self.power_control {
            self.set_portsc(port, |v| if on { v | op::PORT_POWER } else { v & !op::PORT_POWER });
        }
    }

    pub fn root_disable(&self, port: u8) {
        self.set_portsc(port, |v| v & !op::PORT_ENABLED);
    }

    // ---- endpoints ----

    /// The queue head for `spec`'s endpoint, made and put in its schedule if it isn't yet.
    fn endpoint(&mut self, spec: &Spec) -> Result<u16, Refused> {
        let key = (spec.target.address, spec.endpoint);
        let reach = (spec.target.speed, spec.max_packet, spec.target.tt);
        match self.eps.get(&key) {
            Some(ep) if ep.reach == reach => return Ok(ep.qh),
            Some(_) => self.retire_endpoint(key),
            None => {}
        }
        let qh = self.slots.take().ok_or(Refused::NoRoom)?;
        let control = spec.kind == Kind::Control;
        let mut e = QhEndpoint {
            address: spec.target.address,
            endpoint: spec.endpoint & 0x0F,
            speed: spec.target.speed,
            max_packet: spec.max_packet,
            control,
            tt: spec.target.tt,
            s_mask: 0,
            c_mask: 0,
            mult: 1 + spec.extra,
        };
        let toggle = self.toggles.remove(&key).unwrap_or(false);
        if spec.kind == Kind::Interrupt {
            let placed = match self.periodic.add(u32::from(qh), spec.interval_ms) {
                Ok(p) => p,
                Err(_) => {
                    self.slots.free(qh);
                    return Err(Refused::NoRoom);
                }
            };
            (e.s_mask, e.c_mask) = periodic_masks(placed.microframe, spec.target.tt.is_some());
            self.write_qh(qh, &Qh::new(&e, TERMINATE, true, toggle));
            self.eps.insert(key, Ep { qh, periodic: true, reach, busy: None, spent: Vec::new() });
            self.relink_periodic(None);
        } else {
            // Into the circle, just after its head.
            let head = self.async_head;
            let next = self.qh_word(head, qh_word::LINK);
            self.write_qh(qh, &Qh::new(&e, next, false, toggle));
            fence(Ordering::SeqCst);
            self.set_qh_word(head, qh_word::LINK, qh_link(self.slot_bus(qh)));
            self.async_order.insert(0, qh);
            self.eps.insert(key, Ep { qh, periodic: false, reach, busy: None, spent: Vec::new() });
        }
        Ok(qh)
    }

    /// Writes every periodic queue head's link and the frame list from the plan. `removed`, a
    /// queue head just taken out, keeps its own link: the controller may be on it still, and
    /// must find its way on.
    fn relink_periodic(&mut self, removed: Option<u16>) {
        let link =
            |hc: &Self, id: Option<u32>| id.map_or(TERMINATE, |q| qh_link(hc.slot_bus(q as u16)));
        let ids: Vec<u32> = self.periodic.entries().map(|(id, _)| id).collect();
        for id in ids {
            if Some(id as u16) != removed {
                let l = link(self, self.periodic.next(id));
                self.set_qh_word(id as u16, qh_word::LINK, l);
            }
        }
        fence(Ordering::SeqCst);
        let heads = self.periodic.heads();
        for f in 0..FRAMES {
            let l = link(self, heads[f % heads.len()]);
            self.dma.write32(FRAME_LIST + 4 * f, l);
        }
    }

    /// Takes endpoint `key`'s queue head out of its schedule; it and what hangs from it are
    /// freed once the controller has certainly moved on.
    fn retire_endpoint(&mut self, key: Key) {
        let Some(ep) = self.eps.remove(&key) else { return };
        // Bulk endpoints keep their data toggle in the queue head: remembered for the next.
        let token = self.qh_word(ep.qh, qh_word::TOKEN);
        if !ep.periodic && key.1 != 0 {
            self.toggles.insert(key, ehci::toggle(token));
        }
        let release = if ep.periodic {
            self.periodic.remove(u32::from(ep.qh));
            self.relink_periodic(Some(ep.qh));
            Release::AfterFrame(((self.r(op::FRINDEX) >> 3) & 0x7FF) as u16)
        } else {
            let at = self.async_order.iter().position(|&q| q == ep.qh);
            if let Some(i) = at {
                let prev = if i == 0 { self.async_head } else { self.async_order[i - 1] };
                let next = self.qh_word(ep.qh, qh_word::LINK);
                self.set_qh_word(prev, qh_word::LINK, next);
                self.async_order.remove(i);
            }
            Release::Doorbell
        };
        self.slots.retire(ep.qh, release);
        for s in ep.spent {
            self.slots.retire(s, release);
        }
        if let Some(id) = ep.busy
            && let Some(t) = self.transfers.remove(&id)
        {
            for (s, _, _) in t.qtds {
                self.slots.retire(s, release);
            }
            for s in t.extra {
                self.slots.retire(s, release);
            }
            for p in t.pages {
                self.pages.retire(p, release);
            }
        }
        self.retired.push((key.0, ep.qh));
    }

    /// True if a transfer is under way on that endpoint.
    pub fn busy(&self, address: u8, endpoint: u8) -> bool {
        self.eps.get(&(address, endpoint)).is_some_and(|e| e.busy.is_some())
    }

    /// True once nothing of `address`'s is left for the controller to read.
    pub fn released(&self, address: u8) -> bool {
        !self.eps.keys().any(|k| k.0 == address) && !self.retired.iter().any(|r| r.0 == address)
    }

    // ---- transfers ----

    /// Starts transfer `id` on `spec`'s endpoint: a control transfer if `setup` is given (with
    /// `out` to send, or `in_len` bytes to read), otherwise bulk or interrupt, OUT if `out` is
    /// not empty. `timeout_ms` of `None` waits for ever (an interrupt IN endpoint).
    #[allow(clippy::too_many_arguments)] // each is a different part of the transfer
    pub fn submit(
        &mut self,
        id: u64,
        spec: &Spec,
        setup: Option<[u8; 8]>,
        out: &[u8],
        in_len: usize,
        timeout_ms: Option<u32>,
        now_ms: u64,
    ) -> Result<(), Refused> {
        let key = (spec.target.address, spec.endpoint);
        if self.busy(key.0, key.1) {
            return Err(Refused::Busy);
        }
        let input = if setup.is_some() { in_len > 0 } else { spec.endpoint & 0x80 != 0 };
        let len = if input { in_len } else { out.len() };
        if len > 65536 {
            return Err(Refused::TooBig);
        }
        let npages = len.div_ceil(PAGE);
        let ndata = len.div_ceil(ehci::QTD_MAX).max(usize::from(setup.is_none()));
        // qTDs: setup and status for control; a stop qTD for bulk and interrupt IN.
        let nqtds = ndata + if setup.is_some() { 2 } else { 0 };
        let nextra = usize::from(setup.is_some()) + usize::from(setup.is_none() && input);
        if self.slots.free_count() < nqtds + nextra + 1 || self.pages.free_count() < npages {
            return Err(Refused::NoRoom);
        }
        let qh = self.endpoint(spec)?;
        let pages = self.pages.take_many(npages).ok_or(Refused::NoRoom)?;
        let qtds: Vec<u16> = (0..nqtds).filter_map(|_| self.slots.take()).collect();
        let extra: Vec<u16> = (0..nextra).filter_map(|_| self.slots.take()).collect();
        if !input {
            for (i, chunk) in out.chunks(PAGE).enumerate() {
                self.dma.write_bytes(page_at(pages[i]), chunk);
            }
        }
        let bus = |hc: &Self, s: u16| hc.slot_bus(s);
        let mut plan: Vec<(u16, usize, Pid)> = Vec::new();
        let data_pid = if input { Pid::In } else { Pid::Out };
        let (data_start, stop) = if let Some(packet) = setup {
            let s = extra[0];
            self.dma.write_bytes(slot_at(s), &packet);
            (1, None)
        } else {
            (0, if input { Some(extra[0]) } else { None })
        };
        if let Some(stop) = stop {
            self.write_words(slot_at(stop), &Qtd::stop().0);
        }
        let mut words: Vec<[u32; ehci::QTD_WORDS]> = Vec::new();
        let last = nqtds - 1;
        let alt_for_data =
            if setup.is_some() { Some(bus(self, qtds[last])) } else { stop.map(|s| bus(self, s)) };
        if let Some(packet_slot) = setup.map(|_| extra[0]) {
            // The setup stage: 8 bytes from the setup slot (a slot, not a page: aligned to 128).
            let mut q = Qtd::new(Pid::Setup, 8, &[], Some(bus(self, qtds[1])), None, false, false);
            q.0[3] = bus(self, packet_slot);
            words.push(q.0);
            plan.push((qtds[0], 8, Pid::Setup));
        }
        let mut left = len;
        for d in 0..ndata {
            let i = data_start + d;
            let n = left.min(ehci::QTD_MAX);
            left -= n;
            let first_page = d * (ehci::QTD_MAX / PAGE);
            let these: Vec<u32> = pages
                .iter()
                .skip(first_page)
                .take(n.div_ceil(PAGE))
                .map(|&p| self.page_bus(p))
                .collect();
            let next = if i < last { Some(bus(self, qtds[i + 1])) } else { None };
            let alt = if input { alt_for_data } else { None };
            // Control data starts with toggle 1; the others' toggles are the queue head's.
            let q = Qtd::new(data_pid, n, &these, next, alt, setup.is_some(), i == last);
            words.push(q.0);
            plan.push((qtds[i], n, data_pid));
        }
        if setup.is_some() {
            // The status stage: the other way, no data, toggle 1.
            let pid = if input { Pid::Out } else { Pid::In };
            let q = Qtd::new(pid, 0, &[], None, None, true, true);
            words.push(q.0);
            plan.push((qtds[last], 0, pid));
        }
        for ((s, _, _), w) in plan.iter().zip(&words) {
            self.write_words(slot_at(*s), w);
        }
        fence(Ordering::SeqCst);
        // Into the queue head's overlay: the controller follows `NEXT` when it finds the overlay
        // inactive. A halted overlay (after an error) is made inactive again, keeping its toggle.
        let token = self.qh_word(qh, qh_word::TOKEN);
        self.set_qh_word(qh, qh_word::NEXT, bus(self, qtds[0]));
        self.set_qh_word(qh, qh_word::ALTERNATE, TERMINATE);
        if token & (ehci::status::HALTED | ehci::status::ACTIVE) != 0 {
            self.set_qh_word(qh, qh_word::TOKEN, token & (1 << 31));
        }
        fence(Ordering::SeqCst);
        let data = data_start..data_start + ndata;
        let deadline = timeout_ms.map(|t| now_ms + u64::from(t.max(1)));
        let control = setup.is_some();
        self.transfers
            .insert(id, Transfer { key, qtds: plan, extra, pages, data, input, control, deadline });
        if let Some(ep) = self.eps.get_mut(&key) {
            ep.busy = Some(id);
        }
        Ok(())
    }

    /// Looks at every transfer under way: those finished (or past their time) are returned.
    pub fn scan(&mut self, now_ms: u64) -> Vec<Done> {
        fence(Ordering::SeqCst);
        let ids: Vec<u64> = self.transfers.keys().copied().collect();
        let mut done = Vec::new();
        for id in ids {
            let Some(t) = self.transfers.get(&id) else { continue };
            match self.state(t) {
                Some((outcome, moved, fault)) => {
                    let mut data = Vec::new();
                    if t.input && outcome == Outcome::Done {
                        data = vec![0u8; moved];
                        for (i, chunk) in data.chunks_mut(PAGE).enumerate() {
                            self.dma.read_bytes(page_at(t.pages[i]), chunk);
                        }
                    }
                    let sent = if t.input { 0 } else { moved };
                    self.finish(id);
                    done.push(Done { id, outcome, data, sent, fault });
                }
                None if t.deadline.is_some_and(|d| d <= now_ms) => {
                    self.cancel(id);
                    let timed_out = Outcome::TimedOut;
                    done.push(Done {
                        id,
                        outcome: timed_out,
                        data: Vec::new(),
                        sent: 0,
                        fault: None,
                    });
                }
                None => {}
            }
        }
        done
    }

    /// How transfer `t` has ended, with how many data bytes it moved and, if it failed on the
    /// bus, the failing qTD (see [`Done::fault`]); `None` while under way.
    fn state(&self, t: &Transfer) -> Option<(Outcome, usize, Option<QtdFault>)> {
        let mut moved = 0;
        for (i, &(s, asked, _)) in t.qtds.iter().enumerate() {
            let token = self.dma.read32(slot_at(s) + 8);
            let fault = Some((token, i, asked));
            match ehci::finished(token, asked) {
                Finished::Active => return None,
                Finished::Done { left } => {
                    if t.data.contains(&i) {
                        moved += asked - left;
                        // A short packet ends the data: for control the status stage follows,
                        // for the others the controller stopped at the stop qTD.
                        if left > 0 && t.input {
                            if t.control {
                                // Control: wait for the status stage, the last.
                                let status = t.qtds[t.qtds.len() - 1].0;
                                let token = self.dma.read32(slot_at(status) + 8);
                                return match ehci::finished(token, 0) {
                                    Finished::Active => None,
                                    Finished::Done { .. } => Some((Outcome::Done, moved, None)),
                                    Finished::Stalled => Some((Outcome::Stalled, moved, None)),
                                    _ => Some((
                                        Outcome::DeviceError,
                                        moved,
                                        Some((token, t.qtds.len() - 1, 0)),
                                    )),
                                };
                            }
                            return Some((Outcome::Done, moved, None));
                        }
                    }
                }
                Finished::Stalled => return Some((Outcome::Stalled, moved, None)),
                Finished::Babble | Finished::BusError | Finished::BufferError => {
                    return Some((Outcome::DeviceError, moved, fault));
                }
            }
        }
        Some((Outcome::Done, moved, None))
    }

    /// A transfer has finished: its memory is freed (all but what the queue head's overlay may
    /// still name, freed after the next).
    fn finish(&mut self, id: u64) {
        let Some(t) = self.transfers.remove(&id) else { return };
        for p in &t.pages {
            self.pages.free(*p);
        }
        let Some(ep) = self.eps.get_mut(&t.key) else { return };
        ep.busy = None;
        for s in core::mem::take(&mut ep.spent) {
            self.slots.free(s);
        }
        ep.spent = t.qtds.iter().map(|q| q.0).chain(t.extra.iter().copied()).collect();
    }

    /// Abandons transfer `id`: its endpoint's queue head is taken out (and made again for the
    /// next transfer), since the controller may be part-way through it.
    pub fn cancel(&mut self, id: u64) {
        if let Some(key) = self.transfers.get(&id).map(|t| t.key) {
            self.retire_endpoint(key);
        }
    }

    /// Resets the host's side of an endpoint after `CLEAR_FEATURE(ENDPOINT_HALT)`: its queue
    /// head goes, so the next starts with data toggle 0.
    pub fn reset_endpoint(&mut self, address: u8, endpoint: u8) {
        let key = (address, endpoint);
        if self.eps.get(&key).is_some_and(|e| e.busy.is_none()) {
            self.retire_endpoint(key);
        }
        self.toggles.remove(&key);
    }

    /// Device `address` has gone: every transfer to it ends, unreported; returns their ids.
    pub fn forget(&mut self, address: u8) -> Vec<u64> {
        let ids: Vec<u64> =
            self.transfers.iter().filter(|(_, t)| t.key.0 == address).map(|(i, _)| *i).collect();
        let keys: Vec<Key> = self.eps.keys().filter(|k| k.0 == address).copied().collect();
        for k in keys {
            self.retire_endpoint(k);
            self.toggles.remove(&k);
        }
        ids
    }

    /// The earliest time limit of a transfer under way (milliseconds).
    pub fn next_deadline(&self) -> Option<u64> {
        self.transfers.values().filter_map(|t| t.deadline).min()
    }
}
