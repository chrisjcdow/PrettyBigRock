// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The USB keyboard, mouse and tablet driver (docs/design/0030-usb-devices-and-disks.md,
//! section 2): serves `pbr.input` for a USB interface of class 3 (HID, "human interface
//! device"), over `pbr.usb` (note 0029).
//!
//! A HID device describes the reports it sends in a **report descriptor**; `pbr-hid` reads it
//! and turns each report into events. A device whose descriptor can't be read, but which
//! supports the fixed **boot protocol** (what firmware uses), is switched to that instead.
//! Anything else (a game pad, a UPS) is declined.
//!
//! Like every class driver, this one holds one capability, to its interface on the USB host
//! driver, and nothing else. If the host driver restarts, that capability stops working; the
//! driver releases whatever keys and buttons it last saw down, asks the device manager for the
//! interface again (`reconnect`), sets the device up again and carries on.
//!
//! Two threads: the main one serves `pbr.input`, and a reader thread waits for reports. They
//! share the [`Input`] (the ring clients read events from) through a lock.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use granite::endpoint::{Endpoint, ReplyCap};
use granite::interface::CallError;
use granite::lock::Lock;
use granite::message::Incoming;
use granite::{process, thread, time};
use pbr_devices::keys;
use pbr_driver::input::Input;
use pbr_driver::{CLIENT_BADGE, Device, READY_MS, Service, serve};
use pbr_hid::{Decoder, Descriptor, Event, Kind, MAX_DESCRIPTOR};
use pbr_interfaces::pbr_driver_host as host;
use pbr_interfaces::pbr_input::{self as input, InputKind};
use pbr_interfaces::pbr_usb::{self as usb, Setup, UsbError};

granite::main!(main);

/// How long calls to the host driver other than `interrupt_in` may take, and a `reconnect`
/// (which waits for a restart to finish).
const CALL_MS: u64 = 5_000;
/// The time limit given to each control transfer, which the host driver enforces.
const CONTROL_MS: u32 = 1_000;
/// How long a `reconnect` may take: the device manager gives up after 10 seconds itself.
const RECONNECT_MS: u64 = 15_000;
/// Failed `interrupt_in` calls in a row after which the driver ends to be restarted.
const MAX_ERRORS: u32 = 50;
/// The most a product name may be, in bytes (`pbr.input`'s limit).
const NAME_BYTES: usize = 64;

/// USB descriptor types used here.
const DESC_STRING: u16 = 3;
const DESC_ENDPOINT: u8 = 5;
const DESC_HID: u8 = 0x21;
const DESC_REPORT: u16 = 0x22;
/// The language to prefer for product names: US English.
const ENGLISH: u16 = 0x0409;

