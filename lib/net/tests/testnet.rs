// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The cross-check of note 0038's Testing: `lib/net` against `tools/testnet.py`, the stand-in
//! router written separately from the RFCs in Python (note 0043, section 2), over the same
//! Unix-socket link QEMU uses (each frame after its length in four bytes). The stack runs in
//! real time, as it will in the service: it gets an address by DHCP and SLAAC, pings the router
//! both ways, looks up names (one needing TCP), fetches pages over TCP checking every byte, and
//! steps to the router's NTP clock, which three addresses answer for; then does so again with
//! two servers that prove their answers (NTS, note 0039 section 7).
//!
//! It needs `python3` (every machine that builds PrettyBigRock has it) and takes about twenty
//! seconds, most of it DHCP's ARP probes and NTP's first burst.

use pbr_net::dns::{NameError, QueryId, Resolver};
use pbr_net::ntp::Ntp;
use pbr_net::nts::Nts;
use pbr_net::stack::{CardId, Event, SharedBuffers, Stack, TcpId};
use pbr_net::time::{Duration, Time};
use pbr_net::{IpAddr, Ipv4Addr, Ipv6Addr, Mac};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const ROUTER4: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 1);
const ROUTER6: Ipv6Addr = Ipv6Addr::new(0xfd77, 0, 0, 0, 0, 0, 0, 1);

/// The router process, stopped when dropped.
struct Router(Child, PathBuf);

impl Drop for Router {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_file(&self.1);
    }
}

/// The stack on its link, run in real time.
struct Machine {
    stack: Stack,
    card: CardId,
    link: UnixStream,
    inbox: Vec<u8>,
    started: Instant,
    resolver: Resolver,
    ntp: Ntp,
    nts: Nts,
    /// The NTS lookups in progress, and which server each is for.
    naming: Vec<(QueryId, usize)>,
    events: Vec<Event>,
}

impl Machine {
    fn now(&self) -> Time {
        Time(1_000_000_000 + self.started.elapsed().as_nanos() as u64)
    }

