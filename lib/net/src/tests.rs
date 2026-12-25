// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Tests of the wire formats: what is written reads back the same, and every refusal the RFCs
//! require happens. The stack's own tests are beside it.

use crate::checksum::{Sum, pseudo_v4, pseudo_v6};
use crate::wire::{arp, ethernet, icmp, icmpv6, ipv4, ipv6, protocol, tcp, udp};
use crate::{Discard, Ipv4Addr, Ipv6Addr, Mac};
use alloc::vec::Vec;

const A: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 100);
const B: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 1);
const LL_A: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0x1, 0x2, 0x3, 0x4);
const LL_B: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0x50, 0x42ff, 0xfe52, 0x1);
const MAC_A: Mac = Mac([0x52, 0x54, 0, 0x12, 0x34, 0x56]);
const MAC_B: Mac = Mac([0x02, 0x50, 0x42, 0x52, 0, 1]);

fn ipv4_packet(protocol: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let h = ipv4::Header {
        src: A,
        dst: B,
        protocol,
        ttl: 64,
        ident: 7,
        dont_fragment: true,
        payload_len: payload.len(),
    };
    ipv4::write(&mut out, &h);
    out.extend_from_slice(payload);
    out
}

fn ipv6_packet(next: u8, hop_limit: u8, src: Ipv6Addr, dst: Ipv6Addr, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let h = ipv6::Header {
        src,
        dst,
        next_header: next,
        hop_limit,
        payload_len: payload.len(),
        router_alert: false,
    };
    ipv6::write(&mut out, &h);
    out.extend_from_slice(payload);
    out
}

// ---- Ethernet and ARP

#[test]
fn ethernet_round_trip_and_padding() {
    let mut f = Vec::new();
    ethernet::write_header(&mut f, MAC_B, MAC_A, ethernet::ethertype::ARP);
    f.extend_from_slice(&[1, 2, 3]);
    ethernet::pad(&mut f);
    assert_eq!(f.len(), ethernet::MIN_FRAME);
    let p = ethernet::parse(&f).unwrap();
    assert_eq!((p.dst, p.src, p.ethertype), (MAC_B, MAC_A, ethernet::ethertype::ARP));
    assert_eq!(&p.payload[..3], &[1, 2, 3]);
}

#[test]
fn ethernet_refusals() {
    assert_eq!(ethernet::parse(&[0; 13]), Err(Discard::Short));
    let mut f = Vec::new();
    ethernet::write_header(&mut f, MAC_B, MAC_A, ethernet::ethertype::VLAN);
    assert_eq!(ethernet::parse(&f), Err(Discard::Unsupported));
    let mut f = Vec::new();
    ethernet::write_header(&mut f, MAC_B, MAC_A, 0x05dc); // an 802.3 length
    assert_eq!(ethernet::parse(&f), Err(Discard::Unsupported));
    let mut f = Vec::new();
    ethernet::write_header(&mut f, MAC_B, Mac::BROADCAST, ethernet::ethertype::IPV4);
    assert_eq!(ethernet::parse(&f), Err(Discard::Martian));
}

#[test]
fn group_addresses() {
    assert!(Mac::BROADCAST.is_group() && !MAC_A.is_group());
    let g = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 1, 0xff12, 0x3456);
    assert_eq!(Mac::for_ipv6_multicast(g), Mac([0x33, 0x33, 0xff, 0x12, 0x34, 0x56]));
    assert_eq!(Mac::for_ipv4_multicast(Ipv4Addr::new(224, 129, 2, 3)), Mac([1, 0, 0x5e, 1, 2, 3]));
    assert_eq!(MAC_A.to_string(), "52:54:00:12:34:56");
}

#[test]
fn arp_round_trip_and_refusals() {
    let a = arp::Arp {
        op: arp::REQUEST,
        sender_mac: MAC_A,
        sender_ip: A,
        target_mac: Mac([0; 6]),
        target_ip: B,
    };
    let mut out = Vec::new();
    arp::write(&mut out, &a);
    assert_eq!(out.len(), arp::LEN);
    assert_eq!(arp::parse(&out), Ok(a));
    // Padding after it is fine.
    out.extend_from_slice(&[0; 18]);
    assert_eq!(arp::parse(&out), Ok(a));
    let mut bad = out.clone();
    bad[1] = 6; // a hardware type other than Ethernet
    assert_eq!(arp::parse(&bad), Err(Discard::Unsupported));
    let mut bad = out.clone();
    bad[7] = 3; // RARP
    assert_eq!(arp::parse(&bad), Err(Discard::Unsupported));
    let mut bad = out.clone();
    bad[8] = 1; // a group sender address
    assert_eq!(arp::parse(&bad), Err(Discard::Martian));
    assert_eq!(arp::parse(&out[..27]), Err(Discard::Short));
}

// ---- IPv4

