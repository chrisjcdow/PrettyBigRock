// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// What a driver says to its device manager (docs/design/0011-device-manager-and-drivers.md;
/// `child` and `decline` from docs/design/0030-usb-devices-and-disks.md, section 4; `reconnect`
/// from docs/design/0029-usb.md, section 6).
interface pbr.driver.host version 1;

/// The class of interface a child device's endpoint speaks: `pbr.devices`' `DeviceClass`,
/// copied, as interfaces can't import each other yet.
flexible enum ChildClass {
    Block @1,
    Input @2,
    Serial @3,
    Display @4,
}

/// The driver has set its device up and is serving: here is the endpoint clients should use.
/// Sent again after a restart, with the new endpoint.
@1 fn ready(service: handle<any>) -> () error HostError;

/// For a USB class driver whose interface's capability stopped working (its host driver was
/// restarted): answers with a new one once the interface has been found again, or `Gone` if it
/// isn't found within 10 seconds, in which case the class driver ends.
@2 fn reconnect() -> (service: handle<any>) error HostError;

/// Before `ready`: another device this driver serves itself, listed with this driver as its
/// parent, reached through `service` (an endpoint, with a badge of the driver's choosing).
/// `place` is appended to the driver's path ("port 2"). After a restart, a child with the same
/// place and serial number keeps its id. Only a `class controller` driver may list children,
/// and only of the class its manifest's `children` line names (`NotAllowed` otherwise).
@3 fn child(class: ChildClass, place: string<16>, product: string<64>, serial: string<64>,
            service: handle<any>) -> (id: u32) error HostError;

/// The device isn't one this driver can drive after all. It is listed as unclaimed, with the
/// reason in the log, and the driver isn't started for it again; the driver then ends.
@4 fn decline(reason: string<64>) -> () error HostError;

/// What can go wrong.
flexible enum HostError {
    /// The driver said it was ready, or listed a child, when it was not expected to (it was
    /// already running, or was being stopped).
    BadState @1,
    /// Too many children, or a place given twice.
    TooMany @2,
    /// What was sent isn't an endpoint, or a name is empty.
    BadArgument @3,
    /// The USB interface wasn't found again after its host driver was restarted.
    Gone @4,
    /// A child of a class the driver's manifest doesn't name (`children`), or a driver that
    /// isn't a controller.
    NotAllowed @5,
}
