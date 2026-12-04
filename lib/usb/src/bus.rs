// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Hubs and finding devices (note 0029, section 4): the part of the host driver that watches
//! every port on the bus, gives each new device an address, reads its descriptors, configures
//! it, and says which interfaces it has.
//!
//! It never waits and never touches the controller itself. It asks a [`Transport`] (the EHCI
//! driver, or the simulated bus in the tests) to start transfers, and is told when each one
//! finishes ([`Bus::completed`]) and when time has passed ([`Bus::wake`]). Finding a device is
//! so a series of small steps, each started by a completion or a timer: the host driver is a
//! single thread that never blocks (note 0029, section 3).
//!
//! **Ports.** The controller's own ports (the *root hub*) and every external hub's are treated
//! alike: a port's status is read, its features set and cleared. For a root port that is
//! a register, read at once; for a hub's port, a control request to the hub, answered later.
//!
//! **Address 0.** A device that has just been reset answers at address 0 until it is given one
//! of its own, so only one device on the whole bus may be in that state at a time: the others
//! wait their turn.

use crate::desc::{
    self, Configuration, DescError, DeviceDescriptor, Endpoint, EndpointKind, HubDescriptor,
    PortStatus, Setup, Speed, hub,
};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Where a transfer goes: a device's address and how to reach it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    /// Its address (0 while it is being found).
    pub address: u8,
    /// Its speed.
    pub speed: Speed,
    /// Endpoint 0's packet size.
    pub max_packet: u16,
    /// For a low- or full-speed device: the high-speed hub with the transaction translator
    /// that reaches it, and the port on that hub leading to it.
    pub tt: Option<(u8, u8)>,
}

/// How a transfer ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It finished.
    Done,
    /// The device refused (STALL).
    Stalled,
    /// No answer within the time limit.
    TimedOut,
    /// A bus error, babble, or an answer that doesn't make sense.
    DeviceError,
    /// The device was taken away (by [`Transport::forget`]) before it finished.
    Gone,
}

/// What the bus logic needs from whoever drives the controller.
pub trait Transport {
    /// How many root ports there are (numbered from 1).
    fn root_ports(&self) -> u8;
    /// A root port's status. A root port only ever holds a high-speed device: a slower one
    /// leaves the port disabled after reset (it needs a companion controller).
    fn root_status(&mut self, port: u8) -> PortStatus;
    /// Clears a root port's change bits.
    fn root_clear_changes(&mut self, port: u8);
    /// Starts or ends a root port's reset.
    fn root_reset(&mut self, port: u8, on: bool);
    /// Turns a root port's power on or off.
    fn root_power(&mut self, port: u8, on: bool);
    /// Disables a root port.
    fn root_disable(&mut self, port: u8);
    /// Starts a control transfer on endpoint 0 of `target`. It finishes later, through
    /// [`Bus::completed`] with the same `token`. For an IN request, the answer is given there.
    fn control(&mut self, token: u64, target: &Target, setup: &Setup, data: &[u8], timeout_ms: u32);
    /// Starts one read of an interrupt IN endpoint, which finishes when the device sends
    /// something (however long that takes).
    fn interrupt_in(&mut self, token: u64, target: &Target, endpoint: &Endpoint);
    /// The device at `address` has gone: end every transfer to it without reporting them, and
    /// take its endpoints out of the schedules.
    fn forget(&mut self, address: u8);
    /// True once nothing of `address`'s is left for the controller to read, so that the
    /// address can be given to another device.
    fn released(&self, address: u8) -> bool;
}

/// What happened on the bus, for the host driver to pass on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// An interface of a newly configured device.
    Added(Added),
    /// An interface has gone (its device was unplugged), by its number.
    Removed(u32),
    /// A class driver's control transfer ([`Bus::class_control`]) finished.
    ControlDone {
        /// The token it was given.
        token: u64,
        /// How it ended.
        outcome: Outcome,
        /// What the device sent, for an IN request.
        data: Vec<u8>,
    },
}

/// An interface that has appeared: what `pbr.usb.host` says of it (note 0029, section 6).
#[allow(missing_docs)] // the rest as `pbr.usb.host`'s `Interface` describes them
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Added {
    /// The bus's number for it, never reused while the bus exists.
    pub child: u32,
    pub vendor: u16,
    pub product: u16,
    pub release: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub number: u8,
    pub speed: Speed,
    /// Where it is plugged in: `usb 0000:00:1d.0-1.3:0`.
    pub path: String,
    pub maker: String,
    pub name: String,
    pub serial: String,
}

/// One interface of a configured device, as the host driver needs it to serve `pbr.usb`.
pub struct Found<'a> {
    /// How to reach its device.
    pub target: Target,
    /// Its device descriptor.
    pub device: &'a DeviceDescriptor,
    /// The device descriptor's bytes.
    pub device_bytes: &'a [u8],
    /// The interface itself.
    pub interface: &'a desc::Interface,
    /// The interface's descriptors: its interface descriptor up to the next interface's.
    pub descriptors: &'a [u8],
}

/// How long a request of the bus's own may take (note 0029, section 4).
pub const TIMEOUT_MS: u32 = 5000;
/// How long a connection must be steady before the device is reset.
pub const DEBOUNCE_MS: u64 = 100;
/// How long a reset lasts on a root port, where the driver ends it.
pub const ROOT_RESET_MS: u64 = 50;
/// How long a reset lasts on a hub's port (the hub ends it itself).
pub const HUB_RESET_MS: u64 = 20;
/// The rest after a reset before the device is spoken to.
pub const RECOVERY_MS: u64 = 10;
/// The wait after `SET_ADDRESS`.
pub const SET_ADDRESS_MS: u64 = 2;
/// How many times a device is tried, from its reset.
pub const TRIES: u8 = 3;
/// Hubs at most this deep below the root hub.
pub const MAX_HUB_DEPTH: usize = 5;
/// The highest address.
pub const MAX_ADDRESS: u8 = 127;
/// The most control requests waiting for a device's endpoint 0 when a class driver asks for
/// another (rule 14, note 0033): past it, [`ClassControl::Busy`]. Without it a class driver
/// asking faster than its device answers could take all the host driver's memory, and every
/// device on the controller with it. The bus's own requests are never refused.
pub const MAX_CLASS_QUEUED: usize = 16;

