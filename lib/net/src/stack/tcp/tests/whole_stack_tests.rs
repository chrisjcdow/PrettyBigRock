// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! TCP in the whole stack: hand-made peers, two stacks on the simulated wire, and a seeded
//! simulation of many connections with misbehaving paths and apps. Written for the review of
//! 25 December 2026 (note 0038, Changes); most of these found a fault then.

use super::*;
use crate::wire::{arp, icmp};

const IP_C: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 102);

/// A segment `from` (port) to our stack's `to` (port).
#[allow(clippy::too_many_arguments)]
fn from(
    src: (Ipv4Addr, u16),
    dst: (Ipv4Addr, u16),
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    o: &tcp::Options,
    data: &[u8],
) -> Vec<u8> {
    let h = tcp::Header { src_port: src.1, dst_port: dst.1, seq, ack, flags, window };
    let len = tcp::segment_len(o, data.len());
    let mut t = Vec::new();
    tcp::write(&mut t, &h, o, data, pseudo(src.0.into(), dst.0.into(), protocol::TCP, len));
    let mut f = Vec::new();
    ethernet::write_header(&mut f, MAC_A, MAC_B, ethernet::ethertype::IPV4);
    let ih = ipv4::Header {
        src: src.0,
        dst: dst.0,
        protocol: protocol::TCP,
        ttl: 64,
        ident: 1,
        dont_fragment: true,
        payload_len: t.len(),
    };
    ipv4::write(&mut f, &ih);
    f.extend_from_slice(&t);
    f
}

fn arp_from(ip: Ipv4Addr, target: Ipv4Addr) -> Vec<u8> {
    let mut f = Vec::new();
    ethernet::write_header(&mut f, MAC_A, MAC_B, ethernet::ethertype::ARP);
    let a =
        arp::Arp { op: 2, sender_mac: MAC_B, sender_ip: ip, target_mac: MAC_A, target_ip: target };
    arp::write(&mut f, &a);
    f
}

/// A stack that knows the hardware addresses of B and C.
fn server() -> (Stack, CardId) {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    for ip in [IP_B, IP_C] {
        let id = s.tcp_connect(ip.into(), 9, None, Shared::new(1, 1).boxed(), T0).unwrap();
        s.receive(c, &arp_from(ip, IP_A), T0);
        s.tcp_abort(id, T0);
    }
    while s.transmit().is_some() {}
    while s.event().is_some() {}
    (s, c)
}

const SYN: u8 = tcp::flag::SYN;
const ACK: u8 = tcp::flag::ACK;
const RST: u8 = tcp::flag::RST;
const FIN: u8 = tcp::flag::FIN;

fn mss() -> tcp::Options {
    tcp::Options { mss: Some(1460), ..Default::default() }
}

/// Our stack connects to `ip` port 80, which answers by hand. Answers (id, our port, our next).
fn connected(
    s: &mut Stack,
    c: CardId,
    ip: Ipv4Addr,
    o: &tcp::Options,
    b: &Shared,
) -> (TcpId, u16, u32) {
    let id = s.tcp_connect(ip.into(), 80, None, b.boxed(), T0).unwrap();
    let port = s.tcp_endpoints(id).unwrap().0.1;
    let iss = all_sent(s)[0].0;
    s.receive(c, &from((ip, 80), (IP_A, port), 5000, iss + 1, SYN | ACK, 65535, o, &[]), T0);
    assert_eq!(s.tcp_state(id), Some(State::Established));
    all_sent(s);
    (id, port, iss + 1)
}

const NET6: u16 = 0x2001;
fn global(n: u16) -> Ipv6Addr {
    Ipv6Addr::new(NET6, 0xdb8, 0, 0, 0, 0, 0, n)
}
fn give6(s: &mut Stack, c: CardId, n: u16, temporary: bool, state: AddressState) {
    s.add_ipv6(c, Ipv6Address { addr: global(n), prefix_len: 64, state, temporary });
}

