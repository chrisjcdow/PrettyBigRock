// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! One connection driven by hand, against a peer that is honest but odd, or hostile. Each of these
//! found a fault in the review of 25 December 2026 (note 0038, Changes).

use super::*;
use alloc::rc::Rc;
use core::cell::Cell;

/// Buffers that hold only lengths, so gigabytes can pass quickly.
#[derive(Clone)]
struct Fake {
    send: Rc<Cell<usize>>,
    released: Rc<Cell<u64>>,
    room: Rc<Cell<usize>>,
    cap: usize,
}
impl Buffers for Fake {
    fn send_len(&self) -> usize {
        self.send.get()
    }
    fn send_read(&self, _: usize, out: &mut [u8]) -> usize {
        out.len()
    }
    fn send_release(&mut self, n: usize) {
        self.send.set(self.send.get() - n.min(self.send.get()));
        self.released.set(self.released.get() + n as u64);
    }
    fn recv_room(&self) -> usize {
        self.room.get()
    }
    fn recv_capacity(&self) -> usize {
        self.cap
    }
    fn recv_write(&mut self, _: usize, _: &[u8]) {}
    fn recv_commit(&mut self, n: usize) {
        self.room.set(self.room.get() - n);
    }
}

const ISS: u32 = 0x1000_0000;
const IRS: u32 = 7000;
const T0: Time = Time(1_000_000_000);

fn seg(seq: u32, ack: u32, flags: u8, window: u16, o: tcp::Options, p: &[u8]) -> tcp::Segment<'_> {
    tcp::Segment { src_port: 80, dst_port: 50000, seq, ack, flags, window, options: o, payload: p }
}

/// A connection we opened, established by a SYN-ACK with these options and window.
fn open(o: tcp::Options, window: u16, recv: usize) -> (Conn, Fake) {
    let f = Fake {
        send: Rc::new(Cell::new(0)),
        released: Rc::new(Cell::new(0)),
        room: Rc::new(Cell::new(recv)),
        cap: recv,
    };
    let start = Start {
        local: (IpAddr::V4([10, 0, 0, 1].into()), 50000),
        remote: (IpAddr::V4([10, 0, 0, 2].into()), 80),
        only: None,
        iss: Seq(ISS),
        path_mss: 1460,
        ts_offset: 0,
    };
    let mut out = Out::default();
    let mut c = Conn::connect(start, Box::new(f.clone()), T0, &mut out);
    let mut out = Out::default();
    c.input(&seg(IRS, ISS + 1, flag::SYN | flag::ACK, window, o, &[]), T0, &mut out);
    assert_eq!(c.state, State::Established);
    assert!(out.emits.is_empty(), "not before whoever asked has heard");
    assert_eq!(ready(&mut c, T0).len(), 1);
    (c, f)
}

fn plain() -> tcp::Options {
    tcp::Options { mss: Some(1460), ..Default::default() }
}

fn with_sack() -> tcp::Options {
    tcp::Options { mss: Some(1460), sack_permitted: true, ..Default::default() }
}

fn sack(blocks: &[(u32, u32)]) -> tcp::Options {
    let mut o = tcp::Options::default();
    for (i, b) in blocks.iter().enumerate() {
        o.sack[i] = *b;
    }
    o.sack_len = blocks.len();
    o
}

/// An ACK from the peer; what we send in answer.
fn ack(c: &mut Conn, ack: u32, window: u16, o: tcp::Options, now: Time) -> Vec<Emit> {
    let mut out = Out::default();
    c.input(&seg(IRS + 1, ack, flag::ACK, window, o, &[]), now, &mut out);
    out.emits
}

fn ready(c: &mut Conn, now: Time) -> Vec<Emit> {
    let mut out = Out::default();
    c.ready(now, &mut out);
    out.emits
}

