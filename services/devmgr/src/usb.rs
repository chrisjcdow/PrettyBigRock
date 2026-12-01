// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! USB host drivers and the class drivers for what is plugged in (docs/design/0029-usb.md,
//! section 6).
//!
//! A USB host driver tells the device manager what is plugged in through `pbr.usb.host`: the
//! device manager watches it, collects its changes, starts a class driver for each interface
//! that appears (or lists it as unclaimed), and stops it when the interface goes. A class driver
//! gets one capability, to its interface, which the host driver makes for it (`open`).
//!
//! **When a host driver crashes**, its controller is reset and every device must be found
//! again; but the class drivers are kept running, with their ids. Each finds its capability has
//! stopped working and asks for its interface again (`pbr.driver.host.reconnect`); as the new
//! host driver reports interfaces, each is paired with an old one by its path, IDs, interface
//! number, class and serial number, and the waiting class driver gets a fresh capability.
//! Whatever isn't found again within [`LOST_MS`] has gone.
//!
//! Everything here runs on the supervising thread, which is the only one that calls host
//! drivers, and never while holding the list's lock. Host drivers never call the device manager
//! (except `ready`, which another thread answers), so neither can end up waiting for the other.

use crate::drivers::{self, Driver};
use crate::{Entry, REGISTRY, answered, clip, supervise};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use granite::Handle;
use granite::endpoint::Endpoint;
use granite::notification::Notification;
use granite::sys::rights;
use pbr_devices::manifest::{Class, Target, choose};
use pbr_interfaces::pbr_devices::DeviceState;
use pbr_interfaces::pbr_driver_host::{self as host, HostError};
use pbr_interfaces::pbr_usb_host::{self as usb_host, ChangeKind, Interface, Speed};
use pbr_supervise::History;

/// How long after a host driver is ready again its interfaces from before may be found.
pub const LOST_MS: u64 = 10_000;
/// The bit a host driver signals when it has changes.
pub const CHANGES: u64 = 2;
/// How long a call to a host driver may take.
const CALL_MS: u64 = 5_000;
/// The most changes collected from one host driver at a time (it lists 8 a call).
const MAX_PAGES: usize = 64;

/// What the device manager knows of a USB interface.
pub struct UsbPart {
    /// The host driver's number for it (a new one after the host driver restarts).
    pub child: u32,
    /// What it is, for pairing it after a host driver restart.
    pub iface: Interface,
    /// Its host driver restarted and it hasn't been found again yet.
    pub lost: bool,
    /// A `reconnect` waiting for an answer.
    pub waiting: Option<host::reconnect::Reply>,
}

/// A client for host driver `service` (its endpoint, which only the device manager holds).
/// Each call gets [`CALL_MS`] from when it is made: one client serves a whole poll, which
/// starts class drivers between its calls, so a single deadline for the client could run out
/// before a later interface is opened.
fn client(service: &Handle) -> Option<usb_host::Client> {
    let h = service.duplicate(rights::SEND | rights::TRANSFER | rights::DUPLICATE).ok()?;
    let mut c = usb_host::Client::new(Endpoint(h));
    c.set_timeout_ms(CALL_MS);
    Some(c)
}

/// The host drivers that are running: (id, a copy of their endpoint, watched yet).
fn hosts() -> Vec<(u32, Handle, bool)> {
    let g = REGISTRY.lock();
    g.devices
        .iter()
        .filter(|e| e.class == Class::UsbHost && e.state == DeviceState::Running)
        .filter_map(|e| {
            let h = e
                .service
                .as_ref()?
                .duplicate(rights::SEND | rights::TRANSFER | rights::DUPLICATE)
                .ok()?;
            Some((e.id, h, e.watched))
        })
        .collect()
}

