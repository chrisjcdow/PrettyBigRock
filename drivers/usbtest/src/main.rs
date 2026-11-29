// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The test USB class driver (docs/design/0029-usb.md, section 10), started only in self-test
//! runs, for a boot-protocol mouse's interface (QEMU's `usb-mouse`). It serves
//! `pbr.test.usb` to the program self-test, whose `check` runs `pbr.usb`'s calls on the
//! interface: what a class driver may ask, what it may not (each refused), and a report from
//! the device.
//!
//! Like every class driver it holds one capability, to its interface on the host driver, and
//! nothing else. When the host driver is restarted, that capability stops working: the driver
//! asks the device manager for its interface again (`reconnect`), and carries on.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use granite::endpoint::{Endpoint, ReplyCap};
use granite::interface::CallError;
use granite::message::Incoming;
use granite::sys::rights;
use granite::time;
use pbr_driver::{CLIENT_BADGE, Device, Service, serve};
use pbr_interfaces::pbr_driver_host as host;
use pbr_interfaces::pbr_test_usb::{self as test, TestUsbError};
use pbr_interfaces::pbr_usb::{self as usb, Setup, UsbError};

granite::main!(main);

/// The interrupt endpoint a boot mouse reports on.
const REPORTS: u8 = 0x81;
/// How long a call to the host driver may take (a `reconnect` waits for a restart).
const CALL_MS: u64 = 15_000;

fn main(mut start: granite::Start) -> i32 {
    let mut dev = match Device::from_start(&mut start) {
        Ok(d) => d,
        Err(e) => {
            granite::println!("usbtest: {e}");
            return 1;
        }
    };
    let (Some(iface), Some(host_ep)) = (dev.usb.take(), dev.host.take()) else {
        granite::println!("usbtest: started without an interface");
        return 1;
    };
    let number = dev.record.revision;
    let service = match Endpoint::create() {
        Ok(e) => e,
        Err(e) => {
            granite::println!("usbtest: can't make an endpoint: {e}");
            return 1;
        }
    };
    // One client to the device manager, for `ready` now and `reconnect` later. (Its capability
    // can only be sent to, not copied.)
    let mut parent = host::Client::new(host_ep);
    parent.set_timeout_ms(CALL_MS);
    let ready = service
        .mint(CLIENT_BADGE, rights::SEND | rights::TRANSFER | rights::DUPLICATE)
        .map_err(|e| format!("{e}"))
        .and_then(|own| parent.ready(own.0).map_err(|e| format!("{e}")));
    if let Err(e) = ready {
        granite::println!("usbtest: the device manager didn't take the endpoint: {e}");
        return 1;
    }
    let mut t = Tester { usb: client(iface), host: parent, number };
    serve(&service, test::REQUEST_BUFFER, &mut t)
}

fn client(ep: Endpoint) -> usb::Client {
    let mut c = usb::Client::new(ep);
    c.set_timeout_ms(CALL_MS);
    c
}

struct Tester {
    usb: usb::Client,
    host: host::Client,
    /// The interface's number.
    number: u8,
}

/// Why a check failed: the call's own error, or something else.
enum Failure {
    /// The capability stopped working (the host driver was restarted, or the device went).
    Lost,
    Wrong(String),
}

/// The call's outcome as the check sees it: the host driver gone (or our capability cut off)
/// counts as lost.
fn lost<T>(r: &Result<T, CallError<UsbError>>) -> bool {
    matches!(
        r,
        Err(CallError::Service(UsbError::Gone)) | Err(CallError::Call(granite::Error::PeerGone))
    )
}

