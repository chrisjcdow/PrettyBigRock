// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// The network, as an app holds it (docs/design/0038-network-stack.md, sections 5 and 6). Served
/// by the network service; each app's capability is badged with what its grant allows (`local`,
/// `internet`, and the ports it may listen on), and every call is checked against it. Taking the
/// grant back closes every socket made through it.
interface pbr.network version 1;

/// What a grant allows (note 0038, section 5).
enum Level {
    /// Addresses on this machine's own networks, link-local and local multicast addresses,
    /// loopback, and local names only.
    Local @1,
    /// Anywhere, and any name. Includes `Local`.
    Internet @2,
}

/// An IPv4 or IPv6 address. IPv4 addresses use the first 4 bytes. `scope` names the card for
/// an IPv6 link-local address (as a socket address's scope does elsewhere), 0 otherwise.
struct Address {
    v6: bool,
    bytes: array<u8, 16>,
    scope: u32,
}

/// Addresses for a name: IPv6 and IPv4, in the order to try them (RFC 6724, RFC 8305).
@1 fn resolve(name: string<253>) -> (addresses: list<Address, 16>) error NetworkError;

/// A TCP connection to `host` (a name, or an address as text) on `port`, trying its addresses as
/// Happy Eyeballs says (RFC 8305) within `timeout_ms`. `rings` is memory the app made for the
/// connection's two byte rings, `2 × (C + 4096)` bytes for a power of two `C` from 32 KiB to
/// 2 MiB, mapped by the app first and then given as its original capability, moved (note 0038,
/// section 6.1). The service sets the rings up; they are the app's to use once this answers.
@2 fn connect(host: string<253>, port: u16, timeout_ms: u32, rings: handle<memory>)
    -> (socket: handle<pbr.socket>, remote: Address) error NetworkError;

/// A UDP socket bound to `port` (0: any free port).
@3 fn udp(port: u16) -> (socket: handle<pbr.socket>) error NetworkError;

/// Accepting TCP connections on `port`; needs `listen` for it in the grant.
@4 fn listen(port: u16) -> (socket: handle<pbr.socket>) error NetworkError;

/// An echo request ("ping") to `address`; answers the round trip.
@5 fn ping(address: Address, timeout_ms: u32) -> (nanoseconds: u64) error NetworkError;

/// What this capability allows, for the app to explain itself.
@6 fn grant() -> (level: Level, ports: list<u16, 16>);

/// Errors in terms a person can be told.
flexible enum NetworkError {
    /// The grant doesn't allow it.
    NotAllowed @1,
    /// No address yet: no network.
    NoNetwork @2,
    /// No such name.
    NameNotFound @3,
    /// The other end refused.
    Refused @4,
    /// No answer in time.
    TimedOut @5,
    /// No way there.
    Unreachable @6,
    /// The other end reset the connection.
    Reset @7,
    /// The network service restarted, or the grant was taken back: the socket is lost.
    Gone @8,
    /// The port is taken.
    PortInUse @9,
    /// A limit was reached (note 0038, section 7).
    TooMany @10,
    /// An argument is out of range, or malformed.
    BadArgument @11,
}