#[test]
fn ipv4_round_trip_and_padding_trimmed() {
    let mut p = ipv4_packet(protocol::UDP, &[9; 10]);
    p.extend_from_slice(&[0; 16]); // Ethernet padding
    let q = ipv4::parse(&p).unwrap();
    assert_eq!((q.src, q.dst, q.protocol, q.ttl, q.ident), (A, B, protocol::UDP, 64, 7));
    assert!(q.dont_fragment && !q.is_fragment());
    assert_eq!(q.payload, &[9; 10]);
}

#[test]
fn ipv4_refusals() {
    let good = ipv4_packet(protocol::UDP, &[0; 8]);
    let mut p = good.clone();
    p[15] ^= 1;
    assert_eq!(ipv4::parse(&p), Err(Discard::Checksum));
    let mut p = good.clone();
    p[0] = 0x65; // version 6
    assert_eq!(ipv4::parse(&p), Err(Discard::Malformed));
    let mut p = good.clone();
    p[0] = 0x44; // a header of 16 bytes
    assert_eq!(ipv4::parse(&p), Err(Discard::Malformed));
    assert_eq!(ipv4::parse(&good[..27]), Err(Discard::Short));
    // The reserved flag.
    let mut p = good.clone();
    p[6] |= 0x80;
    fix_ipv4_checksum(&mut p);
    assert_eq!(ipv4::parse(&p), Err(Discard::Malformed));
    // A multicast source.
    let mut p = good.clone();
    p[12] = 224;
    fix_ipv4_checksum(&mut p);
    assert_eq!(ipv4::parse(&p), Err(Discard::Martian));
}

fn fix_ipv4_checksum(p: &mut [u8]) {
    let hl = usize::from(p[0] & 15) * 4;
    p[10] = 0;
    p[11] = 0;
    let c = Sum::new().add_bytes(&p[..hl]).finish();
    p[10..12].copy_from_slice(&c.to_be_bytes());
}

/// An IPv4 packet with `options` in its header.
fn ipv4_with_options(options: &[u8]) -> Vec<u8> {
    let mut p = ipv4_packet(protocol::UDP, &[0; 8]);
    let hl = 20 + options.len();
    p.splice(20..20, options.iter().copied());
    p[0] = 0x40 | (hl / 4) as u8;
    let total = (p.len() as u16).to_be_bytes();
    p[2..4].copy_from_slice(&total);
    fix_ipv4_checksum(&mut p);
    p
}

#[test]
fn ipv4_options() {
    // A record-route option (7) and a NOP: shape checked, ignored.
    let p = ipv4_with_options(&[7, 7, 4, 0, 0, 0, 0, 1]);
    assert_eq!(ipv4::parse(&p).unwrap().payload.len(), 8);
    // Loose and strict source routing are refused.
    for kind in [131, 137] {
        let p = ipv4_with_options(&[kind, 7, 4, 0, 0, 0, 0, 0]);
        assert_eq!(ipv4::parse(&p), Err(Discard::Forbidden));
    }
    // An option longer than the header.
    let p = ipv4_with_options(&[7, 9, 4, 0]);
    assert_eq!(ipv4::parse(&p), Err(Discard::Malformed));
    // A length below 2.
    let p = ipv4_with_options(&[7, 1, 0, 0]);
    assert_eq!(ipv4::parse(&p), Err(Discard::Malformed));
}

#[test]
fn ipv4_fragments() {
    let mut p = ipv4_packet(protocol::UDP, &[0; 16]);
    p[6] = 0x20; // more fragments, offset 0
    p[7] = 0;
    fix_ipv4_checksum(&mut p);
    let q = ipv4::parse(&p).unwrap();
    assert!(q.is_fragment() && q.more_fragments && q.fragment_offset == 0);
    // A middle piece that isn't a multiple of 8 bytes.
    let mut p = ipv4_packet(protocol::UDP, &[0; 12]);
    p[6] = 0x20;
    p[7] = 0;
    fix_ipv4_checksum(&mut p);
    assert_eq!(ipv4::parse(&p), Err(Discard::Malformed));
    // A piece reaching past 65,535 bytes.
    let mut p = ipv4_packet(protocol::UDP, &[0; 16]);
    p[6] = 0x1f;
    p[7] = 0xff;
    fix_ipv4_checksum(&mut p);
    assert_eq!(ipv4::parse(&p), Err(Discard::Malformed));
}

// ---- IPv6

#[test]
fn ipv6_round_trip() {
    let p = ipv6_packet(protocol::UDP, 64, LL_A, LL_B, &[5; 12]);
    let q = ipv6::parse(&p).unwrap();
    assert_eq!((q.src, q.dst, q.hop_limit, q.next_header), (LL_A, LL_B, 64, protocol::UDP));
    assert_eq!(q.payload, &[5; 12]);
    assert_eq!(q.payload_start, 40);
    // Ethernet's padding is cut off.
    let mut padded = p.clone();
    padded.extend_from_slice(&[0; 6]);
    assert_eq!(ipv6::parse(&padded).unwrap().payload, &[5; 12]);
}

