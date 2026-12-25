// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Both simulators in one (from stage 8b's review, round 4): the real stack, resolver and [`Timekeeper`] on networks with
//! IPv4 and IPv6 (router advertisements, their DNS servers, routes that lead nowhere) that come and
//! go; proving servers that agree on keys and answer (key establishment itself is a function: a
//! connection to the server's port succeeds if the packet can get there and our clock is within 30
//! days); and a clock that drifts and is slewed as the kernel does it.

use super::*;
use crate::checksum::pseudo;
use crate::rng::Rng;
use crate::stack::CardId;
use crate::wire::dns::Name;
use crate::wire::{icmpv6, ipv6, ntp as wire, nts as wnts, udp};
use crate::{Ipv4Addr, Ipv6Addr, Mac};
use alloc::vec;
use std::boxed::Box;

const SEC: i128 = 1_000_000_000;
const MS: i128 = 1_000_000;
const DAY: u64 = 86_400;
const T0: Time = Time(1_000_000_000);
const TRUE0: i128 = 1_797_000_000_000_000_000;
const ROUTER: Mac = Mac([2, 0, 0, 0, 9, 9]);
const NAMES: [&str; 2] = ["a.nts.test", "b.nts.test"];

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

/// What a router says, how often, and what it is.
#[derive(Clone)]
struct Six {
    router: Ipv6Addr,
    dns: Vec<Ipv6Addr>,
    dns_life: u32,
    preferred: u32,
    every: Duration,
    /// Whether IPv6 beyond the router works.
    works: bool,
}

#[derive(Clone)]
struct Net {
    n: u8,
    up: bool,
    /// Whether there is a DHCP server; the time servers it names.
    dhcp: bool,
    ntp: Vec<Ipv4Addr>,
    /// Whether IPv4 beyond the router works.
    works4: bool,
    six: Vec<Six>,
    /// Questions for A (or AAAA) that aren't answered, until when.
    no_a: Time,
    no_aaaa: Time,
    dns_takes: Duration,
}

fn net(n: u8) -> Net {
    Net {
        n,
        up: true,
        dhcp: true,
        ntp: vec![],
        works4: true,
        six: vec![],
        no_a: Time(0),
        no_aaaa: Time(0),
        dns_takes: Duration::ms(20),
    }
}

fn six(dns: Ipv6Addr) -> Six {
    let router = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);
    let every = Duration::secs(300);
    Six { router, dns: vec![dns], dns_life: 1800, preferred: 1800, every, works: true }
}

struct W {
    stack: Stack,
    resolver: Resolver,
    time: Timekeeper,
    cards: Vec<CardId>,
    nets: Vec<Net>,
    ra_at: Vec<Vec<Time>>,
    rng: Rng,
    now: Time,
    // the clock
    error: i128,
    base: Time,
    drift: i128,
    rate: i128,
    slew_end: Time,
    // the internet
    frames: Vec<(Time, usize, Vec<u8>)>,
    pool: u64,
    rotate: bool,
    lost: u64,
    nts_works: [bool; 2],
    /// Key establishments under way: when they end.
    agreeing: [Option<(Time, IpAddr)>; 2],
    says: Option<([u8; 4], IpAddr)>,
    // what happened
    asked: BTreeMap<IpAddr, Vec<Time>>,
    names: Vec<(Time, String)>,
    ke: Vec<Time>,
    made: Vec<(Time, Adjustment)>,
    works: usize,
    spun: u64,
    news: Vec<(Time, News)>,
    worst: i128,
    expecting_until: Option<Time>,
}

fn v4_of(i: u8, host: u8) -> Ipv4Addr {
    Ipv4Addr::new(100, 64, host, i)
}
fn v6_of(i: u16, host: u16) -> Ipv6Addr {
    Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, host, i)
}

fn sum(b: &[u8]) -> u16 {
    let mut s: u32 = b.chunks(2).map(|c| u32::from(c[0]) << 8 | u32::from(c[1])).sum();
    s = (s & 0xffff) + (s >> 16);
    s = (s & 0xffff) + (s >> 16);
    !(s as u16)
}

