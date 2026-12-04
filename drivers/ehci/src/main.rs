// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The EHCI (USB 2) host driver (docs/design/0029-usb.md, section 3): one process per
//! controller. It owns the controller's registers, DMA memory and interrupt; drives every hub
//! on its bus (`pbr_usb::bus`); tells the device manager what is plugged in (`pbr.usb.host`);
//! and serves `pbr.usb` to the class driver of each interface, one badge each (a badge is the
//! number the kernel stamps on each capability the driver hands out, so that a request says
//! whose it is).
//!
//! The whole driver is one thread that never blocks: everything is a step started by a
//! request, an interrupt or a timer (`lib/driver`'s loop, with `next_wake`).

#![no_std]
#![no_main]

extern crate alloc;

mod hc;

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;
use granite::endpoint::{Endpoint, ReplyCap};
use granite::message::Incoming;
use granite::notification::Notification;
use granite::sys::rights;
use granite::time;
use hc::{Done, Hc, Kind, Refused, Spec};
use pbr_devices::msi;
use pbr_devices::pci::{self, command};
use pbr_devices::regs::Registers;
use pbr_driver::{CLIENT_BADGE, Device, Mmio, Service, serve};
use pbr_interfaces::pbr_usb::{self as usb, UsbError};
use pbr_interfaces::pbr_usb_host::{self as usb_host, Change, ChangeKind, Interface, UsbHostError};
use pbr_usb::bus::{Added, Bus, ClassControl, Event, Outcome, Target, Transport};
use pbr_usb::desc::{self, EndpointKind, PortStatus, Setup, Speed};
use pbr_usb::rules::{self, Refusal};

granite::main!(main);

/// The configuration-space register holding BAR 0, the registers' address.
const BAR0_REGISTER: u16 = 0x10;
/// The first badge given to a class driver's capability; each `open` gets the next.
const FIRST_BADGE: u64 = 0x1000;
/// Ids of transfers made for class drivers have this bit set; the bus logic's tokens don't.
const CLASS: u64 = 1 << 63;
/// How often to look at the controller when it has no interrupt.
const POLL_MS: u64 = 10;
/// The most changes `pbr.usb.host.changes` returns at once.
const CHANGES_AT_ONCE: usize = 8;
/// The most changes kept for the device manager before the oldest are dropped (it reads them
/// as they come; this only bounds memory if it stops).
const MAX_CHANGES: usize = 512;

fn main(mut start: granite::Start) -> i32 {
    let device = match Device::from_start(&mut start) {
        Ok(d) => d,
        Err(e) => {
            granite::println!("ehci: {e}");
            return 1;
        }
    };
    match run(device) {
        Ok(never) => match never {},
        Err(why) => {
            granite::println!("ehci: {why}");
            1
        }
    }
}

/// The controller's registers: a window into the page the device manager gave (EHCI's are 1
/// KiB; where they start in the page comes from the BAR's address).
struct Window {
    page: Mmio,
    at: usize,
}

impl Registers for Window {
    fn len(&self) -> usize {
        self.page.len() - self.at
    }
    fn read8(&self, o: usize) -> u8 {
        self.page.read8(self.at + o)
    }
    fn read16(&self, o: usize) -> u16 {
        self.page.read16(self.at + o)
    }
    fn read32(&self, o: usize) -> u32 {
        self.page.read32(self.at + o)
    }
    fn read64(&self, o: usize) -> u64 {
        self.page.read64(self.at + o)
    }
    fn write8(&self, o: usize, v: u8) {
        self.page.write8(self.at + o, v)
    }
    fn write16(&self, o: usize, v: u16) {
        self.page.write16(self.at + o, v)
    }
    fn write32(&self, o: usize, v: u32) {
        self.page.write32(self.at + o, v)
    }
    fn write64(&self, o: usize, v: u64) {
        self.page.write64(self.at + o, v)
    }
}

fn now_ms() -> u64 {
    time::now() / 1_000_000
}

