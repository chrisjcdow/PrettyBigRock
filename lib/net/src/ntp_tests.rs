// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The NTP client's tests: the client on one stack, and up to four servers on others, all on
//! one wire (every frame reaches every stack, as on Ethernet), each server with a clock offset
//! of its own, some of them liars.

use super::*;
use crate::stack::{CardId, Ipv4Config};
use crate::wire::ntp as wire;
use crate::wire::nts::tests as nts;
use crate::{Ipv4Addr, Mac};

const T0: Time = Time(1_000_000_000);
/// The true time at T0, in nanoseconds since 1970 (December 2026).
const TRUE0: i128 = 1_797_000_000_000_000_000;

struct Server {
    stack: Stack,
    card: CardId,
    socket: crate::stack::UdpId,
    /// How far its clock is from the truth.
    offset_ns: i128,
    /// Answer with a kiss of death instead.
    kiss: Option<&'static [u8; 4]>,
    /// Answer with the wrong origin.
    forge: bool,
    /// Don't answer.
    dead: bool,
    /// We hold keys for it, and it proves its answers.
    proof: Option<Proved>,
    /// What it does with its nth question, asked at a time when the client's
    /// clock is so far out: nothing, or an answer with this offset, this much later.
    script: Option<Script>,
    questions: usize,
}

type Script = Box<dyn FnMut(usize, Time, i128) -> Option<(i128, Duration)>>;

/// What a server that should prove its answers does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Proved {
    Honestly,
    /// Someone on the way changes the time in them.
    Changed,
    /// It has forgotten its keys, and says so.
    Forgotten,
    /// Honest, but someone listening says "I can't read your cookie" first.
    NakFirst,
}

struct Bus {
    client: Stack,
    card: CardId,
    servers: Vec<Server>,
    ntp: Ntp,
    now: Time,
    /// How far the client's clock is from the truth.
    client_error_ns: i128,
    asked: usize,
    /// Whether adjustments are made to the client's clock, as the service
    /// makes them; the adjustments made; and answers on their way.
    apply: bool,
    made: Vec<(Time, Adjustment)>,
    late: Vec<(Time, usize, IpAddr, u16, Vec<u8>)>,
}

fn ip(n: u8) -> Ipv4Addr {
    Ipv4Addr::new(10, 0, 0, n)
}

impl Bus {
    fn new(offsets: &[i128]) -> Bus {
        let mut client = Stack::new([1; 32]);
        let card = client.add_card(Mac([2, 0, 0, 0, 0, 1]), 1500);
        client
            .set_link_static(card, Some(Ipv4Config { addr: ip(1), prefix_len: 24, router: None }));
        let mut servers = Vec::new();
        for (i, o) in offsets.iter().enumerate() {
            let n = 10 + i as u8;
            let mut s = Stack::new([n; 32]);
            let c = s.add_card(Mac([2, 0, 0, 0, 0, n]), 1500);
            s.set_link_static(c, Some(Ipv4Config { addr: ip(n), prefix_len: 24, router: None }));
            let socket = s.udp_open(123).unwrap();
            servers.push(Server {
                stack: s,
                card: c,
                socket,
                offset_ns: *o,
                kiss: None,
                forge: false,
                dead: false,
                proof: None,
                script: None,
                questions: 0,
            });
        }
        let mut b = Bus {
            client,
            card,
            servers,
            ntp: Ntp::default(),
            now: T0,
            client_error_ns: 0,
            asked: 0,
            apply: false,
            made: Vec::new(),
            late: Vec::new(),
        };
        let addrs: Vec<IpAddr> = (0..offsets.len()).map(|i| IpAddr::V4(ip(10 + i as u8))).collect();
        b.ntp.set_servers(&mut b.client, &addrs, T0);
        b
    }

    fn truth(&self) -> i128 {
        TRUE0 + i128::from((self.now - T0).0)
    }

    fn client_wall(&self) -> i128 {
        self.truth() + self.client_error_ns
    }