#[test]
fn ipv6_refusals() {
    let p = ipv6_packet(protocol::UDP, 64, LL_A, LL_B, &[0; 8]);
    assert_eq!(ipv6::parse(&p[..47]).unwrap_err().reason, Discard::Short);
    let mut q = p.clone();
    q[0] = 0x40;
    assert_eq!(ipv6::parse(&q).unwrap_err().reason, Discard::Malformed);
    let m = ipv6_packet(protocol::UDP, 64, Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1), LL_B, &[]);
    assert_eq!(ipv6::parse(&m).unwrap_err().reason, Discard::Martian);
}

/// An extension header of `kind`'s shape: next header, length, then `body` padded to 8.
fn extension(next: u8, body: &[u8]) -> Vec<u8> {
    let mut h = Vec::from([next, 0]);
    h.extend_from_slice(body);
    while h.len() % 8 != 0 {
        h.push(0);
    }
    h[1] = (h.len() / 8 - 1) as u8;
    h
}

#[test]
fn ipv6_options_follow_their_action_bits() {
    let udp = [0u8; 8];
    // Destination options with PadN, then an unknown option whose top bits are 00: skipped.
    let mut payload = extension(protocol::UDP, &[1, 0, 0x1e, 2, 0, 0]);
    payload.extend_from_slice(&udp);
    let p = ipv6_packet(protocol::DEST_OPTIONS, 64, LL_A, LL_B, &payload);
    let q = ipv6::parse(&p).unwrap();
    assert_eq!((q.next_header, q.payload_start, q.payload.len()), (protocol::UDP, 48, 8));
    // 01: dropped quietly.
    let mut payload = extension(protocol::UDP, &[0x5e, 2, 0, 0]);
    payload.extend_from_slice(&udp);
    let p = ipv6_packet(protocol::DEST_OPTIONS, 64, LL_A, LL_B, &payload);
    assert_eq!(ipv6::parse(&p).unwrap_err(), Discard::Unsupported.into());
    // 10: dropped with a parameter problem pointing at the option.
    let mut payload = extension(protocol::UDP, &[0x9e, 2, 0, 0]);
    payload.extend_from_slice(&udp);
    let p = ipv6_packet(protocol::DEST_OPTIONS, 64, LL_A, LL_B, &payload);
    assert_eq!(ipv6::parse(&p).unwrap_err().problem, Some((ipv6::problem::OPTION, 42)));
    // 11: the same, but not when sent to a multicast address.
    let mut payload = extension(protocol::UDP, &[0xde, 2, 0, 0]);
    payload.extend_from_slice(&udp);
    let p = ipv6_packet(protocol::DEST_OPTIONS, 64, LL_A, LL_B, &payload);
    assert_eq!(ipv6::parse(&p).unwrap_err().problem, Some((ipv6::problem::OPTION, 42)));
    let all = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
    let p = ipv6_packet(protocol::DEST_OPTIONS, 64, LL_A, all, &payload);
    assert_eq!(ipv6::parse(&p).unwrap_err().problem, None);
}

#[test]
fn ipv6_hop_by_hop_only_first() {
    let mut payload = extension(protocol::HOP_BY_HOP, &[1, 0]);
    payload.extend(extension(protocol::UDP, &[1, 0]));
    payload.extend_from_slice(&[0; 8]);
    let p = ipv6_packet(protocol::DEST_OPTIONS, 64, LL_A, LL_B, &payload);
    let e = ipv6::parse(&p).unwrap_err();
    assert_eq!(e.reason, Discard::Malformed);
    assert_eq!(e.problem.map(|p| p.0), Some(ipv6::problem::NEXT_HEADER));
}

#[test]
fn ipv6_routing_headers_with_segments_left_are_refused() {
    // Type 0 with one segment left: RFC 5095.
    let mut payload = extension(protocol::UDP, &[0, 1, 0, 0, 0, 0]);
    payload.extend_from_slice(&[0; 16]);
    payload.extend_from_slice(&[0; 8]);
    payload[1] = 2;
    let p = ipv6_packet(protocol::ROUTING, 64, LL_A, LL_B, &payload);
    let e = ipv6::parse(&p).unwrap_err();
    assert_eq!(e, ipv6::Refused { reason: Discard::Forbidden, problem: Some((0, 42)) });
    // With none left it is skipped.
    let mut payload = extension(protocol::UDP, &[4, 0, 0, 0, 0, 0]);
    payload.extend_from_slice(&[0; 8]);
    let p = ipv6_packet(protocol::ROUTING, 64, LL_A, LL_B, &payload);
    assert_eq!(ipv6::parse(&p).unwrap().next_header, protocol::UDP);
}

#[test]
fn ipv6_too_many_extensions() {
    let mut payload = Vec::new();
    for _ in 0..ipv6::MAX_EXTENSIONS + 1 {
        payload.extend(extension(protocol::DEST_OPTIONS, &[1, 0]));
    }
    let p = ipv6_packet(protocol::DEST_OPTIONS, 64, LL_A, LL_B, &payload);
    assert_eq!(ipv6::parse(&p).unwrap_err().reason, Discard::Limit);
}

