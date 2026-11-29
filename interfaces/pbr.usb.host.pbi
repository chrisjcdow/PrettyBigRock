// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// What a USB host driver tells its device manager (docs/design/0029-usb.md, section 6). The
/// host driver serves it on the endpoint it gives the device manager when ready; the device
/// manager never hands that endpoint to anyone else, and calls go one way only.
interface pbr.usb.host version 1;

/// How fast a device talks (`pbr.usb`'s `Speed`, copied).
flexible enum Speed {
    Low @1,
    Full @2,
    High @3,
}

/// One interface of a device that is plugged in.
struct Interface {
    /// The host driver's number for it. Never reused while the host driver runs.
    child: u32,
    /// From the device descriptor.
    vendor: u16,
    product: u16,
    release: u16,
    /// From the interface descriptor.
    class: u8,
    subclass: u8,
    protocol: u8,
    number: u8,
    speed: Speed,
    /// Where it is plugged in: `usb 0000:00:1d.0-1.3:0`.
    path: string<48>,
    /// The device's strings, empty if it has none.
    maker: string<64>,
    name: string<64>,
    serial: string<64>,
}

/// Whether an interface came or went.
flexible enum ChangeKind {
    Added @1,
    Removed @2,
}

/// A change to the interfaces plugged in.
struct Change {
    kind: ChangeKind,
    interface: Interface,
}

/// Signals `bits` on `note` whenever there are changes to collect. Replaces any earlier watch.
@1 fn watch(note: handle<notification>, bits: u64) -> () error UsbHostError;

/// The changes since the last call, oldest first; `more` if there are others still.
@2 fn changes() -> (changes: list<Change, 8>, more: bool) error UsbHostError;

/// A new capability for a class driver to reach this interface through `pbr.usb`. Any
/// capability given out for it before is cut off, and its transfers ended.
@3 fn open(child: u32) -> (service: handle<any>) error UsbHostError;

/// What can go wrong.
flexible enum UsbHostError {
    /// No such interface (it has gone).
    NoSuchInterface @1,
}