/// Grows the congestion window honestly: `n` segments sent and acknowledged one by one.
/// Answers the next sequence number (nothing left in flight).
fn warm(c: &mut Conn, f: &Fake, n: usize, window: u16) -> u32 {
    f.send.set(n * 1460);
    let mut todo = ready(c, T0);
    let mut at = ISS + 1;
    while let Some(e) = (!todo.is_empty()).then(|| todo.remove(0)) {
        at = e.seq.add(e.len as u32).0;
        todo.extend(ack(c, at, window, tcp::Options::default(), T0));
    }
    assert_eq!(f.send.get(), 0);
    at
}

/// After exactly 4 GiB, `snd_una` can equal the first sequence number again, and the connection
/// takes that for "our SYN isn't acknowledged yet": it counts one byte too few as acknowledged,
/// and every byte after is one out of place.
#[test]
fn four_gigabytes_stay_in_place() {
    let (mut c, f) = open(plain(), 65535, 65536);
    let mut now = T0;
    // A first write of an odd size, then full segments for ever.
    let first = (u64::from(u32::MAX) % 1460) as usize;
    f.send.set(first);
    let mut todo: alloc::collections::VecDeque<Emit> = ready(&mut c, now).into();
    let mut acked = 0u64;
    while acked < (1 << 32) + 20_000 {
        // The peer takes the segments in order and acknowledges each.
        let e = todo.pop_front().expect("something in flight");
        // Where in the app's stream these bytes come from, and where the peer puts them.
        let from = f.released.get() + e.data_at as u64;
        assert_eq!(e.seq.0.wrapping_sub(ISS + 1), acked as u32, "in order");
        acked += e.len as u64;
        now = now + Duration::ms(1);
        // The app keeps it full of whole segments.
        f.send.set((f.send.get() + 60 * 1460).min(80 * 1460));
        let next =
            ack(&mut c, (ISS + 1).wrapping_add(acked as u32), 65535, Default::default(), now);
        todo.extend(next);
        assert_eq!(
            f.released.get(),
            acked,
            "the peer acknowledged {acked} bytes (the last from {from}), and as many must be let go"
        );
    }
}

/// RFC 7323, 2.2: the window in a SYN (or SYN-ACK) is never scaled.
#[test]
fn a_syn_acks_window_is_not_scaled() {
    let o = tcp::Options { mss: Some(1460), window_scale: Some(7), ..Default::default() };
    let (mut c, f) = open(o, 1000, 65536);
    f.send.set(100_000);
    let sent: usize = ready(&mut c, T0).iter().map(|e| e.len).sum();
    assert!(sent <= 1000, "sent {sent} bytes into a window of 1000");
}

/// RFC 9293, 3.8.6: a sender must cope with a window that shrinks; shut with data in flight, it
/// must be probed, and the connection live while the probes are answered.
#[test]
fn a_window_shut_with_data_in_flight_is_probed() {
    let (mut c, f) = open(plain(), 8000, 65536);
    f.send.set(1000);
    assert_eq!(ready(&mut c, T0).len(), 1);
    // The peer dropped it (short of memory) and shuts its window, and says so whenever asked.
    ack(&mut c, ISS + 1, 0, Default::default(), T0);
    let mut segments = 0;
    while let Some(now) = c.deadline() {
        let mut out = Out::default();
        c.timers(now, &mut out);
        assert!(
            c.state != State::Closed,
            "given up at {}s having sent {segments} probes",
            now.0 / 1_000_000_000
        );
        segments += out.emits.len();
        if !out.emits.is_empty() {
            ack(&mut c, ISS + 1, 0, Default::default(), now);
        }
        if now > T0 + Duration::secs(3600) {
            break;
        }
    }
    assert!(segments > 0);
}

/// A connection nobody holds any more, whose peer shut its window and went silent (or never
/// opens it): it must end some day, or strangers can fill the table for good.
#[test]
fn an_orphan_facing_a_shut_window_ends() {
    for answers in [false, true] {
        let (mut c, f) = open(plain(), 0, 65536);
        f.send.set(1000);
        assert!(ready(&mut c, T0).is_empty());
        let mut out = Out::default();
        c.release(false, T0, &mut out);
        let day = T0 + Duration::secs(24 * 3600);
        while c.state != State::Closed {
            let now = c.deadline().expect("a timer");
            assert!(now < day, "still here after a day (the peer answers probes: {answers})");
            let mut out = Out::default();
            c.timers(now, &mut out);
            if answers {
                ack(&mut c, ISS + 1, 0, Default::default(), now);
            }
        }
    }
}

