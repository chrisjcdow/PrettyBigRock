// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The network service's test (docs/design/0038-network-stack.md, "Testing"), run once the
//! network card's own test has finished with the card (that test opens the card itself, which
//! would take it from the service).
//!
//! The self-test holds `pbr.network.control`, as the sandbox managers will, and asks for
//! grants:
//! - **an `internet` grant** pings QEMU's router (10.0.2.2), which needs DHCP to have given the
//!   machine an address first; looks up `localhost`; and sends a UDP datagram to itself over
//!   loopback, which must come back with what was sent, from whom it was sent; and opens a TCP
//!   connection to itself over loopback (`lib/socket`), sends more than a ring holds through it,
//!   and closes it from both ends;
//! - **a `local` grant** is refused what only `internet` allows: a ping to the internet, a name
//!   that would leave the machine, and a port it wasn't given;
//! - **taking a grant back** (revoking the capability it was given as) closes its sockets: the
//!   service hears that the grant has gone, and the counts (the service's, and the grant's own)
//!   go back to where they were.
//!
//! A machine with no network card (ARM64 at EL2, on purpose: note 0043) skips the ping.

use crate::supervisor::{Kind, NETWORK_CONTROL, Supervisor};
use alloc::format;
use alloc::string::String;
use granite::endpoint::Endpoint;
use granite::interface::CallError;
use granite::sys::{Error, rights};
use granite::time;
use pbr_interfaces::pbr_network::{self as network, Address, NetworkError};
use pbr_interfaces::pbr_network_control::{self as control, Level};
use pbr_interfaces::pbr_socket::{self as socket, SocketError};
use pbr_socket::Connection;

/// How long DHCP may take to give QEMU's machine an address: its router answers at once, but
/// the client waits a random moment before asking (RFC 2131, section 4.4.1).
const ADDRESS_MS: u64 = 20_000;
/// A port the `internet` grant may use.
const PORT: u16 = 7007;

fn v4(a: [u8; 4]) -> Address {
    let mut bytes = [0u8; 16];
    bytes[..4].copy_from_slice(&a);
    Address { v6: false, bytes, scope: 0 }
}

/// How much the TCP test sends: more than a ring holds (256 KiB), so the window fills and
/// opens again.
const TOTAL: usize = 600 * 1024;

/// The test's bytes: byte `i` of the stream, which repeats only every 64 KiB or so.
fn pattern(i: usize) -> u8 {
    (i.wrapping_mul(7) ^ (i >> 13)) as u8
}

/// TCP over loopback: a listener, a connection to it, [`TOTAL`] bytes one way, checked, and an
/// answer the other; each end then sees the other finish. Answers what must stay open until the
/// grant is taken back: the listener and both ends.
fn tcp(net: &network::Client) -> Result<(socket::Client, Connection, Connection), String> {
    let listener = socket::Client::new(net.listen(PORT).map_err(|e| format!("listening: {e}"))?);
    // The stack finishes the handshake itself and keeps the connection for `accept`.
    let (mut client, remote) = Connection::connect(net, "127.0.0.1", PORT, 5_000)
        .map_err(|e| format!("connecting: {e:?}"))?;
    if remote.bytes[..4] != [127, 0, 0, 1] {
        return Err(format!("connected to {remote:?}"));
    }
    let (mut server, _, from_port) =
        Connection::accept(&listener, 5_000).map_err(|e| format!("accepting: {e:?}"))?;
    let st = client.socket().state().map_err(|e| format!("the client's state: {e}"))?;
    if st.state != socket::State::Open || st.local_port != from_port || st.remote_port != PORT {
        return Err(format!("the client says {:?} from port {}", st.state, st.local_port));
    }

    let end = time::after_ms(30_000);
    let (mut sent, mut got) = (0, 0);
    let mut buf = alloc::vec![0u8; 64 * 1024];
    while got < TOTAL {
        if sent < TOTAL {
            let chunk: alloc::vec::Vec<u8> =
                (sent..TOTAL.min(sent + 64 * 1024)).map(pattern).collect();
            sent += client.write(&chunk).map_err(|e| format!("writing: {e:?}"))?;
        }
        let n = server
            .read(&mut buf, time::after_ms(2_000))
            .map_err(|e| format!("reading after {got} of {TOTAL} bytes ({sent} written): {e:?}"))?;
        if n == 0 {
            return Err(format!("the stream ended after {got} bytes"));
        }
        if let Some(i) = (0..n).find(|i| buf[*i] != pattern(got + i)) {
            return Err(format!(
                "byte {} arrived as {}, not {}",
                got + i,
                buf[i],
                pattern(got + i)
            ));
        }
        got += n;
        if time::now() > end {
            return Err(format!("only {got} of {TOTAL} bytes arrived in 30 s"));
        }
    }
    client.shutdown().map_err(|e| format!("the client's shutdown: {e:?}"))?;
    match server.read(&mut buf, time::after_ms(5_000)) {
        Ok(0) => {}
        other => return Err(format!("after the client finished, the server read {other:?}")),
    }
    server.write_all(b"thanks", time::after_ms(5_000)).map_err(|e| format!("answering: {e:?}"))?;
    server.shutdown().map_err(|e| format!("the server's shutdown: {e:?}"))?;
    let n =
        client.read(&mut buf, time::after_ms(5_000)).map_err(|e| format!("the answer: {e:?}"))?;
    if &buf[..n] != b"thanks" {
        return Err(format!("the answer was {:?}", &buf[..n]));
    }
    match client.read(&mut buf, time::after_ms(5_000)) {
        Ok(0) => {}
        other => return Err(format!("after the server finished, the client read {other:?}")),
    }
    Ok((listener, client, server))
}