// ---- answers must leave from the address the question came to

/// A server is found at its stable IPv6 address (that is what names point at), while a
/// temporary address exists for connections it makes itself.
#[test]
fn a_listener_answers_on_its_stable_ipv6_address() {
    let mut w = Wire::new();
    give6(&mut w.a, w.ca, 0xa, false, AddressState::Preferred);
    give6(&mut w.b, w.cb, 0xb, false, AddressState::Preferred);
    give6(&mut w.b, w.cb, 0xffff, true, AddressState::Preferred);
    w.b.tcp_listen(80).unwrap();
    let a =
        w.a.tcp_connect(global(0xb).into(), 80, None, Shared::new(99, 99).boxed(), w.now).unwrap();
    w.run(w.now + Duration::secs(30), |w| w.events_a.contains(&Event::TcpConnected(a)));
    assert_eq!(w.a.tcp_state(a), Some(State::Established), "no answer at the stable address");
}

/// Each day a new temporary address takes over; connections from the old one go on until it
/// expires (RFC 8981, section 3.4: a deprecated address may still be used by what uses it).
#[test]
fn a_connection_outlives_its_temporary_addresss_successor() {
    let mut w = Wire::new();
    give6(&mut w.a, w.ca, 0xa, false, AddressState::Preferred);
    give6(&mut w.a, w.ca, 0xa1, true, AddressState::Preferred);
    give6(&mut w.b, w.cb, 0xb, false, AddressState::Preferred);
    let ((a, ba), (_, bb)) = open(&mut w, global(0xb).into(), 65536);
    // The next day.
    give6(&mut w.a, w.ca, 0xa1, true, AddressState::Deprecated);
    give6(&mut w.a, w.ca, 0xa2, true, AddressState::Preferred);
    ba.write(b"still here");
    w.a.tcp_ready(a, w.now);
    w.run(w.now + Duration::secs(30), |_| bb.0.borrow().readable() > 0);
    assert_eq!(bb.read(), b"still here");
}

/// A machine with a cable and Wi-Fi: a client beyond the router reaches the second card.
#[test]
fn a_second_cards_clients_are_answered() {
    let mut s = Stack::new([1; 32]);
    let other = s.add_card(Mac([2, 0, 0, 0, 0, 9]), 1500);
    let c = s.add_card(MAC_A, 1500);
    let net = |a: [u8; 4], r: [u8; 4]| {
        Some(Ipv4Config { addr: a.into(), prefix_len: 24, router: Some(r.into()) })
    };
    s.set_link_static(other, net([10, 0, 0, 5], [10, 0, 0, 1]));
    s.set_link_static(c, net(IP_A.octets(), [192, 168, 77, 1]));
    s.tcp_listen(80).unwrap();
    let far = (Ipv4Addr::new(198, 51, 100, 7), 1234);
    s.receive(c, &from(far, (IP_A, 80), 1, 0, SYN, 65535, &mss(), &[]), T0);
    assert_eq!(s.tcp_count(), 1);
    assert!(s.has_frames(), "neither an answer nor even a question for the router's address");
}

/// A program that connects to its own machine's address on the network.
#[test]
fn a_machine_can_reach_itself_by_its_own_address() {
    reaches_itself(IP_A);
}

/// All of 127.0.0.0/8 is this machine (RFC 1122, 3.2.1.3), and the stack takes packets for it.
#[test]
fn every_loopback_address_connects() {
    reaches_itself(Ipv4Addr::new(127, 0, 0, 2));
}

fn reaches_itself(ip: Ipv4Addr) {
    let mut w = Wire::new();
    w.a.tcp_listen(80).unwrap();
    let a = w.a.tcp_connect(ip.into(), 80, None, Shared::new(99, 99).boxed(), w.now).unwrap();
    w.run(w.now + Duration::secs(30), |w| w.events_a.contains(&Event::TcpConnected(a)));
    assert_eq!(w.a.tcp_state(a), Some(State::Established));
}

