// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Round 2 of the review: what the service does with the whole stack.

use super::*;

/// Happy Eyeballs (`serve.rs`, `connect_timer`) gives every attempt the *same* rings. Two whose
/// answers come in one batch of frames each put what the server says first into them.
#[test]
fn two_attempts_do_not_mix_their_bytes() {
    let (mut s, c) = server();
    let app = Shared::new(65536, 65536);
    let mut open = Vec::new();
    for ip in [IP_B, IP_C] {
        let id = s.tcp_connect(ip.into(), 22, None, app.boxed(), T0).unwrap();
        let port = s.tcp_endpoints(id).unwrap().0.1;
        open.push((ip, id, port, all_sent(&mut s)[0].0));
    }
    // Frames of one batch (`receive_frames`), before the service looks at the events.
    let none = tcp::Options::default();
    for (ip, _, port, iss) in &open {
        let f = |seq, fl, o: &tcp::Options, d: &[u8]| {
            from((*ip, 22), (IP_A, *port), seq, iss + 1, fl, 65535, o, d)
        };
        s.receive(c, &f(5000, SYN | ACK, &mss(), &[]), T0);
        s.receive(c, &f(5001, ACK, &none, std::format!("banner of {ip}\n").as_bytes()), T0);
    }
    // `connected`: the first to connect wins, and the others are abandoned.
    assert_eq!(s.event(), Some(Event::TcpConnected(open[0].1)));
    s.tcp_abort(open[1].1, T0);
    s.tcp_ready(open[0].1, T0);
    assert_eq!(app.read(), b"", "taken before the service had chosen");
    // The one chosen says it again, not having been acknowledged.
    let (ip, _, port, iss) = open[0];
    let hello = std::format!("banner of {ip}\n");
    let o = tcp::Options::default();
    let f = from((ip, 22), (IP_A, port), 5001, iss + 1, ACK, 65535, &o, hello.as_bytes());
    s.receive(c, &f, T0);
    let got = std::string::String::from_utf8(app.read()).unwrap();
    assert_eq!(got, std::format!("banner of {IP_B}\n"), "bytes from two servers in one stream");
}

/// A ring whose app goes on writing over what it already handed in.
struct Scribbled {
    left: Rc<RefCell<usize>>,
    /// What the memory holds now.
    byte: Rc<RefCell<u8>>,
}
impl Buffers for Scribbled {
    fn send_len(&self) -> usize {
        *self.left.borrow()
    }
    fn send_read(&self, _: usize, out: &mut [u8]) -> usize {
        out.fill(*self.byte.borrow());
        out.len()
    }
    fn send_release(&mut self, n: usize) {
        *self.left.borrow_mut() -= n;
    }
    fn recv_room(&self) -> usize {
        65536
    }
    fn recv_capacity(&self) -> usize {
        65536
    }
    fn recv_write(&mut self, _: usize, _: &[u8]) {}
    fn recv_commit(&mut self, _: usize) {}
}

/// When a grant goes, so do the connections its app had already closed: they would go on for up to an
/// hour, sending whatever is in the app's memory *when it is sent*. That is what owners are for.
#[test]
fn a_connection_closed_just_before_the_grant_goes_goes_too() {
    let (mut s, c) = server();
    let left = Rc::new(RefCell::new(30_000));
    let byte = Rc::new(RefCell::new(b'-'));
    let id = s
        .tcp_connect_for(
            7,
            IP_C.into(),
            80,
            None,
            Box::new(Scribbled { left: left.clone(), byte: byte.clone() }),
            T0,
        )
        .unwrap();
    let port = s.tcp_endpoints(id).unwrap().0.1;
    let nxt = all_sent(&mut s)[0].0 + 1;
    let none = tcp::Options::default();
    let say = |s: &mut Stack, ack, window, fl, o: &tcp::Options, at| {
        let seq = if fl & SYN != 0 { 5000 } else { 5001 };
        s.receive(c, &from((IP_C, 80), (IP_A, port), seq, ack, fl, window, o, &[]), at);
        while s.event().is_some() {}
    };
    // The other end, in league with the app, keeps its window shut.
    say(&mut s, nxt, 0, SYN | ACK, &mss(), T0);
    s.tcp_ready(id, T0);
    // The app closes the socket. Then its grant is taken back: `grant_gone` finds no socket.
    s.tcp_release(id, false, T0);
    assert_eq!((s.tcp_finishing(7), s.tcp_finishing(8)), (1, 0));
    s.tcp_abort_owner(8, T0);
    assert_eq!(s.tcp_count(), 1);
    s.tcp_abort_owner(7, T0);
    // A minute and a half later it learns something, and the other end opens its window.
    *byte.borrow_mut() = b'S';
    let at = T0 + Duration::secs(90);
    s.poll(at);
    while s.transmit().is_some() {}
    say(&mut s, nxt, 5000, ACK, &none, at);
    let mut secret = 0;
    while let Some((_, f)) = s.transmit() {
        secret += f.iter().filter(|b| **b == b'S').count();
    }
    assert!(secret < 100, "{secret} bytes written after the network was taken away were sent");
}

