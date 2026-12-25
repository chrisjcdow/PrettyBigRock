// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The clock in a simulated world (from stage 8b's review, round 2): one client whose clock drifts and
//! is slewed as the kernel slews it (500 parts per million, not at once), and servers that are
//! functions: honest ones with a delay, jitter and losses, or anything else. It runs in the order
//! of the service's loop (`services/net/src/main.rs`), and quickly: a day takes milliseconds. The
//! surveys, which print how far out the clock gets, take a minute or two:
//! `cargo test --release -p pbr-net --lib world -- --ignored --nocapture`.

use super::*;
use crate::rng::Rng;
use alloc::string::String;
use alloc::vec;
use std::boxed::Box;

const SEC: i128 = 1_000_000_000;
const MS: i128 = 1_000_000;
const DAY: u64 = 86_400;

/// What a server does with a question: nothing, or answers.
#[derive(Clone, Copy, Debug)]
struct Does {
    /// How far the time it gives is from the truth.
    offset: i128,
    /// How long the question took to reach it, and the answer to come back.
    there: Duration,
    back: Duration,
    kiss: Option<&'static [u8; 4]>,
    /// "I don't know your keys" (forged by a listener, or true), and how long after the question
    /// it comes; and whether the real answer comes too.
    nak: Option<Duration>,
    silent: bool,
}

/// What a behaviour is told: the time since the start, the number of the question, how far the
/// client's clock is from the truth, and random numbers.
struct Ask<'a> {
    at: Duration,
    #[allow(dead_code)]
    n: usize,
    error: i128,
    rng: &'a mut Rng,
}

type Behaviour = Box<dyn FnMut(Ask) -> Option<Does>>;

fn within(rng: &mut Rng, low: i128, high: i128) -> i128 {
    low + rng.below((high - low + 1) as u64) as i128
}

fn answers(offset: i128, there: Duration, back: Duration) -> Does {
    Does { offset, there, back, kiss: None, nak: None, silent: false }
}

/// An honest server: its clock `offset` out, a round trip of `rtt` and up to `jitter` more each
/// way, and so many questions in a thousand lost.
fn honest(offset: i128, rtt_ms: i128, jitter_ms: i128, lost: u64) -> Behaviour {
    Box::new(move |a| {
        if a.rng.below(1000) < lost {
            return None;
        }
        let mut way = || Duration((rtt_ms * MS / 2 + within(a.rng, 0, jitter_ms * MS)) as u64);
        Some(answers(offset, way(), way()))
    })
}

fn silent() -> Behaviour {
    Box::new(|_| None)
}

/// Always says the client's clock is `by` out.
fn claims(by: i128) -> Behaviour {
    Box::new(move |a| Some(answers(a.error + by, Duration::ms(1), Duration::ms(1))))
}

struct Peer {
    does: Behaviour,
    asked: usize,
    /// The NTS server it is, if it is one, and whether its keys can be agreed on at this time.
    host: Option<usize>,
    reachable: Box<dyn Fn(Duration) -> bool>,
    /// When key establishment is next tried, and how long to wait after that.
    join_at: Option<Time>,
    wait: Duration,
}

struct World {
    client: Stack,
    card: CardId,
    ntp: Ntp,
    rng: Rng,
    now: Time,
    peers: Vec<Peer>,
    /// The clock, as the kernel keeps it: how far it is from the truth at `base`, how fast
    /// it drifts (parts per million), and the slew.
    error: i128,
    base: Time,
    drift_ppm: i128,
    rate: i128,
    slew_end: Time,
    frames: Vec<(Time, Vec<u8>)>,
    made: Vec<(Time, Adjustment)>,
    /// The worst error since `watch`, and when.
    watch: Time,
    worst: (i128, Time),
    /// Certificates are good only if the clock is within this of the truth.
    certificates: i128,
}

const ME: Mac = Mac([2, 0, 0, 0, 0, 1]);