    /// Runs until `until`, delivering every frame to every other stack instantly.
    fn run(&mut self, until: Time) {
        for _ in 0..10_000_000 {
            let mut frames: Vec<(usize, Vec<u8>)> = Vec::new();
            while let Some((_, f)) = self.client.transmit() {
                frames.push((usize::MAX, f));
            }
            for (i, s) in self.servers.iter_mut().enumerate() {
                while let Some((_, f)) = s.stack.transmit() {
                    frames.push((i, f));
                }
            }
            let quiet = frames.is_empty();
            for (from, f) in frames {
                if from != usize::MAX {
                    self.client.receive(self.card, &f, self.now);
                }
                for (i, s) in self.servers.iter_mut().enumerate() {
                    if i != from {
                        s.stack.receive(s.card, &f, self.now);
                    }
                }
            }
            let wall = self.client_wall();
            while let Some(e) = self.client.event() {
                self.ntp.handle(&mut self.client, &e, wall, self.now);
            }
            if self.apply
                && let Some(a) = self.ntp.take_adjustment()
            {
                self.client_error_ns += i128::from(a.offset_ns);
                self.made.push((self.now, a));
            }
            let truth = self.truth();
            let error = self.client_error_ns;
            for (n, s) in self.servers.iter_mut().enumerate() {
                while let Some(e) = s.stack.event() {
                    if let Event::UdpReadable(sock) = e {
                        while let Some(d) = s.stack.udp_receive(sock) {
                            self.asked += 1;
                            if s.dead {
                                continue;
                            }
                            s.questions += 1;
                            let mut delay = Duration::ZERO;
                            if let Some(script) = &mut s.script {
                                match script(s.questions, self.now, error) {
                                    None => continue,
                                    Some((o, d)) => (s.offset_ns, delay) = (o, d),
                                }
                            }
                            let mut r = d.data.clone();
                            r[0] = 0x24;
                            r[1] = 2;
                            let cookie: [u8; 8] = d.data[40..48].try_into().unwrap();
                            r[24..32].copy_from_slice(&cookie);
                            if s.forge {
                                r[24] ^= 1;
                            }
                            let t = wire::from_unix_ns(truth + s.offset_ns);
                            r[32..40].copy_from_slice(&t.to_be_bytes());
                            r[40..48].copy_from_slice(&t.to_be_bytes());
                            if let Some(code) = s.kiss {
                                r[1] = 0;
                                r[12..16].copy_from_slice(code);
                            }
                            if let Some(proof) = s.proof
                                && d.data.len() > 48
                            {
                                if proof == Proved::NakFirst {
                                    let nak = proved_answer(&d.data, &r, Proved::Forgotten);
                                    s.stack
                                        .udp_send(s.socket, d.from, d.port, &nak, None, self.now)
                                        .unwrap();
                                }
                                r = proved_answer(&d.data, &r, proof);
                            }
                            if delay != Duration::ZERO {
                                self.late.push((self.now + delay, n, d.from, d.port, r));
                                continue;
                            }
                            s.stack.udp_send(s.socket, d.from, d.port, &r, None, self.now).unwrap();
                        }
                    }
                }
            }
            let now = self.now;
            let mut sent_late = false;
            for (_, n, to, port, r) in self.late.extract_if(.., |l| l.0 <= now) {
                let s = &mut self.servers[n];
                s.stack.udp_send(s.socket, to, port, &r, None, now).unwrap();
                sent_late = true;
            }
            if sent_late {
                continue;
            }
            if quiet {
                let wall = self.client_wall();
                let next =
                    [self.ntp.poll(&mut self.client, wall, self.now), self.client.poll(self.now)]
                        .into_iter()
                        .flatten()
                        .chain(self.servers.iter_mut().filter_map(|s| s.stack.poll(self.now)))
                        .chain(self.late.iter().map(|l| l.0))
                        .min();
                // What polling just sent is delivered before any time passes.
                let sent =
                    self.client.has_frames() || self.servers.iter().any(|s| s.stack.has_frames());
                if sent {
                    continue;
                }
                match next {
                    Some(t) if t <= until => self.now = t.max(self.now + Duration(1)),
                    _ => {
                        self.now = until;
                        return;
                    }
                }
            }
        }
        panic!("never quiet");
    }

    /// Gives the client keys for server `host`.
    fn join(&mut self, host: usize) {
        let (addr, port) = (IpAddr::V4(ip(10 + host as u8)), 123);
        let agreed = Agreed { host, addr, port, keys: nts::association(8) };
        self.ntp.add_proved(&mut self.client, agreed, self.now);
    }

    fn adjustment_within(&mut self, secs: u64) -> Option<Adjustment> {
        let until = self.now + Duration::secs(secs);
        self.run(until);
        self.ntp.take_adjustment()
    }
}

