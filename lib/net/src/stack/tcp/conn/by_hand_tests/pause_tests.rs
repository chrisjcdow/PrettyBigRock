// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Loss recovery by hand, on paths that pause, delay and merge (found by round 3 of the review of 25
//! December 2026; note 0038, Changes).

use super::*;

const MSS: u32 = 1448;

fn stamped(o: tcp::Options, val: u32, echo: u32) -> tcp::Options {
    tcp::Options { timestamps: Some((val, echo)), ..o }
}

fn ms(t: Time) -> u32 {
    (t.0 / 1_000_000) as u32
}

/// A connection with SACK, window scaling and timestamps, a round trip of 5 ms measured, `n`
/// segments in flight and `more` written behind them.
fn timed(n: u32, more: u32) -> (Conn, Fake, u32) {
    let o = tcp::Options { window_scale: Some(7), ..with_sack() };
    let (mut c, f) = open(stamped(o, 1, ms(T0)), 65535, 65536);
    f.send.set(MSS as usize);
    let sent = ready(&mut c, T0);
    assert_eq!(sent.len(), 1);
    let at = ISS + 1 + MSS;
    ack(&mut c, at, 65535, stamped(Default::default(), 2, ms(T0) - 5), T0);
    c.cc.cwnd = u64::from(n * MSS);
    f.send.set(((n + more) * MSS) as usize);
    assert_eq!(ready(&mut c, T0).len(), n as usize);
    (c, f, at)
}

/// RFC 8985, section 7.4.2: a probe that carried new data is no copy of anything, and its
/// acknowledgement says nothing about a loss. Here nothing is ever lost: a Wi-Fi link paused for
/// 20 ms, and everything then arrives, in order, once.
#[test]
fn a_pause_on_a_clean_path_is_not_a_loss() {
    let (mut c, _f, at) = timed(40, 100);
    let window = c.cc.cwnd;
    let at_probe = c.tail_at.expect("a probe is due");
    let mut out = Out::default();
    c.timers(at_probe, &mut out);
    assert_eq!(out.emits.len(), 1);
    assert_eq!(out.emits[0].seq.0, at + 40 * MSS, "new data, nothing sent twice");
    let now = T0 + Duration::ms(25);
    let mut window_before = window;
    for k in 1..=41 {
        window_before = c.cc.cwnd;
        let echo = if k == 41 { ms(at_probe) } else { ms(T0) };
        ack(&mut c, at + k * MSS, 65535, stamped(Default::default(), 3, echo), now);
    }
    assert!(
        c.cc.cwnd >= window_before && c.cc.slow_start(),
        "nothing was lost, and the window went from {} to {} segments (ssthresh {})",
        window_before / u64::from(MSS),
        c.cc.cwnd / u64::from(MSS),
        c.cc.ssthresh / u64::from(MSS)
    );
}

/// The same probe, when the acknowledgement was lost and not the data.
#[test]
fn a_lost_acknowledgement_is_not_a_loss_of_data() {
    let (mut c, _f, at) = timed(40, 0);
    let window = c.cc.cwnd;
    let t = c.tail_at.unwrap();
    let mut out = Out::default();
    c.timers(t, &mut out);
    assert_eq!(out.emits[0].seq.0, at + 39 * MSS);
    // The other end had it all, its last ACK was lost, and it answers the copy with where it is
    // and a D-SACK (RFC 2883).
    let o = sack(&[(at + 39 * MSS, at + 40 * MSS)]);
    ack(&mut c, at + 40 * MSS, 65535, stamped(o, 3, ms(t)), t + Duration::ms(5));
    assert!(
        c.cc.cwnd >= window,
        "{} to {} segments, though the ACK says it had the segment already",
        window / u64::from(MSS),
        c.cc.cwnd / u64::from(MSS)
    );
}

/// The first acknowledgement that shows a loss may show a big one (receivers that merge
/// segments send one for a whole train). What is lost goes first (RFC 6675, NextSeg), and paced by
/// what arrived (RFC 6937), not a window of new data in one burst.
#[test]
fn a_recovery_begun_by_one_ack_is_paced_and_fills_the_holes() {
    let (mut c, _f, at) = timed(200, 1000);
    // 0..190 lost, ten arrived.
    let o = sack(&[(at + 190 * MSS, at + 200 * MSS)]);
    let sent = ack(&mut c, at, 65535, stamped(o, 3, ms(T0)), T0 + Duration::ms(5));
    let end = at + 200 * MSS;
    let new = sent.iter().filter(|e| e.len > 0 && e.seq.0 >= end).count();
    let old = sent.iter().filter(|e| e.len > 0 && e.seq.0 < end).count();
    assert!(
        new + old <= 12,
        "ten segments arrived, and {new} new and {old} lost ones go out in one burst"
    );
}

