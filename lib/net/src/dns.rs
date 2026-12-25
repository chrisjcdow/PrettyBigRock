// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The resolver (note 0038, section 4): turning a name into addresses by asking the DNS servers
//! DHCP and router advertisements named, with one cache for everyone.
//!
//! Like the stack it is driven from outside: [`Resolver::resolve`] starts a question,
//! [`Resolver::handle`] takes the stack's events (it answers whether an event was its own),
//! [`Resolver::poll`] runs its timers, and [`Resolver::finished`] gives finished answers.
//!
//! **Answers are hard to forge** (RFC 5452). Each question goes from a new socket on a random
//! port with a random ID, and an answer counts only if it comes from the server asked, to that
//! port, with that ID, for exactly that question. Within an answer only the chain of aliases
//! from the name asked is followed, and only addresses for the chain's end are taken: anything
//! else a server adds is ignored (the "bailiwick" rule), so a server can't plant addresses for
//! other names in the cache.
//!
//! **The cache** keeps answers for their lifetime, at most a day, and "no such name" as long as
//! the zone says (RFC 2308), for at most [`MAX_CACHE`] names, the least recently used going
//! first.
//!
//! Each name is asked for both IPv4 (A) and IPv6 (AAAA) addresses at once, and the result
//! interleaves the two, the preferred family first (RFC 6724, RFC 8305), for connecting.
//! An answer too long for UDP is asked again over TCP (RFC 7766).

use crate::stack::{Event, SharedBuffers, Stack, TcpId, UdpId};
use crate::time::{Duration, Time, earliest};
use crate::wire::dns::{self, Data, Name, kind, rcode};
use crate::{IpAddr, Ipv4Addr, Ipv6Addr};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

/// The most names cached.
pub const MAX_CACHE: usize = 4096;
/// The longest an answer is kept (note 0038, section 4).
const MAX_TTL: u32 = 24 * 3600;
/// The most questions in progress.
pub const MAX_QUERIES: usize = 256;
/// The DNS port.
const PORT: u16 = 53;
/// How many times a question is sent, in all, before giving up.
const ATTEMPTS: u32 = 4;
/// How many aliases are followed.
const MAX_CHAIN: usize = 8;

/// A question in progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QueryId(pub u32);

/// Why a name has no addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameError {
    /// Not a valid name.
    BadName,
    /// No such name, or no addresses for it.
    NotFound,
    /// No DNS servers are known (no network yet).
    NoServers,
    /// The servers didn't answer.
    TimedOut,
    /// The servers answered with a failure.
    ServerFailed,
    /// Too many questions at once.
    TooMany,
}

/// What one record type's question found.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Found {
    /// These addresses, for this many seconds.
    Addresses(Vec<IpAddr>, u32),
    /// None of this type (the name may exist), for this many seconds.
    NoData(u32),
    /// No such name, for this many seconds.
    NoName(u32),
    /// A failure, not cached.
    Failed(NameError),
}

struct CacheEntry {
    found: Found,
    until: Time,
    used: u64,
}

/// One record type's question.
struct Sub {
    kind: u16,
    /// The socket it was sent from, the ID, the server, and how many times it went.
    socket: Option<UdpId>,
    id: u16,
    server: Option<IpAddr>,
    attempts: u32,
    deadline: Option<Time>,
    /// The TCP connection asking again, its buffers, and what of the answer has come.
    tcp: Option<(TcpId, SharedBuffers)>,
    tcp_pending: Vec<u8>,
    /// A server answered with a failure (so running out of tries is "server failed", not
    /// "timed out").
    refused: bool,
    found: Option<Found>,
}

struct Query {
    name: Name,
    subs: Vec<Sub>,
}

/// The resolver.
#[derive(Default)]
pub struct Resolver {
    cache: BTreeMap<(Name, u16), CacheEntry>,
    uses: u64,
    queries: BTreeMap<QueryId, Query>,
    sockets: BTreeMap<UdpId, QueryId>,
    tcps: BTreeMap<TcpId, QueryId>,
    done: VecDeque<(QueryId, Result<Vec<IpAddr>, NameError>)>,
    next: u32,
}

