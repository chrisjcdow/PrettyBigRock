// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! A simulated bus for the host tests (note 0029, section 10): root ports, high-speed hubs,
//! and low-, full- and high-speed devices behind them, answering as real ones do. Some
//! misbehave on purpose: they lie in their descriptors, stall, never answer, or are pulled out
//! half-way through being found.
//!
//! QEMU can't test hubs or split transactions (its only hub is a USB 1.1 one, which an EHCI
//! controller without companions can't use), so this is where that logic is tested before
//! Roxy. The simulation also checks the bus logic: that only one device is at address 0 at a
//! time, and that every transfer to a slow device names the right transaction translator.

use crate::bus::{Bus, Outcome, Target, Transport};
use crate::desc::{self, Endpoint, PortStatus, Setup, Speed};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// The most completions (or hub reports) one simulated millisecond may have: far more than any
/// test needs, so that reaching it means a loop.
const MAX_PER_MS: usize = 10_000;

/// How a device misbehaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Behaviour {
    Good,
    /// Never answers anything.
    Silent,
    /// Its first 8 bytes say endpoint 0's packets are 3 bytes long.
    BadPacketSize,
    /// Its configuration says it is longer than it is.
    ShortConfiguration,
    /// Its configuration claims 20 KiB.
    HugeConfiguration,
    /// Stalls every string request.
    StallsStrings,
    /// Is pulled out (by the test) when it receives its `n`th request.
    PulledAt(u32),
    /// Its string descriptors are garbage of the wrong kind.
    GarbageStrings,
}

/// A simulated device.
pub struct SimDevice {
    pub speed: Speed,
    pub device: Vec<u8>,
    pub config: Vec<u8>,
    /// String descriptors by index (0 is the language list).
    pub strings: Vec<(u8, Vec<u8>)>,
    pub hub: Option<SimHub>,
    pub behaviour: Behaviour,
    /// Its state: address, configuration, and whether it was reset and is waiting at address 0.
    pub address: u8,
    pub configured: u8,
    pub fresh: bool,
    /// How many requests it has had.
    pub requests: u32,
}

pub struct SimHub {
    pub ports: Vec<SimPort>,
}

#[derive(Default)]
pub struct SimPort {
    pub device: Option<Box<SimDevice>>,
    pub powered: bool,
    pub enabled: bool,
    /// When the reset now under way ends.
    pub reset_until: Option<u64>,
    pub connect_changed: bool,
    pub enable_changed: bool,
    pub reset_changed: bool,
    pub over_current: bool,
    pub over_current_changed: bool,
}

impl SimPort {
    fn status(&self) -> PortStatus {
        PortStatus {
            connected: self.device.is_some(),
            enabled: self.enabled,
            over_current: self.over_current,
            resetting: self.reset_until.is_some(),
            powered: self.powered,
            speed: self.device.as_ref().map(|d| d.speed),
            connect_changed: self.connect_changed,
            enable_changed: self.enable_changed,
            over_current_changed: self.over_current_changed,
            reset_changed: self.reset_changed,
        }
    }
    fn changed(&self) -> bool {
        self.connect_changed
            || self.enable_changed
            || self.reset_changed
            || self.over_current_changed
    }
}

// ---- making descriptors ----

pub fn device_descriptor(
    class: u8,
    vendor: u16,
    product: u16,
    packet0: u8,
    strings: [u8; 3],
) -> Vec<u8> {
    let mut d = vec![18, desc::kind::DEVICE, 0x00, 0x02, class, 0, 0, packet0];
    d.extend_from_slice(&vendor.to_le_bytes());
    d.extend_from_slice(&product.to_le_bytes());
    d.extend_from_slice(&0x0100u16.to_le_bytes());
    d.extend_from_slice(&strings);
    d.push(1);
    d
}

/// An interface: class, sub-class, protocol, and endpoints (address, attributes, packet size,
/// interval).
pub type SimInterface<'a> = (u8, u8, u8, &'a [(u8, u8, u16, u8)]);

