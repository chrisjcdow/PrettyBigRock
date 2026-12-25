// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What `services/net` relies on the stack for. Each of these failed in the review of 25 December
//! 2026 (note 0038, Changes). `Shared` stands for the app's rings: like `Consumer::available`
//! (`lib/granite/src/ring.rs`), `send_len` is whatever the app has written so far, at any time.

use super::*;

/// `services/net/src/serve.rs`, `close_socket`: a grant revoked ends in `tcp_release(id, false)`,
/// and the app keeps its mapping of the rings.
#[test]
fn a_released_connection_sends_nothing_written_afterwards() {
    let mut w = Wire::new();
    let ((a, ba), (b, bb)) = open(&mut w, IP_B.into(), 64 * 1024);
    // The app keeps its ring full, as it would before the revocation.
    ba.write(&pattern(64 * 1024));
    w.a.tcp_ready(a, w.now);
    // Revoked now.
    w.a.tcp_release(a, false, w.now);
    let owed = ba.pending();
    let mut got = 0;
    for _ in 0..60_000 {
        // The app goes on writing to its memory; it rings no doorbell and makes no call.
        ba.write(&[0x55; 64 * 1024]);
        w.run(w.now + Duration::ms(1), |_| false);
        got += bb.read().len();
        w.b.tcp_ready(b, w.now);
    }
    assert!(got <= owed, "{got} bytes left after a revocation that owed at most {owed}");
}

/// A `connect` in progress when the grant is revoked isn't cancelled (`grant_gone` closes only
/// `g.sockets`), and what the app put in its ring goes with the handshake's last segment, before
/// the service hears `TcpConnected`.
#[test]
fn nothing_is_sent_before_the_service_hears_the_connection_is_open() {
    let mut w = Wire::new();
    w.b.tcp_listen(80).unwrap();
    let ba = Shared::new(64 * 1024, 64 * 1024);
    let a = w.a.tcp_connect(IP_B.into(), 80, None, ba.boxed(), w.now).unwrap();
    ba.write(&pattern(64 * 1024));
    // Give B's connection a window, as a real server would have in its SYN-ACK.
    let mut sent = 0;
    for _ in 0..20 {
        while let Some((_, f)) = w.a.transmit() {
            let e = ethernet::parse(&f).unwrap();
            if e.ethertype == ethernet::ethertype::IPV4 {
                let p = ipv4::parse(e.payload).unwrap();
                let ps = pseudo(p.src.into(), p.dst.into(), protocol::TCP, p.payload.len());
                let s = tcp::parse(p.payload, ps).unwrap();
                sent += s.payload.len();
                if s.has(tcp::flag::SYN) {
                    // The server's SYN-ACK, with a window.
                    let h = tcp::Header {
                        src_port: 80,
                        dst_port: s.src_port,
                        seq: 1000,
                        ack: s.seq.wrapping_add(1),
                        flags: tcp::flag::SYN | tcp::flag::ACK,
                        window: 60000,
                    };
                    let o = tcp::Options { mss: Some(1460), ..Default::default() };
                    let len = tcp::segment_len(&o, 0);
                    let ps = pseudo(IP_B.into(), IP_A.into(), protocol::TCP, len);
                    let mut f = Vec::new();
                    ethernet::write_header(&mut f, MAC_A, MAC_B, ethernet::ethertype::IPV4);
                    let ih = ipv4::Header {
                        src: IP_B,
                        dst: IP_A,
                        protocol: protocol::TCP,
                        ttl: 64,
                        ident: 1,
                        dont_fragment: true,
                        payload_len: len,
                    };
                    ipv4::write(&mut f, &ih);
                    tcp::write(&mut f, &h, &o, &[], ps);
                    w.a.receive(w.ca, &f, w.now);
                }
            } else {
                w.b.receive(w.cb, &f, w.now);
                while let Some((_, f)) = w.b.transmit() {
                    w.a.receive(w.ca, &f, w.now);
                }
            }
        }
    }
    // Only now would the service see the event, find the grant gone and abort.
    assert_eq!(w.a.event(), Some(Event::TcpConnected(a)));
    assert_eq!(sent, 0, "{sent} bytes of the app's went out before the service could look");
}

