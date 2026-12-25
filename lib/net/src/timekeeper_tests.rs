// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The clock on simulated networks, for simulated days (from stage 8b's review, round 3): the real
//! stack, resolver and [`Timekeeper`], driven in the order of the network service's loop
//! (`services/net/src/main.rs`, `work`), with a DHCP server, a DNS server and time servers that are
//! functions. The proving servers never answer here: `ntp_world_tests.rs` has those.

use super::*;
use crate::stack::{CardId, Ipv4Config};
use crate::wire::dns::Name;
use crate::wire::ntp as wire;
use crate::{Ipv4Addr, Ipv6Addr, Mac};
use alloc::vec;
use std::boxed::Box;

const SEC: i128 = 1_000_000_000;
const T0: Time = Time(1_000_000_000);
/// The true time at T0, in nanoseconds since 1970 (December 2026).
const TRUE0: i128 = 1_797_000_000_000_000_000;

struct Nobody;
impl pbr_tls::client::Verifier for Nobody {
    fn verify(
        &self,
        _: &[&[u8]],
        _: pbr_x509::path::ServerName<'_>,
    ) -> Result<(), pbr_x509::path::Error> {
        Err(pbr_x509::path::Error::UnknownIssuer)
    }
}

/// One card's network: 10.0.N.0/24, its router, DHCP and DNS server 10.0.N.1.
#[derive(Clone)]
struct Net {
    n: u8,
    up: bool,
    ntp: Vec<Ipv4Addr>,
    /// Whether anything beyond the DHCP server answers.
    online: bool,
}

struct Service {
    stack: Stack,
    resolver: Resolver,
    time: Timekeeper,
    cards: Vec<CardId>,
    // ---- the world
    now: Time,
    error: i128,
    nets: Vec<Net>,
    pool4: Vec<Ipv4Addr>,
    pool6: Vec<Ipv6Addr>,
    frames: Vec<(Time, usize, Vec<u8>)>,
    asked: BTreeMap<Ipv4Addr, usize>,
    pool_lookups: usize,
    nts_lookups: Vec<Time>,
    made: Vec<(Time, Adjustment)>,
    works: usize,
    /// How long it went round and round with nothing to do.
    spun: u64,
    /// 10.x time servers don't answer.
    dead: bool,
}

fn sum(b: &[u8]) -> u16 {
    let mut s: u32 = b.chunks(2).map(|c| u32::from(c[0]) << 8 | u32::from(c[1])).sum();
    s = (s & 0xffff) + (s >> 16);
    s = (s & 0xffff) + (s >> 16);
    !(s as u16)
}

/// A UDP packet in IPv4 in Ethernet (no UDP checksum).
fn udp(from: [u8; 4], to: [u8; 4], sp: u16, dp: u16, mac: [u8; 6], body: &[u8]) -> Vec<u8> {
    let mut a = mac.to_vec();
    a.extend_from_slice(&[2, 0, 0, 0, 9, 9, 8, 0, 0x45, 0]);
    a.extend_from_slice(&(28 + body.len() as u16).to_be_bytes());
    a.extend_from_slice(&[0, 0, 0x40, 0, 64, 17, 0, 0]);
    a.extend_from_slice(&from);
    a.extend_from_slice(&to);
    let c = sum(&a[14..34]);
    a[24..26].copy_from_slice(&c.to_be_bytes());
    a.extend_from_slice(&sp.to_be_bytes());
    a.extend_from_slice(&dp.to_be_bytes());
    a.extend_from_slice(&(8 + body.len() as u16).to_be_bytes());
    a.extend_from_slice(&[0, 0]);
    a.extend_from_slice(body);
    a
}

fn pool4() -> Vec<Ipv4Addr> {
    (1..=4).map(|i| Ipv4Addr::new(100, 64, 0, i)).collect()
}
fn pool6() -> Vec<Ipv6Addr> {
    (1..=4).map(|i| Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, i)).collect()
}

impl Service {
    fn new(nets: Vec<Net>) -> Service {
        let mut stack = Stack::new([5; 32]);
        let mut cards = Vec::new();
        for net in &nets {
            let id = stack.add_card(Mac([2, 0, 0, 0, 0, net.n]), 1500);
            stack.set_link(id, net.up, T0);
            cards.push(id);
        }
        let config = || pbr_tls::client::Config {
            verifier: Box::new(Nobody),
            aes_first: true,
            alpn: None,
            random: Box::new(|out: &mut [u8]| out.fill(7)),
        };
        Service {
            stack,
            resolver: Resolver::default(),
            time: Timekeeper::new(Nts::new(&["a.nts.test", "b.nts.test"], Box::new(config)), 0),
            cards,
            now: T0,
            error: 0,
            nets,
            pool4: pool4(),
            pool6: pool6(),
            frames: Vec::new(),
            asked: BTreeMap::new(),
            pool_lookups: 0,
            nts_lookups: Vec::new(),
            made: Vec::new(),
            works: 0,
            spun: 0,
            dead: false,
        }
    }