/// Looks at every host driver: watches the new ones, collects changes, gives class drivers
/// waiting to reconnect their interfaces, and lets go of what wasn't found again in time.
pub fn poll(drivers: &[Driver<'_>], host_ep: &Endpoint, selftest: bool, note: &Notification) {
    for (id, service, watched) in hosts() {
        let Some(c) = client(&service) else { continue };
        if !watched {
            let watch = note.0.duplicate(rights::SIGNAL | rights::TRANSFER);
            match watch.map(|n| c.watch(Notification(n), CHANGES)) {
                Ok(Ok(())) => {
                    let mut g = REGISTRY.lock();
                    if let Some(e) = g.devices.iter_mut().find(|e| e.id == id) {
                        e.watched = true;
                    }
                    // Interfaces from before a restart may be found again until then.
                    let any_lost = g
                        .devices
                        .iter()
                        .any(|e| e.parent == id && e.usb.as_ref().is_some_and(|u| u.lost));
                    if any_lost && let Some(e) = g.devices.iter_mut().find(|e| e.id == id) {
                        e.lost_until = Some(supervise::now_ms() + LOST_MS);
                    }
                }
                Ok(Err(e)) => {
                    granite::println!("devmgr: can't watch the USB host driver {id}: {e}")
                }
                Err(e) => granite::println!("devmgr: can't copy a notification: {e}"),
            }
        }
        collect(id, &c, &service, drivers, host_ep, selftest, note);
        give_back(id, &c);
    }
    expire();
}

/// Collects host driver `id`'s changes, and acts on each.
#[allow(clippy::too_many_arguments)]
fn collect(
    id: u32,
    c: &usb_host::Client,
    service: &Handle,
    drivers: &[Driver<'_>],
    host_ep: &Endpoint,
    selftest: bool,
    note: &Notification,
) {
    for _ in 0..MAX_PAGES {
        let r = match c.changes() {
            Ok(r) => r,
            Err(e) => {
                granite::println!("devmgr: the USB host driver {id} can't list its changes: {e}");
                return;
            }
        };
        for change in r.changes {
            match change.kind {
                ChangeKind::Added => {
                    added(id, c, service, change.interface, drivers, host_ep, selftest, note)
                }
                ChangeKind::Removed => removed(id, change.interface.child),
                _ => {}
            }
        }
        if !r.more {
            return;
        }
    }
}

fn speed(s: Speed) -> u8 {
    match s {
        Speed::Low => 1,
        Speed::Full => 2,
        _ => 3,
    }
}

/// The same interface as one from before the host driver restarted.
fn same(a: &Interface, b: &Interface) -> bool {
    a.path == b.path
        && a.vendor == b.vendor
        && a.product == b.product
        && a.number == b.number
        && a.class == b.class
        && a.serial == b.serial
}

/// An interface appeared on host driver `host`.
#[allow(clippy::too_many_arguments)]
fn added(
    host: u32,
    c: &usb_host::Client,
    _service: &Handle,
    i: Interface,
    drivers: &[Driver<'_>],
    host_ep: &Endpoint,
    selftest: bool,
    note: &Notification,
) {
    // One from before a restart, found again: its class driver is still running.
    let paired = {
        let mut g = REGISTRY.lock();
        let found = g.devices.iter_mut().find(|e| {
            e.parent == host && e.usb.as_ref().is_some_and(|u| u.lost && same(&u.iface, &i))
        });
        match found {
            Some(e) => {
                if let Some(u) = e.usb.as_mut() {
                    u.child = i.child;
                    u.lost = false;
                }
                if e.service.is_some() && e.process.as_ref().is_some_and(supervise::alive) {
                    e.state = DeviceState::Running;
                }
                g.changed();
                true
            }
            None => false,
        }
    };
    if paired {
        granite::println!("devmgr: {}: found again.", i.path);
        return;
    }
    let target = Target::Usb {
        vendor: i.vendor,
        product: i.product,
        class: i.class,
        subclass: i.subclass,
        protocol: i.protocol,
    };
    // Test drivers only in self-test runs. They are left out *before* choosing: a test driver
    // that fits better (the self-test's one names boot mice, class 3:1:2) must not hide the
    // real driver that also fits, which happened to a wireless mouse on Roxy.
    let candidates: Vec<usize> = (0..drivers.len())
        .filter(|&d| selftest || drivers[d].manifest.class != Class::Test)
        .collect();
    let manifests: Vec<_> = candidates.iter().map(|&d| drivers[d].manifest.clone()).collect();
    let chosen = choose(&manifests, &target).map(|i| candidates[i]);
    let product = clip(String::from(format!("{} {}", i.maker, i.name).trim()), crate::MAX_PATH);
    let id = REGISTRY.lock().new_usb_id();
    let label = format!("{:04x}:{:04x}", i.vendor, i.product);
    let part = UsbPart { child: i.child, iface: i.clone(), lost: false, waiting: None };
    let Some(d) = chosen else {
        granite::println!(
            "devmgr: {} (usb {label}, class {:02x}:{:02x}:{:02x}): no driver.",
            i.path,
            i.class,
            i.subclass,
            i.protocol
        );
        push(Entry {
            name: format!("usb {label}"),
            class: Class::Controller,
            state: DeviceState::Unclaimed,
            declined: true,
            ..entry(id, host, d_none(), &i, product, part)
        });
        return;
    };
    granite::println!("devmgr: {} (usb {label}): {}.", i.path, drivers[d].name);
    let started = open(c, i.child).and_then(|cap| {
        let record = drivers::UsbRecord {
            vendor: i.vendor,
            product: i.product,
            class: i.class,
            subclass: i.subclass,
            protocol: i.protocol,
            number: i.number,
            speed: speed(i.speed),
        };
        let plan = drivers::plan_usb(&record, cap).map_err(|e| e.0)?;
        let s = drivers::start(&drivers[d], &plan, host_ep, id, &label, "", selftest)
            .map_err(|e| e.0)?;
        Ok((s, plan))
    });
    let mut history = History::new();
    history.started(supervise::now_ms());
    let (state, process, plan) = match started {
        Ok((s, p)) => {
            let _ = s.process.watch(note, 1);
            (DeviceState::Starting, Some(s), Some(p))
        }
        Err(why) => {
            granite::println!("devmgr: {}: {why}", i.path);
            (DeviceState::Disabled, None, None)
        }
    };
    push(Entry {
        name: drivers[d].name.clone(),
        class: drivers[d].manifest.class,
        state,
        process,
        plan,
        driver: d,
        history,
        ..entry(id, host, d, &i, product, part)
    });
}

/// No driver (for an unclaimed interface's entry).
fn d_none() -> usize {
    usize::MAX
}

/// An entry for interface `i` of host driver `host`, to be filled in.
fn entry(id: u32, host: u32, driver: usize, i: &Interface, product: String, usb: UsbPart) -> Entry {
    Entry {
        id,
        name: String::new(),
        class: Class::Controller,
        state: DeviceState::Starting,
        restarts: 0,
        service: None,
        process: None,
        parent: host,
        place: String::new(),
        path: clip(i.path.clone(), crate::MAX_PATH),
        product,
        serial: clip(i.serial.clone(), crate::MAX_PATH),
        declined: false,
        plan: None,
        driver,
        label: format!("{:04x}:{:04x}", i.vendor, i.product),
        history: History::new(),
        due: None,
        started_at: supervise::now_ms(),
        usb: Some(usb),
        watched: false,
        lost_until: None,
    }
}

fn push(e: Entry) {
    let mut g = REGISTRY.lock();
    g.devices.push(e);
    g.changed();
}

/// A fresh capability to interface `child` from its host driver.
fn open(c: &usb_host::Client, child: u32) -> Result<Handle, String> {
    c.open(child).map_err(|e| format!("its interface can't be opened: {e}"))
}

/// Interface `child` of host driver `host` has gone: its class driver is stopped.
fn removed(host: u32, child: u32) {
    let gone = {
        let mut g = REGISTRY.lock();
        let at = g.devices.iter().position(|e| {
            e.parent == host && e.usb.as_ref().is_some_and(|u| u.child == child && !u.lost)
        });
        let gone = at.map(|i| g.devices.remove(i));
        g.changed();
        gone
    };
    if let Some(e) = gone {
        granite::println!("devmgr: {}: unplugged.", e.path);
        forget(e);
    }
}

/// Ends what is left of an interface's entry: its class driver, and a `reconnect` waiting.
fn forget(mut e: Entry) {
    if let Some(p) = &e.process {
        let _ = p.process.stop(9);
    }
    if let Some(reply) = e.usb.as_mut().and_then(|u| u.waiting.take()) {
        answered(reply.err(HostError::Gone));
    }
}

/// Answers the class drivers of host driver `host` that wait to reconnect and whose interface
/// is there: each gets a fresh capability.
fn give_back(host: u32, c: &usb_host::Client) {
    let waiting: Vec<(u32, u32)> = {
        let g = REGISTRY.lock();
        g.devices
            .iter()
            .filter(|e| e.parent == host)
            .filter_map(|e| {
                let u = e.usb.as_ref()?;
                (u.waiting.is_some() && !u.lost).then_some((e.id, u.child))
            })
            .collect()
    };
    for (id, child) in waiting {
        let result = open(c, child);
        let mut g = REGISTRY.lock();
        let Some(at) = g.devices.iter().position(|e| e.id == id) else { continue };
        let Some(reply) = g.devices[at].usb.as_mut().and_then(|u| u.waiting.take()) else {
            continue;
        };
        match result {
            Ok(cap) => {
                drop(g);
                answered(reply.ok(cap));
            }
            Err(why) => {
                // Gone meanwhile: the class driver ends, and its entry with it.
                granite::println!("devmgr: interface {child}: {why}");
                let e = g.devices.remove(at);
                g.changed();
                drop(g);
                answered(reply.err(HostError::Gone));
                forget(e);
            }
        }
    }
}

/// Interfaces not found again in time after their host driver restarted have gone.
fn expire() {
    let now = supervise::now_ms();
    let gone: Vec<Entry> = {
        let mut g = REGISTRY.lock();
        let hosts: Vec<u32> = g
            .devices
            .iter_mut()
            .filter(|e| e.lost_until.is_some_and(|t| t <= now))
            .map(|e| {
                e.lost_until = None;
                e.id
            })
            .collect();
        let mut gone = Vec::new();
        let mut i = 0;
        while i < g.devices.len() {
            let e = &g.devices[i];
            if hosts.contains(&e.parent) && e.usb.as_ref().is_some_and(|u| u.lost) {
                gone.push(g.devices.remove(i));
            } else {
                i += 1;
            }
        }
        if !gone.is_empty() {
            g.changed();
        }
        gone
    };
    for e in gone {
        granite::println!("devmgr: {}: not found again after its host driver restarted.", e.path);
        forget(e);
    }
}

/// The earliest time (milliseconds) [`poll`] must run by, if any.
pub fn next_deadline() -> Option<u64> {
    REGISTRY.lock().devices.iter().filter_map(|e| e.lost_until).min()
}

/// Host driver `host` has crashed: its interfaces wait to be found again, and their class
/// drivers keep running. If it won't be started again, they have gone.
pub fn host_crashed(host: u32, disabled: bool) {
    let gone: Vec<Entry> = {
        let mut g = REGISTRY.lock();
        if let Some(e) = g.devices.iter_mut().find(|e| e.id == host) {
            e.watched = false;
            e.lost_until = None;
        }
        if disabled {
            let mut gone = Vec::new();
            let mut i = 0;
            while i < g.devices.len() {
                if g.devices[i].parent == host && g.devices[i].usb.is_some() {
                    gone.push(g.devices.remove(i));
                } else {
                    i += 1;
                }
            }
            gone
        } else {
            for e in g.devices.iter_mut().filter(|e| e.parent == host) {
                if let Some(u) = e.usb.as_mut() {
                    u.lost = true;
                    if e.state == DeviceState::Running {
                        e.state = DeviceState::Restarting;
                    }
                }
            }
            Vec::new()
        }
    };
    for e in gone {
        forget(e);
    }
}

/// For restarting a USB class driver: a fresh capability to its interface, if its host driver
/// has it now. `None` if the interface is lost (wait), and `Some(Err)` if it can't be had.
pub fn reopen(id: u32) -> Option<Result<Handle, String>> {
    let (host, child) = {
        let g = REGISTRY.lock();
        let e = g.devices.iter().find(|e| e.id == id)?;
        let u = e.usb.as_ref()?;
        if u.lost {
            return None;
        }
        (e.parent, u.child)
    };
    let service = {
        let g = REGISTRY.lock();
        let h = g.devices.iter().find(|e| e.id == host && e.state == DeviceState::Running)?;
        h.service.as_ref()?.duplicate(rights::SEND | rights::TRANSFER | rights::DUPLICATE).ok()?
    };
    let c = client(&service)?;
    Some(open(&c, child))
}
