// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What the review of 25 December 2026 found in IP, fragments, ICMP and routes (note 0038,
//! Changes): each of these failed then. They use `tests.rs`'s helpers.

use super::*;

fn too_big_v4(quoted_dst: Ipv4Addr, mtu: u32) -> Vec<u8> {
    // Quotes a UDP datagram from a port where we have no socket.
    let q = frame_v4(MAC_R, IP_A, quoted_dst, protocol::UDP, &udp_v4(IP_A, quoted_dst, 9, 9, b"x"));
    let mut e = Vec::new();
    icmp::write_error(&mut e, 3, 4, mtu, &q[14..]);
    frame_v4(MAC_A, Ipv4Addr::new(6, 6, 6, 6), IP_A, protocol::ICMP, &e)
}

#[test]
fn a_path_mtu_is_believed_only_about_something_sent() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    s.receive(c, &too_big_v4(Ipv4Addr::new(9, 9, 9, 9), 600), T0);
    assert!(s.path_mtu.is_empty(), "believed with no socket at all: {:?}", s.path_mtu);
}

#[test]
fn strangers_cant_fill_the_path_mtu_table() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    for i in 0..256u32 {
        s.receive(c, &too_big_v4(Ipv4Addr::from(0x0909_0000 + i), 1400), T0);
    }
    // A real connection of ours, and a real router's error about it.
    let far = Ipv4Addr::new(8, 8, 4, 4);
    let b = SharedBuffers::new(4096, 4096);
    s.tcp_connect(far.into(), 443, None, b.boxed(), T0).unwrap();
    drain(&mut s);
    s.receive(c, &arp_reply(MAC_R, IP_R, MAC_A, IP_A), T0);
    let syn = drain(&mut s).remove(0);
    let mut e = Vec::new();
    icmp::write_error(&mut e, 3, 4, 1300, &syn[14..]);
    s.receive(c, &frame_v4(MAC_A, IP_R, IP_A, protocol::ICMP, &e), T0);
    assert_eq!(s.path_mtu.get(&IpAddr::V4(far)).map(|m| m.0), Some(1300));
}

#[test]
fn one_sender_cant_shut_others_out_of_reassembly() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let sock = s.udp_open(7000).unwrap();
    for i in 0..64u8 {
        let f = from_sender(fragment_v4(i.into(), 8, true, &[0; 8]), Ipv4Addr::new(6, 6, 6, i));
        s.receive(c, &f, T0);
    }
    assert_eq!(s.reassembly.packets(), 64);
    let later = T0 + Duration::secs(29);
    let d = udp_v4(IP_R, IP_A, 53, 7000, &[1; 56]);
    s.receive(c, &fragment_v4(9999, 0, true, &d[..32]), later);
    s.receive(c, &fragment_v4(9999, 32, false, &d[32..]), later);
    assert!(s.udp_receive(sock).is_some(), "64 frames of 42 bytes stop every fragment for 30 s");
}

/// How long each tiny fragment of one packet takes: run with --release --nocapture.
#[test]
#[ignore]
fn tiny_fragments_cost() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let n = 8000usize;
    let frames: Vec<_> = (1..=n).rev().map(|i| fragment_v4(9, i * 8, true, &[0; 8])).collect();
    let t = std::time::Instant::now();
    for f in &frames {
        s.receive(c, f, T0);
    }
    let each = t.elapsed().as_nanos() / n as u128;
    // The same frames for a machine that isn't us, as a measure.
    let p = &s.reassembly;
    println!(
        "{each} ns a fragment on average; {} packets, {} bytes counted",
        p.packets(),
        p.held()
    );
    // Then repeats of the last piece in the list, at the worst place.
    let last = fragment_v4(9, n * 8, true, &[0; 8]);
    let t = std::time::Instant::now();
    for _ in 0..n {
        s.receive(c, &last, T0);
    }
    println!("{} ns a repeat", t.elapsed().as_nanos() / n as u128);
}