    fn wall(&self) -> i128 {
        TRUE0 + i128::from((self.now - T0).0) + self.error
    }

    /// The service's `work`.
    fn work(&mut self) -> (Option<Time>, bool) {
        self.works += 1;
        let (now, mut due, mut rounds) = (self.now, None, 0);
        while rounds < 16 {
            rounds += 1;
            let wall = self.wall();
            due = self.stack.poll(now);
            due = earliest(due, self.time.poll(&mut self.stack, &mut self.resolver, wall, now));
            due = earliest(due, self.resolver.poll(&mut self.stack, now));
            if !(self.events(now) | self.lookups_finished(now) | self.transmit()) {
                break;
            }
        }
        assert!(!self.time.ntp.has_lost(), "going to sleep with keys to ask for");
        if let Some(a) = self.time.take_adjustment(now) {
            // (Slews at once: their pace is `ntp_world_tests.rs`'s business.)
            self.error += i128::from(a.offset_ns);
            self.made.push((now, a));
            due = Some(now);
        }
        (due, rounds == 16)
    }

    fn events(&mut self, now: Time) -> bool {
        let mut any = false;
        let wall = self.wall();
        while let Some(e) = self.stack.event() {
            any = true;
            let _ = self.resolver.handle(&mut self.stack, &e, now)
                || self.time.handle(&mut self.stack, &e, wall, now);
        }
        any
    }

    fn lookups_finished(&mut self, now: Time) -> bool {
        let mut any = false;
        while let Some((q, result)) = self.resolver.finished() {
            any = true;
            assert!(self.time.looked_up(&mut self.stack, q, &result, now));
        }
        any
    }

    // ---- the networks

    fn transmit(&mut self) -> bool {
        let mut any = false;
        while let Some((id, f)) = self.stack.transmit() {
            any = true;
            let i = self.cards.iter().position(|c| *c == id).unwrap();
            if let Some(r) = self.answer(i, &f) {
                self.frames.push((self.now + Duration::ms(10), i, r));
            }
        }
        any
    }

