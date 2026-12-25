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
//! And a name is asked for once however many ask for it at the same time: with many questions out
//! for one answer, a forger needs to match only any one of them (RFC 5452, section 5).
//!
//! **The cache** keeps answers for their lifetime, at most a day, "no such name" as long as
//! the zone says (RFC 2308), and a failure for a few seconds (RFC 9520), for at most
//! [`MAX_CACHE`] names, the least recently used going first. It belongs to the network it was
//! filled on: when an address, a link or the list of DNS servers changes it is emptied, since
//! names may mean something else there, and the last network's server may have been lying.
//!
//! Each name is asked for both IPv4 (A) and IPv6 (AAAA) addresses at once, and the result
//! interleaves the two, the preferred family first (RFC 6724, RFC 8305), for connecting.
//! Once one family's addresses are in, the other's are waited for only [`GRACE`]: some home
//! routers never answer questions about IPv6. An answer too long for UDP is asked again over
//! TCP (RFC 7766).

use crate::stack::{CardId, DnsServer, Event, SharedBuffers, Stack, TcpId, UdpId};
use crate::time::{Duration, Time, earliest};
use crate::wire::dns::{self, Data, Name, kind, rcode};
use crate::{IpAddr, Ipv4Addr, Ipv6Addr};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

/// The most names cached.
pub const MAX_CACHE: usize = 4096;
/// The longest an answer is kept (note 0038, section 4).
const MAX_TTL: u32 = 24 * 3600;
/// How long a failure is remembered, so that a name whose servers are out of order isn't asked
/// about again at once (RFC 9520 asks for at least a second, and at most five minutes).
const FAILURE_TTL: u32 = 5;
/// The most names being asked about.
pub const MAX_QUERIES: usize = 256;
/// The most lookups waiting for them, several of which may be for one name.
const MAX_ASKERS: usize = 4096;
/// The most lookups of one app's waiting at once, and how many of [`MAX_QUERIES`] apps leave for the
/// service itself: its time servers have names too.
const MAX_ASKERS_EACH: usize = 32;
const RESERVED_QUERIES: usize = 16;
/// How long the second family's answer is waited for once the first's is in. RFC 8305 suggests
/// 50 ms to start connecting; this answer is the only one the app gets, so it waits a little
/// longer for a distant server.
const GRACE: Duration = Duration::ms(250);
/// The DNS port.
const PORT: u16 = 53;
/// How many times a question is sent, in all, before giving up, with several servers (or once
/// to each, if there are more).
const ATTEMPTS: u32 = 4;
/// The same with one server, which may be asked no more than this (RFC 9520, section 3.1).
const ATTEMPTS_ONE_SERVER: u32 = 3;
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
    /// A failure, cached only for [`FAILURE_TTL`].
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
    /// The socket it was sent from, the ID, the server, our address and card it went from, and
    /// how many times it went.
    socket: Option<UdpId>,
    id: u16,
    server: Option<DnsServer>,
    from: Option<(IpAddr, CardId)>,
    attempts: u32,
    deadline: Option<Time>,
    /// Asked without EDNS, since a server didn't understand it.
    plain: bool,
    /// The TCP connection asking the same server again, its buffers, and what of the answer has
    /// come. There is at most one for each time the question is sent.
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
    /// The lookups waiting for it, and whose they are. Empty once they have been answered with one family's
    /// addresses: then only the other's answer is awaited, for the cache.
    askers: Vec<(QueryId, u64)>,
    /// When to answer with what there is.
    grace: Option<Time>,
    /// Which filling of the cache it belongs to ([`Resolver::forget`]).
    era: u32,
}

impl Query {
    /// Whether there is enough to answer with.
    fn ready(&self, now: Time) -> bool {
        self.complete() || self.grace.is_some_and(|g| g <= now)
    }

    fn complete(&self) -> bool {
        self.subs.iter().all(|s| s.found.is_some())
    }
}