impl Resolver {
    /// Starts looking up `name`. The answer comes from [`Resolver::finished`]; for an address
    /// written as text, `localhost`, or a name in the cache, at once.
    pub fn resolve(
        &mut self,
        stack: &mut Stack,
        name: &str,
        now: Time,
    ) -> Result<QueryId, NameError> {
        self.next = self.next.wrapping_add(1);
        let id = QueryId(self.next);
        if let Ok(a) = name.parse::<IpAddr>() {
            self.done.push_back((id, Ok(alloc::vec![a])));
            return Ok(id);
        }
        let lower = name.trim_end_matches('.').to_ascii_lowercase();
        if lower == "localhost" || lower.ends_with(".localhost") {
            // RFC 6761, section 6.3: never asked of a server.
            let both =
                alloc::vec![IpAddr::V6(Ipv6Addr::LOCALHOST), IpAddr::V4(Ipv4Addr::LOCALHOST)];
            self.done.push_back((id, Ok(both)));
            return Ok(id);
        }
        let name = Name::parse(name).ok_or(NameError::BadName)?;
        if self.queries.len() >= MAX_QUERIES {
            return Err(NameError::TooMany);
        }
        let mut q = Query { name: name.clone(), subs: Vec::new() };
        for k in [kind::AAAA, kind::A] {
            let cached = self.cached(&name, k, now);
            q.subs.push(Sub {
                kind: k,
                socket: None,
                id: 0,
                server: None,
                attempts: 0,
                deadline: None,
                tcp: None,
                tcp_pending: Vec::new(),
                refused: false,
                found: cached,
            });
        }
        self.queries.insert(id, q);
        for i in 0..2 {
            if self.queries[&id].subs[i].found.is_none() {
                self.send(stack, id, i, now);
            }
        }
        self.check_done(stack, id);
        Ok(id)
    }

    /// The next finished lookup.
    pub fn finished(&mut self) -> Option<(QueryId, Result<Vec<IpAddr>, NameError>)> {
        self.done.pop_front()
    }

    /// Gives up on a lookup (the app went away).
    pub fn cancel(&mut self, stack: &mut Stack, id: QueryId, now: Time) {
        if let Some(q) = self.queries.remove(&id) {
            for s in q.subs {
                self.close_sub(stack, s, now);
            }
        }
    }

    fn cached(&mut self, name: &Name, k: u16, now: Time) -> Option<Found> {
        self.uses += 1;
        let uses = self.uses;
        let e = self.cache.get_mut(&(name.clone(), k))?;
        if e.until <= now {
            self.cache.remove(&(name.clone(), k));
            return None;
        }
        e.used = uses;
        let left = ((e.until - now).as_ms() / 1000) as u32;
        Some(match &e.found {
            Found::Addresses(a, _) => Found::Addresses(a.clone(), left),
            Found::NoData(_) => Found::NoData(left),
            Found::NoName(_) => Found::NoName(left),
            Found::Failed(f) => Found::Failed(*f),
        })
    }