    fn answer(&mut self, i: usize, f: &[u8]) -> Option<Vec<u8>> {
        let net = self.nets[i].clone();
        if !net.up {
            return None;
        }
        let me: [u8; 6] = [2, 0, 0, 0, 0, net.n];
        let router = [10, 0, net.n, 1];
        if (f[12], f[13]) == (8, 6) {
            // ARP for the router.
            if f[21] != 1 || f[38..42] != router {
                return None;
            }
            let mut r = f[..42].to_vec();
            r[..6].copy_from_slice(&me);
            r[6..12].copy_from_slice(&[2, 0, 0, 0, 9, 9]);
            r[21] = 2;
            r[22..28].copy_from_slice(&[2, 0, 0, 0, 9, 9]);
            r[28..32].copy_from_slice(&router);
            r[32..38].copy_from_slice(&me);
            r[38..42].copy_from_slice(&f[28..32]);
            return Some(r);
        }
        if (f[12], f[13]) != (8, 0) || f[23] != 17 {
            return None; // IPv6, and TCP to the NTS servers, go nowhere
        }
        let (src, dst): ([u8; 4], [u8; 4]) =
            (f[26..30].try_into().unwrap(), f[30..34].try_into().unwrap());
        let port = |at: usize| u16::from_be_bytes([f[at], f[at + 1]]);
        let (sp, dp) = (port(34), port(36));
        let q = &f[42..34 + usize::from(port(38))];
        match dp {
            67 => {
                let kind = q.windows(3).skip(240).find(|w| w[..2] == [53, 1]).unwrap()[2];
                let reply = if kind == 1 { 2 } else { 5 };
                let mine = [10, 0, net.n, 100];
                let mut m = q[..236].to_vec();
                m[0] = 2;
                m[16..20].copy_from_slice(&mine);
                m.extend_from_slice(&[99, 130, 83, 99, 53, 1, reply, 54, 4]);
                m.extend_from_slice(&router);
                m.extend_from_slice(&[1, 4, 255, 255, 255, 0, 3, 4]);
                m.extend_from_slice(&router);
                m.extend_from_slice(&[6, 4]);
                m.extend_from_slice(&router);
                m.extend_from_slice(&[51, 4, 0, 1, 0x51, 0x80]);
                if !net.ntp.is_empty() {
                    m.extend_from_slice(&[42, 4 * net.ntp.len() as u8]);
                    net.ntp.iter().for_each(|a| m.extend_from_slice(&a.octets()));
                }
                m.push(255);
                let to = if dst == [255; 4] { [255; 4] } else { src };
                Some(udp(router, to, 67, 68, if to == [255; 4] { [255; 6] } else { me }, &m))
            }
            53 if net.online => {
                let end = 12 + q[12..].iter().position(|b| *b == 0).unwrap() + 1;
                let aaaa = q[end + 1] == 28;
                let is = |n: &str| q[12..end] == *Name::parse(n).unwrap().wire();
                self.pool_lookups += usize::from(is(POOL) && !aaaa);
                if is("a.nts.test") && !aaaa {
                    self.nts_lookups.push(self.now);
                }
                let data: Vec<Vec<u8>> = match (is(POOL), aaaa) {
                    (true, false) => self.pool4.iter().map(|a| a.octets().to_vec()).collect(),
                    (true, true) => self.pool6.iter().map(|a| a.octets().to_vec()).collect(),
                    (false, false) => vec![vec![100, 64, 9, 9]], // NTS: never answers
                    (false, true) => Vec::new(),
                };
                let mut m = q[..2].to_vec();
                m.extend_from_slice(&[0x81, 0x80, 0, 1, 0, data.len() as u8, 0, 0, 0, 0]);
                m.extend_from_slice(&q[12..end + 4]);
                for d in data {
                    m.extend_from_slice(&q[12..end + 4]);
                    m.extend_from_slice(&130u32.to_be_bytes());
                    m.extend_from_slice(&(d.len() as u16).to_be_bytes());
                    m.extend_from_slice(&d);
                }
                Some(udp(dst, src, 53, sp, me, &m))
            }
            123 if self.dead && dst[0] == 10 => None,
            123 if net.online => {
                *self.asked.entry(Ipv4Addr::from(dst)).or_default() += 1;
                let mut r = q[..48].to_vec();
                (r[0], r[1]) = (0x24, 2);
                r[24..32].copy_from_slice(&q[40..48]);
                let t = wire::from_unix_ns(TRUE0 + i128::from((self.now + Duration::ms(5) - T0).0));
                r[32..40].copy_from_slice(&t.to_be_bytes());
                r[40..48].copy_from_slice(&t.to_be_bytes());
                Some(udp(dst, src, 123, sp, me, &r))
            }
            _ => None,
        }
    }

    fn link(&mut self, i: usize, up: bool) {
        self.nets[i].up = up;
        let (id, now) = (self.cards[i], self.now);
        self.stack.set_link(id, up, now);
    }

    fn run(&mut self, secs: u64) {
        let until = self.now + Duration::secs(secs);
        let mut at_once = 0;
        loop {
            let now = self.now;
            let ready: Vec<_> = self.frames.extract_if(.., |f| f.0 <= now).collect();
            for (_, i, f) in ready {
                let id = self.cards[i];
                if self.nets[i].up {
                    self.stack.receive(id, &f, now);
                }
            }
            let (due, again) = self.work();
            let next = self.frames.iter().map(|f| Some(f.0)).fold(due, earliest);
            if again || next.is_some_and(|t| t <= now) {
                at_once += 1;
                if at_once >= 100 {
                    // Nothing more will happen now, yet it is told to come back now.
                    self.spun += Duration::ms(1).0;
                    self.now = now + Duration::ms(1);
                }
                continue;
            }
            at_once = 0;
            match next {
                Some(t) if t <= until => self.now = t,
                _ => {
                    self.now = until;
                    return;
                }
            }
        }
    }
}

fn net(n: u8, ntp: &[Ipv4Addr]) -> Net {
    Net { n, up: true, ntp: ntp.to_vec(), online: true }
}

/// The commonest network there is: IPv4 only, DHCP names no time server, NTS can't work yet
/// because the clock is a year out (a flat battery). The pool must put it right.
#[test]
fn a_clock_a_year_out_is_put_right_on_a_network_without_ipv6() {
    let mut s = Service::new(vec![net(1, &[])]);
    s.error = -365 * 86_400 * SEC;
    s.run(3 * 86_400);
    assert!(
        s.error.abs() < SEC,
        "after three days {} s out; {} servers answered; the pool: {:?}; made: {:?}",
        s.error / SEC,
        s.asked.len(),
        s.time.pool,
        &s.made[..s.made.len().min(3)]
    );
}

