// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Setup packets and descriptors (USB 2.0, chapters 9 and 11).
//!
//! A **descriptor** is how a device describes itself: a few bytes, the first saying how long it
//! is and the second what kind it is. Everything here comes from a device, which may be broken
//! or made to attack the machine (note 0029, section 8), so every length and count is checked
//! against the bytes actually there before it is used, as `lib/devices` checks PCI
//! configuration space. A descriptor that doesn't fit is an error, never a read past the end.

use alloc::string::String;
use alloc::vec::Vec;

/// How fast a device talks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    /// 1.5 Mbit/s (USB 1.1: keyboards and mice).
    Low,
    /// 12 Mbit/s (USB 1.1).
    Full,
    /// 480 Mbit/s (USB 2).
    High,
}

/// The standard requests (USB 2.0, table 9-4).
pub mod request {
    #![allow(missing_docs)] // named as the specification names them
    pub const GET_STATUS: u8 = 0;
    pub const CLEAR_FEATURE: u8 = 1;
    pub const SET_FEATURE: u8 = 3;
    pub const SET_ADDRESS: u8 = 5;
    pub const GET_DESCRIPTOR: u8 = 6;
    pub const SET_DESCRIPTOR: u8 = 7;
    pub const GET_CONFIGURATION: u8 = 8;
    pub const SET_CONFIGURATION: u8 = 9;
    pub const GET_INTERFACE: u8 = 10;
    pub const SET_INTERFACE: u8 = 11;
    pub const SYNCH_FRAME: u8 = 12;
}

/// Descriptor types (USB 2.0, table 9-5, and the hub descriptor of table 11-13).
pub mod kind {
    #![allow(missing_docs)] // named as the specification names them
    pub const DEVICE: u8 = 1;
    pub const CONFIGURATION: u8 = 2;
    pub const STRING: u8 = 3;
    pub const INTERFACE: u8 = 4;
    pub const ENDPOINT: u8 = 5;
    pub const HUB: u8 = 0x29;
}

/// Device and interface classes this crate cares about.
pub mod class {
    /// A hub.
    pub const HUB: u8 = 9;
}

/// Who a request is for: the low five bits of `request_type`.
#[allow(missing_docs)] // named as the USB 2.0 specification names them
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recipient {
    Device,
    Interface,
    Endpoint,
    /// "Other": a hub's ports.
    Other,
    Reserved,
}

/// What kind of request it is: bits 5 and 6 of `request_type`.
#[allow(missing_docs)] // named as the USB 2.0 specification names them
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestKind {
    Standard,
    Class,
    Vendor,
    Reserved,
}

/// A control request's 8-byte setup packet, as the USB specification lays it out.
#[allow(missing_docs)] // named as the USB 2.0 specification names them
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

/// `request_type`'s direction bit: the device sends (IN).
pub const DEVICE_TO_HOST: u8 = 0x80;

impl Setup {
    /// The packet as it goes on the bus (little-endian).
    pub fn encode(&self) -> [u8; 8] {
        let [v0, v1] = self.value.to_le_bytes();
        let [i0, i1] = self.index.to_le_bytes();
        let [l0, l1] = self.length.to_le_bytes();
        [self.request_type, self.request, v0, v1, i0, i1, l0, l1]
    }

    /// True if the device answers with data (an IN request).
    pub fn is_in(&self) -> bool {
        self.request_type & DEVICE_TO_HOST != 0
    }

    /// Who the request is for.
    pub fn recipient(&self) -> Recipient {
        match self.request_type & 0x1F {
            0 => Recipient::Device,
            1 => Recipient::Interface,
            2 => Recipient::Endpoint,
            3 => Recipient::Other,
            _ => Recipient::Reserved,
        }
    }

    /// Standard, class or vendor.
    pub fn kind(&self) -> RequestKind {
        match (self.request_type >> 5) & 3 {
            0 => RequestKind::Standard,
            1 => RequestKind::Class,
            2 => RequestKind::Vendor,
            _ => RequestKind::Reserved,
        }
    }

