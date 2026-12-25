// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What the review of 25 December 2026 found that a neighbour on the same network could do, or that
//! an honest network could suffer (note 0038, Changes): each of these failed then.

use super::*;

/// One prefix option: prefix, length, flags (0x80 on-link, 0x40 autonomous), valid, preferred.
type P = (Ipv6Addr, u8, u8, u32, u32);

fn nd(from: Ipv6Addr, dst: Ipv6Addr, mut m: Vec<u8>) -> Vec<u8> {
    let c = pseudo(from.into(), dst.into(), protocol::ICMPV6, m.len()).add_bytes(&m).finish();
    m[2..4].copy_from_slice(&c.to_be_bytes());
    m
}

fn ra_body(from: Ipv6Addr, hop: u8, life: u16, ps: &[P], dns: &[(Ipv6Addr, u32)]) -> Vec<u8> {
    let mut m = Vec::from([icmpv6::kind::ROUTER_ADVERTISEMENT, 0, 0, 0, hop, 0]);
    m.extend_from_slice(&life.to_be_bytes());
    m.extend_from_slice(&[0; 8]);
    for (a, len, flags, valid, preferred) in ps {
        m.extend_from_slice(&[3, 4, *len, *flags]);
        m.extend_from_slice(&valid.to_be_bytes());
        m.extend_from_slice(&preferred.to_be_bytes());
        m.extend_from_slice(&[0; 4]);
        m.extend_from_slice(&a.octets());
    }
    for (a, l) in dns {
        m.extend_from_slice(&[25, 3, 0, 0]);
        m.extend_from_slice(&l.to_be_bytes());
        m.extend_from_slice(&a.octets());
    }
    nd(from, ip::ALL_NODES, m)
}

fn to_all(from: Ipv6Addr, m: &[u8]) -> Vec<u8> {
    let all = ip::ALL_NODES;
    frame_v6(Mac::for_ipv6_multicast(all), from, all, protocol::ICMPV6, 255, m)
}

fn ra(from: Ipv6Addr, hop: u8, life: u16, ps: &[P]) -> Vec<u8> {
    to_all(from, &ra_body(from, hop, life, ps, &[]))
}

const P1: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 0);
const LL_R2: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x22);
const FAR: Ipv6Addr = Ipv6Addr::new(0x2606, 0x4700, 0, 0, 0, 0, 0, 1);
const FAR4: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 9);
const ME: Ipv4Addr = OFFERED;

/// `n` prefixes, 3fff:0:tag:i::/64.
fn many(tag: u16, n: u16, flags: u8, valid: u32, preferred: u32) -> Vec<P> {
    (0..n)
        .map(|i| (Ipv6Addr::new(0x3fff, 0, tag, i, 0, 0, 0, 0), 64, flags, valid, preferred))
        .collect()
}

fn under(s: &Stack, c: CardId, p: Ipv6Addr) -> Vec<Ipv6Address> {
    s.ipv6(c).iter().filter(|a| same_prefix_v6(a.addr, p, 64)).copied().collect()
}

/// A DHCP answer as most real servers send it to a client that left the broadcast flag clear: in a
/// frame to its card, addressed to the address offered (RFC 2131, section 4.1).
fn dhcp_unicast(kind: u8, xid: u32, yiaddr: Ipv4Addr, options: &[u8]) -> Vec<u8> {
    let mut o = Vec::from([53, 1, kind, 54, 4]);
    o.extend_from_slice(&SERVER.octets());
    o.extend_from_slice(options);
    let mut m = Vec::new();
    dhcp::write_reply(&mut m, xid, MAC_A, yiaddr, &o);
    frame_v4(MAC_A, SERVER, yiaddr, protocol::UDP, &udp_v4(SERVER, yiaddr, 67, 68, &m))
}

const USUAL: [u8; 18] = [1, 4, 255, 255, 255, 0, 3, 4, 192, 168, 77, 1, 51, 4, 0, 0, 0x0e, 0x10];