fn run(mut dev: Device) -> Result<core::convert::Infallible, &'static str> {
    let mut cfg = dev.config.take().ok_or("no configuration space")?;
    let host_ep = dev.host.take().ok_or("no endpoint to the device manager")?;
    let dma = dev.dma.take().ok_or("no DMA memory")?;
    let at = dev.args.split_whitespace().find_map(|w| w.strip_prefix("at=")).unwrap_or("?");
    let controller = String::from(at);

    // A message-signalled interrupt if the device manager gave one (its address isn't 0);
    // otherwise a wired line, perhaps shared with other devices (Roxy's two controllers share
    // one), which the driver acknowledges whether or not the interrupt was its controller's.
    let msi_given = dev.irqs.first().is_some_and(|i| i.message.address != 0);
    let mut set = command::MEMORY | command::BUS_MASTER;
    if msi_given {
        set |= command::INTX_DISABLE;
    }
    pci::update_command(&mut cfg, set, if msi_given { 0 } else { command::INTX_DISABLE });
    if msi_given {
        let (caps, _) = pci::capabilities(&mut cfg);
        let info = msi::info(&mut cfg, &caps).ok_or("an MSI was given, but the device has none")?;
        msi::enable(&mut cfg, &info, dev.irqs[0].message)
            .map_err(|_| "MSI can't reach the kernel")?;
    }
    let interrupts = !dev.irqs.is_empty();
    let page = dev.bars[0].take().ok_or("BAR 0 (the registers) wasn't given")?;
    let offset = (pci::Config::read(&mut cfg, BAR0_REGISTER) & 0xFE0) as usize;
    if offset >= page.len() {
        return Err("BAR 0 isn't where it says");
    }
    let regs = Window { page, at: offset };

    let service = Endpoint::create().map_err(|_| "can't make an endpoint")?;
    dev.bind_interrupts(&service).map_err(|e| e.0)?;
    let hc = Hc::start(regs, dma, interrupts, time::sleep_ms).map_err(|e| match e {
        hc::StartError::Stuck(why) => why,
        hc::StartError::Memory => "its DMA memory is too small or above 4 GiB",
    })?;
    if hc.companions() > 0 {
        granite::println!(
            "ehci: {} companion controllers; low- and full-speed devices on its own ports need them, \
             which M7 doesn't drive.",
            hc.companions()
        );
    }
    granite::println!(
        "ehci: {} ports, {}.",
        hc.ports(),
        if !interrupts {
            "polled"
        } else if msi_given {
            "MSI"
        } else {
            "a wired line"
        }
    );
    let mut d = Ehci {
        hc,
        bus: Bus::new(&controller),
        dev,
        interrupts,
        service,
        watch: None,
        changes: VecDeque::new(),
        interfaces: BTreeMap::new(),
        badges: BTreeMap::new(),
        opened: BTreeMap::new(),
        next_badge: FIRST_BADGE,
        next_id: 1,
        class: BTreeMap::new(),
        controls: BTreeMap::new(),
        failed: Vec::new(),
        gone: Vec::new(),
        faults_logged: 0,
    };
    d.with_bus(|b, t| b.start(now_ms(), t));
    let own = d
        .service
        .mint(CLIENT_BADGE, rights::SEND | rights::TRANSFER | rights::DUPLICATE)
        .map_err(|_| "can't make the device manager's capability")?;
    let mut parent = pbr_interfaces::pbr_driver_host::Client::new(host_ep);
    parent.set_deadline(time::after_ms(pbr_driver::READY_MS));
    parent.ready(own.0).map_err(|_| "the device manager didn't take the endpoint")?;
    // Served through a copy: the driver keeps the original, to mint class drivers' badges from.
    let service =
        Endpoint(d.service.0.duplicate(rights::ALL).map_err(|_| "can't copy the endpoint")?);
    serve(&service, buffer_size(), &mut d)
}