/// Without timestamps an acknowledgement that moves on during a recovery may be for the first copy,
/// which was only late: that says nothing about what was sent after it (RFC 6675's rules resend one
/// segment here).
#[test]
fn a_late_segment_without_timestamps_doesnt_send_the_window_again() {
    let o = tcp::Options { window_scale: Some(7), ..with_sack() };
    let (mut c, f) = open(o, 65535, 65536);
    let at = warm(&mut c, &f, 105, 65535);
    // (The warming up took no time at all; the path has a round trip of 20 ms.)
    c.rtt = Rtt::default();
    c.rtt.sample(Duration::ms(20));
    c.cc.cwnd = 100 * 1460;
    f.send.set(100 * 1460);
    assert_eq!(ready(&mut c, T0).len(), 100);
    // Segment 0 is overtaken by five, then arrives; the rest follow, all in order. Nothing is lost.
    let mut again = 0;
    let mut now = T0 + Duration::ms(20);
    for k in 2..=6 {
        again += ack(&mut c, at, 65535, sack(&[(at + 1460, at + k * 1460)]), now).len();
    }
    for k in 6..=100 {
        now = now + Duration(100_000);
        again += ack(&mut c, at + k * 1460, 65535, Default::default(), now)
            .iter()
            .filter(|e| e.len > 0)
            .count();
    }
    assert!(again <= 3, "{again} segments sent twice, of 100, for one that came a little late");
}

struct Dice(u64);
impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