/// Plays an ordinary DHCP server, unicasting, that hands out `addr`, from `now` until `until`.
/// Answers how many requests it had.
fn serve(
    s: &mut Stack,
    c: CardId,
    addr: Ipv4Addr,
    options: &[u8],
    from: Time,
    until: Time,
) -> usize {
    let (mut now, mut heard) = (from, 0);
    loop {
        s.poll(now);
        while let Some((_, f)) = s.transmit() {
            if let Some(d) = sent_dhcp(&f) {
                heard += 1;
                let k = match d.kind {
                    dhcp::kind::DISCOVER => dhcp::kind::OFFER,
                    dhcp::kind::REQUEST if d.options.contains_key(&54) || d.ciaddr == addr => {
                        dhcp::kind::ACK
                    }
                    // INIT-REBOOT for an address it doesn't know: silent (RFC 2131, 4.3.2).
                    _ => continue,
                };
                s.receive(c, &dhcp_unicast(k, d.xid, addr, options), now);
            } else if let Some(a) = arps(&[f]).first()
                && a.op == arp::REQUEST
                && a.target_ip == SERVER
            {
                s.receive(c, &arp_reply(MAC_R, SERVER, MAC_A, a.sender_ip), now);
            }
            if heard > 500 {
                return heard;
            }
        }
        let next = s.poll(now);
        if s.has_frames() {
            now = now + Duration::ms(1);
            continue;
        }
        let Some(next) = next.filter(|t| *t <= until) else { return heard };
        now = next.max(now + Duration::ms(1));
    }
}

// ---- DHCP

#[test]
fn dhcp_still_works_once_a_link_local_address_was_taken() {
    // The machine starts faster than the router (a power cut): 169.254.x.x, then DHCP comes.
    let (mut s, c) = dhcp_stack();
    let (_, now) = run_until(&mut s, T0, T0 + Duration::secs(40));
    assert!(linklocal::is_link_local(s.ipv4(c).unwrap().addr));
    let heard = serve(&mut s, c, ME, &USUAL, now, now + Duration::secs(3600));
    assert_eq!(s.ipv4(c).map(|i| i.addr), Some(ME), "after an hour and {heard} DISCOVERs");
}

#[test]
fn dhcp_works_on_a_new_network_after_an_old_lease() {
    // Leased at home, plugged in at work, where the server is silent about addresses not its own.
    let (mut s, c, now) = leased();
    s.set_link(c, false, now);
    let now = now + Duration::secs(600);
    s.set_link(c, true, now);
    let new = Ipv4Addr::new(192, 168, 77, 9);
    serve(&mut s, c, new, &USUAL, now, now + Duration::secs(3600));
    assert_eq!(s.ipv4(c).map(|i| i.addr), Some(new));
}

#[test]
fn an_address_is_let_go_when_rebooting_gets_no_answer() {
    let (mut s, c, now) = leased();
    s.set_link(c, false, now);
    let now = now + Duration::secs(5);
    s.set_link(c, true, now);
    // Asks four times in about a minute, then forgets the lease.
    let mut t = now;
    while s.lease(c).is_some() {
        t = t + Duration::secs(1);
        run_until(&mut s, t, t);
        assert!(t < now + Duration::secs(100));
    }
    assert_eq!(s.ipv4(c), None, "the lease is gone, and so must its address be");
}

#[test]
fn a_lease_that_ended_while_unplugged_isnt_used() {
    let (mut s, c, now) = leased(); // an hour's lease
    s.set_link(c, false, now);
    let now = now + Duration::secs(86400);
    s.set_link(c, true, now);
    assert!(s.lease(c).is_none());
    assert_eq!(s.ipv4(c), None, "an address whose lease ended a day ago is in use");
}

#[test]
fn a_link_local_address_isnt_used_unchecked_after_the_link_returns() {
    let (mut s, c) = dhcp_stack();
    let (_, now) = run_until(&mut s, T0, T0 + Duration::secs(30));
    assert!(s.ipv4(c).is_some());
    s.set_link(c, false, now);
    s.set_link(c, true, now + Duration::secs(100));
    assert_eq!(s.ipv4(c), None, "RFC 3927, section 2.2: probe again when the link comes up");
}

#[test]
fn a_server_that_offers_then_refuses_isnt_asked_without_pause() {
    let (mut s, c) = dhcp_stack();
    let mut sent = 0;
    for _ in 0..1000 {
        // All in the same instant.
        for f in drain(&mut s) {
            let Some(d) = sent_dhcp(&f) else { continue };
            sent += 1;
            let k =
                if d.kind == dhcp::kind::DISCOVER { dhcp::kind::OFFER } else { dhcp::kind::NAK };
            s.receive(c, &dhcp_reply(k, d.xid, OFFERED, 3600), T0);
        }
    }
    assert!(sent < 20, "{sent} broadcasts in one instant");
}

