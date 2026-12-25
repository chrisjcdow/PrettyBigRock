// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Round 2 of the review: how long transfers take over a path with a rate and a queue (the same
//! file runs with an older version of the stack, to compare).

use super::*;
use std::collections::BTreeMap as Map;

struct Path {
    /// Bits a second, the queue in bytes, one way.
    rate: u64,
    queue: u64,
    delay: Duration,
    /// Frames lost of ten thousand, data and ACKs alike; and held back a little.
    loss: u64,
    reorder: u64,
    ring: usize,
    bytes: usize,
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

/// Milliseconds until everything has arrived, and how many frames the sender sent for each
/// hundred needed.
fn time(p: &Path, seed: u64) -> (u64, u64) {
    let mut w = Wire::new();
    w.delay = p.delay;
    let ((a, ba), (b, bb)) = open(&mut w, IP_B.into(), p.ring);
    // (The window that `accept` opened has to arrive.)
    w.run(w.now + Duration::secs(2), |_| false);
    let mut r = Rng(seed * 7919 + 1);
    let start = w.now;
    let mut now = w.now;
    let mut busy = [now; 2];
    let mut flight: Map<(u64, u64), (bool, Vec<u8>)> = Map::new();
    let (mut n, mut written, mut got, mut frames) = (0u64, 0usize, 0usize, 0u64);
    let trace = std::env::var("PBR_TRACE").is_ok();
    let mut last = 0;
    let junk = std::vec![5u8; p.ring];
    while got < p.bytes {
        let m = ba.write(&junk[..p.ring.min(p.bytes - written)]);
        written += m;
        if m > 0 {
            w.a.tcp_ready(a, now);
        }
        let d = bb.read().len();
        got += d;
        if d > 0 {
            w.b.tcp_ready(b, now);
        }
        for to_b in [true, false] {
            let s = if to_b { &mut w.a } else { &mut w.b };
            while let Some((_, f)) = s.transmit() {
                frames += u64::from(to_b);
                let line = &mut busy[usize::from(to_b)];
                let from = (*line).max(now);
                if (from - now).0 / 8 * p.rate / 1_000_000_000 > p.queue || r.below(10_000) < p.loss
                {
                    if trace {
                        std::eprintln!("{:>9} us: dropped, to b {to_b}", (now - start).0 / 1000);
                    }
                    continue;
                }
                *line = from + Duration(f.len() as u64 * 8 * 1_000_000_000 / p.rate);
                let mut at = *line + p.delay;
                if r.below(10_000) < p.reorder {
                    at = at + Duration(500_000);
                }
                n += 1;
                flight.insert((at.0, n), (to_b, f));
            }
        }
        while w.a.event().is_some() {}
        while w.b.event().is_some() {}
        let timers = [w.a.poll(now), w.b.poll(now)].into_iter().flatten().map(|t| t.0);
        let next = timers.chain(flight.keys().next().map(|k| k.0)).min();
        let Some(next) = next else { return (u64::MAX, 0) };
        if w.a.has_frames() || w.b.has_frames() {
            continue;
        }
        now = Time(next.max(now.0));
        if (now - start) > Duration::secs(3000) {
            return (u64::MAX, frames);
        }
        while let Some(e) = flight.first_entry() {
            if e.key().0 > now.0 {
                break;
            }
            let (to_b, f) = e.remove();
            if to_b { w.b.receive(w.cb, &f, now) } else { w.a.receive(w.ca, &f, now) }
        }
        w.a.poll(now);
        w.b.poll(now);
        if trace && (now - start).0 / 1_000_000 != last {
            last = (now - start).0 / 1_000_000;
            std::eprintln!("{last:>6} ms: {}", w.a.tcp.conns[&a].describe());
        }
    }
    ((now - start).as_ms(), frames * 146_000 / p.bytes as u64)
}

#[test]
#[ignore = "a measurement: run with --release --ignored --nocapture"]
fn how_long_transfers_take() {
    let m = 1_000_000;
    let k = 1024;
    std::eprintln!("rate queue rtt loss/10000 reorder ring | median ms (of 5), worst, frames%");
    // (`PBR_PATH=n` runs one of them, and `PBR_TRACE=1` prints the sender each millisecond.)
    let only: Option<usize> = std::env::var("PBR_PATH").ok().and_then(|n| n.parse().ok());
    let paths = [
        (1000 * m, 256 * k, 1, 0, 0, 2048 * k, 20 * m as usize),
        (1000 * m, 64 * k, 1, 0, 0, 256 * k, 20 * m as usize),
        (1000 * m, 256 * k, 1, 10, 0, 256 * k, 20 * m as usize),
        (100 * m, 64 * k, 1, 0, 0, 256 * k, 10 * m as usize),
        (100 * m, 128 * k, 10, 0, 0, 2048 * k, 10 * m as usize),
        (100 * m, 128 * k, 10, 10, 0, 2048 * k, 10 * m as usize),
        (100 * m, 128 * k, 10, 100, 0, 256 * k, 5 * m as usize),
        (50 * m, 64 * k, 20, 0, 0, 256 * k, 10 * m as usize),
        (50 * m, 64 * k, 20, 0, 0, 1024 * k, 10 * m as usize),
        (100 * m, 256 * k, 50, 0, 0, 2048 * k, 20 * m as usize),
        (100 * m, 256 * k, 50, 10, 0, 2048 * k, 10 * m as usize),
        (100 * m, 256 * k, 50, 0, 100, 2048 * k, 10 * m as usize),
        (20 * m, 64 * k, 150, 0, 0, 2048 * k, 10 * m as usize),
        (20 * m, 64 * k, 300, 100, 0, 2048 * k, 2 * m as usize),
        (10 * m, 64 * k, 20, 500, 0, 256 * k, 2 * m as usize),
        (100 * m, 128 * k, 10, 100, 0, 256 * k, 200 * k),
    ];
    for (i, (rate, queue, ms, loss, reorder, ring, bytes)) in paths.into_iter().enumerate() {
        if only.is_some_and(|n| n != i) {
            continue;
        }
        let p = Path {
            rate,
            queue: queue as u64,
            delay: Duration(ms * 500_000),
            loss,
            reorder,
            ring,
            bytes,
        };
        let n = if loss + reorder == 0 { 1 } else { 5 };
        let mut all: Vec<_> = (1..=n).map(|s| time(&p, s)).collect();
        all.sort();
        std::eprintln!(
            "{:>4}M {:>4}K {ms:>3}ms {loss:>3} {reorder:>3} {:>4}K | {:>7} {:>7} {:>4}",
            rate / m,
            queue / 1024,
            ring / 1024,
            all[all.len() / 2].0,
            all[all.len() - 1].0,
            all[all.len() / 2].1
        );
    }
}

/// Transfers over a local network at a gigabit, the switch queueing 64 or 256 KiB: nothing is
/// lost but what the sender itself sends too much of.
#[test]
fn a_clean_gigabit_path_never_waits_for_the_timer() {
    for (ring, queue) in [(256 * 1024, 65536), (2048 * 1024, 262_144)] {
        let p = Path {
            rate: 1_000_000_000,
            queue,
            delay: Duration(500_000),
            loss: 0,
            reorder: 0,
            ring,
            bytes: 10_000_000,
        };
        let ms = time(&p, 1).0;
        assert!(ms < 500, "10 MB took {ms} ms, not about 90, with rings of {} KiB", ring / 1024);
    }
}
