// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The DNS format's and the resolver's tests. The resolver runs on stack A; stack B plays the
//! DNS server, answering by hand.

use super::*;
use crate::stack::{AddressState, CardId, Ipv4Config, Ipv6Address, ListenerId};
use crate::wire::dns::{self, Name, kind};
use crate::{Discard, Mac};

const MAC_A: Mac = Mac([0x52, 0x54, 0, 0, 0, 0xa]);
const MAC_B: Mac = Mac([0x52, 0x54, 0, 0, 0, 0xb]);
const IP_A: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 100);
const IP_B: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 1);
const T0: Time = Time(1_000_000_000);

// ---- the format

/// A response to `id` for (`name`, `qtype`) with `answers` (owner, type, ttl, data) and an
/// optional SOA in authority; names written out in full except where `compress` says.
fn response(
    id: u16,
    rc: u8,
    tc: bool,
    name: &str,
    qtype: u16,
    answers: &[(&str, u16, u32, Vec<u8>)],
    soa: Option<(u32, u32)>,
) -> Vec<u8> {
    let mut m = Vec::new();
    m.extend_from_slice(&id.to_be_bytes());
    let flags: u16 = 0x8180 | u16::from(rc) | if tc { 0x0200 } else { 0 };
    m.extend_from_slice(&flags.to_be_bytes());
    m.extend_from_slice(&1u16.to_be_bytes());
    m.extend_from_slice(&(answers.len() as u16).to_be_bytes());
    m.extend_from_slice(&u16::from(soa.is_some()).to_be_bytes());
    m.extend_from_slice(&0u16.to_be_bytes());
    m.extend_from_slice(Name::parse(name).unwrap().wire());
    m.extend_from_slice(&qtype.to_be_bytes());
    m.extend_from_slice(&[0, 1]);
    for (owner, t, ttl, data) in answers {
        m.extend_from_slice(Name::parse(owner).unwrap().wire());
        m.extend_from_slice(&t.to_be_bytes());
        m.extend_from_slice(&[0, 1]);
        m.extend_from_slice(&ttl.to_be_bytes());
        m.extend_from_slice(&(data.len() as u16).to_be_bytes());
        m.extend_from_slice(data);
    }
    if let Some((ttl, minimum)) = soa {
        m.extend_from_slice(Name::parse("test.pbr").unwrap().wire());
        m.extend_from_slice(&kind::SOA.to_be_bytes());
        m.extend_from_slice(&[0, 1]);
        m.extend_from_slice(&ttl.to_be_bytes());
        let mut d = Vec::new();
        d.extend_from_slice(Name::parse("ns.test.pbr").unwrap().wire());
        d.extend_from_slice(Name::parse("admin.test.pbr").unwrap().wire());
        for v in [1u32, 3600, 600, 86400, minimum] {
            d.extend_from_slice(&v.to_be_bytes());
        }
        m.extend_from_slice(&(d.len() as u16).to_be_bytes());
        m.extend_from_slice(&d);
    }
    m
}

#[test]
fn names_are_checked_and_compared_without_case() {
    assert_eq!(Name::parse("WWW.Test.PBR."), Name::parse("www.test.pbr"));
    assert_eq!(Name::parse("www.test.pbr").unwrap().to_text(), "www.test.pbr");
    for bad in ["", ".", "a..b", "spa ce.pbr", &"x".repeat(64), &"a.".repeat(128)] {
        assert_eq!(Name::parse(bad), None, "{bad:?}");
    }
    assert!(Name::parse("_dmarc.example.com").is_some());
    // The longest name: 253 characters, 255 bytes on the wire.
    assert!(Name::parse(&"a.".repeat(127)).is_some_and(|n| n.wire().len() == 255));
    let zone = Name::parse("test.pbr").unwrap();
    assert!(Name::parse("www.test.pbr").unwrap().is_under(&zone));
    assert!(!Name::parse("evil-test.pbr").unwrap().is_under(&zone));
}

