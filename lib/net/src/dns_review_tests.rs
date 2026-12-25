// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What the review of 25 December 2026 found in the resolver (note 0038, Changes): each of these
//! failed then. They use `dns_tests.rs`'s helpers.

use super::*;

use std::cell::Cell;
use std::rc::Rc;

/// The server's answers for `name`: the n-th question of type A gets `a(n, id)`; AAAA has none.
fn staged(
    n: &mut Net,
    name: &'static str,
    a: impl Fn(u32, u16) -> Vec<u8> + 'static,
) -> Rc<Cell<u32>> {
    let count = Rc::new(Cell::new(0));
    let c = count.clone();
    n.answer(name, kind::A, move |id| {
        c.set(c.get() + 1);
        a(c.get(), id)
    });
    n.answer(name, kind::AAAA, move |id| {
        response(id, 0, false, name, kind::AAAA, &[], Some((300, 60)))
    });
    count
}

fn good(id: u16) -> Vec<u8> {
    response(
        id,
        0,
        false,
        "www.test.pbr",
        kind::A,
        &[a_record("www.test.pbr", [192, 168, 77, 1], 300)],
        None,
    )
}

/// UDP says "too long"; TCP says SERVFAIL, and closes a moment later, while the next question
/// (the next server's turn) is on its way. That one would be answered.
#[test]
fn servfail_over_tcp_goes_on_to_the_next_server() {
    let mut n = Net::new();
    n.listen_tcp();
    n.r.resolve(&mut n.a, "www.test.pbr", n.now).unwrap();
    let mut conn: Option<(crate::stack::TcpId, SharedBuffers)> = None;
    let mut questions = 0;
    let mut held = None;
    for tick in 0..200 {
        for _ in 0..20 {
            while let Some((_, f)) = n.a.transmit() {
                n.b.receive(n.cb, &f, n.now);
            }
            while let Some((_, f)) = n.b.transmit() {
                n.a.receive(n.ca, &f, n.now);
            }
            while let Some(e) = n.a.event() {
                n.r.handle(&mut n.a, &e, n.now);
            }
            while let Some(e) = n.b.event() {
                match e {
                    Event::UdpReadable(_) => {
                        while let Some(d) = n.b.udp_receive(n.server) {
                            let id = u16::from_be_bytes([d.data[0], d.data[1]]);
                            if d.data.windows(5).any(|w| w == [b'r', 0, 0, 28, 0]) {
                                let m = response(
                                    id,
                                    0,
                                    false,
                                    "www.test.pbr",
                                    kind::AAAA,
                                    &[],
                                    Some((300, 60)),
                                );
                                n.b.udp_send(n.server, d.from, d.port, &m, None, n.now).unwrap();
                                continue;
                            }
                            questions += 1;
                            if questions == 1 {
                                let m = response(id, 0, true, "www.test.pbr", kind::A, &[], None);
                                n.b.udp_send(n.server, d.from, d.port, &m, None, n.now).unwrap();
                            } else {
                                held = Some((tick, d.from, d.port, id));
                            }
                        }
                    }
                    Event::TcpIncoming(l) => {
                        let t = n.b.tcp_accept(l).unwrap();
                        let b = SharedBuffers::new(70_000, 4096);
                        n.b.tcp_attach(0, t, b.boxed(), n.now).unwrap();
                        conn = Some((t, b));
                    }
                    Event::TcpReadable(t) => {
                        let b = &conn.as_ref().unwrap().1;
                        let q = b.0.borrow_mut().read_all();
                        if q.len() >= 4 {
                            let id = u16::from_be_bytes([q[2], q[3]]);
                            let m = response(id, 2, false, "www.test.pbr", kind::A, &[], None);
                            b.0.borrow_mut().write(&(m.len() as u16).to_be_bytes());
                            b.0.borrow_mut().write(&m);
                            n.b.tcp_ready(t, n.now);
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some((_, r)) = n.r.finished() {
            assert_eq!(
                r,
                Ok(alloc::vec![IpAddr::V4(IP_B)]),
                "after {questions} questions over UDP"
            );
            return;
        }
        n.now = n.now + Duration::ms(10);
        // 10 ms after SERVFAIL the server closes; 50 ms after the second question it is answered.
        if let Some((at, to, port, id)) = held {
            if tick == at {
                n.b.tcp_shutdown(conn.as_ref().unwrap().0, n.now);
            } else if tick >= at + 5 {
                n.b.udp_send(n.server, to, port, &good(id), None, n.now).unwrap();
                held = None;
            }
        }
        n.a.poll(n.now);
        n.b.poll(n.now);
        n.r.poll(&mut n.a, n.now);
    }
    panic!("no answer");
}

/// The first TCP connection stalls after part of an answer; the second gives a whole one.
#[test]
fn a_stalled_tcp_answer_doesnt_spoil_the_next() {
    let mut n = Net::new();
    n.listen_tcp();
    n.r.resolve(&mut n.a, "www.test.pbr", n.now).unwrap();
    let mut conns: Vec<(crate::stack::TcpId, SharedBuffers)> = Vec::new();
    let end = n.now + Duration::secs(40);
    while n.now < end {
        for _ in 0..20 {
            while let Some((_, f)) = n.a.transmit() {
                n.b.receive(n.cb, &f, n.now);
            }
            while let Some((_, f)) = n.b.transmit() {
                n.a.receive(n.ca, &f, n.now);
            }
            while let Some(e) = n.a.event() {
                n.r.handle(&mut n.a, &e, n.now);
            }
            while let Some(e) = n.b.event() {
                match e {
                    Event::UdpReadable(_) => {
                        while let Some(d) = n.b.udp_receive(n.server) {
                            let id = u16::from_be_bytes([d.data[0], d.data[1]]);
                            let aaaa = d.data.windows(5).any(|w| w == [b'r', 0, 0, 28, 0]);
                            let m = if aaaa {
                                response(
                                    id,
                                    0,
                                    false,
                                    "www.test.pbr",
                                    kind::AAAA,
                                    &[],
                                    Some((300, 60)),
                                )
                            } else {
                                response(id, 0, true, "www.test.pbr", kind::A, &[], None)
                            };
                            n.b.udp_send(n.server, d.from, d.port, &m, None, n.now).unwrap();
                        }
                    }
                    Event::TcpIncoming(l) => {
                        let t = n.b.tcp_accept(l).unwrap();
                        let b = SharedBuffers::new(70_000, 4096);
                        n.b.tcp_attach(0, t, b.boxed(), n.now).unwrap();
                        conns.push((t, b));
                    }
                    Event::TcpReadable(t) => {
                        let Some(at) = conns.iter().position(|c| c.0 == t) else { continue };
                        let q = conns[at].1.0.borrow_mut().read_all();
                        if q.len() < 4 {
                            continue;
                        }
                        let m = good(u16::from_be_bytes([q[2], q[3]]));
                        let mut whole = (m.len() as u16).to_be_bytes().to_vec();
                        whole.extend(m);
                        let part = if at == 0 { 10 } else { whole.len() };
                        conns[at].1.0.borrow_mut().write(&whole[..part]);
                        n.b.tcp_ready(t, n.now);
                    }
                    _ => {}
                }
            }
        }
        if let Some((_, r)) = n.r.finished() {
            assert_eq!(
                r,
                Ok(alloc::vec![IpAddr::V4(IP_B)]),
                "after {} TCP connections",
                conns.len()
            );
            return;
        }
        n.now = n.now + Duration::ms(100);
        n.a.poll(n.now);
        n.b.poll(n.now);
        n.r.poll(&mut n.a, n.now);
    }
    panic!("no answer");
}

/// A server that cuts its TCP answer short (or sends nonsense) is a failed server: the next is
/// asked, as when it closes having said nothing.
#[test]
fn nonsense_over_tcp_goes_on_to_the_next_server() {
    let mut n = Net::new();
    n.listen_tcp();
    staged(&mut n, "www.test.pbr", |i, id| {
        if i == 1 { response(id, 0, true, "www.test.pbr", kind::A, &[], None) } else { good(id) }
    });
    n.tcp_answers = Some(alloc::vec![0; 12]);
    assert_eq!(n.lookup("www.test.pbr"), Ok(alloc::vec![IpAddr::V4(IP_B)]));
}

/// A home router that ignores AAAA questions: how long before the app has the IPv4 address?
#[test]
fn an_unanswered_family_doesnt_hold_up_the_other() {
    let mut n = Net::new();
    n.answer("www.test.pbr", kind::A, good);
    let id = n.r.resolve(&mut n.a, "www.test.pbr", n.now).unwrap();
    let start = n.now;
    loop {
        if let Some((d, r)) = n.r.finished() {
            assert_eq!((d, r), (id, Ok(alloc::vec![IpAddr::V4(IP_B)])));
            break;
        }
        let to = n.now + Duration::ms(50);
        n.run(to);
        assert!(n.now - start < Duration::secs(60));
    }
    let took = (n.now - start).as_ms();
    assert!(took <= 2000, "took {took} ms");
}

/// The IPv4 half times out and the name has no IPv6 address: that isn't "no such name".
#[test]
fn a_timeout_isnt_called_not_found() {
    let mut n = Net::new();
    n.answer("www.test.pbr", kind::AAAA, |id| {
        response(id, 0, false, "www.test.pbr", kind::AAAA, &[], Some((300, 60)))
    });
    assert_eq!(n.lookup("www.test.pbr"), Err(NameError::TimedOut));
}

/// What a hostile Wi-Fi's DNS server said must not be believed on the next network.
#[test]
fn the_cache_doesnt_outlive_the_network_it_came_from() {
    let mut n = Net::new();
    staged(&mut n, "www.test.pbr", |i, id| {
        let ip = if i == 1 { [6, 6, 6, 6] } else { [192, 168, 77, 1] };
        response(
            id,
            0,
            false,
            "www.test.pbr",
            kind::A,
            &[a_record("www.test.pbr", ip, 86400)],
            None,
        )
    });
    assert!(n.lookup("www.test.pbr").is_ok());
    n.a.set_link(n.ca, false, n.now);
    let later = n.now + Duration::secs(3600);
    n.run(later);
    n.a.set_link_static(n.ca, Some(Ipv4Config { addr: IP_A, prefix_len: 24, router: Some(IP_B) }));
    assert_eq!(n.lookup("www.test.pbr"), Ok(alloc::vec![IpAddr::V4(IP_B)]));
}

/// RFC 5452, sections 5 and 9.2's birthday attack: one app asks the same thing 256 times.
#[test]
fn the_same_question_isnt_asked_many_times_at_once() {
    let mut n = Net::new();
    for _ in 0..MAX_QUERIES {
        n.r.resolve(&mut n.a, "bank.example", n.now).unwrap();
    }
    let open = n.r.sockets.len();
    // (And with that, nobody else can look anything up.)
    assert!(
        n.r.resolve(&mut n.a, "other.example", n.now).is_ok(),
        "{open} sockets; others refused"
    );
    assert!(open <= 4, "{open} sockets waiting for the same two answers");
}

/// RFC 6891, section 7: a server without EDNS must answer FORMERR.
#[test]
fn a_server_without_edns_is_asked_again_without_it() {
    let mut n = Net::new();
    staged(&mut n, "www.test.pbr", |i, id| {
        if i == 1 { response(id, 1, false, "www.test.pbr", kind::A, &[], None) } else { good(id) }
    });
    assert_eq!(n.lookup("www.test.pbr"), Ok(alloc::vec![IpAddr::V4(IP_B)]));
}

/// RFC 5452, section 9.1: an answer must come to the address asked from.
#[test]
fn an_answer_to_another_address_on_another_card_is_ignored() {
    let mut n = Net::new();
    let c1 = n.a.add_card(MAC_B, 1500);
    let ip1 = Ipv4Addr::new(10, 0, 0, 5);
    n.a.set_link_static(c1, Some(Ipv4Config { addr: ip1, prefix_len: 24, router: None }));
    n.r.resolve(&mut n.a, "www.test.pbr", n.now).unwrap();
    let (id, q) = n.r.queries.iter().next().map(|(i, q)| (*i, q.subs[1].id)).unwrap();
    let socket = n.r.queries[&id].subs[1].socket.unwrap();
    let to = ip1.into();
    let d = crate::stack::Datagram { from: IP_B.into(), port: 53, to, card: c1, data: good(q) };
    n.r.udp_answer(&mut n.a, id, socket, d, n.now);
    assert!(n.r.queries[&id].subs[1].found.is_none(), "taken from the other card");
}

/// RFC 7686, section 2: names under .onion are never asked of DNS.
#[test]
fn onion_names_are_never_asked() {
    let mut n = Net::new();
    let _ = n.r.resolve(&mut n.a, "secret.onion", n.now);
    assert_eq!(n.r.sockets.len(), 0);
}

/// Closing the TCP connection: the finish must go with the present time, not time 0.
#[test]
fn the_tcp_connection_is_closed_with_the_right_time() {
    let mut n = Net::new();
    n.now = Time(0) + Duration::secs(1000);
    n.listen_tcp();
    staged(&mut n, "www.test.pbr", |_, id| {
        response(id, 0, true, "www.test.pbr", kind::A, &[], None)
    });
    n.tcp_answers = Some(good(0));
    n.r.resolve(&mut n.a, "www.test.pbr", n.now).unwrap();
    let mut stamps = Vec::new();
    for _ in 0..40 {
        while let Some((_, f)) = n.a.transmit() {
            if (f[12], f[13], f[23]) == (8, 0, 6) {
                // The timestamp option comes somewhere after the 20-byte header; find it.
                let tcp = &f[34..];
                let opts = &tcp[20..usize::from(tcp[12] >> 4) * 4];
                let at = opts.windows(2).position(|w| w == [8, 10]).unwrap();
                let ts =
                    u32::from_be_bytes([opts[at + 2], opts[at + 3], opts[at + 4], opts[at + 5]]);
                stamps.push((tcp[13], ts));
            }
            n.b.receive(n.cb, &f, n.now);
        }
        while let Some((_, f)) = n.b.transmit() {
            n.a.receive(n.ca, &f, n.now);
        }
        while let Some(e) = n.a.event() {
            n.r.handle(&mut n.a, &e, n.now);
        }
        while let Some(e) = n.b.event() {
            n.serve(&e);
        }
    }
    let first = stamps[0].1;
    let back = stamps.iter().find(|s| (s.1.wrapping_sub(first) as i32) < 0);
    let gap = back.map(|b| first.wrapping_sub(b.1));
    assert_eq!(gap, None, "a segment stamped {gap:?} ms before the SYN: {stamps:?}");
}

/// One app asks for names under a zone whose server never answers.
#[test]
fn one_apps_slow_names_leave_room_for_others() {
    let mut n = Net::new();
    n.silent = true;
    for app in 1..100u64 {
        let ask = |i: u64| std::format!("n{i}.a{app}.slow.example");
        let got = (0..100).filter(|i| n.r.resolve_for(app, &mut n.a, &ask(*i), n.now).is_ok());
        assert!(got.count() <= 32);
    }
    // The service's own names still find room, whatever the apps do.
    assert!(n.r.resolve(&mut n.a, "time.cloudflare.com", n.now).is_ok());
    // And an app that goes takes its lookups with it.
    n.r.cancel_owner(&mut n.a, 1, n.now);
    assert!(n.r.resolve_for(100, &mut n.a, "www.test.pbr", n.now).is_ok());
}

/// Lookups that share a question: each is answered, and one given up on takes nothing from the
/// others.
#[test]
fn lookups_of_one_name_are_each_answered() {
    let mut n = Net::new();
    staged(&mut n, "www.test.pbr", |_, id| good(id));
    let ask = |n: &mut Net| n.r.resolve(&mut n.a, "www.test.pbr", n.now).unwrap();
    let (a, b, c) = (ask(&mut n), ask(&mut n), ask(&mut n));
    n.r.cancel(&mut n.a, a, n.now);
    let to = n.now + Duration::secs(1);
    n.run(to);
    let mut done: Vec<QueryId> = Vec::new();
    while let Some((id, r)) = n.r.finished() {
        assert_eq!(r, Ok(alloc::vec![IpAddr::V4(IP_B)]));
        done.push(id);
    }
    assert_eq!(done, [b, c]);
    assert!(n.r.sockets.is_empty() && n.r.queries.is_empty());
}

#[path = "dns_round2_tests.rs"]
mod round2;