const V6_VICTIM: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x99);

#[test]
fn no_parameter_problem_for_a_packet_to_a_group() {
    // RFC 4443, section 2.4 (e.3): only code 2 may answer a multicast packet.
    // A routing header with a segment left, to all nodes, and to a group we aren't in.
    let mut total = 0;
    for dst in [ALL_NODES_T, Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb)] {
        let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
        let rh = [protocol::UDP, 0, 99, 1, 0, 0, 0, 0];
        let f = frame_v6(Mac::for_ipv6_multicast(dst), V6_VICTIM, dst, protocol::ROUTING, 64, &rh);
        s.receive(c, &f, T0);
        total += drain(&mut s).len(); // (it asks for the victim's address first)
    }
    assert_eq!(total, 0, "answers sent towards the forged sender");
}
const ALL_NODES_T: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);

#[test]
fn no_time_exceeded_for_a_broadcast_fragment() {
    // RFC 1122, section 3.2.2.
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let mut f = frame_v4(Mac::BROADCAST, IP_B, Ipv4Addr::BROADCAST, protocol::UDP, &[0; 8]);
    f[14 + 6] = 0x20; // more fragments
    f[14 + 10..14 + 12].fill(0);
    let k = Sum::new().add_bytes(&f[14..34]).finish();
    f[14 + 10..14 + 12].copy_from_slice(&k.to_be_bytes());
    s.receive(c, &f, T0);
    assert_eq!(s.reassembly.packets(), 1);
    s.poll(T0 + reassembly::TIMEOUT);
    assert_eq!(drain(&mut s).len(), 0, "an error (its ARP) for the forged sender");
}

#[test]
fn neighbour_discovery_in_fragments_is_ignored() {
    // RFC 6980, section 5. A solicitation behind an (atomic) fragment header.
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let mut ns = Vec::new();
    icmpv6::write_solicitation(&mut ns, V6_VICTIM, LL_A, LL_A, Some(MAC_R));
    let mut p = std::vec![protocol::ICMPV6, 0, 0, 0, 0, 0, 0, 1];
    p.extend(&ns);
    s.receive(c, &frame_v6(MAC_A, V6_VICTIM, LL_A, protocol::FRAGMENT, 255, &p), T0);
    let atomic = drain(&mut s).len();
    for (off, more, piece) in [(0usize, 1u8, &ns[..16]), (16, 0, &ns[16..])] {
        let mut p = std::vec![protocol::ICMPV6, 0, 0, off as u8 | more, 0, 0, 0, 2];
        p.extend(piece);
        s.receive(c, &frame_v6(MAC_A, V6_VICTIM, LL_A, protocol::FRAGMENT, 255, &p), T0);
    }
    let split = drain(&mut s).len();
    assert_eq!((atomic, split), (0, 0), "advertisements answered");
}

#[test]
fn a_fast_flood_doesnt_stop_the_token_bucket_filling() {
    let mut b = crate::stack::icmp::Bucket::default();
    // 2000 a second for ten seconds, against 100 a second.
    let got = (0..20_000u64).filter(|i| b.take(T0 + Duration(i * 500_000), 100, 100)).count();
    assert!(got >= 1000, "{got} in ten seconds, all of them the first burst");
}

#[test]
fn a_machine_reaches_its_own_address() {
    let (mut s, _) = stack(1, MAC_A, IP_A, LL_A);
    for own in [IpAddr::V4(IP_A), IpAddr::V6(LL_A)] {
        let id = s.ping(own, Duration::secs(5), T0).unwrap();
        let out = drain(&mut s);
        let e = events(&mut s);
        assert!(
            e.iter().any(|e| matches!(e, Event::Ping { id: i, result: Ok(_) } if *i == id)),
            "{own}: {} frames on the cable, {e:?}",
            out.len()
        );
    }
}

const G: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0xa);
const G_TEMP: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 1, 2, 3, 4);
const G_TEMP2: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 5, 6, 7, 8);
const G_B: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0xb);