#[test]
fn ipv6_fragments() {
    let frag = |offset: u16, more: bool, piece: &[u8]| {
        let mut payload = Vec::from([protocol::UDP, 0]);
        payload.extend_from_slice(&(offset | u16::from(more)).to_be_bytes());
        payload.extend_from_slice(&0x1234_5678u32.to_be_bytes());
        payload.extend_from_slice(piece);
        ipv6_packet(protocol::FRAGMENT, 64, LL_A, LL_B, &payload)
    };
    let p = frag(0, true, &[1; 16]);
    let q = ipv6::parse(&p).unwrap();
    assert_eq!(q.next_header, protocol::FRAGMENT);
    let f = q.fragment.unwrap();
    assert_eq!((f.offset, f.more, f.ident, f.next_header), (0, true, 0x1234_5678, protocol::UDP));
    assert_eq!(q.payload, &[1; 16]);
    // An atomic fragment (offset 0, no more) is the whole packet.
    let p = frag(0, false, &[2; 10]);
    let q = ipv6::parse(&p).unwrap();
    assert_eq!((q.next_header, q.fragment, q.payload), (protocol::UDP, None, &[2u8; 10][..]));
    // A middle piece not a multiple of 8.
    let p = frag(8, true, &[3; 12]);
    assert_eq!(ipv6::parse(&p).unwrap_err().reason, Discard::Malformed);
}

// ---- ICMP

#[test]
fn icmp_echo_and_errors() {
    let mut m = Vec::new();
    icmp::write_echo(&mut m, false, 0x99, 3, b"hello");
    assert_eq!(
        icmp::parse(&m),
        Ok(icmp::Message::Echo { reply: false, ident: 0x99, seq: 3, data: b"hello" })
    );
    m[9] ^= 1;
    assert_eq!(icmp::parse(&m), Err(Discard::Checksum));

    // A port-unreachable about a UDP packet we sent.
    let sent = ipv4_packet(protocol::UDP, &[0x30, 0x39, 0, 53, 0, 8, 0, 0]);
    let mut e = Vec::new();
    icmp::write_error(&mut e, icmp::kind::UNREACHABLE, icmp::unreachable::PORT, 0, &sent);
    assert_eq!(e.len(), icmp::error_len(&sent));
    match icmp::parse(&e).unwrap() {
        icmp::Message::Error { kind, code, quoted, .. } => {
            assert_eq!((kind, code), (icmp::kind::UNREACHABLE, icmp::unreachable::PORT));
            assert_eq!((quoted.src, quoted.dst, quoted.protocol), (A, B, protocol::UDP));
            assert_eq!(&quoted.transport[..4], &[0x30, 0x39, 0, 53]);
        }
        other => panic!("{other:?}"),
    }
    // "Fragmentation needed" carries the MTU.
    let mut e = Vec::new();
    icmp::write_error(&mut e, 3, 4, 1400, &sent);
    assert!(matches!(icmp::parse(&e), Ok(icmp::Message::Error { mtu: 1400, .. })));
    // An error quoting too little to identify anything.
    let mut e = Vec::new();
    icmp::write_error(&mut e, 3, 3, 0, &sent[..24]);
    assert_eq!(icmp::parse(&e), Err(Discard::Short));
    // Redirects and other old types are refused.
    let mut r = Vec::from([5u8, 0, 0, 0, 0, 0, 0, 0]);
    let c = Sum::new().add_bytes(&r).finish();
    r[2..4].copy_from_slice(&c.to_be_bytes());
    assert_eq!(icmp::parse(&r), Err(Discard::Unsupported));
}

#[test]
fn icmp_errors_quote_at_most_576_bytes_in_all() {
    let big = ipv4_packet(protocol::UDP, &[0; 1400]);
    let mut e = Vec::new();
    icmp::write_error(&mut e, 3, 3, 0, &big);
    assert_eq!(e.len() + 20, icmp::MAX_ERROR);
}

// ---- ICMPv6 and neighbour discovery

fn nd(kind: u8, body: &[u8], src: Ipv6Addr, dst: Ipv6Addr) -> Vec<u8> {
    let mut m = Vec::from([kind, 0, 0, 0]);
    m.extend_from_slice(body);
    let c = pseudo_v6(src, dst, protocol::ICMPV6, m.len() as u32).add_bytes(&m).finish();
    m[2..4].copy_from_slice(&c.to_be_bytes());
    m
}

#[test]
fn icmpv6_echo() {
    let mut m = Vec::new();
    icmpv6::write_echo(&mut m, LL_A, LL_B, true, 1, 2, b"pong");
    assert_eq!(m.len(), icmpv6::echo_len(b"pong"));
    assert_eq!(
        icmpv6::parse(&m, LL_A, LL_B, 64),
        Ok(icmpv6::Message::Echo { reply: true, ident: 1, seq: 2, data: b"pong" })
    );
    // The pseudo-header counts: delivered to another address, it fails.
    assert_eq!(icmpv6::parse(&m, LL_A, LL_A, 64), Err(Discard::Checksum));
}

