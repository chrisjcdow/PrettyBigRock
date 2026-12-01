// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The USB mass-storage driver as a program (docs/design/0030-usb-devices-and-disks.md,
//! section 3): serves `pbr.block` for a USB stick, card reader or disk, over `pbr.usb` (note
//! 0029). All the bulk-only transport and SCSI logic is in `lib.rs`, tested on the build
//! computer; this file connects it to the system.
//!
//! Like every class driver, this one holds one capability, to its interface on the USB host
//! driver, and nothing else. If the host driver restarts, that capability stops working; the
//! driver then asks the device manager for the interface again (`reconnect`) and tries the
//! request once more. If that fails the device has gone: from then on every request is
//! answered `Gone`, until the device manager stops the driver.
//!
//! One request is served at a time, on the main thread, as `virtio-blk` does.

// Rust programs without an operating system underneath are `no_std` (no standard library,
// only `core` and `alloc`) and have no ordinary `main`: `granite::main!` provides the start.
// On the build computer this file is just an empty program, so that the library's tests can
// run there.
#![cfg_attr(target_os = "prettybigrock", no_std, no_main)]

#[cfg(not(target_os = "prettybigrock"))]
fn main() {}

#[cfg(target_os = "prettybigrock")]
mod program {
    extern crate alloc;

    use alloc::string::String;
    use alloc::vec::Vec;
    use granite::endpoint::{Endpoint, ReplyCap};
    use granite::interface::CallError;
    use granite::message::Incoming;
    use granite::time;
    use pbr_driver::{CLIENT_BADGE, Device, READY_MS, Service, serve};
    use pbr_driver_usb_storage::{Disk, Error, SECTOR, StartError, Usb, UsbFail, find_endpoints};
    use pbr_interfaces::pbr_block::{self as block, BlockError, BlockInfo};
    use pbr_interfaces::pbr_driver_host as host;
    use pbr_interfaces::pbr_usb::{self as usb, Setup, UsbError};

    granite::main!(main);

    /// How long calls to the host driver other than the transfers may take.
    const CALL_MS: u64 = 5_000;
    /// How long a `reconnect` may take: the device manager gives up after 10 seconds itself.
    const RECONNECT_MS: u64 = 15_000;
    /// The time limit given to each control transfer, which the host driver enforces.
    const CONTROL_MS: u32 = 1_000;
    /// How much longer than a transfer's own time limit the call to the host driver may take,
    /// so that the host driver's answer ("timed out") arrives before the call gives up.
    const SLACK_MS: u64 = 2_000;
    /// The most a model name or serial number may be, in bytes (`pbr.block`'s limit).
    const TEXT_BYTES: usize = 64;
    /// The standard request and descriptor type for reading a string.
    const GET_DESCRIPTOR: u8 = 6;
    const DESC_STRING: u16 = 3;
    /// The language to prefer for strings: US English.
    const ENGLISH: u16 = 0x0409;

    /// Whether the call failed because the capability stopped working: the host driver was
    /// restarted or the device unplugged. (`CallError::Service` carries the service's own
    /// error, `CallError::Call` the kernel's.)
    fn fail(e: CallError<UsbError>) -> UsbFail {
        match e {
            CallError::Service(UsbError::Gone) | CallError::Call(granite::Error::PeerGone) => {
                UsbFail::Gone
            }
            CallError::Service(UsbError::Stalled) => UsbFail::Stalled,
            CallError::Service(UsbError::TimedOut) | CallError::Call(granite::Error::TimedOut) => {
                UsbFail::TimedOut
            }
            _ => UsbFail::Other,
        }
    }

    /// The `pbr.usb` capability, as the library's [`Usb`].
    struct Transport {
        client: usb::Client,
    }

    impl Transport {
        fn new(endpoint: Endpoint) -> Transport {
            let mut client = usb::Client::new(endpoint);
            client.set_timeout_ms(CALL_MS);
            Transport { client }
        }