/// What became of a class driver's control request ([`Bus::class_control`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClassControl {
    /// It is queued, and finishes with [`Event::ControlDone`].
    Sent,
    /// Too many are waiting for the device already: ask again later.
    Busy,
    /// The interface has gone.
    Gone,
}
/// How long to wait before polling a hub's status endpoint again after it failed.
const REPOLL_MS: u64 = 100;
/// How long a hub may take to end a reset before the device counts as failed.
const MAX_SETTLE_ROUNDS: u8 = 5;

/// A hub: the root hub, or the device with this key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum HubRef {
    Root,
    Device(u32),
}

/// A port: a hub and its port number (from 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PortRef {
    hub: HubRef,
    port: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PortState {
    /// Nothing plugged in.
    Empty,
    /// Something was plugged in; waiting for the connection to be steady.
    Debouncing,
    /// Being reset.
    Resetting,
    /// Reset done; resting before the status is read.
    Settling,
    /// Waiting for address 0.
    WaitingAddress0,
    /// Its device is being found, or is configured.
    Busy,
    /// Disabled: the device failed, or is one we can't drive. Left until it is unplugged.
    Failed,
    /// Turned off after an over-current.
    Off,
}

#[derive(Clone, Debug)]
struct Port {
    state: PortState,
    /// The device on it (its key), once it is being found.
    device: Option<u32>,
    /// How many times its device has been tried since it was plugged in.
    tries: u8,
    /// When its timer is due (milliseconds).
    due: Option<u64>,
    /// The speed its status said, when it was last read after a reset.
    speed: Speed,
    /// How many times its status was read while a hub's reset hadn't ended.
    settle_rounds: u8,
}

impl Port {
    fn new() -> Port {
        Port {
            state: PortState::Empty,
            device: None,
            tries: 0,
            due: None,
            speed: Speed::High,
            settle_rounds: 0,
        }
    }
}

/// Where a device is in being found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The first 8 bytes of its device descriptor, at address 0.
    First8,
    /// No address was free that the controller had finished with; trying again shortly.
    WaitAddress,
    SetAddress,
    /// The rest after `SET_ADDRESS`.
    AddressRest,
    Device18,
    Config9,
    ConfigAll,
    Languages,
    /// String 0, 1 or 2: maker, product, serial.
    String(u8),
    SetConfiguration,
    HubDescriptor,
    /// Powering the hub's ports; how many have answered.
    HubPower,
    /// Waiting for the hub's ports' power to be good.
    HubPowerRest,
    /// Configured.
    Running,
}

struct HubState {
    ports: Vec<Port>,
    /// Its status-change endpoint.
    endpoint: Endpoint,
    power_good_ms: u64,
    powered: u8,
    /// When to poll the status endpoint again, after it failed.
    repoll: Option<u64>,
}

/// A device on the bus.
struct Dev {
    key: u32,
    /// 0 until `SET_ADDRESS` has been answered.
    address: u8,
    /// The address chosen for it, while `SET_ADDRESS` is sent.
    chosen: u8,
    speed: Speed,
    tt: Option<(u8, u8)>,
    /// The ports from the root hub to it.
    route: Vec<u8>,
    at: PortRef,
    max_packet0: u16,
    step: Step,
    due: Option<u64>,
    device_bytes: Vec<u8>,
    descriptor: Option<DeviceDescriptor>,
    config_bytes: Vec<u8>,
    config: Option<Configuration>,
    language: u16,
    strings: [String; 3],
    hub: Option<HubState>,
    /// Its interfaces' numbers on the bus (`Added::child`), with the index in `config`.
    children: Vec<(u32, usize)>,
    /// Control requests waiting for endpoint 0, which takes one at a time.
    queue: VecDeque<(u64, Setup, Vec<u8>, u32)>,
    ep0_busy: bool,
}

impl Dev {
    fn target(&self) -> Target {
        Target {
            address: self.address,
            speed: self.speed,
            max_packet: self.max_packet0,
            tt: self.tt,
        }
    }
}

/// What a transfer the bus started was for.
#[derive(Clone, Copy, Debug)]
enum Purpose {
    /// A step of finding the device.
    Step(Step),
    /// A hub port's status, read because of `why`.
    PortStatus(u8, Why),
    /// Setting or clearing a hub's port feature; `fails_port` if its failure fails the device
    /// being found there.
    PortFeature(u8, bool),
    /// The hub's status-change endpoint.
    StatusChange,
    /// Something whose answer doesn't matter (clearing a hub's own change bits, a TT buffer).
    Quiet,
    /// A class driver's control transfer, by its token.
    Class(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// Something changed, or the hub was just powered.
    Changed,
    /// The connection has been steady for [`DEBOUNCE_MS`].
    Debounced,
    /// A reset has ended.
    Settled,
}

/// The bus: every hub and device on one controller.
pub struct Bus {
    /// The controller's PCI address, for paths (`0000:00:1d.0`).
    controller: String,
    root: Vec<Port>,
    devices: BTreeMap<u32, Dev>,
    next_key: u32,
    next_child: u32,
    next_token: u64,
    pending: BTreeMap<u64, (u32, Purpose)>,
    /// The device holding address 0, if any.
    /// The port holding address 0: from before its reset (a device that has just been reset
    /// answers at address 0) until its device has an address of its own.
    address0: Option<PortRef>,
    /// Ports waiting for address 0, in turn.
    address0_queue: VecDeque<PortRef>,
    events: Vec<Event>,
    log: Vec<String>,
    now: u64,
    /// When the root ports are to be looked at, after start.
    root_scan: Option<u64>,
}

/// True if the device descriptor or its first interface says "hub".
fn is_hub(d: &DeviceDescriptor, c: &Configuration) -> bool {
    d.class == desc::class::HUB || c.interfaces.first().is_some_and(|i| i.class == desc::class::HUB)
}

impl Bus {
    /// A bus for the controller at `controller` (its PCI address, for paths).
    pub fn new(controller: &str) -> Bus {
        Bus {
            controller: String::from(controller),
            root: Vec::new(),
            devices: BTreeMap::new(),
            next_key: 1,
            next_child: 1,
            next_token: 1,
            pending: BTreeMap::new(),
            address0: None,
            address0_queue: VecDeque::new(),
            events: Vec::new(),
            log: Vec::new(),
            now: 0,
            root_scan: None,
        }
    }