#[test]
fn neighbour_solicitation_and_advertisement() {
    let target = LL_B;
    let sn = icmpv6::solicited_node(target);
    assert_eq!(sn, Ipv6Addr::new(0xff02, 0, 0, 0, 0, 1, 0xff52, 0x0001));
    assert!(icmpv6::is_solicited_node(sn) && !icmpv6::is_solicited_node(LL_B));
    let mut m = Vec::new();
    icmpv6::write_solicitation(&mut m, LL_A, sn, target, Some(MAC_A));
    assert_eq!(m.len(), icmpv6::solicitation_len(true));
    assert_eq!(
        icmpv6::parse(&m, LL_A, sn, 255),
        Ok(icmpv6::Message::NeighbourSolicitation { target, source_mac: Some(MAC_A) })
    );
    // Not 255: it came through a router.
    assert_eq!(icmpv6::parse(&m, LL_A, sn, 254), Err(Discard::Forbidden));
    // Duplicate address detection: from `::`, with no hardware address, to the
    // solicited-node address only.
    let un = Ipv6Addr::UNSPECIFIED;
    let mut d = Vec::new();
    icmpv6::write_solicitation(&mut d, un, sn, target, None);
    assert!(icmpv6::parse(&d, un, sn, 255).is_ok());
    let mut d = Vec::new();
    icmpv6::write_solicitation(&mut d, un, sn, target, Some(MAC_A));
    assert_eq!(icmpv6::parse(&d, un, sn, 255), Err(Discard::Malformed));
    let mut d = Vec::new();
    icmpv6::write_solicitation(&mut d, un, LL_B, target, None);
    assert_eq!(icmpv6::parse(&d, un, LL_B, 255), Err(Discard::Malformed));

    let mut a = Vec::new();
    icmpv6::write_advertisement(&mut a, LL_B, LL_A, target, MAC_B, true);
    assert_eq!(a.len(), icmpv6::ADVERTISEMENT_LEN);
    assert_eq!(
        icmpv6::parse(&a, LL_B, LL_A, 255),
        Ok(icmpv6::Message::NeighbourAdvertisement {
            target,
            target_mac: Some(MAC_B),
            router: false,
            solicited: true,
            override_: true,
        })
    );
    // A solicited answer sent to a multicast address is refused.
    let all = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
    let mut a = Vec::new();
    icmpv6::write_advertisement(&mut a, LL_B, all, target, MAC_B, true);
    assert_eq!(icmpv6::parse(&a, LL_B, all, 255), Err(Discard::Malformed));
}

#[test]
fn neighbour_discovery_options_of_length_zero_drop_the_message() {
    let mut body = Vec::from([0u8; 4]);
    body.extend_from_slice(&LL_B.octets());
    body.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0]);
    let all = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
    let m = nd(icmpv6::kind::NEIGHBOUR_SOLICITATION, &body, LL_A, all);
    assert_eq!(icmpv6::parse(&m, LL_A, all, 255), Err(Discard::Malformed));
}

/// A router advertisement as `testnet.py` sends one: prefix fd77::/64, MTU 1500, a DNS server.
fn router_advertisement(src: Ipv6Addr) -> Vec<u8> {
    let mut b = Vec::from([64u8, 0, 0x07, 0x08, 0, 0, 0, 0, 0, 0, 0, 0]);
    b.extend_from_slice(&[1, 1]);
    b.extend_from_slice(&MAC_B.0);
    b.extend_from_slice(&[5, 1, 0, 0, 0, 0, 0x05, 0xdc]);
    b.extend_from_slice(&[3, 4, 64, 0xc0]);
    b.extend_from_slice(&86400u32.to_be_bytes());
    b.extend_from_slice(&14400u32.to_be_bytes());
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&Ipv6Addr::new(0xfd77, 0, 0, 0, 0, 0, 0, 0).octets());
    b.extend_from_slice(&[25, 3, 0, 0]);
    b.extend_from_slice(&3600u32.to_be_bytes());
    b.extend_from_slice(&Ipv6Addr::new(0xfd77, 0, 0, 0, 0, 0, 0, 1).octets());
    b.extend_from_slice(&[0xaa, 1, 0, 0, 0, 0, 0, 0]); // an unknown option: skipped
    let all = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
    nd(icmpv6::kind::ROUTER_ADVERTISEMENT, &b, src, all)
}

#[test]
fn router_advertisements() {
    let all = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
    let m = router_advertisement(LL_B);
    let icmpv6::Message::RouterAdvertisement(ra) = icmpv6::parse(&m, LL_B, all, 255).unwrap()
    else {
        panic!("not a router advertisement");
    };
    assert_eq!((ra.hop_limit, ra.router_lifetime, ra.mtu), (64, 0x0708, Some(1500)));
    assert_eq!(ra.source_mac, Some(MAC_B));
    assert_eq!(
        ra.prefixes,
        [icmpv6::Prefix {
            prefix: Ipv6Addr::new(0xfd77, 0, 0, 0, 0, 0, 0, 0),
            len: 64,
            on_link: true,
            autonomous: true,
            valid: 86400,
            preferred: 14400,
        }]
    );
    assert_eq!(ra.dns_servers, [(Ipv6Addr::new(0xfd77, 0, 0, 0, 0, 0, 0, 1), 3600)]);
    // From a global address: refused (routers speak link-local).
    let g = Ipv6Addr::new(0xfd77, 0, 0, 0, 0, 0, 0, 1);
    let m = router_advertisement(g);
    assert_eq!(icmpv6::parse(&m, g, all, 255), Err(Discard::Forbidden));
}

