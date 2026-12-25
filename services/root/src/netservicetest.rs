// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The network service's test (docs/design/0038-network-stack.md, "Testing"), run once the
//! network card's own test has finished with the card (that test opens the card itself, which
//! would take it from the service).
//!
//! The self-test holds `pbr.network.control`, as the sandbox managers will, and asks for
//! grants:
//! - **an `internet` grant** pings the network's router, once the network has given the machine
//!   an address and a way out; looks up `localhost`; and sends a UDP datagram to itself over
//!   loopback, which must come back with what was sent, from whom it was sent; and opens a TCP
//!   connection to itself over loopback (`lib/socket`), sends more than a ring holds through it,
//!   and closes it from both ends;
//! - **on the test network** (`tools/testnet.py`, which the boot test runner attaches on some
//!   configurations; note 0043, section 3), it also looks up names in `test.pbr` (one that
//!   doesn't exist, and one with too many addresses for a UDP answer, so asked again over TCP)
//!   and fetches a 1 MiB page over TCP from `www.test.pbr`, checking every byte, and a page over
//!   TLS 1.3 (`lib/tls`), trusting only the test network's own CA (`tests/data/tls`). Whether the
//!   machine is on the test network is what the runner checks, from the summary: this half
//!   reports what it found;
//! - **hostile mode** (`testnet.py --hostile`, note 0043, section 2): it asks the test network
//!   for each of its attacks in turn (bad checksums, fragments, a flood, forged resets into a
//!   live connection, router advertisements to ignore, forged DNS answers), checks what each
//!   let through, and afterwards that the machine still answers a ping and fetches the page,
//!   and that the network service's memory has stayed level;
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
use alloc::vec::Vec;
use granite::endpoint::Endpoint;
use granite::interface::CallError;
use granite::sys::{Error, rights};
use granite::time;
use pbr_interfaces::pbr_network::{self as network, Address, NetworkError};
use pbr_interfaces::pbr_network_control::{self as control, Level};
use pbr_interfaces::pbr_socket::{self as socket, SocketError};
use pbr_socket::Connection;

/// How long the network may take to give the machine an address and a router: DHCP's server
/// answers at once, but the client waits a random moment before asking (RFC 2131, section
/// 4.4.1), and IPv6's addresses are checked for duplicates for a second first (RFC 4862).
const ADDRESS_MS: u64 = 20_000;
/// The test network's page of known content, and its size (`tools/testnet.py`'s `/1mb`).
const PAGE: &str = "/1mb";
const PAGE_SIZE: usize = 1 << 20;
/// How long a fetch may stall before it is given up.
const FETCH_MS: u64 = 30_000;
/// The test network's port for asking for an attack (`tools/testnet.py`'s `HOSTILE_PORT`), and
/// how long an attack may take before its answer.
const HOSTILE_PORT: u16 = 7777;
const ATTACK_MS: u32 = 30_000;
/// How soon the machine must answer a ping again after an attack.
const RECOVER_MS: u64 = 15_000;
/// How much the network service's memory may have grown over all the attacks: its buffers
/// settle at their size during the first, and nothing an attacker sends may keep it growing.
const MEMORY_SLACK: u64 = 512 * 1024;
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

fn to_net(a: &control::Address) -> Address {
    Address { v6: a.v6, bytes: a.bytes, scope: a.scope }
}

/// An address as text, for the summary.
fn text(a: &Address) -> String {
    if a.v6 {
        format!("{}", core::net::Ipv6Addr::from(a.bytes))
    } else {
        let b = a.bytes;
        format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
    }
}