// ---- the listener

/// RFC 9293, 3.10.7.2: any acknowledgement to a listener is answered with a reset.
#[test]
fn a_syn_ack_to_a_listener_is_reset() {
    let (mut s, c) = server();
    s.tcp_listen(80).unwrap();
    s.receive(c, &from((IP_B, 443), (IP_A, 80), 1, 777, SYN | ACK, 9999, &mss(), &[]), T0);
    let out = all_sent(&mut s);
    assert_eq!(s.tcp_count(), 0, "a connection was made of it, and answered {out:?}");
    assert_eq!((out[0].0, out[0].2), (777, RST));
}

/// The reset when a finished handshake finds the queue full must be one the client believes.
#[test]
fn the_reset_for_a_full_queue_is_at_the_right_number() {
    let (mut s, c) = server();
    s.tcp_listen(80).unwrap();
    let n = BACKLOG as u16 + 1;
    for p in 0..n {
        s.receive(c, &from((IP_B, 1000 + p), (IP_A, 80), 1, 0, SYN, 9999, &mss(), &[]), T0);
    }
    let isns: Vec<u32> = all_sent(&mut s).iter().map(|x| x.0 + 1).collect();
    let none = tcp::Options::default();
    for p in 0..n {
        let isn = isns[usize::from(p)];
        s.receive(c, &from((IP_B, 1000 + p), (IP_A, 80), 2, isn, ACK, 9999, &none, &[]), T0);
    }
    let out = all_sent(&mut s);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].2 & RST, RST);
    assert_eq!(out[0].0, isns[64], "a reset no client believes (RFC 5961)");
}

/// One client that opens and closes connections quickly: the server closes first, as HTTP
/// servers do, and TIME-WAIT holds a place for a minute each. Others must still get in.
#[test]
fn time_wait_does_not_shut_others_out() {
    let (mut s, c) = server();
    let l = s.tcp_listen(80).unwrap();
    let none = tcp::Options::default();
    for p in 0..MAX_CONNECTIONS as u16 {
        let at = T0 + Duration::ms(u64::from(p) * 2); // 33 seconds in all
        let me = (IP_B, 1000 + p);
        s.receive(c, &from(me, (IP_A, 80), 1, 0, SYN, 9999, &mss(), &[]), at);
        let isn = all_sent(&mut s)[0].0;
        s.receive(c, &from(me, (IP_A, 80), 2, isn + 1, ACK, 9999, &none, &[]), at);
        let id = s.tcp_accept(l).unwrap();
        s.tcp_attach(0, id, Shared::new(9, 9).boxed(), at).unwrap();
        s.tcp_release(id, false, at);
        s.receive(c, &from(me, (IP_A, 80), 2, isn + 2, ACK | FIN, 9999, &none, &[]), at);
        assert_eq!(s.tcp_state(id), Some(State::TimeWait));
        while s.transmit().is_some() {}
        while s.event().is_some() {}
    }
    let at = T0 + Duration::secs(34);
    s.poll(at);
    all_sent(&mut s);
    s.receive(c, &from((IP_C, 5), (IP_A, 80), 1, 0, SYN, 9999, &mss(), &[]), at);
    assert_eq!(
        all_sent(&mut s).len(),
        1,
        "{} in TIME-WAIT, and nobody else gets in",
        s.tcp_count()
    );
}

/// A cookie counts only while (or just after) cookies were being given out; else every ACK
/// sent blind to a listening port is a 1 in 2^24 chance to forge a connection from any address.
#[test]
fn cookies_are_refused_when_none_were_given() {
    let (mut s, c) = server();
    s.tcp_listen(80).unwrap();
    let key = (IP_A.into(), 80, IP_C.into(), 4000);
    let slot = (T0.0 / 64_000_000_000) as u32 & 31;
    let cookie = (slot << 27) | (3 << 24) | s.cookie_hash(&key, Seq(9), slot, 3);
    let none = tcp::Options::default();
    let f = from((IP_C, 4000), (IP_A, 80), 10, cookie.wrapping_add(1), ACK, 9999, &none, &[]);
    s.receive(c, &f, T0);
    assert_eq!(s.tcp_count(), 0, "a connection with no SYN ever seen");
}