/// The largest request either interface can bring (class drivers' `pbr.usb`, and the device
/// manager's `pbr.usb.host`).
fn buffer_size() -> usize {
    let (a, b) = (usb::REQUEST_BUFFER, usb_host::REQUEST_BUFFER);
    if a > b { a } else { b }
}

/// A class driver's transfer waiting for the controller.
enum Pending {
    BulkOut(usb::bulk_out::Reply),
    BulkIn(usb::bulk_in::Reply),
    InterruptIn(usb::interrupt_in::Reply),
    InterruptOut(usb::interrupt_out::Reply),
}

/// A class driver's control transfer waiting for the bus logic.
enum Control {
    Plain(usb::control::Reply),
    /// `clear_halt`: once the device has cleared it, the host's side is reset too.
    ClearHalt(usb::clear_halt::Reply, u8, u8),
}

struct Ehci {
    hc: Hc<Window>,
    bus: Bus,
    dev: Device,
    interrupts: bool,
    service: Endpoint,
    /// The device manager's watch.
    watch: Option<(Notification, u64)>,
    changes: VecDeque<Change>,
    /// What `pbr.usb.host` says of each interface plugged in, by its number.
    interfaces: BTreeMap<u32, Interface>,
    /// Which interface each class driver's badge reaches.
    badges: BTreeMap<u64, u32>,
    /// For each interface opened, its badge and the capability it was minted as (kept so that
    /// every copy made from it can be revoked, cutting the class driver off).
    opened: BTreeMap<u32, (u64, Endpoint)>,
    next_badge: u64,
    next_id: u64,
    /// Class drivers' transfers, by id: the badge they came through, the endpoint, and the reply.
    class: BTreeMap<u64, (u64, u8, Pending)>,
    /// Class drivers' control transfers, by token.
    controls: BTreeMap<u64, (u64, Control)>,
    /// The bus logic's transfers the controller refused at once.
    failed: Vec<(u64, Outcome)>,
    /// Transfers ended because their device went.
    gone: Vec<u64>,
    /// How many class transfers' bus failures have been logged (at most `MAX_FAULTS_LOGGED`).
    faults_logged: u32,
}

/// The most class transfers' bus failures logged, so that a failing device doesn't fill the log.
const MAX_FAULTS_LOGGED: u32 = 16;

/// The bus logic's view of the controller.
struct Port<'a> {
    hc: &'a mut Hc<Window>,
    failed: &'a mut Vec<(u64, Outcome)>,
    gone: &'a mut Vec<u64>,
}

