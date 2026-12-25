// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Weeks of an honest network (round 2 of the stack's review): the machine, with its resolver, on
//! one or two cards; each card's network with routers that announce prefixes, give leases, answer
//! names and pass packets on; and a server far away, which is another stack. Links go up and down,
//! routers restart, prefixes and leases change, and all the while names are looked up and
//! connections made, some of which last for days. Nobody is hostile.

use super::*;
use crate::be16;
use crate::dns::{NameError, Resolver};
use crate::wire::dns::{Name, kind};

const FAR_MAC: Mac = Mac([2, 0, 0, 0, 0, 0xfa]);
const FAR_GW: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 1);

/// A router: it gives leases and names if it has an IPv4 address, and announces its prefix.
struct Router {
    mac: Mac,
    ll: Ipv6Addr,
    v4: Option<Ipv4Addr>,
    prefix: Option<Ipv6Addr>,
    /// The lifetimes it announces, in seconds: the prefix's valid and preferred.
    lives: (u32, u32),
    every: u64,
    next_ra: Time,
    up: bool,
    /// Drops what comes from an address not under its own prefix, as a provider does.
    strict: bool,
}

/// One card's network.
struct Net {
    card: CardId,
    routers: Vec<Router>,
    lease: Ipv4Addr,
    lease_secs: u32,
    link: bool,
}

struct Talk {
    id: TcpId,
    buf: SharedBuffers,
    sent: usize,
    got: usize,
    connected: bool,
    closed: Option<Option<Error>>,
}

struct World {
    s: Stack,
    r: Resolver,
    nets: Vec<Net>,
    far: Stack,
    fc: CardId,
    far_conns: Vec<(TcpId, SharedBuffers)>,
    listener: ListenerId,
    now: Time,
    rng: u64,
    /// Packets a strict router dropped for coming from another's prefix.
    foreign: usize,
    /// DNS questions seen.
    asked: usize,
    talks: Vec<Talk>,
    frames: usize,
    changes: usize,
    limits: Vec<Limit>,
}

fn router(n: u8, v4: Option<Ipv4Addr>, prefix: Option<Ipv6Addr>) -> Router {
    Router {
        mac: Mac([2, 0, 0, 0, 1, n]),
        ll: Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, u16::from(n)),
        v4,
        prefix,
        lives: (86400, 14400),
        every: 450,
        next_ra: T0 + Duration::secs(1),
        up: true,
        strict: true,
    }
}

/// `f`'s frame with its Ethernet addresses changed.
fn readdress(f: &[u8], to: Mac, from: Mac) -> Vec<u8> {
    let mut f = f.to_vec();
    f[..6].copy_from_slice(&to.0);
    f[6..12].copy_from_slice(&from.0);
    f
}

fn adv(ip: Ipv6Addr, mac: Mac, to: Ipv6Addr, to_mac: Mac, router: bool) -> Vec<u8> {
    let mut m = Vec::from([icmpv6::kind::NEIGHBOUR_ADVERTISEMENT, 0, 0, 0]);
    m.extend_from_slice(&[if router { 0xe0 } else { 0x60 }, 0, 0, 0]);
    m.extend_from_slice(&ip.octets());
    m.extend_from_slice(&[2, 1]);
    m.extend_from_slice(&mac.0);
    readdress(&frame_v6(to_mac, ip, to, protocol::ICMPV6, 255, &nd(ip, to, m)), to_mac, mac)
}

/// The answer to DNS question `q`: any name is the far server, over both families.
fn dns_answer(q: &[u8]) -> Vec<u8> {
    let mut at = 12;
    while q[at] != 0 {
        at += 1 + usize::from(q[at]);
    }
    let end = at + 5;
    let k = be16(q, at + 1);
    let mut m = q[..end].to_vec();
    m[2..12].copy_from_slice(&[0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0]);
    m.extend_from_slice(&[0xc0, 12]);
    m.extend_from_slice(&k.to_be_bytes());
    m.extend_from_slice(&[0, 1, 0, 0, 0, 60]);
    if k == kind::AAAA {
        m.extend_from_slice(&[0, 16]);
        m.extend_from_slice(&FAR.octets());
    } else {
        m.extend_from_slice(&[0, 4]);
        m.extend_from_slice(&FAR4.octets());
    }
    m
}