fn global(addr: Ipv6Addr, temporary: bool, state: AddressState) -> Ipv6Address {
    Ipv6Address { addr, prefix_len: 64, state, temporary }
}

#[test]
fn connections_to_the_stable_address_are_answered() {
    let mut w = Wire::new();
    w.a.add_ipv6(w.ca, global(G_B, false, AddressState::Preferred));
    w.b.add_ipv6(w.cb, global(G, false, AddressState::Preferred));
    w.b.add_ipv6(w.cb, global(G_TEMP, true, AddressState::Preferred));
    w.b.tcp_listen(80).unwrap();
    let id =
        w.a.tcp_connect(G.into(), 80, None, SharedBuffers::new(4096, 4096).boxed(), w.now).unwrap();
    for _ in 0..20 {
        w.settle();
        w.now = w.now + Duration::ms(500);
        w.a.poll(w.now);
        w.b.poll(w.now);
    }
    assert_eq!(w.a.tcp_state(id), Some(TcpState::Established));
}

#[test]
fn a_connection_outlives_its_temporary_address_being_replaced() {
    let mut w = Wire::new();
    w.b.add_ipv6(w.cb, global(G_B, false, AddressState::Preferred));
    w.a.add_ipv6(w.ca, global(G, false, AddressState::Preferred));
    w.a.add_ipv6(w.ca, global(G_TEMP, true, AddressState::Preferred));
    let l = w.b.tcp_listen(80).unwrap();
    let buf = SharedBuffers::new(4096, 4096);
    let id = w.a.tcp_connect(G_B.into(), 80, None, buf.boxed(), w.now).unwrap();
    w.settle();
    w.a.tcp_ready(id, w.now);
    w.settle();
    assert_eq!(w.a.tcp_state(id), Some(TcpState::Established));
    assert_eq!(w.a.tcp_endpoints(id).unwrap().0.0, IpAddr::V6(G_TEMP));
    let t = w.b.tcp_accept(l).unwrap();
    let theirs = SharedBuffers::new(4096, 4096);
    w.b.tcp_attach(0, t, theirs.boxed(), w.now).unwrap();
    w.settle();
    // A day on: the next temporary address is made and the old one deprecated (still ours).
    w.a.add_ipv6(w.ca, global(G_TEMP, true, AddressState::Deprecated));
    w.a.add_ipv6(w.ca, global(G_TEMP2, true, AddressState::Preferred));
    buf.0.borrow_mut().write(b"hello");
    w.a.tcp_ready(id, w.now);
    for _ in 0..20 {
        w.settle();
        w.now = w.now + Duration::ms(500);
        w.a.poll(w.now);
        w.b.poll(w.now);
    }
    assert_eq!(theirs.0.borrow_mut().read_all(), b"hello");
}

#[test]
fn identifications_dont_count_our_packets_for_a_stranger() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let _ = s.ping(IP_R.into(), Duration::secs(5), T0);
    let _ = s.ping(IP_B.into(), Duration::secs(5), T0);
    drain(&mut s);
    s.receive(c, &arp_reply(MAC_R, IP_R, MAC_A, IP_A), T0);
    s.receive(c, &arp_reply(MAC_B, IP_B, MAC_A, IP_A), T0);
    drain(&mut s);
    let mut ids = Vec::new();
    for to in [IP_R, IP_B, IP_R, IP_B, IP_R] {
        let _ = s.ping(to.into(), Duration::secs(5), T0);
        ids.push(sent_v4(&drain(&mut s)[0]).1.ident);
    }
    let one_by_one = ids.windows(2).all(|w| w[1] == w[0].wrapping_add(1));
    assert!(!one_by_one, "one counter for everyone: {ids:?}");
}