    /// `GET_DESCRIPTOR` of a standard descriptor of the device.
    pub fn get_descriptor(kind: u8, index: u8, language: u16, length: u16) -> Setup {
        Setup {
            request_type: DEVICE_TO_HOST,
            request: request::GET_DESCRIPTOR,
            value: u16::from(kind) << 8 | u16::from(index),
            index: language,
            length,
        }
    }

    /// `SET_ADDRESS`: the device answers at `address` from now on.
    pub fn set_address(address: u8) -> Setup {
        Setup {
            request_type: 0,
            request: request::SET_ADDRESS,
            value: u16::from(address),
            index: 0,
            length: 0,
        }
    }

    /// `SET_CONFIGURATION`: chooses the configuration whose value is `value`.
    pub fn set_configuration(value: u8) -> Setup {
        Setup {
            request_type: 0,
            request: request::SET_CONFIGURATION,
            value: u16::from(value),
            index: 0,
            length: 0,
        }
    }

    /// `CLEAR_FEATURE(ENDPOINT_HALT)` on `endpoint` (its address, with the direction bit).
    pub fn clear_halt(endpoint: u8) -> Setup {
        Setup {
            request_type: 0x02,
            request: request::CLEAR_FEATURE,
            value: 0,
            index: u16::from(endpoint),
            length: 0,
        }
    }
}

/// Why a descriptor was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DescError {
    /// Fewer bytes than it says, or than its kind needs.
    Short,
    /// Not the kind asked for.
    WrongKind,
    /// A field holds a value that can't be (a packet size of 3, no configurations).
    Nonsense,
    /// More than this crate takes (a configuration over 16 KiB, a hub with 16 ports).
    TooBig,
}

/// The device descriptor (USB 2.0, table 9-8).
#[allow(missing_docs)] // named as the USB 2.0 specification names them
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceDescriptor {
    pub usb: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub max_packet0: u16,
    pub vendor: u16,
    pub product: u16,
    pub release: u16,
    pub manufacturer: u8,
    pub product_string: u8,
    pub serial: u8,
    pub configurations: u8,
}

/// The size of a whole device descriptor.
pub const DEVICE_DESCRIPTOR_LEN: usize = 18;

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

/// The first 8 bytes of a device descriptor, which are all a device can be asked for before it
/// has an address: they say how big endpoint 0's packets are.
pub fn max_packet0(b: &[u8], speed: Speed) -> Result<u16, DescError> {
    if b.len() < 8 {
        return Err(DescError::Short);
    }
    if b[1] != kind::DEVICE {
        return Err(DescError::WrongKind);
    }
    if usize::from(b[0]) < 8 {
        return Err(DescError::Short);
    }
    let size = u16::from(b[7]);
    // USB 2.0, section 5.5.3: low speed has 8; high speed 64; full speed any of these.
    let fits = match speed {
        Speed::Low => size == 8,
        Speed::Full => matches!(size, 8 | 16 | 32 | 64),
        Speed::High => size == 64,
    };
    if fits { Ok(size) } else { Err(DescError::Nonsense) }
}

impl DeviceDescriptor {
    /// Reads a whole device descriptor from a device of speed `speed`.
    pub fn parse(b: &[u8], speed: Speed) -> Result<DeviceDescriptor, DescError> {
        let max_packet0 = max_packet0(b, speed)?;
        if b.len() < DEVICE_DESCRIPTOR_LEN || usize::from(b[0]) < DEVICE_DESCRIPTOR_LEN {
            return Err(DescError::Short);
        }
        let d = DeviceDescriptor {
            usb: u16_at(b, 2),
            class: b[4],
            subclass: b[5],
            protocol: b[6],
            max_packet0,
            vendor: u16_at(b, 8),
            product: u16_at(b, 10),
            release: u16_at(b, 12),
            manufacturer: b[14],
            product_string: b[15],
            serial: b[16],
            configurations: b[17],
        };
        if d.configurations == 0 {
            return Err(DescError::Nonsense);
        }
        Ok(d)
    }
}