pub fn configuration(interfaces: &[SimInterface<'_>]) -> Vec<u8> {
    let mut body = Vec::new();
    for (n, &(class, sub, proto, eps)) in interfaces.iter().enumerate() {
        body.extend_from_slice(&[
            9,
            desc::kind::INTERFACE,
            n as u8,
            0,
            eps.len() as u8,
            class,
            sub,
            proto,
            0,
        ]);
        // A class-specific descriptor, as a keyboard's HID descriptor is.
        if class == 3 {
            body.extend_from_slice(&[9, 0x21, 0x11, 0x01, 0, 1, 0x22, 63, 0]);
        }
        for &(address, attributes, packet, interval) in eps {
            let [p0, p1] = packet.to_le_bytes();
            body.extend_from_slice(&[
                7,
                desc::kind::ENDPOINT,
                address,
                attributes,
                p0,
                p1,
                interval,
            ]);
        }
    }
    let total = (9 + body.len()) as u16;
    let [t0, t1] = total.to_le_bytes();
    let mut c = vec![9, desc::kind::CONFIGURATION, t0, t1, interfaces.len() as u8, 1, 0, 0x80, 50];
    c.extend(body);
    c
}

pub fn string_descriptor(s: &str) -> Vec<u8> {
    let units: Vec<u16> = s.encode_utf16().collect();
    let mut d = vec![(2 + 2 * units.len()) as u8, desc::kind::STRING];
    for u in units {
        d.extend_from_slice(&u.to_le_bytes());
    }
    d
}

fn strings(maker: &str, name: &str, serial: &str) -> Vec<(u8, Vec<u8>)> {
    vec![
        (0, vec![4, desc::kind::STRING, 0x09, 0x04]),
        (1, string_descriptor(maker)),
        (2, string_descriptor(name)),
        (3, string_descriptor(serial)),
    ]
}

impl SimDevice {
    fn new(
        speed: Speed,
        device: Vec<u8>,
        config: Vec<u8>,
        strings: Vec<(u8, Vec<u8>)>,
    ) -> SimDevice {
        SimDevice {
            speed,
            device,
            config,
            strings,
            hub: None,
            behaviour: Behaviour::Good,
            address: 0,
            configured: 0,
            fresh: false,
            requests: 0,
        }
    }

    pub fn keyboard(speed: Speed, serial: &str) -> SimDevice {
        let packet = if speed == Speed::High { 64 } else { 8 };
        SimDevice::new(
            speed,
            device_descriptor(0, 0x046D, 0xC31C, packet, [1, 2, 3]),
            configuration(&[(3, 1, 1, &[(0x81, 3, 8, 10)])]),
            strings("Logitech", "USB Keyboard", serial),
        )
    }

    pub fn mouse(speed: Speed) -> SimDevice {
        let packet = if speed == Speed::High { 64 } else { 8 };
        SimDevice::new(
            speed,
            device_descriptor(0, 0x046D, 0xC077, packet, [1, 2, 0]),
            configuration(&[(3, 1, 2, &[(0x81, 3, 4, 10)])]),
            strings("Logitech", "USB Optical Mouse", ""),
        )
    }

    /// A keyboard with media keys: two interfaces.
    pub fn composite(speed: Speed) -> SimDevice {
        let packet = if speed == Speed::High { 64 } else { 8 };
        SimDevice::new(
            speed,
            device_descriptor(0, 0x413C, 0x2107, packet, [1, 2, 0]),
            configuration(&[(3, 1, 1, &[(0x81, 3, 8, 10)]), (3, 0, 0, &[(0x82, 3, 8, 10)])]),
            strings("Dell", "Keyboard", ""),
        )
    }

    pub fn stick(serial: &str) -> SimDevice {
        SimDevice::new(
            Speed::High,
            device_descriptor(0, 0x0781, 0x5567, 64, [1, 2, 3]),
            configuration(&[(8, 6, 0x50, &[(0x81, 2, 512, 0), (0x02, 2, 512, 0)])]),
            strings("SanDisk", "Cruzer Blade", serial),
        )
    }

    pub fn hub(speed: Speed, ports: u8) -> SimDevice {
        let packet = if speed == Speed::High { 64 } else { 8 };
        let interval = if speed == Speed::High { 12 } else { 255 };
        let mut d = SimDevice::new(
            speed,
            device_descriptor(desc::class::HUB, 0x8087, 0x0024, packet, [0, 0, 0]),
            configuration(&[(desc::class::HUB, 0, 0, &[(0x81, 3, 1, interval)])]),
            Vec::new(),
        );
        d.hub = Some(SimHub { ports: (0..ports).map(|_| SimPort::default()).collect() });
        d
    }

    pub fn behaving(mut self, b: Behaviour) -> SimDevice {
        self.behaviour = b;
        self
    }

    fn reset(&mut self) {
        self.address = 0;
        self.configured = 0;
        self.fresh = true;
    }

    /// Answers a control request: the data for an IN request, or why not.
    fn answer(&mut self, setup: &Setup, now: u64) -> Result<Vec<u8>, Outcome> {
        let len = usize::from(setup.length);
        let value_hi = (setup.value >> 8) as u8;
        let value_lo = (setup.value & 0xFF) as u8;
        match (setup.request_type, setup.request) {
            (0x80, desc::request::GET_DESCRIPTOR) => match value_hi {
                desc::kind::DEVICE => {
                    let mut d = self.device.clone();
                    if self.behaviour == Behaviour::BadPacketSize {
                        d[7] = 3;
                    }
                    d.truncate(len);
                    Ok(d)
                }
                desc::kind::CONFIGURATION => {
                    let mut c = self.config.clone();
                    match self.behaviour {
                        Behaviour::ShortConfiguration => {
                            let total = (c.len() + 40) as u16;
                            c[2..4].copy_from_slice(&total.to_le_bytes());
                        }
                        Behaviour::HugeConfiguration => {
                            c[2..4].copy_from_slice(&20480u16.to_le_bytes());
                        }
                        _ => {}
                    }
                    c.truncate(len);
                    Ok(c)
                }
                desc::kind::STRING => {
                    match self.behaviour {
                        Behaviour::StallsStrings => return Err(Outcome::Stalled),
                        Behaviour::GarbageStrings => return Ok(vec![0xFF, 0x01, 0x41]),
                        _ => {}
                    }
                    let s =
                        self.strings.iter().find(|(i, _)| *i == value_lo).map(|(_, s)| s.clone());
                    let mut s = s.ok_or(Outcome::Stalled)?;
                    s.truncate(len);
                    Ok(s)
                }
                _ => Err(Outcome::Stalled),
            },
            (0, desc::request::SET_ADDRESS) => {
                self.address = value_lo;
                self.fresh = false;
                Ok(Vec::new())
            }
            (0, desc::request::SET_CONFIGURATION) => {
                self.configured = value_lo;
                Ok(Vec::new())
            }
            _ => self.hub_answer(setup, now),
        }
    }

    fn hub_answer(&mut self, setup: &Setup, now: u64) -> Result<Vec<u8>, Outcome> {
        let Some(h) = self.hub.as_mut() else { return Err(Outcome::Stalled) };
        let port = |h: &mut SimHub| -> Result<usize, Outcome> {
            let i = usize::from(setup.index).checked_sub(1).ok_or(Outcome::Stalled)?;
            if i < h.ports.len() { Ok(i) } else { Err(Outcome::Stalled) }
        };
        match (setup.request_type, setup.request) {
            (0xA0, desc::request::GET_DESCRIPTOR) => {
                let n = h.ports.len() as u8;
                let mut d = vec![9, desc::kind::HUB, n, 0, 0, 50, 0, 0, 0xFF];
                d.truncate(usize::from(setup.length));
                Ok(d)
            }
            (0xA0, desc::request::GET_STATUS) => Ok(vec![0, 0, 0, 0]),
            (0x20, desc::request::CLEAR_FEATURE) => Ok(Vec::new()),
            (0xA3, desc::request::GET_STATUS) => {
                let i = port(h)?;
                Ok(h.ports[i].status().encode().to_vec())
            }
            (0x23, desc::request::SET_FEATURE) => {
                let i = port(h)?;
                let p = &mut h.ports[i];
                match setup.value {
                    desc::hub::PORT_POWER => {
                        p.powered = true;
                        if p.device.is_some() {
                            p.connect_changed = true;
                        }
                    }
                    desc::hub::PORT_RESET if p.powered && p.device.is_some() => {
                        p.enabled = false;
                        p.reset_until = Some(now + 10);
                    }
                    desc::hub::PORT_RESET => {}
                    _ => return Err(Outcome::Stalled),
                }
                Ok(Vec::new())
            }
            (0x23, desc::request::CLEAR_FEATURE) => {
                let i = port(h)?;
                let p = &mut h.ports[i];
                match setup.value {
                    desc::hub::PORT_ENABLE => p.enabled = false,
                    desc::hub::PORT_POWER => {
                        p.powered = false;
                        p.enabled = false;
                    }
                    desc::hub::C_PORT_CONNECTION => p.connect_changed = false,
                    desc::hub::C_PORT_ENABLE => p.enable_changed = false,
                    desc::hub::C_PORT_RESET => p.reset_changed = false,
                    desc::hub::C_PORT_OVER_CURRENT => p.over_current_changed = false,
                    _ => return Err(Outcome::Stalled),
                }
                Ok(Vec::new())
            }
            // CLEAR_TT_BUFFER.
            (0x23, 8) => Ok(Vec::new()),
            _ => Err(Outcome::Stalled),
        }
    }
}

/// A device that can be reached: its route, the transaction translator that reaches it, its
/// speed and address, and whether it waits at address 0.
type Reached = (Vec<u8>, Option<(u8, u8)>, Speed, u8, bool);

/// A transfer in flight: when it finishes, and to whom.
struct InFlight {
    due: u64,
    token: u64,
    address: u8,
    /// `None` for an interrupt read, which waits for a change.
    setup: Option<Setup>,
    hub_poll: bool,
}

/// The simulated controller: root ports, and everything plugged in.
pub struct Sim {
    pub root: Vec<SimPort>,
    pub now: u64,
    flight: Vec<InFlight>,
    /// Addresses forgotten, and when the controller will have let go of them.
    releasing: Vec<(u8, u64)>,
    /// Addresses that have had transfers since they were last forgotten: as a real controller
    /// keeps an address's queue heads until told, these aren't released.
    used: Vec<u8>,
    /// A root port changed (what `USBSTS`'s port-change bit would say).
    pub root_changed: bool,
    /// What the bus logic did wrong, if anything.
    pub violations: Vec<String>,
    pub transfers: u32,
}

impl Sim {
    pub fn new(ports: u8) -> Sim {
        Sim {
            root: (0..ports).map(|_| SimPort::default()).collect(),
            now: 0,
            flight: Vec::new(),
            releasing: Vec::new(),
            used: Vec::new(),
            root_changed: false,
            violations: Vec::new(),
            transfers: 0,
        }
    }

    /// The port at `route` (root port first).
    fn port_at(&mut self, route: &[u8]) -> Option<&mut SimPort> {
        let (&first, rest) = route.split_first()?;
        let mut p = self.root.get_mut(usize::from(first) - 1)?;
        for &n in rest {
            p = p.device.as_mut()?.hub.as_mut()?.ports.get_mut(usize::from(n) - 1)?;
        }
        Some(p)
    }

    /// Plugs `d` in at `route`.
    pub fn plug(&mut self, route: &[u8], d: SimDevice) {
        let root = route.len() == 1;
        let p = self.port_at(route).expect("no such port");
        p.device = Some(Box::new(d));
        p.connect_changed = true;
        if root {
            self.root_changed = true;
        }
    }

    /// Pulls out whatever is at `route`.
    pub fn unplug(&mut self, route: &[u8]) {
        let root = route.len() == 1;
        let p = self.port_at(route).expect("no such port");
        p.device = None;
        p.enabled = false;
        p.connect_changed = true;
        if root {
            self.root_changed = true;
        }
    }

    /// Reports an over-current on `route`.
    pub fn over_current(&mut self, route: &[u8]) {
        let root = route.len() == 1;
        let p = self.port_at(route).expect("no such port");
        p.over_current = true;
        p.over_current_changed = true;
        if root {
            self.root_changed = true;
        }
    }

    /// The device at `route`.
    fn device_at(&mut self, route: &[u8]) -> Option<&mut SimDevice> {
        self.port_at(route)?.device.as_deref_mut()
    }

    /// Every device that can be reached (through enabled ports): its route, the transaction
    /// translator that reaches it, its speed, address, and whether it waits at address 0.
    fn reachable(&self) -> Vec<Reached> {
        fn walk(
            ports: &[SimPort],
            route: &mut Vec<u8>,
            tt: Option<(u8, u8)>,
            parent: Option<(u8, Speed)>,
            out: &mut Vec<Reached>,
        ) {
            for (i, p) in ports.iter().enumerate() {
                if !p.enabled {
                    continue;
                }
                let Some(d) = p.device.as_ref() else { continue };
                let port = i as u8 + 1;
                route.push(port);
                // The translator: this port's if its hub is high speed and the device isn't;
                // otherwise whatever reached the hub.
                let mine = match (d.speed, parent) {
                    (Speed::High, _) => None,
                    (_, Some((addr, Speed::High))) => Some((addr, port)),
                    _ => tt,
                };
                out.push((route.clone(), mine, d.speed, d.address, d.fresh));
                if let Some(h) = d.hub.as_ref() {
                    walk(&h.ports, route, mine, Some((d.address, d.speed)), out);
                }
                route.pop();
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut Vec::new(), None, None, &mut out);
        out
    }

    /// Finds the route to the device a transfer to `target` reaches, checking how the bus logic
    /// addressed it if `check`.
    fn find(&mut self, target: &Target, check: bool) -> Option<Vec<u8>> {
        let matching: Vec<_> =
            self.reachable()
                .into_iter()
                .filter(|&(_, _, _, address, fresh)| {
                    if target.address == 0 { fresh } else { address == target.address && !fresh }
                })
                .collect();
        if matching.len() > 1 && check {
            self.violations.push(alloc::format!(
                "{} devices answer at address {}",
                matching.len(),
                target.address
            ));
        }
        let (route, tt, speed, _, _) = matching.into_iter().next()?;
        if check {
            if speed != target.speed {
                self.violations.push(alloc::format!(
                    "{route:?}: sent at {:?} to a {speed:?} device",
                    target.speed
                ));
            }
            if tt != target.tt {
                self.violations.push(alloc::format!(
                    "{route:?}: translator {:?}, should be {tt:?}",
                    target.tt
                ));
            }
        }
        Some(route)
    }

    /// Runs the simulation and the bus for `ms` milliseconds.
    pub fn run(&mut self, bus: &mut Bus, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            self.now += 1;
            self.tick();
            if core::mem::take(&mut self.root_changed) {
                bus.root_changed(self.now, self);
            }
            // Completions due now, oldest first. A completion may start another transfer, but
            // that one is due a millisecond later at the soonest; the bound turns a mistake
            // into a failed test instead of a loop that eats the machine's memory.
            let mut handled = 0;
            while let Some(i) = self.flight.iter().position(|f| f.due <= self.now && !f.hub_poll) {
                handled += 1;
                assert!(
                    handled <= MAX_PER_MS,
                    "more than {MAX_PER_MS} completions in one millisecond"
                );
                let f = self.flight.remove(i);
                let (outcome, data) = self.finish(&f);
                bus.completed(f.token, outcome, &data, self.now, self);
            }
            // Hubs' status endpoints, answered when a port of theirs has a change. As a real
            // hub, each read is answered no sooner than its polling interval after it was
            // started: the bus starts the next read at once, before the change bits are
            // cleared (that takes a control request), so answering at once would answer the
            // same change for ever within one millisecond.
            let mut handled = 0;
            loop {
                let polls: Vec<(usize, u8)> = self
                    .flight
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| f.hub_poll && f.due <= self.now)
                    .map(|(i, f)| (i, f.address))
                    .collect();
                let ready =
                    polls.into_iter().find(|&(_, a)| self.hub_changes(a).is_some()).map(|(i, _)| i);
                let Some(i) = ready else { break };
                handled += 1;
                assert!(
                    handled <= MAX_PER_MS,
                    "more than {MAX_PER_MS} hub reports in one millisecond"
                );
                let f = self.flight.remove(i);
                let bits = self.hub_changes(f.address).unwrap_or_default();
                bus.completed(f.token, Outcome::Done, &bits, self.now, self);
            }
            if bus.next_wake().is_some_and(|w| w <= self.now) {
                bus.wake(self.now, self);
            }
        }
    }

    /// Ends resets that are due.
    fn tick(&mut self) {
        fn end_resets(ports: &mut [SimPort], now: u64) {
            for p in ports {
                if p.reset_until.is_some_and(|t| t <= now) {
                    p.reset_until = None;
                    p.reset_changed = true;
                    if let Some(d) = p.device.as_mut() {
                        p.enabled = true;
                        d.reset();
                    }
                }
                if let Some(h) = p.device.as_mut().and_then(|d| d.hub.as_mut()) {
                    end_resets(&mut h.ports, now);
                }
            }
        }
        let now = self.now;
        end_resets(&mut self.root, now);
    }

    /// The status bitmap of the hub at `address`, if any of its ports has changed.
    fn hub_changes(&mut self, address: u8) -> Option<Vec<u8>> {
        let t = Target { address, speed: Speed::High, max_packet: 64, tt: None };
        let route = self.find(&t, false)?;
        let h = self.device_at(&route)?.hub.as_ref()?;
        let mut bits = vec![0u8; (h.ports.len() + 1).div_ceil(8)];
        for (i, p) in h.ports.iter().enumerate() {
            if p.changed() {
                bits[(i + 1) / 8] |= 1 << ((i + 1) % 8);
            }
        }
        bits.iter().any(|&b| b != 0).then_some(bits)
    }

    fn finish(&mut self, f: &InFlight) -> (Outcome, Vec<u8>) {
        // A silent device's request: no answer within the time limit.
        let Some(setup) = f.setup else { return (Outcome::TimedOut, Vec::new()) };
        let target = Target { address: f.address, speed: Speed::High, max_packet: 64, tt: None };
        let Some(route) = self.find(&target, false) else {
            // Nobody there any more: a real controller would see no answer.
            return (Outcome::TimedOut, Vec::new());
        };
        let now = self.now;
        let dev = self.device_at(&route).expect("found just now");
        dev.requests += 1;
        if let Behaviour::PulledAt(n) = dev.behaviour
            && dev.requests >= n
        {
            self.unplug(&route);
            return (Outcome::TimedOut, Vec::new());
        }
        match dev.answer(&setup, now) {
            Ok(data) => (Outcome::Done, data),
            Err(o) => (o, Vec::new()),
        }
    }
}