impl World {
    fn new(seed: u8, nets: Vec<Vec<Router>>, leases: &[Ipv4Addr]) -> World {
        let mut s = Stack::new([seed; 32]);
        let mut far = Stack::new([seed ^ 0x55; 32]);
        let fc = far.add_card(FAR_MAC, 1500);
        far.set_link_static(
            fc,
            Some(Ipv4Config { addr: FAR4, prefix_len: 24, router: Some(FAR_GW) }),
        );
        for (a, len) in [(FAR, 64), (Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0xfa), 64)] {
            let state = AddressState::Preferred;
            far.add_ipv6(fc, Ipv6Address { addr: a, prefix_len: len, state, temporary: false });
        }
        far.add_ipv6_router(fc, LL_R, Time(u64::MAX));
        let listener = far.tcp_listen(443).unwrap();
        let nets = nets
            .into_iter()
            .enumerate()
            .map(|(i, routers)| Net {
                card: s.add_card(Mac([0x52, 0x54, 0, 0, 0, 0xa0 + i as u8]), 1500),
                routers,
                lease: leases[i],
                lease_secs: 7200,
                link: false,
            })
            .collect();
        World {
            s,
            r: Resolver::default(),
            nets,
            far,
            fc,
            far_conns: Vec::new(),
            listener,
            now: T0,
            rng: u64::from(seed) + 1,
            foreign: 0,
            asked: 0,
            talks: Vec::new(),
            frames: 0,
            changes: 0,
            limits: Vec::new(),
        }
    }

    fn below(&mut self, n: u64) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng % n
    }

    fn link(&mut self, i: usize, up: bool) {
        self.nets[i].link = up;
        self.s.set_link(self.nets[i].card, up, self.now);
    }

    fn mac(&self, i: usize) -> Mac {
        self.s.card(self.nets[i].card).mac
    }

    /// Router `j` of network `i` announces itself.
    fn announce(&mut self, i: usize, j: usize) {
        let ra = {
            let r = &self.nets[i].routers[j];
            let ps: Vec<P> =
                r.prefix.iter().map(|p| (*p, 64, 0xc0, r.lives.0, r.lives.1)).collect();
            let m = ra_body(r.ll, 64, 1800, &ps, &[(r.ll, 1800)]);
            readdress(&to_all(r.ll, &m), Mac::for_ipv6_multicast(ip::ALL_NODES), r.mac)
        };
        self.s.receive(self.nets[i].card, &ra, self.now);
    }

    /// A frame the machine sent on network `i`.
    fn machine_sent(&mut self, i: usize, f: &[u8]) {
        if !self.nets[i].link {
            return;
        }
        let (now, card, me) = (self.now, self.nets[i].card, self.mac(i));
        let e = ethernet::parse(f).unwrap();
        match e.ethertype {
            ethernet::ethertype::ARP => {
                let a = arp::parse(e.payload).unwrap();
                let r = self.nets[i].routers.iter().find(|r| r.up && r.v4 == Some(a.target_ip));
                if let Some(r) = r.filter(|_| a.op == arp::REQUEST) {
                    let f = arp_reply(r.mac, a.target_ip, me, a.sender_ip);
                    self.s.receive(card, &f, now);
                }
            }
            ethernet::ethertype::IPV4 => {
                if let Some(d) = sent_dhcp(f) {
                    self.dhcp(i, &d, me);
                    return;
                }
                let p = ipv4::parse(e.payload).unwrap();
                let Some(r) = self.nets[i].routers.iter().find(|r| r.up && r.mac == e.dst) else {
                    return;
                };
                let (rmac, rip) = (r.mac, r.v4);
                if Some(p.dst) == rip {
                    let ps = pseudo(p.src.into(), p.dst.into(), protocol::UDP, p.payload.len());
                    let d = udp::parse(p.payload, ps, false).unwrap();
                    assert_eq!(d.dst_port, 53);
                    self.asked += 1;
                    let a = udp_v4(p.dst, p.src, 53, d.src_port, &dns_answer(d.payload));
                    let f = frame_v4(me, p.dst, p.src, protocol::UDP, &a);
                    self.s.receive(card, &readdress(&f, me, rmac), now);
                } else if p.dst == FAR4 {
                    self.far.receive(self.fc, &readdress(f, FAR_MAC, MAC_R), now);
                }
            }
            _ => {
                let p = ipv6::parse(e.payload).unwrap();
                if p.next_header == protocol::ICMPV6 && (133..=143).contains(&p.payload[0]) {
                    match p.payload[0] {
                        icmpv6::kind::ROUTER_SOLICITATION => {
                            for j in 0..self.nets[i].routers.len() {
                                if self.nets[i].routers[j].up {
                                    self.announce(i, j);
                                }
                            }
                        }
                        icmpv6::kind::NEIGHBOUR_SOLICITATION if !p.src.is_unspecified() => {
                            let mut a = [0; 16];
                            a.copy_from_slice(&p.payload[8..24]);
                            let t = Ipv6Addr::from(a);
                            if let Some(r) = self.nets[i].routers.iter().find(|r| r.up && r.ll == t)
                            {
                                self.s.receive(card, &adv(t, r.mac, p.src, me, true), now);
                            }
                        }
                        _ => {}
                    }
                    return;
                }
                let Some(r) = self.nets[i].routers.iter().find(|r| r.up && r.mac == e.dst) else {
                    return;
                };
                if p.dst == r.ll {
                    let ps = pseudo(p.src.into(), p.dst.into(), protocol::UDP, p.payload.len());
                    let d = udp::parse(p.payload, ps, true).unwrap();
                    self.asked += 1;
                    let f = udp6(me, p.dst, p.src, 53, d.src_port, &dns_answer(d.payload));
                    let f = readdress(&f, me, r.mac);
                    self.s.receive(card, &f, now);
                } else if p.dst == FAR {
                    let own = r.prefix.is_some_and(|x| same_prefix_v6(x, p.src, 64));
                    if r.strict && !own {
                        self.foreign += 1;
                        return;
                    }
                    self.far.receive(self.fc, &readdress(f, FAR_MAC, MAC_R), now);
                }
            }
        }
    }

    fn dhcp(&mut self, i: usize, d: &Sent, me: Mac) {
        let n = &self.nets[i];
        let Some(r) = n.routers.iter().find(|r| r.up && r.v4.is_some()) else { return };
        let (rmac, server) = (r.mac, r.v4.unwrap());
        let asked =
            d.options.get(&50).map(|a| Ipv4Addr::new(a[0], a[1], a[2], a[3])).unwrap_or(d.ciaddr);
        let k = match d.kind {
            dhcp::kind::DISCOVER => dhcp::kind::OFFER,
            dhcp::kind::REQUEST if asked == n.lease => dhcp::kind::ACK,
            dhcp::kind::REQUEST => dhcp::kind::NAK,
            k => panic!("the machine sent a DHCP message of kind {k}"),
        };
        let mut o = Vec::from([53, 1, k, 54, 4]);
        o.extend_from_slice(&server.octets());
        o.extend_from_slice(&[1, 4, 255, 255, 255, 0, 3, 4]);
        o.extend_from_slice(&server.octets());
        o.extend_from_slice(&[6, 4]);
        o.extend_from_slice(&server.octets());
        o.extend_from_slice(&[51, 4]);
        o.extend_from_slice(&n.lease_secs.to_be_bytes());
        let mut m = Vec::new();
        dhcp::write_reply(&mut m, d.xid, me, n.lease, &o);
        // A refusal is broadcast; an answer goes to the address given.
        let (to, to_mac) = if k == dhcp::kind::NAK {
            (Ipv4Addr::BROADCAST, Mac::BROADCAST)
        } else {
            (n.lease, me)
        };
        let f = frame_v4(to_mac, server, to, protocol::UDP, &udp_v4(server, to, 67, 68, &m));
        self.s.receive(n.card, &readdress(&f, to_mac, rmac), self.now);
    }

    /// A frame the far server sent.
    fn far_sent(&mut self, f: &[u8]) {
        let now = self.now;
        let e = ethernet::parse(f).unwrap();
        let far4 = |a: arp::Arp| arp_reply(MAC_R, a.target_ip, FAR_MAC, a.sender_ip);
        match e.ethertype {
            ethernet::ethertype::ARP => {
                let a = arp::parse(e.payload).unwrap();
                if a.op == arp::REQUEST && a.target_ip == FAR_GW {
                    self.far.receive(self.fc, &far4(a), now);
                }
            }
            ethernet::ethertype::IPV4 => {
                let p = ipv4::parse(e.payload).unwrap();
                let to = self.nets.iter().position(|n| n.link && n.lease == p.dst);
                self.deliver_back(to, f, |r| r.v4.is_some());
            }
            _ => {
                let p = ipv6::parse(e.payload).unwrap();
                if p.next_header == protocol::ICMPV6 {
                    if p.payload[0] == icmpv6::kind::NEIGHBOUR_SOLICITATION {
                        let f = adv(LL_R, MAC_R, p.src, FAR_MAC, true);
                        self.far.receive(self.fc, &f, now);
                    }
                    return;
                }
                let under = |r: &Router| r.prefix.is_some_and(|x| same_prefix_v6(x, p.dst, 64));
                let to = self.nets.iter().position(|n| n.link && n.routers.iter().any(under));
                self.deliver_back(to, f, under);
            }
        }
    }

    fn deliver_back(&mut self, to: Option<usize>, f: &[u8], by: impl Fn(&Router) -> bool) {
        let Some(i) = to else { return };
        let me = self.mac(i);
        let Some(r) = self.nets[i].routers.iter().find(|r| r.up && by(r)) else { return };
        let f = readdress(f, me, r.mac);
        self.s.receive(self.nets[i].card, &f, self.now);
    }

    fn settle(&mut self) {
        for turn in 0.. {
            assert!(turn < 10_000, "never quiet");
            let mut moved = false;
            while let Some((c, f)) = self.s.transmit() {
                moved = true;
                self.frames += 1;
                let i = self.nets.iter().position(|n| n.card == c).unwrap();
                self.machine_sent(i, &f);
            }
            while let Some((_, f)) = self.far.transmit() {
                moved = true;
                self.far_sent(&f);
            }
            while let Some(e) = self.s.event() {
                moved = true;
                if self.r.handle(&mut self.s, &e, self.now) {
                    continue;
                }
                match e {
                    Event::AddressesChanged(_) => self.changes += 1,
                    Event::Limit(l) => self.limits.push(l),
                    Event::TcpConnected(id) => {
                        if let Some(t) = self.talks.iter_mut().find(|t| t.id == id) {
                            t.connected = true;
                            self.s.tcp_ready(id, self.now);
                        }
                    }
                    Event::TcpReadable(id) => {
                        if let Some(t) = self.talks.iter_mut().find(|t| t.id == id) {
                            t.got += t.buf.0.borrow_mut().read_all().len();
                            self.s.tcp_ready(id, self.now);
                        }
                    }
                    Event::TcpClosed { id, error } => {
                        if let Some(t) = self.talks.iter_mut().find(|t| t.id == id) {
                            t.closed = Some(error);
                        }
                    }
                    _ => {}
                }
            }
            while let Some(e) = self.far.event() {
                moved = true;
                match e {
                    Event::TcpIncoming(l) if l == self.listener => {
                        while let Some(id) = self.far.tcp_accept(l) {
                            let b = SharedBuffers::new(8192, 8192);
                            let _ = self.far.tcp_attach(0, id, b.boxed(), self.now);
                            self.far_conns.push((id, b));
                        }
                    }
                    Event::TcpReadable(id) => {
                        if let Some((_, b)) = self.far_conns.iter().find(|c| c.0 == id).cloned() {
                            // It says back what it hears.
                            let got = b.0.borrow_mut().read_all();
                            b.0.borrow_mut().write(&got);
                            self.far.tcp_ready(id, self.now);
                            if self.far.tcp_peer_finished(id) {
                                self.far.tcp_shutdown(id, self.now);
                            }
                        }
                    }
                    Event::TcpClosed { id, .. } => self.far_conns.retain(|c| c.0 != id),
                    _ => {}
                }
            }
            if !moved {
                return;
            }
        }
    }

    /// Lets time pass until `until`.
    fn run(&mut self, until: Time) {
        let mut spins = 0;
        loop {
            self.settle();
            let mut next = [
                self.s.poll(self.now),
                self.far.poll(self.now),
                self.r.poll(&mut self.s, self.now),
            ]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(Time(u64::MAX));
            for i in 0..self.nets.len() {
                for j in 0..self.nets[i].routers.len() {
                    if self.nets[i].routers[j].next_ra <= self.now {
                        let wait = self.nets[i].routers[j].every * 1000;
                        let jitter = self.below(wait / 2);
                        let r = &mut self.nets[i].routers[j];
                        r.next_ra = self.now + Duration::ms(wait + jitter);
                        if r.up && self.nets[i].link {
                            self.announce(i, j);
                        }
                    }
                    next = next.min(self.nets[i].routers[j].next_ra);
                }
            }
            if self.s.has_frames() || self.far.has_frames() {
                continue;
            }
            if next <= self.now {
                spins += 1;
                assert!(spins < 50, "the service would never sleep, at {:?}", self.now);
                self.now = self.now + Duration(1);
                continue;
            }
            spins = 0;
            if next > until {
                self.now = until;
                return;
            }
            self.now = next;
        }
    }

    /// Looks a name up, waiting at most ten seconds: the answer, and how long it took.
    fn lookup(&mut self, name: &str) -> (Result<Vec<IpAddr>, NameError>, u64) {
        assert!(Name::parse(name).is_some());
        let start = self.now;
        let id = self.r.resolve(&mut self.s, name, self.now).unwrap();
        loop {
            while let Some((d, r)) = self.r.finished() {
                if d == id {
                    return (r, (self.now - start).as_ms());
                }
            }
            assert!(self.now - start < Duration::secs(30), "never answered");
            let t = self.now + Duration::ms(100);
            self.run(t);
        }
    }

    fn connect(&mut self, to: IpAddr) -> Result<usize, Error> {
        let buf = SharedBuffers::new(8192, 8192);
        let id = self.s.tcp_connect(to, 443, None, buf.boxed(), self.now)?;
        self.talks.push(Talk { id, buf, sent: 0, got: 0, connected: false, closed: None });
        Ok(self.talks.len() - 1)
    }

    /// Says `n` bytes on `t` and waits up to `secs` for them back.
    fn say(&mut self, t: usize, n: usize, secs: u64) -> bool {
        let id = self.talks[t].id;
        self.talks[t].buf.0.borrow_mut().write(&vec![7; n]);
        self.talks[t].sent += n;
        self.s.tcp_ready(id, self.now);
        let until = self.now + Duration::secs(secs);
        while self.now < until && self.talks[t].got < self.talks[t].sent {
            let step = self.now + Duration::ms(100);
            self.run(step);
        }
        self.talks[t].got == self.talks[t].sent
    }

    /// Opens a connection to `to`, says something, hears it back and closes.
    fn visit(&mut self, to: IpAddr) -> Result<(), String> {
        let t = self.connect(to).map_err(|e| format!("no way to {to}: {e:?}"))?;
        let ok = self.say(t, 3000, 5);
        let id = self.talks[t].id;
        let ends = self.s.tcp_endpoints(id).map(|e| e.0.0);
        let talk = &self.talks[t];
        let result = if ok {
            Ok(())
        } else {
            Err(format!("{to} from {ends:?}: connected {}, {}", talk.connected, talk.got))
        };
        self.s.tcp_release(id, false, self.now);
        let t = self.now + Duration::secs(2);
        self.run(t);
        self.talks.pop();
        result
    }
}