/// The app is there but the peer is gone: probes unanswered must end the connection as
/// unanswered data does.
#[test]
fn unanswered_window_probes_end_the_connection() {
    let (mut c, f) = open(plain(), 0, 65536);
    f.send.set(1000);
    ready(&mut c, T0);
    while c.state != State::Closed {
        let now = c.deadline().expect("a timer");
        assert!(now < T0 + Duration::secs(24 * 3600), "still probing a silent peer after a day");
        c.timers(now, &mut Out::default());
    }
}

/// The peer's SACK blocks are remembered without a limit: one-byte pieces, four an ACK.
#[test]
fn sack_blocks_remembered_are_limited() {
    let (mut c, f) = open(tcp::Options { window_scale: Some(14), ..with_sack() }, 65535, 65536);
    let at = warm(&mut c, &f, 1500, 65535);
    f.send.set(2 << 20);
    ready(&mut c, T0);
    let flight = c.snd_max.since(c.snd_una);
    assert!(flight > 1 << 20, "{flight}");
    let mut s = at + 1;
    while s + 8 < at + flight {
        let b = [(s, s + 1), (s + 2, s + 3), (s + 4, s + 5), (s + 6, s + 7)];
        // (A window that changes, so these aren't even duplicates.)
        ack(&mut c, at, 65000 + (s % 500) as u16, sack(&b), T0);
        s += 8;
        assert!(c.sacked.len() <= 4 * MAX_RANGES, "{} pieces remembered", c.sacked.len());
    }
}

/// What the peer holds beyond a gap still takes up its window: SACKed bytes mustn't be
/// subtracted from what is compared with the window (RFC 9293, 3.8.4: SND.UNA + SND.WND).
#[test]
fn sacked_data_still_counts_against_the_window() {
    let (mut c, f) = open(with_sack(), 29200, 65536);
    let at = warm(&mut c, &f, 60, 29200);
    f.send.set(200_000);
    let first = ready(&mut c, T0);
    assert_eq!(first.iter().map(|e| e.len).sum::<usize>(), 29200, "a window's worth");
    // The first segment was lost; the other nineteen arrive, one ACK each.
    let edge = at + 29200;
    for k in 2..=20 {
        for e in ack(&mut c, at, 29200, sack(&[(at + 1460, at + k * 1460)]), T0) {
            let end = e.seq.0 + e.len as u32;
            assert!(end <= edge, "sent {} bytes past the window's edge", end - edge);
        }
    }
}

/// After a loss the connection must send less than before (RFC 5681, 6675): here each duplicate
/// ACK counts twice, once as SACKed bytes and once as the window's inflation.
#[test]
fn a_loss_slows_the_sender_down() {
    let (mut c, f) = open(tcp::Options { window_scale: Some(7), ..with_sack() }, 65535, 65536);
    let at = warm(&mut c, &f, 37, 65535);
    c.cc.cwnd = 40 * 1460;
    f.send.set(2_000_000);
    let before = ready(&mut c, T0).len();
    assert_eq!(before, 40);
    let mut new = 0;
    let mut again = 0;
    for k in 2..=40u32 {
        for e in ack(&mut c, at, 65535, sack(&[(at + 1460, at + k * 1460)]), T0) {
            if e.seq.0 >= at + 40 * 1460 { new += 1 } else { again += 1 }
        }
    }
    // RFC 6675's pipe rule allows about 0.7 x 40 - 1 in this round trip.
    assert!(
        new + again <= before * 7 / 10 + 2,
        "{new} new and {again} again in the round trip after a loss, {before} before it"
    );
}