/// An endpoint's transfer type (bits 0 and 1 of its attributes).
#[allow(missing_docs)] // named as the USB 2.0 specification names them
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndpointKind {
    Control,
    Isochronous,
    Bulk,
    Interrupt,
}

/// An endpoint descriptor (USB 2.0, table 9-13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// Its address: the number in bits 0 to 3, and bit 7 set for IN (device to host).
    pub address: u8,
    /// Its transfer type.
    pub kind: EndpointKind,
    /// The largest packet, in bytes (bits 0 to 10 of `wMaxPacketSize`).
    pub max_packet: u16,
    /// For high-speed periodic endpoints, extra packets per microframe (bits 11 and 12).
    pub extra: u8,
    /// The polling interval, as the descriptor gives it (see [`Endpoint::interval_ms`]).
    pub interval: u8,
}

impl Endpoint {
    /// Its number, 1 to 15.
    pub fn number(&self) -> u8 {
        self.address & 0x0F
    }

    /// True for an IN endpoint (device to host).
    pub fn is_in(&self) -> bool {
        self.address & 0x80 != 0
    }

    /// How often an interrupt endpoint is to be polled, in milliseconds, rounded down to a
    /// power of two from 1 to 32 (note 0029, section 3). For high speed, `bInterval` is an
    /// exponent of 125-microsecond microframes; for low and full speed, milliseconds.
    pub fn interval_ms(&self, speed: Speed) -> u32 {
        let ms = match speed {
            Speed::High => {
                let exp = u32::from(self.interval.clamp(1, 16)) - 1;
                (1u32 << exp) / 8
            }
            Speed::Low | Speed::Full => u32::from(self.interval),
        };
        let ms = ms.clamp(1, 32);
        // Round down to a power of two.
        1 << (31 - ms.leading_zeros())
    }
}

/// One interface (alternate setting 0) of a configuration.
#[allow(missing_docs)] // named as the USB 2.0 specification names them
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    pub number: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub endpoints: Vec<Endpoint>,
    /// Where its descriptors are in the configuration's bytes: from its interface descriptor up
    /// to the next interface descriptor (so its endpoints and class-specific descriptors).
    pub start: usize,
    pub end: usize,
}

/// A configuration, with its interfaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Configuration {
    /// What `SET_CONFIGURATION` is given to choose it.
    pub value: u8,
    /// How many bytes the configuration's descriptors take in all (`wTotalLength`).
    pub total: u16,
    /// Its interfaces (alternate setting 0 of each).
    pub interfaces: Vec<Interface>,
}

/// The largest configuration taken (note 0029, section 4).
pub const MAX_CONFIGURATION: usize = 16 * 1024;
/// The most interfaces a device may have.
pub const MAX_INTERFACES: usize = 32;
/// The size of a configuration descriptor alone.
pub const CONFIGURATION_LEN: usize = 9;

/// `wTotalLength`, from a configuration descriptor's first 9 bytes.
pub fn configuration_total(b: &[u8]) -> Result<u16, DescError> {
    if b.len() < CONFIGURATION_LEN || usize::from(b[0]) < CONFIGURATION_LEN {
        return Err(DescError::Short);
    }
    if b[1] != kind::CONFIGURATION {
        return Err(DescError::WrongKind);
    }
    let total = u16_at(b, 2);
    if usize::from(total) < CONFIGURATION_LEN {
        return Err(DescError::Nonsense);
    }
    if usize::from(total) > MAX_CONFIGURATION {
        return Err(DescError::TooBig);
    }
    Ok(total)
}