#[test]
fn a_renewal_time_of_zero_doesnt_renew_without_pause() {
    let (mut s, c) = dhcp_stack();
    let mut o = Vec::from(USUAL);
    o.extend_from_slice(&[58, 4, 0, 0, 0, 0]); // T1 = 0
    let heard = serve(&mut s, c, ME, &o, T0, T0 + Duration::secs(60));
    assert!(heard < 20, "{heard} DHCP requests in under a minute");
}

#[test]
fn a_refusal_from_a_server_not_asked_is_ignored() {
    // Two servers on a network; the one not chosen says no.
    let (mut s, c) = dhcp_stack();
    let d = sent_dhcp(&drain(&mut s)[0]).unwrap();
    s.receive(c, &dhcp_reply(dhcp::kind::OFFER, d.xid, OFFERED, 3600), T0);
    let r = sent_dhcp(&drain(&mut s)[0]).unwrap();
    let mut m = Vec::new();
    dhcp::write_reply(
        &mut m,
        r.xid,
        MAC_A,
        Ipv4Addr::UNSPECIFIED,
        &[53, 1, 6, 54, 4, 192, 168, 77, 2],
    );
    let from = Ipv4Addr::new(192, 168, 77, 2);
    let b = Ipv4Addr::BROADCAST;
    s.receive(
        c,
        &frame_v4(Mac::BROADCAST, from, b, protocol::UDP, &udp_v4(from, b, 67, 68, &m)),
        T0,
    );
    s.receive(c, &dhcp_reply(dhcp::kind::ACK, r.xid, OFFERED, 3600), T0);
    run_until(&mut s, T0, T0 + Duration::secs(9));
    assert_eq!(s.ipv4(c).map(|i| i.addr), Some(OFFERED));
}

#[test]
fn a_mask_of_31_bits_works() {
    // RFC 3021: two addresses, no broadcast.
    answers_with_mask(254, Ipv4Addr::new(192, 168, 77, 151));
}

#[test]
fn a_mask_of_32_bits_works() {
    // As some clouds give: every other machine is reached through the router.
    answers_with_mask(255, Ipv4Addr::new(192, 168, 77, 1));
}

fn answers_with_mask(mask: u8, router: Ipv4Addr) {
    {
        let (mut s, c) = dhcp_stack();
        let mut o = Vec::from([1, 4, 255, 255, 255, mask, 3, 4]);
        o.extend_from_slice(&router.octets());
        o.extend_from_slice(&[51, 4, 0, 0, 0x0e, 0x10]);
        serve(&mut s, c, ME, &o, T0, T0 + Duration::secs(20));
        assert_eq!(s.ipv4(c).map(|i| i.addr), Some(ME));
        drain(&mut s);
        // The router pings us.
        s.receive(
            c,
            &frame_v4(MAC_A, router, ME, protocol::ICMP, &echo_v4(false, 1, 1)),
            T0 + Duration::secs(20),
        );
        assert!(
            !drain(&mut s).is_empty(),
            "/{}: a ping from the router goes unanswered",
            24 + mask.count_ones()
        );
    }
}

#[test]
fn a_conflict_over_a_leased_169_254_address_reaches_dhcp() {
    let (mut s, c) = dhcp_stack();
    let ll = Ipv4Addr::new(169, 254, 9, 9);
    serve(&mut s, c, ll, &USUAL, T0, T0 + Duration::secs(20));
    assert_eq!(s.ipv4(c).map(|i| i.addr), Some(ll));
    for _ in 0..2 {
        s.receive(c, &arp_reply(MAC_B, ll, Mac::BROADCAST, ll), T0 + Duration::secs(21));
    }
    assert_eq!(s.ipv4(c).is_some(), s.lease(c).is_some(), "a lease with no address");
}

// ---- timers

#[test]
fn frames_left_from_before_the_link_went_down_dont_spin_the_service() {
    // `services/net` handles "link down" before the frames still waiting in the card's ring.
    let (mut s, c, now) = slaac_ready();
    s.set_link(c, false, now);
    s.receive(c, &ra_frame(86400, 14400), now);
    let mut now = now;
    for _ in 0..100 {
        while s.transmit().is_some() {}
        let Some(t) = s.poll(now) else { return };
        if t > now {
            now = t;
        } else {
            now = now + Duration::ms(1000);
        }
    }
    assert!(
        s.poll(now).is_none_or(|t| t > now),
        "due in the past after 100 rounds: the service never sleeps"
    );
}

// ---- the neighbour cache