/// Data exactly where we are must always be taken, however many pieces wait beyond it:
/// otherwise the connection can never move again.
#[test]
fn the_next_bytes_are_taken_however_many_pieces_wait() {
    let (mut c, _f) = open(with_sack(), 65535, 1 << 20);
    let mut out = Out::default();
    let data = [0u8; 1000];
    let base = IRS + 1;
    // Segments 0 and 1 lost, then every other one: 32 pieces.
    for i in 0..32u32 {
        let seq = base + 2000 + i * 2000;
        c.input(&seg(seq, ISS + 1, flag::ACK, 65535, Default::default(), &data), T0, &mut out);
    }
    assert_eq!(c.ooo.len(), 32);
    // The sender's timer sends segment 0 again, and again, and again.
    for i in 0..10 {
        let now = T0 + Duration::secs(1 << i);
        let s = seg(base, ISS + 1, flag::ACK, 65535, Default::default(), &data);
        c.input(&s, now, &mut out);
    }
    assert_eq!(c.rcv_nxt.since(Seq(base)), 1000, "the next bytes were refused every time");
}

/// RFC 6691, section 3: options lessen the data, or the packet outgrows the path (and this
/// stack then fragments it).
#[test]
fn sack_blocks_leave_room_for_themselves() {
    let o = tcp::Options { timestamps: Some((1, 0)), ..with_sack() };
    let (mut c, f) = open(o, 65535, 1 << 20);
    let ts = tcp::Options { timestamps: Some((2, 0)), ..Default::default() };
    // Data from the peer with a gap, while we have plenty to send.
    f.send.set(100_000);
    let mut out = Out::default();
    c.input(&seg(IRS + 1001, ISS + 1, flag::ACK, 65535, ts, &[0; 1000]), T0, &mut out);
    assert!(!out.emits.is_empty());
    for e in &out.emits {
        assert!(
            e.options.len() + e.len <= 1460,
            "{} bytes of options and {} of data on a path for 1460",
            e.options.len(),
            e.len
        );
    }
}

/// Once the app has finished (or its grant was taken back, which releases the connection), what
/// it goes on writing into its ring mustn't be sent.
#[test]
fn nothing_written_after_letting_go_is_sent() {
    let (mut c, f) = open(plain(), 65535, 65536);
    f.send.set(10 * 1460);
    let mut sent: Vec<Emit> = ready(&mut c, T0);
    let end = ISS + 1 + 10 * 1460;
    let mut out = Out::default();
    c.release(false, T0, &mut out);
    let mut now = T0;
    for _ in 0..1000 {
        // The app keeps its ring topped up; the other end acknowledges as usual.
        f.send.set(10 * 1460);
        now = now + Duration::ms(10);
        let Some(last) = sent.iter().map(|e| e.seq.0 + e.len as u32).max() else { break };
        assert!(
            last <= end || now < T0 + Duration::secs(5),
            "{} bytes written after the release were sent, {:?}",
            last - end,
            c.state
        );
        sent = ack(&mut c, last, 65535, Default::default(), now);
    }
}

/// RFC 9438, 5.8 and RFC 5681, 4.1: the window mustn't grow without limit while the app (or the
/// peer's window) is what holds the sender back, and a loss must cut from what was in flight.
#[test]
fn an_app_limited_connection_does_not_earn_a_huge_window() {
    let (mut c, f) = open(plain(), 65535, 65536);
    let mut now = T0;
    let mut at = ISS + 1;
    // A thousand small requests, one a round trip.
    for _ in 0..1000 {
        f.send.set(1000);
        assert_eq!(ready(&mut c, now).len(), 1);
        now = now + Duration::ms(20);
        at += 1000;
        ack(&mut c, at, 65535, Default::default(), now);
    }
    assert!(
        c.cc.cwnd <= 20 * 1460,
        "a window of {} segments, never having had more than one in flight",
        c.cc.cwnd / 1460
    );
}