#[test]
fn responses_read_back_with_their_records() {
    let m = response(
        7,
        0,
        false,
        "www.test.pbr",
        kind::A,
        &[("www.test.pbr", kind::A, 300, Vec::from([1, 2, 3, 4]))],
        None,
    );
    let r = dns::parse(&m).unwrap();
    assert_eq!((r.id, r.rcode, r.truncated), (7, 0, false));
    assert_eq!(r.question, (Name::parse("www.test.pbr").unwrap(), kind::A));
    assert_eq!(r.answers[0].data, dns::Data::A(Ipv4Addr::new(1, 2, 3, 4)));
    // An A record whose data isn't four bytes is refused.
    let m = response(
        7,
        0,
        false,
        "www.test.pbr",
        kind::A,
        &[("www.test.pbr", kind::A, 300, Vec::from([1, 2, 3]))],
        None,
    );
    assert_eq!(dns::parse(&m), Err(Discard::Malformed));
}

#[test]
fn compression_pointers_must_point_back() {
    // The question's name, then an answer whose owner points at it (offset 12).
    let mut m = response(1, 0, false, "a.pbr", kind::A, &[], None);
    m[7] = 1; // one answer
    m.extend_from_slice(&[0xc0, 12]);
    m.extend_from_slice(&[0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 9, 9, 9, 9]);
    let r = dns::parse(&m).unwrap();
    assert_eq!(r.answers[0].name, Name::parse("a.pbr").unwrap());
    // A pointer to itself, and one pointing forwards, are refused.
    let mut looped = response(1, 0, false, "a.pbr", kind::A, &[], None);
    looped[7] = 1;
    let at = looped.len();
    looped.extend_from_slice(&[0xc0, at as u8]);
    looped.extend_from_slice(&[0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 9, 9, 9, 9]);
    assert_eq!(dns::parse(&looped), Err(Discard::Malformed));
    let mut forward = response(1, 0, false, "a.pbr", kind::A, &[], None);
    forward[7] = 1;
    let at = forward.len();
    forward.extend_from_slice(&[0xc0, (at + 2) as u8, 0]);
    forward.extend_from_slice(&[0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 9, 9, 9, 9]);
    assert_eq!(dns::parse(&forward), Err(Discard::Malformed));
}

#[test]
fn queries_carry_edns() {
    let mut q = Vec::new();
    dns::write_query(&mut q, 0xbeef, &Name::parse("www.test.pbr").unwrap(), kind::AAAA, true);
    assert_eq!(&q[..4], &[0xbe, 0xef, 1, 0]);
    assert_eq!(&q[10..12], &[0, 1], "one additional record");
    assert_eq!(&q[q.len() - 11..q.len() - 8], &[0, 0, 41]);
    assert_eq!(&q[q.len() - 8..q.len() - 6], &dns::EDNS_SIZE.to_be_bytes());
}

// ---- the resolver, with stack B as the server

/// Makes the server's response to a question, given its ID.
type Answerer = Box<dyn Fn(u16) -> Vec<u8>>;

struct Net {
    a: Stack,
    b: Stack,
    ca: CardId,
    cb: CardId,
    server: crate::stack::UdpId,
    listener: Option<ListenerId>,
    now: Time,
    r: Resolver,
    /// How the server answers each question.
    answers: Vec<((Name, u16), Answerer)>,
    /// Whether the server's UDP answers come from another port (a forger), or not at all.
    wrong_port: bool,
    silent: bool,
    asked: usize,
    /// The server's TCP connections, and what it answers over TCP (its ID patched in).
    tcp_server: Vec<(crate::stack::TcpId, SharedBuffers)>,
    tcp_answers: Option<Vec<u8>>,
}