fn udp6(mac: Mac, src: Ipv6Addr, dst: Ipv6Addr, sport: u16, dport: u16, data: &[u8]) -> Vec<u8> {
    let mut d = Vec::new();
    let len = udp::HEADER + data.len();
    udp::write(&mut d, sport, dport, data, pseudo(src.into(), dst.into(), protocol::UDP, len));
    frame_v6(mac, src, dst, protocol::UDP, 64, &d)
}

const HOME: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 0);
const HOME2: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 0);
const PHONE: Ipv6Addr = Ipv6Addr::new(0x2a02, 0x8071, 3, 0, 0, 0, 0, 0);
const HOME4: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 1);
const PHONE4: Ipv4Addr = Ipv4Addr::new(172, 20, 10, 1);
const MINE: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 23);
const MINE2: Ipv4Addr = Ipv4Addr::new(172, 20, 10, 5);

/// How many machines move about: a few, or as many as `PBR_WORLDS` says.
fn seeds() -> u8 {
    std::env::var("PBR_WORLDS").ok().and_then(|n| n.parse().ok()).unwrap_or(4)
}

/// A month at home: every quarter of an hour a name and a connection over each family, and two
/// connections that last the month.
#[test]
fn a_quiet_month_at_home() {
    let mut w = World::new(1, vec![vec![router(1, Some(HOME4), Some(HOME))]], &[MINE]);
    w.link(0, true);
    w.run(T0 + Duration::secs(20));
    let long4 = w.connect(FAR4.into()).unwrap();
    assert!(w.say(long4, 100, 5));
    let mut long6 = w.connect(FAR.into()).unwrap();
    let mut since = w.now;
    assert!(w.say(long6, 100, 5));
    for turn in 0..30 * 24 * 4 {
        let t = w.now + Duration::secs(900);
        w.run(t);
        let day = turn as f32 / 96.0;
        let (r, ms) = w.lookup("www.example.com");
        assert!(r.is_ok_and(|a| a.len() == 2) && ms <= 100, "day {day}: took {ms} ms");
        for to in [FAR.into(), FAR4.into()] {
            w.visit(to).unwrap_or_else(|e| panic!("day {day}: {e}"));
        }
        assert!(w.say(long4, 100, 5), "day {day}: the long IPv4 connection");
        // A temporary address lasts two days; a connection from one, at least a day.
        if !w.say(long6, 100, 5) {
            assert!(w.now - since > Duration::secs(86400), "day {day}: from {since:?}");
            w.talks.truncate(long6);
            long6 = w.connect(FAR.into()).unwrap();
            since = w.now;
            assert!(w.say(long6, 100, 5));
        }
        assert!(w.s.ipv6(w.nets[0].card).len() <= 6);
    }
    println!("{} frames, {} changes, limits {:?}", w.frames, w.changes, w.limits);
    assert_eq!(w.limits, []);
}