/// The app has gone, and the other end never opens its window again: each such connection keeps
/// the app's rings (so its whole budget, in its session's) and a place in the 16,384.
#[test]
fn a_connection_let_go_of_ends_though_the_window_stays_shut() {
    let mut w = Wire::new();
    let ((a, ba), (_b, _bb)) = open(&mut w, IP_B.into(), 32 * 1024);
    // B's app never reads: its window shuts with data still waiting in A's ring.
    for _ in 0..4 {
        ba.write(&pattern(32 * 1024));
        w.a.tcp_ready(a, w.now);
        w.run(w.now + Duration::secs(2), |_| false);
    }
    assert!(ba.pending() > 0);
    w.a.tcp_release(a, false, w.now);
    w.run(w.now + Duration::secs(24 * 3600), |_| false);
    assert_eq!(w.a.tcp_count(), 0, "still there a day after the app went");
}

/// Nothing is ever read from or written to the rings in TIME-WAIT, but they stay charged to the
/// app for its minute: 520 KiB each with `lib/socket`'s usual size, in a shell of 4 MiB.
#[test]
fn time_wait_lets_go_of_the_apps_memory() {
    let mut w = Wire::new();
    let ((a, ba), (b, _bb)) = open(&mut w, IP_B.into(), 32 * 1024);
    w.a.tcp_release(a, false, w.now);
    w.settle();
    w.b.tcp_shutdown(b, w.now);
    w.settle();
    assert_eq!(w.a.tcp_state(a), Some(State::TimeWait));
    assert_eq!(Rc::strong_count(&ba.0), 1, "the stack still holds the app's rings");
}

/// `Rings::progress` (`services/net/src/rings.rs:149`), copied: whether the main thread passes
/// a doorbell on to the stack.
struct Seen((usize, usize));

impl Seen {
    fn progress(&mut self, r: &Shared) -> bool {
        let now = (r.send_len(), r.recv_room());
        let moved = now != self.0;
        self.0 = now;
        moved
    }
}

/// Data comes, the app reads all of it and rings (`Connection::read`); then the FIN comes in a
/// segment of its own. The app sleeps on `to_app`, and nothing rings it.
#[test]
fn the_app_hears_of_the_end_after_reading_everything() {
    let mut w = Wire::new();
    let ((a, ba), (b, bb)) = open(&mut w, IP_B.into(), 64 * 1024);
    let mut seen = Seen((0, 64 * 1024)); // as `Rings::new` starts it
    bb.write(b"220 a greeting\r\n");
    w.b.tcp_ready(b, w.now);
    w.run(w.now + Duration::ms(50), |_| false);
    assert!(w.events_a.contains(&Event::TcpReadable(a)), "it hears of the data");
    assert_eq!(ba.read().len(), 16);
    if seen.progress(&ba) {
        w.a.tcp_ready(a, w.now); // `socket_rang`
    }
    w.events_a.clear();
    w.b.tcp_shutdown(b, w.now);
    w.run(w.now + Duration::secs(30), |_| false);
    assert!(w.a.tcp_peer_finished(a), "the FIN came");
    assert!(!w.events_a.is_empty(), "nobody told the app in 30 seconds");
}