impl Net {
    fn new() -> Net {
        let mut a = Stack::new([1; 32]);
        let ca = a.add_card(MAC_A, 1500);
        a.set_link_static(ca, Some(Ipv4Config { addr: IP_A, prefix_len: 24, router: Some(IP_B) }));
        a.add_ipv6(
            ca,
            Ipv6Address {
                addr: Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0xa),
                prefix_len: 64,
                state: AddressState::Preferred,
                temporary: false,
            },
        );
        let mut b = Stack::new([2; 32]);
        let cb = b.add_card(MAC_B, 1500);
        b.set_link_static(cb, Some(Ipv4Config { addr: IP_B, prefix_len: 24, router: None }));
        let server = b.udp_open(53).unwrap();
        a.set_dns_servers(&[IP_B.into()]);
        Net {
            a,
            b,
            ca,
            cb,
            server,
            listener: None,
            now: T0,
            r: Resolver::default(),
            answers: Vec::new(),
            wrong_port: false,
            silent: false,
            asked: 0,
            tcp_server: Vec::new(),
            tcp_answers: None,
        }
    }

    fn answer(&mut self, name: &str, t: u16, f: impl Fn(u16) -> Vec<u8> + 'static) {
        self.answers.push(((Name::parse(name).unwrap(), t), Box::new(f)));
    }

    /// Moves frames and serves questions until quiet; then lets time pass to `until`.
    fn run(&mut self, until: Time) {
        for _ in 0..10_000 {
            let mut moved = false;
            while let Some((_, f)) = self.a.transmit() {
                self.b.receive(self.cb, &f, self.now);
                moved = true;
            }
            while let Some((_, f)) = self.b.transmit() {
                self.a.receive(self.ca, &f, self.now);
                moved = true;
            }
            while let Some(e) = self.a.event() {
                self.r.handle(&mut self.a, &e, self.now);
            }
            while let Some(e) = self.b.event() {
                self.serve(&e);
                moved = true;
            }
            if !moved {
                let next = [
                    self.a.poll(self.now),
                    self.b.poll(self.now),
                    self.r.poll(&mut self.a, self.now),
                ]
                .into_iter()
                .flatten()
                .min();
                match next {
                    Some(t) if t <= until => self.now = t.max(self.now),
                    _ => {
                        self.now = until;
                        return;
                    }
                }
            }
        }
        panic!("never quiet");
    }

    /// The server's side.
    fn serve(&mut self, e: &Event) {
        match e {
            Event::UdpReadable(s) if *s == self.server => {
                while let Some(d) = self.b.udp_receive(self.server) {
                    self.asked += 1;
                    if self.silent {
                        continue;
                    }
                    if let Some(reply) = self.reply(&d.data) {
                        let from =
                            if self.wrong_port { self.b.udp_open(0).unwrap() } else { self.server };
                        self.b.udp_send(from, d.from, d.port, &reply, None, self.now).unwrap();
                    }
                }
            }
            Event::TcpIncoming(l) => {
                let id = self.b.tcp_accept(*l).unwrap();
                let buf = SharedBuffers::new(70_000, 4096);
                self.b.tcp_attach(0, id, buf.boxed(), self.now).unwrap();
                self.tcp_server.push((id, buf));
            }
            Event::TcpReadable(id) => {
                let Some((_, buf)) = self.tcp_server.iter().find(|x| x.0 == *id).cloned() else {
                    return;
                };
                let got = buf.0.borrow_mut().read_all();
                if got.len() >= 2 {
                    let q = &got[2..];
                    let reply = match &self.tcp_answers {
                        Some(r) => {
                            let mut r = r.clone();
                            r[..2].copy_from_slice(&q[..2]);
                            Some(r)
                        }
                        None => self.reply(q),
                    };
                    if let Some(reply) = reply {
                        let mut v = buf.0.borrow_mut();
                        v.write(&(reply.len() as u16).to_be_bytes());
                        v.write(&reply);
                    }
                    self.b.tcp_ready(*id, self.now);
                    self.b.tcp_shutdown(*id, self.now);
                }
            }
            _ => {}
        }
    }

    fn reply(&self, q: &[u8]) -> Option<Vec<u8>> {
        let id = u16::from_be_bytes([q[0], q[1]]);
        // Our queries' names are never compressed: read the labels straight.
        let mut at = 12;
        let mut labels = Vec::new();
        while q[at] != 0 {
            let n = usize::from(q[at]);
            labels.push(core::str::from_utf8(&q[at + 1..at + 1 + n]).unwrap().to_string());
            at += 1 + n;
        }
        let name = Name::parse(&labels.join(".")).unwrap();
        let t = u16::from_be_bytes([q[at + 1], q[at + 2]]);
        let f = self.answers.iter().find(|(k, _)| *k == (name.clone(), t))?;
        Some((f.1)(id))
    }

    fn lookup(&mut self, name: &str) -> Result<Vec<IpAddr>, NameError> {
        let id = self.r.resolve(&mut self.a, name, self.now).unwrap();
        let until = self.now + Duration::secs(30);
        loop {
            if let Some((done, result)) = self.r.finished() {
                assert_eq!(done, id);
                return result;
            }
            assert!(self.now < until, "no answer");
            let step = self.now + Duration::secs(1);
            self.run(step);
        }
    }
}

