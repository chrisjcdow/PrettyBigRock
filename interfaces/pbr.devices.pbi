// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// Finding devices (docs/design/0011-device-manager-and-drivers.md; version 2 from
/// docs/design/0029-usb.md, section 7, and docs/design/0030-usb-devices-and-disks.md, section
/// 4). Served by the device manager.
interface pbr.devices version 2;

/// The class of interface a device's driver offers.
flexible enum DeviceClass {
    /// `pbr.block`
    Block @1,
    /// `pbr.input`
    Input @2,
    /// `pbr.serial`
    Serial @3,
    /// `pbr.display`
    Display @4,
    /// A USB host controller: only the device manager talks to its driver.
    UsbHost @5,
    /// An unclaimed device: no driver serves it.
    None @6,
    /// A controller whose driver lists the devices behind it as its children (an AHCI
    /// controller's disks): only the device manager talks to it.
    Controller @7,
    /// A test driver, started only in self-test runs (`pbr.test.usb`).
    Test @8,
    /// A hardware random generator: its driver feeds the kernel's random pool and serves
    /// nothing (docs/design/0036-kernel-1.6-random-numbers.md).
    Random @10,
    /// `pbr.net`: a network card (docs/design/0037-network-devices.md).
    Network @9,
}

/// Where a device's driver is.
flexible enum DeviceState {
    /// Being started for the first time.
    Starting @1,
    /// Serving.
    Running @2,
    /// Crashed or stopped, and being started again.
    Restarting @3,
    /// Failed too often (or could not be started): left alone.
    Disabled @4,
    /// No driver serves it: none matched, or the driver declined it.
    Unclaimed @5,
}

/// A device.
struct DeviceInfo {
    /// The number to give to `open`. Never reused while this device manager runs.
    id: u32,
    /// Which interface its endpoint speaks (`None` for an unclaimed device).
    kind: DeviceClass,
    /// Where its driver is.
    state: DeviceState,
    /// The driver's name, for people.
    name: string<48>,
    /// How many times the driver has been restarted.
    restarts: u32,
    /// The device it was found through (a controller), or 0.
    parent: u32,
    /// Where it is, in a form that stays the same across boots as long as nothing is moved:
    /// `pci 0000:00:1f.2`, `acpi \_SB.PCI0.LPCB.UAR2`, `framebuffer 0`, and for a child its
    /// parent's path and place (`pci 0000:00:1f.2 port 2`).
    path: string<64>,
    /// What it calls itself (a disk's model), or empty.
    product: string<64>,
    /// Its serial number, or empty.
    serial: string<64>,
}

/// The devices, from `first` (0 to start); `next` is where to continue, if there are more.
@1 fn list(first: u32) -> (devices: list<DeviceInfo, 16>, next: option<u32>) error DevicesError;

/// An endpoint for the driver of the device with this id, to be used through the interface for
/// its class. `NotReady` while the driver is starting or restarting: ask again.
@2 fn open(id: u32) -> (service: handle<any>) error DevicesError;

/// Signals `bits` on `note` whenever the list changes: a device added or gone, or a driver's
/// state changed. Replaces any earlier watch from this client.
@3 fn watch(note: handle<notification>, bits: u64) -> () error DevicesError;

/// What can go wrong.
flexible enum DevicesError {
    /// There is no device with that id.
    NoSuchDevice @1,
    /// The driver is starting or restarting: ask again shortly.
    NotReady @2,
    /// The driver failed too often and was given up on.
    Disabled @3,
    /// Only the device manager talks to this device's driver.
    NotAllowed @4,
}