impl World {
    fn new(seed: u64) -> World {
        let mut s = [0; 32];
        s[..8].copy_from_slice(&seed.to_le_bytes());
        let mut client = Stack::new(s);
        let card = client.add_card(ME, 1500);
        client
            .set_link_static(card, Some(Ipv4Config { addr: ip(1), prefix_len: 24, router: None }));
        s[31] = 1;
        World {
            client,
            card,
            ntp: Ntp::default(),
            rng: Rng::new(s),
            now: T0,
            peers: Vec::new(),
            error: 0,
            base: T0,
            drift_ppm: 0,
            rate: 0,
            slew_end: T0,
            frames: Vec::new(),
            made: Vec::new(),
            watch: T0,
            worst: (0, T0),
            certificates: 30 * i128::from(DAY) * SEC,
        }
    }

    fn proved(mut self, does: Behaviour) -> World {
        let host = Some(self.peers.len());
        self.add(does, host);
        self
    }

    fn plain(mut self, does: Behaviour) -> World {
        self.add(does, None);
        self
    }

    fn add(&mut self, does: Behaviour, host: Option<usize>) {
        self.peers.push(Peer {
            does,
            asked: 0,
            host,
            reachable: Box::new(|_| true),
            join_at: host.map(|_| T0 + Duration::ms(300)),
            wait: RETRY,
        });
    }

    fn start(&mut self) {
        let plain: Vec<IpAddr> = (0..self.peers.len())
            .filter(|i| self.peers[*i].host.is_none())
            .map(|i| IpAddr::V4(ip(10 + i as u8)))
            .collect();
        self.ntp.set_servers(&mut self.client, &plain, self.now);
    }

    fn error_at(&self, t: Time) -> i128 {
        let gone = i128::from((t - self.base).0);
        let slewing = i128::from((t.min(self.slew_end) - self.base).0);
        self.error + gone * self.drift_ppm / 1_000_000 + self.rate * slewing / 1_000_000
    }

    fn wall(&self) -> i128 {
        TRUE0 + i128::from((self.now - T0).0) + self.error_at(self.now)
    }

    fn adjust(&mut self, a: Adjustment) {
        self.error = self.error_at(self.now);
        self.base = self.now;
        if a.step {
            self.error += i128::from(a.offset_ns);
            (self.rate, self.slew_end) = (0, self.now);
        } else {
            self.rate = i128::from(a.offset_ns.signum()) * 500;
            self.slew_end = self.now + Duration(a.offset_ns.unsigned_abs() * 2000);
        }
        self.made.push((self.now, a));
        // (As `Nts::retry` after a step.)
        if a.step {
            for p in &mut self.peers {
                if p.join_at.is_some() {
                    (p.join_at, p.wait) = (Some(self.now), RETRY);
                }
            }
        }
    }

    fn note(&mut self) {
        let e = self.error_at(self.now);
        if self.now >= self.watch && e.abs() > self.worst.0.abs() {
            self.worst = (e, self.now);
        }
    }

    /// Takes what the client sends, and has it answered.
    fn transmit(&mut self) -> bool {
        let mut any = false;
        while let Some((_, f)) = self.client.transmit() {
            any = true;
            match (f[12], f[13]) {
                (8, 6) if f[21] == 1 => {
                    // ARP: whoever is asked for answers.
                    let mut r = f.clone();
                    let who = [2, 0, 0, 0, 0, f[41]];
                    if f[41] == 1 {
                        continue;
                    }
                    r[..6].copy_from_slice(&ME.0);
                    r[6..12].copy_from_slice(&who);
                    r[21] = 2;
                    r[22..28].copy_from_slice(&who);
                    r[28..32].copy_from_slice(&f[38..42]);
                    r[32..38].copy_from_slice(&f[22..28]);
                    r[38..42].copy_from_slice(&f[28..32]);
                    self.frames.push((self.now, r));
                }
                (8, 0) if f[23] == 17 => self.question(&f),
                _ => {}
            }
        }
        any
    }