impl Ehci {
    fn transport(&mut self) -> Port<'_> {
        Port { hc: &mut self.hc, failed: &mut self.failed, gone: &mut self.gone }
    }

    /// Runs the bus logic with the controller: `f` is given both.
    fn with_bus(&mut self, f: impl FnOnce(&mut Bus, &mut Port<'_>)) {
        let mut bus = core::mem::replace(&mut self.bus, Bus::new(""));
        {
            let mut t = self.transport();
            f(&mut bus, &mut t);
        }
        self.bus = bus;
    }

    /// Looks at the controller, then does whatever follows from it until nothing more does.
    fn pump(&mut self) {
        let status = self.hc.status();
        if status & pbr_usb::ehci::op::STS_HOST_ERROR != 0 {
            // It has stopped; the device manager starts the driver again from reset.
            granite::println!("ehci: the controller couldn't reach memory, and has stopped.");
            granite::process::exit(3);
        }
        let now = now_ms();
        if status & pbr_usb::ehci::op::STS_PORT_CHANGE != 0 {
            self.with_bus(|b, t| b.root_changed(now, t));
        }
        for _ in 0..64 {
            self.hc.housekeeping();
            let done = self.hc.scan(now_ms());
            let failed = core::mem::take(&mut self.failed);
            if done.is_empty() && failed.is_empty() && self.gone.is_empty() {
                break;
            }
            for d in done {
                self.finished(d);
            }
            for (token, outcome) in failed {
                self.with_bus(|b, t| b.completed(token, outcome, &[], now_ms(), t));
            }
            for id in core::mem::take(&mut self.gone) {
                if let Some((_, _, p)) = self.class.remove(&id) {
                    answer_pending(p, Outcome::Gone, &[], 0);
                }
            }
            self.events();
        }
        if self.bus.next_wake().is_some_and(|w| w <= now_ms()) {
            self.with_bus(|b, t| b.wake(now_ms(), t));
            self.events();
        }
        self.events();
    }

    /// A transfer finished.
    fn finished(&mut self, d: Done) {
        if d.id & CLASS == 0 {
            self.with_bus(|b, t| b.completed(d.id, d.outcome, &d.data, now_ms(), t));
            return;
        }
        if let Some((badge, endpoint, p)) = self.class.remove(&d.id) {
            // A class driver hears only "device error"; the log says how the bus failed, for
            // the first few (a real machine with no serial port shows only its screen).
            if let Some((token, qtd, asked)) = d.fault
                && self.faults_logged < MAX_FAULTS_LOGGED
            {
                self.faults_logged += 1;
                let path = self.badges.get(&badge).and_then(|c| self.interfaces.get(c));
                granite::println!(
                    "ehci: {}: endpoint {endpoint:#04x}: {:?} at qTD {qtd} of {} bytes, \
                     token {token:#010x}.",
                    path.map_or("?", |i| i.path.as_str()),
                    d.outcome,
                    asked
                );
            }
            // A split bulk transfer that failed leaves the translator's buffer to be cleared.
            if d.outcome != Outcome::Done
                && let (Pending::BulkIn(_) | Pending::BulkOut(_), Some(&child)) =
                    (&p, self.badges.get(&badge))
            {
                self.with_bus(|b, t| b.clear_tt_for(child, endpoint, t));
            }
            answer_pending(p, d.outcome, &d.data, d.sent);
        }
    }

    /// Passes on what the bus logic says has happened.
    fn events(&mut self) {
        for line in self.bus.take_log() {
            granite::println!("ehci: {}", line.trim_start_matches("usb: "));
        }
        let events = self.bus.take_events();
        if events.is_empty() {
            return;
        }
        for e in events {
            match e {
                Event::Added(a) => {
                    let i = interface(&a);
                    granite::println!(
                        "ehci: {}: {:04x}:{:04x} class {:02x}:{:02x}:{:02x} \"{}\" ({:?}{}{}).",
                        i.path,
                        i.vendor,
                        i.product,
                        i.class,
                        i.subclass,
                        i.protocol,
                        i.name,
                        a.speed,
                        if i.serial.is_empty() { "" } else { ", serial " },
                        i.serial
                    );
                    self.interfaces.insert(a.child, i.clone());
                    self.change(ChangeKind::Added, i);
                }
                Event::Removed(child) => {
                    self.cut_off(child);
                    if let Some(i) = self.interfaces.remove(&child) {
                        granite::println!("ehci: {}: gone.", i.path);
                        self.change(ChangeKind::Removed, i);
                    }
                }
                Event::ControlDone { token, outcome, data } => {
                    self.control_done(token, outcome, data)
                }
            }
        }
        if !self.changes.is_empty()
            && let Some((n, bits)) = &self.watch
        {
            let _ = n.signal(*bits);
        }
    }

    fn change(&mut self, kind: ChangeKind, interface: Interface) {
        if self.changes.len() >= MAX_CHANGES {
            self.changes.pop_front();
        }
        self.changes.push_back(Change { kind, interface });
    }

    /// Cuts off the class driver of interface `child`: its capability is revoked, and its
    /// transfers end with `Gone`.
    fn cut_off(&mut self, child: u32) {
        let Some((badge, minted)) = self.opened.remove(&child) else { return };
        let _ = minted.0.revoke();
        self.badges.remove(&badge);
        let ids: Vec<u64> =
            self.class.iter().filter(|(_, (b, _, _))| *b == badge).map(|(i, _)| *i).collect();
        for id in ids {
            self.hc.cancel(id);
            if let Some((_, _, p)) = self.class.remove(&id) {
                answer_pending(p, Outcome::Gone, &[], 0);
            }
        }
        let tokens: Vec<u64> =
            self.controls.iter().filter(|(_, (b, _))| *b == badge).map(|(t, _)| *t).collect();
        for token in tokens {
            if let Some((_, c)) = self.controls.remove(&token) {
                answer_control(c, Outcome::Gone, &[]);
            }
        }
    }

    fn control_done(&mut self, token: u64, outcome: Outcome, data: Vec<u8>) {
        let Some((_, c)) = self.controls.remove(&token) else { return };
        if let (Control::ClearHalt(_, address, endpoint), Outcome::Done) = (&c, outcome) {
            self.hc.reset_endpoint(*address, *endpoint);
        }
        answer_control(c, outcome, &data);
    }

    fn id(&mut self) -> u64 {
        let id = self.next_id | CLASS;
        self.next_id += 1;
        id
    }
}