impl Net {
    fn listen_tcp(&mut self) {
        self.listener = Some(self.b.tcp_listen(53).unwrap());
    }
}

fn a_record(owner: &'static str, ip: [u8; 4], ttl: u32) -> (&'static str, u16, u32, Vec<u8>) {
    (owner, kind::A, ttl, Vec::from(ip))
}

fn aaaa_record(owner: &'static str, ip: Ipv6Addr, ttl: u32) -> (&'static str, u16, u32, Vec<u8>) {
    (owner, kind::AAAA, ttl, ip.octets().to_vec())
}

const WWW6: Ipv6Addr = Ipv6Addr::new(0xfd77, 0, 0, 0, 0, 0, 0, 0x80);

fn serve_www(n: &mut Net) {
    n.answer("www.test.pbr", kind::A, |id| {
        response(
            id,
            0,
            false,
            "www.test.pbr",
            kind::A,
            &[a_record("www.test.pbr", [192, 168, 77, 1], 300)],
            None,
        )
    });
    n.answer("www.test.pbr", kind::AAAA, |id| {
        response(
            id,
            0,
            false,
            "www.test.pbr",
            kind::AAAA,
            &[aaaa_record("www.test.pbr", WWW6, 300)],
            None,
        )
    });
}

#[test]
fn both_families_and_the_cache() {
    let mut n = Net::new();
    serve_www(&mut n);
    // No IPv6 beyond the link here: IPv4 first.
    assert_eq!(n.lookup("www.test.pbr"), Ok(alloc::vec![IpAddr::V4(IP_B), IpAddr::V6(WWW6)]));
    assert_eq!(n.asked, 2);
    // From the cache: nothing asked.
    assert_eq!(n.lookup("WWW.test.pbr."), Ok(alloc::vec![IpAddr::V4(IP_B), IpAddr::V6(WWW6)]));
    assert_eq!(n.asked, 2);
    // Five minutes on, asked again.
    n.now = n.now + Duration::secs(301);
    n.lookup("www.test.pbr").unwrap();
    assert_eq!(n.asked, 4);
}

#[test]
fn aliases_are_followed_and_strays_ignored() {
    let mut n = Net::new();
    n.answer("alias.test.pbr", kind::A, |id| {
        response(
            id,
            0,
            false,
            "alias.test.pbr",
            kind::A,
            &[
                (
                    "alias.test.pbr",
                    kind::CNAME,
                    300,
                    Name::parse("www.test.pbr").unwrap().wire().to_vec(),
                ),
                a_record("www.test.pbr", [192, 168, 77, 1], 300),
                // A record for a name nobody asked about, which a forger would love cached.
                a_record("bank.example", [6, 6, 6, 6], 86400),
            ],
            None,
        )
    });
    n.answer("alias.test.pbr", kind::AAAA, |id| {
        response(id, 0, false, "alias.test.pbr", kind::AAAA, &[], Some((300, 60)))
    });
    assert_eq!(n.lookup("alias.test.pbr"), Ok(alloc::vec![IpAddr::V4(IP_B)]));
    // The stray wasn't cached: asking for it goes to the server, which knows nothing of it.
    n.answer("bank.example", kind::A, |id| {
        response(id, 3, false, "bank.example", kind::A, &[], Some((300, 60)))
    });
    n.answer("bank.example", kind::AAAA, |id| {
        response(id, 3, false, "bank.example", kind::AAAA, &[], Some((300, 60)))
    });
    let before = n.asked;
    assert_eq!(n.lookup("bank.example"), Err(NameError::NotFound));
    assert_eq!(n.asked, before + 2);
}