/// The router to ping, once the network has given the machine one, within [`ADDRESS_MS`]: an
/// IPv4 default route's, or else an IPv6 one's. QEMU's own router (slirp, with `restrict=on`)
/// leaves the router out of its DHCP answer, though it answers at 10.0.2.2, so a machine with
/// an address in its 10.0.2.0/24 pings that.
fn router(ctl: &control::Client) -> Result<Address, String> {
    let end = time::after_ms(ADDRESS_MS);
    loop {
        let st = ctl.status().map_err(|e| format!("the network's status: {e}"))?;
        let default = |v6: bool| {
            st.routes.iter().find(|r| r.prefix_len == 0 && !r.direct && r.router.v6 == v6)
        };
        if let Some(r) = default(false) {
            return Ok(to_net(&r.router));
        }
        if st.addresses.iter().any(|a| !a.address.v6 && a.address.bytes[..3] == [10, 0, 2]) {
            return Ok(v4([10, 0, 2, 2]));
        }
        if let Some(r) = default(true) {
            return Ok(to_net(&r.router));
        }
        if time::now() > end {
            return Err(format!("no router after {ADDRESS_MS} ms: the routes are {:?}", st.routes));
        }
        time::sleep_ms(250);
    }
}

/// The test network's certificate authority, which only this test trusts.
static TEST_CA: &[u8] = include_bytes!("../../../tests/data/tls/test-ca.der");

/// What the self-test starts the network service with: the test network's two NTS servers
/// (note 0039, section 7) in place of the internet's, and its certificate authority to trust for
/// them. On a network without them, they are names that don't exist.
pub fn nts_args() -> String {
    let ca: String = TEST_CA.iter().map(|b| format!("{b:02x}")).collect();
    format!("nts=www.test.pbr,test.pbr nts-ca={ca}")
}

/// `/hello.txt` from www.test.pbr over TLS 1.3 (`lib/tls`), through the grant `grant`, with the
/// certificate checked against the test CA alone. Answers the suite agreed.
fn https_page(grant: &granite::handle::Handle) -> Result<&'static str, String> {
    use pbr_tls::stream::TlsStream;
    let copy = grant.duplicate(rights::SEND).map_err(|e| format!("copying the grant: {e}"))?;
    let tls_net = pbr_socket::Network::new(Some(copy), None, 30_000);
    let ca =
        pbr_x509::cert::Certificate::parse(TEST_CA).map_err(|e| format!("the test CA: {e:?}"))?;
    let config = TlsStream::config(alloc::vec![pbr_x509::path::TrustAnchor::from_certificate(&ca)]);
    let mut s = TlsStream::connect_with(&tls_net, "www.test.pbr", 443, 20_000, config)
        .map_err(|e| format!("connecting with TLS: {e:?}"))?;
    let suite = s.suite().map_or("?", pbr_tls::suite::Suite::name);
    let request = b"GET /hello.txt HTTP/1.1\r\nHost: www.test.pbr\r\nConnection: close\r\n\r\n";
    s.write_all(request, time::after_ms(FETCH_MS)).map_err(|e| format!("the request: {e:?}"))?;
    let mut all = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n =
            s.read(&mut buf, time::after_ms(FETCH_MS)).map_err(|e| format!("reading: {e:?}"))?;
        if n == 0 {
            break;
        }
        all.extend_from_slice(&buf[..n]);
        if all.len() > 64 * 1024 {
            return Err(String::from("the answer is far longer than it should be"));
        }
    }
    if !all.starts_with(b"HTTP/1.1 200 OK\r\n")
        || !all.ends_with(b"\r\n\r\nHello from the test network.\n")
    {
        return Err(format!("over TLS the answer was {:?}", String::from_utf8_lossy(&all)));
    }
    Ok(suite)
}