#[test]
fn the_misplaced_hop_by_hop_pointer() {
    // Fixed header -> destination options (at 40) -> hop-by-hop (at 48): the field in error is
    // byte 40, the next-header field that names hop-by-hop.
    let body = [0u8, 0, 1, 4, 0, 0, 0, 0, protocol::NO_NEXT, 0, 1, 4, 0, 0, 0, 0];
    let f = frame_v6(MAC_A, V6_VICTIM, LL_A, protocol::DEST_OPTIONS, 64, &body);
    assert_eq!(ipv6::parse(&f[14..]).unwrap_err().problem, Some((1, 40)));
}

#[test]
fn a_tentative_address_doesnt_answer_pings() {
    // RFC 4862, section 5.4: packets to a tentative address are silently discarded.
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    s.add_ipv6(c, global(G, false, AddressState::Tentative));
    let mut m = Vec::new();
    icmpv6::write_echo(&mut m, V6_VICTIM, G, false, 1, 1, b"abc");
    s.receive(c, &frame_v6(MAC_A, V6_VICTIM, G, protocol::ICMPV6, 64, &m), T0);
    assert_eq!(drain(&mut s).len(), 0);
}

#[test]
fn a_card_with_only_a_link_local_address_isnt_the_way_out() {
    let (mut s, c0) = stack(1, MAC_A, IP_A, LL_A);
    s.add_ipv6_router(c0, V6_VICTIM, Time(u64::MAX));
    let c1 = s.add_card(MAC_B, 1500);
    s.set_link_static(c1, None);
    s.add_ipv6(c1, global(G, false, AddressState::Preferred));
    s.add_ipv6_router(c1, V6_VICTIM, Time(u64::MAX));
    let r = s.route(Ipv6Addr::new(0x2606, 0x4700, 0, 0, 0, 0, 0, 1).into(), None).unwrap();
    assert_eq!((r.card, r.src), (c1, IpAddr::V6(G)));
}

#[test]
fn a_link_local_dns_server_is_asked_on_its_own_card() {
    let (mut s, _c0) = stack(1, MAC_A, IP_A, LL_A);
    let c1 = s.add_card(MAC_B, 1500);
    s.set_link_static(c1, None);
    s.add_ipv6(c1, global(LL_B, false, AddressState::Preferred));
    // What a router's advertisement on card 1 gives.
    s.cards[1].slaac.dns.push((V6_VICTIM, None));
    let mut r = crate::dns::Resolver::default();
    r.resolve(&mut s, "www.test.pbr", T0).unwrap();
    let mut cards = Vec::new();
    while let Some((c, _)) = s.transmit() {
        cards.push(c);
    }
    assert!(cards.iter().all(|c| *c == c1), "asked on {cards:?}");
}

