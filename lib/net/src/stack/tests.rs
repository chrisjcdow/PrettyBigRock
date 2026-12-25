// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The stack's tests: one stack fed frames built by hand, and two stacks joined by a simulated
//! wire.

use super::*;
use crate::checksum::{Sum, pseudo};
use crate::wire::{arp, icmp, icmpv6, ipv4, ipv6, protocol, udp};

const MAC_A: Mac = Mac([0x52, 0x54, 0, 0, 0, 0xa]);
const MAC_B: Mac = Mac([0x52, 0x54, 0, 0, 0, 0xb]);
const MAC_R: Mac = Mac([0x02, 0x50, 0x42, 0x52, 0, 1]);
const IP_A: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 100);
const IP_B: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 101);
const IP_R: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 1);
const LL_A: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0xa);
const LL_B: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0xb);
const T0: Time = Time(1_000_000_000);

fn config(addr: Ipv4Addr) -> Ipv4Config {
    Ipv4Config { addr, prefix_len: 24, router: Some(IP_R) }
}

/// A stack with one card that is up, with `ip` and the link-local `ll`.
fn stack(seed: u8, mac: Mac, ip: Ipv4Addr, ll: Ipv6Addr) -> (Stack, CardId) {
    let mut s = Stack::new([seed; 32]);
    let c = s.add_card(mac, 1500);
    s.set_link_static(c, Some(config(ip)));
    s.add_ipv6(
        c,
        Ipv6Address { addr: ll, prefix_len: 64, state: AddressState::Preferred, temporary: false },
    );
    (s, c)
}

fn drain(s: &mut Stack) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    while let Some((_, f)) = s.transmit() {
        out.push(f);
    }
    out
}

fn events(s: &mut Stack) -> Vec<Event> {
    let mut out = Vec::new();
    while let Some(e) = s.event() {
        out.push(e);
    }
    out
}

/// An Ethernet frame carrying an IPv4 packet.
fn frame_v4(dst_mac: Mac, src: Ipv4Addr, dst: Ipv4Addr, proto: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::new();
    ethernet::write_header(&mut f, dst_mac, MAC_R, ethernet::ethertype::IPV4);
    let h = ipv4::Header {
        src,
        dst,
        protocol: proto,
        ttl: 64,
        ident: 1,
        dont_fragment: false,
        payload_len: payload.len(),
    };
    ipv4::write(&mut f, &h);
    f.extend_from_slice(payload);
    f
}

fn udp_v4(src: Ipv4Addr, dst: Ipv4Addr, sport: u16, dport: u16, data: &[u8]) -> Vec<u8> {
    let mut d = Vec::new();
    let len = udp::HEADER + data.len();
    udp::write(&mut d, sport, dport, data, pseudo(src.into(), dst.into(), protocol::UDP, len));
    d
}

fn echo_v4(reply: bool, ident: u16, seq: u16) -> Vec<u8> {
    let mut m = Vec::new();
    icmp::write_echo(&mut m, reply, ident, seq, b"abc");
    m
}

/// Reads a frame we sent as IPv4: (Ethernet destination, packet).
fn sent_v4(f: &[u8]) -> (Mac, ipv4::Packet<'_>) {
    let e = ethernet::parse(f).expect("an Ethernet frame");
    assert_eq!(e.ethertype, ethernet::ethertype::IPV4);
    (e.dst, ipv4::parse(e.payload).expect("a valid IPv4 packet"))
}

fn arp_reply(from_mac: Mac, from_ip: Ipv4Addr, to_mac: Mac, to_ip: Ipv4Addr) -> Vec<u8> {
    let mut f = Vec::new();
    ethernet::write_header(&mut f, to_mac, from_mac, ethernet::ethertype::ARP);
    arp::write(
        &mut f,
        &arp::Arp {
            op: arp::REPLY,
            sender_mac: from_mac,
            sender_ip: from_ip,
            target_mac: to_mac,
            target_ip: to_ip,
        },
    );
    f
}

// ---- ARP

#[test]
fn answers_arp_requests_for_its_address_only() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let ask = |target| {
        let mut f = Vec::new();
        ethernet::write_header(&mut f, Mac::BROADCAST, MAC_R, ethernet::ethertype::ARP);
        arp::write(
            &mut f,
            &arp::Arp {
                op: arp::REQUEST,
                sender_mac: MAC_R,
                sender_ip: IP_R,
                target_mac: Mac([0; 6]),
                target_ip: target,
            },
        );
        f
    };
    s.receive(c, &ask(IP_A), T0);
    let out = drain(&mut s);
    assert_eq!(out.len(), 1);
    let e = ethernet::parse(&out[0]).unwrap();
    assert_eq!((e.dst, e.src), (MAC_R, MAC_A));
    let a = arp::parse(e.payload).unwrap();
    assert_eq!((a.op, a.sender_ip, a.sender_mac, a.target_ip), (arp::REPLY, IP_A, MAC_A, IP_R));
    // Someone else's address: no answer.
    s.receive(c, &ask(IP_B), T0);
    assert!(drain(&mut s).is_empty());
}

#[test]
fn a_ping_waits_for_arp_then_goes_and_is_answered() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let id = s.ping(IP_R.into(), Duration::secs(2), T0).unwrap();
    // First an ARP request, by broadcast.
    let out = drain(&mut s);
    assert_eq!(out.len(), 1);
    let e = ethernet::parse(&out[0]).unwrap();
    assert_eq!((e.dst, e.ethertype), (Mac::BROADCAST, ethernet::ethertype::ARP));
    assert_eq!(arp::parse(e.payload).unwrap().target_ip, IP_R);
    // The answer lets the waiting ping out, to the router's address.
    s.receive(c, &arp_reply(MAC_R, IP_R, MAC_A, IP_A), T0 + Duration::ms(1));
    let out = drain(&mut s);
    assert_eq!(out.len(), 1);
    let (dst, p) = sent_v4(&out[0]);
    assert_eq!((dst, p.src, p.dst, p.protocol), (MAC_R, IP_A, IP_R, protocol::ICMP));
    let icmp::Message::Echo { reply: false, ident, seq, .. } = icmp::parse(p.payload).unwrap()
    else {
        panic!("not an echo request")
    };
    // The reply comes back 5 ms later.
    let reply = frame_v4(MAC_A, IP_R, IP_A, protocol::ICMP, &echo_v4(true, ident, seq));
    s.receive(c, &reply, T0 + Duration::ms(5));
    assert_eq!(events(&mut s), [Event::Ping { id, result: Ok(Duration::ms(5)) }]);
}

#[test]
fn pings_time_out_and_arp_gives_up_after_three_tries() {
    let (mut s, _) = stack(1, MAC_A, IP_A, LL_A);
    let id = s.ping(IP_R.into(), Duration::secs(2), T0).unwrap();
    assert_eq!(drain(&mut s).len(), 1);
    let mut asked = 1;
    let mut now = T0;
    while let Some(next) = s.poll(now) {
        now = next;
        asked += drain(&mut s).len();
        if now > T0 + Duration::secs(10) {
            break;
        }
    }
    assert_eq!(asked, 3, "ARP asks three times");
    assert_eq!(events(&mut s), [Event::Ping { id, result: Err(Error::TimedOut) }]);
    assert_eq!(s.poll(now), None, "nothing left waiting");
}

#[test]
fn answers_pings_but_not_broadcast_ones() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    s.receive(c, &arp_reply(MAC_R, IP_R, MAC_A, IP_A), T0); // not asked: not cached
    assert!(drain(&mut s).is_empty());
    let ping = frame_v4(MAC_A, IP_R, IP_A, protocol::ICMP, &echo_v4(false, 7, 9));
    s.receive(c, &ping, T0);
    // We ask for the router's address first (we never cached it), then answer.
    let out = drain(&mut s);
    assert_eq!(out.len(), 1);
    s.receive(c, &arp_reply(MAC_R, IP_R, MAC_A, IP_A), T0);
    let out = drain(&mut s);
    let (_, p) = sent_v4(&out[0]);
    assert_eq!(
        icmp::parse(p.payload).unwrap(),
        icmp::Message::Echo { reply: true, ident: 7, seq: 9, data: b"abc" }
    );
    // To the broadcast address: no answer.
    let ping =
        frame_v4(Mac::BROADCAST, IP_R, Ipv4Addr::BROADCAST, protocol::ICMP, &echo_v4(false, 7, 10));
    s.receive(c, &ping, T0);
    assert!(drain(&mut s).is_empty());
}

