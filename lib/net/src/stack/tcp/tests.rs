// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! TCP's tests: two stacks on a simulated wire that can lose, duplicate, reorder and delay
//! frames, with the tests playing each app through shared buffers; and segments built by hand
//! for the defences.

mod path_tests;
mod service_tests;
mod speed_tests;
mod whole_stack_tests;

use super::buffers::{Buffers, VecBuffers};
use super::*;
use crate::checksum::pseudo;
use crate::stack::{AddressState, Ipv4Config, Ipv6Address};
use crate::time::Duration;
use crate::wire::{ethernet, ipv4};
use crate::{Ipv4Addr, Ipv6Addr, Mac};
use alloc::rc::Rc;
use core::cell::RefCell;

const MAC_A: Mac = Mac([0x52, 0x54, 0, 0, 0, 0xa]);
const MAC_B: Mac = Mac([0x52, 0x54, 0, 0, 0, 0xb]);
const IP_A: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 100);
const IP_B: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 101);
const LL_A: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0xa);
const LL_B: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0xb);
const T0: Time = Time(1_000_000_000);

/// Buffers the test and the connection share: the test plays the app.
#[derive(Clone)]
struct Shared(Rc<RefCell<VecBuffers>>);

impl Shared {
    fn new(send: usize, recv: usize) -> Shared {
        Shared(Rc::new(RefCell::new(VecBuffers::new(send, recv))))
    }
    fn boxed(&self) -> Box<dyn Buffers> {
        Box::new(self.clone())
    }
    fn write(&self, d: &[u8]) -> usize {
        self.0.borrow_mut().write(d)
    }
    fn read(&self) -> Vec<u8> {
        self.0.borrow_mut().read_all()
    }
    fn pending(&self) -> usize {
        self.0.borrow().send_len()
    }
}

impl Buffers for Shared {
    fn send_len(&self) -> usize {
        self.0.borrow().send_len()
    }
    fn send_read(&self, offset: usize, out: &mut [u8]) -> usize {
        self.0.borrow().send_read(offset, out)
    }
    fn send_release(&mut self, n: usize) {
        self.0.borrow_mut().send_release(n)
    }
    fn recv_room(&self) -> usize {
        self.0.borrow().recv_room()
    }
    fn recv_capacity(&self) -> usize {
        self.0.borrow().recv_capacity()
    }
    fn recv_write(&mut self, offset: usize, data: &[u8]) {
        self.0.borrow_mut().recv_write(offset, data)
    }
    fn recv_commit(&mut self, n: usize) {
        self.0.borrow_mut().recv_commit(n)
    }
}

fn stack(seed: u8, mac: Mac, ip: Ipv4Addr, ll: Ipv6Addr) -> (Stack, CardId) {
    let mut s = Stack::new([seed; 32]);
    let c = s.add_card(mac, 1500);
    s.set_link_static(c, Some(Ipv4Config { addr: ip, prefix_len: 24, router: None }));
    s.add_ipv6(
        c,
        Ipv6Address { addr: ll, prefix_len: 64, state: AddressState::Preferred, temporary: false },
    );
    (s, c)
}

/// A tiny deterministic generator for the wire's misbehaviour.
struct Dice(u64);

impl Dice {
    fn percent(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % 100
    }
}

/// Two stacks joined by a wire with a one-way delay, which loses `loss` percent of frames,
/// duplicates `dup` percent and holds back `reorder` percent by an extra delay.
struct Wire {
    a: Stack,
    b: Stack,
    ca: CardId,
    cb: CardId,
    now: Time,
    delay: Duration,
    loss: u64,
    dup: u64,
    reorder: u64,
    dice: Dice,
    /// Frames in flight: (arrival time, to B?, frame).
    flight: Vec<(Time, bool, Vec<u8>)>,
    events_a: Vec<Event>,
    events_b: Vec<Event>,
    /// When set, frames from A are dropped (a cable pulled one way).
    cut_a: bool,
    /// Frames longer than this are silently dropped (a path that loses large packets).
    max_frame: usize,
}