    fn question(&mut self, f: &[u8]) {
        let i = usize::from(f[33]) - 10;
        let error = self.error_at(self.now);
        let p = &mut self.peers[i];
        p.asked += 1;
        let ask = Ask { at: self.now - T0, n: p.asked, error, rng: &mut self.rng };
        let Some(d) = (p.does)(ask) else { return };
        let len = usize::from(u16::from_be_bytes([f[38], f[39]]));
        let q = &f[42..34 + len];
        let mut r = q[..48].to_vec();
        (r[0], r[1]) = (0x24, 2);
        r[24..32].copy_from_slice(&q[40..48]);
        let t = wire::from_unix_ns(TRUE0 + i128::from((self.now + d.there - T0).0) + d.offset);
        r[32..40].copy_from_slice(&t.to_be_bytes());
        r[40..48].copy_from_slice(&t.to_be_bytes());
        if let Some(code) = d.kiss {
            r[1] = 0;
            r[12..16].copy_from_slice(code);
        }
        let mut send = |r: &[u8], at: Time| {
            let mut a = Vec::new();
            a.extend_from_slice(&f[6..12]);
            a.extend_from_slice(&f[..6]);
            a.extend_from_slice(&[8, 0, 0x45, 0]);
            a.extend_from_slice(&(28 + r.len() as u16).to_be_bytes());
            a.extend_from_slice(&[0, 0, 0x40, 0, 64, 17, 0, 0]);
            a.extend_from_slice(&f[30..34]);
            a.extend_from_slice(&f[26..30]);
            let mut sum: u32 =
                a[14..34].chunks(2).map(|c| u32::from(c[0]) << 8 | u32::from(c[1])).sum();
            sum = (sum & 0xffff) + (sum >> 16);
            sum = (sum & 0xffff) + (sum >> 16);
            a[24..26].copy_from_slice(&(!sum as u16).to_be_bytes());
            a.extend_from_slice(&f[36..38]);
            a.extend_from_slice(&f[34..36]);
            a.extend_from_slice(&(8 + r.len() as u16).to_be_bytes());
            a.extend_from_slice(&[0, 0]);
            a.extend_from_slice(r);
            self.frames.push((at, a));
        };
        if q.len() > 48 {
            if let Some(after) = d.nak {
                send(&proved_answer(q, &r, Proved::Forgotten), self.now + after);
            }
            r = nts::answer(q, &vec![vec![3; 100]; 8], |a| a[..48].copy_from_slice(&r[..48]));
        }
        if !d.silent {
            send(&r, self.now + d.there + d.back);
        }
    }

    /// Key establishment, as `Nts` times it.
    fn nts(&mut self) {
        while let Some(h) = self.ntp.take_lost() {
            let p = &mut self.peers[h];
            p.join_at = Some(self.now + p.wait);
            p.wait = p.wait.doubled(Duration::secs(4 * 3600));
        }
        while let Some(h) = self.ntp.take_working() {
            self.peers[h].wait = RETRY;
        }
        let good = self.error_at(self.now).abs() < self.certificates;
        for i in 0..self.peers.len() {
            let p = &mut self.peers[i];
            let (Some(host), Some(at)) = (p.host, p.join_at) else { continue };
            if at > self.now {
                continue;
            }
            if good && (p.reachable)(self.now - T0) {
                p.join_at = None;
                let (addr, port) = (IpAddr::V4(ip(10 + i as u8)), 123);
                let agreed = Agreed { host, addr, port, keys: nts::association(8) };
                self.ntp.add_proved(&mut self.client, agreed, self.now);
            } else {
                p.join_at = Some(self.now + p.wait);
                p.wait = p.wait.doubled(Duration::secs(4 * 3600));
            }
        }
        // First tries end in twenty seconds at most; here, at once.
        let trying =
            self.peers.iter().any(|p| p.join_at.is_some()) && self.now < T0 + Duration::ms(400);
        self.ntp.expect_proof(trying, self.now);
    }

    /// Runs for `secs` more.
    fn run(&mut self, secs: u64) {
        let until = self.now + Duration::secs(secs);
        loop {
            self.note();
            let now = self.now;
            let due: Vec<_> = self.frames.extract_if(.., |f| f.0 <= now).collect();
            for (_, f) in due {
                self.client.receive(self.card, &f, now);
            }
            let mut next;
            loop {
                self.nts();
                next = self.client.poll(now);
                let wall = self.wall();
                next = earliest(next, self.ntp.poll(&mut self.client, wall, now));
                let mut busy = false;
                while let Some(e) = self.client.event() {
                    busy = true;
                    self.ntp.handle(&mut self.client, &e, wall, now);
                }
                busy |= self.transmit();
                if let Some(a) = self.ntp.take_adjustment() {
                    self.adjust(a);
                    busy = true;
                }
                if !busy {
                    break;
                }
            }
            next = self.frames.iter().map(|f| Some(f.0)).fold(next, earliest);
            next = self.peers.iter().map(|p| p.join_at).fold(next, earliest);
            if now < T0 + Duration::ms(400) {
                next = earliest(next, Some(T0 + Duration::ms(400)));
            }
            // (The end of a slew is where the error may be greatest.)
            next = earliest(next, Some(self.slew_end).filter(|t| *t > now));
            match next {
                Some(t) if t <= until => self.now = t.max(now + Duration(1)),
                _ => {
                    self.now = until;
                    self.note();
                    return;
                }
            }
        }
    }