#[test]
fn refuses_martians_and_unicast_in_broadcast_frames() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let before = s.counters().discarded;
    // From our own address.
    s.receive(c, &frame_v4(MAC_A, IP_A, IP_A, protocol::ICMP, &echo_v4(false, 1, 1)), T0);
    // From loopback, and from 0.0.0.0.
    let lo = Ipv4Addr::new(127, 0, 0, 1);
    s.receive(c, &frame_v4(MAC_A, lo, IP_A, protocol::ICMP, &echo_v4(false, 1, 1)), T0);
    s.receive(
        c,
        &frame_v4(MAC_A, Ipv4Addr::UNSPECIFIED, IP_A, protocol::ICMP, &echo_v4(false, 1, 1)),
        T0,
    );
    let after = s.counters().discarded;
    assert_eq!(after[Discard::Martian as usize] - before[Discard::Martian as usize], 3);
    // Our unicast address in a broadcast frame.
    s.receive(c, &frame_v4(Mac::BROADCAST, IP_R, IP_A, protocol::ICMP, &echo_v4(false, 1, 1)), T0);
    // Another machine's address, in a frame for us.
    s.receive(c, &frame_v4(MAC_A, IP_R, IP_B, protocol::ICMP, &echo_v4(false, 1, 1)), T0);
    let last = s.counters().discarded;
    assert_eq!(last[Discard::NotForUs as usize] - after[Discard::NotForUs as usize], 2);
    assert!(drain(&mut s).is_empty());
}

#[test]
fn the_strong_host_model_keeps_cards_apart() {
    let (mut s, c0) = stack(1, MAC_A, IP_A, LL_A);
    let c1 = s.add_card(MAC_B, 1500);
    let other = Ipv4Config { addr: Ipv4Addr::new(10, 0, 0, 5), prefix_len: 24, router: None };
    s.set_link_static(c1, Some(other));
    // A ping for card 1's address arriving on card 0.
    let ping =
        frame_v4(MAC_A, IP_R, Ipv4Addr::new(10, 0, 0, 5), protocol::ICMP, &echo_v4(false, 1, 1));
    s.receive(c0, &ping, T0);
    assert!(drain(&mut s).is_empty());
    assert_eq!(s.counters().discarded[Discard::NotForUs as usize], 1);
}

// ---- UDP and ICMP errors

#[test]
fn udp_datagrams_reach_their_socket() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let sock = s.udp_open(5353).unwrap();
    assert_eq!(s.udp_open(5353), Err(Error::PortInUse));
    for n in 0..3u8 {
        let d = udp_v4(IP_R, IP_A, 53, 5353, &[n; 4]);
        s.receive(c, &frame_v4(MAC_A, IP_R, IP_A, protocol::UDP, &d), T0);
    }
    // One event however many arrive, until they're read.
    assert_eq!(events(&mut s), [Event::UdpReadable(sock)]);
    for n in 0..3u8 {
        let d = s.udp_receive(sock).unwrap();
        assert_eq!((d.from, d.port, d.to, d.card), (IP_R.into(), 53, IP_A.into(), c));
        assert_eq!(d.data, [n; 4]);
    }
    assert_eq!(s.udp_receive(sock), None);
    let d = udp_v4(IP_R, IP_A, 53, 5353, b"again");
    s.receive(c, &frame_v4(MAC_A, IP_R, IP_A, protocol::UDP, &d), T0);
    assert_eq!(events(&mut s), [Event::UdpReadable(sock)]);
}

#[test]
fn closed_ports_get_port_unreachable_at_most_ten_a_second() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    // Learn the router's address first, so the errors go straight out.
    s.ping(IP_R.into(), Duration::secs(1), T0).unwrap();
    drain(&mut s);
    s.receive(c, &arp_reply(MAC_R, IP_R, MAC_A, IP_A), T0);
    drain(&mut s);
    for i in 0..30u16 {
        let d = udp_v4(IP_R, IP_A, 1000 + i, 9, b"x");
        s.receive(c, &frame_v4(MAC_A, IP_R, IP_A, protocol::UDP, &d), T0);
    }
    let out = drain(&mut s);
    assert_eq!(out.len(), 10);
    let (_, p) = sent_v4(&out[0]);
    let icmp::Message::Error { kind, code, quoted, .. } = icmp::parse(p.payload).unwrap() else {
        panic!("not an error")
    };
    assert_eq!((kind, code), (icmp::kind::UNREACHABLE, icmp::unreachable::PORT));
    assert_eq!((quoted.src, quoted.dst, quoted.protocol), (IP_R, IP_A, protocol::UDP));
    assert!(events(&mut s).contains(&Event::Limit(Limit::IcmpRate)));
    // A second later there is room for ten more.
    for i in 0..30u16 {
        let d = udp_v4(IP_R, IP_A, 2000 + i, 9, b"x");
        s.receive(c, &frame_v4(MAC_A, IP_R, IP_A, protocol::UDP, &d), T0 + Duration::secs(1));
    }
    assert_eq!(drain(&mut s).len(), 10);
}

#[test]
fn broadcast_datagrams_to_closed_ports_get_no_error() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let d = udp_v4(IP_R, Ipv4Addr::BROADCAST, 67, 9, b"x");
    s.receive(c, &frame_v4(Mac::BROADCAST, IP_R, Ipv4Addr::BROADCAST, protocol::UDP, &d), T0);
    assert!(drain(&mut s).is_empty());
}

#[test]
fn icmp_errors_reach_the_socket_and_teach_the_path_mtu() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let sock = s.udp_open(4000).unwrap();
    let far = Ipv4Addr::new(203, 0, 113, 9);
    s.udp_send(sock, far.into(), 53, b"q", None, T0).unwrap();
    // What we sent, quoted back.
    let sent = {
        let mut p = Vec::new();
        let d = udp_v4(IP_A, far, 4000, 53, b"q");
        let h = ipv4::Header {
            src: IP_A,
            dst: far,
            protocol: protocol::UDP,
            ttl: 64,
            ident: 3,
            dont_fragment: false,
            payload_len: d.len(),
        };
        ipv4::write(&mut p, &h);
        p.extend_from_slice(&d);
        p
    };
    let mut e = Vec::new();
    icmp::write_error(&mut e, icmp::kind::UNREACHABLE, icmp::unreachable::PORT, 0, &sent);
    s.receive(c, &frame_v4(MAC_A, IP_R, IP_A, protocol::ICMP, &e), T0);
    assert_eq!(
        events(&mut s),
        [Event::UdpError { socket: sock, to: far.into(), error: Error::Unreachable }]
    );
    // "Fragmentation needed" with an MTU of 1400; a ridiculous 68 is raised to the floor.
    let mut e = Vec::new();
    icmp::write_error(&mut e, 3, 4, 1400, &sent);
    s.receive(c, &frame_v4(MAC_A, IP_R, IP_A, protocol::ICMP, &e), T0);
    assert_eq!(s.path_mtu_datagrams.get(&far.into()).map(|m| m.0), Some(1400));
    let mut e = Vec::new();
    icmp::write_error(&mut e, 3, 4, 68, &sent);
    s.receive(c, &frame_v4(MAC_A, IP_R, IP_A, protocol::ICMP, &e), T0);
    assert_eq!(s.path_mtu_datagrams.get(&far.into()).map(|m| m.0), Some(552));
    // An error about a packet someone else sent is refused.
    let mut forged = sent.clone();
    forged[12..16].copy_from_slice(&IP_B.octets());
    let mut e = Vec::new();
    icmp::write_error(&mut e, 3, 3, 0, &forged);
    s.receive(c, &frame_v4(MAC_A, IP_R, IP_A, protocol::ICMP, &e), T0);
    assert!(events(&mut s).is_empty());
    // The path MTU is forgotten after ten minutes.
    s.poll(T0 + Duration::secs(601));
    assert!(s.path_mtu.is_empty());
}

// ---- two stacks on one wire

/// Two stacks joined by a wire that delivers everything, in order.
struct Wire {
    a: Stack,
    b: Stack,
    ca: CardId,
    cb: CardId,
    now: Time,
    /// Frames that crossed, for looking at.
    crossed: usize,
}

impl Wire {
    fn new() -> Wire {
        let (a, ca) = stack(1, MAC_A, IP_A, LL_A);
        let (b, cb) = stack(2, MAC_B, IP_B, LL_B);
        Wire { a, b, ca, cb, now: T0, crossed: 0 }
    }

    /// Moves frames until neither side has any to send.
    fn settle(&mut self) {
        for _ in 0..1000 {
            let mut moved = false;
            while let Some((_, f)) = self.a.transmit() {
                self.b.receive(self.cb, &f, self.now);
                self.crossed += 1;
                moved = true;
            }
            while let Some((_, f)) = self.b.transmit() {
                self.a.receive(self.ca, &f, self.now);
                self.crossed += 1;
                moved = true;
            }
            if !moved {
                return;
            }
        }
        panic!("the stacks never went quiet");
    }
}