impl Configuration {
    /// Reads a whole configuration: its descriptor and everything after it. Only alternate
    /// setting 0 of each interface is kept (alternate settings aren't in M7).
    pub fn parse(b: &[u8]) -> Result<Configuration, DescError> {
        let total = configuration_total(b)?;
        let b = b.get(..usize::from(total)).ok_or(DescError::Short)?;
        let value = b[5];
        let mut interfaces: Vec<Interface> = Vec::new();
        // The interface the descriptors being read belong to: an index into `interfaces`, or
        // none if they belong to an alternate setting that isn't kept.
        let mut current: Option<usize> = None;
        let mut at = usize::from(b[0]);
        while at < b.len() {
            let len = usize::from(b[at]);
            if len < 2 || at + len > b.len() {
                return Err(DescError::Short);
            }
            let d = &b[at..at + len];
            match d[1] {
                kind::INTERFACE => {
                    if len < 9 {
                        return Err(DescError::Short);
                    }
                    if let Some(i) = current {
                        interfaces[i].end = at;
                    }
                    current = None;
                    if d[3] == 0 {
                        if interfaces.iter().any(|i| i.number == d[2]) {
                            return Err(DescError::Nonsense);
                        }
                        if interfaces.len() == MAX_INTERFACES {
                            return Err(DescError::TooBig);
                        }
                        interfaces.push(Interface {
                            number: d[2],
                            class: d[5],
                            subclass: d[6],
                            protocol: d[7],
                            endpoints: Vec::new(),
                            start: at,
                            end: b.len(),
                        });
                        current = Some(interfaces.len() - 1);
                    }
                }
                kind::ENDPOINT => {
                    if len < 7 {
                        return Err(DescError::Short);
                    }
                    if let Some(i) = current {
                        let packet = u16_at(d, 4);
                        let e = Endpoint {
                            address: d[2],
                            kind: match d[3] & 3 {
                                0 => EndpointKind::Control,
                                1 => EndpointKind::Isochronous,
                                2 => EndpointKind::Bulk,
                                _ => EndpointKind::Interrupt,
                            },
                            max_packet: packet & 0x7FF,
                            extra: ((packet >> 11) & 3) as u8,
                            interval: d[6],
                        };
                        // Endpoint 0 is the control endpoint every device has; bits 4 to 6 of
                        // an address are reserved; a packet size of 0 moves nothing.
                        if e.number() == 0 || e.address & 0x70 != 0 || e.max_packet == 0 {
                            return Err(DescError::Nonsense);
                        }
                        let ifc = &mut interfaces[i];
                        if ifc.endpoints.iter().any(|x| x.address == e.address) {
                            return Err(DescError::Nonsense);
                        }
                        ifc.endpoints.push(e);
                    }
                }
                // Class-specific and other descriptors belong to the interface being read
                // (a keyboard's HID descriptor); their contents are its class driver's to read.
                _ => {}
            }
            at += len;
        }
        Ok(Configuration { value, total, interfaces })
    }
}

/// The most bytes of UTF-8 a device's string is cut to (note 0029, section 4).
pub const MAX_STRING: usize = 64;
/// US English, the language asked for if a device offers it.
pub const US_ENGLISH: u16 = 0x0409;

/// The languages a device's strings are in: its string descriptor 0.
pub fn languages(b: &[u8]) -> Result<Vec<u16>, DescError> {
    let body = string_body(b)?;
    Ok(body.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect())
}

/// The language to ask for: US English if offered, otherwise the first.
pub fn choose_language(langs: &[u16]) -> Option<u16> {
    if langs.contains(&US_ENGLISH) { Some(US_ENGLISH) } else { langs.first().copied() }
}

fn string_body(b: &[u8]) -> Result<&[u8], DescError> {
    if b.len() < 2 {
        return Err(DescError::Short);
    }
    if b[1] != kind::STRING {
        return Err(DescError::WrongKind);
    }
    let len = usize::from(b[0]);
    if len < 2 || len > b.len() {
        return Err(DescError::Short);
    }
    // An odd length leaves half a character, which is dropped.
    Ok(&b[2..len - (len % 2)])
}