impl Transport for Sim {
    fn root_ports(&self) -> u8 {
        self.root.len() as u8
    }

    fn root_status(&mut self, port: u8) -> PortStatus {
        let p = &self.root[usize::from(port) - 1];
        let mut s = p.status();
        s.speed = Some(Speed::High);
        s
    }

    fn root_clear_changes(&mut self, port: u8) {
        let p = &mut self.root[usize::from(port) - 1];
        p.connect_changed = false;
        p.enable_changed = false;
        p.over_current_changed = false;
    }

    fn root_reset(&mut self, port: u8, on: bool) {
        let p = &mut self.root[usize::from(port) - 1];
        if on {
            p.enabled = false;
            p.reset_until = Some(u64::MAX);
        } else {
            p.reset_until = None;
            // EHCI enables a root port after reset only for a high-speed device.
            if let Some(d) = p.device.as_mut() {
                d.reset();
                p.enabled = d.speed == Speed::High;
            }
        }
    }

    fn root_power(&mut self, port: u8, on: bool) {
        let p = &mut self.root[usize::from(port) - 1];
        p.powered = on;
        if !on {
            p.enabled = false;
        }
    }

    fn root_disable(&mut self, port: u8) {
        self.root[usize::from(port) - 1].enabled = false;
    }

    fn control(
        &mut self,
        token: u64,
        target: &Target,
        setup: &Setup,
        data: &[u8],
        timeout_ms: u32,
    ) {
        self.transfers += 1;
        if !self.used.contains(&target.address) {
            self.used.push(target.address);
        }
        if !setup.is_in() && data.len() != usize::from(setup.length) {
            self.violations.push(alloc::format!(
                "a request sent {} bytes, saying {}",
                data.len(),
                setup.length
            ));
        }
        let silent = match self.find(target, true) {
            Some(route) => self.device_at(&route).is_some_and(|d| d.behaviour == Behaviour::Silent),
            None => true,
        };
        // A silent device's request is kept with no setup, and times out.
        let (due, setup) = if silent {
            (self.now + u64::from(timeout_ms), None)
        } else {
            (self.now + 1, Some(*setup))
        };
        self.flight.push(InFlight { due, token, address: target.address, setup, hub_poll: false });
    }

    fn interrupt_in(&mut self, token: u64, target: &Target, endpoint: &Endpoint) {
        let due = self.now + u64::from(endpoint.interval_ms(target.speed));
        self.flight.push(InFlight {
            due,
            token,
            address: target.address,
            setup: None,
            hub_poll: true,
        });
    }

    fn forget(&mut self, address: u8) {
        self.flight.retain(|f| f.address != address);
        self.used.retain(|&a| a != address);
        self.releasing.push((address, self.now + 2));
    }

    fn released(&self, address: u8) -> bool {
        !self.used.contains(&address)
            && !self.releasing.iter().any(|&(a, t)| a == address && t > self.now)
    }
}