    fn now_ms(&self) -> i128 {
        self.error_at(self.now) / MS
    }

    fn says(&self) -> String {
        let steps = self.made.iter().filter(|m| m.1.step).count();
        alloc::format!(
            "{} ms out at the end, at worst {} ms (after {} s); {} slews, {steps} steps",
            self.now_ms(),
            self.worst.0 / MS,
            (self.worst.1 - T0).as_ms() / 1000,
            self.made.len() - steps
        )
    }

    /// From here on is the worst counted.
    fn count_from_here(&mut self) {
        (self.watch, self.worst) = (self.now, (0, self.now));
    }
}

/// Runs `make`'s world for `days` with many seeds; prints the median and the worst.
fn survey(name: &str, seeds: u64, settle: u64, days: u64, make: impl Fn(&mut Rng) -> World) {
    let (mut worst, mut ends) = (Vec::new(), Vec::new());
    let mut says = String::new();
    for seed in 0..seeds {
        let mut s = [7; 32];
        s[..8].copy_from_slice(&seed.to_le_bytes());
        let mut w = make(&mut Rng::new(s));
        w.start();
        w.run(settle);
        w.count_from_here();
        w.run(days * DAY);
        let e = (w.worst.0 / MS).abs();
        if worst.iter().all(|x| *x < e) {
            says = alloc::format!("seed {seed}: {}", w.says());
        }
        worst.push(e);
        ends.push(w.now_ms().abs());
    }
    worst.sort_unstable();
    ends.sort_unstable();
    let at = |v: &[i128], p: usize| v[(v.len() - 1) * p / 100];
    std::println!(
        "{name}: worst error median {} ms, 90% {} ms, max {} ms; at the end median {}, max {} ms\n    {says}",
        at(&worst, 50),
        at(&worst, 90),
        at(&worst, 100),
        at(&ends, 50),
        at(&ends, 100)
    );
}

fn some(rng: &mut Rng, low: i128, high: i128) -> i128 {
    within(rng, low, high)
}

#[test]
#[ignore = "a survey"]
fn survey_honest() {
    let h = |r: &mut Rng, lost| {
        let (o, rtt) = (some(r, -20, 20) * MS, some(r, 10, 60));
        honest(o, rtt, 10, lost)
    };
    let signed = |r: &mut Rng, ppm: i128| if r.below(2) == 0 { ppm } else { -ppm };
    for ppm in [0, 10, 20, 50, 100] {
        std::println!("---- {ppm} parts per million");
        survey("two NTS, four plain", 40, 3600, 28, |r| {
            let mut w = World::new(r.u64()).proved(h(r, 10)).proved(h(r, 10));
            for _ in 0..4 {
                w = w.plain(h(r, 10));
            }
            w.drift_ppm = signed(r, ppm);
            w
        });
        survey("two NTS alone", 40, 3600, 28, |r| {
            let mut w = World::new(r.u64()).proved(h(r, 10)).proved(h(r, 10));
            w.drift_ppm = signed(r, ppm);
            w
        });
        survey("one NTS (the other silent), four plain", 40, 3600, 28, |r| {
            let mut w = World::new(r.u64()).proved(h(r, 10)).proved(silent());
            for _ in 0..4 {
                w = w.plain(h(r, 10));
            }
            w.drift_ppm = signed(r, ppm);
            w
        });
        survey("one NTS, one plain", 40, 3600, 28, |r| {
            let mut w = World::new(r.u64()).proved(h(r, 10)).proved(silent()).plain(h(r, 10));
            w.drift_ppm = signed(r, ppm);
            w
        });
        survey("one NTS alone", 40, 3600, 28, |r| {
            let mut w = World::new(r.u64()).proved(h(r, 10)).proved(silent());
            w.drift_ppm = signed(r, ppm);
            w
        });
        survey("four plain", 40, 3600, 28, |r| {
            let mut w = World::new(r.u64());
            for _ in 0..4 {
                w = w.plain(h(r, 10));
            }
            w.drift_ppm = signed(r, ppm);
            w
        });
        survey("one plain", 40, 3600, 28, |r| {
            let mut w = World::new(r.u64()).plain(h(r, 10));
            w.drift_ppm = signed(r, ppm);
            w
        });
    }
}