/// What the test network (`tools/testnet.py`) answers, if the machine is on it: `None` if
/// `www.test.pbr` can't be looked up (another network). Otherwise its lookups, its 1 MiB page
/// fetched over TCP and checked byte by byte, and a page over TLS 1.3 through `grant`.
fn test_network(
    net: &network::Client,
    grant: &granite::handle::Handle,
) -> Result<Option<String>, String> {
    let Ok(www) = net.resolve("www.test.pbr") else { return Ok(None) };
    let names: Vec<String> = www.iter().map(text).collect();
    // The router's own addresses: both on a network with both families, one apiece otherwise
    // (in either order: RFC 6724 puts a unique local IPv6 address after IPv4 until this machine
    // has an IPv6 address it can use beyond the link).
    let expected = ["fd77::1", "192.168.77.1"];
    if names.is_empty() || names.iter().any(|n| !expected.contains(&n.as_str())) {
        return Err(format!("www.test.pbr is {names:?}"));
    }
    match net.resolve("nothing.test.pbr") {
        Err(CallError::Service(NetworkError::NameNotFound)) => {}
        other => return Err(format!("nothing.test.pbr answered {other:?}")),
    }
    // Forty addresses: more than a UDP answer holds (512 bytes), so asked again over TCP; the
    // answer holds as many as `resolve` gives (16).
    let many = net.resolve("many.test.pbr").map_err(|e| format!("many.test.pbr: {e}"))?;
    if many.len() < 16 {
        return Err(format!("many.test.pbr gave {} addresses", many.len()));
    }
    let (took, over) = fetch_page(net)?;
    let suite = https_page(grant)?;
    Ok(Some(format!(
        "on the test network: www.test.pbr is {}; a name that doesn't exist; many.test.pbr \
         over TCP; its 1 MiB page fetched over {} and checked, in {} ms; a page over TLS 1.3 \
         ({suite}), its certificate checked",
        names.join(" and "),
        if over.v6 { "IPv6" } else { "IPv4" },
        took / 1_000_000,
    )))
}

/// Fetches [`PAGE`] from `www.test.pbr` and checks it: an HTTP/1.1 200 answer, then lines of
/// 16 bytes, each its own offset in hexadecimal (`tools/testnet.py`'s `big_page`). Answers how
/// long it took (nanoseconds) and the address it came from.
fn fetch_page(net: &network::Client) -> Result<(u64, Address), String> {
    let started = time::now();
    let (mut c, remote) = Connection::connect(net, "www.test.pbr", 80, 10_000)
        .map_err(|e| format!("connecting to www.test.pbr: {e:?}"))?;
    let request = format!("GET {PAGE} HTTP/1.0\r\nHost: www.test.pbr\r\n\r\n");
    c.write_all(request.as_bytes(), time::after_ms(FETCH_MS))
        .map_err(|e| format!("sending the request: {e:?}"))?;
    let mut all: Vec<u8> = Vec::with_capacity(PAGE_SIZE + 1024);
    let mut buf = alloc::vec![0u8; 64 * 1024];
    loop {
        let n = c
            .read(&mut buf, time::after_ms(FETCH_MS))
            .map_err(|e| format!("reading the page after {} bytes: {e:?}", all.len()))?;
        if n == 0 {
            break;
        }
        all.extend_from_slice(&buf[..n]);
        if all.len() > PAGE_SIZE + 4096 {
            return Err(String::from("the page is longer than it should be"));
        }
    }
    let took = time::now() - started;
    let end = all.windows(4).position(|w| w == b"\r\n\r\n").ok_or("no end to the head")?;
    if !all.starts_with(b"HTTP/1.1 200 OK\r\n") {
        let line = all.split(|b| *b == b'\r').next().unwrap_or(&[]);
        return Err(format!("the answer was {:?}", String::from_utf8_lossy(line)));
    }
    let body = &all[end + 4..];
    if body.len() != PAGE_SIZE {
        return Err(format!("the page was {} bytes, not {PAGE_SIZE}", body.len()));
    }
    for (i, line) in body.chunks(16).enumerate() {
        let want = format!("{:015x}\n", i * 16);
        if line != want.as_bytes() {
            return Err(format!(
                "the page is wrong at byte {}: {:?}",
                i * 16,
                String::from_utf8_lossy(line)
            ));
        }
    }
    Ok((took, remote))
}