fn interface(a: &Added) -> Interface {
    Interface {
        child: a.child,
        vendor: a.vendor,
        product: a.product,
        release: a.release,
        class: a.class,
        subclass: a.subclass,
        protocol: a.protocol,
        number: a.number,
        speed: match a.speed {
            Speed::Low => usb_host::Speed::Low,
            Speed::Full => usb_host::Speed::Full,
            Speed::High => usb_host::Speed::High,
        },
        path: clip(&a.path, 48),
        maker: a.maker.clone(),
        name: a.name.clone(),
        serial: a.serial.clone(),
    }
}

fn clip(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    String::from(&s[..end])
}

fn usb_error(o: Outcome) -> UsbError {
    match o {
        Outcome::Stalled => UsbError::Stalled,
        Outcome::TimedOut => UsbError::TimedOut,
        Outcome::Gone => UsbError::Gone,
        _ => UsbError::DeviceError,
    }
}

/// Reports a failed answer (the caller may have gone, which is no fault of ours).
fn answered(r: granite::Result<()>) {
    if let Err(e) = r
        && e != granite::Error::PeerGone
    {
        granite::println!("ehci: answer failed: {e}");
    }
}

fn answer_pending(p: Pending, o: Outcome, data: &[u8], sent: usize) {
    answered(match (p, o) {
        (Pending::BulkOut(r), Outcome::Done) => r.ok(sent as u32),
        (Pending::BulkIn(r), Outcome::Done) => r.ok(data),
        (Pending::InterruptIn(r), Outcome::Done) => r.ok(data),
        (Pending::InterruptOut(r), Outcome::Done) => r.ok(),
        (Pending::BulkOut(r), o) => r.err(usb_error(o)),
        (Pending::BulkIn(r), o) => r.err(usb_error(o)),
        (Pending::InterruptIn(r), o) => r.err(usb_error(o)),
        (Pending::InterruptOut(r), o) => r.err(usb_error(o)),
    });
}

fn answer_control(c: Control, o: Outcome, data: &[u8]) {
    answered(match (c, o) {
        (Control::Plain(r), Outcome::Done) => r.ok(data),
        (Control::Plain(r), o) => r.err(usb_error(o)),
        (Control::ClearHalt(r, _, _), Outcome::Done) => r.ok(),
        (Control::ClearHalt(r, _, _), o) => r.err(usb_error(o)),
    });
}

