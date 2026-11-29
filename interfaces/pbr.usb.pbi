// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// One interface of a USB device, as its class driver sees it (docs/design/0029-usb.md,
/// section 5). Served by the USB host driver, one badge per interface; the class driver's
/// capability reaches its own interface and nothing else.
interface pbr.usb version 1;

/// How fast the device talks.
flexible enum Speed {
    Low @1,
    Full @2,
    High @3,
}

/// A control request's setup packet, as the USB specification lays it out.
struct Setup {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
}

/// The device's speed, its device descriptor, and this interface's descriptors: from its
/// interface descriptor up to the next interface's, so including its endpoints and any
/// class-specific descriptors (a keyboard's HID descriptor).
@1 fn describe() -> (speed: Speed, device: bytes<18>, interface: bytes<4096>) error UsbError;

/// A control transfer on endpoint 0. `data` is sent if the request is host-to-device; the
/// answer holds what the device sent otherwise. At most `setup.length`, at most 4096 bytes.
@2 fn control(setup: Setup, data: bytes<4096>, timeout_ms: u32) -> (data: bytes<4096>)
    error UsbError;

/// Sends `data` on a bulk OUT endpoint of this interface.
@3 fn bulk_out(endpoint: u8, data: bytes<65536>, timeout_ms: u32) -> (sent: u32) error UsbError;

/// Receives up to `max` bytes (at most 65536) from a bulk IN endpoint of this interface.
@4 fn bulk_in(endpoint: u8, max: u32, timeout_ms: u32) -> (data: bytes<65536>) error UsbError;

/// Waits for the next report from an interrupt IN endpoint of this interface: answers when the
/// device sends one, however long that takes.
@5 fn interrupt_in(endpoint: u8) -> (data: bytes<1024>) error UsbError;

/// Sends a report on an interrupt OUT endpoint (a keyboard's lights, on some keyboards).
@6 fn interrupt_out(endpoint: u8, data: bytes<1024>, timeout_ms: u32) -> () error UsbError;

/// Clears a halted endpoint of this interface (`CLEAR_FEATURE(ENDPOINT_HALT)`), resetting the
/// host's side of it too.
@7 fn clear_halt(endpoint: u8) -> () error UsbError;

/// What can go wrong.
flexible enum UsbError {
    /// The device was unplugged, or this capability was cut off.
    Gone @1,
    /// The device refused (a STALL); for bulk and interrupt endpoints, `clear_halt` before
    /// trying again.
    Stalled @2,
    /// No answer within the time limit.
    TimedOut @3,
    /// The device answered badly (a bus error, babble, too much data).
    DeviceError @4,
    /// Not this interface's to ask (docs/design/0029-usb.md, section 5's rules).
    NotAllowed @5,
    /// A bad endpoint, length or request.
    BadArgument @6,
    /// A transfer on that endpoint is already under way.
    Busy @7,
}