/// The timestamp in a cookie's SYN-ACK is changed to carry options: it must not be put ahead
/// of the clock, or the client's PAWS drops what we send next.
#[test]
fn a_cookies_timestamp_is_not_ahead_of_the_next() {
    let (mut s, c) = server();
    let l = s.tcp_listen(80).unwrap();
    s.tcp.half_open = MAX_HALF_OPEN;
    let mut behind = 0;
    for p in 1..=32u16 {
        let o = tcp::Options {
            timestamps: Some((1, 0)),
            window_scale: Some(7),
            sack_permitted: true,
            ..mss()
        };
        s.receive(c, &from((IP_B, p), (IP_A, 80), 1, 0, SYN, 9999, &o, &[]), T0);
        let (isn, _, _, _, ts) = all_sent(&mut s)[0];
        let mine = ts.unwrap().0;
        let o = tcp::Options { timestamps: Some((2, mine)), ..Default::default() };
        // Half a millisecond later, as on a local network.
        let at = T0 + Duration(500_000);
        s.receive(c, &from((IP_B, p), (IP_A, 80), 2, isn.wrapping_add(1), ACK, 9999, &o, &[]), at);
        let id = s.tcp_accept(l).unwrap();
        s.tcp_attach(0, id, Shared::new(9999, 9999).boxed(), at).unwrap();
        let next = all_sent(&mut s)[0].4.unwrap().0;
        behind += u32::from((next.wrapping_sub(mine) as i32) < 0);
    }
    assert_eq!(behind, 0, "of 32 clients, those that would drop our window update as old");
}

// ---- off the path

/// RFC 5961's challenge ACKs are counted for the whole machine, so anyone with a connection of
/// their own can see whether a forged segment for somebody else's hit (CVE-2016-5696).
#[test]
fn challenge_acks_tell_nothing_of_other_connections() {
    let mut counts = Vec::new();
    for right in [true, false] {
        let (mut s, c) = server();
        let (_, victim, _) = connected(&mut s, c, IP_C, &mss(), &Shared::new(999, 999));
        let (_, mine, _) = connected(&mut s, c, IP_B, &mss(), &Shared::new(999, 999));
        let none = tcp::Options::default();
        // Forged as from C, to a guessed port.
        let guess = if right { victim } else { victim ^ 1 };
        for _ in 0..100 {
            s.receive(c, &from((IP_C, 80), (IP_A, guess), 5001, 0, SYN, 1, &none, &[]), T0);
        }
        all_sent(&mut s);
        // Then on the attacker's own connection.
        for _ in 0..100 {
            s.receive(c, &from((IP_B, 80), (IP_A, mine), 5002, 0, RST, 1, &none, &[]), T0);
        }
        counts.push(all_sent(&mut s).len());
    }
    assert_eq!(counts[0], counts[1], "answers on my connection: right guess, wrong guess");
}

/// A hundred resets a second are promised; a flood faster than one a millisecond gets a
/// hundred and then none at all, and with them everyone else's.
#[test]
fn a_rate_limit_still_lets_its_rate_through() {
    let (mut s, c) = server();
    let mut n = 0;
    for i in 0..10_000u64 {
        let at = T0 + Duration(i * 500_000); // two a millisecond, for five seconds
        s.receive(c, &from((IP_B, 7), (IP_A, 81), 1, 0, SYN, 1, &mss(), &[]), at);
        n += all_sent(&mut s).len();
    }
    assert!(n >= 500, "{n} resets in five seconds");
}