#[test]
fn no_such_name_is_cached_as_long_as_the_zone_says() {
    let mut n = Net::new();
    for t in [kind::A, kind::AAAA] {
        n.answer("nothing.test.pbr", t, move |id| {
            response(id, 3, false, "nothing.test.pbr", t, &[], Some((3600, 60)))
        });
    }
    assert_eq!(n.lookup("nothing.test.pbr"), Err(NameError::NotFound));
    assert_eq!(n.lookup("nothing.test.pbr"), Err(NameError::NotFound));
    assert_eq!(n.asked, 2, "the second came from the cache");
    // min(SOA TTL 3600, MINIMUM 60): a minute.
    n.now = n.now + Duration::secs(61);
    n.lookup("nothing.test.pbr").unwrap_err();
    assert_eq!(n.asked, 4);
}

#[test]
fn answers_from_the_wrong_port_or_with_the_wrong_id_are_ignored() {
    let mut n = Net::new();
    serve_www(&mut n);
    n.wrong_port = true;
    assert_eq!(n.lookup("www.test.pbr"), Err(NameError::TimedOut));
    // Every try went unanswered as far as the resolver could tell.
    assert!(n.asked >= 2 * 3);
    let mut n = Net::new();
    n.answer("www.test.pbr", kind::A, |id| {
        response(
            id ^ 1,
            0,
            false,
            "www.test.pbr",
            kind::A,
            &[a_record("www.test.pbr", [6, 6, 6, 6], 300)],
            None,
        )
    });
    n.answer("www.test.pbr", kind::AAAA, |id| {
        response(id ^ 1, 0, false, "www.test.pbr", kind::AAAA, &[], None)
    });
    assert_eq!(n.lookup("www.test.pbr"), Err(NameError::TimedOut));
}

#[test]
fn a_silent_server_times_out_and_no_servers_fails_at_once() {
    let mut n = Net::new();
    n.silent = true;
    let start = n.now;
    assert_eq!(n.lookup("www.test.pbr"), Err(NameError::TimedOut));
    // 1 + 2 + 4 + 4 seconds of waiting.
    assert!(n.now - start <= Duration::secs(12), "{:?}", n.now - start);
    let mut n = Net::new();
    n.a.set_dns_servers(&[]);
    assert_eq!(n.lookup("www.test.pbr"), Err(NameError::NoServers));
}

#[test]
fn addresses_localhost_and_bad_names_need_no_server() {
    let mut n = Net::new();
    assert_eq!(
        n.lookup("192.168.77.9"),
        Ok(alloc::vec![IpAddr::V4(Ipv4Addr::new(192, 168, 77, 9))])
    );
    assert_eq!(n.lookup("localhost").unwrap().len(), 2);
    assert_eq!(n.r.resolve(&mut n.a, "bad name", n.now), Err(NameError::BadName));
    assert_eq!(n.asked, 0);
}