#[test]
fn two_stacks_ping_each_other_over_ipv4_and_ipv6() {
    let mut w = Wire::new();
    let id = w.a.ping(IP_B.into(), Duration::secs(1), w.now).unwrap();
    w.settle();
    assert!(matches!(&events(&mut w.a)[..], [Event::Ping { id: i, result: Ok(_) }] if *i == id));
    // ARP request and reply, echo request; B asks for A's address (it didn't cache it, as
    // it hadn't asked), A answers, then the echo reply.
    assert_eq!(w.crossed, 6);
    let id = w.a.ping(LL_B.into(), Duration::secs(1), w.now).unwrap();
    w.settle();
    assert!(matches!(&events(&mut w.a)[..], [Event::Ping { id: i, result: Ok(_) }] if *i == id));
}

#[test]
fn a_large_udp_datagram_goes_in_fragments_and_comes_back_whole() {
    let mut w = Wire::new();
    let data: Vec<u8> = (0..20000u32).map(|i| (i % 251) as u8).collect();
    for to in [IpAddr::V4(IP_B), IpAddr::V6(LL_B)] {
        let sa = w.a.udp_open(0).unwrap();
        let port_b = if to.is_ipv4() { 7000 } else { 7001 };
        let sb = w.b.udp_open(port_b).unwrap();
        assert!(super::udp::MAX_DATAGRAM >= data.len());
        w.a.udp_send(sa, to, port_b, &data, None, w.now).unwrap();
        w.settle();
        assert_eq!(events(&mut w.b), [Event::UdpReadable(sb)]);
        let d = w.b.udp_receive(sb).unwrap();
        assert_eq!(d.data, data);
        assert_eq!(d.port, w.a.udp_port(sa).unwrap());
        assert_eq!(w.b.reassembly.held(), 0);
    }
}

#[test]
fn ports_the_stack_chooses_are_dynamic_and_differ() {
    let (mut s, _) = stack(1, MAC_A, IP_A, LL_A);
    let ids: Vec<UdpId> = (0..50).map(|_| s.udp_open(0).unwrap()).collect();
    let ports: Vec<u16> = ids.iter().map(|i| s.udp_port(*i).unwrap()).collect();
    assert!(ports.iter().all(|p| *p >= 49152));
    let mut sorted = ports.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), 50);
    // Not simply counting up.
    assert!(ports.windows(2).any(|w| w[1] != w[0].wrapping_add(1)));
}

// ---- reassembly

/// IPv4 fragments of a UDP datagram to A: (offset, more, bytes of the UDP part).
fn fragment_v4(ident: u16, offset: usize, more: bool, piece: &[u8]) -> Vec<u8> {
    let mut f = frame_v4(MAC_A, IP_R, IP_A, protocol::UDP, piece);
    let flags = (if more { 0x2000u16 } else { 0 }) | (offset / 8) as u16;
    f[14 + 4..14 + 6].copy_from_slice(&ident.to_be_bytes());
    f[14 + 6..14 + 8].copy_from_slice(&flags.to_be_bytes());
    f[14 + 10] = 0;
    f[14 + 11] = 0;
    let c = Sum::new().add_bytes(&f[14..34]).finish();
    f[14 + 10..14 + 12].copy_from_slice(&c.to_be_bytes());
    f
}

#[test]
fn fragments_in_any_order_make_the_datagram() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let sock = s.udp_open(7000).unwrap();
    let d = udp_v4(IP_R, IP_A, 53, 7000, &[0x5a; 100]);
    let pieces = [(64, false), (0, true), (32, true)];
    for (off, more) in pieces {
        let end = if more { off + 32 } else { d.len() };
        s.receive(c, &fragment_v4(9, off, more, &d[off..end]), T0);
    }
    assert_eq!(s.udp_receive(sock).unwrap().data, [0x5a; 100]);
    assert_eq!(s.reassembly.held(), 0);
}

#[test]
fn overlapping_fragments_abandon_the_packet() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let sock = s.udp_open(7000).unwrap();
    let d = udp_v4(IP_R, IP_A, 53, 7000, &[1; 56]);
    s.receive(c, &fragment_v4(9, 0, true, &d[..32]), T0);
    // An exact repeat is ignored.
    s.receive(c, &fragment_v4(9, 0, true, &d[..32]), T0);
    assert!(s.reassembly.held() > 0);
    // A piece overlapping the first: everything goes.
    s.receive(c, &fragment_v4(9, 24, false, &d[24..]), T0);
    assert_eq!(s.reassembly.held(), 0);
    s.receive(c, &fragment_v4(9, 32, false, &d[32..]), T0);
    assert_eq!(s.udp_receive(sock), None);
}

#[test]
fn reassembly_is_bounded_in_packets_and_memory() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    // Pieces far into a packet cost what they hold: two at 60 KiB fill one sender's 128 KiB, and
    // four the 256 KiB there are. The oldest make room for the newest.
    let piece = [0u8; 8];
    let from = |f: Vec<u8>, i: u8| from_sender(f, Ipv4Addr::new(10, 0, 0, i));
    for i in 0..8u16 {
        s.receive(c, &fragment_v4(100 + i, 60000, true, &piece), T0 + Duration::ms(i.into()));
    }
    assert_eq!(s.reassembly.held(), 2 * 60008);
    for i in 0..8u8 {
        s.receive(c, &from(fragment_v4(100, 60000, true, &piece), i), T0 + Duration::ms(9));
    }
    assert!(s.reassembly.held() <= reassembly::MAX_BYTES);
    assert_eq!(s.reassembly.held(), 4 * 60008);
    assert!(events(&mut s).contains(&Event::Limit(Limit::Fragments)));
    // And at most 16 packets from one sender, and 64 in all, however small.
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    for i in 0..100u16 {
        s.receive(c, &fragment_v4(i, 8, true, &piece), T0);
    }
    assert_eq!(s.reassembly.packets(), reassembly::MAX_PACKETS_EACH);
    for i in 0..100u8 {
        s.receive(c, &from(fragment_v4(1, 8, true, &piece), i), T0);
    }
    assert_eq!(s.reassembly.packets(), reassembly::MAX_PACKETS);
}

/// A packet in no end of pieces is given up: each new piece is compared with all the rest.
#[test]
fn a_packet_has_only_so_many_pieces() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    for i in 1..=reassembly::MAX_PIECES {
        s.receive(c, &fragment_v4(9, i * 16, true, &[0; 8]), T0);
    }
    assert_eq!(s.reassembly.packets(), 1);
    s.receive(c, &fragment_v4(9, 16 * 200, true, &[0; 8]), T0);
    assert_eq!(s.reassembly.packets(), 0);
}

/// `f`, an IPv4 frame, as if `src` had sent it (its header's checksum put right).
fn from_sender(mut f: Vec<u8>, src: Ipv4Addr) -> Vec<u8> {
    f[14 + 12..14 + 16].copy_from_slice(&src.octets());
    f[14 + 10..14 + 12].fill(0);
    let k = Sum::new().add_bytes(&f[14..34]).finish();
    f[14 + 10..14 + 12].copy_from_slice(&k.to_be_bytes());
    f
}

#[test]
fn unfinished_packets_expire_with_time_exceeded_when_the_first_piece_came() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let d = udp_v4(IP_R, IP_A, 53, 7000, &[1; 56]);
    s.receive(c, &fragment_v4(9, 0, true, &d[..32]), T0);
    s.receive(c, &fragment_v4(10, 32, false, &d[32..]), T0); // no first piece
    s.receive(c, &arp_reply(MAC_R, IP_R, MAC_A, IP_A), T0);
    assert_eq!(s.poll(T0), Some(T0 + reassembly::TIMEOUT));
    s.poll(T0 + reassembly::TIMEOUT);
    assert_eq!(s.reassembly.held(), 0);
    // One error, for the packet whose first piece came; it waits on ARP for the router.
    let out = drain(&mut s);
    assert_eq!(out.len(), 1);
    assert_eq!(ethernet::parse(&out[0]).unwrap().ethertype, ethernet::ethertype::ARP);
    s.receive(c, &arp_reply(MAC_R, IP_R, MAC_A, IP_A), T0 + reassembly::TIMEOUT);
    let out = drain(&mut s);
    let (_, p) = sent_v4(&out[0]);
    let icmp::Message::Error { kind, code, .. } = icmp::parse(p.payload).unwrap() else {
        panic!("not an error")
    };
    assert_eq!((kind, code), (icmp::kind::TIME_EXCEEDED, 1));
}

// ---- IPv6 neighbour discovery

fn frame_v6(
    dst_mac: Mac,
    src: Ipv6Addr,
    dst: Ipv6Addr,
    next: u8,
    hop: u8,
    payload: &[u8],
) -> Vec<u8> {
    let mut f = Vec::new();
    ethernet::write_header(&mut f, dst_mac, MAC_R, ethernet::ethertype::IPV6);
    let h = ipv6::Header {
        src,
        dst,
        next_header: next,
        hop_limit: hop,
        payload_len: payload.len(),
        router_alert: false,
    };
    ipv6::write(&mut f, &h);
    f.extend_from_slice(payload);
    f
}