fn frame6(to: Mac, src: Ipv6Addr, dst: Ipv6Addr, next: u8, body: &[u8]) -> Vec<u8> {
    let mut f = to.0.to_vec();
    f.extend_from_slice(&ROUTER.0);
    f.extend_from_slice(&[0x86, 0xdd]);
    let h = ipv6::Header {
        src,
        dst,
        next_header: next,
        hop_limit: 255,
        payload_len: body.len(),
        router_alert: false,
    };
    ipv6::write(&mut f, &h);
    f.extend_from_slice(body);
    f
}

fn reply_udp(from: IpAddr, to: IpAddr, sp: u16, dp: u16, mac: Mac, body: &[u8]) -> Vec<u8> {
    match (from, to) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let mut f = mac.0.to_vec();
            f.extend_from_slice(&ROUTER.0);
            f.extend_from_slice(&[8, 0, 0x45, 0]);
            f.extend_from_slice(&(28 + body.len() as u16).to_be_bytes());
            f.extend_from_slice(&[0, 0, 0x40, 0, 64, 17, 0, 0]);
            f.extend_from_slice(&a.octets());
            f.extend_from_slice(&b.octets());
            let c = sum(&f[14..34]);
            f[24..26].copy_from_slice(&c.to_be_bytes());
            f.extend_from_slice(&sp.to_be_bytes());
            f.extend_from_slice(&dp.to_be_bytes());
            f.extend_from_slice(&(8 + body.len() as u16).to_be_bytes());
            f.extend_from_slice(&[0, 0]);
            f.extend_from_slice(body);
            f
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let mut u = Vec::new();
            udp::write(&mut u, sp, dp, body, pseudo(from, to, 17, 8 + body.len()));
            frame6(mac, a, b, 17, &u)
        }
        _ => unreachable!(),
    }
}

impl W {
    fn new(seed: u64, nets: Vec<Net>) -> W {
        let mut s = [5; 32];
        s[..8].copy_from_slice(&seed.to_le_bytes());
        let mut stack = Stack::new(s);
        let mut cards = Vec::new();
        for n in &nets {
            let id = stack.add_card(Mac([2, 0, 0, 0, 0, n.n]), 1500);
            stack.set_link(id, n.up, T0);
            cards.push(id);
        }
        let config = || pbr_tls::client::Config {
            verifier: Box::new(Nobody),
            aes_first: true,
            alpn: None,
            random: Box::new(|out: &mut [u8]| out.fill(7)),
        };
        s[31] = 9;
        W {
            stack,
            resolver: Resolver::default(),
            time: Timekeeper::new(Nts::new(&NAMES, Box::new(config)), 0),
            cards,
            ra_at: nets.iter().map(|n| vec![T0 + Duration::ms(2500); n.six.len()]).collect(),
            nets,
            rng: Rng::new(s),
            now: T0,
            error: 0,
            base: T0,
            drift: 0,
            rate: 0,
            slew_end: T0,
            frames: vec![],
            pool: 0,
            rotate: false,
            lost: 0,
            nts_works: [true; 2],
            agreeing: [None; 2],
            says: None,
            asked: BTreeMap::new(),
            names: vec![],
            ke: vec![],
            made: vec![],
            works: 0,
            spun: 0,
            news: vec![],
            worst: 0,
            expecting_until: None,
        }
    }

    fn error_at(&self, t: Time) -> i128 {
        let gone = i128::from((t - self.base).0);
        let slewing = i128::from((t.min(self.slew_end) - self.base).0);
        self.error + gone * self.drift / 1_000_000 + self.rate * slewing / 1_000_000
    }
    fn off(&self) -> i128 {
        self.error_at(self.now)
    }
    fn wall(&self) -> i128 {
        TRUE0 + i128::from((self.now - T0).0) + self.off()
    }
    fn adjust(&mut self, a: Adjustment) {
        self.error = self.off();
        self.base = self.now;
        if a.step {
            self.error += i128::from(a.offset_ns);
            (self.rate, self.slew_end) = (0, self.now);
        } else {
            self.rate = i128::from(a.offset_ns.signum()) * 500;
            self.slew_end = self.now + Duration(a.offset_ns.unsigned_abs() * 2000);
        }
        self.made.push((self.now, a));
    }

