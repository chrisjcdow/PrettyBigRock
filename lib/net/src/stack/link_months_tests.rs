// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Round 2 of the stack's review: the local network, IP, ICMP and UDP. Each of the tests here
//! failed when written (25 December 2026; note 0038, Changes), but those named `control_`.

use super::*;

const GUA: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 0xa);
const GUA_TEMP: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 1, 2, 3, 4);

fn addr6(addr: Ipv6Addr, temporary: bool) -> Ipv6Address {
    Ipv6Address { addr, prefix_len: 64, state: AddressState::Preferred, temporary }
}

fn udp6(mac: Mac, src: Ipv6Addr, dst: Ipv6Addr, sport: u16, dport: u16, data: &[u8]) -> Vec<u8> {
    let mut d = Vec::new();
    let len = udp::HEADER + data.len();
    udp::write(&mut d, sport, dport, data, pseudo(src.into(), dst.into(), protocol::UDP, len));
    frame_v6(mac, src, dst, protocol::UDP, 64, &d)
}

/// A neighbour advertisement answering for `ip`, at MAC_R, a router if `router`.
fn na(ip: Ipv6Addr, to: Ipv6Addr, router: bool) -> Vec<u8> {
    let mut m = Vec::from([icmpv6::kind::NEIGHBOUR_ADVERTISEMENT, 0, 0, 0]);
    m.extend_from_slice(&[if router { 0xe0 } else { 0x60 }, 0, 0, 0]);
    m.extend_from_slice(&ip.octets());
    m.extend_from_slice(&[2, 1]);
    m.extend_from_slice(&MAC_R.0);
    frame_v6(MAC_A, ip, to, protocol::ICMPV6, 255, &nd(ip, to, m))
}

// ---- UDP: the address answered from

#[test]
fn a_udp_service_answers_from_the_address_it_was_asked_at() {
    // A machine with a stable address (what DNS names) and the day's temporary one.
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    s.add_ipv6(c, addr6(GUA, false));
    s.add_ipv6(c, addr6(GUA_TEMP, true));
    s.add_ipv6_router(c, LL_R, T0 + Duration::secs(1800));
    let sock = s.udp_open(5000).unwrap();
    s.receive(c, &udp6(MAC_A, FAR, GUA, 1234, 5000, b"question"), T0);
    let q = s.udp_receive(sock).unwrap();
    s.udp_send(sock, q.from, q.port, b"answer", None, T0).unwrap();
    drain(&mut s);
    s.receive(c, &na(LL_R, LL_A, true), T0);
    let out = drain(&mut s);
    let src = out.iter().find_map(|f| {
        let p = ipv6::parse(ethernet::parse(f).ok()?.payload).ok()?;
        (p.next_header == protocol::UDP).then_some(p.src)
    });
    assert_eq!(src, Some(GUA), "asked at {GUA}, answered from another address");
}

#[test]
fn a_udp_service_answers_by_the_card_it_was_asked_on() {
    // Two cards, both with a router; the question comes to the second's address.
    let (mut s, _c0) = stack(1, MAC_A, IP_A, LL_A);
    let c1 = s.add_card(MAC_B, 1500);
    let mine = Ipv4Addr::new(10, 0, 0, 5);
    let r1 = Ipv4Addr::new(10, 0, 0, 1);
    s.set_link_static(c1, Some(Ipv4Config { addr: mine, prefix_len: 24, router: Some(r1) }));
    let sock = s.udp_open(5000).unwrap();
    let d = udp_v4(FAR4, mine, 1234, 5000, b"question");
    s.receive(c1, &frame_v4(MAC_B, FAR4, mine, protocol::UDP, &d), T0);
    let q = s.udp_receive(sock).unwrap();
    s.udp_send(sock, q.from, q.port, b"answer", None, T0).unwrap();
    let (card, _) = s.transmit().unwrap();
    assert_eq!(card, c1, "the answer goes out of another card, from another address");
}