#[test]
fn answers_neighbour_solicitations_and_defends_its_addresses() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let sn = icmpv6::solicited_node(LL_A);
    let mut m = Vec::new();
    icmpv6::write_solicitation(&mut m, LL_B, sn, LL_A, Some(MAC_R));
    s.receive(c, &frame_v6(Mac::for_ipv6_multicast(sn), LL_B, sn, protocol::ICMPV6, 255, &m), T0);
    let out = drain(&mut s);
    assert_eq!(out.len(), 1);
    let e = ethernet::parse(&out[0]).unwrap();
    assert_eq!(e.dst, MAC_R);
    let p = ipv6::parse(e.payload).unwrap();
    assert_eq!((p.src, p.dst, p.hop_limit), (LL_A, LL_B, 255));
    assert_eq!(
        icmpv6::parse(p.payload, p.src, p.dst, 255).unwrap(),
        icmpv6::Message::NeighbourAdvertisement {
            target: LL_A,
            target_mac: Some(MAC_A),
            router: false,
            solicited: true,
            override_: true,
        }
    );
    // Someone checking whether our address is free (from `::`): told it isn't, to all.
    let mut m = Vec::new();
    icmpv6::write_solicitation(&mut m, Ipv6Addr::UNSPECIFIED, sn, LL_A, None);
    s.receive(
        c,
        &frame_v6(
            Mac::for_ipv6_multicast(sn),
            Ipv6Addr::UNSPECIFIED,
            sn,
            protocol::ICMPV6,
            255,
            &m,
        ),
        T0,
    );
    let out = drain(&mut s);
    let p = ipv6::parse(ethernet::parse(&out[0]).unwrap().payload).unwrap();
    assert_eq!(p.dst, ip::ALL_NODES);
    // Through a router (hop limit 254): ignored.
    let mut m = Vec::new();
    icmpv6::write_solicitation(&mut m, LL_B, sn, LL_A, Some(MAC_R));
    s.receive(c, &frame_v6(Mac::for_ipv6_multicast(sn), LL_B, sn, protocol::ICMPV6, 254, &m), T0);
    assert!(drain(&mut s).is_empty());
}

#[test]
fn unknown_next_headers_get_a_parameter_problem() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    s.receive(c, &frame_v6(MAC_A, LL_B, LL_A, 253, 64, &[0; 8]), T0);
    // It waits for neighbour discovery of LL_B; answer it.
    let out = drain(&mut s);
    assert_eq!(out.len(), 1);
    let mut na = Vec::new();
    icmpv6::write_advertisement(&mut na, LL_B, LL_A, LL_B, MAC_R, true);
    s.receive(c, &frame_v6(MAC_A, LL_B, LL_A, protocol::ICMPV6, 255, &na), T0);
    let out = drain(&mut s);
    let p = ipv6::parse(ethernet::parse(&out[0]).unwrap().payload).unwrap();
    let icmpv6::Message::Error { kind, code, value, .. } =
        icmpv6::parse(p.payload, p.src, p.dst, p.hop_limit).unwrap()
    else {
        panic!("not an error")
    };
    assert_eq!((kind, code, value), (icmpv6::kind::PARAMETER_PROBLEM, 1, 6));
}

#[test]
fn the_neighbour_cache_is_bounded() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    s.set_ipv4(c, Some(Ipv4Config { addr: IP_A, prefix_len: 16, router: None }));
    let sock = s.udp_open(0).unwrap();
    for i in 0..300u16 {
        let to = Ipv4Addr::new(192, 168, 1 + (i / 200) as u8, (i % 200) as u8 + 1);
        let _ = s.udp_send(sock, to.into(), 9, b"x", None, T0);
    }
    assert!(s.card(CardId(0)).neighbours.len() <= neighbour::MAX_ENTRIES);
    assert!(events(&mut s).contains(&Event::Limit(Limit::Neighbours)));
}

// ---- DHCP

use crate::wire::dhcp;

/// What a client message we sent says: its type, transaction ID, `ciaddr`, the IP and Ethernet
/// addresses it went to, and its options by code.
struct Sent {
    kind: u8,
    xid: u32,
    ciaddr: Ipv4Addr,
    ip_src: Ipv4Addr,
    ip_dst: Ipv4Addr,
    eth_dst: Mac,
    options: std::collections::BTreeMap<u8, Vec<u8>>,
}

fn sent_dhcp(f: &[u8]) -> Option<Sent> {
    let e = ethernet::parse(f).ok()?;
    if e.ethertype != ethernet::ethertype::IPV4 {
        return None;
    }
    let p = ipv4::parse(e.payload).ok()?;
    let ps = pseudo(p.src.into(), p.dst.into(), protocol::UDP, p.payload.len());
    let d = udp::parse(p.payload, ps, false).ok()?;
    if (d.src_port, d.dst_port) != (68, 67) {
        return None;
    }
    let m = d.payload;
    assert_eq!(&m[236..240], &[99, 130, 83, 99]);
    let mut options = std::collections::BTreeMap::new();
    let mut o = &m[240..];
    while let [code, rest @ ..] = o {
        if *code == 255 {
            break;
        }
        if *code == 0 {
            o = rest;
            continue;
        }
        let len = usize::from(rest[0]);
        options.insert(*code, rest[1..1 + len].to_vec());
        o = &rest[1 + len..];
    }
    Some(Sent {
        kind: options[&53][0],
        xid: u32::from_be_bytes([m[4], m[5], m[6], m[7]]),
        ciaddr: Ipv4Addr::new(m[12], m[13], m[14], m[15]),
        ip_src: p.src,
        ip_dst: p.dst,
        eth_dst: e.dst,
        options,
    })
}

const SERVER: Ipv4Addr = IP_R;
const OFFERED: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 150);

/// A server's answer, broadcast, with the usual options and a lease of `lease` seconds.
fn dhcp_reply(kind: u8, xid: u32, yiaddr: Ipv4Addr, lease: u32) -> Vec<u8> {
    let mut o = Vec::from([53, 1, kind, 54, 4]);
    o.extend_from_slice(&SERVER.octets());
    o.extend_from_slice(&[1, 4, 255, 255, 255, 0, 3, 4]);
    o.extend_from_slice(&IP_R.octets());
    o.extend_from_slice(&[6, 8, 192, 168, 77, 1, 1, 1, 1, 1, 42, 4, 192, 168, 77, 1]);
    o.extend_from_slice(&[15, 8]);
    o.extend_from_slice(b"test.pbr");
    o.extend_from_slice(&[51, 4]);
    o.extend_from_slice(&lease.to_be_bytes());
    let mut m = Vec::new();
    dhcp::write_reply(&mut m, xid, MAC_A, yiaddr, &o);
    let d = udp_v4(SERVER, Ipv4Addr::BROADCAST, 67, 68, &m);
    frame_v4(Mac::BROADCAST, SERVER, Ipv4Addr::BROADCAST, protocol::UDP, &d)
}

/// A stack with one card whose link has just come up (so DHCP has started).
fn dhcp_stack() -> (Stack, CardId) {
    let mut s = Stack::new([7; 32]);
    let c = s.add_card(MAC_A, 1500);
    s.set_link(c, true, T0);
    (s, c)
}

/// Runs the stack's timers from `from` up to `until`, collecting what it sends.
fn run_until(s: &mut Stack, from: Time, until: Time) -> (Vec<Vec<u8>>, Time) {
    let mut now = from;
    let mut out = drain(s);
    let mut turns = 0;
    while let Some(next) = s.poll(now) {
        turns += 1;
        assert!(turns < 100_000, "a timer that never clears, due at {next:?}");
        if next > until {
            break;
        }
        now = next.max(now);
        s.poll(now);
        out.extend(drain(s));
    }
    (out, now)
}

fn arps(out: &[Vec<u8>]) -> Vec<arp::Arp> {
    out.iter()
        .filter_map(|f| ethernet::parse(f).ok().filter(|e| e.ethertype == ethernet::ethertype::ARP))
        .map(|e| arp::parse(e.payload).unwrap())
        .collect()
}

