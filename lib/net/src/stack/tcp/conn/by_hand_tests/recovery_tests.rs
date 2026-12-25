// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Round 2 of the review: one connection by hand.

use super::*;

fn wide() -> tcp::Options {
    tcp::Options { window_scale: Some(7), ..with_sack() }
}

/// `n` full segments in flight from a warmed-up connection, all of what the app has written.
fn flying(o: tcp::Options, n: u32) -> (Conn, Fake, u32) {
    let (mut c, f) = open(o, 65535, 65536);
    let at = warm(&mut c, &f, n as usize + 5, 65535);
    c.cc.cwnd = u64::from(n) * 1460;
    f.send.set(n as usize * 1460);
    assert_eq!(ready(&mut c, T0).len(), n as usize);
    (c, f, at)
}

/// RFC 6675, section 5, step 2: fewer than three duplicate ACKs, but one of them says far more
/// than three segments have arrived beyond the gap. Any receiver whose card or driver merges
/// segments (Linux's GRO) acknowledges a whole train with one ACK, and ACKs get lost.
#[test]
fn one_ack_that_shows_a_loss_is_enough() {
    let (mut c, _f, at) = flying(wide(), 40);
    let o = sack(&[(at + 1460, at + 40 * 1460)]);
    let sent = ack(&mut c, at, 65535, o, T0 + Duration::ms(20));
    assert!(
        sent.iter().any(|e| e.seq.0 == at && e.len > 0),
        "39 segments are known to have come after the lost one, and it waits {:?} for the timer",
        c.rto_at.map(|t| t - T0)
    );
}

/// The same at the end of a recovery: a segment first sent during it was lost, and what came
/// after has already been SACKed, so no new duplicate ACK will ever come.
#[test]
fn a_loss_already_known_when_recovery_ends_is_repaired() {
    let (mut c, f, at) = flying(wide(), 40);
    // Segment 0 lost; the rest arrive, and the app has twenty segments more.
    f.send.set(60 * 1460);
    let mut new = Vec::new();
    for k in 2..=40u32 {
        new.extend(ack(&mut c, at, 65535, sack(&[(at + 1460, at + k * 1460)]), T0));
    }
    let end = at + 60 * 1460;
    let top = new.iter().map(|e| e.seq.0 + e.len as u32).max().unwrap();
    assert_eq!(top, end, "all sixty are sent");
    // Of those, segment 40 is lost, and 41..60 come before the resent segment 0.
    for k in 42..=60u32 {
        let o = sack(&[(at + 41 * 1460, at + k * 1460), (at + 1460, at + 40 * 1460)]);
        new.extend(ack(&mut c, at, 65535, o, T0 + Duration::ms(20)));
    }
    let o = sack(&[(at + 41 * 1460, end)]);
    let now = T0 + Duration::ms(40);
    new.extend(ack(&mut c, at + 40 * 1460, 65535, o, now));
    assert!(
        new.iter().filter(|e| e.seq.0 == at + 40 * 1460).count() > 1,
        "19 segments after it are SACKed; nothing sent, the timer in {:?}",
        c.rto_at.map(|t| t - now)
    );
}

/// RFC 9293, 3.8.6.1 (MUST-37): while the other end answers, a connection stays open however
/// long its window is shut. Here only our FIN waits, which a receiver with no room refuses
/// (3.10.7.4: with a zero window only ACKs, URGs and RSTs are acceptable).
#[test]
fn a_fin_facing_a_shut_window_waits() {
    let (mut c, f) = open(plain(), 1000, 65536);
    f.send.set(1000);
    assert_eq!(ready(&mut c, T0).len(), 1);
    // All of it taken, and the window full: its app is busy.
    ack(&mut c, ISS + 1001, 0, Default::default(), T0);
    let mut out = Out::default();
    c.shutdown(T0, &mut out);
    while let Some(now) = c.deadline() {
        if now > T0 + Duration::secs(3600) {
            break;
        }
        let mut out = Out::default();
        c.timers(now, &mut out);
        assert!(
            c.state != State::Closed,
            "reset after {}s, though the other end answered every time; it had 1000 bytes unread",
            (now - T0).0 / 1_000_000_000
        );
        for _ in &out.emits {
            ack(&mut c, ISS + 1001, 0, Default::default(), now);
        }
    }
}

/// After a timeout the congestion window is one segment. ACKs of the first flight that were only
/// late (a Wi-Fi pause) then start a recovery, and `pipe`, counted up to `snd_nxt`, sees nothing
/// of what `fill_holes` resends beyond it.
#[test]
fn recovery_after_a_timeout_keeps_to_the_congestion_window() {
    let (mut c, _f, at) = flying(wide(), 200);
    // Segments 0..100 lost, and the ACKs of the rest late.
    let now = c.rto_at.unwrap();
    let mut out = Out::default();
    c.timers(now, &mut out);
    assert_eq!(out.emits.len(), 1);
    let mut worst = (0, 0);
    for k in 101..=130u32 {
        let o = sack(&[(at + 100 * 1460, at + k * 1460)]);
        let sent: usize = ack(&mut c, at, 65535, o, now).iter().map(|e| e.len).sum();
        worst = worst.max((sent / 1460, c.cc.cwnd as usize / 1460));
    }
    assert!(
        worst.0 <= worst.1.max(4),
        "{} segments at once, the window being {}",
        worst.0,
        worst.1
    );
}