#[test]
fn a_truncated_answer_is_asked_again_over_tcp() {
    let mut n = Net::new();
    n.listen_tcp();
    let many: Vec<(&'static str, u16, u32, Vec<u8>)> =
        (1..=40u8).map(|i| a_record("many.test.pbr", [10, 0, 0, i], 300)).collect();
    let short = many.clone();
    // Over UDP only the first few, marked truncated; over TCP, all forty.
    n.answer("many.test.pbr", kind::A, move |id| {
        response(id, 0, true, "many.test.pbr", kind::A, &short[..3], None)
    });
    n.answer("many.test.pbr", kind::AAAA, |id| {
        response(id, 0, false, "many.test.pbr", kind::AAAA, &[], Some((300, 60)))
    });
    n.tcp_answers = Some(response(0, 0, false, "many.test.pbr", kind::A, &many, None));
    let got = n.lookup("many.test.pbr").unwrap();
    assert_eq!(got.len(), 40);
}

/// A DNS server that answers for one family and says nothing about the other (there are
/// such home routers). While the second half is waited for, the resolver must not say "at once".
#[test]
fn half_an_answer_doesnt_make_the_service_spin() {
    let mut n = Net::new();
    n.answer("www.test.pbr", kind::A, |id| {
        let a = [a_record("www.test.pbr", [192, 168, 77, 1], 300)];
        response(id, 0, false, "www.test.pbr", kind::A, &a, None)
    });
    let _ = n.r.resolve(&mut n.a, "www.test.pbr", n.now).unwrap();
    // (By hand: `Net::run` would never come back.)
    let mut late = 0;
    for ms in 0..15_000u64 {
        n.now = T0 + Duration::ms(ms);
        for _ in 0..10 {
            while let Some((_, f)) = n.a.transmit() {
                n.b.receive(n.cb, &f, n.now);
            }
            while let Some(e) = n.b.event() {
                n.serve(&e);
            }
            while let Some((_, f)) = n.b.transmit() {
                n.a.receive(n.ca, &f, n.now);
            }
            while let Some(e) = n.a.event() {
                n.r.handle(&mut n.a, &e, n.now);
            }
        }
        // (The first poll does what is due; the second says when to come back.)
        n.r.poll(&mut n.a, n.now);
        let due = n.r.poll(&mut n.a, n.now);
        late += u32::from(due.is_some_and(|t| t <= n.now));
    }
    assert!(n.r.finished().is_some());
    assert_eq!(
        late, 0,
        "for {late} ms the resolver asked to be called at once, with nothing to do"
    );
}

/// Whoever answers DNS says "too long, ask over TCP" again and again.
#[test]
fn a_server_that_keeps_saying_truncated_cant_hold_a_lookup_or_open_connections() {
    let mut n = Net::new();
    n.silent = true;
    n.r.resolve(&mut n.a, "www.test.pbr", n.now).unwrap();
    // The two questions, taken off the wire at the server.
    let mut asked = Vec::new();
    for _ in 0..20 {
        while let Some((_, f)) = n.a.transmit() {
            n.b.receive(n.cb, &f, n.now);
        }
        while let Some((_, f)) = n.b.transmit() {
            n.a.receive(n.ca, &f, n.now);
        }
        while let Some(d) = n.b.udp_receive(n.server) {
            asked.push((d.from, d.port, d.data));
        }
    }
    let (to, port, q) =
        asked.into_iter().find(|a| a.2.windows(5).any(|w| w == [b'r', 0, 0, 1, 0])).unwrap();
    let id = u16::from_be_bytes([q[0], q[1]]);
    let mut most = 0;
    for _ in 0..200 {
        let m = response(id, 0, true, "www.test.pbr", kind::A, &[], None);
        n.b.udp_send(n.server, to, port, &m, None, n.now).unwrap();
        for _ in 0..4 {
            while let Some((_, f)) = n.b.transmit() {
                n.a.receive(n.ca, &f, n.now);
            }
            while let Some(e) = n.a.event() {
                n.r.handle(&mut n.a, &e, n.now);
            }
            while let Some((_, f)) = n.a.transmit() {
                if (f[12], f[13]) == (8, 6) {
                    n.b.receive(n.cb, &f, n.now); // (ARP; the server's TCP port says nothing.)
                }
            }
        }
        n.now = n.now + Duration::secs(1);
        n.a.poll(n.now);
        n.r.poll(&mut n.a, n.now);
        most = most.max(n.r.tcps.len());
    }
    let done = n.r.finished();
    assert!(done.is_some() && most <= 2, "after 200 s: {done:?}; {most} connections at once");
}

/// The same, all at once: how many connections one question can be made to open.
#[test]
fn one_question_doesnt_open_connections_without_end() {
    let mut n = Net::new();
    n.r.resolve(&mut n.a, "www.test.pbr", n.now).unwrap();
    let (id, q) = n.r.queries.iter().next().map(|(i, q)| (*i, q.subs[1].id)).unwrap();
    let socket = n.r.queries[&id].subs[1].socket.unwrap();
    for _ in 0..1000 {
        let data = response(q, 0, true, "www.test.pbr", kind::A, &[], None);
        let to = IP_A.into();
        let d = crate::stack::Datagram { from: IP_B.into(), port: 53, to, card: n.ca, data };
        n.r.udp_answer(&mut n.a, id, socket, d, n.now);
    }
    assert!(n.r.tcps.len() <= 1, "{} connections, each with 64 KiB to receive in", n.r.tcps.len());
}

#[path = "dns_review_tests.rs"]
mod review;