/// Takes a fresh stack through DISCOVER, OFFER, REQUEST, ACK and the ARP probes to a lease.
fn leased() -> (Stack, CardId, Time) {
    let (mut s, c) = dhcp_stack();
    let out = drain(&mut s);
    let d = sent_dhcp(&out[0]).expect("a DISCOVER");
    assert_eq!(d.kind, dhcp::kind::DISCOVER);
    s.receive(c, &dhcp_reply(dhcp::kind::OFFER, d.xid, OFFERED, 3600), T0);
    let r = sent_dhcp(&drain(&mut s)[0]).expect("a REQUEST");
    assert_eq!(r.kind, dhcp::kind::REQUEST);
    assert_eq!(r.options[&50], OFFERED.octets());
    assert_eq!(r.options[&54], SERVER.octets());
    s.receive(c, &dhcp_reply(dhcp::kind::ACK, r.xid, OFFERED, 3600), T0);
    assert!(s.ipv4(c).is_none(), "not used before probing");
    let (out, now) = run_until(&mut s, T0, T0 + Duration::secs(20));
    // Three probes from 0.0.0.0, then two announcements.
    let a = arps(&out);
    assert_eq!(a.len(), 5);
    assert!(a[..3].iter().all(|a| a.sender_ip.is_unspecified() && a.target_ip == OFFERED));
    assert!(a[3..].iter().all(|a| a.sender_ip == OFFERED && a.target_ip == OFFERED));
    (s, c, now)
}

#[test]
fn dhcp_gets_an_address_after_probing() {
    let (mut s, c, now) = leased();
    assert!(now >= T0 + Duration::secs(4), "probing takes four to seven seconds");
    assert_eq!(s.ipv4(c), Some(&Ipv4Config { addr: OFFERED, prefix_len: 24, router: Some(IP_R) }));
    let l = s.lease(c).unwrap();
    assert_eq!(l.dns, [IP_R, Ipv4Addr::new(1, 1, 1, 1)]);
    assert_eq!(l.ntp, [IP_R]);
    assert_eq!(l.domain.as_deref(), Some("test.pbr"));
    assert!(events(&mut s).contains(&Event::AddressesChanged(c)));
}

#[test]
fn dhcp_sends_nothing_about_the_machine() {
    let (mut s, _) = dhcp_stack();
    let d = sent_dhcp(&drain(&mut s)[0]).unwrap();
    assert_eq!(
        (d.ip_src, d.ip_dst, d.eth_dst),
        (Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, Mac::BROADCAST)
    );
    // Only the type, the options wanted, and the hardware address as identifier.
    assert_eq!(d.options.keys().copied().collect::<Vec<u8>>(), [53, 55, 61]);
    let mut id = Vec::from([1u8]);
    id.extend_from_slice(&MAC_A.0);
    assert_eq!(d.options[&61], id);
}

#[test]
fn dhcp_discover_backs_off() {
    let (mut s, _) = dhcp_stack();
    let (out, _) = run_until(&mut s, T0, T0 + Duration::secs(200));
    // At 0, about 4, 12, 28, 60, 124 and 188 seconds.
    assert_eq!(out.iter().filter(|f| sent_dhcp(f).is_some()).count(), 7);
}

#[test]
fn dhcp_declines_an_address_someone_answers_for() {
    let (mut s, c) = dhcp_stack();
    let d = sent_dhcp(&drain(&mut s)[0]).unwrap();
    s.receive(c, &dhcp_reply(dhcp::kind::OFFER, d.xid, OFFERED, 3600), T0);
    let r = sent_dhcp(&drain(&mut s)[0]).unwrap();
    s.receive(c, &dhcp_reply(dhcp::kind::ACK, r.xid, OFFERED, 3600), T0);
    let (_, now) = run_until(&mut s, T0, T0 + Duration::ms(1500));
    // Someone already has it.
    s.receive(c, &arp_reply(MAC_B, OFFERED, Mac::BROADCAST, OFFERED), now);
    let decline = sent_dhcp(&drain(&mut s)[0]).unwrap();
    assert_eq!(decline.kind, dhcp::kind::DECLINE);
    assert_eq!(decline.options[&50], OFFERED.octets());
    assert!(!decline.options.contains_key(&55));
    assert!(s.ipv4(c).is_none());
    // A fresh DISCOVER only after ten seconds.
    let (out, _) = run_until(&mut s, now, now + Duration::ms(9999));
    assert!(out.iter().all(|f| sent_dhcp(f).is_none()));
    let (out, _) = run_until(&mut s, now, now + Duration::secs(11));
    assert!(out.iter().filter_map(|f| sent_dhcp(f)).any(|d| d.kind == dhcp::kind::DISCOVER));
}

#[test]
fn dhcp_renews_at_t1_rebinds_at_t2_and_lets_go_at_the_end() {
    let (mut s, c, now) = leased();
    // At T1 (1800 s) it renews with the server, from our address, once it has the server's
    // hardware address.
    let (out, now) = run_until(&mut s, now, T0 + Duration::secs(1801));
    assert!(out.iter().all(|f| sent_dhcp(f).is_none()));
    assert_eq!(arps(&out).last().map(|a| a.target_ip), Some(SERVER));
    s.receive(c, &arp_reply(MAC_R, IP_R, MAC_A, OFFERED), now);
    let renew = sent_dhcp(&drain(&mut s)[0]).unwrap();
    assert_eq!(
        (renew.kind, renew.ciaddr, renew.ip_dst, renew.eth_dst),
        (dhcp::kind::REQUEST, OFFERED, SERVER, MAC_R)
    );
    assert!(!renew.options.contains_key(&50) && !renew.options.contains_key(&54));
    // Unanswered, it rebinds by broadcast at T2 (3150 s).
    let (out, now) = run_until(&mut s, now, T0 + Duration::secs(3160));
    let rebind = out.iter().rev().find_map(|f| sent_dhcp(f)).unwrap();
    assert_eq!((rebind.ip_dst, rebind.ciaddr), (Ipv4Addr::BROADCAST, OFFERED));
    // An ACK gives another hour.
    s.receive(c, &dhcp_reply(dhcp::kind::ACK, rebind.xid, OFFERED, 3600), now);
    assert!(s.ipv4(c).is_some());
    // With no more answers, the address goes when that lease ends: an hour from when
    // rebinding began, a few seconds before `now`.
    let (_, at) = run_until(&mut s, now, now + Duration::secs(3580));
    assert!(s.ipv4(c).is_some());
    run_until(&mut s, at, now + Duration::secs(3601));
    assert!(s.ipv4(c).is_none());
}

#[test]
fn dhcp_asks_for_the_same_address_after_the_link_returns() {
    let (mut s, c, now) = leased();
    s.set_link(c, false, now);
    let later = now + Duration::secs(5);
    s.set_link(c, true, later);
    let r = sent_dhcp(&drain(&mut s)[0]).unwrap();
    assert_eq!((r.kind, r.ciaddr), (dhcp::kind::REQUEST, Ipv4Addr::UNSPECIFIED));
    assert_eq!(r.options[&50], OFFERED.octets());
    assert!(!r.options.contains_key(&54));
    // A NAK sends it back to the start.
    s.receive(c, &dhcp_reply(dhcp::kind::NAK, r.xid, Ipv4Addr::UNSPECIFIED, 0), later);
    assert!(s.ipv4(c).is_none());
    assert_eq!(sent_dhcp(&drain(&mut s)[0]).unwrap().kind, dhcp::kind::DISCOVER);
}

#[test]
fn dhcp_ignores_answers_to_other_questions() {
    let (mut s, c) = dhcp_stack();
    let d = sent_dhcp(&drain(&mut s)[0]).unwrap();
    s.receive(c, &dhcp_reply(dhcp::kind::OFFER, d.xid ^ 1, OFFERED, 3600), T0);
    assert!(drain(&mut s).is_empty());
    // An ACK when we asked for nothing.
    s.receive(c, &dhcp_reply(dhcp::kind::ACK, d.xid, OFFERED, 3600), T0);
    assert!(drain(&mut s).is_empty());
    assert!(s.ipv4(c).is_none());
    // Apps may not take DHCP's port.
    assert_eq!(s.udp_open(68), Err(Error::PortInUse));
}

#[test]
fn a_second_claim_on_our_address_within_ten_seconds_gives_it_up() {
    let (mut s, c, now) = leased();
    events(&mut s);
    s.receive(c, &arp_reply(MAC_B, OFFERED, Mac::BROADCAST, OFFERED), now);
    // Defended with an announcement.
    let a = arps(&drain(&mut s));
    assert_eq!((a[0].sender_ip, a[0].sender_mac), (OFFERED, MAC_A));
    assert!(s.ipv4(c).is_some());
    s.receive(c, &arp_reply(MAC_B, OFFERED, Mac::BROADCAST, OFFERED), now + Duration::secs(3));
    assert!(s.ipv4(c).is_none());
    assert_eq!(sent_dhcp(&drain(&mut s)[0]).unwrap().kind, dhcp::kind::DISCOVER);
}

// ---- SLAAC and MLD