/// The resolver.
#[derive(Default)]
pub struct Resolver {
    cache: BTreeMap<(Name, u16), CacheEntry>,
    uses: u64,
    /// The names being asked about, by the first lookup that asked.
    queries: BTreeMap<QueryId, Query>,
    sockets: BTreeMap<UdpId, QueryId>,
    tcps: BTreeMap<TcpId, QueryId>,
    done: VecDeque<(QueryId, Result<Vec<IpAddr>, NameError>)>,
    next: u32,
    /// The servers the cache was filled from, and how often it was emptied.
    servers: Vec<DnsServer>,
    era: u32,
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
        self.resolve_for(0, stack, name, now)
    }

    /// The same for `owner`, a number that tells one app from another (0 is the service itself):
    /// each may have only so many lookups waiting.
    pub fn resolve_for(
        &mut self,
        owner: u64,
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
        if lower == "onion" || lower.ends_with(".onion") {
            // Tor's names, which mean nothing to DNS; asking would tell its servers which hidden
            // service someone is after (RFC 7686, section 2).
            self.done.push_back((id, Err(NameError::NotFound)));
            return Ok(id);
        }
        let name = Name::parse(name).ok_or(NameError::BadName)?;
        self.check_servers(stack);
        let askers = || self.queries.values().flat_map(|q| &q.askers);
        let theirs = askers().filter(|a| a.1 == owner).count();
        if askers().count() >= MAX_ASKERS || owner != 0 && theirs >= MAX_ASKERS_EACH {
            return Err(NameError::TooMany);
        }
        let era = self.era;
        let same = self.queries.iter_mut().find(|(_, q)| q.name == name && q.era == era);
        if let Some((first, q)) = same {
            q.askers.push((id, owner));
            let first = *first;
            self.check_done(stack, first, now);
            return Ok(id);
        }
        let room = MAX_QUERIES - if owner == 0 { 0 } else { RESERVED_QUERIES };
        if self.queries.len() >= room {
            // One whose lookups are all answered can go; its late half is only for the cache.
            let spare = self.queries.iter().find(|(_, q)| q.askers.is_empty()).map(|(i, _)| *i);
            self.drop_query(stack, spare.ok_or(NameError::TooMany)?, now);
        }
        let mut q = Query {
            name: name.clone(),
            subs: Vec::new(),
            askers: alloc::vec![(id, owner)],
            grace: None,
            era: self.era,
        };
        for k in [kind::AAAA, kind::A] {
            let cached = self.cached(&name, k, now);
            q.subs.push(Sub {
                kind: k,
                socket: None,
                id: 0,
                server: None,
                from: None,
                attempts: 0,
                deadline: None,
                plain: false,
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
        self.check_done(stack, id, now);
        Ok(id)
    }

    /// The next finished lookup.
    pub fn finished(&mut self) -> Option<(QueryId, Result<Vec<IpAddr>, NameError>)> {
        self.done.pop_front()
    }

    /// Gives up on a lookup (the app went away).
    pub fn cancel(&mut self, stack: &mut Stack, id: QueryId, now: Time) {
        self.done.retain(|(d, _)| *d != id);
        self.cancel_where(stack, now, |a| a.0 == id);
    }

    /// Gives up on every lookup of `owner`'s (its app went away, or lost the network).
    pub fn cancel_owner(&mut self, stack: &mut Stack, owner: u64, now: Time) {
        self.cancel_where(stack, now, |a| a.1 == owner);
    }

    fn cancel_where(
        &mut self,
        stack: &mut Stack,
        now: Time,
        gone: impl Fn(&(QueryId, u64)) -> bool,
    ) {
        let mut unwanted = Vec::new();
        for (first, q) in self.queries.iter_mut().filter(|(_, q)| !q.askers.is_empty()) {
            q.askers.retain(|a| !gone(a));
            if q.askers.is_empty() {
                unwanted.push(*first);
            }
        }
        for first in unwanted {
            self.drop_query(stack, first, now);
        }
    }

    fn drop_query(&mut self, stack: &mut Stack, id: QueryId, now: Time) {
        if let Some(q) = self.queries.remove(&id) {
            for s in q.subs {
                self.close_sub(stack, s, now);
            }
        }
    }

    /// Empties the cache: this machine may be on another network now. Answers to questions
    /// already asked are still given to whoever asked, but not kept.
    fn forget(&mut self) {
        self.cache.clear();
        self.era = self.era.wrapping_add(1);
    }

    /// Empties the cache if the DNS servers have changed.
    fn check_servers(&mut self, stack: &Stack) {
        let servers = stack.dns_servers();
        if servers != self.servers {
            self.servers = servers;
            self.forget();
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
            Found::Failed(NameError::TimedOut | NameError::ServerFailed) => FAILURE_TTL,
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
        self.end_tcp(stack, id, i, now);
        let Some(q) = self.queries.get_mut(&id) else { return };
        let sub = &mut q.subs[i];
        if servers.is_empty() {
            sub.found = Some(Found::Failed(NameError::NoServers));
            return;
        }
        let most = match servers.len() {
            1 => ATTEMPTS_ONE_SERVER,
            n => ATTEMPTS.max(n as u32),
        };
        if sub.attempts >= most {
            let e = if sub.refused { NameError::ServerFailed } else { NameError::TimedOut };
            self.found(id, i, Found::Failed(e), now);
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
        dns::write_query(&mut msg, qid, &q.name, sub.kind, !sub.plain);
        // Where the answer must come back to (RFC 5452, section 9.1).
        sub.from = stack.source_for(server.0, server.1);
        let _ = stack.udp_send(socket, server.0, PORT, &msg, server.1, now);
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

    /// Sub-question `i` of `id` is settled: `found` goes in the cache, if the network is still
    /// the one it was asked on.
    fn found(&mut self, id: QueryId, i: usize, found: Found, now: Time) {
        let Some(q) = self.queries.get_mut(&id) else { return };
        let (name, k, era) = (q.name.clone(), q.subs[i].kind, q.era);
        q.subs[i].found = Some(found.clone());
        if era == self.era {
            self.store(&name, k, &found, now);
        }
    }

    /// Ends sub-question `i`'s TCP connection, if it has one, and forgets what came over it.
    fn end_tcp(&mut self, stack: &mut Stack, id: QueryId, i: usize, now: Time) {
        let Some(q) = self.queries.get_mut(&id) else { return };
        q.subs[i].tcp_pending.clear();
        if let Some((t, _)) = q.subs[i].tcp.take() {
            self.tcps.remove(&t);
            stack.tcp_abort(t, now);
        }
    }

    /// The server asked is no use: sub-question `i` goes to the next.
    fn next_server(&mut self, stack: &mut Stack, id: QueryId, i: usize, now: Time) {
        if let Some(q) = self.queries.get_mut(&id) {
            q.subs[i].refused = true;
        }
        self.send(stack, id, i, now);
        self.check_done(stack, id, now);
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
            Event::TcpConnected(t) => {
                let ours = self.tcps.contains_key(t);
                if ours {
                    stack.tcp_ready(*t, now);
                }
                ours
            }
            Event::TcpWritable(t) => self.tcps.contains_key(t),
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
                        self.next_server(stack, id, i, now);
                    }
                }
                true
            }
            Event::AddressesChanged(_) => {
                self.forget();
                // (Not only the resolver's.)
                false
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
        // Settled already (another answer to the same question, say).
        if sub.found.is_some() {
            return;
        }
        // From the server asked, from its DNS port.
        if Some(d.from) != sub.server.map(|s| s.0) || d.port != PORT {
            return;
        }
        // To the address asked from, on its card.
        if sub.from != Some((d.to, d.card)) {
            return;
        }
        if !sub.plain && dns::is_bare_refusal(&d.data, sub.id) {
            // It can't read the question: asked again without EDNS, no more than that.
            if let Some(q) = self.queries.get_mut(&id) {
                q.subs[i].plain = true;
            }
            return self.next_server(stack, id, i, now);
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
        // Once for each time the question is sent: whoever answers could say "too long" again
        // and again, each time for another connection and more time.
        if sub.tcp.is_some() || sub.found.is_some() {
            return;
        }
        let Some(server) = sub.server else { return };
        let mut msg = Vec::new();
        dns::write_query(&mut msg, sub.id, &q.name, sub.kind, !sub.plain);
        let b = SharedBuffers::new(msg.len() + 2, 64 * 1024 + 2);
        {
            let mut v = b.0.borrow_mut();
            v.write(&(msg.len() as u16).to_be_bytes());
            v.write(&msg);
        }
        match stack.tcp_connect(server.0, PORT, server.1, b.boxed(), now) {
            Ok(t) => {
                sub.tcp = Some((t, b));
                sub.deadline = Some(now + Duration::secs(5));
                self.tcps.insert(t, id);
            }
            Err(_) => self.next_server(stack, id, i, now),
        }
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
        if sub.found.is_some() {
            return;
        }
        sub.tcp_pending.extend_from_slice(&got);
        stack.tcp_ready(t, now);
        let p = &sub.tcp_pending;
        let want = (p.len() >= 2).then(|| 2 + usize::from(u16::from_be_bytes([p[0], p[1]])));
        let whole = want.is_some_and(|w| p.len() >= w);
        if !whole {
            // More to come, unless the server has finished or sent more than a message.
            if stack.tcp_peer_finished(t) || p.len() > 2 + 65535 {
                self.next_server(stack, id, i, now);
            }
            return;
        }
        let w = want.expect("whole");
        let r =
            dns::parse(&p[2..w]).ok().filter(|r| r.id == sub.id && r.question == (name, sub.kind));
        match r {
            Some(r) => self.take_response(stack, id, i, &r, now),
            None => self.next_server(stack, id, i, now),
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
            code => {
                // An old server that doesn't know EDNS says the question is malformed (RFC 6891,
                // section 7): from now on, ask in the old way.
                if let (rcode::FORMERR | rcode::NOTIMP, Some(q)) = (code, self.queries.get_mut(&id))
                {
                    q.subs[i].plain = true;
                }
                return self.next_server(stack, id, i, now);
            }
        };
        self.found(id, i, found, now);
        self.check_done(stack, id, now);
    }

    /// Answers a query's lookups if both halves are in, or one half with addresses and the
    /// other has been waited for long enough. The query itself goes once both are in.
    fn check_done(&mut self, stack: &mut Stack, id: QueryId, now: Time) {
        let Some(q) = self.queries.get_mut(&id) else { return };
        if q.grace.is_none() && q.subs.iter().any(|s| matches!(s.found, Some(Found::Addresses(..))))
        {
            q.grace = Some(now + GRACE);
        }
        if q.ready(now) {
            let result = answer(&q.subs, stack.has_ipv6_beyond_link());
            for (a, _) in core::mem::take(&mut q.askers) {
                self.done.push_back((a, result.clone()));
            }
        }
        if q.complete() {
            self.drop_query(stack, id, now);
        }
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
        self.check_servers(stack);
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
            self.send(stack, id, i, now);
            self.check_done(stack, id, now);
        }
        // Lookups that have waited long enough for the second half.
        let over = |q: &Query| !q.askers.is_empty() && q.grace.is_some_and(|g| g <= now);
        let ready: Vec<QueryId> =
            self.queries.iter().filter(|(_, q)| over(q)).map(|(id, _)| *id).collect();
        for id in ready {
            self.check_done(stack, id, now);
        }
        // (Not of the halves already answered, whose time may be past.)
        let waiting = self.queries.values().flat_map(|q| &q.subs).filter(|s| s.found.is_none());
        let next = waiting.map(|s| s.deadline).fold(None, earliest);
        let graces = self.queries.values().filter(|q| !q.askers.is_empty()).map(|q| q.grace);
        graces.fold(next, earliest)
    }
}

/// What a lookup answers, from what was found of each family so far.
fn answer(subs: &[Sub], ipv6_first: bool) -> Result<Vec<IpAddr>, NameError> {
    let mut v6 = Vec::new();
    let mut v4 = Vec::new();
    let mut failure = None;
    let mut no_name = false;
    for s in subs {
        match &s.found {
            Some(Found::Addresses(a, _)) => {
                for x in a {
                    if x.is_ipv6() { v6.push(*x) } else { v4.push(*x) }
                }
            }
            Some(Found::NoName(_)) => no_name = true,
            Some(Found::Failed(e)) => failure = failure.or(Some(*e)),
            Some(Found::NoData(_)) | None => {}
        }
    }
    if v6.is_empty() && v4.is_empty() {
        // "No such name" settles both families. "None of this kind" doesn't: if the other kind
        // couldn't be asked, that failure is the truth.
        let e = if no_name { None } else { failure };
        return Err(e.unwrap_or(NameError::NotFound));
    }
    // IPv6 first when this machine can reach beyond its link over it (RFC 6724's rules,
    // simplified); then the families alternate (RFC 8305, section 4).
    let (first, second) = if ipv6_first { (v6, v4) } else { (v4, v6) };
    let mut out = Vec::new();
    let (mut a, mut b) = (first.into_iter(), second.into_iter());
    loop {
        match (a.next(), b.next()) {
            (None, None) => return Ok(out),
            (x, y) => out.extend(x.into_iter().chain(y)),
        }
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