/// A string descriptor, as UTF-8: invalid characters and control characters replaced, cut to
/// [`MAX_STRING`] bytes at a character boundary.
pub fn string(b: &[u8]) -> Result<String, DescError> {
    let body = string_body(b)?;
    let units = body.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
    let mut out = String::new();
    for c in char::decode_utf16(units) {
        let c = match c {
            Ok(c) if !c.is_control() => c,
            _ => char::REPLACEMENT_CHARACTER,
        };
        if out.len() + c.len_utf8() > MAX_STRING {
            break;
        }
        out.push(c);
    }
    // Trailing spaces and NULs are common padding.
    while out.ends_with(' ') {
        out.pop();
    }
    Ok(out)
}

/// The most ports a hub may have (note 0029, section 4).
pub const MAX_HUB_PORTS: u8 = 15;

/// A hub descriptor (USB 2.0, table 11-13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HubDescriptor {
    /// How many ports it has.
    pub ports: u8,
    /// How long, in milliseconds, after a port is powered before it may be used.
    pub power_good_ms: u32,
}

impl HubDescriptor {
    /// Reads a hub descriptor.
    pub fn parse(b: &[u8]) -> Result<HubDescriptor, DescError> {
        if b.len() < 7 || usize::from(b[0]) < 7 || usize::from(b[0]) > b.len() {
            return Err(DescError::Short);
        }
        if b[1] != kind::HUB {
            return Err(DescError::WrongKind);
        }
        let ports = b[2];
        if ports == 0 {
            return Err(DescError::Nonsense);
        }
        if ports > MAX_HUB_PORTS {
            return Err(DescError::TooBig);
        }
        Ok(HubDescriptor { ports, power_good_ms: u32::from(b[5]) * 2 })
    }
}

#[allow(missing_docs)] // named as the USB 2.0 specification names them
/// A port's state and what has changed, as a hub reports it (`GET_STATUS` to a port, USB 2.0
/// tables 11-21 and 11-22), and as the driver reads it from a root port.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PortStatus {
    pub connected: bool,
    pub enabled: bool,
    pub over_current: bool,
    pub resetting: bool,
    pub powered: bool,
    /// The attached device's speed (meaningful once the port is enabled).
    pub speed: Option<Speed>,
    pub connect_changed: bool,
    pub enable_changed: bool,
    pub over_current_changed: bool,
    pub reset_changed: bool,
}

impl PortStatus {
    /// From a hub's 4-byte answer.
    pub fn parse(b: &[u8]) -> Result<PortStatus, DescError> {
        if b.len() < 4 {
            return Err(DescError::Short);
        }
        let s = u16_at(b, 0);
        let c = u16_at(b, 2);
        let bit = |v: u16, n: u32| v & (1 << n) != 0;
        Ok(PortStatus {
            connected: bit(s, 0),
            enabled: bit(s, 1),
            over_current: bit(s, 3),
            resetting: bit(s, 4),
            powered: bit(s, 8),
            speed: Some(if bit(s, 9) {
                Speed::Low
            } else if bit(s, 10) {
                Speed::High
            } else {
                Speed::Full
            }),
            connect_changed: bit(c, 0),
            enable_changed: bit(c, 1),
            over_current_changed: bit(c, 3),
            reset_changed: bit(c, 4),
        })
    }