fn main(mut start: granite::Start) -> i32 {
    let mut dev = match Device::from_start(&mut start) {
        Ok(d) => d,
        Err(e) => {
            granite::println!("usb-hid: {e}");
            return 1;
        }
    };
    let (Some(iface), Some(host_ep)) = (dev.usb.take(), dev.host.take()) else {
        granite::println!("usb-hid: started without an interface");
        return 1;
    };
    let subclass = dev.record.subclass;
    let protocol = dev.record.prog_if;
    let number = u16::from(dev.record.revision);
    let mut link = Link {
        usb: usb_client(iface),
        host: host::Client::new(host_ep),
        number,
        idle_logged: false,
    };
    link.host.set_timeout_ms(CALL_MS);

    // What the interface and its device say about themselves.
    let described = match link.usb.describe() {
        Ok(d) => d,
        Err(e) => {
            granite::println!("usb-hid: can't describe the interface: {e}");
            return 1;
        }
    };
    let (hid_len, endpoint) = find_descriptors(&described.interface);
    let Some(endpoint) = endpoint else {
        return decline(&mut link, "no interrupt endpoint");
    };

    // The report descriptor, if the device has one and it parses and is something we drive.
    let from_report = hid_len.and_then(|len| link.report_descriptor(len)).and_then(|desc| {
        let kind = pbr_hid::kind(&desc)?;
        Some((desc, kind))
    });
    // Otherwise the boot protocol, for an interface that supports it.
    let (desc, kind, boot) = match from_report {
        Some((desc, kind)) => (desc, kind, false),
        None => {
            let boot = match (subclass, protocol) {
                (1, 1) => Some((Descriptor::boot_keyboard(), Kind::Keyboard)),
                (1, 2) => Some((Descriptor::boot_mouse(), Kind::Mouse)),
                _ => None,
            };
            let Some((desc, kind)) = boot else {
                return decline(&mut link, "not a keyboard, mouse or tablet");
            };
            granite::println!("usb-hid: no usable report descriptor; using the boot protocol");
            (desc, kind, true)
        }
    };
    link.configure(boot);

    let name = link
        .product_name(described.device.get(15).copied().unwrap_or(0))
        .unwrap_or_else(|| String::from(default_name(kind)));
    granite::println!("usb-hid: {kind:?} \"{name}\"");
    let input = match Input::new(input_kind(kind), &name) {
        Ok(i) => Arc::new(Lock::new(i)),
        Err(e) => {
            granite::println!("usb-hid: {e}");
            return 1;
        }
    };

    // Tell the device manager we're serving. (Its capability can only be sent to, not
    // copied, so the same client is kept for `reconnect` later.)
    let service = match Endpoint::create() {
        Ok(e) => e,
        Err(e) => {
            granite::println!("usb-hid: can't make an endpoint: {e}");
            return 1;
        }
    };
    link.host.set_deadline(time::after_ms(READY_MS));
    let said = service
        .mint(
            CLIENT_BADGE,
            granite::sys::rights::SEND
                | granite::sys::rights::TRANSFER
                | granite::sys::rights::DUPLICATE,
        )
        .map_err(|e| alloc::format!("{e}"))
        .and_then(|own| link.host.ready(own.0).map_err(|e| alloc::format!("{e}")));
    if let Err(e) = said {
        granite::println!("usb-hid: the device manager didn't take the endpoint: {e}");
        return 1;
    }
    link.host.set_timeout_ms(RECONNECT_MS);

    // The reader thread owns the interface, the decoder and the host client from here on.
    let reader = Reader {
        link,
        decoder: Decoder::new(desc),
        input: Arc::clone(&input),
        endpoint,
        boot,
        errors: 0,
        unknown: BTreeSet::new(),
    };
    if let Err(e) = thread::spawn(move || reader.run()) {
        granite::println!("usb-hid: can't start the reader thread: {e}");
        return 1;
    }
    serve(&service, 0, &mut Hid { input })
}

/// Tells the device manager this interface isn't ours to drive, and ends.
fn decline(link: &mut Link, reason: &str) -> i32 {
    granite::println!("usb-hid: declining the interface: {reason}");
    if let Err(e) = link.host.decline(reason) {
        granite::println!("usb-hid: decline failed: {e}");
    }
    0
}

fn usb_client(ep: Endpoint) -> usb::Client {
    let mut c = usb::Client::new(ep);
    c.set_timeout_ms(CALL_MS);
    c
}

/// What `pbr.input` calls a kind of device.
fn input_kind(kind: Kind) -> InputKind {
    match kind {
        Kind::Keyboard => InputKind::Keyboard,
        Kind::Mouse => InputKind::Mouse,
        Kind::Tablet => InputKind::Tablet,
        Kind::KeyboardAndMouse => InputKind::KeyboardAndMouse,
    }
}

/// The name for a device with no product string.
fn default_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Keyboard => "USB keyboard",
        Kind::Mouse => "USB mouse",
        Kind::Tablet => "USB tablet",
        Kind::KeyboardAndMouse => "USB keyboard and mouse",
    }
}

/// Walks the interface's descriptors (each starts with its length and type) for the HID
/// descriptor's report descriptor length, and the first interrupt IN endpoint's address.
///
/// The bytes come from a device that may be broken, so a length that is zero or runs past the
/// end simply ends the walk.
fn find_descriptors(bytes: &[u8]) -> (Option<u16>, Option<u8>) {
    let (mut report_len, mut endpoint) = (None, None);
    let mut rest = bytes;
    while let [len, kind, ..] = rest {
        let len = usize::from(*len);
        let Some(this) = rest.get(..len).filter(|_| len >= 2) else { break };
        match *kind {
            // bLength, bDescriptorType, bcdHID (2), bCountryCode, bNumDescriptors, then that
            // many (type, 16-bit length) entries.
            DESC_HID if report_len.is_none() => {
                let count = usize::from(this.get(5).copied().unwrap_or(0));
                for entry in this.get(6..).unwrap_or(&[]).chunks_exact(3).take(count) {
                    if u16::from(entry[0]) == DESC_REPORT {
                        let n = u16::from_le_bytes([entry[1], entry[2]]);
                        report_len = Some(n.min(MAX_DESCRIPTOR as u16));
                        break;
                    }
                }
            }
            // bLength, bDescriptorType, bEndpointAddress, bmAttributes: an interrupt (type 3)
            // endpoint with the direction bit set is device-to-host.
            DESC_ENDPOINT if endpoint.is_none() => {
                if let (Some(&addr), Some(&attrs)) = (this.get(2), this.get(3))
                    && addr & 0x80 != 0
                    && attrs & 3 == 3
                {
                    endpoint = Some(addr);
                }
            }
            _ => {}
        }
        rest = &rest[len..];
    }
    (report_len, endpoint)
}