impl Wire {
    fn new() -> Wire {
        let (a, ca) = stack(1, MAC_A, IP_A, LL_A);
        let (b, cb) = stack(2, MAC_B, IP_B, LL_B);
        Wire {
            a,
            b,
            ca,
            cb,
            now: T0,
            delay: Duration::ms(5),
            loss: 0,
            dup: 0,
            reorder: 0,
            dice: Dice(42),
            flight: Vec::new(),
            events_a: Vec::new(),
            events_b: Vec::new(),
            cut_a: false,
            max_frame: usize::MAX,
        }
    }

    fn collect(&mut self) {
        while let Some((_, f)) = self.a.transmit() {
            if !self.cut_a {
                self.put(true, f);
            }
        }
        while let Some((_, f)) = self.b.transmit() {
            self.put(false, f);
        }
        let mut opened = false;
        for (s, events) in [(&mut self.a, &mut self.events_a), (&mut self.b, &mut self.events_b)] {
            while let Some(e) = s.event() {
                // As the service does when it hears that a connection it asked for is open.
                if let Event::TcpConnected(id) = e {
                    s.tcp_ready(id, self.now);
                    opened = true;
                }
                events.push(e);
            }
        }
        if opened {
            self.collect();
        }
    }

    fn put(&mut self, to_b: bool, f: Vec<u8>) {
        if self.dice.percent() < self.loss || f.len() > self.max_frame {
            return;
        }
        let extra =
            if self.dice.percent() < self.reorder { Duration::ms(7) } else { Duration::ZERO };
        let at = self.now + self.delay + extra;
        if self.dice.percent() < self.dup {
            self.flight.push((at + Duration::ms(1), to_b, f.clone()));
        }
        self.flight.push((at, to_b, f));
    }

    /// Runs until `until`, or until `done` holds.
    fn run(&mut self, until: Time, mut done: impl FnMut(&mut Wire) -> bool) {
        for _ in 0..2_000_000 {
            self.collect();
            if done(self) || self.now >= until {
                return;
            }
            let next_frame = self.flight.iter().map(|f| f.0).min();
            let next_timer =
                [self.a.poll(self.now), self.b.poll(self.now)].into_iter().flatten().min();
            self.collect();
            let next = [next_frame, next_timer].into_iter().flatten().min();
            let Some(next) = next else { return };
            self.now = next.max(self.now).min(until);
            let (now_due, later): (Vec<_>, Vec<_>) =
                self.flight.drain(..).partition(|f| f.0 <= self.now);
            self.flight = later;
            for (_, to_b, f) in now_due {
                if to_b {
                    self.b.receive(self.cb, &f, self.now);
                } else {
                    self.a.receive(self.ca, &f, self.now);
                }
            }
            self.a.poll(self.now);
            self.b.poll(self.now);
        }
        panic!("the wire never settled");
    }

    fn settle(&mut self) {
        let until = self.now + Duration::secs(1);
        self.run(until, |w| w.flight.is_empty() && w.a.outbox.is_empty() && w.b.outbox.is_empty());
    }
}

/// Opens a connection from A to B's port 80 over `to`, accepted with buffers of the given
/// sizes. Returns (A's connection and buffers, B's connection and buffers).
fn open(w: &mut Wire, to: IpAddr, size: usize) -> ((TcpId, Shared), (TcpId, Shared)) {
    let l = w.b.tcp_listen(80).unwrap();
    let ba = Shared::new(size, size);
    let a = w.a.tcp_connect(to, 80, None, ba.boxed(), w.now).unwrap();
    w.run(w.now + Duration::secs(5), |w| w.events_b.contains(&Event::TcpIncoming(l)));
    let b = w.b.tcp_accept(l).expect("a connection waiting");
    let bb = Shared::new(size, size);
    w.b.tcp_attach(0, b, bb.boxed(), w.now).unwrap();
    w.run(w.now + Duration::secs(5), |w| w.events_a.contains(&Event::TcpConnected(a)));
    assert_eq!(w.a.tcp_state(a), Some(State::Established));
    assert_eq!(w.b.tcp_state(b), Some(State::Established));
    ((a, ba), (b, bb))
}