/// The kernel's error a call failed with, if it failed that way.
fn kernel_error<T, E>(r: Result<T, CallError<E>>) -> Option<Error> {
    match r {
        Err(CallError::Call(e)) => Some(e),
        _ => None,
    }
}

/// Runs the test. `card` says whether the machine has a network card.
pub fn run(sup: &Supervisor, card: bool) -> Result<String, String> {
    let mut ctl = control::Client::new(sup.client(Kind::Network, NETWORK_CONTROL, 30)?);
    ctl.set_timeout_ms(10_000);
    let before = ctl.counts().map_err(|e| format!("counts: {e}"))?;

    // Grants: the arguments are checked.
    for bad in [&[0u16][..], &[80, 80]] {
        match ctl.grant(Level::Internet, bad) {
            Err(CallError::Service(control::ControlError::BadArgument)) => {}
            other => return Err(format!("a grant with ports {bad:?} answered {other:?}")),
        }
    }
    // As a sandbox manager does: keep what the service gave, and use (give the app) a copy, so
    // that revoking the kept one takes the copy and everything made through it.
    let granted = ctl.grant(Level::Internet, &[PORT]).map_err(|e| format!("a grant: {e}"))?;
    let (kept, number) = (granted.network, granted.grant);
    let copy = kept.0.duplicate(rights::SEND).map_err(|e| format!("copying the grant: {e}"))?;
    let mut net = network::Client::new(Endpoint(copy));
    net.set_timeout_ms(30_000);
    let g = net.grant().map_err(|e| format!("asking about the grant: {e}"))?;
    if g.level != network::Level::Internet || g.ports != [PORT] {
        return Err(format!("the grant says {:?} {:?}", g.level, g.ports));
    }

    // A ping to QEMU's router, once DHCP has given us an address.
    let mut pinged = String::from("no card to ping with");
    if card {
        let end = time::after_ms(ADDRESS_MS);
        loop {
            match net.ping(&v4([10, 0, 2, 2]), 1000) {
                Ok(ns) => {
                    pinged = format!("the router answered a ping in {} µs", ns / 1000);
                    break;
                }
                Err(CallError::Service(NetworkError::NoNetwork | NetworkError::TimedOut))
                    if time::now() < end =>
                {
                    time::sleep_ms(250);
                }
                Err(e) => return Err(format!("pinging the router: {e}")),
            }
        }
    }

    // A lookup that never leaves the machine.
    let found = net.resolve("localhost").map_err(|e| format!("looking up localhost: {e}"))?;
    if !found.iter().any(|a| !a.v6 && a.bytes[..4] == [127, 0, 0, 1]) {
        return Err(format!("localhost is {found:?}"));
    }

    // UDP over loopback: a datagram to ourselves comes back as sent.
    let mut udp = socket::Client::new(net.udp(PORT).map_err(|e| format!("a UDP socket: {e}"))?);
    udp.set_timeout_ms(10_000);
    let other = socket::Client::new(net.udp(0).map_err(|e| format!("a second socket: {e}"))?);
    let st = other.state().map_err(|e| format!("its state: {e}"))?;
    if st.kind != socket::Kind::Udp || st.local_port < 49152 {
        return Err(format!("a socket on any port says {:?} port {}", st.kind, st.local_port));
    }
    let to = socket::Address { v6: false, bytes: v4([127, 0, 0, 1]).bytes, scope: 0 };
    other.send_to(&to, PORT, b"a datagram").map_err(|e| format!("sending: {e}"))?;
    let got = udp.receive(2000).map_err(|e| format!("receiving: {e}"))?;
    if got.data != b"a datagram"
        || got.port != st.local_port
        || got.address.bytes[..4] != [127, 0, 0, 1]
    {
        return Err(format!("received {:?} from port {}", got.data, got.port));
    }
    match udp.receive(50) {
        Err(CallError::Service(SocketError::TimedOut)) => {}
        other => return Err(format!("an empty socket's receive answered {other:?}")),
    }
    match udp.rings() {
        Err(CallError::Service(SocketError::WrongKind)) => {}
        other => return Err(format!("rings on a UDP socket answered {other:?}")),
    }

    let tcp = tcp(&net)?;

    // A local grant is refused what only the internet allows.
    let local = network::Client::new(
        ctl.grant(Level::Local, &[]).map_err(|e| format!("a local grant: {e}"))?.network,
    );
    for (what, r) in [
        ("a ping to the internet", local.ping(&v4([192, 0, 2, 1]), 100).map(|_| ())),
        ("a name that leaves the machine", local.resolve("example.com").map(|_| ())),
        ("a UDP port it wasn't given", local.udp(PORT + 1).map(|_| ())),
        ("listening", local.listen(PORT).map(|_| ())),
    ] {
        match r {
            Err(CallError::Service(NetworkError::NotAllowed)) => {}
            other => return Err(format!("{what} under a local grant answered {other:?}")),
        }
    }
    local.resolve("localhost").map_err(|e| format!("localhost under a local grant: {e}"))?;
    let counts = ctl.counts().map_err(|e| format!("counts: {e}"))?;
    // Two grants; two UDP sockets, a listener and both ends of a connection.
    if counts.grants != before.grants + 2 || counts.sockets != before.sockets + 5 {
        return Err(format!("with two grants and five sockets, the counts say {counts:?}"));
    }

    // The permissions viewer's count, for the one grant.
    match ctl.sockets(number) {
        Ok(5) => {}
        other => return Err(format!("the internet grant's sockets: {other:?}")),
    }

    // Taking the internet grant back: its sockets go with it, in the kernel and the service.
    kept.0.revoke().map_err(|e| format!("revoking: {e}"))?;
    let gone = [("the grant", kernel_error(net.grant())), ("a socket", kernel_error(udp.state()))];
    for (what, e) in gone {
        if !matches!(e, Some(Error::Revoked | Error::BadHandle)) {
            return Err(format!("{what}, after the grant was revoked, answered {e:?}"));
        }
    }
    drop((kept, net, udp, other, local, tcp));
    // The service hears of each capability going; give it a moment.
    let end = time::after_ms(5_000);
    loop {
        let now = ctl.counts().map_err(|e| format!("counts: {e}"))?;
        if (now.grants, now.sockets) == (before.grants, before.sockets) {
            match ctl.sockets(number) {
                Err(CallError::Service(control::ControlError::NoSuchGrant)) => break,
                other => return Err(format!("a grant taken back has sockets: {other:?}")),
            }
        }
        if time::now() > end {
            return Err(format!("after taking every grant back, the counts say {now:?}"));
        }
        time::sleep_ms(20);
    }
    Ok(format!(
        "{pinged}; localhost looked up; a datagram and {} KiB each way over TCP, over loopback; \
         a local grant's refusals; a grant taken back",
        TOTAL / 1024
    ))
}