/// The rings of a program that is busy on a core of its own: always full to send, always empty to
/// receive, until `left` bytes have gone.
struct Busy {
    left: Rc<RefCell<u64>>,
    moved: Rc<RefCell<u64>>,
}
impl Buffers for Busy {
    fn send_len(&self) -> usize {
        if *self.left.borrow() == 0 { 0 } else { 2 << 20 }
    }
    fn send_read(&self, _: usize, out: &mut [u8]) -> usize {
        out.len()
    }
    fn send_release(&mut self, n: usize) {
        let l = self.left.borrow().saturating_sub(n as u64);
        *self.left.borrow_mut() = l;
        *self.moved.borrow_mut() += n as u64;
    }
    fn recv_room(&self) -> usize {
        2 << 20
    }
    fn recv_capacity(&self) -> usize {
        2 << 20
    }
    fn recv_write(&mut self, _: usize, _: &[u8]) {}
    fn recv_commit(&mut self, _: usize) {}
}

/// A frame to the loopback card goes straight back in, inside `Stack::transmit`, in a loop that ends
/// when there are none. Two busy programs on one machine keep it going for as long as they keep
/// up: no card, timer, call, gone notice or other app gets a turn, in *one* call.
#[test]
fn a_loopback_transfer_lets_others_have_a_turn() {
    let (mut s, _) = stack(1, MAC_A, IP_A, LL_A);
    let l = s.tcp_listen(80).unwrap();
    let moved = Rc::new(RefCell::new(0));
    let rings = |n| Box::new(Busy { left: Rc::new(RefCell::new(n)), moved: moved.clone() });
    let to = Ipv4Addr::new(127, 0, 0, 1);
    // (It is this limit that ends the test; the programs would have none.)
    let a = s.tcp_connect(to.into(), 80, None, rings(4 << 30), T0).unwrap();
    assert!(s.transmit().is_none());
    while s.event().is_some() {}
    s.tcp_ready(a, T0);
    assert!(s.transmit().is_none());
    let b = s.tcp_accept(l).unwrap();
    s.tcp_attach(0, b, rings(1 << 40), T0).unwrap();
    s.tcp_ready(a, T0);
    let start = std::time::Instant::now();
    s.transmit();
    assert!(s.has_frames(), "and it says that there is more");
    let mb = *moved.borrow() >> 20;
    assert!(mb < 100, "{mb} MiB moved in one call of `transmit`, taking {:?}", start.elapsed());
}

/// Two ends that open to each other at once, then close at once.
#[test]
fn open_and_close_at_once() {
    let mut w = Wire::new();
    let (ba, bb) = (Shared::new(9999, 9999), Shared::new(9999, 9999));
    // (Each to a port the other has just chosen: found by trying.)
    let a = w.a.tcp_connect(IP_B.into(), 5000, None, ba.boxed(), w.now).unwrap();
    let ap = w.a.tcp_endpoints(a).unwrap().0.1;
    let b = w.b.tcp_connect(IP_A.into(), ap, None, bb.boxed(), w.now).unwrap();
    // Put B's end at port 5000.
    let bp = w.b.tcp_endpoints(b).unwrap().0.1;
    w.b.tcp.by_key.remove(&(IP_B.into(), bp, IP_A.into(), ap));
    w.b.tcp.by_key.insert((IP_B.into(), 5000, IP_A.into(), ap), b);
    w.b.tcp.conns.get_mut(&b).unwrap().local.1 = 5000;
    ba.write(b"from a");
    bb.write(b"from b");
    w.run(w.now + Duration::secs(3), |_| false);
    assert_eq!(w.a.tcp_state(a), Some(State::Established));
    assert_eq!(w.b.tcp_state(b), Some(State::Established));
    w.a.tcp_ready(a, w.now);
    w.b.tcp_ready(b, w.now);
    w.a.tcp_shutdown(a, w.now);
    w.b.tcp_shutdown(b, w.now);
    w.run(w.now + Duration::secs(3), |_| false);
    assert_eq!((&ba.read()[..], &bb.read()[..]), (&b"from b"[..], &b"from a"[..]));
    w.run(w.now + Duration::secs(90), |_| false);
    assert_eq!(w.a.tcp_count() + w.b.tcp_count(), 0);
}