/// One end of a connection, as the test-app sees it.
type End<'a> = (TcpId, &'a Shared);

/// Sends all of `data` from one end to the other (`from_a` says which stack sends), the
/// receiving test-app reading as it arrives. Returns what arrived.
fn transfer(
    w: &mut Wire,
    from_a: bool,
    src: End<'_>,
    dst: End<'_>,
    data: &[u8],
    limit: Duration,
) -> Vec<u8> {
    let mut written = 0;
    let mut got = Vec::new();
    let until = w.now + limit;
    while got.len() < data.len() && w.now < until {
        if written < data.len() {
            written += src.1.write(&data[written..]);
            if from_a { w.a.tcp_ready(src.0, w.now) } else { w.b.tcp_ready(src.0, w.now) }
        }
        let step = w.now + Duration::ms(20);
        w.run(step, |_| false);
        let r = dst.1.read();
        if !r.is_empty() {
            got.extend(r);
            if from_a { w.b.tcp_ready(dst.0, w.now) } else { w.a.tcp_ready(dst.0, w.now) }
        }
    }
    got
}

fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
}

#[test]
fn a_connection_opens_carries_data_both_ways_and_closes() {
    let mut w = Wire::new();
    let ((a, ba), (b, bb)) = open(&mut w, IP_B.into(), 64 * 1024);
    let req = b"GET / HTTP/1.0\r\n\r\n";
    let got = transfer(&mut w, true, (a, &ba), (b, &bb), req, Duration::secs(2));
    assert_eq!(got, req);
    let page = pattern(30_000);
    let got = transfer(&mut w, false, (b, &bb), (a, &ba), &page, Duration::secs(5));
    assert_eq!(got, page);
    // B finishes first; A sees the end, then finishes too.
    w.b.tcp_shutdown(b, w.now);
    w.run(w.now + Duration::secs(1), |w| w.a.tcp_peer_finished(a));
    assert!(w.a.tcp_peer_finished(a));
    assert_eq!(w.a.tcp_state(a), Some(State::CloseWait));
    w.a.tcp_shutdown(a, w.now);
    w.settle();
    // B closed first, so B waits in TIME-WAIT; A is gone.
    assert_eq!(w.b.tcp_state(b), Some(State::TimeWait));
    assert!(w.events_a.contains(&Event::TcpClosed { id: a, error: None }));
    assert_eq!(w.a.tcp_state(a), None);
    // A minute later B lets go too.
    w.run(w.now + conn::TIME_WAIT + Duration::secs(1), |_| false);
    assert_eq!(w.b.tcp_count(), 0);
}

#[test]
fn over_ipv6_too() {
    let mut w = Wire::new();
    let ((a, ba), (b, bb)) = open(&mut w, LL_B.into(), 16 * 1024);
    let data = pattern(50_000);
    assert_eq!(transfer(&mut w, true, (a, &ba), (b, &bb), &data, Duration::secs(10)), data);
}

#[test]
fn a_closed_port_refuses() {
    let mut w = Wire::new();
    let ba = Shared::new(1024, 1024);
    let a = w.a.tcp_connect(IP_B.into(), 81, None, ba.boxed(), w.now).unwrap();
    w.settle();
    assert!(w.events_a.contains(&Event::TcpClosed { id: a, error: Some(Error::Refused) }));
    assert_eq!(w.a.tcp_count(), 0);
}