// ---- which address to send from

#[test]
fn a_private_temporary_address_isnt_used_to_reach_the_internet() {
    // The router announces its own private prefix (ULA) beside the provider's, as most home
    // routers do. The provider's temporary address is still being checked, or couldn't be made.
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    s.add_ipv6(c, addr6(GUA, false));
    s.add_ipv6(c, addr6(Ipv6Addr::new(0xfd77, 0, 0, 0, 1, 2, 3, 4), true));
    s.add_ipv6_router(c, LL_R, T0 + Duration::secs(1800));
    let r = s.route(FAR.into(), None).unwrap();
    assert_eq!(r.src, IpAddr::V6(GUA), "no answer can come back to a private address");
}

#[test]
fn with_two_routers_packets_go_to_the_one_whose_prefix_they_are_from() {
    // Two home routers, each with a provider of its own, each announcing its own prefix. A
    // provider drops what comes from another's addresses (RFC 6724, rule 5.5; RFC 8028).
    let (mut s, c, now) = slaac_ready();
    const P2: Ipv6Addr = Ipv6Addr::new(0x2a02, 0x8071, 2, 0, 0, 0, 0, 0);
    s.receive(c, &ra(LL_R, 64, 1800, &[(P1, 64, 0xc0, 86400, 14400)]), now);
    s.receive(c, &ra(LL_R2, 64, 1800, &[(P2, 64, 0xc0, 86400, 14400)]), now);
    let (_, _) = run_until(&mut s, now, now + Duration::secs(3));
    let mut wrong = 0;
    for hi in [0x2001u16, 0x2606, 0x2a00, 0x2a02, 0x2a03, 0x2404] {
        let far = Ipv6Addr::new(hi, 0x4700, 0, 0, 0, 0, 0, 1);
        let r = s.route(far.into(), None).unwrap();
        let IpAddr::V6(src) = r.src else { panic!() };
        let owner = if same_prefix_v6(src, P1, 64) { LL_R } else { LL_R2 };
        wrong += usize::from(r.next != ip::Next::Neighbour(owner.into()));
    }
    assert_eq!(wrong, 0, "of 6 destinations sent through the other provider's router");
}

// ---- temporary addresses, over months

#[test]
fn there_is_always_a_temporary_address_to_connect_from() {
    // An ordinary router, a prefix good for a month and more, for 60 days.
    let (mut gaps, mut longest) = (0, 0);
    for seed in 1..6 {
        let (mut s, c) = slaac_stack(seed, MAC_A);
        let (_, mut now) = run_until(&mut s, T0, T0 + Duration::secs(3));
        let r = ra(LL_R, 64, 1800, &[(P1, 64, 0xc0, 2_592_000, 604_800)]);
        s.receive(c, &r, now);
        let mut without = 0;
        for _ in 0..60 * 24 * 6 {
            run_until(&mut s, now, now + Duration::secs(600));
            now = now + Duration::secs(600);
            s.poll(now);
            events(&mut s);
            let have =
                under(&s, c, P1).iter().any(|a| a.temporary && a.state == AddressState::Preferred);
            if have {
                without = 0;
            } else {
                gaps += usize::from(without == 0);
                without += 10;
                longest = longest.max(without);
            }
            s.receive(c, &r, now);
        }
    }
    assert_eq!(gaps, 0, "times without one in 5 machines' 60 days, up to {longest} minutes");
}

// ---- neighbours