impl Transport for Port<'_> {
    fn root_ports(&self) -> u8 {
        self.hc.ports()
    }
    fn root_status(&mut self, port: u8) -> PortStatus {
        self.hc.root_status(port)
    }
    fn root_clear_changes(&mut self, port: u8) {
        self.hc.root_clear_changes(port)
    }
    fn root_reset(&mut self, port: u8, on: bool) {
        self.hc.root_reset(port, on, time::sleep_ms)
    }
    fn root_power(&mut self, port: u8, on: bool) {
        self.hc.root_power(port, on)
    }
    fn root_disable(&mut self, port: u8) {
        self.hc.root_disable(port)
    }
    fn control(
        &mut self,
        token: u64,
        target: &Target,
        setup: &Setup,
        data: &[u8],
        timeout_ms: u32,
    ) {
        let spec = Spec {
            target: *target,
            endpoint: 0,
            kind: Kind::Control,
            max_packet: target.max_packet,
            interval_ms: 0,
            extra: 0,
        };
        let in_len = if setup.is_in() { usize::from(setup.length) } else { 0 };
        let out = if setup.is_in() { &[][..] } else { data };
        if self
            .hc
            .submit(token, &spec, Some(setup.encode()), out, in_len, Some(timeout_ms), now_ms())
            .is_err()
        {
            self.failed.push((token, Outcome::DeviceError));
        }
    }
    fn interrupt_in(&mut self, token: u64, target: &Target, endpoint: &desc::Endpoint) {
        let spec = endpoint_spec(target, endpoint);
        let len = usize::from(endpoint.max_packet) * (1 + usize::from(endpoint.extra));
        if self.hc.submit(token, &spec, None, &[], len.min(1024), None, now_ms()).is_err() {
            self.failed.push((token, Outcome::DeviceError));
        }
    }
    fn forget(&mut self, address: u8) {
        let ids = self.hc.forget(address);
        self.gone.extend(ids.into_iter().filter(|i| i & CLASS != 0));
    }
    fn released(&self, address: u8) -> bool {
        self.hc.released(address)
    }
}

fn endpoint_spec(target: &Target, e: &desc::Endpoint) -> Spec {
    Spec {
        target: *target,
        endpoint: e.address,
        kind: if e.kind == EndpointKind::Interrupt { Kind::Interrupt } else { Kind::Bulk },
        max_packet: e.max_packet,
        interval_ms: e.interval_ms(target.speed),
        extra: e.extra,
    }
}

impl Service for Ehci {
    fn call(&mut self, msg: Incoming, buffer: &[u8], reply: ReplyCap) {
        if msg.badge == CLIENT_BADGE {
            if let Some((_, reply)) = usb_host::dispatch(self, msg, buffer, reply) {
                granite::interface::unknown(reply);
            }
        } else if let Some(&child) = self.badges.get(&msg.badge) {
            let mut c = Class { ehci: self, child, badge: msg.badge };
            if let Some((_, reply)) = usb::dispatch(&mut c, msg, buffer, reply) {
                granite::interface::unknown(reply);
            }
        } else {
            // A capability that has been cut off (its revocation may not have reached it yet).
            granite::interface::unknown(reply);
        }
        self.pump();
    }

    fn signal(&mut self, _bits: u64) {
        self.pump();
        // A wired line may be shared: acknowledged whether or not it was this controller.
        self.dev.acknowledge(0);
    }

    fn next_wake(&self) -> Option<u64> {
        let now = now_ms();
        let soon = (self.hc.waiting() || !self.interrupts)
            .then_some(now + if self.interrupts { 1 } else { POLL_MS });
        let ms =
            [self.bus.next_wake(), self.hc.next_deadline(), soon].into_iter().flatten().min()?;
        Some(ms.saturating_mul(1_000_000))
    }

    fn wake(&mut self) {
        self.pump();
    }
}

impl usb_host::Server for Ehci {
    fn watch(&mut self, note: Notification, bits: u64, reply: usb_host::watch::Reply) {
        if !self.changes.is_empty() {
            let _ = note.signal(bits);
        }
        self.watch = Some((note, bits));
        answered(reply.ok());
    }

    fn changes(&mut self, reply: usb_host::changes::Reply) {
        let n = self.changes.len().min(CHANGES_AT_ONCE);
        let some: Vec<Change> = self.changes.drain(..n).collect();
        answered(reply.ok(&some, !self.changes.is_empty()));
    }