    fn work(&mut self) -> (Option<Time>, bool) {
        self.works += 1;
        let (now, mut due, mut rounds) = (self.now, None, 0);
        while rounds < 16 {
            rounds += 1;
            let wall = self.wall();
            due = self.stack.poll(now);
            due = earliest(due, self.time.poll(&mut self.stack, &mut self.resolver, wall, now));
            due = earliest(due, self.resolver.poll(&mut self.stack, now));
            let mut busy = false;
            while let Some(e) = self.stack.event() {
                busy = true;
                let _ = self.resolver.handle(&mut self.stack, &e, now)
                    || self.time.handle(&mut self.stack, &e, wall, now);
            }
            while let Some((q, r)) = self.resolver.finished() {
                busy = true;
                assert!(self.time.looked_up(&mut self.stack, q, &r, now));
            }
            busy |= self.transmit();
            if !busy {
                break;
            }
        }
        assert!(!self.time.ntp.has_lost());
        while let Some(n) = self.time.take_news() {
            self.news.push((now, n));
        }
        if self.time.proof_first.is_some() && !self.time.nts.first_tries() {
            self.expecting_until.get_or_insert(now);
        }
        if let Some(a) = self.time.take_adjustment(now) {
            self.adjust(a);
            due = Some(now);
        }
        // A new key establishment?
        for h in 0..2 {
            let at = self.time.nts.test_talking(h);
            match (at, self.agreeing[h]) {
                (Some(a), None) => {
                    self.ke.push(now);
                    self.agreeing[h] = Some((self.ke_ends(a), a));
                }
                (Some(a), Some((_, b))) if a != b => {
                    self.agreeing[h] = Some((self.ke_ends(a), a));
                }
                (None, _) => self.agreeing[h] = None,
                _ => {}
            }
        }
        (due, rounds == 16)
    }

    /// Whether something sent to `a` gets there and back.
    fn gets_there(&self, a: IpAddr) -> bool {
        // (By the first card that has a way: good enough.)
        self.nets.iter().any(|n| {
            n.up && match a {
                IpAddr::V4(_) => n.dhcp && n.works4,
                IpAddr::V6(_) => n.six.iter().any(|s| s.works),
            }
        })
    }

    /// When a key establishment with `a` begun now ends: never if its source is link-local.
    fn ke_ends(&self, a: IpAddr) -> Time {
        let global = self.cards.iter().any(|c| {
            self.stack.ipv6(*c).iter().any(|x| {
                x.state != crate::stack::AddressState::Tentative && !icmpv6::is_link_local(x.addr)
            })
        });
        if a.is_ipv6() && !global { Time(u64::MAX) } else { self.now + Duration::ms(150) }
    }

    fn agreements(&mut self) {
        for h in 0..2 {
            let Some((t, a)) = self.agreeing[h] else { continue };
            if t > self.now || t == Time(u64::MAX) {
                continue;
            }
            if self.nts_works[h] && self.gets_there(a) {
                let ok = self.off().abs() < 30 * i128::from(DAY) * SEC;
                self.agreeing[h] = None;
                let now = self.now;
                self.time.nts.test_agree(&mut self.stack, h, ok, now);
            } else {
                self.agreeing[h] = Some((Time(u64::MAX), a)); // until it times out
            }
        }
    }

    fn transmit(&mut self) -> bool {
        let mut any = false;
        while let Some((id, f)) = self.stack.transmit() {
            any = true;
            let i = self.cards.iter().position(|c| *c == id).unwrap();
            if self.nets[i].up
                && let Some((after, r)) = self.answer(i, &f)
            {
                self.frames.push((self.now + after, i, r));
            }
        }
        any
    }