        /// A control transfer with no data to send, for reading strings.
        fn read_control(&self, request_type: u8, value: u16, index: u16) -> Option<Vec<u8>> {
            let setup = Setup { request_type, request: GET_DESCRIPTOR, value, index, length: 255 };
            self.client.control(&setup, &[], CONTROL_MS).ok()
        }

        /// A string of the device's, if the index is not 0 and it can be read.
        fn string(&self, index: u8) -> Option<String> {
            if index == 0 {
                return None;
            }
            // String 0 lists the languages the others come in, as 16-bit codes after a 2-byte
            // header. Prefer US English, else the first.
            let langs = self.read_control(0x80, DESC_STRING << 8, 0)?;
            let codes: Vec<u16> = langs
                .get(2..)
                .unwrap_or(&[])
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let lang =
                if codes.is_empty() || codes.contains(&ENGLISH) { ENGLISH } else { codes[0] };
            let s = self.read_control(0x80, (DESC_STRING << 8) | u16::from(index), lang)?;
            // bLength, bDescriptorType, then UTF-16 little-endian.
            let n = usize::from(*s.first()?).min(s.len());
            let units = s.get(2..n)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
            let mut text: String = char::decode_utf16(units)
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect::<String>()
                .trim()
                .into();
            let mut end = TEXT_BYTES.min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            Some(text)
        }
    }

    impl Usb for Transport {
        fn control_out(
            &mut self,
            request_type: u8,
            request: u8,
            value: u16,
            index: u16,
            data: &[u8],
        ) -> Result<(), UsbFail> {
            let length = u16::try_from(data.len()).map_err(|_| UsbFail::Other)?;
            let setup = Setup { request_type, request, value, index, length };
            self.client.control(&setup, data, CONTROL_MS).map(|_| ()).map_err(fail)
        }

        fn control_in(
            &mut self,
            request_type: u8,
            request: u8,
            value: u16,
            index: u16,
            len: u16,
        ) -> Result<Vec<u8>, UsbFail> {
            let setup = Setup { request_type, request, value, index, length: len };
            self.client.control(&setup, &[], CONTROL_MS).map_err(fail)
        }

        fn bulk_out(&mut self, endpoint: u8, data: &[u8], timeout_ms: u32) -> Result<u32, UsbFail> {
            self.client.set_timeout_ms(u64::from(timeout_ms) + SLACK_MS);
            self.client.bulk_out(endpoint, data, timeout_ms).map_err(fail)
        }

        fn bulk_in(&mut self, endpoint: u8, max: u32, timeout_ms: u32) -> Result<Vec<u8>, UsbFail> {
            self.client.set_timeout_ms(u64::from(timeout_ms) + SLACK_MS);
            self.client.bulk_in(endpoint, max, timeout_ms).map_err(fail)
        }

        fn clear_halt(&mut self, endpoint: u8) -> Result<(), UsbFail> {
            self.client.set_timeout_ms(CALL_MS);
            self.client.clear_halt(endpoint).map_err(fail)
        }

        fn sleep_ms(&mut self, ms: u64) {
            time::sleep_ms(ms);
        }

        fn now_ms(&mut self) -> u64 {
            time::now() / 1_000_000
        }
    }