    fn open(&mut self, child: u32, reply: usb_host::open::Reply) {
        if self.bus.interface(child).is_none() {
            return answered(reply.err(UsbHostError::NoSuchInterface));
        }
        // Whoever had it before is cut off.
        self.cut_off(child);
        let badge = self.next_badge;
        self.next_badge += 1;
        let minted =
            match self.service.mint(badge, rights::SEND | rights::TRANSFER | rights::DUPLICATE) {
                Ok(m) => m,
                Err(_) => return answered(reply.err(UsbHostError::NoSuchInterface)),
            };
        let given = match minted.0.duplicate(rights::SEND | rights::TRANSFER | rights::DUPLICATE) {
            Ok(h) => h,
            Err(_) => return answered(reply.err(UsbHostError::NoSuchInterface)),
        };
        self.badges.insert(badge, child);
        self.opened.insert(child, (badge, minted));
        answered(reply.ok(given));
    }
}

/// `pbr.usb` for one interface: the class driver whose badge reaches it.
struct Class<'a> {
    ehci: &'a mut Ehci,
    child: u32,
    badge: u64,
}

fn refusal(r: Refusal) -> UsbError {
    match r {
        Refusal::NotAllowed => UsbError::NotAllowed,
        Refusal::BadArgument => UsbError::BadArgument,
    }
}

impl Class<'_> {
    /// Starts a bulk or interrupt transfer on endpoint `address` of the interface.
    fn transfer(
        &mut self,
        address: u8,
        kind: EndpointKind,
        out: &[u8],
        in_len: usize,
        timeout: Option<u32>,
        pending: Pending,
    ) -> Result<(), (Pending, UsbError)> {
        let found = self.ehci.bus.interface(self.child);
        let Some(f) = found else { return Err((pending, UsbError::Gone)) };
        let ep = match rules::endpoint(f.interface, address, kind, address & 0x80 != 0) {
            Ok(e) => *e,
            Err(r) => return Err((pending, refusal(r))),
        };
        let spec = endpoint_spec(&f.target, &ep);
        let id = self.ehci.id();
        match self.ehci.hc.submit(id, &spec, None, out, in_len, timeout, now_ms()) {
            Ok(()) => {
                self.ehci.class.insert(id, (self.badge, address, pending));
                Ok(())
            }
            Err(Refused::Busy) => Err((pending, UsbError::Busy)),
            Err(Refused::TooBig) => Err((pending, UsbError::BadArgument)),
            // The controller's memory is shared by every device; a moment later it may be free.
            Err(Refused::NoRoom) => Err((pending, UsbError::Busy)),
        }
    }
}

fn refuse(p: Pending, e: UsbError) {
    answered(match p {
        Pending::BulkOut(r) => r.err(e),
        Pending::BulkIn(r) => r.err(e),
        Pending::InterruptIn(r) => r.err(e),
        Pending::InterruptOut(r) => r.err(e),
    });
}