/// Two cards (a cable at home, a phone's hotspot), links that go up and down at any time, a router
/// that restarts, and now and then a new prefix and a new address. Ten seconds after anything
/// happens, whatever network is there must work.
#[test]
fn three_weeks_of_moving_about() {
    for seed in 1..seeds() {
        let nets = vec![
            vec![router(1, Some(HOME4), Some(HOME))],
            vec![router(9, Some(PHONE4), Some(PHONE))],
        ];
        let mut w = World::new(seed, nets, &[MINE, MINE2]);
        w.link(0, true);
        w.link(1, true);
        let mut bad = Vec::new();
        for turn in 0..21 * 24 {
            let i = w.below(2) as usize;
            let what = w.below(6);
            match what {
                0 => w.link(i, !w.nets[i].link),
                1 => {
                    // A moment without a link.
                    let was = w.nets[i].link;
                    w.link(i, false);
                    let t = w.now + Duration::ms(1500);
                    w.run(t);
                    w.link(i, was);
                }
                2 => {
                    // The router restarts, link and all, with another address for us.
                    let was = w.nets[i].link;
                    w.link(i, false);
                    w.nets[i].routers[0].up = false;
                    let t = w.now + Duration::secs(3);
                    w.run(t);
                    w.link(i, was);
                    let t = w.now + Duration::secs(w.below(100));
                    w.run(t);
                    let o = w.nets[i].lease.octets();
                    let last = 5 + (o[3] + 1) % 100;
                    w.nets[i].lease = Ipv4Addr::new(o[0], o[1], o[2], last);
                    w.nets[i].routers[0].up = true;
                    w.nets[i].routers[0].next_ra = w.now;
                    let t = w.now + Duration::secs(80);
                    w.run(t);
                }
                _ => {}
            }
            let t = w.now + Duration::secs(15);
            w.run(t);
            let day = turn as f32 / 24.0;
            let links = [w.nets[0].link, w.nets[1].link];
            if links != [false, false] {
                let (r, ms) = w.lookup("www.example.com");
                if r.is_err() || ms > 100 {
                    bad.push(format!("day {day}, {what} on {i}, {links:?}: name {r:?} in {ms} ms"));
                }
                for to in [FAR.into(), FAR4.into()] {
                    if let Err(e) = w.visit(to) {
                        bad.push(format!("day {day}, {what} on {i}, {links:?}: {e}"));
                    }
                }
            }
            let t = w.now + Duration::secs(3600);
            w.run(t);
        }
        println!("{} frames, {} changes, limits {:?}", w.frames, w.changes, w.limits);
        assert!(
            bad.is_empty(),
            "seed {seed}: {} failures: {:#?}",
            bad.len(),
            &bad[..bad.len().min(8)]
        );
    }
}