    fn answer(&mut self, i: usize, f: &[u8]) -> Option<(Duration, Vec<u8>)> {
        let net = self.nets[i].clone();
        let me = Mac([2, 0, 0, 0, 0, net.n]);
        let near = Duration::ms(1);
        match (f[12], f[13]) {
            (8, 6) => {
                if f[21] != 1 || f[38..42] != [10, 0, net.n, 1] || !net.dhcp {
                    return None;
                }
                let mut r = f[..42].to_vec();
                r[..6].copy_from_slice(&me.0);
                r[6..12].copy_from_slice(&ROUTER.0);
                r[21] = 2;
                r[22..28].copy_from_slice(&ROUTER.0);
                r[28..32].copy_from_slice(&[10, 0, net.n, 1]);
                r[32..38].copy_from_slice(&me.0);
                r[38..42].copy_from_slice(&f[28..32]);
                Some((near, r))
            }
            (8, 0) if f[23] == 17 => {
                let a: [u8; 4] = f[26..30].try_into().unwrap();
                let b: [u8; 4] = f[30..34].try_into().unwrap();
                let len = usize::from(u16::from_be_bytes([f[38], f[39]]));
                self.datagram(i, IpAddr::V4(a.into()), IpAddr::V4(b.into()), &f[34..34 + len])
            }
            (0x86, 0xdd) => {
                let a: [u8; 16] = f[22..38].try_into().unwrap();
                let b: [u8; 16] = f[38..54].try_into().unwrap();
                let (src, dst) = (Ipv6Addr::from(a), Ipv6Addr::from(b));
                let len = usize::from(u16::from_be_bytes([f[18], f[19]]));
                let body = &f[54..54 + len];
                if f[20] == 58 && body[0] == icmpv6::kind::NEIGHBOUR_SOLICITATION {
                    if src.is_unspecified() || net.six.is_empty() {
                        return None;
                    }
                    let t: [u8; 16] = body[8..24].try_into().unwrap();
                    let t = Ipv6Addr::from(t);
                    let mut m = Vec::new();
                    icmpv6::write_advertisement(&mut m, t, src, t, ROUTER, true);
                    return Some((near, frame6(me, t, src, 58, &m)));
                }
                if f[20] == 17 {
                    return self.datagram(i, IpAddr::V6(src), IpAddr::V6(dst), body);
                }
                None
            }
            _ => None,
        }
    }

    fn datagram(
        &mut self,
        i: usize,
        src: IpAddr,
        dst: IpAddr,
        u: &[u8],
    ) -> Option<(Duration, Vec<u8>)> {
        let net = self.nets[i].clone();
        let me = Mac([2, 0, 0, 0, 0, net.n]);
        let port = |at: usize| u16::from_be_bytes([u[at], u[at + 1]]);
        let (sp, dp, q) = (port(0), port(2), &u[8..]);
        // Routers forward nothing from a link-local source.
        let local = |a| matches!(a, IpAddr::V6(x) if icmpv6::is_link_local(x));
        if local(src) && !local(dst) {
            return None;
        }
        match dp {
            67 if net.dhcp => {
                let kind = q.windows(3).skip(240).find(|w| w[..2] == [53, 1]).unwrap()[2];
                let router = [10, 0, net.n, 1];
                let mut m = q[..236].to_vec();
                m[0] = 2;
                m[16..20].copy_from_slice(&[10, 0, net.n, 100]);
                let reply = if kind == 1 { 2 } else { 5 };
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
                let all = IpAddr::V4(Ipv4Addr::BROADCAST);
                let (to, mac) = if dst == all { (all, Mac([255; 6])) } else { (src, me) };
                let r = reply_udp(IpAddr::V4(router.into()), to, 67, 68, mac, &m);
                Some((Duration::ms(5), r))
            }
            53 => {
                // The router forwards by whichever family works.
                if !self.gets_there(IpAddr::V4(v4_of(1, 1)))
                    && !self.gets_there(IpAddr::V6(v6_of(1, 1)))
                {
                    return None;
                }
                let end = 12 + q[12..].iter().position(|b| *b == 0).unwrap() + 1;
                let aaaa = q[end + 1] == 28;
                let is = |n: &str| q[12..end] == *Name::parse(n).unwrap().wire();
                let which = [POOL, NAMES[0], NAMES[1]].into_iter().position(is).unwrap();
                if !aaaa {
                    self.names.push((self.now, String::from([POOL, NAMES[0], NAMES[1]][which])));
                }
                if self.now < if aaaa { net.no_aaaa } else { net.no_a } {
                    return None;
                }
                let data: Vec<Vec<u8>> = (1..=if which == 0 { 4 } else { 1 })
                    .map(|k| {
                        let n =
                            if which == 0 && self.rotate { self.rng.below(200) as u8 } else { k };
                        let h = if which == 0 { 1 } else { 8 + which as u8 };
                        if aaaa {
                            v6_of(n.into(), h.into()).octets().to_vec()
                        } else {
                            v4_of(n, h).octets().to_vec()
                        }
                    })
                    .collect();
                self.pool += u64::from(which == 0 && !aaaa);
                let mut m = q[..2].to_vec();
                m.extend_from_slice(&[0x81, 0x80, 0, 1, 0, data.len() as u8, 0, 0, 0, 0]);
                m.extend_from_slice(&q[12..end + 4]);
                for d in data {
                    m.extend_from_slice(&q[12..end + 4]);
                    m.extend_from_slice(&130u32.to_be_bytes());
                    m.extend_from_slice(&(d.len() as u16).to_be_bytes());
                    m.extend_from_slice(&d);
                }
                Some((net.dns_takes, reply_udp(dst, src, 53, sp, me, &m)))
            }
            123 => {
                self.asked.entry(dst).or_default().push(self.now);
                let ok = match dst {
                    IpAddr::V4(_) => net.works4,
                    IpAddr::V6(_) => net.six.iter().any(|s| s.works),
                };
                if !ok || self.rng.below(1000) < self.lost {
                    return None;
                }
                let way = |r: &mut Rng| Duration(((5 * MS) as u64) + r.below((10 * MS) as u64));
                let (there, back) = (way(&mut self.rng), way(&mut self.rng));
                let mut r = q[..48].to_vec();
                (r[0], r[1]) = (0x24, 2);
                r[24..32].copy_from_slice(&q[40..48]);
                // (Each server has its own small error.)
                let last = match dst {
                    IpAddr::V4(a) => a.octets()[3],
                    IpAddr::V6(a) => a.octets()[15],
                };
                let own = (i128::from(last % 7) - 3) * 4 * MS;
                let t = TRUE0 + i128::from((self.now + there - T0).0) + own;
                let t = wire::from_unix_ns(t);
                r[32..40].copy_from_slice(&t.to_be_bytes());
                r[40..48].copy_from_slice(&t.to_be_bytes());
                if let Some((code, who)) = self.says
                    && who == dst
                {
                    r[1] = 0;
                    r[12..16].copy_from_slice(&code);
                }
                if q.len() > 48 {
                    r = wnts::tests::answer(q, &vec![vec![3; 100]; 8], |a| {
                        a[..48].copy_from_slice(&r[..48]);
                    });
                }
                Some((Duration(there.0 + back.0), reply_udp(dst, src, 123, sp, me, &r)))
            }
            _ => None,
        }
    }