/// What a dishonest server may try, changed for another at random. `sign` is which way it wants
/// the clock to go.
#[derive(Clone, Copy, Debug)]
enum Trick {
    /// Says the clock is this far out, whatever it is.
    Claim(i128),
    /// Says a time this far from the truth.
    Absolute(i128),
    Silent,
    Rate,
    Honest,
}

fn trick(rng: &mut Rng, sign: i128) -> Trick {
    match rng.below(10) {
        0..=2 => Trick::Claim(sign * 127 * MS),
        3 => Trick::Claim(sign * within(rng, 1, 127) * MS),
        4 => Trick::Claim(sign * within(rng, 128, 10_000) * MS),
        5 | 6 => Trick::Absolute(sign * within(rng, 0, 130) * MS),
        7 => Trick::Silent,
        8 => Trick::Rate,
        _ => Trick::Honest,
    }
}

/// A dishonest server: a trick for a while, then another. It answers after up to two seconds.
fn dishonest(sign: i128) -> Behaviour {
    let (mut now, mut left) = (Trick::Honest, 0);
    Box::new(move |a| {
        if left == 0 {
            now = trick(a.rng, sign);
            left = 1 + if a.rng.below(3) == 0 { a.rng.below(200) } else { a.rng.below(6) };
        }
        left -= 1;
        let late = if a.rng.below(4) == 0 { within(a.rng, 0, 1990) } else { 2 };
        // (Evenly there and back, so that the offset is what it means to say.)
        let half = Duration((late * MS / 2) as u64);
        let mut d = answers(0, half, half);
        match now {
            Trick::Claim(by) => d.offset = a.error + by,
            Trick::Absolute(o) => d.offset = o,
            Trick::Silent => return None,
            Trick::Rate => d.kiss = Some(b"RATE"),
            Trick::Honest => {}
        }
        Some(d)
    })
}

/// An honest server's packets, in the hands of someone who can hold them back or lose them, for a
/// while in one way and then in another.
fn held(offset: i128, sign: i128) -> Behaviour {
    let (mut way, mut left) = (0, 0);
    Box::new(move |a| {
        if left == 0 {
            way = a.rng.below(6);
            left = 1 + if a.rng.below(3) == 0 { a.rng.below(100) } else { a.rng.below(6) };
        }
        left -= 1;
        let (long, short) = (Duration::ms(1980), Duration::ms(1));
        let (later, sooner) = if sign > 0 { (long, short) } else { (short, long) };
        let mut d = match way {
            0 => return None,
            1 | 2 => answers(offset, later, sooner), // as good as a lie of nearly a second
            3 => answers(offset, sooner, later),
            _ => answers(offset, Duration::ms(5), Duration::ms(5)),
        };
        if a.rng.below(4) == 0 {
            d.nak = Some(Duration::ms(1));
        }
        Some(d)
    })
}

fn near_truth(r: &mut Rng) -> Behaviour {
    let (o, rtt) = (some(r, -20, 20) * MS, some(r, 10, 60));
    honest(o, rtt, 10, 10)
}

fn a_sign(r: &mut Rng) -> i128 {
    if r.below(2) == 0 { 1 } else { -1 }
}