/// Two routers on one network, each with a provider and a prefix of its own, one of which goes away
/// for some hours each day. Half a minute or so after that, connections must work through the
/// other: from *its* prefix, since what is sent to the first's addresses has no way back.
#[test]
fn two_routers_that_come_and_go() {
    let mut a = router(1, Some(HOME4), Some(HOME));
    let mut b = router(2, None, Some(HOME2));
    (a.strict, b.strict) = (false, false);
    let mut w = World::new(5, vec![vec![a, b]], &[MINE]);
    w.link(0, true);
    w.run(T0 + Duration::secs(20));
    let mut bad = Vec::new();
    for turn in 0..14 * 24 {
        let at = turn % 24;
        if at == 3 || at == 7 {
            w.nets[0].routers[0].up = at == 7;
            w.nets[0].routers[0].next_ra = w.now;
        } else if at == 12 || at == 16 {
            w.nets[0].routers[1].up = at == 16;
            w.nets[0].routers[1].next_ra = w.now;
        }
        let t = w.now + Duration::secs(1800);
        w.run(t);
        // The first try finds out that a router has gone; the next must work.
        let _ = w.visit(FAR.into());
        if let Err(e) = w.visit(FAR.into()) {
            bad.push(format!("hour {turn}: {e}"));
        }
        let t = w.now + Duration::secs(1800);
        w.run(t);
    }
    assert!(bad.is_empty(), "{} failures: {:#?}", bad.len(), &bad[..bad.len().min(8)]);
}

/// The router's provider gives it a new prefix each night; it says so as RFC 9096 asks, the old
/// one no longer preferred.
#[test]
fn a_new_prefix_every_night() {
    let mut w = World::new(6, vec![vec![router(1, Some(HOME4), Some(HOME))]], &[MINE]);
    w.link(0, true);
    w.run(T0 + Duration::secs(20));
    for day in 0..60u16 {
        let old = w.nets[0].routers[0].prefix.unwrap();
        w.nets[0].routers[0].lives = (0, 0);
        w.announce(0, 0);
        w.nets[0].routers[0].lives = (86400, 14400);
        w.nets[0].routers[0].prefix = Some(Ipv6Addr::new(0x2001, 0xdb8, 100 + day, 0, 0, 0, 0, 0));
        w.announce(0, 0);
        let t = w.now + Duration::secs(5);
        w.run(t);
        for hour in 0..24 {
            w.visit(FAR.into()).unwrap_or_else(|e| panic!("day {day}, hour {hour}: {e}"));
            let t = w.now + Duration::secs(3600);
            w.run(t);
        }
        assert!(under(&w.s, w.nets[0].card, old).is_empty(), "the old prefix's addresses stay");
    }
    assert_eq!(w.limits, []);
}