/// Any acknowledgements, SACKs, echoes, windows, MTUs and timers whatever: a call never panics, never
/// sends without limit, only sends what the app wrote and their window allows, and the timers
/// always move on. (`seeds` hostile ends.)
#[test]
fn a_lying_receiver_gets_no_flood() {
    let seeds = std::env::var("PBR_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    let (mut steps, mut finished) = (0, 0);
    for seed in 0..seeds {
        let mut r = Dice(seed * 7919 + 1);
        let ts = r.below(2) == 0;
        let mut o = if r.below(4) == 0 { plain() } else { with_sack() };
        o.window_scale = Some(r.below(15) as u8);
        o.mss = Some([88, 536, 1460][r.below(3) as usize]);
        if ts {
            o.timestamps = Some((1, 0));
        }
        let (mut c, f) = open(o, 65535, 65536);
        // Near the sequence numbers' wrap, or 2 GiB.
        let shift =
            [0u32, u32::MAX - ISS - 20_000, 0x7fff_ffff - ISS - 20_000][r.below(3) as usize];
        for s in [
            &mut c.snd_una,
            &mut c.snd_nxt,
            &mut c.snd_max,
            &mut c.iss,
            &mut c.rexmit_next,
            &mut c.lost_to,
            &mut c.snd_wl2,
        ] {
            *s = s.add(shift);
        }
        let mut now = T0;
        let mut edge = c.snd_una.add(c.snd_wnd);
        for step in 0..2000 {
            now = now + Duration(r.below(30_000_000));
            let mut out = Out::default();
            let what = r.below(20);
            match what {
                0 => {
                    if c.end.is_none() {
                        f.send.set((f.send.get() + r.below(200_000) as usize).min(1 << 20));
                    }
                    c.ready(now, &mut out);
                }
                1 if r.below(100) == 0 => c.shutdown(now, &mut out),
                2 if r.below(100) == 0 => c.release(false, now, &mut out),
                3 if r.below(50) == 0 => c.set_path_mss(536 + r.below(900) as u32),
                4..=6 => {
                    if let Some(t) = c.deadline() {
                        now = now.max(t);
                        c.timers(now, &mut out);
                        if let Some(t2) = c.deadline() {
                            assert!(t2 > now, "seed {seed} step {step}: due again at once");
                        }
                    }
                }
                _ => {
                    let flight = c.snd_max.since(c.snd_una);
                    let a = match r.below(4) {
                        0 => c.snd_una.add(r.below(u64::from(flight) + 1) as u32),
                        1 => c.snd_una.sub(r.below(3000) as u32),
                        _ => c.snd_una,
                    };
                    let mut b = Vec::new();
                    for _ in 0..r.below(4) {
                        let s = c.snd_una.add(r.below(u64::from(flight) + 2) as u32);
                        let len = [1, 1460, 20_000][r.below(3) as usize];
                        let e = s.add(r.below(len) as u32 + 1);
                        b.push((s.0, if r.below(2) == 0 { c.snd_max.0 } else { e.0 }));
                    }
                    let mut o = sack(&b);
                    if ts {
                        let e = ms(now).wrapping_sub(r.below(200) as u32);
                        o.timestamps = Some((step as u32 + 2, e));
                    }
                    let w = if r.below(10) == 0 { 0 } else { r.below(65536) as u16 };
                    let before = c.cc.cwnd.max(c.cc.ssthresh.min(1 << 21));
                    c.input(&seg(IRS + 1, a.0, flag::ACK, w, o, &[]), now, &mut out);
                    let sent: usize = out.emits.iter().map(|e| e.len).sum();
                    assert!(
                        c.recovery.is_some()
                            || sent as u64 <= before.max(c.cc.cwnd) + 3000
                            || !c.sack_ok,
                        "seed {seed} step {step}: {sent} bytes for one ACK, the window {before}"
                    );
                }
            }
            steps += 1;
            if c.state == State::Closed {
                break;
            }
            edge = edge.max(c.snd_una.add(c.snd_wnd)).max(c.snd_max);
            assert!(c.pipe() <= c.snd_nxt.since(c.snd_una));
            assert!(c.snd_una.le(c.snd_nxt) && c.snd_nxt.le(c.snd_max));
            let owed = c.snd_max != c.snd_una || f.send.get() > 0;
            if owed && c.syn_acked && !c.held {
                assert!(
                    c.deadline().is_some(),
                    "seed {seed} step {step} ({what}): {:?} with {} to send, {} on its way, and no timer",
                    c.state,
                    f.send.get(),
                    c.snd_max.since(c.snd_una)
                );
            }
            for e in &out.emits {
                if e.len > 0 {
                    assert!(e.data_at + e.len <= 1 << 20, "seed {seed}");
                    let end = e.seq.add(e.len as u32);
                    assert!(end.le(c.snd_max), "seed {seed}: past what was sent");
                }
            }
        }
        // And now it turns honest: takes everything there is, in order. It all ends.
        if c.state == State::Closed {
            continue;
        }
        finished += 1;
        let mut out = Out::default();
        c.shutdown(now, &mut out);
        let limit = now + Duration::secs(4 * 3600);
        let mut have = c.snd_una;
        let mut pieces: Vec<(Seq, Seq)> = Vec::new();
        let mut val = 5000;
        while c.state != State::Closed && c.state != State::FinWait2 {
            assert!(now < limit, "seed {seed}: never finishes: {}", c.describe());
            now = now + Duration::ms(3);
            let emits = core::mem::take(&mut out.emits);
            if emits
                .iter()
                .all(|e| e.len == 0 && e.flags & flag::FIN == 0 && e.seq != c.snd_una.sub(1))
            {
                let Some(t) = c.deadline() else { panic!("seed {seed}: stuck: {}", c.describe()) };
                now = now.max(t);
                c.timers(now, &mut out);
                continue;
            }
            for e in emits {
                let end = e.seq.add(e.len as u32 + u32::from(e.flags & flag::FIN != 0));
                if have.lt(end) {
                    add_range(&mut pieces, e.seq.max(have), end);
                }
                while pieces.first().is_some_and(|p| p.0.le(have)) {
                    have = have.max(pieces.remove(0).1);
                }
                let b: Vec<_> = pieces.iter().rev().take(3).map(|p| (p.0.0, p.1.0)).collect();
                let mut o = sack(&b);
                if ts {
                    val += 1;
                    o.timestamps = Some((val, e.options.timestamps.map_or(0, |t| t.0)));
                }
                c.input(&seg(IRS + 1, have.0, flag::ACK, 60_000, o, &[]), now, &mut out);
            }
        }
    }
    std::println!("{steps} steps, {finished} of {seeds} went on to the end");
}