    /// Starts: powers the root ports, and looks at them all once the power has settled.
    pub fn start(&mut self, now: u64, t: &mut impl Transport) {
        self.now = now;
        self.root = vec![Port::new(); usize::from(t.root_ports())];
        for p in 1..=t.root_ports() {
            t.root_power(p, true);
        }
        self.root_scan = Some(now + 20);
    }

    /// What happened since the last call.
    pub fn take_events(&mut self) -> Vec<Event> {
        core::mem::take(&mut self.events)
    }

    /// What should be logged since the last call.
    pub fn take_log(&mut self) -> Vec<String> {
        core::mem::take(&mut self.log)
    }

    /// A root port says something changed: every root port is looked at.
    pub fn root_changed(&mut self, now: u64, t: &mut impl Transport) {
        self.now = now;
        for p in 1..=self.root.len() as u8 {
            self.read_port(PortRef { hub: HubRef::Root, port: p }, Why::Changed, t);
        }
    }

    /// When [`wake`](Bus::wake) should next be called, if ever.
    pub fn next_wake(&self) -> Option<u64> {
        let ports = self
            .root
            .iter()
            .chain(self.devices.values().flat_map(|d| d.hub.iter().flat_map(|h| h.ports.iter())))
            .filter_map(|p| p.due);
        let devs = self
            .devices
            .values()
            .flat_map(|d| d.due.into_iter().chain(d.hub.as_ref().and_then(|h| h.repoll)));
        let waiting0 =
            (!self.address0_queue.is_empty() && self.address0.is_none()).then_some(self.now + 1);
        ports.chain(devs).chain(self.root_scan).chain(waiting0).min()
    }

    /// Time has passed: runs every timer that is due.
    pub fn wake(&mut self, now: u64, t: &mut impl Transport) {
        self.now = now;
        if self.root_scan.is_some_and(|d| d <= now) {
            self.root_scan = None;
            self.root_changed(now, t);
        }
        // Ports first, then devices; each is looked up again, since one may remove another.
        let due_ports: Vec<PortRef> = self
            .all_ports()
            .filter(|r| self.port(*r).and_then(|p| p.due).is_some_and(|d| d <= now))
            .collect();
        for r in due_ports {
            let Some(p) = self.port_mut(r) else { continue };
            if !p.due.is_some_and(|d| d <= now) {
                continue;
            }
            p.due = None;
            let state = p.state;
            match state {
                PortState::Debouncing => self.read_port(r, Why::Debounced, t),
                PortState::Resetting => {
                    if r.hub == HubRef::Root {
                        t.root_reset(r.port, false);
                    }
                    self.set_port(r, PortState::Settling, Some(now + RECOVERY_MS));
                }
                PortState::Settling => self.read_port(r, Why::Settled, t),
                _ => {}
            }
        }
        let due_devs: Vec<u32> = self
            .devices
            .values()
            .filter(|d| {
                d.due.is_some_and(|x| x <= now)
                    || d.hub.as_ref().and_then(|h| h.repoll).is_some_and(|x| x <= now)
            })
            .map(|d| d.key)
            .collect();
        for key in due_devs {
            let Some(d) = self.devices.get_mut(&key) else { continue };
            if d.hub.as_ref().and_then(|h| h.repoll).is_some_and(|x| x <= now) {
                if let Some(h) = d.hub.as_mut() {
                    h.repoll = None;
                }
                self.poll_hub(key, t);
            }
            let Some(d) = self.devices.get_mut(&key) else { continue };
            if d.due.is_some_and(|x| x <= now) {
                d.due = None;
                let step = d.step;
                self.timer(key, step, t);
            }
        }
        self.grant_address0(t);
    }

    /// A transfer the bus started has finished. `data` is what an IN transfer read.
    pub fn completed(
        &mut self,
        token: u64,
        outcome: Outcome,
        data: &[u8],
        now: u64,
        t: &mut impl Transport,
    ) {
        self.now = now;
        let Some((key, purpose)) = self.pending.remove(&token) else { return };
        // Endpoint 0 is free for the next request, unless this was the status endpoint.
        if !matches!(purpose, Purpose::StatusChange) {
            if let Some(d) = self.devices.get_mut(&key) {
                d.ep0_busy = false;
            }
            self.next_control(key, t);
        }
        if !self.devices.contains_key(&key) {
            if let Purpose::Class(user) = purpose {
                self.events.push(Event::ControlDone {
                    token: user,
                    outcome: Outcome::Gone,
                    data: Vec::new(),
                });
            }
            return;
        }
        match purpose {
            Purpose::Step(step) => self.step_done(key, step, outcome, data, t),
            Purpose::PortStatus(port, why) => {
                let r = PortRef { hub: HubRef::Device(key), port };
                match (outcome, PortStatus::parse(data)) {
                    (Outcome::Done, Ok(s)) => {
                        self.clear_hub_changes(key, port, &s, t);
                        self.port_status(r, s, why, t);
                    }
                    _ => {
                        self.log
                            .push(format!("usb: {}: its status can't be read.", self.port_name(r)));
                        self.port_failed(r, true, t);
                    }
                }
            }
            Purpose::PortFeature(port, fails) => {
                if outcome != Outcome::Done && fails {
                    let r = PortRef { hub: HubRef::Device(key), port };
                    self.port_failed(r, true, t);
                }
                // Powering a hub's ports: once they have all answered, wait for the power.
                if let Some(d) = self.devices.get_mut(&key)
                    && d.step == Step::HubPower
                    && let Some(h) = d.hub.as_mut()
                {
                    h.powered += 1;
                    if usize::from(h.powered) == h.ports.len() {
                        d.step = Step::HubPowerRest;
                        d.due = Some(self.now + h.power_good_ms.max(RECOVERY_MS));
                    }
                }
            }
            Purpose::StatusChange => self.status_change(key, outcome, data, t),
            Purpose::Quiet => {}
            Purpose::Class(user) => {
                if outcome != Outcome::Done {
                    self.clear_tt(key, 0, true, t);
                }
                self.events.push(Event::ControlDone { token: user, outcome, data: data.to_vec() });
            }
        }
        self.grant_address0(t);
    }