#[test]
fn what_waits_for_a_neighbour_goes_when_the_neighbour_asks_for_us() {
    // We look for a neighbour while it looks for us: its question says where it is.
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    s.ping(LL_R.into(), Duration::secs(5), T0).unwrap();
    drain(&mut s);
    let mut m = Vec::from([icmpv6::kind::NEIGHBOUR_SOLICITATION, 0, 0, 0, 0, 0, 0, 0]);
    m.extend_from_slice(&LL_A.octets());
    m.extend_from_slice(&[1, 1]);
    m.extend_from_slice(&MAC_R.0);
    let g = icmpv6::solicited_node(LL_A);
    let f = frame_v6(Mac::for_ipv6_multicast(g), LL_R, g, protocol::ICMPV6, 255, &nd(LL_R, g, m));
    s.receive(c, &f, T0 + Duration::ms(1));
    let (out, _) = run_until(&mut s, T0 + Duration::ms(1), T0 + Duration::secs(4));
    let pings = out.iter().filter_map(|f| icmpv6_sent(f)).filter(|p| p.2 == 128).count();
    assert_eq!(pings, 1, "the waiting ping was thrown away");
}

#[test]
fn a_server_with_many_neighbours_answers_them_all() {
    // 400 machines on an office's network each ask a server something every second.
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    s.set_ipv4(c, Some(Ipv4Config { addr: IP_A, prefix_len: 16, router: Some(IP_R) }));
    let sock = s.udp_open(5000).unwrap();
    let ip = |i: u16| Ipv4Addr::new(192, 168, 100 + (i >> 8) as u8, i as u8);
    let mut answered = std::collections::BTreeSet::new();
    let mut now = T0;
    const N: u16 = 400;
    for turn in 0..120 {
        for i in 1..=N {
            now = now + Duration(1_000_000_000 / u64::from(N));
            s.poll(now);
            let d = udp_v4(ip(i), IP_A, 1234, 5000, b"q");
            s.receive(c, &frame_v4(MAC_A, ip(i), IP_A, protocol::UDP, &d), now);
            while let Some(q) = s.udp_receive(sock) {
                s.udp_send(sock, q.from, q.port, b"a", None, now).unwrap();
            }
            loop {
                let out = drain(&mut s);
                if out.is_empty() {
                    break;
                }
                for f in out {
                    let e = ethernet::parse(&f).unwrap();
                    if e.ethertype == ethernet::ethertype::ARP {
                        let a = arp::parse(e.payload).unwrap();
                        if a.op == arp::REQUEST {
                            s.receive(c, &arp_reply(MAC_R, a.target_ip, MAC_A, IP_A), now);
                        }
                    } else if turn >= 90 {
                        answered.insert(sent_v4(&f).1.dst);
                    }
                }
            }
            events(&mut s);
        }
    }
    assert_eq!(answered.len(), usize::from(N), "answered in the last half minute");
}

// ---- ICMP errors

#[test]
fn an_error_about_a_datagram_never_sent_doesnt_shrink_a_connections_path() {
    // The machine runs one UDP service, on a port everyone knows, and a TCP connection. Someone
    // far away, who sees none of its traffic, sends one made-up error.
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    s.udp_open(5000).unwrap();
    let q = frame_v4(MAC_R, IP_A, FAR4, protocol::UDP, &udp_v4(IP_A, FAR4, 5000, 9, b"x"));
    let mut e = Vec::new();
    icmp::write_error(&mut e, 3, 4, 552, &q[14..]);
    s.receive(c, &frame_v4(MAC_A, Ipv4Addr::new(6, 6, 6, 6), IP_A, protocol::ICMP, &e), T0);
    assert_eq!(s.route(FAR4.into(), None).unwrap().mtu, 1500);
}

#[test]
fn an_error_about_a_chosen_port_is_checked_against_whom_it_sent_to() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let sock = s.udp_open(0).unwrap();
    s.udp_send(sock, IP_R.into(), 53, b"q", None, T0).unwrap();
    let port = s.udp_port(sock).unwrap();
    let q = frame_v4(MAC_R, IP_A, FAR4, protocol::UDP, &udp_v4(IP_A, FAR4, port, 9, b"x"));
    let mut e = Vec::new();
    icmp::write_error(&mut e, 3, 4, 552, &q[14..]);
    s.receive(c, &frame_v4(MAC_A, Ipv4Addr::new(6, 6, 6, 6), IP_A, protocol::ICMP, &e), T0);
    assert_eq!(s.route(FAR4.into(), None).unwrap().mtu, 1500, "never sent anything there");
}