/// `n` pings a second for three seconds from made-up neighbours, then we need the router.
fn router_found_under_pings(size: usize, per_second: u64) -> bool {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let data = std::vec![0u8; size];
    let mut n = 0u32;
    for ms in 0..3000u64 {
        let now = T0 + Duration::ms(ms);
        s.poll(now);
        if ms % (1000 / per_second) == 0 {
            n += 1;
            let from = Ipv6Addr::new(0xfe80, 0, 0, 0, 1, 0, (n >> 16) as u16, n as u16);
            let mut m = Vec::new();
            icmpv6::write_echo(&mut m, from, LL_A, false, 1, 1, &data);
            // (Large ones arrive in fragments; handed over whole here, as reassembly would.)
            let f = frame_v6(MAC_A, from, LL_A, protocol::ICMPV6, 64, &m);
            s.receive(c, &f, now);
        }
        drain(&mut s);
    }
    // An ordinary full-size datagram, the first for a while.
    let now = T0 + Duration::secs(3);
    let sock = s.udp_open(0).unwrap();
    let _ = s.udp_send(sock, FAR4.into(), 9, &[0; 1400], None, now);
    arps(&drain(&mut s)).iter().any(|a| a.target_ip == IP_R)
}

#[test]
fn a_hundred_small_pings_a_second_from_made_up_neighbours_leave_room() {
    assert!(
        router_found_under_pings(8, 100),
        "the cache is full: we don't even ask for the router"
    );
}

#[test]
fn five_large_pings_a_second_from_made_up_neighbours_leave_room() {
    assert!(router_found_under_pings(60_000, 5), "the waiting bytes are full: we don't even ask");
}

#[test]
fn made_up_neighbours_dont_evict_the_router() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    s.ping(IP_R.into(), Duration::secs(1), T0).unwrap();
    s.receive(c, &arp_reply(MAC_R, IP_R, MAC_A, IP_A), T0);
    // Idle for a minute, so the entry is stale: still good.
    let (_, _) = run_until(&mut s, T0, T0 + Duration::secs(60));
    let start = T0 + Duration::secs(60);
    for i in 0..300u32 {
        let now = start + Duration::ms(u64::from(i) * 9);
        s.poll(now);
        let from = Ipv6Addr::new(0xfe80, 0, 0, 0, 1, 0, 0, i as u16);
        let mut m = Vec::new();
        icmpv6::write_echo(&mut m, from, LL_A, false, 1, 1, b"x");
        s.receive(c, &frame_v6(MAC_A, from, LL_A, protocol::ICMPV6, 64, &m), now);
    }
    drain(&mut s);
    s.ping(IP_R.into(), Duration::secs(1), start + Duration::ms(2700)).unwrap();
    assert!(!drain(&mut s).is_empty(), "nothing goes to the router, nor is it asked for");
}

// ---- SLAAC

#[test]
fn a_forged_zero_lifetime_doesnt_take_temporary_addresses_away() {
    let (mut s, c, now) = slaac_ready();
    s.receive(c, &ra_frame(86400, 14400), now);
    let (_, now) = run_until(&mut s, now, now + Duration::secs(3));
    // What a connection out uses.
    let IpAddr::V6(src) = s.route(FAR.into(), None).unwrap().src else { panic!() };
    s.receive(c, &ra_frame(0, 0), now);
    s.poll(now);
    assert!(
        s.ipv6(c).iter().any(|a| a.addr == src),
        "the address our connections use went at once"
    );
}

#[test]
fn a_finite_lifetime_replaces_an_infinite_one() {
    let (mut s, c, now) = slaac_ready();
    s.receive(c, &ra(LL_R, 64, 1800, &[(P1, 64, 0xc0, u32::MAX, u32::MAX)]), now);
    let a = under(&s, c, P1).iter().find(|a| !a.temporary).unwrap().addr;
    s.receive(c, &ra(LL_R, 64, 1800, &[(P1, 64, 0xc0, 86400, 14400)]), now);
    assert_eq!(s.card(c).slaac.valid_until(a), Some(Some(now + Duration::secs(86400))));
}

#[test]
fn the_on_link_flag_is_believed() {
    // RFC 5942, section 4: an address doesn't make its prefix on-link; only the L flag does.
    let (mut s, c, now) = slaac_ready();
    s.receive(c, &ra(LL_R, 64, 1800, &[(P1, 64, 0x40, 86400, 14400)]), now);
    let (_, _) = run_until(&mut s, now, now + Duration::secs(3));
    let other = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 0x77);
    assert_eq!(s.route(other.into(), None).unwrap().next, ip::Next::Neighbour(LL_R.into()));
}