impl Tester {
    /// One run of the checks. `Lost` if the interface's capability stopped working.
    fn checks(&self) -> Result<String, Failure> {
        macro_rules! call {
            ($e:expr, $what:expr) => {{
                let r = $e;
                if lost(&r) {
                    return Err(Failure::Lost);
                }
                r.map_err(|e| Failure::Wrong(format!("{}: {e}", $what)))?
            }};
        }
        macro_rules! refused {
            ($e:expr, $want:expr, $what:expr) => {{
                let r = $e;
                if lost(&r) {
                    return Err(Failure::Lost);
                }
                match r {
                    Err(CallError::Service(e)) if e == $want => {}
                    other => {
                        return Err(Failure::Wrong(format!(
                            "{}: {:?}, not {:?}",
                            $what,
                            other.err(),
                            $want
                        )));
                    }
                }
            }};
        }
        let d = call!(self.usb.describe(), "describe");
        // The device descriptor (18 bytes, kind 1) and the interface's (kind 4, this number).
        if d.device.len() != 18 || d.device[1] != 1 || d.interface.len() < 9 || d.interface[1] != 4
        {
            return Err(Failure::Wrong(format!("describe: {:?} {:?}", d.device, d.interface)));
        }
        if d.interface[2] != self.number || d.speed != usb::Speed::High {
            return Err(Failure::Wrong(format!(
                "describe: interface {}, {:?}",
                d.interface[2], d.speed
            )));
        }
        let n = u16::from(self.number);
        let setup = |request_type, request, value, index, length| Setup {
            request_type,
            request,
            value,
            index,
            length,
        };
        // Reading the device descriptor through the device: allowed.
        let got =
            call!(self.usb.control(&setup(0x80, 6, 0x0100, 0, 18), &[], 1000), "GET_DESCRIPTOR");
        if got != d.device {
            return Err(Failure::Wrong(format!("GET_DESCRIPTOR: {got:?}, not {:?}", d.device)));
        }
        // The interface's report descriptor: a standard request to the interface.
        let report = call!(
            self.usb.control(&setup(0x81, 6, 0x2200, n, 256), &[], 1000),
            "the report descriptor"
        );
        if report.is_empty() {
            return Err(Failure::Wrong(String::from("an empty report descriptor")));
        }
        // SET_IDLE (a class request to the interface): reports at least every 4 ms x 4.
        call!(self.usb.control(&setup(0x21, 0x0A, 0x0400, n, 0), &[], 1000), "SET_IDLE");
        let r = call!(self.usb.interrupt_in(REPORTS), "a report");
        if r.is_empty() {
            return Err(Failure::Wrong(String::from("an empty report")));
        }
        // QEMU's HID devices answer `CLEAR_FEATURE(ENDPOINT_HALT)` with a stall (their USB code
        // doesn't do it for them); what matters here is that the request reached the device
        // rather than being refused as not this interface's.
        let cleared = self.usb.clear_halt(REPORTS);
        if lost(&cleared) {
            return Err(Failure::Lost);
        }
        match cleared {
            Ok(()) | Err(CallError::Service(UsbError::Stalled)) => {}
            Err(e) => return Err(Failure::Wrong(format!("clear_halt: {e}"))),
        }
        call!(self.usb.interrupt_in(REPORTS), "a report after clear_halt");
        // And what a class driver may not do.
        refused!(
            self.usb.control(&setup(0, 9, 1, 0, 0), &[], 1000),
            UsbError::NotAllowed,
            "SET_CONFIGURATION"
        );
        refused!(
            self.usb.control(&setup(0, 5, 9, 0, 0), &[], 1000),
            UsbError::NotAllowed,
            "SET_ADDRESS"
        );
        refused!(
            self.usb.control(&setup(0x01, 11, 1, n, 0), &[], 1000),
            UsbError::NotAllowed,
            "SET_INTERFACE"
        );
        refused!(
            self.usb.control(&setup(0xA0, 1, 0, 0, 8), &[], 1000),
            UsbError::NotAllowed,
            "a class request to the device"
        );
        refused!(
            self.usb.control(&setup(0xA1, 1, 0, n + 1, 8), &[], 1000),
            UsbError::NotAllowed,
            "another interface"
        );
        refused!(
            self.usb.control(&setup(0xA3, 0, 0, 1, 4), &[], 1000),
            UsbError::NotAllowed,
            "a hub's port"
        );
        refused!(
            self.usb.control(&setup(0x02, 1, 0, 0x81, 0), &[], 1000),
            UsbError::NotAllowed,
            "CLEAR_FEATURE"
        );
        refused!(
            self.usb.control(&setup(0x81, 6, 0x2200, n, 4097), &[], 1000),
            UsbError::BadArgument,
            "4097 bytes"
        );
        refused!(self.usb.interrupt_in(0x82), UsbError::BadArgument, "another endpoint");
        refused!(
            self.usb.bulk_in(REPORTS, 64, 1000),
            UsbError::BadArgument,
            "bulk on an interrupt endpoint"
        );
        refused!(
            self.usb.bulk_out(0x01, &[1, 2, 3], 1000),
            UsbError::BadArgument,
            "an endpoint it hasn't"
        );
        Ok(format!("a {}-byte report descriptor, 2 reports, 11 refusals", report.len()))
    }
}

impl Service for Tester {
    fn call(&mut self, msg: Incoming, buffer: &[u8], reply: ReplyCap) {
        if let Some((_, reply)) = test::dispatch(self, msg, buffer, reply) {
            granite::interface::unknown(reply);
        }
    }
    fn signal(&mut self, _bits: u64) {}
}

impl test::Server for Tester {
    fn check(&mut self, reply: test::check::Reply) {
        let mut reconnected = false;
        let outcome = loop {
            match self.checks() {
                Ok(report) => break Ok(report),
                Err(Failure::Wrong(why)) => break Err(why),
                Err(Failure::Lost) if !reconnected => {
                    // The capability stopped working: ask for the interface again.
                    let t0 = time::now();
                    match self.host.reconnect() {
                        Ok(h) => {
                            granite::println!(
                                "usbtest: reconnected after {} ms.",
                                (time::now() - t0) / 1_000_000
                            );
                            self.usb = client(Endpoint(h));
                            reconnected = true;
                        }
                        Err(e) => {
                            granite::println!("usbtest: the interface has gone ({e}); ending.");
                            let _ = reply.err(TestUsbError::Gone);
                            granite::process::exit(0);
                        }
                    }
                }
                Err(Failure::Lost) => break Err(String::from("lost again after reconnecting")),
            }
        };
        let _ = match outcome {
            Ok(report) => reply.ok(&report, reconnected),
            Err(why) => {
                granite::println!("usbtest: {why}");
                reply.err(TestUsbError::Failed)
            }
        };
    }
}