#[test]
fn icmpv6_errors_and_redirects() {
    let sent = ipv6_packet(protocol::UDP, 64, LL_A, LL_B, &[0; 1400]);
    let mut e = Vec::new();
    icmpv6::write_error(&mut e, LL_B, LL_A, icmpv6::kind::PACKET_TOO_BIG, 0, 1280, &sent);
    assert_eq!(e.len() + 40, icmpv6::MAX_ERROR);
    match icmpv6::parse(&e, LL_B, LL_A, 64).unwrap() {
        icmpv6::Message::Error { kind, value, quoted, .. } => {
            assert_eq!((kind, value), (icmpv6::kind::PACKET_TOO_BIG, 1280));
            assert_eq!(&quoted[..40], &sent[..40]);
        }
        other => panic!("{other:?}"),
    }
    let r = nd(icmpv6::kind::REDIRECT, &[0; 36], LL_B, LL_A);
    assert_eq!(icmpv6::parse(&r, LL_B, LL_A, 255), Err(Discard::Unsupported));
}

#[test]
fn mld_reports_and_queries() {
    let groups = [icmpv6::solicited_node(LL_A)];
    let mut r = Vec::new();
    icmpv6::write_mld_report(&mut r, LL_A, &groups);
    assert_eq!(r.len(), icmpv6::mld_report_len(1));
    assert!(
        pseudo_v6(LL_A, icmpv6::MLD_ROUTERS, protocol::ICMPV6, r.len() as u32)
            .add_bytes(&r)
            .is_valid()
    );
    let all = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
    let q = nd(icmpv6::kind::MLD_QUERY, &[0; 24], LL_B, all);
    assert_eq!(icmpv6::parse(&q, LL_B, all, 1), Ok(icmpv6::Message::MldQuery { version1: false }));
    assert_eq!(icmpv6::parse(&q, LL_B, all, 2), Err(Discard::Forbidden));
}

#[test]
fn ipv6_router_alert_header() {
    let mut out = Vec::new();
    let h = ipv6::Header {
        src: LL_A,
        dst: icmpv6::MLD_ROUTERS,
        next_header: protocol::ICMPV6,
        hop_limit: 1,
        payload_len: 28,
        router_alert: true,
    };
    ipv6::write(&mut out, &h);
    out.extend_from_slice(&[0; 28]);
    let q = ipv6::parse(&out).unwrap();
    assert_eq!((q.next_header, q.payload_start, q.payload.len()), (protocol::ICMPV6, 48, 28));
}

// ---- UDP

#[test]
fn udp_round_trip_and_refusals() {
    let len = udp::HEADER + 5;
    let mut d = Vec::new();
    udp::write(&mut d, 5000, 53, b"query", pseudo_v4(A, B, protocol::UDP, len as u16));
    let ps = pseudo_v4(A, B, protocol::UDP, len as u16);
    assert_eq!(
        udp::parse(&d, ps, false),
        Ok(udp::Datagram { src_port: 5000, dst_port: 53, payload: b"query" })
    );
    // Delivered to another address: the pseudo-header catches it.
    assert_eq!(
        udp::parse(&d, pseudo_v4(A, A, protocol::UDP, len as u16), false),
        Err(Discard::Checksum)
    );
    // No checksum: fine over IPv4, refused over IPv6.
    let mut z = d.clone();
    z[6] = 0;
    z[7] = 0;
    assert!(udp::parse(&z, ps, false).is_ok());
    let ps6 = pseudo_v6(LL_A, LL_B, protocol::UDP, len as u32);
    assert_eq!(udp::parse(&z, ps6, true), Err(Discard::Checksum));
    // A length that disagrees with IP's.
    let mut l = d.clone();
    l[5] = 20;
    assert_eq!(udp::parse(&l, ps, false), Err(Discard::Short));
    l[5] = 9;
    assert_eq!(udp::parse(&l, ps, false), Err(Discard::Malformed));
    assert_eq!(udp::parse(&d[..7], ps, false), Err(Discard::Short));
}

#[test]
fn udp_never_writes_a_zero_checksum() {
    // Find a payload whose checksum works out as zero and check it is written as 0xffff.
    for n in 0..=0xffffu16 {
        let payload = n.to_be_bytes();
        let ps = pseudo_v4(A, B, protocol::UDP, 10);
        let mut d = Vec::new();
        udp::write(&mut d, 1, 2, &payload, ps);
        if d[6..8] == [0xff, 0xff] {
            assert!(udp::parse(&d, ps, false).is_ok());
            return;
        }
        assert_ne!(&d[6..8], &[0, 0]);
    }
    panic!("no payload gave a sum of zero");
}