    fn main(mut start: granite::Start) -> i32 {
        let mut dev = match Device::from_start(&mut start) {
            Ok(d) => d,
            Err(e) => {
                granite::println!("usb-storage: {e}");
                return 1;
            }
        };
        let (Some(iface), Some(host_ep)) = (dev.usb.take(), dev.host.take()) else {
            granite::println!("usb-storage: started without an interface");
            return 1;
        };
        let mut host = host::Client::new(host_ep);
        host.set_timeout_ms(CALL_MS);
        let mut transport = Transport::new(iface);

        // What the interface and its device say about themselves.
        let described = match transport.client.describe() {
            Ok(d) => d,
            Err(e) => {
                granite::println!("usb-storage: can't describe the interface: {e}");
                return 1;
            }
        };
        let Some(endpoints) = find_endpoints(&described.interface) else {
            return decline(&host, "no bulk endpoints");
        };

        // Start the disk: this waits for the device to be ready, up to 10 seconds.
        let disk = match Disk::start(&mut transport, endpoints) {
            Ok(d) => d,
            Err(StartError::Declined(why)) => return decline(&host, &why),
            Err(StartError::Failed(e)) => {
                granite::println!("usb-storage: the device can't be started: {e:?}");
                return 1;
            }
        };
        if disk.logical_units() > 1 {
            granite::println!(
                "usb-storage: {} logical units; only the first is used",
                disk.logical_units()
            );
        }
        // The serial number string's index is byte 16 of the device descriptor.
        let serial =
            transport.string(described.device.get(16).copied().unwrap_or(0)).unwrap_or_default();
        granite::println!(
            "usb-storage: \"{}\", {} sectors, {}, {}",
            disk.model(),
            disk.sectors(),
            if disk.removable() { "removable" } else { "fixed" },
            if disk.read_only() { "read-only" } else { "read-write" },
        );

        // Tell the device manager we're serving. (Its capability can only be sent to, not
        // copied, so the same client is kept for `reconnect` later.)
        let service = match Endpoint::create() {
            Ok(e) => e,
            Err(e) => {
                granite::println!("usb-storage: can't make an endpoint: {e}");
                return 1;
            }
        };
        host.set_deadline(time::after_ms(READY_MS));
        let said = service
            .mint(
                CLIENT_BADGE,
                granite::sys::rights::SEND
                    | granite::sys::rights::TRANSFER
                    | granite::sys::rights::DUPLICATE,
            )
            .map_err(|e| alloc::format!("{e}"))
            .and_then(|own| host.ready(own.0).map_err(|e| alloc::format!("{e}")));
        if let Err(e) = said {
            granite::println!("usb-storage: the device manager didn't take the endpoint: {e}");
            return 1;
        }
        host.set_timeout_ms(RECONNECT_MS);

        let mut storage = Storage { disk, transport, host, serial, dead: false, logged: 0 };
        serve(&service, block::REQUEST_BUFFER, &mut storage)
    }

    /// Tells the device manager this interface isn't ours to drive, and ends.
    fn decline(host: &host::Client, reason: &str) -> i32 {
        granite::println!("usb-storage: declining the interface: {reason}");
        if let Err(e) = host.decline(reason) {
            granite::println!("usb-storage: decline failed: {e}");
        }
        0
    }

    /// What the service holds: the disk, its connection, and the device manager.
    struct Storage {
        disk: Disk,
        transport: Transport,
        host: host::Client,
        /// The device's serial number, or empty.
        serial: String,
        /// The device has gone: the device manager could not give the interface again. Every
        /// request is answered `Gone` until it stops the driver.
        dead: bool,
        /// How many failed requests have been logged; only the first few are, so that a
        /// broken device doesn't fill the log.
        logged: u32,
    }

    /// The most failed requests logged.
    const MAX_LOGGED: u32 = 16;

    impl Storage {
        /// Runs a request on the disk. If it finds the connection lost (the host driver
        /// restarted), asks the device manager for the interface again, and tries once more;
        /// if there is no interface to be had, the device has gone.
        fn request<T>(
            &mut self,
            mut op: impl FnMut(&mut Disk, &mut Transport) -> Result<T, Error>,
        ) -> Result<T, Error> {
            if self.dead {
                return Err(Error::Gone);
            }
            match op(&mut self.disk, &mut self.transport) {
                Err(Error::Gone) => {}
                other => return other,
            }
            match self.host.reconnect() {
                Ok(handle) => {
                    self.transport = Transport::new(Endpoint(handle));
                    self.disk.revive();
                    granite::println!("usb-storage: reconnected");
                }
                Err(e) => {
                    granite::println!("usb-storage: the device has gone ({e})");
                    self.dead = true;
                    return Err(Error::Gone);
                }
            }
            op(&mut self.disk, &mut self.transport)
        }
    }