/// Asks the test network for attack `name` with `arg`, through `udp` (whose port it is told to
/// send to), and answers what arrived before its answer "done NAME": the datagrams the attack
/// meant to be delivered, or not.
fn attack(
    udp: &socket::Client,
    port: u16,
    router: &Address,
    name: &str,
    arg: &str,
) -> Result<Vec<Vec<u8>>, String> {
    let to = socket::Address { v6: router.v6, bytes: router.bytes, scope: router.scope };
    let ask = format!("attack {name} {port} {arg}");
    udp.send_to(&to, HOSTILE_PORT, ask.trim_end().as_bytes())
        .map_err(|e| format!("asking for {name}: {e}"))?;
    let done = format!("done {name}");
    let mut got = Vec::new();
    loop {
        match udp.receive(ATTACK_MS) {
            Ok(d) if d.port == HOSTILE_PORT && d.data == done.as_bytes() => return Ok(got),
            Ok(d) if d.port == HOSTILE_PORT => {
                return Err(format!(
                    "the test network answered {name} with {:?}",
                    String::from_utf8_lossy(&d.data)
                ));
            }
            Ok(d) => got.push(d.data),
            Err(e) => return Err(format!("waiting for {name}: {e}")),
        }
    }
}

/// Fails if an attack let anything through.
fn nothing(name: &str, got: &[Vec<u8>]) -> Result<(), String> {
    if got.is_empty() {
        return Ok(());
    }
    let starts: Vec<String> =
        got.iter().map(|g| String::from_utf8_lossy(&g[..g.len().min(24)]).into_owned()).collect();
    Err(format!("{name} let through {starts:?}"))
}

/// Hostile mode against one of the router's addresses (so over one family): each attack, then a
/// ping and the page. Answers the network service's memory after the first attack, at the end,
/// and the most seen, or `None` if the test network isn't in hostile mode.
fn hostile(
    sup: &Supervisor,
    net: &network::Client,
    ctl: &control::Client,
    router: &Address,
) -> Result<Option<(u64, u64, u64)>, String> {
    let mut udp = socket::Client::new(net.udp(0).map_err(|e| format!("a UDP socket: {e}"))?);
    udp.set_timeout_ms(u64::from(ATTACK_MS) + 5_000);
    let port = udp.state().map_err(|e| format!("its state: {e}"))?.local_port;
    // Asked without waiting long: a test network that isn't hostile says nothing (its port is
    // closed, and an ICMP error is no answer to a socket).
    let to = socket::Address { v6: router.v6, bytes: router.bytes, scope: router.scope };
    udp.send_to(&to, HOSTILE_PORT, format!("attack hello {port}").as_bytes())
        .map_err(|e| format!("asking for hello: {e}"))?;
    match udp.receive(3_000) {
        Ok(d) if d.data == b"done hello" => {}
        Err(CallError::Service(SocketError::TimedOut)) => return Ok(None),
        other => return Err(format!("hello answered {other:?}")),
    }
    let memory = || sup.process(Kind::Network).and_then(|p| p.info().ok()).map_or(0, |i| i.used);
    let after_each = |what: &str| -> Result<(), String> {
        // Answered within [`RECOVER_MS`]: after a flood the machine is still working through
        // frames queued in the card and the service when the attack is over.
        let end = time::after_ms(RECOVER_MS);
        loop {
            match net.ping(router, 2_000) {
                Ok(_) => break,
                Err(CallError::Service(NetworkError::TimedOut)) if time::now() < end => {}
                Err(e) => return Err(format!("a ping after {what}: {e}")),
            }
        }
        fetch_page(net).map_err(|e| format!("the page after {what}: {e}"))?;
        Ok(())
    };

    // The service's buffers grow to their working size with use; measured after the first
    // page and the first attack, so that the growth that is allowed is all behind it.
    nothing("checksums", &attack(&udp, port, router, "checksums", "")?)?;
    after_each("bad checksums")?;
    let before = memory();
    let mut most = before;

    let got = attack(&udp, port, router, "fragments", "")?;
    let whole: &[u8] = b"whole, from three fragments out of order: ";
    match got.as_slice() {
        [one] if one.starts_with(whole) && one.len() == whole.len() + 2048 => {}
        _ => {
            nothing("the fragments other than the whole one", &got)?;
            return Err(String::from("the fragments that make a whole datagram didn't arrive"));
        }
    }
    after_each("fragments")?;

    nothing("flood", &attack(&udp, port, router, "flood", "")?)?;
    most = most.max(memory());
    after_each("a flood")?;

    // Forged resets into a live connection to the echo port, which must carry on.
    let (mut echo, _) = Connection::connect(net, "router.test.pbr", 7, 10_000)
        .map_err(|e| format!("connecting to the echo port: {e:?}"))?;
    let theirs = echo.socket().state().map_err(|e| format!("the echo's state: {e}"))?.local_port;
    nothing("reset", &attack(&udp, port, router, "reset", &format!("{theirs}"))?)?;
    let said = b"still connected after forged resets";
    echo.write_all(said, time::after_ms(FETCH_MS)).map_err(|e| format!("echo: {e:?}"))?;
    let mut back = Vec::new();
    let mut buf = [0u8; 64];
    while back.len() < said.len() {
        let n = echo
            .read(&mut buf, time::after_ms(FETCH_MS))
            .map_err(|e| format!("the echo after forged resets: {e:?}"))?;
        if n == 0 {
            return Err(String::from("the echo connection ended after forged resets"));
        }
        back.extend_from_slice(&buf[..n]);
    }
    if back != said {
        return Err(format!("the echo said {:?}", String::from_utf8_lossy(&back)));
    }
    drop(echo);
    after_each("forged resets")?;

    nothing("ra", &attack(&udp, port, router, "ra", "")?)?;
    // Time for the advertisements to have done harm, had they been believed (duplicate address
    // detection takes a second), then a look for their prefixes, 2001:db8:bad:N::.
    time::sleep_ms(2_000);
    let st = ctl.status().map_err(|e| format!("the status after ra: {e}"))?;
    let bad = [0x20, 0x01, 0x0d, 0xb8, 0x0b, 0xad];
    if let Some(a) = st.addresses.iter().find(|a| a.address.v6 && a.address.bytes[..6] == bad) {
        return Err(format!(
            "a forged advertisement gave the address {}",
            text(&to_net(&a.address))
        ));
    }
    after_each("router advertisements")?;

    nothing("dns", &attack(&udp, port, router, "dns", "")?)?;
    let found = net.resolve("slow.test.pbr").map_err(|e| format!("slow.test.pbr: {e}"))?;
    let names: Vec<String> = found.iter().map(text).collect();
    if names.is_empty() || names.iter().any(|n| n != "fd77::1" && n != "192.168.77.1") {
        return Err(format!("slow.test.pbr, with forged answers about, is {names:?}"));
    }
    after_each("forged DNS answers")?;

    let after = memory();
    most = most.max(after);
    if after > before + MEMORY_SLACK {
        return Err(format!(
            "the network service's memory grew from {} to {} KiB over the attacks",
            before / 1024,
            after / 1024
        ));
    }
    Ok(Some((before, after, most)))
}