#[test]
fn nobody_answering_times_out_in_about_a_minute() {
    let mut w = Wire::new();
    w.loss = 100;
    let ba = Shared::new(1024, 1024);
    let a = w.a.tcp_connect(IP_B.into(), 80, None, ba.boxed(), w.now).unwrap();
    w.run(w.now + Duration::secs(200), |w| !w.events_a.is_empty());
    assert_eq!(w.events_a, [Event::TcpClosed { id: a, error: Some(Error::TimedOut) }]);
    // 1 + 2 + 4 + 8 + 16 + 32 seconds.
    assert!(w.now < T0 + Duration::secs(70) && w.now > T0 + Duration::secs(60), "{:?}", w.now);
}

#[test]
fn a_megabyte_survives_loss_duplication_and_reordering() {
    let mut w = Wire::new();
    let ((a, ba), (b, bb)) = open(&mut w, IP_B.into(), 128 * 1024);
    w.loss = 3;
    w.dup = 2;
    w.reorder = 5;
    let data = pattern(1024 * 1024);
    let got = transfer(&mut w, true, (a, &ba), (b, &bb), &data, Duration::secs(120));
    assert_eq!(got.len(), data.len());
    assert!(got == data, "the bytes differ");
    // And the other way at the same time as more goes this way.
    let back = pattern(200_000);
    let got = transfer(&mut w, false, (b, &bb), (a, &ba), &back, Duration::secs(60));
    assert!(got == back);
}

#[test]
fn a_full_receiver_stops_the_sender_until_it_reads() {
    let mut w = Wire::new();
    let ((a, ba), (_b, bb)) = open(&mut w, IP_B.into(), 8 * 1024);
    let data = pattern(40_000);
    let mut written = ba.write(&data);
    w.a.tcp_ready(a, w.now);
    // B's app doesn't read: only its 8 KiB arrive (less what is under one unit of B's window
    // scale, chosen in the SYN-ACK for a ring of up to 2 MiB: 64 bytes), and A probes the
    // closed window.
    w.run(w.now + Duration::secs(10), |_| false);
    let arrived = bb.0.borrow().readable();
    assert!((8 * 1024 - 64..=8 * 1024).contains(&arrived), "{arrived}");
    assert!(ba.pending() > 0);
    // Now B reads; everything follows.
    let mut got = Vec::new();
    for _ in 0..400 {
        got.extend(bb.read());
        w.b.tcp_ready(_b, w.now);
        if written < data.len() {
            written += ba.write(&data[written..]);
            w.a.tcp_ready(a, w.now);
        }
        let step = w.now + Duration::ms(50);
        w.run(step, |_| false);
        if got.len() == data.len() {
            break;
        }
    }
    got.extend(bb.read());
    assert!(got == data, "{} of {}", got.len(), data.len());
}

// ---- segments by hand, for the defences

/// A frame carrying a TCP segment from B to A, as if from B's port `sport` to A's `dport`.
fn segment(
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    options: &tcp::Options,
    data: &[u8],
) -> Vec<u8> {
    let h = tcp::Header { src_port: sport, dst_port: dport, seq, ack, flags, window: 65535 };
    let len = tcp::segment_len(options, data.len());
    let mut t = Vec::new();
    tcp::write(&mut t, &h, options, data, pseudo(IP_B.into(), IP_A.into(), protocol::TCP, len));
    let mut f = Vec::new();
    ethernet::write_header(&mut f, MAC_A, MAC_B, ethernet::ethertype::IPV4);
    let ih = ipv4::Header {
        src: IP_B,
        dst: IP_A,
        protocol: protocol::TCP,
        ttl: 64,
        ident: 1,
        dont_fragment: true,
        payload_len: t.len(),
    };
    ipv4::write(&mut f, &ih);
    f.extend_from_slice(&t);
    f
}

/// What A sent in a segment: seq, ack, flags, data length and timestamps.
type Sent = (u32, u32, u8, usize, Option<(u32, u32)>);