    fn advertise(&mut self) {
        for i in 0..self.nets.len() {
            for k in 0..self.nets[i].six.len() {
                if self.ra_at[i][k] > self.now {
                    continue;
                }
                let s = self.nets[i].six[k].clone();
                self.ra_at[i][k] = self.now + s.every;
                if !self.nets[i].up {
                    continue;
                }
                let mut b = Vec::from([icmpv6::kind::ROUTER_ADVERTISEMENT, 0, 0, 0]);
                b.extend_from_slice(&[64, 0, 0x07, 0x08, 0, 0, 0, 0, 0, 0, 0, 0]);
                b.extend_from_slice(&[1, 1]);
                b.extend_from_slice(&ROUTER.0);
                b.extend_from_slice(&[3, 4, 64, 0xc0]);
                b.extend_from_slice(&86_400u32.to_be_bytes());
                b.extend_from_slice(&s.preferred.to_be_bytes());
                b.extend_from_slice(&[0; 4]);
                let n = u16::from(self.nets[i].n);
                b.extend_from_slice(&Ipv6Addr::new(0x2001, 0xdb8, 0xff, n, 0, 0, 0, 0).octets());
                if !s.dns.is_empty() {
                    b.extend_from_slice(&[25, 1 + 2 * s.dns.len() as u8, 0, 0]);
                    b.extend_from_slice(&s.dns_life.to_be_bytes());
                    s.dns.iter().for_each(|d| b.extend_from_slice(&d.octets()));
                }
                let all = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
                let c = pseudo(s.router.into(), all.into(), 58, b.len()).add_bytes(&b).finish();
                b[2..4].copy_from_slice(&c.to_be_bytes());
                let f = frame6(Mac::for_ipv6_multicast(all), s.router, all, 58, &b);
                self.stack.receive(self.cards[i], &f, self.now);
            }
        }
    }