#[test]
fn our_own_probe_sent_back_isnt_a_duplicate() {
    // A switch in a loop, or an access point, that repeats what we send back to us.
    let (mut s, c) = slaac_stack(1, MAC_A);
    let mut now = T0;
    while now < T0 + Duration::secs(20) {
        for f in drain(&mut s) {
            if f[0] & 1 != 0 {
                s.receive(c, &f, now + Duration(1000));
            }
        }
        now = now + Duration::ms(10);
        s.poll(now);
    }
    assert!(s.ipv6(c).iter().any(|a| a.state == AddressState::Preferred), "no IPv6 at all");
}

#[test]
fn a_neighbour_objecting_to_every_temporary_address_is_given_up_on() {
    let (mut s, c, start) = slaac_ready();
    s.receive(c, &ra(LL_R, 64, 1800, &[(P1, 64, 0x40, 86400, 86400)]), start);
    let (mut now, mut objections) = (start, 0);
    while now < start + Duration::secs(120) {
        now = now + Duration::ms(20);
        s.poll(now);
        for f in drain(&mut s) {
            let Some((src, _, icmpv6::kind::NEIGHBOUR_SOLICITATION, m)) = icmpv6_sent(&f) else {
                continue;
            };
            let mut t = [0; 16];
            t.copy_from_slice(&m[8..24]);
            let t = Ipv6Addr::from(t);
            if src.is_unspecified() && s.ipv6(c).iter().any(|a| a.addr == t && a.temporary) {
                objections += 1;
                let mut na = Vec::new();
                icmpv6::write_advertisement(&mut na, LL_B, ip::ALL_NODES, t, MAC_B, false);
                s.receive(c, &to_all(LL_B, &na), now);
            }
        }
    }
    assert!(objections <= 6, "{objections} addresses tried in two minutes from one advertisement");
}

#[test]
fn one_advertisement_doesnt_shut_out_the_real_router_for_good() {
    let (mut s, c, now) = slaac_ready();
    // A stranger's one frame, before the router has spoken. Then it leaves.
    let dns: Vec<_> =
        (0..4).map(|i| (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, i), u32::MAX)).collect();
    let m = ra_body(LL_B, 64, 0, &many(1, 16, 0xc0, u32::MAX, 0), &dns);
    s.receive(c, &to_all(LL_B, &m), now);
    // A month later.
    let now = now + Duration::secs(30 * 86400);
    s.poll(now);
    let real = ra_body(LL_R, 64, 1800, &[(P1, 64, 0xc0, 86400, 14400)], &[(DNS6, 3600)]);
    s.receive(c, &to_all(LL_R, &real), now);
    let dns = s.dns_servers().contains(&(DNS6.into(), None));
    assert!(
        !under(&s, c, P1).is_empty() && dns,
        "address: {}, DNS: {dns}",
        !under(&s, c, P1).is_empty()
    );
}

#[test]
fn a_connection_a_day_whose_prefix_changes_daily_keeps_working() {
    // Providers that change the prefix each night, a router that says "valid for 30 days,
    // preferred for 7" (RFC 4861's own defaults) and forgets the old one: RFC 8978.
    let (mut s, c, mut now) = slaac_ready();
    for day in 0..20u16 {
        let p = Ipv6Addr::new(0x2001, 0xdb8, 0x100 + day, 0, 0, 0, 0, 0);
        s.receive(c, &ra(LL_R, 64, 1800, &[(p, 64, 0xc0, 2_592_000, 604_800)]), now);
        run_until(&mut s, now, now + Duration::secs(3));
        assert!(!under(&s, c, p).is_empty(), "no address on day {}", day + 1);
        now = now + Duration::secs(86400);
        s.poll(now);
        while s.transmit().is_some() {}
    }
}