/// Reads a TCP segment A sent.
fn sent(f: &[u8]) -> Option<Sent> {
    let e = ethernet::parse(f).ok()?;
    let p = ipv4::parse(e.payload).ok()?;
    if p.protocol != protocol::TCP {
        return None;
    }
    let ps = pseudo(p.src.into(), p.dst.into(), protocol::TCP, p.payload.len());
    let s = tcp::parse(p.payload, ps).ok()?;
    Some((s.seq, s.ack, s.flags, s.payload.len(), s.options.timestamps))
}

fn all_sent(s: &mut Stack) -> Vec<Sent> {
    let mut out = Vec::new();
    while let Some((_, f)) = s.transmit() {
        if let Some(x) = sent(&f) {
            out.push(x);
        }
    }
    out
}

/// A stack with one connection from A's side to B (played by hand) established, without
/// timestamps: (stack, connection, A's next seq, B's next seq, A's port).
fn by_hand() -> (Stack, TcpId, u32, u32, u16) {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    // Teach A's neighbour cache B's address first.
    let ba = Shared::new(4096, 4096);
    let id = s.tcp_connect(IP_B.into(), 80, None, ba.boxed(), T0).unwrap();
    let mut arp_reply = Vec::new();
    ethernet::write_header(&mut arp_reply, MAC_A, MAC_B, ethernet::ethertype::ARP);
    crate::wire::arp::write(
        &mut arp_reply,
        &crate::wire::arp::Arp {
            op: 2,
            sender_mac: MAC_B,
            sender_ip: IP_B,
            target_mac: MAC_A,
            target_ip: IP_A,
        },
    );
    s.receive(c, &arp_reply, T0);
    let syn = all_sent(&mut s);
    assert_eq!(syn.len(), 1);
    let (iss, _, flags, _, _) = syn[0];
    assert_eq!(flags, tcp::flag::SYN);
    let port = s.tcp_endpoints(id).unwrap().0.1;
    let irs = 5000u32;
    let o = tcp::Options { mss: Some(1460), ..Default::default() };
    s.receive(c, &segment(80, port, irs, iss + 1, tcp::flag::SYN | tcp::flag::ACK, &o, &[]), T0);
    assert!(all_sent(&mut s).is_empty(), "not before whoever asked has heard");
    s.tcp_ready(id, T0);
    let ack = all_sent(&mut s);
    assert_eq!(ack.len(), 1);
    assert_eq!(s.tcp_state(id), Some(State::Established));
    (s, id, iss + 1, irs + 1, port)
}

#[test]
fn resets_must_hit_exactly_or_they_are_challenged() {
    let (mut s, id, snd, rcv, port) = by_hand();
    let c = CardId(0);
    let none = tcp::Options::default();
    // In the window but not exact: a challenge ACK, and the connection lives (RFC 5961).
    s.receive(c, &segment(80, port, rcv + 100, 0, tcp::flag::RST, &none, &[]), T0);
    let out = all_sent(&mut s);
    assert_eq!(out.len(), 1);
    assert_eq!((out[0].0, out[0].1, out[0].2), (snd, rcv, tcp::flag::ACK));
    assert_eq!(s.tcp_state(id), Some(State::Established));
    // Outside the window: ignored.
    s.receive(c, &segment(80, port, rcv.wrapping_add(1 << 30), 0, tcp::flag::RST, &none, &[]), T0);
    assert!(all_sent(&mut s).is_empty());
    // A SYN in an open connection: challenged, never believed.
    // (Not at once: a connection challenges at most twice a second.)
    let syn = segment(80, port, rcv + 5, 0, tcp::flag::SYN, &none, &[]);
    s.receive(c, &syn, T0 + Duration::ms(100));
    assert!(all_sent(&mut s).is_empty());
    s.receive(c, &syn, T0 + Duration::ms(600));
    assert_eq!(all_sent(&mut s).len(), 1);
    assert_eq!(s.tcp_state(id), Some(State::Established));
    // Exactly at the next expected byte: believed.
    s.receive(c, &segment(80, port, rcv, 0, tcp::flag::RST, &none, &[]), T0);
    assert_eq!(s.tcp_state(id), None);
    let mut events = Vec::new();
    while let Some(e) = s.event() {
        events.push(e);
    }
    assert!(events.contains(&Event::TcpClosed { id, error: Some(Error::Reset) }));
}