// ---- DHCP

#[test]
fn moving_to_another_network_doesnt_take_a_minute() {
    // From home to an office whose server says nothing about addresses that aren't its own
    // (RFC 2131, section 4.3.2: it must be silent if it has no record of the client).
    let (mut s, c, now) = leased();
    s.set_link(c, false, now);
    let now = now + Duration::secs(600);
    s.set_link(c, true, now);
    let new = Ipv4Addr::new(192, 168, 77, 9);
    for after in [15, 30, 60, 90] {
        // (`serve` begins where it left off.)
        let from = if after == 15 { now } else { now + Duration::secs(after / 2) };
        serve(&mut s, c, new, &USUAL, from, now + Duration::secs(after));
        if s.ipv4(c).map(|i| i.addr) == Some(new) {
            assert!(after <= 30, "between {} and {after} seconds", after / 2);
            return;
        }
    }
    panic!("not in 90 seconds");
}

#[test]
fn a_lease_isnt_used_after_it_ends_while_asking_to_keep_it() {
    let (mut s, c, _) = leased();
    let ends = T0 + Duration::secs(3600);
    // The link comes back five seconds before the end, and no server answers.
    let t = T0 + Duration::secs(3595);
    s.set_link(c, false, t);
    s.set_link(c, true, t);
    let end = Time(ends.0 + 5_000_000_000);
    run_until(&mut s, t, end);
    s.poll(end);
    assert_eq!(s.ipv4(c), None, "still used five seconds after the lease ended");
}

#[test]
fn the_networks_mtu_is_used() {
    // Clouds whose networks are tunnels say so in option 26, which we ask for (GCP 1460,
    // OpenStack 1450): larger packets are lost there, often in silence.
    let (mut s, c) = dhcp_stack();
    let mut o = Vec::from(USUAL);
    o.extend_from_slice(&[26, 2, 0x05, 0xaa]);
    serve(&mut s, c, ME, &o, T0, T0 + Duration::secs(30));
    assert_eq!(s.ipv4(c).map(|i| i.addr), Some(ME));
    assert_eq!(s.route(FAR4.into(), None).unwrap().mtu, 1450);
}

// ---- DNS servers from routers

#[test]
fn a_network_that_never_changes_says_so() {
    // Two routers that each announce three DNS servers, over and over: nothing changes, so nobody
    // should be told that anything has (each time, the DNS cache is emptied).
    let (mut s, c, mut now) = slaac_ready();
    let dns = |r: u16| -> Vec<(Ipv6Addr, u32)> {
        (1..4).map(|i| (Ipv6Addr::new(0x2001, 0xdb8, r, 0, 0, 0, 0, i), 1800)).collect()
    };
    let one = to_all(LL_R, &ra_body(LL_R, 64, 1800, &[], &dns(1)));
    let two = to_all(LL_R2, &ra_body(LL_R2, 64, 1800, &[], &dns(2)));
    let mut told = 0;
    for turn in 0..20 {
        for f in [&one, &two] {
            now = now + Duration::secs(300);
            run_until(&mut s, now, now);
            s.receive(c, f, now);
        }
        let n = events(&mut s).iter().filter(|e| **e == Event::AddressesChanged(c)).count();
        // (The first turns bring the servers, and an address of our own for want of DHCP.)
        told += if turn > 4 { n } else { 0 };
    }
    assert_eq!(told, 0, "changes on a network where nothing changed");
}

