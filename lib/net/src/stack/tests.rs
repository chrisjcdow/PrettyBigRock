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
    while let Some(next) = s.poll(now) {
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