#[test]
fn a_first_fragment_without_its_whole_header_chain_is_refused() {
    // RFC 8200, section 4.5, and RFC 7112: the first piece must reach the UDP header.
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let sock = s.udp_open(7000).unwrap();
    let mut u = Vec::new();
    let ps = pseudo(V6_VICTIM.into(), LL_A.into(), protocol::UDP, 12);
    udp::write(&mut u, 53, 7000, b"data", ps);
    let mut whole = std::vec![protocol::UDP, 1, 1, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    whole.extend(&u);
    for (off, more, piece) in [(0usize, 1u8, &whole[..8]), (8, 0, &whole[8..])] {
        let mut p = std::vec![protocol::DEST_OPTIONS, 0, 0, off as u8 | more, 0, 0, 0, 3];
        p.extend(piece);
        s.receive(c, &frame_v6(MAC_A, V6_VICTIM, LL_A, protocol::FRAGMENT, 64, &p), T0);
    }
    assert!(s.udp_receive(sock).is_none(), "delivered");
}

/// (This one passes: the same connection with no temporary address on the answering side.)
#[test]
fn control_without_a_temporary_address_it_connects() {
    let mut w = Wire::new();
    w.a.add_ipv6(w.ca, global(G_B, false, AddressState::Preferred));
    w.b.add_ipv6(w.cb, global(G, false, AddressState::Preferred));
    w.b.tcp_listen(80).unwrap();
    let id =
        w.a.tcp_connect(G.into(), 80, None, SharedBuffers::new(4096, 4096).boxed(), w.now).unwrap();
    w.settle();
    assert_eq!(w.a.tcp_state(id), Some(TcpState::Established));
}

/// One app's 256 sockets, never read, filled over loopback: what the service then holds.
#[test]
fn one_apps_unread_datagrams_are_bounded() {
    let (mut s, _) = stack(1, MAC_A, IP_A, LL_A);
    let from = s.udp_open(0).unwrap();
    let data = std::vec![0u8; 65000];
    let mut all = Vec::new();
    for _ in 0..255 {
        let to = s.udp_open(0).unwrap();
        all.push(to);
        let port = s.udp_port(to).unwrap();
        for _ in 0..4 {
            s.udp_send(from, Ipv4Addr::LOCALHOST.into(), port, &data, None, T0).unwrap();
        }
        drain(&mut s);
    }
    let mut held = 0;
    for to in all {
        while let Some(d) = s.udp_receive(to) {
            held += d.data.len();
        }
    }
    assert!(held <= 16 << 20, "{} MiB of the service's memory", held >> 20);
}

/// One app's unread datagrams take none of another's room.
#[test]
fn unread_datagrams_are_counted_by_who_owns_them() {
    let (mut s, _) = stack(1, MAC_A, IP_A, LL_A);
    let from = s.udp_open(0).unwrap();
    let data = std::vec![0u8; 65000];
    let fill = |s: &mut Stack, to: UdpId| {
        let port = s.udp_port(to).unwrap();
        s.udp_send(from, Ipv4Addr::LOCALHOST.into(), port, &data, None, T0).unwrap();
        drain(s);
        s.udp_receive(to).is_some()
    };
    let greedy: Vec<UdpId> = (0..100).map(|i| s.udp_open_for(1, 7000 + i).unwrap()).collect();
    for to in &greedy {
        let port = s.udp_port(*to).unwrap();
        s.udp_send(from, Ipv4Addr::LOCALHOST.into(), port, &data, None, T0).unwrap();
        drain(&mut s);
    }
    let last = *greedy.last().unwrap();
    assert!(!fill(&mut s, last), "its share is full");
    let other = s.udp_open_for(2, 7100).unwrap();
    assert!(fill(&mut s, other));
    // Closing its sockets gives the room back.
    for to in &greedy[..99] {
        s.udp_close(*to);
    }
    assert!(fill(&mut s, last));
}

/// An app with only `local` sends to neighbours that aren't there. (On IPv4 a /24 has 254; on
/// IPv6 every link has 2^64.)
#[test]
fn one_apps_dead_neighbours_dont_shut_out_the_router() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let app = s.udp_open(0).unwrap();
    let other = s.udp_open(0).unwrap();
    // The router is known, and used.
    s.udp_send(other, IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)), 53, b"x", None, T0).unwrap();
    drain(&mut s);
    s.receive(c, &arp_reply(MAC_R, IP_R, MAC_A, IP_A), T0);
    assert_eq!(drain(&mut s).len(), 1, "to the router");
    // Quiet for a minute and a half, so its entry goes stale; then the app begins.
    let mut now = T0;
    while now < T0 + Duration::secs(90) {
        now = s.poll(now).filter(|t| *t > now).unwrap_or(T0 + Duration::secs(90));
        s.poll(now);
        drain(&mut s);
    }
    let mut n = 0u16;
    let mut spray = |s: &mut Stack, now| {
        for _ in 0..300 {
            n += 1;
            let to = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0xdead, n);
            assert!(s.is_local(IpAddr::V6(to)));
            let _ = s.udp_send(app, IpAddr::V6(to), 9, b"x", None, now);
        }
    };
    spray(&mut s, now);
    let sent = drain(&mut s).len();
    assert!(sent <= 300);
    // Another app's datagram for the internet, and the router answering any question it is asked.
    let mut through = 0;
    for _ in 0..30 {
        let _ = s.udp_send(other, IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)), 53, b"x", None, now);
        for f in drain(&mut s) {
            let e = ethernet::parse(&f).unwrap();
            if e.ethertype == ethernet::ethertype::ARP {
                s.receive(c, &arp_reply(MAC_R, IP_R, MAC_A, IP_A), now);
            } else if e.dst == MAC_R {
                through += 1;
            }
        }
        now = now + Duration::secs(1);
        s.poll(now);
        spray(&mut s, now);
    }
    assert!(through >= 25, "{through} of 30 datagrams left for the internet");
}