/// The header `r` as the answer to the NTS question `q`.
fn proved_answer(q: &[u8], r: &[u8], proof: Proved) -> Vec<u8> {
    if proof == Proved::Forgotten {
        let mut nak = r[..48].to_vec();
        nak[1] = 0;
        nak[12..16].copy_from_slice(b"NTSN");
        nak.extend_from_slice(&q[48..48 + 36]); // our number, given back
        return nak;
    }
    let mut a = nts::answer(q, &[alloc::vec![3; 100]], |a| a[..48].copy_from_slice(&r[..48]));
    if proof == Proved::Changed {
        a[40] ^= 1;
    }
    a
}

/// `offsets`' servers, the first `proved` of them giving proof.
fn with_proof(offsets: &[i128], proved: usize) -> Bus {
    let mut b = Bus::new(offsets);
    let plain: Vec<IpAddr> =
        (proved..offsets.len()).map(|i| IpAddr::V4(ip(10 + i as u8))).collect();
    b.ntp.set_servers(&mut b.client, &plain, T0);
    for host in 0..proved {
        b.servers[host].proof = Some(Proved::Honestly);
        b.join(host);
    }
    b
}

fn near(a: i64, b: i64) -> bool {
    (a - b).abs() < 2_000_000
}

#[test]
fn one_server_a_little_ahead_is_slewed_to() {
    let mut b = Bus::new(&[50_000_000]);
    let a = b.adjustment_within(20).expect("an adjustment after the first burst");
    assert!(!a.step && near(a.offset_ns, 50_000_000), "{a:?}");
    // Four questions in the burst.
    assert_eq!(b.asked, 4);
}

#[test]
fn one_server_far_off_cant_step_the_clock() {
    let mut b = Bus::new(&[5_000_000_000]);
    assert_eq!(b.adjustment_within(300), None, "others may still join");
    // Nor can it later, but the only server there is may slew it, a little each round.
    let a = b.adjustment_within(3000).unwrap();
    assert!(!a.step && a.offset_ns < SLEW_LIMIT_NS, "{a:?}");
}

#[test]
fn three_agreeing_servers_step_it() {
    let mut b = Bus::new(&[5_000_000_000, 5_020_000_000, 5_050_000_000]);
    let a = b.adjustment_within(20).unwrap();
    assert!(a.step && near(a.offset_ns, 5_020_000_000), "{a:?}");
}

#[test]
fn liars_are_outvoted() {
    // Two agree, one lies by an hour: no quorum, no step.
    let mut b = Bus::new(&[5_000_000_000, 5_010_000_000, 3_600_000_000_000]);
    assert_eq!(b.adjustment_within(20), None);
    // Three agree, one lies: the three win.
    let mut b = Bus::new(&[5_000_000_000, 5_010_000_000, 5_020_000_000, -3_600_000_000_000]);
    let a = b.adjustment_within(20).unwrap();
    assert!(a.step && near(a.offset_ns, 5_010_000_000), "{a:?}");
}

#[test]
fn a_clock_years_wrong_is_put_right() {
    let mut b = Bus::new(&[0, 0, 0]);
    b.client_error_ns = -10 * 365 * 86_400_000_000_000;
    let a = b.adjustment_within(20).unwrap();
    assert!(a.step && near(a.offset_ns, 10 * 365 * 86_400_000_000_000), "{a:?}");
}

#[test]
fn slews_wait_an_interval_and_forged_answers_count_for_nothing() {
    let mut b = Bus::new(&[30_000_000]);
    assert!(b.adjustment_within(20).is_some());
    // The clock isn't actually moved here, so later samples still say 30 ms; no second slew
    // until a polling interval has passed.
    assert_eq!(b.adjustment_within(900), None);
    assert!(b.adjustment_within(1200).is_some());
    let mut b = Bus::new(&[30_000_000]);
    b.servers[0].forge = true;
    assert_eq!(b.adjustment_within(100), None);
}

#[test]
fn a_kiss_of_death_is_obeyed() {
    let mut b = Bus::new(&[0]);
    b.servers[0].kiss = Some(b"DENY");
    b.run(T0 + Duration::secs(10));
    let asked = b.asked;
    assert_eq!(asked, 1, "refused after the first answer");
    b.run(T0 + Duration::secs(5000));
    assert_eq!(b.asked, asked, "and never asked again");
    assert_eq!(b.ntp.take_adjustment(), None);
}

