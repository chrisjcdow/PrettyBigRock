// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Round 3 of the review, below TCP.

use super::*;

const TEMP: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 9, 9, 9, 9);
const STABLE: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 0x99);

fn client(i: u16) -> Ipv6Addr {
    Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 1, i)
}

/// A server asked at its published address answers from it, however many it has served before. (The
/// table of 256 fills with those it has answered, which a stranger never pushes out; so from the
/// 257th on none is remembered, and the answer goes from the day's temporary address.)
#[test]
fn a_udp_server_answers_its_300th_client_from_the_right_address() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    for (addr, temporary) in [(STABLE, false), (TEMP, true)] {
        s.add_ipv6(
            c,
            Ipv6Address { addr, prefix_len: 64, state: AddressState::Preferred, temporary },
        );
    }
    let sock = s.udp_open(5000).unwrap();
    let mut now = T0;
    let mut wrong = Vec::new();
    for i in 0..300 {
        now = now + Duration::secs(1);
        s.poll(now);
        let from = client(i);
        let mut u = Vec::new();
        let ps = pseudo(from.into(), STABLE.into(), protocol::UDP, udp::HEADER + 2);
        udp::write(&mut u, 999, 5000, b"hi", ps);
        s.receive(c, &frame_v6(MAC_A, from, STABLE, protocol::UDP, 64, &u), now);
        let d = s.udp_receive(sock).expect("the question");
        s.udp_send(sock, d.from, d.port, b"yes", Some(d.card), now).unwrap();
        // (Its card is asked for first.)
        let mut na = Vec::new();
        icmpv6::write_advertisement(&mut na, from, STABLE, from, MAC_R, true);
        s.receive(c, &frame_v6(MAC_A, from, STABLE, protocol::ICMPV6, 255, &na), now);
        for f in drain(&mut s) {
            let e = ethernet::parse(&f).unwrap();
            if e.ethertype != ethernet::ethertype::IPV6 {
                continue;
            }
            let p = ipv6::parse(e.payload).unwrap();
            if p.dst == from && p.payload.len() == udp::HEADER + 3 && p.src != STABLE {
                wrong.push(i);
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} answers from the wrong address, the first to client {:?}",
        wrong.len(),
        wrong[0]
    );
}

/// Source and router go together (RFC 8028, section 3.1; RFC 6724, rule 5.5). Two routers: the first
/// heard gives only a private prefix, or one no longer preferred (its provider is down); the second has
/// a provider that works. A new exchange must not go from the second's address through the first,
/// which drops it.
#[test]
fn a_new_exchange_goes_through_the_router_its_address_came_from() {
    let two = Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 0);
    let private = Ipv6Addr::new(0xfd00, 1, 2, 3, 0, 0, 0, 0);
    let mut bad = Vec::new();
    for (what, first) in [
        ("a private prefix only", (private, 64, 0xc0, 86400, 14400)),
        ("a prefix no longer preferred", (P1, 64, 0xc0, 7200, 0)),
    ] {
        let (mut s, c) = slaac_stack(3, MAC_A);
        let (_, now) = run_until(&mut s, T0, T0 + Duration::secs(3));
        s.receive(c, &ra(LL_R, 64, 1800, &[first]), now);
        s.receive(c, &ra(LL_R2, 64, 1800, &[(two, 64, 0xc0, 86400, 14400)]), now);
        run_until(&mut s, now, now + Duration::secs(5));
        let r = s.route(FAR.into(), None).unwrap();
        let IpAddr::V6(src) = r.src else { panic!() };
        assert!(same_prefix_v6(src, two, 64), "{src}");
        if r.next != ip::Next::Neighbour(LL_R2.into()) {
            bad.push((what, src, r.next));
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}