    /// The hub's 4 bytes for this status (for the simulated hubs in the tests).
    pub fn encode(&self) -> [u8; 4] {
        let mut s = 0u16;
        let mut c = 0u16;
        let set = |v: &mut u16, n: u32, on: bool| {
            if on {
                *v |= 1 << n
            }
        };
        set(&mut s, 0, self.connected);
        set(&mut s, 1, self.enabled);
        set(&mut s, 3, self.over_current);
        set(&mut s, 4, self.resetting);
        set(&mut s, 8, self.powered);
        set(&mut s, 9, self.speed == Some(Speed::Low));
        set(&mut s, 10, self.speed == Some(Speed::High));
        set(&mut c, 0, self.connect_changed);
        set(&mut c, 1, self.enable_changed);
        set(&mut c, 3, self.over_current_changed);
        set(&mut c, 4, self.reset_changed);
        let [s0, s1] = s.to_le_bytes();
        let [c0, c1] = c.to_le_bytes();
        [s0, s1, c0, c1]
    }
}

/// Hub class requests on a port (USB 2.0, section 11.24).
pub mod hub {
    #![allow(missing_docs)] // named as the specification names them
    use super::Setup;

    /// Port features (table 11-17).
    pub const PORT_ENABLE: u16 = 1;
    pub const PORT_RESET: u16 = 4;
    pub const PORT_POWER: u16 = 8;
    pub const C_PORT_CONNECTION: u16 = 16;
    pub const C_PORT_ENABLE: u16 = 17;
    pub const C_PORT_OVER_CURRENT: u16 = 19;
    pub const C_PORT_RESET: u16 = 20;
    /// Hub features: the hub's own changes.
    pub const C_HUB_LOCAL_POWER: u16 = 0;
    pub const C_HUB_OVER_CURRENT: u16 = 1;

    /// `request_type`: class request to the hub's ports ("other"), out or in.
    const TO_PORT: u8 = 0x23;
    const FROM_PORT: u8 = 0xA3;
    const TO_HUB: u8 = 0x20;
    const FROM_HUB: u8 = 0xA0;

    pub fn get_descriptor(length: u16) -> Setup {
        Setup {
            request_type: FROM_HUB,
            request: super::request::GET_DESCRIPTOR,
            value: u16::from(super::kind::HUB) << 8,
            index: 0,
            length,
        }
    }

    pub fn port_status(port: u8) -> Setup {
        Setup {
            request_type: FROM_PORT,
            request: super::request::GET_STATUS,
            value: 0,
            index: u16::from(port),
            length: 4,
        }
    }

    pub fn set_port(port: u8, feature: u16) -> Setup {
        Setup {
            request_type: TO_PORT,
            request: super::request::SET_FEATURE,
            value: feature,
            index: u16::from(port),
            length: 0,
        }
    }

    pub fn clear_port(port: u8, feature: u16) -> Setup {
        Setup {
            request_type: TO_PORT,
            request: super::request::CLEAR_FEATURE,
            value: feature,
            index: u16::from(port),
            length: 0,
        }
    }

    pub fn clear_hub(feature: u16) -> Setup {
        Setup {
            request_type: TO_HUB,
            request: super::request::CLEAR_FEATURE,
            value: feature,
            index: 0,
            length: 0,
        }
    }

    /// `CLEAR_TT_BUFFER` (section 11.24.2.3): after a split control or bulk transfer to
    /// `address`'s `endpoint` failed, so that a half-finished transaction can't confuse the
    /// next. `port` is the hub's port, for a hub with one translator per port.
    pub fn clear_tt_buffer(address: u8, endpoint: u8, control: bool, port: u8) -> Setup {
        let number = u16::from(endpoint & 0x0F);
        let kind: u16 = if control { 0 } else { 2 };
        let dir_in = u16::from(endpoint & 0x80 != 0 && !control);
        Setup {
            request_type: TO_PORT,
            request: 8,
            value: number | u16::from(address) << 4 | kind << 11 | dir_in << 15,
            index: u16::from(port),
            length: 0,
        }
    }

    /// `GET_STATUS` of the hub itself.
    pub fn hub_status() -> Setup {
        Setup {
            request_type: FROM_HUB,
            request: super::request::GET_STATUS,
            value: 0,
            index: 0,
            length: 4,
        }
    }
}