#[test]
fn temporary_addresses_stay_within_their_cap_and_leave_room() {
    // One prefix, two advertisements in turn: preferred 6 s with the autonomous flag, then for
    // ever without it (which moves the prefix's lifetime but not its addresses').
    let (mut s, c, start) = slaac_ready();
    let mut now = start;
    let evil = many(1, 1, 0xc0, u32::MAX, 0)[0].0;
    for _ in 0..80 {
        s.receive(c, &ra(LL_B, 64, 0, &[(evil, 64, 0x40, u32::MAX, 6)]), now);
        s.receive(c, &ra(LL_B, 64, 0, &[(evil, 64, 0x80, u32::MAX, u32::MAX)]), now);
        run_until(&mut s, now, now + Duration::secs(2));
        now = now + Duration::secs(2);
    }
    let n = s.ipv6(c).len();
    assert!(n <= 64);
    // The stranger goes. An hour later the network's own router speaks.
    now = now + Duration::secs(3600);
    s.poll(now);
    s.receive(c, &ra(LL_R, 64, 1800, &[(P1, 64, 0xc0, 86400, 14400)]), now);
    assert!(!under(&s, c, P1).is_empty(), "{n} addresses, and none for the real network");
}

#[test]
fn temporary_addresses_keep_their_random_share_of_a_day() {
    // RFC 8981, section 3.4, step 1: never preferred longer than a day *less DESYNC_FACTOR*.
    let mut lives = Vec::new();
    for seed in 1..5 {
        let (mut s, c) = slaac_stack(seed, MAC_A);
        let (_, now) = run_until(&mut s, T0, T0 + Duration::secs(3));
        let r = ra(LL_R, 64, 1800, &[(P1, 64, 0xc0, u32::MAX, u32::MAX)]);
        s.receive(c, &r, now);
        let start = now;
        let mut now = now;
        while under(&s, c, P1).iter().filter(|a| a.temporary).count() < 2 {
            let next = now + Duration::secs(300);
            run_until(&mut s, now, next);
            now = next;
            s.receive(c, &r, now);
        }
        lives.push((now - start).0 / 1_000_000_000);
    }
    assert!(lives.iter().any(|l| *l != lives[0]), "every machine changes after {} s", lives[0]);
}

#[test]
fn a_dead_routers_place_is_taken_by_a_live_one() {
    let (mut s, c, now) = slaac_ready();
    let p = [(P1, 64, 0xc0, 86400, 14400)];
    s.receive(c, &ra(LL_R, 64, 1800, &p), now);
    s.receive(c, &ra(LL_R2, 64, 1800, &p), now);
    let (_, mut now) = run_until(&mut s, now, now + Duration::secs(3));
    // LL_R dies. LL_R2 lives, answers solicitations, and advertises itself every minute.
    let sock = s.udp_open(0).unwrap();
    let end = now + Duration::secs(600);
    let mut got = 0;
    while now < end {
        now = now + Duration::secs(1);
        if ((end - now).0 / 1_000_000_000).is_multiple_of(60) {
            s.receive(c, &ra(LL_R2, 64, 1800, &p), now);
        }
        s.poll(now);
        let _ = s.udp_send(sock, FAR.into(), 9, b"x", None, now);
        for f in drain(&mut s) {
            let e = ethernet::parse(&f).unwrap();
            if e.dst == MAC_B {
                got += 1;
            }
            if let Some((src, _, icmpv6::kind::NEIGHBOUR_SOLICITATION, m)) = icmpv6_sent(&f)
                && m[8..24] == LL_R2.octets()
            {
                let mut na = Vec::new();
                icmpv6::write_advertisement(&mut na, LL_R2, src, LL_R2, MAC_B, true);
                s.receive(c, &frame_v6(MAC_A, LL_R2, src, protocol::ICMPV6, 255, &na), now);
            }
        }
    }
    assert!(got > 0, "600 datagrams in ten minutes, none by the router that works");
}

#[test]
fn a_neighbour_that_says_it_is_no_router_stops_being_one() {
    // RFC 4861, section 7.2.5: a MUST.
    let (mut s, c, now) = slaac_ready();
    s.receive(c, &ra(LL_R, 64, 1800, &[(P1, 64, 0xc0, 86400, 14400)]), now);
    let (_, now) = run_until(&mut s, now, now + Duration::secs(3));
    let sock = s.udp_open(0).unwrap();
    s.udp_send(sock, FAR.into(), 9, b"x", None, now).unwrap();
    let us = s.ipv6(c)[0].addr;
    let mut na = Vec::new();
    icmpv6::write_advertisement(&mut na, LL_R, us, LL_R, MAC_R, true); // the router flag clear
    s.receive(c, &frame_v6(MAC_A, LL_R, us, protocol::ICMPV6, 255, &na), now);
    assert!(s.ipv6_routers(c).is_empty());
}