const LL_R: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0x50, 0x42ff, 0xfe52, 0x1);
const PREFIX: Ipv6Addr = Ipv6Addr::new(0xfd77, 0, 0, 0, 0, 0, 0, 0);
const DNS6: Ipv6Addr = Ipv6Addr::new(0xfd77, 0, 0, 0, 0, 0, 0, 1);

/// A router advertisement from the test router: the prefix fd77::/64 with the given lifetimes,
/// an MTU of 1400 and a DNS server, router lifetime 1800 s.
fn ra_frame(valid: u32, preferred: u32) -> Vec<u8> {
    let mut b = Vec::from([64u8, 0, 0x07, 0x08, 0, 0, 0, 0, 0, 0, 0, 0]);
    b.extend_from_slice(&[1, 1]);
    b.extend_from_slice(&MAC_R.0);
    b.extend_from_slice(&[5, 1, 0, 0, 0, 0, 0x05, 0x78]);
    b.extend_from_slice(&[3, 4, 64, 0xc0]);
    b.extend_from_slice(&valid.to_be_bytes());
    b.extend_from_slice(&preferred.to_be_bytes());
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&PREFIX.octets());
    b.extend_from_slice(&[25, 3, 0, 0]);
    b.extend_from_slice(&3600u32.to_be_bytes());
    b.extend_from_slice(&DNS6.octets());
    let mut m = Vec::from([icmpv6::kind::ROUTER_ADVERTISEMENT, 0, 0, 0]);
    m.extend_from_slice(&b);
    let c =
        pseudo(LL_R.into(), ip::ALL_NODES.into(), protocol::ICMPV6, m.len()).add_bytes(&m).finish();
    m[2..4].copy_from_slice(&c.to_be_bytes());
    frame_v6(Mac::for_ipv6_multicast(ip::ALL_NODES), LL_R, ip::ALL_NODES, protocol::ICMPV6, 255, &m)
}

/// What an IPv6 frame we sent is: (destination address, ICMPv6 type), if it is ICMPv6.
fn icmpv6_sent(f: &[u8]) -> Option<(Ipv6Addr, Ipv6Addr, u8, Vec<u8>)> {
    let e = ethernet::parse(f).ok()?;
    if e.ethertype != ethernet::ethertype::IPV6 {
        return None;
    }
    let p = ipv6::parse(e.payload).ok()?;
    (p.next_header == protocol::ICMPV6).then(|| (p.src, p.dst, p.payload[0], p.payload.to_vec()))
}

/// A stack whose link has just come up, so SLAAC (and DHCP) have started.
fn slaac_stack(seed: u8, mac: Mac) -> (Stack, CardId) {
    let mut s = Stack::new([seed; 32]);
    s.set_stable_secret([0x5e; 32], T0);
    let c = s.add_card(mac, 1500);
    s.set_link(c, true, T0);
    (s, c)
}

fn addresses(s: &Stack, c: CardId) -> Vec<(Ipv6Addr, AddressState, bool)> {
    s.ipv6(c).iter().map(|a| (a.addr, a.state, a.temporary)).collect()
}

#[test]
fn slaac_starts_with_mld_then_checks_then_solicits_routers() {
    let (mut s, c) = slaac_stack(1, MAC_A);
    let [(ll, AddressState::Tentative, false)] = addresses(&s, c)[..] else {
        panic!("{:?}", addresses(&s, c))
    };
    assert!(icmpv6::is_link_local(ll));
    let (out, now) = run_until(&mut s, T0, T0 + Duration::secs(15));
    let sent: Vec<(Ipv6Addr, Ipv6Addr, u8, Vec<u8>)> =
        out.iter().filter_map(|f| icmpv6_sent(f)).collect();
    let kinds: Vec<u8> = sent.iter().map(|x| x.2).collect();
    // Two MLD reports (the second a second later), and two again once there is an address to send
    // them from; one check; three router solicitations.
    assert_eq!(kinds.iter().filter(|k| **k == icmpv6::kind::MLD2_REPORT).count(), 4);
    assert_eq!(kinds.iter().filter(|k| **k == icmpv6::kind::NEIGHBOUR_SOLICITATION).count(), 1);
    assert_eq!(kinds.iter().filter(|k| **k == icmpv6::kind::ROUTER_SOLICITATION).count(), 3);
    // The first report precedes the check, and reports the address's group.
    assert_eq!(kinds[0], icmpv6::kind::MLD2_REPORT);
    assert_eq!(&sent[0].3[12..28], &icmpv6::solicited_node(ll).octets());
    // The check is from `::`, for the address, to its group.
    let ns = sent.iter().find(|x| x.2 == icmpv6::kind::NEIGHBOUR_SOLICITATION).unwrap();
    assert_eq!((ns.0, ns.1), (Ipv6Addr::UNSPECIFIED, icmpv6::solicited_node(ll)));
    assert_eq!(&ns.3[8..24], &ll.octets());
    // Router solicitations come from the address once it is ours.
    let rs = sent.iter().find(|x| x.2 == icmpv6::kind::ROUTER_SOLICITATION).unwrap();
    assert_eq!(rs.0, ll);
    assert_eq!(addresses(&s, c), [(ll, AddressState::Preferred, false)]);
    assert!(now < T0 + Duration::secs(15));
}

#[test]
fn stable_addresses_are_the_same_each_time_and_hide_the_hardware_address() {
    let (a, ca) = slaac_stack(1, MAC_A);
    let (b, cb) = slaac_stack(2, MAC_A); // another start, the same secret and card
    assert_eq!(a.ipv6(ca)[0].addr, b.ipv6(cb)[0].addr);
    let mut other = Stack::new([1; 32]);
    other.set_stable_secret([0x77; 32], T0);
    let co = other.add_card(MAC_A, 1500);
    other.set_link(co, true, T0);
    assert_ne!(a.ipv6(ca)[0].addr, other.ipv6(co)[0].addr, "another secret, another address");
    // Not the old EUI-64 form, which carries the hardware address with ff:fe in the middle.
    let seg = a.ipv6(ca)[0].addr.segments();
    assert!(!(seg[5] & 0xff == 0xff && seg[6] >> 8 == 0xfe));
}

#[test]
fn a_secret_given_after_the_link_came_up_makes_the_addresses_again() {
    // The secret from the system volume arrives once the link is up: the address made from the
    // start's random secret gives way to the one the saved secret makes.
    let (kept, ck) = slaac_stack(1, MAC_A);
    let mut s = Stack::new([9; 32]);
    let c = s.add_card(MAC_A, 1500);
    s.set_link(c, true, T0);
    let _ = events(&mut s);
    assert_ne!(s.ipv6(c)[0].addr, kept.ipv6(ck)[0].addr);
    s.set_stable_secret([0x5e; 32], T0 + Duration::secs(3));
    assert_eq!(addresses(&s, c), [(kept.ipv6(ck)[0].addr, AddressState::Tentative, false)]);
    assert!(events(&mut s).contains(&Event::AddressesChanged(c)));
    // The same secret again changes nothing.
    s.set_stable_secret([0x5e; 32], T0 + Duration::secs(4));
    assert!(events(&mut s).is_empty());
}

/// A stack past its link-local check, and the time.
fn slaac_ready() -> (Stack, CardId, Time) {
    let (mut s, c) = slaac_stack(1, MAC_A);
    let (_, now) = run_until(&mut s, T0, T0 + Duration::secs(3));
    assert_eq!(s.ipv6(c)[0].state, AddressState::Preferred);
    events(&mut s);
    (s, c, now)
}

#[test]
fn a_router_advertisement_gives_addresses_routes_dns_and_mtu() {
    let (mut s, c, now) = slaac_ready();
    s.receive(c, &ra_frame(86400, 14400), now);
    // A stable and a temporary address under fd77::/64, both being checked.
    let new: Vec<_> =
        addresses(&s, c).into_iter().filter(|a| !icmpv6::is_link_local(a.0)).collect();
    assert_eq!(new.len(), 2);
    assert!(new.iter().all(|a| same_prefix_v6(a.0, PREFIX, 64) && a.1 == AddressState::Tentative));
    assert_eq!(new.iter().filter(|a| a.2).count(), 1);
    let (_, now) = run_until(&mut s, now, now + Duration::secs(3));
    assert!(addresses(&s, c).iter().all(|a| a.1 == AddressState::Preferred));
    assert!(events(&mut s).contains(&Event::AddressesChanged(c)));
    assert_eq!(s.dns_servers(), [(IpAddr::V6(DNS6), None)]);
    // Others under the prefix are on the link; anything else goes to the router.
    let on = s.route(Ipv6Addr::new(0xfd77, 0, 0, 0, 0, 0, 0, 0x99).into(), None).unwrap();
    assert_eq!(on.next, ip::Next::Neighbour(Ipv6Addr::new(0xfd77, 0, 0, 0, 0, 0, 0, 0x99).into()));
    let far = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
    let r = s.route(far.into(), None).unwrap();
    assert_eq!(r.next, ip::Next::Neighbour(LL_R.into()));
    assert_eq!(r.mtu, 1400);
    // To the world, from the temporary address (RFC 8981).
    let temp = s.ipv6(c).iter().find(|a| a.temporary).unwrap().addr;
    assert_eq!(r.src, IpAddr::V6(temp));
    let _ = now;
}