/// One forged segment (by anyone who can see the connection once) that puts data in one
/// end's stream makes the two answer each other's ACKs for ever.
#[test]
fn two_ends_that_disagree_do_not_answer_each_other_for_ever() {
    let mut w = Wire::new();
    let ((a, ba), (_b, bb)) = open(&mut w, IP_B.into(), 65536);
    w.run(w.now + Duration::secs(1), |_| false);
    ba.write(b"hello");
    w.a.tcp_ready(a, w.now);
    let f = w.a.transmit().unwrap().1;
    let e = ethernet::parse(&f).unwrap();
    let p = ipv4::parse(e.payload).unwrap();
    let ps = pseudo(IP_A.into(), IP_B.into(), protocol::TCP, p.payload.len());
    let seg = tcp::parse(p.payload, ps).unwrap();
    let o = seg.options;
    w.b.receive(w.cb, &f, w.now);
    let mut forged = from(
        (IP_A, seg.src_port),
        (IP_B, 80),
        seg.seq + 5,
        seg.ack,
        ACK,
        seg.window,
        &o,
        b"forged",
    );
    forged[..6].copy_from_slice(&MAC_B.0);
    forged[6..12].copy_from_slice(&MAC_A.0);
    w.b.receive(w.cb, &forged, w.now);
    assert_eq!(bb.0.borrow().readable(), 11);
    w.run(w.now + Duration::secs(1), |_| false);
    let before = w.a.counters().sent + w.b.counters().sent;
    w.run(w.now + Duration::secs(60), |_| false);
    let n = w.a.counters().sent + w.b.counters().sent - before;
    assert!(n < 200, "{n} segments in a minute on an idle connection (5 ms each way)");
}

fn too_big(src: Ipv4Addr, dst: Ipv4Addr, ports: (u16, u16), seq: u32, mtu: u32) -> Vec<u8> {
    let mut q = Vec::new();
    let ih = ipv4::Header {
        src,
        dst,
        protocol: protocol::TCP,
        ttl: 64,
        ident: 1,
        dont_fragment: true,
        payload_len: 1400,
    };
    ipv4::write(&mut q, &ih);
    q.extend_from_slice(&ports.0.to_be_bytes());
    q.extend_from_slice(&ports.1.to_be_bytes());
    q.extend_from_slice(&seq.to_be_bytes());
    q.extend_from_slice(&[0; 1392]);
    let mut m = Vec::new();
    icmp::write_error(&mut m, 3, 4, mtu, &q);
    let mut f = Vec::new();
    ethernet::write_header(&mut f, MAC_A, MAC_B, ethernet::ethertype::IPV4);
    let router = Ipv4Addr::new(203, 0, 113, 9);
    let ih = ipv4::Header {
        src: router,
        dst: src,
        protocol: protocol::ICMP,
        ttl: 64,
        ident: 1,
        dont_fragment: false,
        payload_len: m.len(),
    };
    ipv4::write(&mut f, &ih);
    f.extend_from_slice(&m);
    f
}

/// RFC 5927 (and this stack's own words): an ICMP error is believed only about a socket we
/// have. A stranger's "too big" about nothing at all is remembered, and 256 of them shut out
/// the honest ones for as long as they are repeated.
#[test]
fn a_forged_too_big_about_no_connection_is_ignored() {
    let (mut s, c) = server();
    for i in 0..256u32 {
        let dst = Ipv4Addr::from(0x0808_0000 + i);
        s.receive(c, &too_big(IP_A, dst, (1, 2), 0, 600), T0);
    }
    let believed = s.path_mtu.len();
    // An honest one, about a connection we have.
    let b = Shared::new(999, 999);
    let (id, port, nxt) = connected(&mut s, c, IP_C, &mss(), &b);
    // (Not with a sequence number that isn't on its way, which a stranger would have to guess.)
    s.receive(c, &too_big(IP_A, IP_C, (port, 80), nxt, 1400), T0);
    assert!(s.path_mtu.is_empty());
    b.write(b"something");
    s.tcp_ready(id, T0);
    s.receive(c, &too_big(IP_A, IP_C, (port, 80), nxt, 1400), T0);
    assert!(s.path_mtu.contains_key(&IP_C.into()), "{believed} forged ones left no room");
}