/// The interface's capability and the device manager, plus what is needed to set the device up.
struct Link {
    usb: usb::Client,
    host: host::Client,
    /// The interface's number.
    number: u16,
    /// Whether a refused SET_IDLE has been logged (it is, at most once).
    idle_logged: bool,
}

/// Whether the call failed because the capability stopped working: the host driver was
/// restarted or the device unplugged. (`CallError::Service` carries the service's own error,
/// `CallError::Call` the kernel's.)
fn lost(e: &CallError<UsbError>) -> bool {
    matches!(e, CallError::Service(UsbError::Gone) | CallError::Call(granite::Error::PeerGone))
}

impl Link {
    /// A control transfer on endpoint 0 with no data to send.
    fn control(
        &self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        length: u16,
    ) -> Result<Vec<u8>, CallError<UsbError>> {
        let setup = Setup { request_type, request, value, index, length };
        self.usb.control(&setup, &[], CONTROL_MS)
    }

    /// Reads the report descriptor (`len` bytes) and parses it. `None` if the device won't
    /// give it, or it doesn't parse: the caller then tries the boot protocol.
    fn report_descriptor(&self, len: u16) -> Option<Descriptor> {
        if len == 0 {
            return None;
        }
        // GET_DESCRIPTOR (6), type Report, to the interface (0x81: device to host, standard,
        // interface).
        let bytes = match self.control(0x81, 6, DESC_REPORT << 8, self.number, len) {
            Ok(b) => b,
            Err(e) => {
                granite::println!("usb-hid: can't read the report descriptor: {e}");
                return None;
            }
        };
        match pbr_hid::parse(&bytes) {
            Ok(d) => Some(d),
            Err(e) => {
                granite::println!("usb-hid: the report descriptor doesn't parse: {e:?}");
                None
            }
        }
    }

    /// Puts the device in the mode the driver decoded for: SET_PROTOCOL(boot) if `boot`, then
    /// SET_IDLE(0), so it reports only on change. A device that refuses either is carried on
    /// with (SET_IDLE is optional; a refused SET_PROTOCOL is logged each time).
    fn configure(&mut self, boot: bool) {
        // Class requests (type 0x21: host to device, class, interface): SET_PROTOCOL is 0x0B,
        // SET_IDLE 0x0A.
        if boot && let Err(e) = self.control(0x21, 0x0B, 0, self.number, 0) {
            granite::println!("usb-hid: SET_PROTOCOL(boot) failed: {e}");
        }
        if let Err(e) = self.control(0x21, 0x0A, 0, self.number, 0)
            && !self.idle_logged
        {
            self.idle_logged = true;
            granite::println!("usb-hid: SET_IDLE failed ({e}); carrying on");
        }
    }

    /// The device's product string, if it has one and it can be read.
    fn product_name(&self, index: u8) -> Option<String> {
        if index == 0 {
            return None;
        }
        // String 0 lists the languages the others come in, as 16-bit codes after a 2-byte
        // header. Prefer US English, else the first, else try US English anyway.
        let langs = self.control(0x80, 6, DESC_STRING << 8, 0, 255).ok()?;
        let codes: Vec<u16> = langs
            .get(2..)
            .unwrap_or(&[])
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let lang = if codes.is_empty() || codes.contains(&ENGLISH) { ENGLISH } else { codes[0] };
        let s = self.control(0x80, 6, (DESC_STRING << 8) | u16::from(index), lang, 255).ok()?;
        // bLength, bDescriptorType, then UTF-16 little-endian.
        let n = usize::from(*s.first()?).min(s.len());
        let units = s.get(2..n)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
        let mut name: String = char::decode_utf16(units)
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect::<String>()
            .trim()
            .into();
        if name.len() > NAME_BYTES {
            let mut end = NAME_BYTES;
            while !name.is_char_boundary(end) {
                end -= 1;
            }
            name.truncate(end);
        }
        (!name.is_empty()).then_some(name)
    }
}