// ---- TCP

fn tcp_segment(h: &tcp::Header, o: &tcp::Options, payload: &[u8]) -> Vec<u8> {
    let len = tcp::segment_len(o, payload.len());
    let mut s = Vec::new();
    tcp::write(&mut s, h, o, payload, pseudo_v4(A, B, protocol::TCP, len as u16));
    assert_eq!(s.len(), len);
    s
}

fn header(flags: u8) -> tcp::Header {
    tcp::Header { src_port: 40000, dst_port: 80, seq: 1000, ack: 2000, flags, window: 65535 }
}

#[test]
fn tcp_round_trip_with_every_option() {
    let mut o = tcp::Options {
        mss: Some(1460),
        window_scale: Some(7),
        sack_permitted: true,
        timestamps: Some((11, 22)),
        ..Default::default()
    };
    let s = tcp_segment(&header(tcp::flag::SYN), &o, &[]);
    let ps = pseudo_v4(A, B, protocol::TCP, s.len() as u16);
    let g = tcp::parse(&s, ps).unwrap();
    assert_eq!(g.options, o);
    assert!(g.has(tcp::flag::SYN) && g.seq_len() == 1);
    // Data with SACK blocks and timestamps (at most three blocks then).
    o = tcp::Options { timestamps: Some((5, 6)), ..Default::default() };
    o.sack[..3].copy_from_slice(&[(10, 20), (30, 40), (50, 60)]);
    o.sack_len = 3;
    assert_eq!(o.len(), 40);
    let s = tcp_segment(&header(tcp::flag::ACK | tcp::flag::FIN), &o, b"data");
    let ps = pseudo_v4(A, B, protocol::TCP, s.len() as u16);
    let g = tcp::parse(&s, ps).unwrap();
    assert_eq!(g.options, o);
    assert_eq!((g.payload, g.seq_len(), g.ack, g.window), (&b"data"[..], 5, 2000, 65535));
    // Each option alone, so each padding case is checked.
    for o in [
        tcp::Options { sack_permitted: true, ..Default::default() },
        tcp::Options { timestamps: Some((1, 2)), ..Default::default() },
        tcp::Options { window_scale: Some(14), ..Default::default() },
        tcp::Options { mss: Some(536), ..Default::default() },
    ] {
        let s = tcp_segment(&header(tcp::flag::ACK), &o, &[]);
        let ps = pseudo_v4(A, B, protocol::TCP, s.len() as u16);
        assert_eq!(tcp::parse(&s, ps).unwrap().options, o);
    }
}

#[test]
fn tcp_refusals() {
    let s = tcp_segment(&header(tcp::flag::ACK), &tcp::Options::default(), b"x");
    let ps = pseudo_v4(A, B, protocol::TCP, s.len() as u16);
    let mut c = s.clone();
    c[20] ^= 1;
    assert_eq!(tcp::parse(&c, ps), Err(Discard::Checksum));
    let mut c = s.clone();
    c[12] = 0x40; // a header of 16 bytes
    assert_eq!(tcp::parse(&c, ps), Err(Discard::Malformed));
    let mut c = s.clone();
    c[12] = 0xf0; // a header longer than the segment
    assert_eq!(tcp::parse(&c, ps), Err(Discard::Malformed));
    // SYN with FIN, or with RST.
    for f in [tcp::flag::SYN | tcp::flag::FIN, tcp::flag::SYN | tcp::flag::RST] {
        let s = tcp_segment(&header(f), &tcp::Options::default(), &[]);
        let ps = pseudo_v4(A, B, protocol::TCP, s.len() as u16);
        assert_eq!(tcp::parse(&s, ps), Err(Discard::Malformed));
    }
}

/// A segment with `options` written by hand into its header.
fn with_raw_options(options: &[u8]) -> (Vec<u8>, Sum) {
    let mut s = tcp_segment(&header(tcp::flag::ACK), &tcp::Options::default(), &[]);
    s.extend_from_slice(options);
    s[12] = (((20 + options.len()) / 4) as u8) << 4;
    s[16] = 0;
    s[17] = 0;
    let ps = pseudo_v4(A, B, protocol::TCP, s.len() as u16);
    let c = ps.add_bytes(&s).finish();
    s[16..18].copy_from_slice(&c.to_be_bytes());
    (s, ps)
}