    fn wall() -> i128 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as i128
    }

    /// One turn: frames in, events handled, timers run, frames out.
    fn turn(&mut self) {
        let mut buf = [0u8; 65536];
        match self.link.read(&mut buf) {
            Ok(0) => panic!("the router went away"),
            Ok(n) => self.inbox.extend_from_slice(&buf[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => panic!("reading the link: {e}"),
        }
        while self.inbox.len() >= 4 {
            let n = u32::from_be_bytes(self.inbox[..4].try_into().unwrap()) as usize;
            if self.inbox.len() < 4 + n {
                break;
            }
            let frame: Vec<u8> = self.inbox.drain(..4 + n).skip(4).collect();
            let now = self.now();
            self.stack.receive(self.card, &frame, now);
        }
        let now = self.now();
        self.stack.poll(now);
        self.resolver.poll(&mut self.stack, now);
        self.ntp.poll(&mut self.stack, Self::wall(), now);
        self.nts.poll(&mut self.stack, now);
        while let Some((host, name)) = self.nts.take_lookup() {
            let q = self.resolver.resolve(&mut self.stack, &name, now).unwrap();
            self.naming.push((q, host));
        }
        while !self.naming.is_empty()
            && let Some((q, found)) = self.resolver.finished()
        {
            let at = self.naming.iter().position(|n| n.0 == q).expect("only NTS is looking up");
            let (_, host) = self.naming.remove(at);
            self.nts.looked_up(&mut self.stack, host, &found.unwrap_or_default(), now);
        }
        while let Some(a) = self.nts.take_agreed() {
            self.ntp.add_proved(&mut self.stack, a, now);
        }
        while let Some(e) = self.stack.event() {
            if self.resolver.handle(&mut self.stack, &e, now) {
                continue;
            }
            if self.ntp.handle(&mut self.stack, &e, Self::wall(), now)
                || self.nts.handle(&mut self.stack, &e, now)
            {
                continue;
            }
            if let Event::TcpConnected(id) = e {
                self.stack.tcp_ready(id, now);
            }
            self.events.push(e);
        }
        while let Some((_, f)) = self.stack.transmit() {
            let mut out = (f.len() as u32).to_be_bytes().to_vec();
            out.extend_from_slice(&f);
            self.link.write_all(&out).expect("writing the link");
            self.stack.recycle(f);
        }
    }

    /// Turns until `done` holds, failing after `secs` seconds.
    fn until(&mut self, what: &str, secs: u64, mut done: impl FnMut(&mut Machine) -> bool) {
        let deadline = Instant::now() + std::time::Duration::from_secs(secs);
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            self.turn();
        }
    }

    fn lookup(&mut self, name: &str) -> Result<Vec<IpAddr>, NameError> {
        let now = self.now();
        let id = self.resolver.resolve(&mut self.stack, name, now).unwrap();
        let mut result = None;
        self.until(name, 20, |m| {
            if let Some((done, r)) = m.resolver.finished() {
                assert_eq!(done, id);
                result = Some(r);
            }
            result.is_some()
        });
        result.unwrap()
    }

    /// Fetches `path` from `host` over HTTP/1.0, answering the body.
    fn fetch(&mut self, host: IpAddr, path: &str) -> Vec<u8> {
        let b = SharedBuffers::new(4096, 256 * 1024);
        b.0.borrow_mut()
            .write(format!("GET {path} HTTP/1.0\r\nHost: router.test.pbr\r\n\r\n").as_bytes());
        let now = self.now();
        let id = self.stack.tcp_connect(host, 80, None, b.boxed(), now).unwrap();
        let mut got = Vec::new();
        self.until(path, 60, |m| {
            let r = b.0.borrow_mut().read_all();
            if !r.is_empty() {
                got.extend(r);
                let now = m.now();
                m.stack.tcp_ready(id, now);
            }
            m.closed(id)
        });
        let split = got.windows(4).position(|w| w == b"\r\n\r\n").expect("a header") + 4;
        assert!(
            got.starts_with(b"HTTP/1.0 200") || got.starts_with(b"HTTP/1.1 200"),
            "{:?}",
            String::from_utf8_lossy(&got[..40.min(got.len())])
        );
        got[split..].to_vec()
    }

    /// Whether connection `id` has gone, the other end finishing it (answering our FIN).
    fn closed(&mut self, id: TcpId) -> bool {
        if self.stack.tcp_peer_finished(id)
            && self.stack.tcp_state(id) == Some(pbr_net::stack::TcpState::CloseWait)
        {
            let now = self.now();
            self.stack.tcp_shutdown(id, now);
        }
        self.events.iter().any(|e| matches!(e, Event::TcpClosed { id: i, error: None } if *i == id))
            || self.stack.tcp_state(id) == Some(pbr_net::stack::TcpState::TimeWait)
    }
}

/// TLS as the service sets it up, but trusting only the test network's CA, and with "random"
/// numbers that are only different.
fn nts_config() -> pbr_tls::client::Config {
    static CA: &[u8] = include_bytes!("../../../tests/data/tls/test-ca.der");
    let ca = pbr_x509::cert::Certificate::parse_root(CA).unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let mut rng = pbr_net::rng::Rng::new([now.subsec_nanos() as u8; 32]);
    pbr_tls::client::Config {
        verifier: Box::new(pbr_tls::client::WebPki {
            roots: vec![pbr_x509::path::TrustAnchor::from_certificate(&ca)],
            now: now.as_secs() as i64,
            built: 0,
        }),
        aes_first: true,
        alpn: Some(pbr_net::wire::nts::ALPN),
        random: Box::new(move |out| rng.fill(out)),
    }
}

/// testnet's page pattern: lines of 16 bytes, each its own offset in hexadecimal.
fn big_page(size: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(size + 16);
    for off in (0..size).step_by(16) {
        v.extend_from_slice(format!("{off:015x}\n").as_bytes());
    }
    v.truncate(size);
    v
}