/// Everything the reader thread uses.
struct Reader {
    link: Link,
    decoder: Decoder,
    input: Arc<Lock<Input>>,
    /// The interrupt IN endpoint reports arrive on.
    endpoint: u8,
    /// Whether the device is in the boot protocol (to set it up again after a reconnect).
    boot: bool,
    /// Failed `interrupt_in` calls in a row.
    errors: u32,
    /// Keyboard usages with no PrettyBigRock key, already logged.
    unknown: BTreeSet<u16>,
}

impl Reader {
    /// Waits for reports for ever, turning them into input events.
    fn run(mut self) {
        loop {
            // `interrupt_in` waits for the next report however long that takes, so it must
            // have no deadline. The client's other calls have a time limit
            // (`set_timeout_ms`), set again after.
            self.link.usb.set_deadline(time::FOREVER);
            let report = self.link.usb.interrupt_in(self.endpoint);
            self.link.usb.set_timeout_ms(CALL_MS);
            match report {
                Ok(data) => {
                    self.errors = 0;
                    let events = self.decoder.report(&data);
                    self.post(&events);
                }
                Err(e) if lost(&e) => self.reconnect(),
                Err(CallError::Service(UsbError::Stalled)) => {
                    // A stalled endpoint is cleared and read again.
                    if let Err(e) = self.link.usb.clear_halt(self.endpoint) {
                        if lost(&e) {
                            self.reconnect();
                        } else {
                            self.failed(&e);
                        }
                    }
                }
                Err(e) => self.failed(&e),
            }
        }
    }

    /// An `interrupt_in` or `clear_halt` failed some other way: wait and try again, and give
    /// up (so the device manager restarts the driver) after too many in a row.
    fn failed(&mut self, e: &CallError<UsbError>) {
        self.errors += 1;
        if self.errors >= MAX_ERRORS {
            granite::println!("usb-hid: the device keeps failing ({e}); ending");
            process::exit(1);
        }
        time::sleep_ms(10);
    }

    /// The interface's capability stopped working. Nothing may stay held, then the interface
    /// is asked for again (note 0029, section 6; note 0030, section 2, "Restarts").
    fn reconnect(&mut self) {
        let events = self.decoder.release_all();
        self.post(&events);
        match self.link.host.reconnect() {
            Ok(handle) => {
                self.link.usb = usb_client(Endpoint(handle));
                self.link.configure(self.boot);
                self.errors = 0;
                granite::println!("usb-hid: reconnected");
            }
            Err(e) => {
                granite::println!("usb-hid: the device has gone ({e})");
                process::exit(0);
            }
        }
    }

    /// Posts events to the input service, holding its lock for the whole batch (which is short).
    fn post(&mut self, events: &[Event]) {
        if events.is_empty() {
            return;
        }
        let mut input = self.input.lock();
        for event in events {
            match *event {
                Event::Key { usage, pressed } => match keys::from_hid(usage) {
                    Some(code) => input.key(code, pressed),
                    None => {
                        if self.unknown.insert(usage) {
                            granite::println!("usb-hid: ignoring key usage {usage:#x}");
                        }
                    }
                },
                Event::Button { number, pressed } => {
                    // `pbr.input` has codes for three buttons so far.
                    let code = match number {
                        1 => input::BUTTON_LEFT,
                        2 => input::BUTTON_RIGHT,
                        3 => input::BUTTON_MIDDLE,
                        _ => continue,
                    };
                    input.button(code, pressed);
                }
                Event::Move { x, y } => input.motion(x, y),
                Event::Wheel(n) => input.wheel(n),
                Event::HWheel(n) => input.hwheel(n),
                Event::Position { x, y } => input.position(x, y),
            }
        }
    }
}

/// What the main thread serves: `pbr.input`, over the shared [`Input`].
struct Hid {
    input: Arc<Lock<Input>>,
}

impl Service for Hid {
    fn call(&mut self, msg: Incoming, buffer: &[u8], reply: ReplyCap) {
        let mut input = self.input.lock();
        if let Some((_, reply)) = input::dispatch(&mut *input, msg, buffer, reply) {
            granite::interface::unknown(reply);
        }
    }

    fn signal(&mut self, _bits: u64) {}
}