#[test]
#[ignore = "a survey"]
fn survey_dishonest_operator() {
    for (other, plain) in [
        (true, 0),
        (true, 1),
        (true, 4),
        (false, 0),
        (false, 1),
        (false, 2),
        (false, 3),
        (false, 4),
    ] {
        for ppm in [0, 50] {
            let name = alloc::format!(
                "a dishonest operator, the other {}, {plain} honest plain, {ppm} ppm",
                if other { "honest" } else { "silent" }
            );
            survey(&name, 100, 60, 14, |r| {
                let sign = a_sign(r);
                let mut w = World::new(r.u64()).proved(dishonest(sign));
                w = w.proved(if other { near_truth(r) } else { silent() });
                for _ in 0..plain {
                    w = w.plain(near_truth(r));
                }
                w.drift_ppm = a_sign(r) * ppm;
                w
            });
        }
    }
}

#[test]
#[ignore = "a survey"]
fn survey_local_network() {
    for plain in [0, 1, 3, 8] {
        for ppm in [0, 50] {
            let name = alloc::format!("the local network, {plain} forged plain servers, {ppm} ppm");
            survey(&name, 100, 60, 14, |r| {
                let sign = a_sign(r);
                let mut w = World::new(r.u64()).proved(held(0, sign)).proved(held(20 * MS, sign));
                for _ in 0..plain {
                    w = w.plain(dishonest(sign));
                }
                // The first answers are let through.
                for i in 0..2 {
                    let mut later = held(0, sign);
                    w.peers[i].does = Box::new(move |a| {
                        if a.at < Duration::secs(20) {
                            return Some(answers(0, Duration::ms(5), Duration::ms(5)));
                        }
                        later(a)
                    });
                }
                w.drift_ppm = a_sign(r) * ppm;
                w
            });
        }
    }
    survey("a listener: forged plain servers and naks, honest NTS", 100, 60, 14, |r| {
        let sign = a_sign(r);
        let mut w = World::new(r.u64());
        for _ in 0..2 {
            let mut real = near_truth(r);
            w = w.proved(Box::new(move |a| {
                real(a).map(|d| Does { nak: Some(Duration::ms(1)), ..d })
            }));
        }
        for _ in 0..8 {
            w = w.plain(dishonest(sign));
        }
        w
    });
}

#[test]
#[ignore = "a survey"]
fn survey_wrong_clock_put_right() {
    for (other, plain) in [(true, 0), (true, 1), (true, 2), (true, 4), (false, 2), (false, 4)] {
        let (mut took, mut never) = (Vec::new(), 0);
        for seed in 0..200u64 {
            let mut s = [9; 32];
            s[..8].copy_from_slice(&seed.to_le_bytes());
            let r = &mut Rng::new(s);
            let mut w = World::new(r.u64()).proved(dishonest(a_sign(r)));
            w = w.proved(if other { near_truth(r) } else { silent() });
            for _ in 0..plain {
                w = w.plain(near_truth(r));
            }
            w.error = HOUR * a_sign(r);
            w.start();
            while w.error_at(w.now).abs() > SEC && w.now < T0 + Duration::secs(14 * DAY) {
                w.run(5);
            }
            if w.error_at(w.now).abs() > SEC {
                never += 1;
            }
            took.push((w.now - T0).as_ms() / 1000);
        }
        took.sort_unstable();
        std::println!(
            "an hour out, a dishonest operator, the other {}, {plain} honest plain: median {} s, 90% {} s, worst {} s; never in 14 days: {never} of 200",
            if other { "honest" } else { "silent" },
            took[100],
            took[180],
            took[199]
        );
    }
}

/// `does`, but nothing gets through while `cut` says so.
fn cut_off(mut does: Behaviour, cut: impl Fn(Duration) -> bool + 'static) -> Behaviour {
    Box::new(move |a| if cut(a.at) { None } else { does(a) })
}

#[test]
#[ignore = "a survey"]
fn survey_outages() {
    for (nts, plain) in [(2, 4), (2, 0), (1, 4), (1, 1), (1, 0), (0, 4), (0, 1)] {
        let name = alloc::format!("offline 6 h of every 24, 20 ppm: {nts} NTS, {plain} plain");
        survey(&name, 40, 3600, 14, |r| {
            let off = |t: Duration| t.0 / 3_600_000_000_000 % 24 >= 18;
            let mut w = World::new(r.u64());
            for _ in 0..nts {
                w = w.proved(cut_off(near_truth(r), off));
                w.peers.last_mut().unwrap().reachable = Box::new(move |t| !off(t));
            }
            for _ in 0..plain {
                w = w.plain(cut_off(near_truth(r), off));
            }
            w.drift_ppm = 20 * a_sign(r);
            w
        });
    }
}