/// The same if the pool has no IPv6 addresses.
#[test]
fn a_clock_a_year_out_is_put_right_if_the_pool_has_only_ipv4() {
    let mut s = Service::new(vec![net(1, &[])]);
    s.pool6.clear();
    s.error = -365 * 86_400 * SEC;
    s.run(60);
    assert!(s.error.abs() < SEC, "{} s out", s.error / SEC);
}

/// Two cards on one network (or two networks with the same servers): both DHCP answers name the
/// same two time servers, which are counted as four.
#[test]
fn the_same_servers_named_on_two_cards_dont_count_twice() {
    let two = [Ipv4Addr::new(100, 65, 0, 1), Ipv4Addr::new(100, 65, 0, 2)];
    let mut s = Service::new(vec![net(1, &two), net(2, &two)]);
    s.pool6.clear();
    s.error = -365 * 86_400 * SEC;
    s.run(86_400);
    assert!(s.asked.len() >= 4, "only {:?} are asked", s.asked);
    assert!(s.error.abs() < SEC, "{} s out", s.error / SEC);
}

/// A cable pulled out in the evening and put back in the morning: same address, same servers.
#[test]
fn a_link_that_comes_back_has_everyone_asked_again() {
    let mut s = Service::new(vec![net(1, &[])]);
    s.pool6.clear();
    s.run(600);
    s.link(0, false);
    s.run(12 * 3600);
    s.link(0, true);
    let back = s.now;
    s.asked.clear();
    s.run(60);
    let nts = s.nts_lookups.iter().filter(|t| **t >= back).count();
    let after = s.asked.len();
    s.run(6 * 3600);
    let first = s.nts_lookups.iter().find(|t| **t >= back).map(|t| (*t - back).as_ms() / 1000);
    assert!(
        nts > 0 && after > 0,
        "in the first minute {after} plain servers were asked and NTS tried {nts} times; \
         NTS was next tried after {first:?} s"
    );
}

/// The card whose DHCP named the time servers goes; the other, already up, stays.
#[test]
fn a_card_that_goes_takes_its_time_servers_with_it() {
    let inside: Vec<_> = (1..=4).map(|i| Ipv4Addr::new(10, 0, 1, 200 + i)).collect();
    let mut s = Service::new(vec![net(1, &inside), net(2, &[])]);
    s.pool6.clear();
    s.run(600);
    s.link(0, false);
    s.asked.clear();
    s.run(86_400 / 2);
    assert!(
        s.time.dhcp.is_empty() && !s.asked.is_empty(),
        "still using {:?}, asked {:?}",
        s.time.dhcp,
        s.asked
    );
}

/// What `Ntp::poll` finds lost mustn't be left lying when the service goes to sleep.
#[test]
fn lost_keys_are_noticed_before_the_service_sleeps() {
    let mut s = Service::new(vec![net(1, &[])]);
    s.run(60);
    // Keys with one cookie are lost at the second question, about a minute after the first (which
    // isn't answered).
    let keys = crate::wire::nts::tests::association(1);
    let addr = IpAddr::V4(Ipv4Addr::new(100, 64, 9, 9));
    let agreed = crate::nts::Agreed { host: 0, addr, port: 123, keys };
    s.time.ntp.add_proved(&mut s.stack, agreed, s.now);
    s.run(1);
    assert!(s.time.take_news().into_iter().all(|n| n != News::KeysLost));
    // (`work` checks each time that none are left lying.)
    s.run(80);
    let news = core::iter::from_fn(|| s.time.take_news()).filter(|n| *n == News::KeysLost);
    assert_eq!(news.count(), 1);
}

#[test]
#[ignore = "a survey"]
fn survey_link_back() {
    let (mut nts, mut plain) = (Vec::new(), Vec::new());
    for hours in 1..=48 {
        let mut s = Service::new(vec![net(1, &[])]);
        s.pool6.clear();
        s.run(600);
        s.link(0, false);
        s.run(hours * 1800 + hours * 7);
        s.link(0, true);
        let back = s.now;
        s.asked.clear();
        while s.asked.is_empty() {
            s.run(1);
        }
        plain.push((s.now - back).as_ms() / 1000);
        s.run(5 * 3600);
        let first = s.nts_lookups.iter().find(|t| **t >= back).unwrap();
        nts.push((*first - back).as_ms() / 1000);
    }
    nts.sort_unstable();
    plain.sort_unstable();
    std::println!(
        "after a link returns: NTS after {} s (median), {} s (worst); plain {}, {}",
        nts[24],
        nts[47],
        plain[24],
        plain[47]
    );
}