    /// One interface of a configured device, by its number.
    pub fn interface(&self, child: u32) -> Option<Found<'_>> {
        let d = self.devices.values().find(|d| d.children.iter().any(|c| c.0 == child))?;
        let &(_, index) = d.children.iter().find(|c| c.0 == child)?;
        let config = d.config.as_ref()?;
        let interface = config.interfaces.get(index)?;
        Some(Found {
            target: d.target(),
            device: d.descriptor.as_ref()?,
            device_bytes: &d.device_bytes,
            interface,
            descriptors: d.config_bytes.get(interface.start..interface.end)?,
        })
    }

    /// Sends a class driver's control request for interface `child` (already checked against
    /// `pbr.usb`'s rules). It shares endpoint 0 with the bus's own requests and the device's
    /// other interfaces, so it waits its turn; it finishes with [`Event::ControlDone`].
    pub fn class_control(
        &mut self,
        child: u32,
        token: u64,
        setup: &Setup,
        data: &[u8],
        timeout_ms: u32,
        t: &mut impl Transport,
    ) -> ClassControl {
        let Some(d) = self.devices.values().find(|d| d.children.iter().any(|c| c.0 == child))
        else {
            return ClassControl::Gone;
        };
        if d.queue.len() >= MAX_CLASS_QUEUED {
            return ClassControl::Busy;
        }
        let key = d.key;
        self.send(key, Purpose::Class(token), setup, data, timeout_ms, t);
        ClassControl::Sent
    }

    /// After a split transfer to `child`'s endpoint `endpoint` failed: clears the transaction
    /// translator's buffer for it (note 0029, section 3). Nothing happens for a high-speed
    /// device.
    pub fn clear_tt_for(&mut self, child: u32, endpoint: u8, t: &mut impl Transport) {
        if let Some(key) =
            self.devices.values().find(|d| d.children.iter().any(|c| c.0 == child)).map(|d| d.key)
        {
            self.clear_tt(key, endpoint, false, t);
        }
    }

    /// How many devices have an address.
    pub fn device_count(&self) -> usize {
        self.devices.values().filter(|d| d.address != 0).count()
    }

    // ---- ports ----