// ---- What the surveys found, each on its own

#[test]
fn a_dishonest_operator_cant_outvote_the_one_plain_server_that_contradicts_it() {
    // The other NTS server can't be reached; DHCP named one plain server, which is honest and
    // always answers. (With none, section 7 says there is nobody to contradict the operator.)
    let mut w = World::new(1).proved(claims(-127 * MS)).proved(silent()).plain(honest(0, 20, 0, 0));
    w.start();
    w.run(10 * DAY);
    assert!(w.now_ms().abs() < 1000, "{}", w.says());
}

#[test]
fn one_honest_server_keeps_an_ordinary_clock_right() {
    // 50 parts per million is an ordinary crystal: 51 ms between questions, so an answer that
    // comes a moment "too early" to be acted on, twice, is all it takes to pass 128 ms.
    for (name, nts) in [("plain", false), ("NTS", true)] {
        let mut w = World::new(1);
        let does = honest(0, 30, 10, 10);
        w = if nts { w.proved(does).proved(silent()) } else { w.plain(does) };
        w.drift_ppm = 50;
        w.start();
        w.run(28 * DAY);
        assert!(w.worst.0.abs() < SEC, "one {name} server: {}", w.says());
    }
}

#[test]
fn one_honest_server_puts_the_clock_right_after_a_night_offline() {
    let off = |t: Duration| (10..18).contains(&(t.0 / 3_600_000_000_000));
    let mut w = World::new(1).plain(cut_off(honest(0, 30, 10, 0), off));
    w.drift_ppm = 10;
    w.start();
    w.run(28 * DAY);
    assert!(w.now_ms().abs() < 128, "{}", w.says());
}

#[test]
fn ordinary_servers_keep_a_poor_clock_right() {
    // 100 parts per million: old answers, from which the clock has since drifted, go on being
    // chosen for their short round trip, and the servers seem to disagree for hours.
    let mut worst = 0;
    for seed in 0..10 {
        let mut w = World::new(seed).proved(honest(-15 * MS, 20, 10, 10));
        w = w.proved(honest(15 * MS, 50, 10, 10));
        w.drift_ppm = 100;
        w.start();
        w.run(28 * DAY);
        worst = worst.max(w.worst.0.abs() / MS);
    }
    assert!(worst < 1000, "at worst {worst} ms out");
}

#[test]
fn an_answer_that_came_during_a_slew_isnt_slewed_again() {
    // Three plain servers have the clock slewed by 90 ms; a slow key establishment then brings
    // one NTS server, whose first answers come while the slew is only beginning. All are exact.
    let mut w = World::new(1).proved(honest(0, 10, 10, 0));
    for _ in 0..3 {
        w = w.plain(honest(0, 10, 10, 0));
    }
    w.peers[0].join_at = Some(T0 + Duration::secs(10));
    w.error = 90 * MS;
    w.start();
    w.run(600); // the slew takes 180 s
    assert!(w.now_ms().abs() < 10, "the first slew: {}", w.says());
    w.count_from_here();
    w.run(DAY);
    assert!(w.worst.0.abs() < 20 * MS, "a right clock was moved: {}: {:?}", w.says(), &w.made[..3]);
}

#[test]
#[ignore = "a survey"]
fn survey_dhcp_changes() {
    // Forged DHCP answers change the plain servers (all forged) again and again; two honest NTS
    // servers. How far is the clock led, and how long is a wrong one kept wrong?
    let (mut worst, mut took) = (0, Vec::new());
    for seed in 0..150u64 {
        let mut s = [3; 32];
        s[..8].copy_from_slice(&seed.to_le_bytes());
        let r = &mut Rng::new(s);
        let sign = a_sign(r);
        let mut w = World::new(r.u64()).proved(near_truth(r)).proved(near_truth(r));
        for _ in 0..12 {
            w = w.plain(dishonest(sign));
        }
        w.error = HOUR * a_sign(r);
        w.start();
        let quick = 1 + r.below(12);
        let mut right = None;
        while w.now < T0 + Duration::secs(3 * DAY) {
            let some: Vec<IpAddr> =
                (2..14u8).filter(|_| r.below(2) == 0).map(|i| IpAddr::V4(ip(10 + i))).collect();
            let now = w.now;
            w.ntp.set_servers(&mut w.client, &some, now);
            w.run(if w.now < T0 + Duration::secs(120) || r.below(3) > 0 {
                quick
            } else {
                1 + r.below(3000)
            });
            if right.is_none() && w.error_at(w.now).abs() < SEC {
                right = Some((w.now - T0).as_ms() / 1000);
                w.count_from_here();
            }
        }
        took.push(right.unwrap_or(u64::MAX));
        worst = worst.max(w.worst.0.abs() / MS);
    }
    took.sort_unstable();
    std::println!(
        "DHCP changes: right after median {} s, worst {} s; then at worst {worst} ms out",
        took[75],
        took[149]
    );
}