/// The same about a connection's address, with the wrong ports and sequence number: the
/// connection's segments become tiny.
#[test]
fn a_forged_too_big_with_the_wrong_ports_does_not_shrink_segments() {
    let (mut s, c) = server();
    let b = Shared::new(9999, 9999);
    let (id, _, _) = connected(&mut s, c, IP_C, &mss(), &b);
    s.receive(c, &too_big(IP_A, IP_C, (1, 2), 0, 100), T0);
    b.write(&[1; 5000]);
    s.tcp_ready(id, T0);
    let largest = all_sent(&mut s).iter().map(|x| x.3).max().unwrap();
    assert_eq!(largest, 1460);
}

/// Data sent while SACKing must not be cut into IP fragments.
#[test]
fn segments_with_sack_are_not_fragmented() {
    let (mut s, c) = server();
    let b = Shared::new(65536, 65536);
    let o = tcp::Options { timestamps: Some((1, 0)), sack_permitted: true, ..mss() };
    let (id, port, nxt) = connected(&mut s, c, IP_B, &o, &b);
    let ts = tcp::Options { timestamps: Some((2, 0)), ..Default::default() };
    s.receive(c, &from((IP_B, 80), (IP_A, port), 6001, nxt, ACK, 65535, &ts, &[1; 1000]), T0);
    b.write(&[1; 30000]);
    s.tcp_ready(id, T0);
    let mut pieces = 0;
    while let Some((_, f)) = s.transmit() {
        let e = ethernet::parse(&f).unwrap();
        pieces += u32::from(ipv4::parse(e.payload).unwrap().is_fragment());
    }
    assert_eq!(pieces, 0, "fragments sent");
}

/// Ids are 32 bits and used up by every handshake: when they come round, a live connection's
/// must not be given to another.
#[test]
fn a_connections_id_is_not_given_twice() {
    let (mut s, c) = server();
    let (id, _, _) = connected(&mut s, c, IP_B, &mss(), &Shared::new(9, 9));
    s.tcp.next = id.0.wrapping_sub(1);
    let other = s.tcp_connect(IP_C.into(), 80, None, Shared::new(9, 9).boxed(), T0).unwrap();
    assert_ne!(id, other);
}

/// What the stack does for one packet when its table is full (a measurement).
#[test]
#[ignore = "a measurement: run with --release --ignored --nocapture"]
fn the_cost_of_a_poll_with_a_full_table() {
    let (mut s, _) = server();
    for i in 0..MAX_CONNECTIONS {
        let ip = if i % 2 == 0 { IP_B } else { IP_C };
        s.tcp_connect(ip.into(), 80, None, Shared::new(9, 9).boxed(), T0).unwrap();
    }
    let start = std::time::Instant::now();
    for _ in 0..1000 {
        core::hint::black_box(s.poll(T0));
    }
    std::eprintln!("a poll with {} connections: {:?}", s.tcp_count(), start.elapsed() / 1000);
}

// ---- simulations