    fn link(&mut self, i: usize, up: bool) {
        self.nets[i].up = up;
        let (id, now) = (self.cards[i], self.now);
        self.stack.set_link(id, up, now);
        for t in &mut self.ra_at[i] {
            *t = now + Duration::ms(2500);
        }
    }

    fn run(&mut self, secs: u64) {
        let until = self.now + Duration::secs(secs);
        let mut at_once = 0;
        loop {
            let now = self.now;
            self.worst = if self.off().abs() > self.worst.abs() { self.off() } else { self.worst };
            self.advertise();
            self.agreements();
            let ready: Vec<_> = self.frames.extract_if(.., |f| f.0 <= now).collect();
            for (_, i, f) in ready {
                if self.nets[i].up {
                    self.stack.receive(self.cards[i], &f, now);
                }
            }
            let (due, again) = self.work();
            let mut next = self.frames.iter().map(|f| Some(f.0)).fold(due, earliest);
            for t in self.agreeing.iter().flatten().filter(|t| t.0 != Time(u64::MAX)) {
                next = earliest(next, Some(t.0));
            }
            for (i, n) in self.nets.iter().enumerate() {
                if n.up {
                    next = self.ra_at[i].iter().map(|t| Some(*t)).fold(next, earliest);
                }
            }
            next = earliest(next, Some(self.slew_end).filter(|t| *t > now));
            if again || next.is_some_and(|t| t <= now) {
                at_once += 1;
                if at_once >= 50 {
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

    /// Runs until the clock is right to a second; how long it took, in seconds.
    fn until_right(&mut self, most: u64) -> Option<u64> {
        let from = self.now;
        while self.off().abs() > SEC {
            if self.now > from + Duration::secs(most) {
                return None;
            }
            self.run(1);
        }
        Some((self.now - from).as_ms() / 1000)
    }
}

const FAR_DNS: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0x53, 0x53);
const LL_DNS: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);

#[test]
#[ignore = "a survey"]
fn survey_kinds_of_network() {
    let year = -365 * i128::from(DAY) * SEC;
    for (name, dhcp, works4, v6, works6) in [
        ("IPv4 only", true, true, false, false),
        ("IPv6 only", false, false, true, true),
        ("both", true, true, true, true),
        ("both, IPv6 leads nowhere", true, true, true, false),
        ("both, IPv4 leads nowhere", true, false, true, true),
    ] {
        for dns in [FAR_DNS, LL_DNS] {
            for error in [0, year] {
                for takes in [20, 1500, 3500] {
                    let mut took = vec![];
                    let mut steps_unproved = 0;
                    let mut keys = vec![];
                    let mut spun = 0;
                    let mut first = vec![];
                    for seed in 0..10 {
                        let mut n = net(1);
                        (n.dhcp, n.works4) = (dhcp, works4);
                        n.dns_takes = Duration::ms(takes);
                        if v6 {
                            n.six = vec![Six { works: works6, ..six(dns) }];
                        }
                        let mut w = W::new(seed, vec![n]);
                        w.error = if error == 0 { 10 * SEC } else { error };
                        w.drift = 50;
                        took.push(w.until_right(3 * DAY).unwrap_or(999_999));
                        w.run(3600);
                        steps_unproved += w.made.iter().filter(|m| m.1.step && !m.1.proved).count();
                        let k = w.news.iter().find(|n| matches!(n.1, News::Keys(_)));
                        keys.push(k.map_or(999_999, |n| (n.0 - T0).as_ms() / 1000));
                        spun += w.spun / 1_000_000;
                        first.push(w.expecting_until.map_or(999, |t| (t - T0).as_ms() / 100));
                    }
                    took.sort_unstable();
                    keys.sort_unstable();
                    std::println!(
                        "{name}, dns {}, {} out, dns takes {takes} ms: right after {}..{} s; keys after {}..{} s; {steps_unproved} unproved steps; first tries over after {:?} ds; spun {spun} ms",
                        if dns == LL_DNS { "link-local" } else { "far" },
                        if error == 0 { "10 s" } else { "a year" },
                        took[0],
                        took[9],
                        keys[0],
                        keys[9],
                        first.iter().max().unwrap()
                    );
                }
            }
        }
    }
}

/// A healthy network with both families, where everything works; the router names its own
/// link-local address as DNS server, as many home routers do. DNS answers before our IPv6 address
/// is checked, so the NTS servers' first try is made with no address to make it from.
#[test]
fn plain_servers_wait_for_proof_where_the_router_is_the_dns_server() {
    let mut n = net(1);
    n.six = vec![six(LL_DNS)];
    let mut w = W::new(1, vec![n]);
    w.error = 10 * SEC;
    w.run(300);
    assert!(w.off().abs() < SEC);
    let made: Vec<_> = w.made.iter().map(|m| ((m.0 - T0).as_ms(), m.1)).collect();
    let news: Vec<_> = w.news.iter().map(|m| ((m.0 - T0).as_ms(), &m.1)).collect();
    assert!(made[0].1.proved, "the clock was stepped on plain servers' word: {made:?}; {news:?}");
}

/// The same with IPv6 that leads nowhere.
#[test]
fn plain_servers_wait_for_proof_where_ipv6_leads_nowhere() {
    let mut n = net(1);
    n.six = vec![Six { works: false, ..six(LL_DNS) }];
    let mut w = W::new(1, vec![n]);
    w.error = 10 * SEC;
    w.run(300);
    let news: Vec<_> = w.news.iter().map(|m| ((m.0 - T0).as_ms(), &m.1)).collect();
    assert!(w.made[0].1.proved, "{:?}; {news:?}", w.made);
}

/// DNS answers for IPv6 addresses, but its answers for IPv4 ones are lost for the first half
/// minute; IPv6 leads nowhere.
#[test]
fn half_a_pool_isnt_kept_for_a_day() {
    let mut n = net(1);
    n.six = vec![Six { works: false, ..six(FAR_DNS) }];
    n.six[0].dns.clear();
    n.no_a = T0 + Duration::secs(30);
    let mut w = W::new(1, vec![n]);
    w.error = -365 * i128::from(DAY) * SEC;
    let took = w.until_right(3 * DAY);
    assert!(took.is_some_and(|t| t < 3600), "a year out, put right after {took:?} s");
}

/// DHCP names a server that wants to be left alone (RFC 5905, 7.4: "MUST ... stop sending").
#[test]
fn a_server_that_said_deny_is_left_alone_when_the_link_flaps() {
    let shy = Ipv4Addr::new(100, 65, 0, 1);
    for code in [*b"DENY", *b"RATE"] {
        let mut n = net(1);
        n.ntp = vec![shy];
        let mut w = W::new(1, vec![n]);
        w.says = Some((code, shy.into()));
        for _ in 0..20 {
            w.run(30);
            w.link(0, false);
            w.run(1);
            w.link(0, true);
        }
        let asked = w.asked[&IpAddr::V4(shy)].len();
        assert!(asked <= 2, "asked {asked} times in ten minutes after it said {code:?}");
    }
}

/// A router whose DNS server's lifetime is shorter than the time between its advertisements (as
/// RFC 6106 let it be), beside DHCP's DNS server: for a day.
#[test]
fn dns_servers_that_come_and_go_dont_have_the_pool_asked_all_day() {
    let mut n = net(1);
    n.six = vec![Six { dns_life: 60, every: Duration::secs(120), ..six(FAR_DNS) }];
    let mut w = W::new(1, vec![n]);
    w.rotate = true;
    w.run(DAY);
    let questions: usize = w.asked.values().map(Vec::len).sum();
    let lookups = w.names.iter().filter(|n| n.1 == POOL).count();
    assert!(
        lookups < 30,
        "in a day {lookups} pool lookups, {} servers asked {questions} times",
        w.asked.len()
    );
}

/// Everything at random, for a week: links, uplinks, IPv6, routers' DNS, DHCP's servers, NTS
/// blocked and not, losses, drift. Then a quiet day.
#[test]
#[ignore = "a survey"]
fn survey_everything_at_random() {
    let (mut worst_up, mut spun, mut took) = (vec![], 0, vec![]);
    let (mut most_rate, mut ke_rate) = (0, 0);
    let mut unproved_steps = 0;
    for seed in 0..150u64 {
        let mut r = Rng::new([seed as u8 + 1; 32]);
        let mut nets = vec![net(1), net(2)];
        for n in &mut nets {
            n.six = vec![
                six(FAR_DNS),
                Six { router: Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 2), ..six(LL_DNS) },
            ];
            n.six[1].dns = vec![LL_DNS, v6_of(7, 7)];
            if r.below(3) == 0 {
                n.six.clear();
            }
        }
        let mut w = W::new(seed, nets);
        w.rotate = r.below(2) == 0;
        w.lost = [0, 10, 100][r.below(3) as usize];
        w.drift = [0, 20, -50, 100][r.below(4) as usize];
        w.error = [0, 90 * MS, -365 * i128::from(DAY) * SEC, 10 * SEC][r.below(4) as usize];
        let pace = [5, 60, 1000, 20_000][r.below(4) as usize];
        // How far out while it has had the internet for an hour or more.
        let mut good_since = None;
        let mut worst = 0;
        let turns = (7 * DAY / pace).min(4000);
        for _ in 0..turns {
            let i = r.below(2) as usize;
            match r.below(9) {
                0 | 1 => {
                    let up = !w.nets[i].up;
                    w.link(i, up);
                }
                2 => w.nets[i].works4 ^= true,
                3 => w.nets[i].six.iter_mut().for_each(|s| s.works ^= true),
                4 => {
                    w.nets[i].ntp = (0..r.below(4))
                        .map(|_| Ipv4Addr::new(100, 65, 0, r.below(6) as u8 + 1))
                        .collect();
                }
                5 => w.nts_works[i] ^= true,
                6 => w.nets[i].dhcp ^= true,
                7 => {
                    if let Some(s) = w.nets[i].six.first_mut() {
                        s.dns_life = [0, 30, 200, 1800][r.below(4) as usize];
                        s.every = Duration::secs([5, 60, 300][r.below(3) as usize]);
                    }
                }
                _ => {}
            }
            for _ in 0..4 {
                w.run(1 + r.below(pace) / 4);
                // (The first card's IPv4 is the route taken; keys may be four hours from the next try.)
                let n = &w.nets[0];
                let up = n.up && n.dhcp && n.works4 && w.nts_works[0] && w.nts_works[1];
                if !up {
                    good_since = None;
                } else {
                    let since = *good_since.get_or_insert(w.now);
                    if w.now - since > Duration::secs(5 * 3600) {
                        worst = worst.max(w.off().abs());
                    }
                }
            }
        }
        for t in w.asked.values() {
            let hour = Duration::secs(3600);
            let most =
                (0..t.len()).map(|i| t[i..].iter().take_while(|x| **x - t[i] < hour).count());
            most_rate = most_rate.max(most.max().unwrap_or(0));
        }
        let hour = Duration::secs(3600);
        for i in 0..w.ke.len() {
            let n = w.ke[i..].iter().take_while(|x| **x - w.ke[i] < hour).count();
            ke_rate = ke_rate.max(n);
        }
        unproved_steps += w.made.iter().filter(|m| m.1.step && !m.1.proved).count();
        for i in 0..2 {
            (w.nets[i].dhcp, w.nets[i].works4, w.nts_works[i]) = (true, true, true);
            w.nets[i].six.iter_mut().for_each(|s| s.works = true);
            w.nets[i].ntp.clear();
            w.link(i, false);
            w.link(i, true);
        }
        took.push(w.until_right(3 * DAY).unwrap_or(999_999));
        w.run(DAY);
        spun = spun.max(w.spun / 1_000_000);
        if w.off().abs() > 100 * MS {
            std::println!(
                "seed {seed}: {} ms out after a quiet day (drift {})",
                w.off() / MS,
                w.drift
            );
        }
        if worst > SEC {
            std::println!(
                "seed {seed}: pace {pace}, drift {}, {} ms out with IPv4 and NTS up for five hours",
                w.drift,
                worst / MS
            );
        }
        worst_up.push(worst / MS);
    }
    worst_up.sort_unstable();
    took.sort_unstable();
    std::println!(
        "with IPv4 and NTS up for five hours, worst: median {} ms, 90% {} ms, most {} ms; right after {} / {} / {} s; spun at most {spun} ms; at most {most_rate} questions to one server and {ke_rate} key establishments in an hour; {unproved_steps} unproved steps",
        worst_up[75],
        worst_up[135],
        worst_up[149],
        took[75],
        took[135],
        took[149]
    );
}