#[test]
fn an_advertisement_from_no_default_router_doesnt_end_our_asking() {
    // RFC 4861, section 6.3.7: asking stops at an advertisement with a router lifetime above zero.
    let (mut s, c) = slaac_stack(1, MAC_A);
    s.receive(c, &ra(LL_B, 0, 0, &[]), T0); // as Thread border routers send
    let (out, _) = run_until(&mut s, T0, T0 + Duration::secs(15));
    let asked = out.iter().filter_map(|f| icmpv6_sent(f)).filter(|x| x.2 == 133).count();
    assert!(asked > 0, "never asks for the real router");
}

#[test]
fn a_forged_hop_limit_of_one_doesnt_cut_us_off() {
    // CVE-2015-2922 and its kin.
    let (mut s, c, now) = slaac_ready();
    s.receive(c, &ra(LL_R, 0, 1800, &[(P1, 64, 0xc0, 86400, 14400)]), now);
    let (_, now) = run_until(&mut s, now, now + Duration::secs(3));
    s.receive(c, &ra(LL_B, 1, 0, &[]), now);
    // The real router says "unspecified" for ever after, which many do.
    s.receive(c, &ra(LL_R, 0, 1800, &[(P1, 64, 0xc0, 86400, 14400)]), now);
    let h = s.card(c).slaac.hop_limit;
    assert!(h.is_none_or(|h| h >= 32), "hop limit {h:?}: nothing gets past the first router");
}

#[test]
fn neighbour_discovery_in_fragments_is_ignored() {
    // RFC 6980, section 5: a MUST. Fragments are how forged ones pass a switch's RA guard.
    let (mut s, c, now) = slaac_ready();
    let m = ra_body(LL_B, 64, 1800, &many(1, 2, 0xc0, 86400, 14400), &[]);
    let all = ip::ALL_NODES;
    let cut = 40;
    for (offset, more, piece) in [(0, true, &m[..cut]), (cut, false, &m[cut..])] {
        let mut f = Vec::from([protocol::ICMPV6, 0]);
        f.extend_from_slice(&(offset as u16 | u16::from(more)).to_be_bytes());
        f.extend_from_slice(&7u32.to_be_bytes());
        f.extend_from_slice(piece);
        s.receive(
            c,
            &frame_v6(Mac::for_ipv6_multicast(all), LL_B, all, protocol::FRAGMENT, 255, &f),
            now,
        );
    }
    assert!(s.ipv6_routers(c).is_empty(), "a router learnt from fragments");
}

#[test]
fn a_new_address_is_announced_to_the_service_before_it_is_checked() {
    // The service sets the card's multicast filter when told `AddressesChanged`; RFC 4862, section
    // 5.4.2: join the solicited-node group before checking.
    let (mut s, c, now) = slaac_ready();
    s.receive(c, &ra(LL_R, 64, 1800, &[(P1, 64, 0xc0, 86400, 14400)]), now);
    let mut now = now;
    let probed = loop {
        now = s.poll(now).unwrap().max(now);
        s.poll(now);
        if drain(&mut s).iter().filter_map(|f| icmpv6_sent(f)).any(|x| x.2 == 135) {
            break true;
        }
    };
    assert!(probed && events(&mut s).contains(&Event::AddressesChanged(c)));
}

#[test]
fn an_mld1_router_is_answered_with_mld1() {
    // RFC 3810, section 8.2.1: a MUST. An MLDv1 query is 24 bytes.
    let (mut s, c, now) = slaac_ready();
    drain(&mut s);
    let mut q = Vec::from([icmpv6::kind::MLD_QUERY, 0, 0, 0, 0x03, 0xe8, 0, 0]);
    q.extend_from_slice(&[0; 16]);
    let q = nd(LL_R, ip::ALL_NODES, q);
    let all = ip::ALL_NODES;
    s.receive(c, &frame_v6(Mac::for_ipv6_multicast(all), LL_R, all, protocol::ICMPV6, 1, &q), now);
    let (out, _) = run_until(&mut s, now, now + Duration::secs(3));
    let kinds: Vec<u8> = out.iter().filter_map(|f| icmpv6_sent(f)).map(|x| x.2).collect();
    assert!(kinds.contains(&131), "sent only {kinds:?}");
}

#[test]
fn a_multicast_prefix_makes_no_address() {
    let (mut s, c, now) = slaac_ready();
    let bad = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0);
    s.receive(c, &ra(LL_B, 64, 1800, &[(bad, 64, 0xc0, 86400, 14400)]), now);
    run_until(&mut s, now, now + Duration::secs(3));
    assert!(s.ipv6(c).iter().all(|a| !a.addr.is_multicast()), "{:?}", s.ipv6(c));
}