    impl Storage {
        /// Logs a failed request, with the step that failed and how (`Disk::fault`): without
        /// a serial port, the screen's log is all a real machine shows. A request on a device
        /// that has gone isn't logged: that is expected, and already said once.
        fn log_failure<T>(&mut self, r: &Result<T, Error>, what: impl FnOnce() -> String) {
            match r {
                Err(Error::Gone) | Ok(_) => {}
                Err(e) if self.logged < MAX_LOGGED => {
                    self.logged += 1;
                    granite::println!(
                        "usb-storage: {} failed: {e:?}: {}.",
                        what(),
                        self.disk.fault()
                    );
                }
                Err(_) => {}
            }
        }
    }

    /// What `pbr.block` calls each of the library's errors.
    fn block_error(e: Error) -> BlockError {
        match e {
            Error::OutOfRange => BlockError::OutOfRange,
            Error::ReadOnly => BlockError::ReadOnly,
            Error::DeviceError => BlockError::DeviceError,
            Error::BadArgument => BlockError::BadArgument,
            Error::Gone => BlockError::Gone,
        }
    }

    /// Reports a failed answer (the caller may have gone, which is no fault of ours).
    fn answered(r: granite::Result<()>) {
        if let Err(e) = r
            && e != granite::Error::PeerGone
        {
            granite::println!("usb-storage: answer failed: {e}");
        }
    }

    impl block::Server for Storage {
        fn info(&mut self, reply: block::info::Reply) {
            if self.dead {
                answered(reply.err(BlockError::Gone));
                return;
            }
            let info = BlockInfo {
                sector_size: SECTOR,
                sector_count: self.disk.sectors(),
                read_only: self.disk.read_only(),
            };
            answered(reply.ok(&info));
        }

        fn read(&mut self, sector: u64, count: u32, reply: block::read::Reply) {
            let r = self.request(|d, t| d.read(t, sector, count));
            self.log_failure(&r, || alloc::format!("read of {count} sectors at {sector}"));
            answered(match r {
                Ok(data) => reply.ok(&data),
                Err(e) => reply.err(block_error(e)),
            });
        }

        fn write(&mut self, sector: u64, data: Vec<u8>, reply: block::write::Reply) {
            let r = self.request(|d, t| d.write(t, sector, &data));
            self.log_failure(&r, || alloc::format!("write of {} bytes at {sector}", data.len()));
            answered(match r {
                Ok(()) => reply.ok(),
                Err(e) => reply.err(block_error(e)),
            });
        }

        fn flush(&mut self, reply: block::flush::Reply) {
            let r = self.request(|d, t| d.flush(t));
            self.log_failure(&r, || String::from("flush"));
            answered(match r {
                Ok(()) => reply.ok(),
                Err(e) => reply.err(block_error(e)),
            });
        }

        fn details(&mut self, reply: block::details::Reply) {
            if self.dead {
                answered(reply.err(BlockError::Gone));
                return;
            }
            // The names are ASCII (the library makes them so), so cutting at a byte is safe.
            let model = self.disk.model();
            let model = model.get(..TEXT_BYTES).unwrap_or(&model);
            answered(reply.ok(model, &self.serial, self.disk.removable(), block::Bus::Usb));
        }
    }

    impl Service for Storage {
        fn call(&mut self, msg: Incoming, buffer: &[u8], reply: ReplyCap) {
            if let Some((_, reply)) = block::dispatch(self, msg, buffer, reply) {
                granite::interface::unknown(reply);
            }
        }

        fn signal(&mut self, _bits: u64) {}
    }
}
