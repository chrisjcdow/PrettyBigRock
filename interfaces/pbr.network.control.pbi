// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// Making grants of the network (docs/design/0038-network-stack.md, section 5, and Changes, 17
/// December). Served by the network service, on its own endpoint under a badge only the
/// supervisor hands out: to the users service, which passes it to each session's sandbox
/// manager, and to the self-test. The operation numbers are far from `pbr.network`'s.
///
/// Only the service that receives on an endpoint can mint the *watched* badges (note 0013) that
/// let it hear when a grant has gone, so the sandbox manager asks here rather than badging a
/// capability itself. It keeps what it is given and hands the app a copy; revoking the kept one
/// takes the grant back, and with it every socket made under it.
interface pbr.network.control version 1;

/// What a grant allows, as in `pbr.network`.
enum Level {
    Local @1,
    Internet @2,
}

/// A new `pbr.network` capability for one app: `level`, and the TCP and UDP ports it may listen
/// on (no more than 16; port 0 isn't one). The capability can be copied and revoked by whoever
/// holds it. `grant` is the grant's number, for `sockets`.
@100 fn grant(level: Level, ports: list<u16, 16>) -> (network: handle<pbr.network>, grant: u64)
    error ControlError;

/// How many grants there are, and how many sockets are open under them (for tests and the
/// permissions viewer).
@101 fn counts() -> (grants: u32, sockets: u32) error ControlError;

/// An IPv4 or IPv6 address, as in `pbr.network` (copied until interfaces can import each other,
/// note 0008).
struct Address {
    v6: bool,
    bytes: array<u8, 16>,
    scope: u32,
}

/// A network card the service is using.
struct Card {
    /// What the driver calls it ("Intel 82540EM").
    model: string<64>,
    /// Its hardware (MAC) address.
    mac: array<u8, 6>,
    /// Whether it has a link (a cable plugged in, and something at the other end).
    up: bool,
    /// The link's speed in megabits a second, if the card says (0 if it doesn't).
    megabits: u32,
}

/// One of the machine's addresses.
struct CardAddress {
    /// The card it is on: an index into `status`'s `cards`.
    card: u8,
    address: Address,
    /// How many leading bits are the network's.
    prefix_len: u8,
    /// IPv6 only: still being checked for duplicates (duplicate address detection), so not
    /// yet used.
    tentative: bool,
    /// IPv6 only: still ours, but no longer used for new connections.
    deprecated: bool,
    /// IPv6 only: a temporary address (RFC 8981), used for connections out so that a machine
    /// can't be followed from network to network.
    temporary: bool,
}

/// One way out: packets for `destination/prefix_len` leave through `card`, straight to their
/// address (`direct`), or to `router`.
struct Route {
    card: u8,
    destination: Address,
    prefix_len: u8,
    direct: bool,
    /// The router, unless `direct`.
    router: Address,
}

/// What the service knows of the network, for `pbr.sysinfo` and the shell's `net` (note 0038,
/// sections 5 and 10): the cards, their addresses and routes (loopback's left out), and the DNS
/// servers it asks, in the order it asks them.
@102 fn status() -> (cards: list<Card, 16>, addresses: list<CardAddress, 64>,
    routes: list<Route, 64>, dns: list<Address, 16>) error ControlError;

/// How many sockets are open under grant `grant` (for the permissions viewer). `NoSuchGrant`
/// once it has been taken back.
@103 fn sockets(grant: u64) -> (sockets: u32) error ControlError;

/// The machine's secret for stable IPv6 addresses (RFC 7217; note 0038, section 3), kept in the
/// system volume's `System/network/secret` by the users service, which gives it here whenever
/// it finds the service. Cards whose addresses were made from another secret make them again.
@104 fn set_secret(secret: array<u8, 32>) -> () error ControlError;

flexible enum ControlError {
    /// An argument is out of range (port 0, or a port twice).
    BadArgument @1,
    /// A limit was reached: the service keeps at most 4096 grants.
    TooMany @2,
    /// There is no grant by that number (any more).
    NoSuchGrant @3,
}