/// Hostile mode over each family the network has: against the router of each default route
/// (IPv4's and IPv6's, on a network with both). Answers what it found, or `None` if the test
/// network isn't in hostile mode.
fn hostile_mode(
    sup: &Supervisor,
    net: &network::Client,
    ctl: &control::Client,
) -> Result<Option<String>, String> {
    // On a network with IPv4 (where `v4.test.pbr` exists), wait for DHCP's router: the client
    // waits a random moment of up to ten seconds before it first asks (RFC 2131, 4.4.1).
    let has_v4 = net.resolve("v4.test.pbr").is_ok();
    let default = |st: &control::status::Results, v6: bool| {
        let r = st.routes.iter().find(|r| r.prefix_len == 0 && !r.direct && r.router.v6 == v6);
        r.map(|r| to_net(&r.router))
    };
    let end = time::after_ms(ADDRESS_MS);
    let st = loop {
        let st = ctl.status().map_err(|e| format!("the network's status: {e}"))?;
        if !has_v4 || default(&st, false).is_some() {
            break st;
        }
        if time::now() > end {
            return Err(format!("no IPv4 router from DHCP after {ADDRESS_MS} ms"));
        }
        time::sleep_ms(250);
    };
    let routers: Vec<Address> = [false, true].iter().filter_map(|v6| default(&st, *v6)).collect();
    let mut first = None;
    let mut last = 0;
    let mut most = 0;
    let mut over = Vec::new();
    for r in &routers {
        let Some((b, a, m)) = hostile(sup, net, ctl, r)? else { return Ok(None) };
        first.get_or_insert(b);
        last = a;
        most = most.max(m);
        over.push(if r.v6 { "IPv6" } else { "IPv4" });
    }
    let Some(first) = first else { return Err(String::from("no router to attack through")) };
    if last > first + MEMORY_SLACK {
        return Err(format!(
            "the network service's memory grew from {} to {} KiB over the attacks",
            first / 1024,
            last / 1024
        ));
    }
    Ok(Some(format!(
        "hostile mode over {}: checksums, fragments, a flood, forged resets, router \
         advertisements and DNS answers, each followed by a ping and the page; the service's \
         memory {} KiB after the first, {} KiB at the end (at most {} KiB)",
        over.join(" and "),
        first / 1024,
        last / 1024,
        most / 1024
    )))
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

    // A ping to the network's router, once the network has given us an address and a router.
    let mut pinged = String::from("no card to ping with");
    let mut test_net = None;
    let mut attacked = None;
    if card {
        let to = router(&ctl)?;
        let end = time::after_ms(ADDRESS_MS);
        loop {
            match net.ping(&to, 1000) {
                Ok(ns) => {
                    pinged =
                        format!("the router {} answered a ping in {} µs", text(&to), ns / 1000);
                    break;
                }
                Err(CallError::Service(NetworkError::NoNetwork | NetworkError::TimedOut))
                    if time::now() < end =>
                {
                    time::sleep_ms(250);
                }
                Err(e) => return Err(format!("pinging the router {}: {e}", text(&to))),
            }
        }
        test_net = test_network(&net, &kept.0)?;
        if test_net.is_some() {
            attacked = hostile_mode(sup, &net, &ctl)?;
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
    match Connection::connect(&local, "169.254.1.1", 53, 1_000) {
        Err(pbr_socket::Error::Network(NetworkError::NotAllowed)) => {}
        Err(e) => return Err(format!("asking a DNS server under a local grant answered {e:?}")),
        Ok(_) => return Err("a local grant reached a DNS server".into()),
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

    // Taking the internet grant back: its sockets go with it, in the kernel and the service. Even
    // from an app that rings the service's doorbell without pause, which must not keep the
    // service from anything else, least of all from hearing of this.
    let rings = tcp.1.socket().rings().map_err(|e| format!("a connection's doorbells: {e}"))?;
    let ringer = granite::thread::spawn(move || {
        let end = time::after_ms(10_000);
        while time::now() < end && rings.to_service.signal(u64::MAX >> 4).is_ok() {}
    })
    .map_err(|e| format!("starting a thread: {e}"))?;
    time::sleep_ms(50);
    let asked = time::now();
    ctl.counts().map_err(|e| format!("counts, with a doorbell ringing: {e}"))?;
    let waited = (time::now() - asked) / 1_000_000;
    if waited > 2_000 {
        return Err(format!("a call waited {waited} ms for another app's doorbell"));
    }
    kept.0.revoke().map_err(|e| format!("revoking: {e}"))?;
    let gone = [("the grant", kernel_error(net.grant())), ("a socket", kernel_error(udp.state()))];
    for (what, e) in gone {
        if !matches!(e, Some(Error::Revoked | Error::BadHandle)) {
            return Err(format!("{what}, after the grant was revoked, answered {e:?}"));
        }
    }
    // With the last capability gone the service hears of it, and the doorbell stops working.
    drop(kept);
    ringer.join().map_err(|e| format!("joining the ringer: {e}"))?;
    if time::now() - asked > 9_000_000_000 {
        return Err("the doorbell still rang after the grant was revoked".into());
    }
    drop((net, udp, other, local, tcp));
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
         a local grant's refusals; a grant taken back from an app ringing \
         without pause{}{}",
        TOTAL / 1024,
        test_net.map_or(String::new(), |t| format!("; {t}")),
        attacked.map_or(String::new(), |t| format!("; {t}"))
    ))
}