#[test]
fn acknowledgements_of_data_never_sent_are_refused() {
    let (mut s, id, snd, rcv, port) = by_hand();
    let c = CardId(0);
    let none = tcp::Options::default();
    // An ACK for bytes we never sent, carrying data: dropped with an ACK of our own.
    s.receive(c, &segment(80, port, rcv, snd + 1000, tcp::flag::ACK, &none, b"evil"), T0);
    let out = all_sent(&mut s);
    assert_eq!(out.len(), 1);
    assert_eq!((out[0].1, out[0].3), (rcv, 0), "the data wasn't taken");
    assert_eq!(s.tcp_state(id), Some(State::Established));
}

#[test]
fn data_outside_the_window_is_refused_with_an_ack() {
    let (mut s, id, snd, rcv, port) = by_hand();
    let c = CardId(0);
    let none = tcp::Options::default();
    // Data far ahead of the window: refused with an ACK saying where we are.
    s.receive(c, &segment(80, port, rcv + 100_000, snd, tcp::flag::ACK, &none, b"far"), T0);
    let out = all_sent(&mut s);
    assert_eq!((out[0].1, out[0].3), (rcv, 0));
    // In order: taken.
    s.receive(c, &segment(80, port, rcv, snd, tcp::flag::ACK, &none, b"hello"), T0);
    let _ = id;
    let mut events = Vec::new();
    while let Some(e) = s.event() {
        events.push(e);
    }
    assert!(events.contains(&Event::TcpReadable(id)));
}

/// The window A advertised in each TCP segment it sent.
fn windows_sent(s: &mut Stack) -> Vec<(u32, u16)> {
    let mut out = Vec::new();
    while let Some((_, f)) = s.transmit() {
        let Ok(e) = ethernet::parse(&f) else { continue };
        let Ok(p) = ipv4::parse(e.payload) else { continue };
        let ps = pseudo(p.src.into(), p.dst.into(), protocol::TCP, p.payload.len());
        if let Ok(seg) = tcp::parse(p.payload, ps) {
            out.push((seg.ack, seg.window));
        }
    }
    out
}

#[test]
fn a_probe_of_a_full_window_is_answered() {
    // RFC 9293, section 3.8.6.1: a segment beyond a zero window is dropped, but answered with
    // an ACK saying where we are and that the window is still shut, or the sender's probes go
    // unanswered and the connection can't tell a full reader from a dead one.
    let (mut s, id, snd, rcv, port) = by_hand();
    let c = CardId(0);
    let none = tcp::Options::default();
    // Fill A's 4096 bytes of room, which nobody reads.
    for i in 0..4u32 {
        s.receive(
            c,
            &segment(80, port, rcv + i * 1024, snd, tcp::flag::ACK, &none, &[7; 1024]),
            T0,
        );
    }
    let shut = windows_sent(&mut s);
    assert_eq!(shut.last(), Some(&(rcv + 4096, 0)), "the window is shut: {shut:?}");
    // A probe: one byte at the edge of the shut window.
    let later = T0 + Duration::secs(1);
    s.receive(c, &segment(80, port, rcv + 4096, snd, tcp::flag::ACK, &none, &[8]), later);
    let answer = windows_sent(&mut s);
    assert_eq!(answer, [(rcv + 4096, 0)], "the probe is answered, and the byte not taken");
    assert_eq!(s.tcp_state(id), Some(State::Established));
}