impl usb::Server for Class<'_> {
    fn describe(&mut self, reply: usb::describe::Reply) {
        let Some(f) = self.ehci.bus.interface(self.child) else {
            return answered(reply.err(UsbError::Gone));
        };
        let speed = match f.target.speed {
            Speed::Low => usb::Speed::Low,
            Speed::Full => usb::Speed::Full,
            Speed::High => usb::Speed::High,
        };
        let descriptors = &f.descriptors[..f.descriptors.len().min(4096)];
        answered(reply.ok(speed, f.device_bytes, descriptors));
    }

    fn control(
        &mut self,
        s: usb::Setup,
        data: Vec<u8>,
        timeout_ms: u32,
        reply: usb::control::Reply,
    ) {
        let setup = Setup {
            request_type: s.request_type,
            request: s.request,
            value: s.value,
            index: s.index,
            length: s.length,
        };
        let Some(f) = self.ehci.bus.interface(self.child) else {
            return answered(reply.err(UsbError::Gone));
        };
        let out = if setup.is_in() { &[][..] } else { &data[..] };
        if let Err(r) = rules::control(f.interface, &setup, out) {
            return answered(reply.err(refusal(r)));
        }
        let token = self.ehci.id();
        let (child, ehci) = (self.child, &mut *self.ehci);
        let mut sent = ClassControl::Gone;
        ehci.with_bus(|b, t| {
            sent = b.class_control(child, token, &setup, out, timeout_ms.max(1), t)
        });
        match sent {
            ClassControl::Sent => {
                self.ehci.controls.insert(token, (self.badge, Control::Plain(reply)));
            }
            ClassControl::Busy => answered(reply.err(UsbError::Busy)),
            ClassControl::Gone => answered(reply.err(UsbError::Gone)),
        }
    }

    fn bulk_out(
        &mut self,
        endpoint: u8,
        data: Vec<u8>,
        timeout_ms: u32,
        reply: usb::bulk_out::Reply,
    ) {
        if let Err((p, e)) = self.transfer(
            endpoint,
            EndpointKind::Bulk,
            &data,
            0,
            Some(timeout_ms.max(1)),
            Pending::BulkOut(reply),
        ) {
            refuse(p, e);
        }
    }

    fn bulk_in(&mut self, endpoint: u8, max: u32, timeout_ms: u32, reply: usb::bulk_in::Reply) {
        if max == 0 || max > 65536 {
            return answered(reply.err(UsbError::BadArgument));
        }
        if let Err((p, e)) = self.transfer(
            endpoint,
            EndpointKind::Bulk,
            &[],
            max as usize,
            Some(timeout_ms.max(1)),
            Pending::BulkIn(reply),
        ) {
            refuse(p, e);
        }
    }

    fn interrupt_in(&mut self, endpoint: u8, reply: usb::interrupt_in::Reply) {
        let len = self
            .ehci
            .bus
            .interface(self.child)
            .and_then(|f| f.interface.endpoints.iter().find(|e| e.address == endpoint).copied())
            .map_or(0, |e| usize::from(e.max_packet) * (1 + usize::from(e.extra)))
            .min(1024);
        if let Err((p, e)) = self.transfer(
            endpoint,
            EndpointKind::Interrupt,
            &[],
            len.max(1),
            None,
            Pending::InterruptIn(reply),
        ) {
            refuse(p, e);
        }
    }

    fn interrupt_out(
        &mut self,
        endpoint: u8,
        data: Vec<u8>,
        timeout_ms: u32,
        reply: usb::interrupt_out::Reply,
    ) {
        if let Err((p, e)) = self.transfer(
            endpoint,
            EndpointKind::Interrupt,
            &data,
            0,
            Some(timeout_ms.max(1)),
            Pending::InterruptOut(reply),
        ) {
            refuse(p, e);
        }
    }

    fn clear_halt(&mut self, endpoint: u8, reply: usb::clear_halt::Reply) {
        let Some(f) = self.ehci.bus.interface(self.child) else {
            return answered(reply.err(UsbError::Gone));
        };
        if let Err(r) = rules::halt_endpoint(f.interface, endpoint) {
            return answered(reply.err(refusal(r)));
        }
        let address = f.target.address;
        if self.ehci.hc.busy(address, endpoint) {
            return answered(reply.err(UsbError::Busy));
        }
        let token = self.ehci.id();
        let setup = Setup::clear_halt(endpoint);
        let (child, ehci) = (self.child, &mut *self.ehci);
        let mut sent = ClassControl::Gone;
        ehci.with_bus(|b, t| sent = b.class_control(child, token, &setup, &[], 5000, t));
        match sent {
            ClassControl::Sent => {
                self.ehci
                    .controls
                    .insert(token, (self.badge, Control::ClearHalt(reply, address, endpoint)));
            }
            ClassControl::Busy => answered(reply.err(UsbError::Busy)),
            ClassControl::Gone => answered(reply.err(UsbError::Gone)),
        }
    }
}