struct Rand(u64);
impl Rand {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

/// One connection over a path and between apps chosen by `seed`; `Err` says what went wrong.
fn simulate(seed: u64, worst_loss: u64) -> Result<(), std::string::String> {
    let mut r = Rand(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut w = Wire::new();
    w.dice = Dice(r.below(1 << 40));
    w.delay = Duration(100_000 + r.below(80_000_000));
    let size = 1usize << (10 + r.below(12));
    let ((a, ba), (b, bb)) = open(&mut w, IP_B.into(), size);
    w.loss = r.below(worst_loss + 1);
    w.dup = r.below(6);
    w.reorder = r.below(30);
    let slow = r.below(3) == 0;
    let ends = [(a, &ba, &bb), (b, &bb, &ba)];
    let want = [pattern(r.below(1_500_000) as usize), pattern(r.below(60_000) as usize)];
    let mut written = [0usize; 2];
    let mut got = [Vec::new(), Vec::new()];
    let mut shut = [false; 2];
    let mut traced = 0;
    let limit = w.now + Duration::secs(3600 * 2);
    let context = |w: &Wire, got: &[Vec<u8>; 2]| {
        std::format!(
            "seed {seed}: ring {size}, loss {}%, one way {:?}, slow reader {slow}: {}/{} and {}/{} at {}s, {:?} {:?}",
            w.loss,
            w.delay,
            got[0].len(),
            want[0].len(),
            got[1].len(),
            want[1].len(),
            w.now.0 / 1_000_000_000,
            w.a.tcp_state(a),
            w.b.tcp_state(b),
        )
    };
    loop {
        for i in 0..2 {
            let (id, mine, _) = ends[i];
            let mut touched = false;
            if written[i] < want[i].len() {
                let most = 1 + r.below(size as u64) as usize;
                let to = (written[i] + most).min(want[i].len());
                let n = mine.write(&want[i][written[i]..to]);
                written[i] += n;
                touched |= n > 0;
            }
            if !slow || r.below(4) == 0 {
                let d = mine.read();
                touched |= !d.is_empty();
                let at = got[1 - i].len();
                if want[1 - i].get(at..at + d.len()) != Some(&d[..]) {
                    return Err(std::format!("wrong bytes: {}", context(&w, &got)));
                }
                got[1 - i].extend(d);
            }
            let now = w.now;
            let s = if i == 0 { &mut w.a } else { &mut w.b };
            if touched {
                s.tcp_ready(id, now);
            }
            if written[i] == want[i].len() && !shut[i] {
                shut[i] = true;
                s.tcp_shutdown(id, now);
            }
        }
        let failed = w
            .events_a
            .iter()
            .chain(&w.events_b)
            .any(|e| matches!(e, Event::TcpClosed { error: Some(_), .. }));
        if failed {
            return Err(std::format!("gave up: {}", context(&w, &got)));
        }
        let gone = w.a.tcp_state(a).is_none() && w.b.tcp_state(b).is_none();
        if gone {
            got[1].extend(ba.read());
            got[0].extend(bb.read());
            break;
        }
        if w.now > limit {
            return Err(std::format!("never ended: {}", context(&w, &got)));
        }
        if std::env::var("PBR_TRACE").is_ok() && w.now.0 / 1_000_000_000 != traced {
            traced = w.now.0 / 1_000_000_000;
            for (n, s, id) in [("a", &w.a, a), ("b", &w.b, b)] {
                if let Some(c) = s.tcp.conns.get(&id) {
                    std::eprintln!("{traced}s {n} {}", c.describe());
                }
            }
        }
        let step = w.now + Duration::ms(1 + r.below(100));
        w.run(step, |_| false);
    }
    if got != want {
        return Err(std::format!("ended cleanly with bytes missing: {}", context(&w, &got)));
    }
    if w.a.tcp_count() + w.b.tcp_count() + w.a.tcp.by_key.len() + w.b.tcp.by_key.len() != 0 {
        return Err(std::format!("left behind: {}", context(&w, &got)));
    }
    Ok(())
}

#[test]
#[ignore = "longer: run with --release --ignored --nocapture"]
fn many_seeds() {
    for s in 0..1500 {
        let start = std::time::Instant::now();
        if let Err(e) = simulate(s, 8) {
            std::eprintln!("{e}");
        }
        if start.elapsed().as_secs() > 2 {
            std::eprintln!("seed {s} took {:?}", start.elapsed());
        }
    }
}

#[test]
#[ignore = "one seed: PBR_SEED=n PBR_TRACE=1, --ignored --nocapture"]
fn one_seed() {
    let seed = std::env::var("PBR_SEED").map_or(0, |s| s.parse().unwrap());
    std::eprintln!("{:?}", simulate(seed, 8));
}

/// Sixty connections of every shape over paths that lose up to 8% of frames: with fifteen
/// minutes or so of retransmission allowed, none should fail.
#[test]
fn every_byte_arrives_over_bad_paths() {
    let wrong: Vec<_> = (0..60).filter_map(|s| simulate(s, 8).err()).collect();
    assert!(wrong.is_empty(), "{} of 60:\n{}", wrong.len(), wrong.join("\n"));
}

/// A peer that knows roughly where the connection is and sends anything at all there: nothing
/// panics, nothing grows, and each frame gets at most a few answers.
#[test]
fn a_hostile_peer_gets_nowhere() {
    for seed in 1..=300u64 {
        let mut r = Rand(seed * 7919);
        let (mut s, c) = server();
        let l = s.tcp_listen(80).unwrap();
        let b = Shared::new(8192, 8192);
        let ts = r.below(2) == 0;
        let o = tcp::Options {
            mss: Some(r.below(3000) as u16),
            window_scale: (r.below(2) == 0).then_some(r.below(15) as u8),
            sack_permitted: r.below(2) == 0,
            timestamps: ts.then_some((1, 0)),
            ..Default::default()
        };
        let (id, port, nxt) = connected(&mut s, c, IP_B, &o, &b);
        let mut now = T0;
        for _ in 0..400 {
            let near = |r: &mut Rand, x: u32| match r.below(8) {
                0..=4 => x,
                5 => x.wrapping_add(r.below(20_000) as u32),
                6 => x.wrapping_sub(r.below(20_000) as u32),
                _ => r.below(1 << 32) as u32,
            };
            let seen = s.tcp.conns.get(&id).map_or(5001, |_| 5001 + (r.below(9000) as u32));
            let flags = match r.below(10) {
                0..=6 => ACK,
                7 => ACK | FIN,
                8 => r.below(64) as u8,
                _ => ACK | tcp::flag::PSH,
            };
            let mut opt = tcp::Options::default();
            if ts {
                opt.timestamps = Some((near(&mut r, 5), r.below(1 << 32) as u32));
            }
            opt.sack_len = r.below(4) as usize;
            for i in 0..opt.sack_len {
                opt.sack[i] =
                    (near(&mut r, nxt.wrapping_add(100)), near(&mut r, nxt.wrapping_add(5000)));
            }
            let acked = nxt.wrapping_add(r.below(9000) as u32);
            let data = std::vec![9u8; [0, 0, 1, 700, 1400][r.below(5) as usize]];
            let to = if r.below(9) == 0 { 80 } else { port };
            let f = from(
                (IP_B, 80),
                (IP_A, to),
                near(&mut r, seen),
                near(&mut r, acked),
                flags,
                [0, 1, 500, 65535][r.below(4) as usize],
                &opt,
                &data,
            );
            s.receive(c, &f, now);
            match r.below(20) {
                0 => {
                    b.write(&[3; 3000]);
                    s.tcp_ready(id, now);
                }
                1 => {
                    b.read();
                    s.tcp_ready(id, now);
                }
                2 if r.below(20) == 0 => s.tcp_shutdown(id, now),
                3 if r.below(20) == 0 => s.tcp_release(id, false, now),
                4 => {
                    if let Some(x) = s.tcp_accept(l) {
                        s.tcp_attach(0, x, Shared::new(99, 99).boxed(), now).unwrap();
                    }
                }
                _ => {}
            }
            let mut answers = 0;
            while s.transmit().is_some() {
                answers += 1;
            }
            assert!(answers < 200, "seed {seed}: {answers} answers to one frame");
            while s.event().is_some() {}
            now = now + Duration::ms(r.below(300));
            let next = s.poll(now);
            assert!(next.is_none_or(|n| n > now), "seed {seed}: a timer already due");
        }
    }
}

mod lives_tests;