/// RFC 9438, 4.6 / RFC 5681 equation 4: the threshold after a loss comes from the data in flight.
#[test]
fn a_loss_cuts_from_what_was_in_flight() {
    let mut cc = Congestion::new(1460);
    cc.cwnd = 1000 * 1460;
    cc.on_loss(40 * 1460);
    assert!(cc.cwnd <= 40 * 1460, "{} segments after losing one of 40", cc.cwnd / 1460);
}

/// RFC 5681, 4.1: after an idle time longer than the timeout, start again from the first window.
#[test]
fn an_idle_connection_does_not_burst() {
    let (mut c, f) = open(tcp::Options { window_scale: Some(7), ..plain() }, 65535, 65536);
    warm(&mut c, &f, 1000, 65535);
    f.send.set(1000 * 1460);
    let n = ready(&mut c, T0 + Duration::secs(3600)).len();
    assert!(n <= 10, "{n} segments at once after an hour's silence");
}

/// RFC 6675, section 2: with SACK, an ACK with a new block is a duplicate whatever its window.
/// A receiver whose app reads meanwhile changes the window with each one.
#[test]
fn sack_with_a_moving_window_still_shows_a_loss() {
    let (mut c, f) = open(with_sack(), 40000, 65536);
    let at = warm(&mut c, &f, 20, 40000);
    f.send.set(20 * 1460);
    ready(&mut c, T0);
    let mut resent = false;
    for k in 2..=20u32 {
        let o = sack(&[(at + 1460, at + k * 1460)]);
        resent |= ack(&mut c, at, (40000 + k * 100) as u16, o, T0).iter().any(|e| e.seq.0 == at);
    }
    assert!(resent, "nineteen SACKs, and the lost segment waits for the timer");
}

impl Conn {
    /// Where a connection is, for a simulation that found it stuck.
    pub fn congestion(&self) -> std::string::String {
        std::format!(
            "ssthresh {} recovery {} srtt {:?}",
            self.cc.ssthresh as i64,
            self.recovery.is_some(),
            self.rtt.srtt()
        )
    }

    pub fn describe(&self) -> std::string::String {
        std::format!(
            "{:?} una {} nxt +{} max +{} data +{} wnd {} cwnd {} tries {} rto {:?} persist {:?}, rcv {} adv +{} room {} ooo {}",
            self.state,
            self.snd_una.since(self.iss),
            self.snd_nxt.since(self.snd_una),
            self.snd_max.since(self.snd_una),
            self.buffers.send_len(),
            self.snd_wnd,
            self.cc.cwnd,
            self.tries,
            self.rto_at.map(|t| t.0 / 1_000_000),
            self.persist_at.map(|t| t.0 / 1_000_000),
            self.rcv_nxt.since(self.irs),
            self.rcv_adv.0.wrapping_sub(self.rcv_nxt.0) as i32,
            self.buffers.recv_room(),
            self.ooo.len(),
        )
    }
}

/// What one ACK costs once a hostile peer has filled our memory of its SACK blocks.
#[test]
#[ignore = "a measurement: run with --release --ignored --nocapture"]
fn the_cost_of_an_ack_with_many_pieces() {
    let (mut c, f) = open(tcp::Options { window_scale: Some(14), ..with_sack() }, 65535, 65536);
    let at = warm(&mut c, &f, 1500, 65535);
    f.send.set(2 << 20);
    ready(&mut c, T0);
    for n in [40_000u32, 80_000] {
        // (Straight into the list, as the ACKs would; one by one they take minutes.)
        c.sacked = (0..n).map(|i| (Seq(at + 1 + 2 * i), Seq(at + 2 + 2 * i))).collect();
        let start = std::time::Instant::now();
        for i in 0..10 {
            let b = [(at + 1, at + 2), (at + 3, at + 4), (at + 5, at + 6), (at + 7, at + 8)];
            ack(&mut c, at, 60000 + i, sack(&b), T0);
        }
        std::eprintln!("{n} pieces: {:?} an ACK", start.elapsed() / 10);
    }
}

mod recovery_tests;

mod pause_tests;