/// RFC 6582, section 3.2, step 3: a partial ACK takes back the window's inflation by what it
/// acknowledged. Without SACK, two losses in one window.
#[test]
fn a_partial_ack_deflates_the_window() {
    let (mut c, f, at) = flying(tcp::Options { window_scale: Some(7), ..plain() }, 40);
    f.send.set(1000 * 1460);
    // Segments 0 and 20 lost: 38 duplicate ACKs.
    for _ in 0..38 {
        ack(&mut c, at, 65535, Default::default(), T0);
    }
    // The resent segment 0 comes: 20 is next.
    let before = c.snd_nxt;
    ack(&mut c, at + 20 * 1460, 65535, Default::default(), T0);
    let flight = c.snd_nxt.since(c.snd_una) / 1460;
    // On its way in truth: 20 (resent), what was sent since the loss, nothing of 21..40.
    let on_its_way = c.snd_nxt.since(Seq(at + 40 * 1460)) / 1460 + 1;
    assert!(
        on_its_way <= 29,
        "{on_its_way} segments on their way, the window being {} ({} sent at once; flight {flight})",
        c.cc.cwnd / 1460,
        c.snd_nxt.since(before) / 1460
    );
}

/// An app that takes back bytes already sent has broken its connection (`ring_holds_what_it_owes`):
/// unless it finishes in the same moment, when `end` is put before what was sent.
#[test]
fn taking_back_sent_data_and_finishing_resets() {
    let (mut c, f, at) = flying(plain(), 10);
    f.send.set(1000);
    let mut out = Out::default();
    c.shutdown(T0, &mut out);
    // The other end takes all ten.
    ack(&mut c, at + 10 * 1460, 65535, Default::default(), T0);
    let mut now = T0;
    while let Some(t) = c.deadline() {
        now = t;
        c.timers(t, &mut Out::default());
    }
    assert!(
        c.state == State::Closed || c.state == State::FinWait1,
        "{:?} with no timer at {now:?}, `fin_acked` {}: no FIN was ever sent, and none will be",
        c.state,
        c.fin_acked
    );
}

/// A recovery that took longer than the timeout isn't idleness: segments were being resent all
/// along (RFC 5681, 4.1: "has not sent data").
#[test]
fn a_long_recovery_is_not_idleness() {
    let (mut c, f, at) = flying(wide(), 100);
    // Four losses, repaired one after another on a slow path.
    let rtt = Duration::ms(700);
    let mut now = T0 + rtt;
    let gaps = [0u32, 20, 40, 60];
    for k in [98u32, 99, 100] {
        let b = [
            (at + 61 * 1460, at + k * 1460),
            (at + 41 * 1460, at + 60 * 1460),
            (at + 21 * 1460, at + 40 * 1460),
            (at + 1460, at + 20 * 1460),
        ];
        ack(&mut c, at, 65535, sack(&b), now);
    }
    let window = c.cc.cwnd;
    for g in [20u32, 40, 60, 100] {
        now = now + Duration::ms(400);
        if g == 100 {
            f.send.set(f.send.get() + 500 * 1460);
        }
        ack(&mut c, at + g * 1460, 65535, Default::default(), now);
    }
    let _ = gaps;
    assert!(c.cc.cwnd >= window, "{} segments, from {}", c.cc.cwnd / 1460, window / 1460);
}

/// The start of a transfer fills the path's queue, and the end of the flight is lost with nothing
/// after it to be SACKed. In recovery each partial ACK then lets out one segment, `pipe` still
/// counting all the rest as on its way; the other end waits its 100 ms before acknowledging one
/// segment alone; and each ACK puts the timer off by another second. (Two round trips would do.)
#[test]
fn a_lost_end_of_a_flight_is_not_repaired_one_segment_at_a_time() {
    let (mut c, _f, at) = flying(wide(), 200);
    let mut now = T0 + Duration::ms(1);
    // Segment 0 lost, 1..100 arrive, 100..200 lost.
    for k in 2..=100u32 {
        ack(&mut c, at, 65535, sack(&[(at + 1460, at + k * 1460)]), now);
    }
    // Segment 0, resent, arrives: 100 is next.
    let mut next = at + 100 * 1460;
    now = now + Duration::ms(1);
    let mut coming = ack(&mut c, next, 65535, Default::default(), now);
    while next != at + 200 * 1460 {
        assert!(!coming.is_empty(), "nothing on its way");
        for e in &coming {
            if e.seq.0 == next {
                next += e.len as u32;
            }
        }
        // One segment is acknowledged after the delay; more, at once.
        now = now + Duration::ms(if coming.len() > 1 { 1 } else { 100 });
        coming = ack(&mut c, next, 65535, Default::default(), now);
        assert!(
            now < T0 + Duration::secs(3),
            "3 s on a path of 1 ms, {} of 100 segments repaired, the timer in {:?}",
            (next - at) / 1460 - 100,
            c.rto_at.map(|t| t - now)
        );
    }
}