/// The ordered sets, the key map, the half-open count and the accept queues against the table,
/// after every step of a random life of many connections.
#[test]
fn the_ordered_sets_agree_with_the_table() {
    for seed in 1..=150u64 {
        let mut r = Rand(seed * 104_729);
        let (mut s, c) = server();
        let l = s.tcp_listen(80).unwrap();
        let mut now = T0;
        let mut peers: Vec<(Ipv4Addr, u16, u16, u32, u32)> = Vec::new();
        let mut ids: Vec<TcpId> = Vec::new();
        for _ in 0..400 {
            let i = r.below(peers.len().max(1) as u64) as usize;
            let any = ids.get(r.below(ids.len().max(1) as u64) as usize).copied();
            match r.below(14) {
                0 | 1 => {
                    let p = 1000 + r.below(500) as u16;
                    s.receive(c, &from((IP_B, p), (IP_A, 80), 1, 0, SYN, 9999, &mss(), &[]), now);
                    if let Some(x) = all_sent(&mut s).first() {
                        peers.push((IP_B, p, 80, 2, x.0.wrapping_add(1)));
                    }
                }
                2 => {
                    let id =
                        s.tcp_connect(IP_C.into(), 99, None, Shared::new(5000, 5000).boxed(), now);
                    let id = id.unwrap();
                    let port = s.tcp_endpoints(id).unwrap().0.1;
                    // (Its hardware address may have to be asked for again.)
                    s.receive(c, &arp_from(IP_C, IP_A), now);
                    let Some(iss) = all_sent(&mut s).first().map(|x| x.0) else { continue };
                    if r.below(3) > 0 {
                        s.receive(
                            c,
                            &from(
                                (IP_C, 99),
                                (IP_A, port),
                                1,
                                iss + 1,
                                SYN | ACK,
                                9999,
                                &mss(),
                                &[],
                            ),
                            now,
                        );
                    }
                    peers.push((IP_C, 99, port, 2, iss.wrapping_add(1)));
                    ids.push(id);
                }
                3 => {
                    if let Some(id) = s.tcp_accept(l) {
                        s.tcp_attach(0, id, Shared::new(5000, 5000).boxed(), now).unwrap();
                        ids.push(id);
                    }
                }
                4 => any.into_iter().for_each(|x| s.tcp_release(x, r.below(4) == 0, now)),
                5 => any.into_iter().for_each(|x| s.tcp_shutdown(x, now)),
                6 if r.below(3) == 0 => any.into_iter().for_each(|x| s.tcp_abort(x, now)),
                7 => now = now + Duration::ms(r.below(20_000)),
                8 => s.tcp_path_mtu(IP_B.into(), 600 + r.below(900) as usize),
                _ => {
                    if let Some(p) = peers.get_mut(i) {
                        let fl = [ACK, ACK, ACK, ACK | FIN, ACK | RST][r.below(5) as usize];
                        let d = std::vec![1u8; r.below(3) as usize * 50];
                        let up = r.below(3) as u32;
                        let none = tcp::Options::default();
                        s.receive(
                            c,
                            &from(
                                (p.0, p.1),
                                (IP_A, p.2),
                                p.3,
                                p.4.wrapping_add(up),
                                fl,
                                9999,
                                &none,
                                &d,
                            ),
                            now,
                        );
                        if fl == ACK | FIN {
                            p.3 += 1;
                        }
                        p.3 += d.len() as u32;
                    }
                }
            }
            s.poll(now);
            while s.transmit().is_some() {}
            while s.event().is_some() {}
            let t = &s.tcp;
            let mut want = (Vec::new(), 0, 0, 0);
            for (id, c) in &t.conns {
                want.0.extend(c.deadline().map(|d| (d, *id)));
                want.1 += usize::from(c.state == State::TimeWait);
                want.2 += usize::from(c.orphan && c.state != State::TimeWait);
                want.3 += usize::from(c.half_open);
                assert_eq!(t.by_key[&(c.local.0, c.local.1, c.remote.0, c.remote.1)], *id);
                assert!(c.state != State::TimeWait || t.time_wait.iter().any(|x| x.1 == *id));
            }
            want.0.sort();
            assert_eq!(want.0, t.deadlines.iter().copied().collect::<Vec<_>>(), "seed {seed}");
            let have = (t.time_wait.len(), t.orphans.len(), t.half_open, t.by_key.len());
            assert_eq!((want.1, want.2, want.3, t.conns.len()), have, "seed {seed}");
            assert!(t.listeners[&l].queue.iter().all(|x| t.conns.contains_key(x)));
            assert!(t.origin.keys().all(|x| t.conns.contains_key(x)));
        }
    }
}