/// The app takes back what it wrote (it moves its ring's head back to the tail, which is a valid
/// ring) while the other end's window is shut, and finishes. The FIN's acknowledgement sets
/// `persist_backoff` to zero with `persist_at` still set, and twice zero is zero.
#[test]
fn an_app_that_takes_back_its_data_doesnt_make_the_stack_spin() {
    let mut w = Wire::new();
    let ((a, ba), (_b, _bb)) = open(&mut w, IP_B.into(), 32 * 1024);
    for _ in 0..4 {
        ba.write(&pattern(32 * 1024));
        w.a.tcp_ready(a, w.now);
        w.run(w.now + Duration::secs(2), |_| false);
    }
    let left = ba.pending();
    assert!(left > 0, "waiting behind a shut window");
    ba.0.borrow_mut().send_release(left);
    w.a.tcp_shutdown(a, w.now);
    // Until the window probe is due, and as if the service then looped for a moment.
    for _ in 0..20 {
        w.collect();
        let due: Vec<_> = w.flight.drain(..).collect();
        for (_, to_b, f) in due {
            if to_b { w.b.receive(w.cb, &f, w.now) } else { w.a.receive(w.ca, &f, w.now) }
        }
    }
    w.now = w.now + Duration::secs(120);
    let mut probes = 0;
    for _ in 0..1000 {
        w.a.poll(w.now);
        while w.a.transmit().is_some() {
            probes += 1;
        }
    }
    assert!(probes < 10, "{probes} frames sent in no time at all, and the next is due now");
}

/// An app that writes nonsense into its rings at any moment: the stack must not panic or spin.
struct Hostile(Rc<RefCell<Dice>>, usize);

impl Hostile {
    fn any(&self) -> usize {
        let mut d = self.0.borrow_mut();
        match d.percent() {
            0..=29 => 0,
            30..=59 => self.1,
            _ => (d.percent() * d.percent() * d.percent()) as usize % (self.1 + 1),
        }
    }
}

impl Buffers for Hostile {
    fn send_len(&self) -> usize {
        self.any()
    }
    fn send_read(&self, _: usize, out: &mut [u8]) -> usize {
        self.any().min(out.len())
    }
    fn send_release(&mut self, _: usize) {}
    fn recv_room(&self) -> usize {
        self.any()
    }
    fn recv_capacity(&self) -> usize {
        self.1
    }
    fn recv_write(&mut self, _: usize, _: &[u8]) {}
    fn recv_commit(&mut self, _: usize) {}
}

/// Moves frames and time on by `steps` milliseconds, polling each stack a few times in each (so
/// that a timer always due, the fault above, can't stop the test).
fn bounded(w: &mut Wire, steps: u64) {
    for _ in 0..steps {
        for _ in 0..3 {
            w.collect();
            let due: Vec<_> = w.flight.drain(..).take(200).collect();
            for (_, to_b, f) in due {
                if to_b { w.b.receive(w.cb, &f, w.now) } else { w.a.receive(w.ca, &f, w.now) }
            }
            w.a.poll(w.now);
            w.b.poll(w.now);
        }
        w.now = w.now + Duration::ms(5);
    }
}

#[test]
fn hostile_rings_never_panic_the_stack() {
    for seed in 0..1000u64 {
        let mut w = Wire::new();
        w.loss = seed % 7;
        let dice = Rc::new(RefCell::new(Dice(seed)));
        let size = [1usize, 2, 64, 32 * 1024, 2 << 20][seed as usize % 5];
        let l = w.b.tcp_listen(80).unwrap();
        let h = || Box::new(Hostile(dice.clone(), size));
        let a = w.a.tcp_connect(IP_B.into(), 80, None, h(), w.now).unwrap();
        bounded(&mut w, 20);
        let b = w.b.tcp_accept(l);
        if let Some(b) = b {
            let _ = w.b.tcp_attach(0, b, h(), w.now);
        }
        for step in 0..60 {
            w.a.tcp_ready(a, w.now);
            if let Some(b) = b {
                w.b.tcp_ready(b, w.now);
            }
            if step == 30 {
                w.a.tcp_shutdown(a, w.now);
            }
            if step == 40 {
                w.a.tcp_release(a, seed % 2 == 0, w.now);
            }
            bounded(&mut w, 1 + seed % 40);
        }
    }
}