    fn all_ports(&self) -> impl Iterator<Item = PortRef> + '_ {
        let root = (1..=self.root.len() as u8).map(|p| PortRef { hub: HubRef::Root, port: p });
        let hubs = self.devices.values().flat_map(|d| {
            let n = d.hub.as_ref().map_or(0, |h| h.ports.len() as u8);
            (1..=n).map(move |p| PortRef { hub: HubRef::Device(d.key), port: p })
        });
        root.chain(hubs)
    }

    fn port(&self, r: PortRef) -> Option<&Port> {
        let i = usize::from(r.port).checked_sub(1)?;
        match r.hub {
            HubRef::Root => self.root.get(i),
            HubRef::Device(k) => self.devices.get(&k)?.hub.as_ref()?.ports.get(i),
        }
    }

    fn port_mut(&mut self, r: PortRef) -> Option<&mut Port> {
        let i = usize::from(r.port).checked_sub(1)?;
        match r.hub {
            HubRef::Root => self.root.get_mut(i),
            HubRef::Device(k) => self.devices.get_mut(&k)?.hub.as_mut()?.ports.get_mut(i),
        }
    }

    fn set_port(&mut self, r: PortRef, state: PortState, due: Option<u64>) {
        if let Some(p) = self.port_mut(r) {
            p.state = state;
            p.due = due;
        }
    }

    /// The ports from the root hub to port `r`.
    fn route_to(&self, r: PortRef) -> Vec<u8> {
        let mut route = match r.hub {
            HubRef::Root => Vec::new(),
            HubRef::Device(k) => self.devices.get(&k).map_or_else(Vec::new, |d| d.route.clone()),
        };
        route.push(r.port);
        route
    }

    /// "port 1.3": port 3 of the hub on root port 1.
    fn port_name(&self, r: PortRef) -> String {
        let route = self.route_to(r);
        let parts: Vec<String> = route.iter().map(|p| format!("{p}")).collect();
        format!("port {}", parts.join("."))
    }

    /// Reads port `r`'s status: at once for a root port, by a request for a hub's.
    fn read_port(&mut self, r: PortRef, why: Why, t: &mut impl Transport) {
        match r.hub {
            HubRef::Root => {
                let s = t.root_status(r.port);
                t.root_clear_changes(r.port);
                self.port_status(r, s, why, t);
            }
            HubRef::Device(k) => {
                self.send(
                    k,
                    Purpose::PortStatus(r.port, why),
                    &hub::port_status(r.port),
                    &[],
                    TIMEOUT_MS,
                    t,
                );
            }
        }
    }

    /// Clears the change bits a hub's port reported, so that it can report the next change.
    fn clear_hub_changes(&mut self, key: u32, port: u8, s: &PortStatus, t: &mut impl Transport) {
        for (set, feature) in [
            (s.connect_changed, hub::C_PORT_CONNECTION),
            (s.enable_changed, hub::C_PORT_ENABLE),
            (s.over_current_changed, hub::C_PORT_OVER_CURRENT),
            (s.reset_changed, hub::C_PORT_RESET),
        ] {
            if set {
                self.send(key, Purpose::Quiet, &hub::clear_port(port, feature), &[], TIMEOUT_MS, t);
            }
        }
    }

    /// What a port's status means, given why it was read.
    fn port_status(&mut self, r: PortRef, s: PortStatus, why: Why, t: &mut impl Transport) {
        let Some(p) = self.port(r) else { return };
        let state = p.state;
        if state == PortState::Off {
            return;
        }
        if s.over_current {
            self.log.push(format!("usb: {}: over-current; it is turned off.", self.port_name(r)));
            self.clear_port(r, t);
            match r.hub {
                HubRef::Root => t.root_power(r.port, false),
                HubRef::Device(k) => self.send(
                    k,
                    Purpose::Quiet,
                    &hub::clear_port(r.port, hub::PORT_POWER),
                    &[],
                    TIMEOUT_MS,
                    t,
                ),
            }
            self.set_port(r, PortState::Off, None);
            return;
        }
        if !s.connected {
            if state != PortState::Empty {
                self.clear_port(r, t);
            }
            return;
        }
        match why {
            Why::Changed => {
                let new = s.connect_changed || state == PortState::Empty;
                if s.connect_changed && state != PortState::Empty {
                    // Unplugged and plugged in again (or a bounce): what was there has gone.
                    self.clear_port(r, t);
                }
                if new {
                    self.set_port(r, PortState::Debouncing, Some(self.now + DEBOUNCE_MS));
                } else if s.enable_changed && !s.enabled && state == PortState::Busy {
                    // The hub disabled the port itself (babble, a bus error).
                    self.log.push(format!("usb: {}: disabled by its hub.", self.port_name(r)));
                    self.clear_port(r, t);
                    self.set_port(r, PortState::Failed, None);
                }
            }
            Why::Debounced => {
                if state == PortState::Debouncing {
                    if let Some(p) = self.port_mut(r) {
                        p.tries = 0;
                    }
                    self.wait_address0(r, t);
                }
            }
            Why::Settled => {
                if state != PortState::Settling {
                    return;
                }
                if s.resetting {
                    let now = self.now;
                    let Some(p) = self.port_mut(r) else { return };
                    p.settle_rounds += 1;
                    if p.settle_rounds < MAX_SETTLE_ROUNDS {
                        p.due = Some(now + RECOVERY_MS);
                    } else {
                        self.port_failed(r, true, t);
                    }
                    return;
                }
                if !s.enabled {
                    if r.hub == HubRef::Root {
                        // A low- or full-speed device on a root port: EHCI can't talk to it, and
                        // this controller's companions aren't supported (note 0029, section 3).
                        self.log.push(format!(
                            "usb: {}: a low- or full-speed device, which needs a companion controller.",
                            self.port_name(r)
                        ));
                        self.release_port0(r);
                        self.set_port(r, PortState::Failed, None);
                    } else {
                        self.port_failed(r, true, t);
                    }
                    return;
                }
                let speed = if r.hub == HubRef::Root {
                    Speed::High
                } else {
                    s.speed.unwrap_or(Speed::Full)
                };
                if let Some(p) = self.port_mut(r) {
                    p.speed = speed;
                }
                self.find(r, t);
            }
        }
    }

    /// Port `r` waits its turn for address 0, and is reset when it has it: two devices reset
    /// at once would both answer at address 0.
    fn wait_address0(&mut self, r: PortRef, t: &mut impl Transport) {
        self.release_port0(r);
        self.set_port(r, PortState::WaitingAddress0, None);
        self.address0_queue.push_back(r);
        self.grant_address0(t);
    }

    /// Port `r` no longer needs address 0, if it had it.
    fn release_port0(&mut self, r: PortRef) {
        if self.address0 == Some(r) {
            self.address0 = None;
        }
    }

    /// Starts resetting port `r`.
    fn reset_port(&mut self, r: PortRef, t: &mut impl Transport) {
        if let Some(p) = self.port_mut(r) {
            p.settle_rounds = 0;
        }
        match r.hub {
            HubRef::Root => {
                t.root_reset(r.port, true);
                self.set_port(r, PortState::Resetting, Some(self.now + ROOT_RESET_MS));
            }
            HubRef::Device(k) => {
                self.send(
                    k,
                    Purpose::PortFeature(r.port, true),
                    &hub::set_port(r.port, hub::PORT_RESET),
                    &[],
                    TIMEOUT_MS,
                    t,
                );
                self.set_port(r, PortState::Resetting, Some(self.now + HUB_RESET_MS));
            }
        }
    }

    /// Takes away whatever is on port `r` (its device and everything below it), leaving the
    /// port empty.
    fn clear_port(&mut self, r: PortRef, t: &mut impl Transport) {
        let Some(p) = self.port_mut(r) else { return };
        let device = p.device.take();
        p.state = PortState::Empty;
        p.due = None;
        p.tries = 0;
        self.address0_queue.retain(|q| *q != r);
        if let Some(key) = device {
            self.remove_device(key, t);
        }
        self.release_port0(r);
    }

    /// The device on port `r` failed a step. It is tried again from its reset (once it has
    /// address 0 again), up to [`TRIES`]
    /// times in all if `retry`; then the port is disabled.
    fn port_failed(&mut self, r: PortRef, retry: bool, t: &mut impl Transport) {
        let Some(p) = self.port_mut(r) else { return };
        let device = p.device.take();
        p.tries += 1;
        let tries = p.tries;
        self.address0_queue.retain(|q| *q != r);
        if let Some(key) = device {
            self.remove_device(key, t);
        }
        self.release_port0(r);
        // Disabled at once, whether or not it is tried again: a device left on an enabled port
        // would still answer at address 0 while the next port has its turn.
        self.port_off(r, t);
        if retry && tries < TRIES {
            self.wait_address0(r, t);
            return;
        }
        self.log.push(format!(
            "usb: the device on {} doesn't answer; its port is disabled.",
            self.port_name(r)
        ));
        self.set_port(r, PortState::Failed, None);
    }

    /// Disables port `r`, so that nothing passes through it until it is reset again.
    fn port_off(&mut self, r: PortRef, t: &mut impl Transport) {
        match r.hub {
            HubRef::Root => t.root_disable(r.port),
            HubRef::Device(k) => self.send(
                k,
                Purpose::Quiet,
                &hub::clear_port(r.port, hub::PORT_ENABLE),
                &[],
                TIMEOUT_MS,
                t,
            ),
        }
    }

    // ---- address 0 and finding devices ----

    /// Gives address 0 to the next port waiting for it, if it is free, and resets that port.
    fn grant_address0(&mut self, t: &mut impl Transport) {
        while self.address0.is_none() && t.released(0) {
            let Some(r) = self.address0_queue.pop_front() else { return };
            if self.port(r).map(|p| p.state) != Some(PortState::WaitingAddress0) {
                continue;
            }
            self.address0 = Some(r);
            self.reset_port(r, t);
        }
    }

    /// Starts finding the device on port `r`, which has address 0 and has been reset.
    fn find(&mut self, r: PortRef, t: &mut impl Transport) {
        let Some(p) = self.port(r) else { return };
        let speed = p.speed;
        let route = self.route_to(r);
        let tt = if speed == Speed::High { None } else { self.translator(r) };
        if speed != Speed::High && tt.is_none() {
            // Only possible behind a full-speed hub on a root port, which can't happen on EHCI.
            self.release_port0(r);
            self.set_port(r, PortState::Failed, None);
            return;
        }
        let key = self.next_key;
        self.next_key += 1;
        let dev = Dev {
            key,
            address: 0,
            chosen: 0,
            speed,
            tt,
            route,
            at: r,
            max_packet0: if speed == Speed::High { 64 } else { 8 },
            step: Step::First8,
            due: None,
            device_bytes: Vec::new(),
            descriptor: None,
            config_bytes: Vec::new(),
            config: None,
            language: 0,
            strings: [String::new(), String::new(), String::new()],
            hub: None,
            children: Vec::new(),
            queue: VecDeque::new(),
            ep0_busy: false,
        };
        self.devices.insert(key, dev);
        if let Some(p) = self.port_mut(r) {
            p.state = PortState::Busy;
            p.device = Some(key);
        }
        let setup = Setup::get_descriptor(desc::kind::DEVICE, 0, 0, 8);
        self.send(key, Purpose::Step(Step::First8), &setup, &[], TIMEOUT_MS, t);
    }

    /// The transaction translator reaching a low- or full-speed device on port `r`: the nearest
    /// high-speed hub on the way to it, and the port of that hub leading to it.
    fn translator(&self, r: PortRef) -> Option<(u8, u8)> {
        let mut at = r;
        loop {
            let HubRef::Device(k) = at.hub else { return None };
            let hub = self.devices.get(&k)?;
            if hub.speed == Speed::High {
                return Some((hub.address, at.port));
            }
            at = hub.at;
        }
    }

    /// The lowest address no device has and the controller has finished with.
    fn free_address(&self, t: &impl Transport) -> Result<u8, bool> {
        let used = |a: u8| self.devices.values().any(|d| d.address == a || d.chosen == a);
        let mut unreleased = false;
        for a in 1..=MAX_ADDRESS {
            if used(a) {
                continue;
            }
            if t.released(a) {
                return Ok(a);
            }
            unreleased = true;
        }
        Err(unreleased)
    }

    /// Device `key` has an address of its own: address 0 is free for the next port.
    fn release_address0(&mut self, key: u32) {
        if let Some(at) = self.devices.get(&key).map(|d| d.at) {
            self.release_port0(at);
        }
    }

    /// A step's transfer finished.
    fn step_done(
        &mut self,
        key: u32,
        step: Step,
        outcome: Outcome,
        data: &[u8],
        t: &mut impl Transport,
    ) {
        let Some(d) = self.devices.get(&key) else { return };
        if d.step != step {
            return;
        }
        let r = d.at;
        let speed = d.speed;
        // A string the device refuses is left empty: many devices stall a string they named.
        if let Step::Languages | Step::String(_) = step
            && outcome == Outcome::Stalled
        {
            self.next_string(key, step, t);
            return;
        }
        if outcome != Outcome::Done {
            if d.tt.is_some() {
                self.clear_tt(key, 0, true, t);
            }
            self.port_failed(r, true, t);
            return;
        }
        match step {
            Step::First8 => match desc::max_packet0(data, speed) {
                Ok(size) => {
                    if let Some(d) = self.devices.get_mut(&key) {
                        d.max_packet0 = size;
                    }
                    self.choose_address(key, t);
                }
                Err(e) => self.refused(r, e, "its first descriptor is wrong", t),
            },
            Step::SetAddress => {
                let Some(d) = self.devices.get_mut(&key) else { return };
                d.address = d.chosen;
                d.chosen = 0;
                d.step = Step::AddressRest;
                d.due = Some(self.now + SET_ADDRESS_MS);
            }
            Step::Device18 => match DeviceDescriptor::parse(data, speed) {
                Ok(desc) => {
                    let Some(d) = self.devices.get_mut(&key) else { return };
                    d.device_bytes = data[..desc::DEVICE_DESCRIPTOR_LEN].to_vec();
                    d.descriptor = Some(desc);
                    let setup = Setup::get_descriptor(
                        desc::kind::CONFIGURATION,
                        0,
                        0,
                        desc::CONFIGURATION_LEN as u16,
                    );
                    self.next_step(key, Step::Config9, &setup, t);
                }
                Err(e) => self.refused(r, e, "its device descriptor is wrong", t),
            },
            Step::Config9 => match desc::configuration_total(data) {
                Ok(total) => {
                    let setup = Setup::get_descriptor(desc::kind::CONFIGURATION, 0, 0, total);
                    self.next_step(key, Step::ConfigAll, &setup, t);
                }
                Err(DescError::TooBig) => {
                    self.log.push(format!(
                        "usb: the device on {}: its configuration is over 16 KiB; refused.",
                        self.port_name(r)
                    ));
                    self.port_failed(r, false, t);
                }
                Err(e) => self.refused(r, e, "its configuration is wrong", t),
            },
            Step::ConfigAll => match Configuration::parse(data) {
                Ok(c) => {
                    let Some(d) = self.devices.get_mut(&key) else { return };
                    d.config_bytes = data[..usize::from(c.total)].to_vec();
                    let hub = d.descriptor.as_ref().is_some_and(|desc| is_hub(desc, &c));
                    d.config = Some(c);
                    let deep = hub && d.route.len() > MAX_HUB_DEPTH;
                    let any = d
                        .descriptor
                        .as_ref()
                        .is_some_and(|x| x.manufacturer | x.product_string | x.serial != 0);
                    // A hub too deep is refused before it is configured.
                    if deep {
                        self.log.push(format!(
                            "usb: the hub on {} is more than {MAX_HUB_DEPTH} deep; refused.",
                            self.port_name(r)
                        ));
                        self.port_failed(r, false, t);
                        return;
                    }
                    if any {
                        let setup = Setup::get_descriptor(desc::kind::STRING, 0, 0, 255);
                        self.next_step(key, Step::Languages, &setup, t);
                    } else {
                        self.set_configuration(key, t);
                    }
                }
                Err(DescError::TooBig) => {
                    self.log.push(format!(
                        "usb: the device on {}: more than {} interfaces; refused.",
                        self.port_name(r),
                        desc::MAX_INTERFACES
                    ));
                    self.port_failed(r, false, t);
                }
                Err(e) => self.refused(r, e, "its configuration is wrong", t),
            },
            Step::Languages => {
                match desc::languages(data).ok().as_deref().and_then(desc::choose_language) {
                    Some(lang) => {
                        if let Some(d) = self.devices.get_mut(&key) {
                            d.language = lang;
                        }
                        self.next_string(key, step, t);
                    }
                    // No language: no strings.
                    None => self.set_configuration(key, t),
                }
            }
            Step::String(i) => {
                if let Some(d) = self.devices.get_mut(&key) {
                    d.strings[usize::from(i)] = desc::string(data).unwrap_or_default();
                }
                self.next_string(key, step, t);
            }
            Step::SetConfiguration => self.configured(key, t),
            Step::HubDescriptor => match HubDescriptor::parse(data) {
                Ok(h) => self.power_hub(key, h, t),
                Err(e) => self.refused(r, e, "its hub descriptor is wrong", t),
            },
            _ => {}
        }
    }

    /// A descriptor the device sent is wrong: it is tried again.
    fn refused(&mut self, r: PortRef, e: DescError, what: &str, t: &mut impl Transport) {
        self.log.push(format!("usb: the device on {}: {what} ({e:?}).", self.port_name(r)));
        self.port_failed(r, true, t);
    }

    /// A device's timer is due.
    fn timer(&mut self, key: u32, step: Step, t: &mut impl Transport) {
        match step {
            Step::WaitAddress => self.choose_address(key, t),
            Step::AddressRest => {
                // Address 0's endpoint is finished with: the controller lets go of it (its
                // queue head), and the next port may have address 0 once it has.
                t.forget(0);
                self.release_address0(key);
                let setup = Setup::get_descriptor(
                    desc::kind::DEVICE,
                    0,
                    0,
                    desc::DEVICE_DESCRIPTOR_LEN as u16,
                );
                self.next_step(key, Step::Device18, &setup, t);
            }
            Step::HubPowerRest => {
                let Some(d) = self.devices.get_mut(&key) else { return };
                d.step = Step::Running;
                let n = d.hub.as_ref().map_or(0, |h| h.ports.len() as u8);
                // Every port is looked at once, whatever the hub's status endpoint says.
                for p in 1..=n {
                    self.read_port(PortRef { hub: HubRef::Device(key), port: p }, Why::Changed, t);
                }
                self.poll_hub(key, t);
            }
            _ => {}
        }
    }

    fn choose_address(&mut self, key: u32, t: &mut impl Transport) {
        let Some(r) = self.devices.get(&key).map(|d| d.at) else { return };
        match self.free_address(t) {
            Ok(a) => {
                if let Some(d) = self.devices.get_mut(&key) {
                    d.chosen = a;
                }
                self.next_step(key, Step::SetAddress, &Setup::set_address(a), t);
            }
            // The controller hasn't finished with a gone device's address yet: soon.
            Err(true) => {
                if let Some(d) = self.devices.get_mut(&key) {
                    d.step = Step::WaitAddress;
                    d.due = Some(self.now + 1);
                }
            }
            Err(false) => {
                self.log.push(format!(
                    "usb: the device on {}: the bus has {MAX_ADDRESS} devices already; refused.",
                    self.port_name(r)
                ));
                self.port_failed(r, false, t);
            }
        }
    }

    /// The string to read after `after` (languages, then maker, product and serial), or
    /// `SET_CONFIGURATION` once they are read.
    fn next_string(&mut self, key: u32, after: Step, t: &mut impl Transport) {
        let Some(d) = self.devices.get(&key) else { return };
        let Some(desc) = d.descriptor.as_ref() else { return };
        let indexes = [desc.manufacturer, desc.product_string, desc.serial];
        let from = match after {
            Step::String(i) => usize::from(i) + 1,
            _ => 0,
        };
        // Strings are read only if a language was found.
        let next = if d.language == 0 { None } else { (from..3).find(|&i| indexes[i] != 0) };
        match next {
            Some(i) => {
                let setup = Setup::get_descriptor(desc::kind::STRING, indexes[i], d.language, 255);
                self.next_step(key, Step::String(i as u8), &setup, t);
            }
            None => self.set_configuration(key, t),
        }
    }

    fn set_configuration(&mut self, key: u32, t: &mut impl Transport) {
        let Some(value) = self.devices.get(&key).and_then(|d| d.config.as_ref()).map(|c| c.value)
        else {
            return;
        };
        self.next_step(key, Step::SetConfiguration, &Setup::set_configuration(value), t);
    }

    /// The device is configured: a hub is set up, anything else has its interfaces listed.
    fn configured(&mut self, key: u32, t: &mut impl Transport) {
        let Some(d) = self.devices.get(&key) else { return };
        let (Some(desc), Some(config)) = (d.descriptor.as_ref(), d.config.as_ref()) else { return };
        let r = d.at;
        if is_hub(desc, config) {
            let endpoint = config
                .interfaces
                .first()
                .and_then(|i| {
                    i.endpoints.iter().find(|e| e.is_in() && e.kind == EndpointKind::Interrupt)
                })
                .copied();
            let Some(endpoint) = endpoint else {
                self.log
                    .push(format!("usb: the hub on {} has no status endpoint.", self.port_name(r)));
                self.port_failed(r, false, t);
                return;
            };
            if let Some(d) = self.devices.get_mut(&key) {
                d.hub = Some(HubState {
                    ports: Vec::new(),
                    endpoint,
                    power_good_ms: 0,
                    powered: 0,
                    repoll: None,
                });
            }
            self.next_step(key, Step::HubDescriptor, &hub::get_descriptor(71), t);
            return;
        }
        let parts: Vec<String> = d.route.iter().map(|p| format!("{p}")).collect();
        let path_base = format!("usb {}-{}", self.controller, parts.join("."));
        let mut added = Vec::new();
        let mut children = Vec::new();
        for (index, ifc) in config.interfaces.iter().enumerate() {
            let child = self.next_child + index as u32;
            children.push((child, index));
            added.push(Added {
                child,
                vendor: desc.vendor,
                product: desc.product,
                release: desc.release,
                class: ifc.class,
                subclass: ifc.subclass,
                protocol: ifc.protocol,
                number: ifc.number,
                speed: d.speed,
                path: format!("{path_base}:{}", ifc.number),
                maker: d.strings[0].clone(),
                name: d.strings[1].clone(),
                serial: d.strings[2].clone(),
            });
        }
        self.next_child += children.len() as u32;
        if let Some(d) = self.devices.get_mut(&key) {
            d.step = Step::Running;
            d.children = children;
        }
        self.events.extend(added.into_iter().map(Event::Added));
    }

    /// Powers every port of a new hub.
    fn power_hub(&mut self, key: u32, h: HubDescriptor, t: &mut impl Transport) {
        let Some(d) = self.devices.get_mut(&key) else { return };
        let Some(state) = d.hub.as_mut() else { return };
        state.ports = vec![Port::new(); usize::from(h.ports)];
        state.power_good_ms = u64::from(h.power_good_ms);
        state.powered = 0;
        d.step = Step::HubPower;
        for p in 1..=h.ports {
            self.send(
                key,
                Purpose::PortFeature(p, false),
                &hub::set_port(p, hub::PORT_POWER),
                &[],
                TIMEOUT_MS,
                t,
            );
        }
    }

    /// Waits for the hub's next status change.
    fn poll_hub(&mut self, key: u32, t: &mut impl Transport) {
        let Some(d) = self.devices.get(&key) else { return };
        let Some(h) = d.hub.as_ref() else { return };
        let (target, endpoint) = (d.target(), h.endpoint);
        let token = self.token(key, Purpose::StatusChange);
        t.interrupt_in(token, &target, &endpoint);
    }

    /// The hub's status endpoint answered: a bit for the hub itself and one for each port that
    /// changed.
    fn status_change(&mut self, key: u32, outcome: Outcome, data: &[u8], t: &mut impl Transport) {
        match outcome {
            Outcome::Done => {
                let n = self
                    .devices
                    .get(&key)
                    .and_then(|d| d.hub.as_ref())
                    .map_or(0, |h| h.ports.len() as u8);
                let bit =
                    |i: u8| data.get(usize::from(i / 8)).is_some_and(|b| b & (1 << (i % 8)) != 0);
                if bit(0) {
                    for f in [hub::C_HUB_LOCAL_POWER, hub::C_HUB_OVER_CURRENT] {
                        self.send(key, Purpose::Quiet, &hub::clear_hub(f), &[], TIMEOUT_MS, t);
                    }
                }
                for p in 1..=n {
                    if bit(p) {
                        self.read_port(
                            PortRef { hub: HubRef::Device(key), port: p },
                            Why::Changed,
                            t,
                        );
                    }
                }
                self.poll_hub(key, t);
            }
            Outcome::Gone => {}
            _ => {
                if let Some(h) = self.devices.get_mut(&key).and_then(|d| d.hub.as_mut()) {
                    h.repoll = Some(self.now + REPOLL_MS);
                }
            }
        }
    }

    /// Clears the transaction translator's buffer for `key`'s endpoint after a split transfer
    /// failed. Nothing for a high-speed device.
    fn clear_tt(&mut self, key: u32, endpoint: u8, control: bool, t: &mut impl Transport) {
        let Some(d) = self.devices.get(&key) else { return };
        let Some((hub_address, port)) = d.tt else { return };
        if d.address == 0 {
            return;
        }
        let address = d.address;
        let Some(hub_key) = self
            .devices
            .values()
            .find(|h| h.address == hub_address && h.hub.is_some())
            .map(|h| h.key)
        else {
            return;
        };
        let setup = hub::clear_tt_buffer(address, endpoint, control, port);
        self.send(hub_key, Purpose::Quiet, &setup, &[], TIMEOUT_MS, t);
    }

    // ---- removing devices ----

    /// Takes device `key` away, and everything below it first.
    fn remove_device(&mut self, key: u32, t: &mut impl Transport) {
        let ports: Vec<PortRef> = self
            .devices
            .get(&key)
            .and_then(|d| d.hub.as_ref())
            .map(|h| {
                (1..=h.ports.len() as u8)
                    .map(|p| PortRef { hub: HubRef::Device(key), port: p })
                    .collect()
            })
            .unwrap_or_default();
        for r in ports {
            self.clear_port(r, t);
        }
        let Some(d) = self.devices.remove(&key) else { return };
        for (child, _) in &d.children {
            self.events.push(Event::Removed(*child));
        }
        // Its transfers are ended by the transport, unreported; class drivers waiting for one
        // (started or still queued) are told it has gone.
        let mine: Vec<u64> =
            self.pending.iter().filter(|(_, (k, _))| *k == key).map(|(t, _)| *t).collect();
        for token in mine {
            if let Some((_, Purpose::Class(user))) = self.pending.remove(&token) {
                self.events.push(Event::ControlDone {
                    token: user,
                    outcome: Outcome::Gone,
                    data: Vec::new(),
                });
            }
        }
        // A device without an address of its own was being spoken to at address 0. (Its port
        // lets address 0 go.)
        if d.address == 0 && self.address0 == Some(d.at) {
            t.forget(0);
        }
        if d.address != 0 {
            t.forget(d.address);
        }
    }

    // ---- sending ----

    fn token(&mut self, key: u32, purpose: Purpose) -> u64 {
        let token = self.next_token;
        self.next_token += 1;
        self.pending.insert(token, (key, purpose));
        token
    }

    /// Sends a request of finding device `key`, and records the step it is at.
    fn next_step(&mut self, key: u32, step: Step, setup: &Setup, t: &mut impl Transport) {
        if let Some(d) = self.devices.get_mut(&key) {
            d.step = step;
        }
        self.send(key, Purpose::Step(step), setup, &[], TIMEOUT_MS, t);
    }

    /// Sends a control request to device `key`, or queues it if endpoint 0 is busy.
    fn send(
        &mut self,
        key: u32,
        purpose: Purpose,
        setup: &Setup,
        data: &[u8],
        timeout_ms: u32,
        t: &mut impl Transport,
    ) {
        let token = self.token(key, purpose);
        let Some(d) = self.devices.get_mut(&key) else { return };
        d.queue.push_back((token, *setup, data.to_vec(), timeout_ms));
        if !d.ep0_busy {
            self.next_control(key, t);
        }
    }

    /// Starts the next queued control request of device `key`, if endpoint 0 is free.
    fn next_control(&mut self, key: u32, t: &mut impl Transport) {
        let Some(d) = self.devices.get_mut(&key) else { return };
        if d.ep0_busy {
            return;
        }
        let Some((token, setup, data, timeout)) = d.queue.pop_front() else { return };
        d.ep0_busy = true;
        let target = d.target();
        t.control(token, &target, &setup, &data, timeout);
    }
}