#[test]
fn a_syn_flood_gets_cookies_and_real_clients_still_connect() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let l = s.tcp_listen(80).unwrap();
    let mut arp_reply = Vec::new();
    ethernet::write_header(&mut arp_reply, MAC_A, MAC_B, ethernet::ethertype::ARP);
    crate::wire::arp::write(
        &mut arp_reply,
        &crate::wire::arp::Arp {
            op: 2,
            sender_mac: MAC_B,
            sender_ip: IP_B,
            target_mac: MAC_A,
            target_ip: IP_A,
        },
    );
    let o = tcp::Options { mss: Some(1460), ..Default::default() };
    // 1100 SYNs from as many ports, none finishing.
    for p in 0..1100u16 {
        s.receive(c, &segment(10_000 + p, 80, 1000, 0, tcp::flag::SYN, &o, &[]), T0);
        if p == 0 {
            // The first waits on ARP; answer it once.
            s.receive(c, &arp_reply, T0);
        }
    }
    assert_eq!(s.tcp.half_open, MAX_HALF_OPEN);
    assert_eq!(s.tcp_count(), MAX_HALF_OPEN, "the rest kept nothing");
    let answers = all_sent(&mut s);
    assert_eq!(answers.iter().filter(|x| x.2 == tcp::flag::SYN | tcp::flag::ACK).count(), 1100);
    // A real client among the last: it completes the handshake with the cookie it was sent.
    let (cookie, _, _, _, _) = answers.last().copied().unwrap();
    s.receive(
        c,
        &segment(
            10_000 + 1099,
            80,
            1001,
            cookie.wrapping_add(1),
            tcp::flag::ACK,
            &tcp::Options::default(),
            &[],
        ),
        T0,
    );
    let mut events = Vec::new();
    while let Some(e) = s.event() {
        events.push(e);
    }
    assert!(events.contains(&Event::TcpIncoming(l)));
    let id = s.tcp_accept(l).unwrap();
    assert_eq!(s.tcp_state(id), Some(State::Established));
    // A forged ACK with a made-up cookie makes nothing.
    let before = s.tcp_count();
    s.receive(
        c,
        &segment(20_000, 80, 77, 12345, tcp::flag::ACK, &tcp::Options::default(), &[]),
        T0,
    );
    assert_eq!(s.tcp_count(), before);
    // Half-open connections give up after about a minute, freeing their places.
    let mut now = T0;
    while let Some(next) = s.poll(now) {
        if next > T0 + Duration::secs(200) {
            break;
        }
        now = next;
        while s.transmit().is_some() {}
    }
    assert_eq!(s.tcp.half_open, 0);
}

#[test]
fn first_sequence_numbers_differ_by_connection_and_move_with_time() {
    let (s, _) = stack(1, MAC_A, IP_A, LL_A);
    let k1 = (IpAddr::V4(IP_A), 40000, IpAddr::V4(IP_B), 80);
    let k2 = (IpAddr::V4(IP_A), 40001, IpAddr::V4(IP_B), 80);
    let a = s.tcp.iss(&k1, T0);
    let b = s.tcp.iss(&k2, T0);
    assert_ne!(a, b);
    // Four microseconds a tick: a second later, 250,000 on.
    assert_eq!(s.tcp.iss(&k1, T0 + Duration::secs(1)).since(a), 250_000);
    // Another machine (another secret) starts elsewhere.
    let (other, _) = stack(9, MAC_A, IP_A, LL_A);
    assert_ne!(other.tcp.iss(&k1, T0), a);
}

#[test]
fn letting_go_with_unread_data_resets() {
    let mut w = Wire::new();
    let ((a, ba), (b, bb)) = open(&mut w, IP_B.into(), 16 * 1024);
    ba.write(b"unread");
    w.a.tcp_ready(a, w.now);
    w.settle();
    assert_eq!(bb.0.borrow().readable(), 6);
    w.b.tcp_release(b, true, w.now);
    w.settle();
    assert!(w.events_a.contains(&Event::TcpClosed { id: a, error: Some(Error::Reset) }));
    assert_eq!(w.b.tcp_count(), 0);
}