#[test]
fn a_router_with_a_private_prefix_too_doesnt_break_ipv6_for_hours() {
    // What most home routers announce: the provider's prefix, and a private one (ULA). Whenever the
    // provider's has no temporary address (above) and the private one has, everything for the
    // internet goes from the private one, and nothing comes back.
    let (mut minutes, mut times) = (0, 0);
    for seed in 1..6 {
        let (mut s, c) = slaac_stack(seed, MAC_A);
        let (_, mut now) = run_until(&mut s, T0, T0 + Duration::secs(3));
        let ps = [(P1, 64, 0xc0, 2_592_000, 604_800), (PREFIX, 64, 0xc0, 2_592_000, 604_800)];
        let r = ra(LL_R, 64, 1800, &ps);
        s.receive(c, &r, now);
        let mut last = false;
        for turn in 0..60 * 24 * 6 {
            for _ in 0..10 {
                run_until(&mut s, now, now + Duration::secs(60));
                now = now + Duration::secs(60);
                s.poll(now);
                let IpAddr::V6(src) = s.route(FAR.into(), None).unwrap().src else { panic!() };
                let bad = same_prefix_v6(src, PREFIX, 64);
                minutes += usize::from(bad);
                times += usize::from(bad && !last);
                last = bad;
            }
            events(&mut s);
            let _ = turn;
            s.receive(c, &r, now);
        }
    }
    assert_eq!(minutes, 0, "minutes without IPv6, in {times} spells, in 5 machines' 60 days");
}

#[test]
fn just_after_the_link_comes_up_ipv6_isnt_sent_from_a_private_address() {
    let mut worst = 0;
    for seed in 1..20 {
        let (mut s, c) = slaac_stack(seed, MAC_A);
        let (_, mut now) = run_until(&mut s, T0, T0 + Duration::secs(3));
        let ps = [(P1, 64, 0xc0, 2_592_000, 604_800), (PREFIX, 64, 0xc0, 2_592_000, 604_800)];
        s.receive(c, &ra(LL_R, 64, 1800, &ps), now);
        let mut bad = 0;
        for _ in 0..300 {
            run_until(&mut s, now, now + Duration::ms(10));
            now = now + Duration::ms(10);
            s.poll(now);
            let have = under(&s, c, P1).iter().any(|a| a.state == AddressState::Preferred);
            let r = s.route(FAR.into(), None);
            if let Ok(ip::Route { src: IpAddr::V6(src), .. }) = r
                && have
                && same_prefix_v6(src, PREFIX, 64)
            {
                bad += 10;
            }
        }
        worst = worst.max(bad);
    }
    assert_eq!(worst, 0, "ms with an address that works, and another used");
}

#[test]
fn groups_are_reported_again_from_the_link_local_address() {
    // The first reports go from `::`, which MLD routers throw away. RFC 3590, section 4: once the
    // link-local address is ready, everything is to be reported again.
    let (mut s, _) = slaac_stack(1, MAC_A);
    let (out, _) = run_until(&mut s, T0, T0 + Duration::secs(60));
    let from: Vec<Ipv6Addr> =
        out.iter().filter_map(|f| icmpv6_sent(f)).filter(|m| m.2 == 143).map(|m| m.0).collect();
    assert!(from.iter().any(|a| !a.is_unspecified()), "reports only from {from:?}");
}

#[test]
fn made_up_errors_dont_push_out_a_real_path_mtu() {
    // Round 1's `strangers_cant_fill_the_path_mtu_table`, for a machine with a UDP service.
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    s.udp_open(5000).unwrap();
    s.learn_path_mtu(FAR4.into(), 1300, T0);
    for i in 0..256u32 {
        let to = Ipv4Addr::from(0x0909_0000 + i);
        let q = frame_v4(MAC_R, IP_A, to, protocol::UDP, &udp_v4(IP_A, to, 5000, 9, b"x"));
        let mut e = Vec::new();
        icmp::write_error(&mut e, 3, 4, 1400, &q[14..]);
        let e = frame_v4(MAC_A, Ipv4Addr::new(6, 6, 6, 6), IP_A, protocol::ICMP, &e);
        s.receive(c, &e, T0 + Duration::ms(1));
    }
    assert_eq!(s.route(FAR4.into(), None).unwrap().mtu, 1300);
}
