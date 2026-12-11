// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// A network card (docs/design/0037-network-devices.md). Served by network drivers; its only
/// client is the network service (note 0038), or the self-test before that exists.
///
/// Frames move through the **packet area**, a memory object both sides map (section 1): a
/// header saying how it is laid out, four rings made with `granite::ring`, then the slots that
/// hold frames. Its size, and so how many slots it has, is the driver's choice. `lib/netdev` is
/// both sides of it; nothing else should touch the area directly.
interface pbr.net version 1;

/// Doorbell bits the service sets on `to_driver`.
const RING_SEND: u32 = 1;
const RING_EMPTY: u32 = 2;
/// Doorbell bits the driver sets on `to_service`.
const RING_SENT: u32 = 1;
const RING_RECEIVED: u32 = 2;
/// The link went up or down, or changed speed: ask `link`.
const RING_LINK: u32 = 4;

/// What the card can do for the stack (`NetInfo.help`, `set_help`).
const HELP_IPV4_CHECKED: u32 = 1;
const HELP_TCP_UDP_CHECKED: u32 = 2;
const HELP_FILL_CHECKSUMS: u32 = 4;

struct NetInfo {
    /// The card's hardware (MAC) address.
    address: array<u8, 6>,
    /// The largest frame it sends and receives, without the 4-byte checksum Ethernet adds.
    max_frame: u32,
    /// What it can do for the stack (section 4): `HELP_*`.
    help: u32,
}

/// The card's address, largest frame and help, and its name for people.
@1 fn info() -> (info: NetInfo, model: string<64>) error NetError;

/// The packet area (section 1), the doorbell the driver rings, and the one the service rings.
/// The driver sets up fresh rings, and the caller owns every slot. Opening again takes the card
/// over: the earlier caller's area and doorbells are taken back, so a service that crashed and
/// was started again is never locked out.
@2 fn open() -> (area: handle<memory>, to_service: handle<notification>,
    to_driver: handle<notification>) error NetError;

/// Whether the cable is connected and working, and at what speed.
@3 fn link() -> (up: bool, megabits: u32, full_duplex: bool) error NetError;

/// Which multicast addresses to receive, beyond the card's own address and broadcast (IPv6
/// needs some: note 0038). More than the card can filter, or `all`, receives every multicast
/// frame.
@4 fn set_multicast(addresses: list<array<u8, 6>, 32>, all: bool) -> () error NetError;

/// Turns the card's help (section 4) on or off; off when opened. `BadArgument` for help the card
/// doesn't offer.
@5 fn set_help(help: u32) -> () error NetError;

/// Counters since the driver started, for `pbr.sysinfo` and for finding faults: frames sent and
/// received, frames dropped (the card had nowhere to put them), and errors (frames the card or
/// the driver refused).
@6 fn counters() -> (sent: u64, received: u64, dropped: u64, errors: u64) error NetError;

flexible enum NetError {
    /// The card failed or answered nonsense.
    DeviceError @2,
    BadArgument @3,
    /// The card has been taken away (a USB adapter, later).
    Gone @4,
}