    fn store(&mut self, name: &Name, k: u16, found: &Found, now: Time) {
        let ttl = match found {
            Found::Addresses(_, t) | Found::NoData(t) | Found::NoName(t) => (*t).min(MAX_TTL),
            Found::Failed(_) => return,
        };
        if ttl == 0 {
            return;
        }
        if self.cache.len() >= MAX_CACHE && !self.cache.contains_key(&(name.clone(), k)) {
            let oldest = self.cache.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| k.clone());
            if let Some(o) = oldest {
                self.cache.remove(&o);
            }
        }
        self.uses += 1;
        let until = now + Duration::secs(u64::from(ttl));
        self.cache
            .insert((name.clone(), k), CacheEntry { found: found.clone(), until, used: self.uses });
    }

    /// Sends (or sends again) sub-question `i` of `id`, to the next server in turn.
    fn send(&mut self, stack: &mut Stack, id: QueryId, i: usize, now: Time) {
        let servers = stack.dns_servers();
        let Some(q) = self.queries.get_mut(&id) else { return };
        let sub = &mut q.subs[i];
        if servers.is_empty() {
            sub.found = Some(Found::Failed(NameError::NoServers));
            return;
        }
        if sub.attempts >= ATTEMPTS.max(servers.len() as u32) {
            let e = if sub.refused { NameError::ServerFailed } else { NameError::TimedOut };
            sub.found = Some(Found::Failed(e));
            return;
        }
        // A fresh socket, port and ID for every attempt (RFC 5452).
        if let Some(old) = sub.socket.take() {
            stack.udp_close(old);
            self.sockets.remove(&old);
        }
        let Ok(socket) = stack.udp_open(0) else {
            sub.found = Some(Found::Failed(NameError::TooMany));
            return;
        };
        let server = servers[sub.attempts as usize % servers.len()];
        let qid = stack.random_u16();
        let mut msg = Vec::new();
        dns::write_query(&mut msg, qid, &q.name, sub.kind);
        let _ = stack.udp_send(socket, server, PORT, &msg, None, now);
        // A second for each try through the servers, doubling each round, at most four.
        let round = sub.attempts / servers.len() as u32;
        let wait = Duration::secs(1 << round.min(2));
        sub.attempts += 1;
        sub.socket = Some(socket);
        sub.id = qid;
        sub.server = Some(server);
        sub.deadline = Some(now + wait);
        self.sockets.insert(socket, id);
    }

    /// Takes an event from the stack; answers whether it was the resolver's.
    pub fn handle(&mut self, stack: &mut Stack, event: &Event, now: Time) -> bool {
        match event {
            Event::UdpReadable(s) => {
                let Some(id) = self.sockets.get(s).copied() else { return false };
                while let Some(d) = stack.udp_receive(*s) {
                    self.udp_answer(stack, id, *s, d, now);
                }
                true
            }
            Event::TcpConnected(t) | Event::TcpWritable(t) => self.tcps.contains_key(t),
            Event::TcpReadable(t) => {
                let Some(id) = self.tcps.get(t).copied() else { return false };
                self.tcp_answer(stack, id, *t, now);
                true
            }
            Event::TcpClosed { id: t, .. } => {
                let Some(id) = self.tcps.remove(t) else { return false };
                // Closed before an answer came: that server failed; try the next.
                if let Some(q) = self.queries.get_mut(&id)
                    && let Some(i) =
                        q.subs.iter().position(|s| s.tcp.as_ref().is_some_and(|x| x.0 == *t))
                {
                    q.subs[i].tcp = None;
                    if q.subs[i].found.is_none() {
                        self.send(stack, id, i, now);
                    }
                }
                self.check_done(stack, id);
                true
            }
            _ => false,
        }
    }

    fn udp_answer(
        &mut self,
        stack: &mut Stack,
        id: QueryId,
        socket: UdpId,
        d: crate::stack::Datagram,
        now: Time,
    ) {
        let Some(q) = self.queries.get(&id) else { return };
        let Some(i) = q.subs.iter().position(|s| s.socket == Some(socket)) else { return };
        let sub = &q.subs[i];
        // From the server asked, from its DNS port.
        if Some(d.from) != sub.server || d.port != PORT {
            return;
        }
        let Ok(r) = dns::parse(&d.data) else { return };
        if r.id != sub.id || r.question != (q.name.clone(), sub.kind) {
            return;
        }
        if r.truncated {
            self.ask_over_tcp(stack, id, i, now);
            return;
        }
        self.take_response(stack, id, i, &r, now);
    }

    /// Asks sub-question `i` again over TCP, with the 2-byte length RFC 1035 puts first.
    fn ask_over_tcp(&mut self, stack: &mut Stack, id: QueryId, i: usize, now: Time) {
        let Some(q) = self.queries.get_mut(&id) else { return };
        let sub = &mut q.subs[i];
        // Once: whoever answers could say "too long" again and again, each time for another
        // connection and more time.
        if sub.tcp.is_some() || sub.found.is_some() {
            return;
        }
        let Some(server) = sub.server else { return };
        let mut msg = Vec::new();
        dns::write_query(&mut msg, sub.id, &q.name, sub.kind);
        let b = SharedBuffers::new(msg.len() + 2, 64 * 1024 + 2);
        {
            let mut v = b.0.borrow_mut();
            v.write(&(msg.len() as u16).to_be_bytes());
            v.write(&msg);
        }
        match stack.tcp_connect(server, PORT, None, b.boxed(), now) {
            Ok(t) => {
                sub.tcp = Some((t, b));
                sub.deadline = Some(now + Duration::secs(5));
                self.tcps.insert(t, id);
            }
            Err(_) => sub.found = Some(Found::Failed(NameError::ServerFailed)),
        }
        self.check_done(stack, id);
    }

    fn tcp_answer(&mut self, stack: &mut Stack, id: QueryId, t: TcpId, now: Time) {
        let Some(q) = self.queries.get_mut(&id) else { return };
        let Some(i) = q.subs.iter().position(|s| s.tcp.as_ref().is_some_and(|x| x.0 == t)) else {
            return;
        };
        let name = q.name.clone();
        let sub = &mut q.subs[i];
        let Some(b) = sub.tcp.as_ref().map(|x| x.1.clone()) else { return };
        let got = b.0.borrow_mut().read_all();
        sub.tcp_pending.extend_from_slice(&got);
        stack.tcp_ready(t, now);
        let p = &sub.tcp_pending;
        let want = (p.len() >= 2).then(|| 2 + usize::from(u16::from_be_bytes([p[0], p[1]])));
        let whole = want.is_some_and(|w| p.len() >= w);
        if !whole {
            // More to come, unless the server has finished or sent more than a message.
            if stack.tcp_peer_finished(t) || p.len() > 2 + 65535 {
                sub.found = Some(Found::Failed(NameError::ServerFailed));
                self.check_done(stack, id);
            }
            return;
        }
        let w = want.expect("whole");
        let r =
            dns::parse(&p[2..w]).ok().filter(|r| r.id == sub.id && r.question == (name, sub.kind));
        match r {
            Some(r) => self.take_response(stack, id, i, &r, now),
            None => {
                sub.found = Some(Found::Failed(NameError::ServerFailed));
                self.check_done(stack, id);
            }
        }
    }

    /// Takes a valid response to sub-question `i`.
    fn take_response(
        &mut self,
        stack: &mut Stack,
        id: QueryId,
        i: usize,
        r: &dns::Response,
        now: Time,
    ) {
        let Some(q) = self.queries.get(&id) else { return };
        let k = q.subs[i].kind;
        let found = match r.rcode {
            rcode::OK => {
                // Follow the aliases from the name asked, within the answer.
                let mut name = q.name.clone();
                let mut ttl = MAX_TTL;
                for _ in 0..MAX_CHAIN {
                    let alias = r.answers.iter().find(|a| a.name == name && a.kind == kind::CNAME);
                    match alias.map(|a| (&a.data, a.ttl)) {
                        Some((Data::Cname(target), t)) => {
                            name = target.clone();
                            ttl = ttl.min(t);
                        }
                        _ => break,
                    }
                }
                let addrs: Vec<(IpAddr, u32)> = r
                    .answers
                    .iter()
                    .filter(|a| a.name == name && a.kind == k)
                    .filter_map(|a| match a.data {
                        Data::A(x) => Some((IpAddr::V4(x), a.ttl)),
                        Data::Aaaa(x) => Some((IpAddr::V6(x), a.ttl)),
                        _ => None,
                    })
                    .collect();
                if addrs.is_empty() {
                    Found::NoData(negative_ttl(r))
                } else {
                    let t = addrs.iter().map(|a| a.1).min().unwrap_or(0).min(ttl);
                    let mut v: Vec<IpAddr> = addrs.into_iter().map(|a| a.0).collect();
                    v.dedup();
                    Found::Addresses(v, t)
                }
            }
            rcode::NXDOMAIN => Found::NoName(negative_ttl(r)),
            rcode::SERVFAIL | rcode::REFUSED => {
                // Try the next server.
                if let Some(q) = self.queries.get_mut(&id) {
                    q.subs[i].refused = true;
                }
                self.send(stack, id, i, now);
                self.check_done(stack, id);
                return;
            }
            _ => Found::Failed(NameError::ServerFailed),
        };
        let name = q.name.clone();
        self.store(&name, k, &found, now);
        if let Some(q) = self.queries.get_mut(&id) {
            q.subs[i].found = Some(found);
        }
        self.check_done(stack, id);
    }

    /// If both halves of a lookup are in, finishes it.
    fn check_done(&mut self, stack: &mut Stack, id: QueryId) {
        let Some(q) = self.queries.get(&id) else { return };
        if q.subs.iter().any(|s| s.found.is_none()) {
            return;
        }
        let q = self.queries.remove(&id).expect("present");
        let mut v6 = Vec::new();
        let mut v4 = Vec::new();
        let mut errors = Vec::new();
        for s in q.subs {
            match s.found.clone() {
                Some(Found::Addresses(a, _)) => {
                    for x in a {
                        if x.is_ipv6() { v6.push(x) } else { v4.push(x) }
                    }
                }
                Some(Found::NoData(_)) | Some(Found::NoName(_)) => errors.push(NameError::NotFound),
                Some(Found::Failed(e)) => errors.push(e),
                None => {}
            }
            self.close_sub(stack, s, Time(0));
        }
        let result = if v6.is_empty() && v4.is_empty() {
            // Prefer the most telling reason: a failure over "not found" only if no server said
            // the name doesn't exist.
            let e = if errors.contains(&NameError::NotFound) {
                NameError::NotFound
            } else {
                errors.first().copied().unwrap_or(NameError::NotFound)
            };
            Err(e)
        } else {
            // IPv6 first when this machine can reach beyond its link over it (RFC 6724's
            // rules, simplified); then the families alternate (RFC 8305, section 4).
            let (first, second) = if stack.has_ipv6_beyond_link() { (v6, v4) } else { (v4, v6) };
            let mut out = Vec::new();
            let (mut a, mut b) = (first.into_iter(), second.into_iter());
            loop {
                match (a.next(), b.next()) {
                    (None, None) => break,
                    (x, y) => out.extend(x.into_iter().chain(y)),
                }
            }
            Ok(out)
        };
        self.done.push_back((id, result));
    }

    fn close_sub(&mut self, stack: &mut Stack, s: Sub, now: Time) {
        if let Some(sock) = s.socket {
            stack.udp_close(sock);
            self.sockets.remove(&sock);
        }
        if let Some((t, _)) = s.tcp {
            self.tcps.remove(&t);
            stack.tcp_release(t, false, now);
        }
    }

    /// Runs the timers: questions not answered in time go to the next server, or give up.
    pub fn poll(&mut self, stack: &mut Stack, now: Time) -> Option<Time> {
        let due: Vec<(QueryId, usize)> = self
            .queries
            .iter()
            .flat_map(|(id, q)| {
                q.subs
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.found.is_none() && s.deadline.is_some_and(|d| d <= now))
                    .map(move |(i, _)| (*id, i))
            })
            .collect();
        for (id, i) in due {
            let tcp = self.queries.get_mut(&id).and_then(|q| q.subs[i].tcp.take());
            if let Some((t, _)) = tcp {
                self.tcps.remove(&t);
                stack.tcp_abort(t, now);
            }
            self.send(stack, id, i, now);
            self.check_done(stack, id);
        }
        // (Not of the halves already answered, whose time may be past.)
        let waiting = self.queries.values().flat_map(|q| &q.subs).filter(|s| s.found.is_none());
        waiting.map(|s| s.deadline).fold(None, earliest)
    }
}

/// How long "no such name" or "no such record" may be cached: the zone's SOA says, the smaller
/// of its own TTL and its MINIMUM field (RFC 2308, section 5). Without one, not at all.
fn negative_ttl(r: &dns::Response) -> u32 {
    r.authority
        .iter()
        .find_map(|a| match a.data {
            Data::Soa { minimum } => Some(minimum.min(a.ttl)),
            _ => None,
        })
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "dns_tests.rs"]
mod tests;