/// The one operator that answers (the other is unreachable, no plain server answers), which the
/// note says can move the clock "about ten seconds a day". It answers once, then says it has
/// forgotten our keys: agreed on afresh a minute later, it is asked at once.
fn forgetful(by: i128) -> Behaviour {
    Box::new(move |a| {
        let mut d = answers(a.error + by, Duration::ms(1), Duration::ms(1));
        if a.n % 2 == 0 {
            (d.nak, d.silent) = (Some(Duration::ms(1)), true);
        }
        Some(d)
    })
}

#[test]
fn a_lone_operator_that_forgets_our_keys_moves_the_clock_no_faster() {
    let per_day = |does| {
        let mut w = World::new(1).proved(does).proved(silent());
        w.start();
        w.run(10 * DAY);
        (w.now_ms() / 10, w.peers[0].asked)
    };
    let (plainly, forgetting) = (per_day(claims(127 * MS)), per_day(forgetful(127 * MS)));
    assert!(
        forgetting.0 < plainly.0 * 5 / 4,
        "{} ms a day, not {} ms ({} questions in 10 days, not {})",
        forgetting.0,
        plainly.0,
        forgetting.1,
        plainly.1
    );
}

#[test]
#[ignore = "a survey"]
fn survey_round_3() {
    for lost in [0, 10, 50, 200] {
        for plain in [1, 2, 4] {
            let name = alloc::format!(
                "an operator that always claims, the other silent, {plain} honest plain losing {lost}/1000"
            );
            survey(&name, 40, 60, 14, |r| {
                let sign = a_sign(r);
                let mut w = World::new(r.u64()).proved(claims(sign * 127 * MS)).proved(silent());
                for _ in 0..plain {
                    w = w.plain(honest(0, 30, 10, lost));
                }
                w
            });
        }
    }
    for ppm in [20, 50, 100] {
        for (nts, plain) in [(0, 1), (1, 0), (0, 2), (1, 1), (0, 4), (2, 0), (1, 4)] {
            let name = alloc::format!("offline 6 h in 24, {ppm} ppm: {nts} NTS, {plain} plain");
            survey(&name, 20, 3600, 28, |r| {
                let off = |t: Duration| t.0 / 3_600_000_000_000 % 24 >= 18;
                let mut w = World::new(r.u64());
                for _ in 0..nts {
                    w = w.proved(cut_off(near_truth(r), off));
                    w.peers.last_mut().unwrap().reachable = Box::new(move |t| !off(t));
                }
                for _ in 0..plain {
                    w = w.plain(cut_off(near_truth(r), off));
                }
                w.drift_ppm = ppm * a_sign(r);
                w
            });
        }
    }
    // Far out and drifting, servers joining at any moment.
    for (nts, plain) in [(2, 0), (1, 1), (2, 4), (0, 3), (0, 4)] {
        let name = alloc::format!("an hour out, 100 ppm, NTS joins within 40 min: {nts}, {plain}");
        survey(&name, 100, 7200, 7, |r| {
            let mut w = World::new(r.u64());
            for _ in 0..nts {
                w = w.proved(near_truth(r));
                w.peers.last_mut().unwrap().join_at = Some(T0 + Duration::secs(r.below(2400)));
            }
            for _ in 0..plain {
                w = w.plain(near_truth(r));
            }
            w.error = HOUR * a_sign(r);
            w.drift_ppm = 100 * a_sign(r);
            w
        });
    }
}