const HOUR: i128 = 3_600_000_000_000;

#[test]
fn proved_servers_have_two_votes() {
    // Two that agree step the clock; so do one and a plain one.
    for proved in [2, 1] {
        let a = with_proof(&[5_000_000_000, 5_000_000_000], proved).adjustment_within(20).unwrap();
        assert!(a.step && near(a.offset_ns, 5_000_000_000), "{proved}: {a:?}");
    }
    // One alone doesn't, nor one with a plain one that disagrees; a small correction it makes.
    let a = with_proof(&[5_000_000_000], 1).adjustment_within(3000).unwrap();
    assert!(!a.step && a.offset_ns < SLEW_LIMIT_NS, "{a:?}");
    assert_eq!(with_proof(&[5_000_000_000, 0], 1).adjustment_within(3000), None);
    let a = with_proof(&[50_000_000], 1).adjustment_within(20).unwrap();
    assert!(!a.step && near(a.offset_ns, 50_000_000), "{a:?}");
}

#[test]
fn plain_liars_cant_outvote_proof() {
    // Four plain servers an hour out, against one that proves the clock is right, and which
    // could itself be the liar: nothing moves it.
    let mut b = with_proof(&[0, HOUR, HOUR, HOUR, HOUR], 1);
    assert_eq!(b.adjustment_within(20), None);
    // And they can't by blocking it afterwards: plain servers never step the clock again.
    b.servers[0].dead = true;
    let mut moved = 0;
    for _ in 0..20 {
        if let Some(a) = b.adjustment_within(3600) {
            assert!(!a.step, "{a:?}");
            moved += a.offset_ns;
        }
    }
    assert!(moved <= UNPROVED_NS, "half a second is all they get: {moved}");
    assert_eq!(b.ntp.take_lost(), Some(0), "its keys are given up in the end");
    assert_eq!(b.ntp.take_lost(), None, "once");
    // Back, and now three hours ahead: still not enough alone, but it is once two plain
    // ones say the same (which shows when their older answers, the last eight, are forgotten).
    b.servers[0].dead = false;
    b.servers[0].offset_ns = 3 * HOUR;
    b.join(0);
    assert_eq!(b.adjustment_within(20), None);
    b.servers[1].offset_ns = 3 * HOUR;
    b.servers[2].offset_ns = 3 * HOUR;
    let a = b.adjustment_within(4 * 3600).unwrap();
    assert!(a.step && near(a.offset_ns, 3 * HOUR as i64), "{a:?}");
}

#[test]
fn plain_servers_wait_while_proof_may_come() {
    let mut b = Bus::new(&[HOUR, HOUR, HOUR]);
    b.ntp.expect_proof(true, T0);
    assert_eq!(b.adjustment_within(60), None);
    let now = b.now;
    b.ntp.expect_proof(false, now);
    let a = b.ntp.take_adjustment().expect("at once, from what is already known");
    assert!(a.step && near(a.offset_ns, HOUR as i64), "{a:?}");
}

#[test]
fn answers_changed_on_the_way_count_for_nothing() {
    let mut b = with_proof(&[HOUR, HOUR], 2);
    for s in &mut b.servers {
        s.proof = Some(Proved::Changed);
    }
    assert_eq!(b.adjustment_within(3000), None);
    assert!(!b.ntp.is_proved());
}

#[test]
fn a_server_that_forgot_its_keys_needs_new_ones() {
    let mut b = with_proof(&[HOUR, HOUR], 2);
    b.servers[1].proof = Some(Proved::Forgotten);
    assert_eq!(b.adjustment_within(20), None);
    assert_eq!(b.ntp.take_lost(), Some(1));
    let asked = b.asked;
    b.run(b.now + Duration::secs(60));
    assert_eq!(b.asked, asked, "nothing is asked with keys it doesn't know");
    b.servers[1].proof = Some(Proved::Honestly);
    b.join(1);
    let a = b.adjustment_within(20).unwrap();
    assert!(a.step && near(a.offset_ns, HOUR as i64), "{a:?}");
}

#[test]
fn a_server_that_never_answers_doesnt_hold_up_the_others() {
    let mut b = Bus::new(&[50_000_000, 0]);
    b.servers[1].dead = true;
    assert!(b.adjustment_within(20).is_some());
}

#[path = "ntp_hostile_tests.rs"]
mod hostile;

#[path = "ntp_world_tests.rs"]
mod world;