#[test]
fn tcp_option_lengths_are_checked() {
    // An unknown option is skipped.
    let (s, ps) = with_raw_options(&[0x22, 4, 0, 0]);
    assert_eq!(tcp::parse(&s, ps).unwrap().options, tcp::Options::default());
    // MSS with length 3, window scale with 4, timestamps with 6: refused.
    for bad in [[2u8, 3, 0, 0], [3, 4, 7, 0], [8, 4, 0, 0]] {
        let (s, ps) = with_raw_options(&bad);
        assert_eq!(tcp::parse(&s, ps), Err(Discard::Malformed), "{bad:?}");
    }
    // An option running past the header, and a length below 2.
    for bad in [[0x22u8, 8, 0, 0], [0x22, 1, 0, 0]] {
        let (s, ps) = with_raw_options(&bad);
        assert_eq!(tcp::parse(&s, ps), Err(Discard::Malformed), "{bad:?}");
    }
    // A SACK option that isn't whole blocks.
    let (s, ps) = with_raw_options(&[1, 1, 5, 6, 0, 0, 0, 0]);
    assert_eq!(tcp::parse(&s, ps), Err(Discard::Malformed));
    // A window scale above 14 counts as 14.
    let (s, ps) = with_raw_options(&[1, 3, 3, 20]);
    assert_eq!(tcp::parse(&s, ps).unwrap().options.window_scale, Some(14));
    // After the end-of-list option, nothing is read.
    let (s, ps) = with_raw_options(&[0, 2, 3, 0]);
    assert_eq!(tcp::parse(&s, ps).unwrap().options, tcp::Options::default());
}

#[test]
fn discard_names_cover_every_reason() {
    for (i, d) in Discard::ALL.iter().enumerate() {
        assert_eq!(*d as usize, i);
        assert!(!d.name().is_empty());
    }
}

// ---- DHCP

use crate::wire::dhcp;

fn reply(options: &[u8]) -> Vec<u8> {
    let mut m = Vec::new();
    dhcp::write_reply(&mut m, 0x1234, MAC_A, A, options);
    m
}

#[test]
fn dhcp_reply_options() {
    let m =
        reply(&[53, 1, 5, 54, 4, 192, 168, 77, 1, 1, 4, 255, 255, 0, 0, 51, 4, 0, 0, 0x0e, 0x10]);
    let r = dhcp::parse(&m, MAC_A).unwrap();
    assert_eq!((r.kind, r.xid, r.yiaddr, r.server), (dhcp::kind::ACK, 0x1234, A, Some(B)));
    assert_eq!((r.prefix_len, r.lease), (Some(16), Some(3600)));
    // For another machine.
    assert_eq!(dhcp::parse(&m, MAC_B), Err(Discard::NotForUs));
    // A mask with a hole in it.
    let m = reply(&[53, 1, 5, 1, 4, 255, 0, 255, 0]);
    assert_eq!(dhcp::parse(&m, MAC_A), Err(Discard::Malformed));
    // No message type, or a client's.
    assert_eq!(dhcp::parse(&reply(&[51, 4, 0, 0, 0, 1]), MAC_A), Err(Discard::Unsupported));
    assert_eq!(dhcp::parse(&reply(&[53, 1, 1]), MAC_A), Err(Discard::Unsupported));
    // An option running past the end.
    assert_eq!(dhcp::parse(&reply(&[53, 1, 5, 6, 9, 1, 2]), MAC_A), Err(Discard::Malformed));
}

#[test]
fn dhcp_split_options_are_joined() {
    // DNS servers in two pieces (RFC 3396).
    let m = reply(&[53, 1, 5, 6, 4, 1, 1, 1, 1, 6, 4, 9, 9, 9, 9]);
    let r = dhcp::parse(&m, MAC_A).unwrap();
    assert_eq!(r.dns, [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(9, 9, 9, 9)]);
}

#[test]
fn dhcp_options_in_the_file_field() {
    // Option 52 says the `file` field holds more options: here the lease.
    let mut m = reply(&[53, 1, 5, 52, 1, 1]);
    m[108..115].copy_from_slice(&[51, 4, 0, 0, 1, 0, 255]);
    assert_eq!(dhcp::parse(&m, MAC_A).unwrap().lease, Some(256));
}

#[test]
fn dhcp_classless_routes_replace_the_router_option() {
    // 10.0.0.0/8 via .2, then the default route via .254; option 3 says .1 but is ignored.
    let m = reply(&[
        53, 1, 5, 3, 4, 192, 168, 77, 1, 121, 11, 8, 10, 192, 168, 77, 2, 0, 192, 168, 77, 254,
    ]);
    assert_eq!(dhcp::parse(&m, MAC_A).unwrap().router, Some(Ipv4Addr::new(192, 168, 77, 254)));
    // A route with a prefix longer than 32 refuses the message.
    let m = reply(&[53, 1, 5, 121, 5, 33, 1, 2, 3, 4]);
    assert_eq!(dhcp::parse(&m, MAC_A), Err(Discard::Malformed));
    // Without option 121, the first router of option 3.
    let m = reply(&[53, 1, 5, 3, 8, 192, 168, 77, 1, 192, 168, 77, 2]);
    assert_eq!(dhcp::parse(&m, MAC_A).unwrap().router, Some(B));
}

#[test]
fn dhcp_servers_that_are_no_machines_address_are_dropped() {
    let m = reply(&[53, 1, 5, 6, 12, 0, 0, 0, 0, 255, 255, 255, 255, 8, 8, 8, 8]);
    assert_eq!(dhcp::parse(&m, MAC_A).unwrap().dns, [Ipv4Addr::new(8, 8, 8, 8)]);
}