/// Pings that nobody answers, from one app.
#[test]
fn one_apps_pings_leave_room_for_others() {
    let (mut s, _) = stack(1, MAC_A, IP_A, LL_A);
    let dead = IpAddr::V4(IP_B);
    // A greedy app is told "too many" at some point...
    while s.ping_for(1, None, dead, Duration::secs(60), T0).is_ok() {}
    // ...and another app can still ping.
    let local = IpAddr::V4(Ipv4Addr::LOCALHOST);
    assert!(s.ping_for(2, None, local, Duration::secs(1), T0).is_ok());
}

/// Two apps, neither with the right to listen: "an app can reach no other app over loopback"
/// (note 0038, section 5), even if both try. Each reaches itself, and one that may listen.
#[test]
fn apps_without_listen_cant_reach_each_other_over_loopback() {
    let mut s = Stack::new([1; 32]);
    let here = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let ids = [1, 1, 2].map(|app| s.udp_open_for(app, 0).unwrap());
    let ports = ids.map(|i| s.udp_port(i).unwrap());
    for (i, id) in ids.into_iter().enumerate() {
        for port in ports {
            s.udp_send(id, here, port, &[i as u8], None, T0).unwrap();
        }
    }
    drain(&mut s);
    let heard = |s: &mut Stack, id| {
        let mut v: Vec<u8> = core::iter::from_fn(|| s.udp_receive(id)).map(|d| d.data[0]).collect();
        v.sort();
        v
    };
    assert_eq!(heard(&mut s, ids[0]), [0, 1]);
    assert_eq!(heard(&mut s, ids[2]), [2]);
    let server = s.udp_open_for(2, 7000).unwrap();
    s.udp_send(ids[0], here, 7000, b"q", None, T0).unwrap();
    s.udp_send(server, here, ports[0], b"a", None, T0).unwrap();
    drain(&mut s);
    assert_eq!(heard(&mut s, server), [b'q']);
    assert_eq!(heard(&mut s, ids[0]), [b'a']);
}

/// A socket on a port nobody asked for by number hears from whom it has sent to, and no other.
#[test]
fn a_chosen_port_hears_only_answers() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let id = s.udp_open(0).unwrap();
    let port = s.udp_port(id).unwrap();
    let from = |ip| frame_v4(MAC_A, ip, IP_A, protocol::UDP, &udp_v4(ip, IP_A, 9, port, b"x"));
    s.receive(c, &from(IP_B), T0);
    assert!(s.udp_receive(id).is_none());
    s.udp_send(id, IP_B.into(), 9, b"q", None, T0).unwrap();
    s.receive(c, &from(IP_B), T0);
    s.receive(c, &from(IP_R), T0);
    assert_eq!(s.udp_receive(id).unwrap().from, IpAddr::V4(IP_B));
    assert!(s.udp_receive(id).is_none());
    // A question to everyone may be answered by anyone on the network.
    s.udp_send(id, Ipv4Addr::BROADCAST.into(), 9, b"q", None, T0).unwrap();
    s.receive(c, &from(IP_R), T0);
    assert_eq!(s.udp_receive(id).unwrap().from, IpAddr::V4(IP_R));
}