#[test]
fn a_duplicate_stable_address_is_made_again() {
    let (mut s, c) = slaac_stack(1, MAC_A);
    let first = s.ipv6(c)[0].addr;
    // Someone answers for it while we check.
    let mut na = Vec::new();
    icmpv6::write_advertisement(&mut na, LL_B, ip::ALL_NODES, first, MAC_B, false);
    s.receive(
        c,
        &frame_v6(
            Mac::for_ipv6_multicast(ip::ALL_NODES),
            LL_B,
            ip::ALL_NODES,
            protocol::ICMPV6,
            255,
            &na,
        ),
        T0,
    );
    let now_addrs = addresses(&s, c);
    assert_eq!(now_addrs.len(), 1);
    assert_ne!(now_addrs[0].0, first);
    assert_eq!(now_addrs[0].1, AddressState::Tentative);
    // Someone else checking the same address at the same moment counts too.
    let second = now_addrs[0].0;
    let sn = icmpv6::solicited_node(second);
    let mut ns = Vec::new();
    icmpv6::write_solicitation(&mut ns, Ipv6Addr::UNSPECIFIED, sn, second, None);
    s.receive(
        c,
        &frame_v6(
            Mac::for_ipv6_multicast(sn),
            Ipv6Addr::UNSPECIFIED,
            sn,
            protocol::ICMPV6,
            255,
            &ns,
        ),
        T0,
    );
    let third = addresses(&s, c);
    assert_eq!(third.len(), 1);
    assert!(third[0].0 != first && third[0].0 != second);
}

#[test]
fn the_two_hour_rule_keeps_addresses_from_forged_advertisements() {
    let (mut s, c, now) = slaac_ready();
    s.receive(c, &ra_frame(86400, 14400), now);
    let (_, now) = run_until(&mut s, now, now + Duration::secs(3));
    let stable =
        s.ipv6(c).iter().find(|a| !a.temporary && !icmpv6::is_link_local(a.addr)).unwrap().addr;
    // A forged advertisement saying the prefix is valid for no time at all.
    s.receive(c, &ra_frame(0, 0), now);
    let info = s.card(c).slaac.valid_until(stable).unwrap();
    assert_eq!(info, Some(now + Duration::secs(7200)), "cut to two hours, not to nothing");
    // The address is deprecated at once, but stays usable for the two hours.
    let (_, now) = run_until(&mut s, now, now + Duration::secs(10));
    assert!(s.ipv6(c).iter().any(|a| a.addr == stable && a.state == AddressState::Deprecated));
    run_until(&mut s, now, now + Duration::secs(7200));
    assert!(s.ipv6(c).iter().all(|a| a.addr != stable));
}

#[test]
fn temporary_addresses_are_replaced_within_a_day() {
    let (mut s, c, now) = slaac_ready();
    s.receive(c, &ra_frame(u32::MAX, u32::MAX), now);
    let (_, now) = run_until(&mut s, now, now + Duration::secs(3));
    let first = s.ipv6(c).iter().find(|a| a.temporary).unwrap().addr;
    // Router advertisements keep coming, as they do every few minutes.
    let mut t = now;
    while t < now + Duration::secs(25 * 3600) {
        let before = t;
        t = t + Duration::secs(600);
        run_until(&mut s, before, t);
        s.receive(c, &ra_frame(u32::MAX, u32::MAX), t);
    }
    run_until(&mut s, t, t + Duration::secs(3));
    let temps: Vec<_> = s.ipv6(c).iter().filter(|a| a.temporary).copied().collect();
    assert!(temps.iter().any(|a| a.addr != first && a.state == AddressState::Preferred));
    assert!(temps.iter().all(|a| a.addr != first || a.state == AddressState::Deprecated));
}

#[test]
fn mld_queries_are_answered_within_a_second() {
    let (mut s, c, now) = slaac_ready();
    drain(&mut s);
    let mut q = Vec::from([icmpv6::kind::MLD_QUERY, 0, 0, 0]);
    q.extend_from_slice(&[0; 24]);
    let cs =
        pseudo(LL_R.into(), ip::ALL_NODES.into(), protocol::ICMPV6, q.len()).add_bytes(&q).finish();
    q[2..4].copy_from_slice(&cs.to_be_bytes());
    s.receive(
        c,
        &frame_v6(
            Mac::for_ipv6_multicast(ip::ALL_NODES),
            LL_R,
            ip::ALL_NODES,
            protocol::ICMPV6,
            1,
            &q,
        ),
        now,
    );
    let (out, _) = run_until(&mut s, now, now + Duration::secs(1));
    let reports: Vec<_> = out
        .iter()
        .filter_map(|f| icmpv6_sent(f))
        .filter(|x| x.2 == icmpv6::kind::MLD2_REPORT)
        .collect();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].1, icmpv6::MLD_ROUTERS);
}

#[test]
fn two_stacks_with_no_settings_find_each_other_over_ipv6() {
    let (a, ca) = slaac_stack(1, MAC_A);
    let (b, cb) = slaac_stack(2, MAC_B);
    let mut w = Wire { a, b, ca, cb, now: T0, crossed: 0 };
    // Let both finish checking their link-local addresses, passing frames between them.
    while w.now < T0 + Duration::secs(3) {
        w.settle();
        let next = w.a.poll(w.now).into_iter().chain(w.b.poll(w.now)).min().unwrap();
        w.now = next.max(w.now + Duration::ms(1));
        w.a.poll(w.now);
        w.b.poll(w.now);
    }
    w.settle();
    let ll_b = w.b.ipv6(cb)[0];
    assert_eq!(ll_b.state, AddressState::Preferred);
    let id = w.a.ping(ll_b.addr.into(), Duration::secs(1), w.now).unwrap();
    w.settle();
    assert!(
        events(&mut w.a)
            .iter()
            .any(|e| matches!(e, Event::Ping { id: i, result: Ok(_) } if *i == id))
    );
}

// ---- loopback

#[test]
fn loopback_carries_pings_datagrams_and_connections() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    for to in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::new(127, 9, 9, 9)),
    ] {
        let id = s.ping(to, Duration::secs(1), T0).unwrap();
        assert!(drain(&mut s).is_empty(), "nothing leaves the machine");
        assert!(
            events(&mut s)
                .iter()
                .any(|e| matches!(e, Event::Ping { id: i, result: Ok(_) } if *i == id)),
            "{to}"
        );
    }
    let a = s.udp_open(0).unwrap();
    let b = s.udp_open(5000).unwrap();
    s.udp_send(a, Ipv6Addr::LOCALHOST.into(), 5000, b"to myself", None, T0).unwrap();
    assert!(drain(&mut s).is_empty());
    assert_eq!(s.udp_receive(b).unwrap().data, b"to myself");
    // A connection to a listener on 127.0.0.1, data both ways.
    let l = s.tcp_listen(8080).unwrap();
    let client = SharedBuffers::new(4096, 4096);
    client.0.borrow_mut().write(b"ping");
    let id = s.tcp_connect(Ipv4Addr::LOCALHOST.into(), 8080, None, client.boxed(), T0).unwrap();
    drain(&mut s);
    // (The handshake isn't finished until whoever connected has heard and answers.)
    assert!(events(&mut s).contains(&Event::TcpConnected(id)));
    s.tcp_ready(id, T0);
    drain(&mut s);
    let server_id = s.tcp_accept(l).expect("accepted over loopback");
    let server = SharedBuffers::new(4096, 4096);
    server.0.borrow_mut().write(b"pong");
    s.tcp_attach(0, server_id, server.boxed(), T0).unwrap();
    for _ in 0..5 {
        drain(&mut s);
        s.poll(T0);
    }
    assert_eq!(server.0.borrow_mut().read_all(), b"ping");
    assert_eq!(client.0.borrow_mut().read_all(), b"pong");
    let _ = c;
}

#[test]
fn loopback_addresses_from_outside_are_refused() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let lo = Ipv4Addr::LOCALHOST;
    s.receive(c, &frame_v4(MAC_A, IP_R, lo, protocol::ICMP, &echo_v4(false, 1, 1)), T0);
    s.receive(c, &frame_v4(MAC_A, lo, IP_A, protocol::ICMP, &echo_v4(false, 1, 1)), T0);
    assert!(drain(&mut s).is_empty());
    let d = s.counters().discarded;
    assert_eq!(d[Discard::NotForUs as usize] + d[Discard::Martian as usize], 2);
}

