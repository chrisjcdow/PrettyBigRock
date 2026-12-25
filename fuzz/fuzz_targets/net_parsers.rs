// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Every parser of the network stack (`lib/net`, note 0038): Ethernet, ARP, IPv4, IPv6 with its
//! extension headers, ICMP, ICMPv6 with neighbour discovery, UDP, TCP with its options, DHCP,
//! DNS and NTP, all fed the same bytes. Where a format carries a checksum, the right one is
//! written in first, so the fuzzer reaches what lies behind it rather than stopping at the sum.
//!
//! The promise: nothing panics, reads out of bounds or loops, whatever arrives.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_net::checksum::{Sum, pseudo};
use pbr_net::wire::{
    arp, dhcp, dns, ethernet, icmp, icmpv6, ipv4, ipv6, ntp, nts, protocol, tcp, udp,
};
use pbr_net::{IpAddr, Ipv4Addr, Ipv6Addr, Mac};

const A4: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 1);
const B4: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 100);
const A6: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);
const B6: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 2);

/// `data` with the 16-bit checksum at `at` set so that `sum` plus the data adds up.
fn with_checksum(data: &[u8], at: usize, sum: Sum) -> Vec<u8> {
    let mut d = data.to_vec();
    if d.len() >= at + 2 {
        d[at] = 0;
        d[at + 1] = 0;
        let c = sum.add_bytes(&d).finish();
        d[at..at + 2].copy_from_slice(&c.to_be_bytes());
    }
    d
}

fuzz_target!(|data: &[u8]| {
    let _ = ethernet::parse(data);
    let _ = arp::parse(data);
    let _ = dhcp::parse(data, Mac([0x52, 0x54, 0, 0x12, 0x34, 0x56]));
    let _ = dns::parse(data);
    let _ = ntp::parse(data);
    let _ = nts::parse_agreement(data);
    // (Opening an answer can only fail here, since nothing holds its keys.)
    if let Some(mut a) = nts::Association::new(&[1; 32], &[2; 32], vec![vec![0; 100]]) {
        let _ = a.open(data, &[3; 32]);
    }
    let _ = dns::Name::parse(&String::from_utf8_lossy(data));

    // IPv4 with its header checksum right.
    let hl = data.first().map_or(20, |b| usize::from(b & 15) * 4).clamp(20, 60);
    let v4 = with_checksum(data, 10, Sum::new());
    let v4 = if v4.len() >= hl {
        let mut v = v4.clone();
        v[10] = 0;
        v[11] = 0;
        let c = Sum::new().add_bytes(&v[..hl]).finish();
        v[10..12].copy_from_slice(&c.to_be_bytes());
        v
    } else {
        v4
    };
    if let Ok(p) = ipv4::parse(&v4) {
        let _ = p.is_fragment();
    }
    if let Ok(p) = ipv6::parse(data) {
        let _ = (p.next_header, p.fragment, p.payload.len());
    }

    // The transport and ICMP parsers, each with its checksum right.
    let _ = icmp::parse(&with_checksum(data, 2, Sum::new()));
    let ps6 = pseudo(IpAddr::V6(A6), IpAddr::V6(B6), protocol::ICMPV6, data.len());
    let m = with_checksum(data, 2, ps6);
    for hop in [255, 1, 64] {
        let _ = icmpv6::parse(&m, A6, B6, hop);
        let _ = icmpv6::parse(&m, Ipv6Addr::UNSPECIFIED, icmpv6::solicited_node(B6), hop);
    }
    for (src, dst) in [(IpAddr::V4(A4), IpAddr::V4(B4)), (IpAddr::V6(A6), IpAddr::V6(B6))] {
        let ps = pseudo(src, dst, protocol::UDP, data.len());
        let _ = udp::parse(&with_checksum(data, 6, ps), ps, src.is_ipv6());
        let ps = pseudo(src, dst, protocol::TCP, data.len());
        if let Ok(s) = tcp::parse(&with_checksum(data, 16, ps), ps) {
            let _ = (s.seq_len(), s.options.sack_blocks().len());
        }
    }
});
