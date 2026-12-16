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
    s.set_link(c, true);
    s.set_ipv4(c, Some(config(ip)));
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
    s.set_link(c1, true);
    s.set_ipv4(
        c1,
        Some(Ipv4Config { addr: Ipv4Addr::new(10, 0, 0, 5), prefix_len: 24, router: None }),
    );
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
    assert_eq!(s.path_mtu.get(&far.into()).map(|m| m.0), Some(1400));
    let mut e = Vec::new();
    icmp::write_error(&mut e, 3, 4, 68, &sent);
    s.receive(c, &frame_v4(MAC_A, IP_R, IP_A, protocol::ICMP, &e), T0);
    assert_eq!(s.path_mtu.get(&far.into()).map(|m| m.0), Some(552));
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
        let sb = w.b.udp_open(0).unwrap();
        let port_b = w.b.udp_port(sb).unwrap();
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
    // Pieces far into a packet cost what they hold: four at 60 KiB fill the 256 KiB.
    let piece = [0u8; 8];
    for i in 0..8u16 {
        s.receive(c, &fragment_v4(100 + i, 60000, true, &piece), T0);
    }
    assert!(s.reassembly.held() <= reassembly::MAX_BYTES);
    assert_eq!(s.reassembly.held(), 4 * 60008);
    assert!(events(&mut s).contains(&Event::Limit(Limit::Fragments)));
    // And at most 64 packets, however small.
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    for i in 0..100u16 {
        s.receive(c, &fragment_v4(i, 8, true, &piece), T0);
    }
    assert_eq!(s.reassembly.packets(), reassembly::MAX_PACKETS);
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