// ---- IPv4 link-local addresses

#[test]
fn with_no_dhcp_server_a_link_local_address_is_taken() {
    let (mut s, c) = dhcp_stack();
    let (out, now) = run_until(&mut s, T0, T0 + Duration::secs(30));
    let config = s.ipv4(c).expect("an address of its own").clone();
    assert!(linklocal::is_link_local(config.addr), "{config:?}");
    assert_eq!((config.prefix_len, config.router), (16, None));
    let b = config.addr.octets();
    assert!((1..=254).contains(&b[2]), "not in the reserved first or last 256");
    // Three probes and two announcements for it.
    let a: Vec<_> = arps(&out).into_iter().filter(|a| a.target_ip == config.addr).collect();
    assert_eq!(a.len(), 5);
    // Not before DHCP had its ten seconds.
    assert!(now >= T0 + Duration::secs(13));
    // The same card chooses the same address another time.
    let (mut again, c2) = dhcp_stack();
    run_until(&mut again, T0, T0 + Duration::secs(30));
    assert_eq!(again.ipv4(c2).map(|i| i.addr), Some(config.addr));
}

#[test]
fn a_conflict_while_probing_means_another_choice_and_a_lease_replaces_it() {
    let (mut s, c) = dhcp_stack();
    // Up to the first link-local probe.
    let (out, now) = run_until(&mut s, T0, T0 + Duration::ms(11_100));
    let first = arps(&out)
        .iter()
        .find(|a| linklocal::is_link_local(a.target_ip))
        .map(|a| a.target_ip)
        .expect("a probe");
    // Someone has it.
    s.receive(c, &arp_reply(MAC_B, first, Mac::BROADCAST, first), now);
    let (_, now) = run_until(&mut s, now, now + Duration::secs(10));
    let second = s.ipv4(c).expect("another address").addr;
    assert!(linklocal::is_link_local(second) && second != first);
    // DHCP still asks; when a server answers, its lease replaces the link-local address.
    let d = (0..200).find_map(|_| {
        let (out, _) = run_until(&mut s, now, now + Duration::secs(70));
        out.iter().rev().find_map(|f| sent_dhcp(f)).filter(|d| d.kind == dhcp::kind::DISCOVER)
    });
    let d = d.expect("DHCP keeps asking");
    s.receive(c, &dhcp_reply(dhcp::kind::OFFER, d.xid, OFFERED, 3600), now);
    let r = sent_dhcp(&drain(&mut s)[0]).unwrap();
    s.receive(c, &dhcp_reply(dhcp::kind::ACK, r.xid, OFFERED, 3600), now);
    run_until(&mut s, now, now + Duration::secs(10));
    assert_eq!(s.ipv4(c).map(|i| i.addr), Some(OFFERED));
}

#[test]
fn two_machines_on_a_cable_talk_over_link_local_addresses() {
    let (a, ca) = dhcp_stack();
    let mut b = Stack::new([8; 32]);
    let cb = b.add_card(MAC_B, 1500);
    b.set_link(cb, true, T0);
    let mut w = Wire { a, b, ca, cb, now: T0, crossed: 0 };
    while w.now < T0 + Duration::secs(25) {
        w.settle();
        let next = w.a.poll(w.now).into_iter().chain(w.b.poll(w.now)).min().unwrap();
        w.now = next.max(w.now + Duration::ms(1));
        w.a.poll(w.now);
        w.b.poll(w.now);
    }
    w.settle();
    let b_addr = w.b.ipv4(cb).expect("B has one").addr;
    assert!(linklocal::is_link_local(b_addr));
    let id = w.a.ping(b_addr.into(), Duration::secs(1), w.now).unwrap();
    w.settle();
    assert!(
        events(&mut w.a)
            .iter()
            .any(|e| matches!(e, Event::Ping { id: i, result: Ok(_) } if *i == id))
    );
}

#[test]
fn local_addresses_are_the_machines_own_networks() {
    let (s, _) = stack(1, MAC_A, IP_A, LL_A);
    let v4 = |a, b, c, d| IpAddr::V4(Ipv4Addr::new(a, b, c, d));
    let v6 = |t: &str| IpAddr::V6(t.parse().unwrap());
    for local in [
        v4(127, 0, 0, 1),
        v4(127, 9, 9, 9),
        v4(192, 168, 77, 1),
        v4(192, 168, 77, 255),
        v4(255, 255, 255, 255),
        v4(169, 254, 3, 4),
        v4(224, 0, 0, 251),
        v6("::1"),
        v6("fe80::1234"),
        v6("ff02::fb"),
        v6("ff01::1"),
    ] {
        assert!(s.is_local(local), "{local} should be local");
    }
    for far in [
        v4(8, 8, 8, 8),
        v4(192, 168, 78, 1),
        v4(224, 0, 1, 1),
        v4(239, 255, 255, 250),
        v6("2001:db8::1"),
        v6("ff05::2"),
        v6("ff0e::1"),
    ] {
        assert!(!s.is_local(far), "{far} shouldn't be local");
    }
    // A card whose link is down makes nothing local.
    let mut s = Stack::new([2; 32]);
    let c = s.add_card(MAC_A, 1500);
    s.set_ipv4(c, Some(config(IP_A)));
    assert!(!s.is_local(v4(192, 168, 77, 1)));
}

#[test]
fn multicast_macs_cover_all_nodes_and_each_solicited_node_group() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let global: Ipv6Addr = "2001:db8::a".parse().unwrap();
    s.add_ipv6(
        c,
        Ipv6Address {
            addr: global,
            prefix_len: 64,
            state: AddressState::Tentative,
            temporary: false,
        },
    );
    // fe80::a and 2001:db8::a share their last three bytes, and so their solicited-node group.
    assert_eq!(
        s.multicast_macs(c),
        [Mac([0x33, 0x33, 0, 0, 0, 1]), Mac([0x33, 0x33, 0xff, 0, 0, 0x0a])]
    );
    assert!(s.multicast_macs(CardId(7)).is_empty());
}

/// How many addresses a prefix makes in the last seconds it is preferred. (RFC 8981,
/// section 3.4, item 5: a temporary address is only made if it would stay preferred for longer than
/// REGEN_ADVANCE.)
fn temporaries_and_polls(preferred: u32, wait: u64) -> (usize, usize, usize) {
    let (mut s, c, mut now) = slaac_ready();
    s.receive(c, &ra_frame(u32::MAX, preferred), now);
    let until = now + Duration::secs(wait);
    let (mut polls, mut same, mut frames) = (0, 0, 0);
    loop {
        let next = s.poll(now);
        while s.transmit().is_some() {
            frames += 1;
        }
        let Some(t) = next.filter(|t| *t <= until) else { break };
        // As the service does: told to come back now, it comes back now (say 50 us later).
        if t <= now {
            same += 1;
            now = now + Duration(50_000);
        } else {
            now = t;
        }
        polls += 1;
        if polls > 5000 {
            break;
        }
    }
    (s.ipv6(c).iter().filter(|a| a.temporary).count(), same, frames)
}

#[test]
fn a_prefix_soon_no_longer_preferred_doesnt_make_addresses_without_end() {
    let (n, spun, frames) = temporaries_and_polls(4, 10);
    assert!(
        n <= 2,
        "one advertisement: {n} temporary addresses, {spun} polls at once, {frames} frames"
    );
}

#[test]
fn a_router_that_goes_away_doesnt_make_addresses_without_end() {
    let (n, spun, frames) = temporaries_and_polls(1800, 1900);
    assert!(n <= 2, "{n} temporary addresses, {spun} polls at once, {frames} frames");
}

/// The same in real time, one forged advertisement every four seconds for a minute.
#[test]
#[ignore = "takes a minute"]
fn temporaries_in_real_time() {
    let (mut s, c, start) = slaac_ready();
    let clock = std::time::Instant::now();
    let (mut next_ra, mut slowest) = (start, 0);
    loop {
        let now = start + Duration(clock.elapsed().as_nanos() as u64);
        if now >= next_ra {
            s.receive(c, &ra_frame(u32::MAX, 5), now);
            next_ra = next_ra + Duration::secs(4);
            std::println!(
                "{} s: {} addresses, slowest poll {slowest} us",
                (now - start).as_ms() / 1000,
                s.ipv6(c).len()
            );
        }
        let t = std::time::Instant::now();
        s.poll(now);
        while let Some((_, f)) = s.transmit() {
            s.recycle(f);
        }
        while s.event().is_some() {}
        slowest = slowest.max(t.elapsed().as_micros());
        if now > start + Duration::secs(60) {
            break;
        }
    }
}

#[path = "ip_review_tests.rs"]
mod ip_review;

#[path = "link_review_tests.rs"]
mod link_review;