#[test]
fn an_unaccepted_connection_offers_no_window_until_attached() {
    let mut w = Wire::new();
    let l = w.b.tcp_listen(80).unwrap();
    let ba = Shared::new(4096, 4096);
    let a = w.a.tcp_connect(IP_B.into(), 80, None, ba.boxed(), w.now).unwrap();
    w.run(w.now + Duration::secs(1), |w| w.events_a.contains(&Event::TcpConnected(a)));
    ba.write(b"early");
    w.a.tcp_ready(a, w.now);
    w.run(w.now + Duration::secs(3), |_| false);
    assert_eq!(ba.pending(), 5, "nothing could be sent into a closed window");
    let b = w.b.tcp_accept(l).unwrap();
    let bb = Shared::new(4096, 4096);
    w.b.tcp_attach(0, b, bb.boxed(), w.now).unwrap();
    w.run(w.now + Duration::secs(2), |_| bb.0.borrow().readable() == 5);
    assert_eq!(bb.read(), b"early");
}

#[test]
fn paws_drops_segments_with_old_timestamps() {
    let (mut s, c) = stack(1, MAC_A, IP_A, LL_A);
    let ba = Shared::new(4096, 4096);
    let id = s.tcp_connect(IP_B.into(), 80, None, ba.boxed(), T0).unwrap();
    let mut arp_reply = Vec::new();
    ethernet::write_header(&mut arp_reply, MAC_A, MAC_B, ethernet::ethertype::ARP);
    let a = crate::wire::arp::Arp {
        op: 2,
        sender_mac: MAC_B,
        sender_ip: IP_B,
        target_mac: MAC_A,
        target_ip: IP_A,
    };
    crate::wire::arp::write(&mut arp_reply, &a);
    s.receive(c, &arp_reply, T0);
    let (iss, _, _, _, ts) = all_sent(&mut s)[0];
    let (our_ts, _) = ts.expect("we offer timestamps");
    let port = s.tcp_endpoints(id).unwrap().0.1;
    let ts_at = |val: u32| tcp::Options { timestamps: Some((val, our_ts)), ..Default::default() };
    let synack =
        tcp::Options { mss: Some(1460), timestamps: Some((1000, our_ts)), ..Default::default() };
    s.receive(
        c,
        &segment(80, port, 5000, iss + 1, tcp::flag::SYN | tcp::flag::ACK, &synack, &[]),
        T0,
    );
    while s.event().is_some() {}
    s.tcp_ready(id, T0);
    all_sent(&mut s);
    // Data with a newer timestamp: taken.
    s.receive(c, &segment(80, port, 5001, iss + 1, tcp::flag::ACK, &ts_at(1001), b"new"), T0);
    assert_eq!(ba.0.borrow().readable(), 3);
    // Data with an older one, in the window: an old duplicate from the wrapped sequence space.
    s.receive(c, &segment(80, port, 5004, iss + 1, tcp::flag::ACK, &ts_at(900), b"old"), T0);
    assert_eq!(ba.0.borrow().readable(), 3);
    let acks = all_sent(&mut s);
    assert!(
        acks.iter().any(|a| a.1 == 5004 && a.3 == 0),
        "answered with an ACK saying where we are"
    );
    // Without a timestamp at all, once agreed: dropped silently.
    s.receive(
        c,
        &segment(80, port, 5004, iss + 1, tcp::flag::ACK, &tcp::Options::default(), b"bare"),
        T0,
    );
    assert_eq!(ba.0.borrow().readable(), 3);
    assert!(all_sent(&mut s).is_empty());
}

#[test]
fn a_path_that_swallows_large_segments_is_found_out() {
    let mut w = Wire::new();
    let ((a, ba), (b, bb)) = open(&mut w, IP_B.into(), 64 * 1024);
    // From now on nothing over 1,100 bytes gets through, and no router says why.
    w.max_frame = 1100;
    let data = pattern(100_000);
    let got = transfer(&mut w, true, (a, &ba), (b, &bb), &data, Duration::secs(60));
    assert!(got == data, "{} of {} bytes", got.len(), data.len());
}
