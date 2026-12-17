// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// A socket: one TCP connection, one UDP port, or one listening port
/// (docs/design/0038-network-stack.md, section 6). Served by the network service, made by
/// `pbr.network` (or `accept`), and a capability like any other: it can be passed to another
/// program, and it is gone when the grant it was made under is taken back.
///
/// **A TCP connection's data** moves through two byte rings (note 0008, kind 1) in the memory
/// the app gave with `connect` or `accept`: the first half holds what the app sends, the second
/// what it receives, each a 4096-byte header page and then the ring's data (note 0038, section
/// 6.1). The app writes into its send ring and rings `to_service` with the bits `rings` named;
/// it reads from its receive ring and rings again, which opens the window. The service signals
/// `to_app` (bit 1) when it has put data in, freed room, or the state changed (ask `state`).
/// The window the other end is offered is exactly the room left in the receive ring, so a slow
/// app slows the sender and nothing piles up in the service.
interface pbr.socket version 1;

/// What a socket is.
enum Kind {
    Tcp @1,
    Udp @2,
    Listener @3,
}

/// A TCP connection's state, as an app needs it.
enum State {
    /// Opening.
    Connecting @1,
    /// Open both ways.
    Open @2,
    /// The other end has finished sending (everything in the receive ring is all there is),
    /// whether or not we have.
    Finished @3,
    /// We have finished sending; the other end may still send.
    Closing @4,
    /// Gone, normally.
    Closed @5,
    /// Gone with an error (`error` in `state` says which).
    Failed @6,
}

/// An IPv4 or IPv6 address, as in `pbr.network`.
struct Address {
    v6: bool,
    bytes: array<u8, 16>,
    scope: u32,
}

/// TCP: the two doorbells. `to_service` is rung by the app, with `bits` (it is shared by an
/// app's sockets, and the bits say which to look at); `to_app` by the service, with bit 1.
@1 fn rings() -> (to_service: handle<notification>, bits: u64, to_app: handle<notification>)
    error SocketError;

/// TCP: nothing more will be sent; a FIN follows what is in the send ring.
@2 fn shutdown() -> () error SocketError;

/// The socket's kind and state, both its ends, and, for a failed connection, why.
@3 fn state() -> (kind: Kind, state: State, local: Address, local_port: u16, remote: Address,
    remote_port: u16, error: SocketError) error SocketError;

/// UDP: sends `data` to `address`, `port`.
@4 fn send_to(address: Address, port: u16, data: bytes<65507>) -> () error SocketError;

/// UDP: the next datagram, waiting at most `timeout_ms`.
@5 fn receive(timeout_ms: u32) -> (address: Address, port: u16, data: bytes<65507>)
    error SocketError;

/// A listener: the next connection, waiting at most `timeout_ms`, with `rings` for its data as
/// for `pbr.network.connect`.
@6 fn accept(rings: handle<memory>, timeout_ms: u32)
    -> (socket: handle<pbr.socket>, remote: Address, remote_port: u16) error SocketError;

flexible enum SocketError {
    /// Nothing wrong (used in `state` when the connection hasn't failed).
    None @1,
    /// The call isn't for this kind of socket.
    WrongKind @2,
    /// The network service restarted, or the grant was taken back.
    Gone @3,
    /// The other end reset the connection.
    Reset @4,
    /// No answer, or nothing arrived, in time.
    TimedOut @5,
    /// Larger than allowed.
    TooBig @6,
    /// No way there.
    Unreachable @7,
    /// An argument is out of range, or the rings' memory is the wrong size or isn't set up.
    BadArgument @8,
    /// The grant doesn't allow it (a local-only grant sending to the internet).
    NotAllowed @9,
    /// The other end refused the connection.
    Refused @10,
    /// A limit was reached.
    TooMany @11,
}