// ---- IPv4 link-local

#[test]
fn link_local_addresses_are_never_sent_to_the_router() {
    // RFC 3927, section 2.6.2: a MUST. `network local` counts them as on this network.
    let (s, _) = stack(1, MAC_A, IP_A, LL_A);
    let a = Ipv4Addr::new(169, 254, 169, 254);
    assert!(s.is_local(a.into()));
    let r = s.route(a.into(), None);
    assert!(
        !matches!(r, Ok(ip::Route { next: ip::Next::Neighbour(IpAddr::V4(IP_R)), .. })),
        "{r:?}"
    );
}

// ---- everything at once

/// Random advertisements, claims, DHCP answers and time: no timer may stay in the past, and the
/// tables stay within their limits.
#[test]
fn random_neighbours_never_leave_a_timer_in_the_past() {
    let clock = std::time::Instant::now();
    let mut seed = 0u64;
    let mut runs = 0;
    while clock.elapsed().as_secs() < 5 {
        seed += 1;
        let mut b = [0; 32];
        b[..8].copy_from_slice(&seed.to_le_bytes());
        let mut r = Rng::new(b);
        let (mut s, c) = slaac_stack(seed as u8, MAC_A);
        let mut now = T0;
        let mut xid = 0;
        let mut up = true;
        let lives = [0u32, 1, 4, 5, 6, 10, 60, 7199, 7200, 7201, 90_000, 200_000, u32::MAX];
        for _ in 0..120 {
            match r.below(12) {
                0..=3 if up => {
                    let n = r.below(4) as u16;
                    let ps: Vec<P> = (0..n)
                        .map(|_| {
                            let l = |r: &mut Rng| lives[r.below(lives.len() as u64) as usize];
                            let mut p = many(
                                r.below(3) as u16,
                                1,
                                (r.below(4) * 64) as u8,
                                l(&mut r),
                                l(&mut r),
                            )[0];
                            p.0 = Ipv6Addr::from(u128::from(p.0) | u128::from(r.below(9)) << 64);
                            p
                        })
                        .collect();
                    let dns = [(DNS6, lives[r.below(13) as usize])];
                    let m = ra_body(LL_R, 0, r.below(3) as u16 * 900, &ps, &dns);
                    s.receive(c, &to_all(LL_R, &m), now);
                }
                4 if up => {
                    if let Some(a) = s.ipv6(c).get(r.below(6) as usize).copied() {
                        let mut na = Vec::new();
                        icmpv6::write_advertisement(
                            &mut na,
                            LL_B,
                            ip::ALL_NODES,
                            a.addr,
                            MAC_B,
                            false,
                        );
                        s.receive(c, &to_all(LL_B, &na), now);
                    }
                }
                5 | 6 if up => {
                    let k =
                        [dhcp::kind::OFFER, dhcp::kind::ACK, dhcp::kind::NAK][r.below(3) as usize];
                    s.receive(c, &dhcp_reply(k, xid, OFFERED, lives[r.below(13) as usize]), now);
                }
                7 if up => {
                    let a = s.ipv4(c).map_or(OFFERED, |i| i.addr);
                    s.receive(c, &arp_reply(MAC_B, a, Mac::BROADCAST, a), now);
                }
                8 if r.below(6) == 0 => {
                    up = !up;
                    s.set_link(c, up, now);
                }
                9 => now = now + Duration::secs(r.below(100_000)),
                10 => now = now + Duration::secs(r.below(3)),
                _ => now = now + Duration::ms(r.below(1500)),
            }
            // As the service does; three polls at one moment must be enough.
            let mut next = None;
            for _ in 0..3 {
                next = s.poll(now);
            }
            assert!(next.is_none_or(|t| t > now), "seed {seed}: due {next:?} at {now:?}");
            for f in drain(&mut s) {
                if let Some(d) = sent_dhcp(&f) {
                    xid = d.xid;
                }
            }
            events(&mut s);
            assert!(s.ipv6(c).len() <= 64);
        }
        runs += 1;
    }
    std::println!("{runs} runs");
}

#[path = "link_months_tests.rs"]
mod months;

#[path = "world_tests.rs"]
mod world;

#[path = "many_clients_tests.rs"]
mod many_clients;