#[test]
fn lib_net_against_testnet() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let sock = std::env::temp_dir().join(format!("pbr-net-testnet-{}.sock", std::process::id()));
    let child = Command::new("python3")
        .arg(root.join("tools/testnet.py"))
        .args(["--stream", sock.to_str().unwrap(), "--ntp-offset", "5", "--ra-interval", "2"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("python3 runs tools/testnet.py");
    let _router = Router(child, sock.clone());
    let link = (0..100)
        .find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            UnixStream::connect(&sock).ok()
        })
        .expect("testnet listens");
    link.set_read_timeout(Some(std::time::Duration::from_millis(5))).unwrap();

    let mut stack = Stack::new(*b"testnet cross-check seed 32 byte");
    let card = stack.add_card(Mac([0x52, 0x54, 0, 0x12, 0x34, 0x56]), 1500);
    let mut m = Machine {
        stack,
        card,
        link,
        inbox: Vec::new(),
        started: Instant::now(),
        resolver: Resolver::default(),
        ntp: Ntp::default(),
        nts: Nts::new(&["www.test.pbr", "test.pbr"], Box::new(nts_config)),
        naming: Vec::new(),
        events: Vec::new(),
    };
    let now = m.now();
    m.stack.set_link(card, true, now);

    // Addresses: DHCP's (after its probes) and SLAAC's under fd77::/64.
    m.until("a DHCP lease", 20, |m| m.stack.lease(m.card).is_some());
    let lease = m.stack.lease(card).unwrap().clone();
    assert_eq!(lease.router, Some(ROUTER4));
    assert!(lease.addr.octets()[..3] == [192, 168, 77]);
    assert_eq!(lease.domain.as_deref(), Some("test.pbr"));
    m.until("an address under fd77::/64", 20, |m| {
        m.stack.ipv6(m.card).iter().any(|a| {
            a.addr.segments()[0] == 0xfd77 && a.state == pbr_net::stack::AddressState::Preferred
        })
    });

    // Pings both ways.
    for to in [IpAddr::V4(ROUTER4), IpAddr::V6(ROUTER6)] {
        let now = m.now();
        let id = m.stack.ping(to, Duration::secs(3), now).unwrap();
        m.until("a ping's answer", 5, |m| {
            m.events.iter().any(|e| matches!(e, Event::Ping { id: i, .. } if *i == id))
        });
        assert!(
            m.events.iter().any(|e| matches!(e, Event::Ping { id: i, result: Ok(_) } if *i == id)),
            "{to}"
        );
    }

    // Names: both families, an alias, forty addresses (over TCP), none, and a refusal.
    let www = m.lookup("www.test.pbr").unwrap();
    assert!(www.contains(&IpAddr::V4(ROUTER4)) && www.contains(&IpAddr::V6(ROUTER6)), "{www:?}");
    assert_eq!(m.lookup("alias.test.pbr").unwrap().len(), 2);
    assert_eq!(m.lookup("many.test.pbr").unwrap().len(), 40);
    assert_eq!(m.lookup("nothing.test.pbr"), Err(NameError::NotFound));
    assert_eq!(m.lookup("example.com"), Err(NameError::ServerFailed));

    // Pages over TCP, every byte checked: 10 MiB over IPv4, 1 MiB over IPv6.
    let started = Instant::now();
    let page = m.fetch(IpAddr::V4(ROUTER4), "/10mb");
    let secs = started.elapsed().as_secs_f64();
    assert!(page == big_page(10 * 1024 * 1024), "10 MiB arrived damaged ({} bytes)", page.len());
    eprintln!("10 MiB from testnet over IPv4 in {secs:.2} s");
    assert!(m.fetch(IpAddr::V6(ROUTER6), "/1mb") == big_page(1024 * 1024));

    // NTP: the router's clock is 5 s ahead, on three addresses (one clock, three servers as
    // far as we can tell): enough to agree on a step.
    let now = m.now();
    let servers: Vec<IpAddr> = lease.ntp.iter().map(|a| IpAddr::V4(*a)).collect();
    assert_eq!(servers.len(), 3, "DHCP names three NTP servers");
    m.ntp.set_servers(&mut m.stack, &servers, now);
    let mut adjustment = None;
    m.until("NTP's first adjustment", 20, |m| {
        adjustment = m.ntp.take_adjustment();
        adjustment.is_some()
    });
    let a = adjustment.unwrap();
    assert!(a.step && (a.offset_ns - 5_000_000_000).abs() < 20_000_000, "{a:?}");

    // NTS: the same clock from two servers that prove it, and no plain ones: also enough. (Our
    // own clock hasn't been moved, so it is still 5 s behind.)
    m.ntp = Ntp::default();
    let now = m.now();
    m.nts.retry(now);
    adjustment = None;
    m.until("two proved servers' adjustment", 20, |m| {
        adjustment = m.ntp.take_adjustment();
        adjustment.is_some()
    });
    let mut news = Vec::new();
    while let Some(n) = m.nts.take_news() {
        news.push(n);
    }
    assert!(news.len() == 2 && news.iter().all(|n| n.1.is_ok()), "{news:?}");
    let a = adjustment.unwrap();
    assert!(a.step && (a.offset_ns - 5_000_000_000).abs() < 20_000_000, "{a:?}");
}