/// Which networks a clock a year out is put right on.
#[test]
#[ignore = "a survey"]
fn survey_year_out() {
    let a = |i| Ipv4Addr::new(100, 65, 0, i);
    let dead = |i: u8| Ipv4Addr::new(10, 0, 1, 200 + i);
    for six in [true, false] {
        for (name, ntp) in [
            ("none", vec![]),
            ("one", vec![a(1)]),
            ("two", vec![a(1), a(2)]),
            ("three", vec![a(1), a(2), a(3)]),
            ("one dead", vec![dead(1)]),
            ("two dead", vec![dead(1), dead(2)]),
        ] {
            let mut s = Service::new(vec![net(1, &ntp)]);
            if !six {
                s.pool6.clear();
            }
            s.error = -365 * 86_400 * SEC;
            s.dead = true;
            s.run(2 * 86_400);
            std::println!("pool IPv6 {six}, DHCP names {name}: right {}", s.error.abs() < SEC);
        }
    }
}

/// How often things happen on an ordinary network, over a week: nothing spins. (The pool is looked
/// up daily, and a few times more here, as it has addresses of one family only.)
#[test]
fn a_quiet_week_is_quiet() {
    let mut s = Service::new(vec![net(1, &[])]);
    s.pool6.clear();
    s.run(7 * 86_400);
    assert!(s.pool_lookups <= 16, "{} pool lookups", s.pool_lookups);
    assert!(s.works < 40_000, "{} wakes", s.works);
    std::println!("{} wakes, {} lookups, asked {:?}", s.works, s.pool_lookups, s.asked);
}

/// A router (or anyone on the network) that announces a new prefix every second, while a time
/// server doesn't answer.
#[test]
fn a_network_that_keeps_changing_doesnt_keep_the_service_spinning() {
    let mut s = Service::new(vec![net(1, &[Ipv4Addr::new(10, 0, 1, 201)])]);
    s.dead = true;
    s.run(30);
    s.spun = 0;
    for i in 0..600u32 {
        let card = s.cards[0];
        // (As a router advertisement would change them, or DHCP's next lease.)
        let addr = Ipv4Addr::from([10, 0, 1, 100 + (i % 2) as u8]);
        let old = s.stack.ipv4(card).unwrap().clone();
        s.stack.set_ipv4(card, Some(Ipv4Config { addr, ..old }));
        let (wall, now) = (s.wall(), s.now);
        s.time.handle(&mut s.stack, &Event::AddressesChanged(card), wall, now);
        s.run(1);
    }
    assert!(s.spun == 0, "it spun for {} s of 600", s.spun / 1_000_000_000);
}

/// Links, networks and DHCP's lists that come and go at random for a day, then a quiet day with
/// everything there. Nothing may spin, and the clock must be right in the end.
#[test]
#[ignore = "a survey"]
fn survey_flapping() {
    let mut rng = crate::rng::Rng::new([4; 32]);
    let (mut wrong, mut most, mut took) = (0, 0, Vec::new());
    for _ in 0..60 {
        let mut s = Service::new(vec![net(1, &[]), net(2, &[])]);
        s.pool6.clear();
        s.error = if rng.below(2) == 0 { -365 * 86_400 * SEC } else { 90 * MS_ };
        let pace = [5, 60, 1000, 5000][rng.below(4) as usize];
        while s.now < T0 + Duration::secs(86_400) {
            let i = rng.below(2) as usize;
            match rng.below(4) {
                0 => {
                    let up = !s.nets[i].up;
                    s.link(i, up);
                }
                1 => s.nets[i].online ^= true,
                2 => {
                    s.nets[i].ntp = (0..rng.below(3))
                        .map(|_| Ipv4Addr::new(100, 65, 0, rng.below(6) as u8))
                        .collect()
                }
                _ => {}
            }
            s.run(1 + rng.below(pace));
        }
        for i in 0..2 {
            s.nets[i].online = true;
            s.nets[i].ntp.clear();
            if s.nets[i].up {
                s.link(i, false);
            }
            s.link(i, true);
        }
        most = most.max(s.spun / 1_000_000);
        let quiet = s.now;
        while s.error.abs() > SEC && s.now < quiet + Duration::secs(3 * 86_400) {
            s.run(10);
        }
        took.push((s.now - quiet).as_ms() / 1000);
        wrong += u32::from(s.error.abs() > SEC);
    }
    took.sort_unstable();
    std::println!(
        "{wrong} of 60 never right; put right after {} s (median), {} (90%), {} (worst); spinning at most {most} ms of a day",
        took[30],
        took[54],
        took[59]
    );
}
const MS_: i128 = 1_000_000;
