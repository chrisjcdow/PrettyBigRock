// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Keeping the clock right (note 0038, section 8; note 0039, section 7): which time servers to
//! ask on whatever network the machine is on now, when to look them up, and when to try again.
//!
//! What the servers' answers add up to is `ntp`'s business, and agreeing on keys with those that
//! can prove their time is `nts`'s. This joins the two to the rest of the stack: DHCP's list, DNS,
//! and networks that come and go. The network service drives it as it drives the stack itself:
//! [`Timekeeper::poll`] when something is due, [`Timekeeper::handle`] and
//! [`Timekeeper::looked_up`] with what arrives, and [`Timekeeper::take_adjustment`] for what to do
//! to the clock. It lives here, not in the service, so that tests can run it for simulated
//! weeks on simulated networks (`timekeeper_tests.rs`).
//!
//! **Plain servers** are those DHCP names and the public pool's, always both. The pool's are what
//! puts a clock right that is years out: no certificate can be checked by such a clock, so nobody
//! can prove the time yet, and a step needs three plain servers that agree. DHCP seldom names three
//! that work. Of the pool's, some are taken of each family, since a machine often has an IPv6
//! address and no way to the IPv6 internet, or the other way round.

use crate::IpAddr;
use crate::dns::{NameError, QueryId, Resolver};
use crate::ntp::{Adjustment, Ntp};
use crate::nts::{Failure, Nts};
use crate::stack::{AddressState, Event, Stack};
use crate::time::{Duration, Time, earliest};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;

/// The public pool's name to ask: the one of its names that has IPv6 addresses too.
pub const POOL: &str = "2.pool.ntp.org";
/// How many of the pool's servers are used, of each family.
const POOL_SERVERS: usize = 4;
/// The most of DHCP's (there is room for sixteen in all).
const DHCP_SERVERS: usize = 8;
/// How often the pool is looked up again: its servers come and go.
const POOL_AGAIN: Duration = Duration::secs(24 * 3600);
/// How long to wait after a lookup that failed, or that found addresses of one family only (twice
/// as long each time after that).
const POOL_RETRY: Duration = Duration::secs(600);
/// The least time between lookups that worked, however often the DNS servers change: each brings
/// other servers, to be asked several times each.
const POOL_GAP: Duration = Duration::secs(3600);
/// The same if none of the DNS servers is one we had: this is another network.
const POOL_GAP_ELSEWHERE: Duration = Duration::secs(60);
/// How long plain servers wait, once there is a network, for those that give proof, before they
/// may step the clock themselves. (Longer than a server's first try takes, unless DNS is very slow
/// and its first address dead.)
const PROOF_FIRST: Duration = Duration::secs(20);

/// Something for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    /// This server agreed on keys: its time is proved.
    Keys(String),
    /// This one didn't.
    NoKeys(String, Failure),
    /// One no longer takes the keys it gave us; new ones are asked for.
    KeysLost,
}

/// What a lookup of ours is for.
enum Lookup {
    Pool,
    /// The proving server with this number.
    Proving(usize),
}

/// A network as far as this is concerned: its DNS servers, and our addresses.
type Network = (Vec<IpAddr>, Vec<IpAddr>);

/// Keeps the clock right.
pub struct Timekeeper {
    ntp: Ntp,
    nts: Nts,
    /// Until when plain servers wait for proof; `None` until there is a network.
    proof_first: Option<Time>,
    network: Network,
    dhcp: Vec<IpAddr>,
    pool: Vec<IpAddr>,
    pool_at: Option<Time>,
    /// When a lookup of the pool last worked, and how long to wait after half an answer.
    pool_found: Option<Time>,
    pool_wait: Duration,
    lookups: BTreeMap<QueryId, Lookup>,
    news: VecDeque<News>,
}

impl Timekeeper {
    /// With the servers of `nts` to prove the time, on a system built at `built_ns` (nanoseconds
    /// since 1970; no time before it is believed).
    pub fn new(nts: Nts, built_ns: i128) -> Timekeeper {
        let mut ntp = Ntp::default();
        ntp.built(built_ns);
        Timekeeper {
            ntp,
            nts,
            proof_first: None,
            network: Network::default(),
            dhcp: Vec::new(),
            pool: Vec::new(),
            pool_at: None,
            pool_found: None,
            pool_wait: POOL_RETRY,
            lookups: BTreeMap::new(),
            news: VecDeque::new(),
        }
    }

    /// Does what is due, given the wall clock's time; answers when to call again. Lookups it starts
    /// are in `resolver`, which must be polled after this.
    pub fn poll(
        &mut self,
        stack: &mut Stack,
        resolver: &mut Resolver,
        wall_ns: i128,
        now: Time,
    ) -> Option<Time> {
        if self.pool_at.is_some_and(|t| t <= now) {
            self.pool_at = Some(now + POOL_AGAIN);
            match resolver.resolve(stack, POOL, now) {
                Ok(q) => _ = self.lookups.insert(q, Lookup::Pool),
                Err(_) => self.pool_at = Some(now + POOL_RETRY),
            }
        }
        loop {
            let proving = self.poll_proving(stack, resolver, now);
            let asking = self.ntp.poll(stack, wall_ns, now);
            // Keys the NTP client has just found to be no use are to be asked for again; when, only
            // another turn can say.
            if !self.ntp.has_lost() {
                return [proving, asking, self.pool_at].into_iter().fold(None, earliest);
            }
        }
    }

    /// Moves key establishment along: keys lost, keys that worked, tries that are due, and keys
    /// agreed on. Answers when to come back.
    fn poll_proving(
        &mut self,
        stack: &mut Stack,
        resolver: &mut Resolver,
        now: Time,
    ) -> Option<Time> {
        while let Some(host) = self.ntp.take_lost() {
            self.news.push_back(News::KeysLost);
            self.nts.renew(host, now);
        }
        while let Some(host) = self.ntp.take_working() {
            self.nts.working(host);
        }
        self.nts.poll(stack, now);
        while let Some((host, name)) = self.nts.take_lookup() {
            match resolver.resolve(stack, &name, now) {
                Ok(q) => _ = self.lookups.insert(q, Lookup::Proving(host)),
                Err(_) => self.nts.looked_up(stack, host, &[], now),
            }
        }
        // (Again: a lookup that failed at once is to be tried later.)
        let due = self.nts.poll(stack, now);
        while let Some(agreed) = self.nts.take_agreed() {
            self.ntp.add_proved(stack, agreed, now);
        }
        while let Some((name, result)) = self.nts.take_news() {
            self.news.push_back(match result {
                Ok(()) => News::Keys(name),
                Err(why) => News::NoKeys(name, why),
            });
        }
        let wait = self.proof_first.filter(|t| *t > now && self.nts.first_tries());
        self.ntp.expect_proof(wait.is_some(), now);
        earliest(due, wait)
    }

    /// Takes an event from the stack; answers whether it was only for this.
    pub fn handle(&mut self, stack: &mut Stack, event: &Event, wall_ns: i128, now: Time) -> bool {
        if let Event::AddressesChanged(_) = event {
            self.network_changed(stack, now);
            return false;
        }
        self.ntp.handle(stack, event, wall_ns, now) || self.nts.handle(stack, event, now)
    }

    /// A card came, went, or has other addresses or servers to tell of.
    fn network_changed(&mut self, stack: &mut Stack, now: Time) {
        let cards = stack.cards_up();
        let mut addresses: Vec<IpAddr> = Vec::new();
        let mut dhcp: Vec<IpAddr> = Vec::new();
        for card in cards {
            addresses.extend(stack.ipv4(card).map(|c| IpAddr::V4(c.addr)));
            // (Not those still being checked, which nothing can be sent from yet.)
            let checked = |a: &&crate::stack::Ipv6Address| a.state != AddressState::Tentative;
            addresses.extend(stack.ipv6(card).iter().filter(checked).map(|a| IpAddr::V6(a.addr)));
            for a in stack.lease(card).iter().flat_map(|l| &l.ntp) {
                // (Two cards on one network are told of the same servers.)
                if !dhcp.contains(&IpAddr::V4(*a)) {
                    dhcp.push(IpAddr::V4(*a));
                }
            }
        }
        // (In order, so that being told of them in another order isn't a change.)
        let mut dns: Vec<IpAddr> = stack.dns_servers().into_iter().map(|s| s.0).collect();
        dns.sort_unstable();
        addresses.sort_unstable();
        let network = (dns, addresses);
        let elsewhere = !network.0.iter().any(|a| self.network.0.contains(a));
        let other_dns = network.0 != self.network.0;
        let changed = network != self.network;
        self.network = network;
        // Servers that couldn't be reached may be now. (Not without a DNS server to ask, and an
        // address to be answered at beyond this link: a try that is bound to fail would only
        // count as their first.)
        let (dns, addresses) = &self.network;
        if changed && !dns.is_empty() && addresses.iter().any(|a| !is_link_local(a)) {
            self.nts.retry(now);
            self.ntp.retry(stack, now);
            // Another network's pool servers are nearer, and its DNS may be the first that works.
            // (Not at every change of address: each lookup brings other servers to get to know.)
            if other_dns || self.pool.is_empty() {
                let gap = if elsewhere { POOL_GAP_ELSEWHERE } else { POOL_GAP };
                let soonest = self.pool_found.map_or(now, |t| (t + gap).max(now));
                self.pool_at = Some(self.pool_at.map_or(soonest, |t| t.min(soonest)));
                self.pool_wait = POOL_RETRY;
            }
            // (Counted from when they can be looked up, or the time would be over before they
            // were asked: a link's own IPv6 address comes well before any DNS server.)
            self.proof_first.get_or_insert(now + PROOF_FIRST);
        }
        // What DHCP names now, and only that: the last network's servers aren't this one's.
        if dhcp != self.dhcp {
            self.dhcp = dhcp;
            self.set_plain_servers(stack, now);
        }
    }

    fn set_plain_servers(&mut self, stack: &mut Stack, now: Time) {
        let mut servers: Vec<IpAddr> = self.dhcp.iter().copied().take(DHCP_SERVERS).collect();
        for v6 in [false, true] {
            let family = self.pool.iter().filter(|a| a.is_ipv6() == v6);
            servers.extend(family.filter(|a| !self.dhcp.contains(a)).take(POOL_SERVERS));
        }
        self.ntp.set_servers(stack, &servers, now);
    }

    /// Takes a finished lookup, if it was ours; answers whether it was.
    pub fn looked_up(
        &mut self,
        stack: &mut Stack,
        id: QueryId,
        found: &Result<Vec<IpAddr>, NameError>,
        now: Time,
    ) -> bool {
        match (self.lookups.remove(&id), found) {
            (None, _) => return false,
            (Some(Lookup::Pool), Ok(found)) => {
                self.pool_found = Some(now);
                // If one family is missing, its question may only have been lost. What we had of it
                // is kept, and the pool asked again before long.
                let has = |v6| found.iter().any(|a| a.is_ipv6() == v6);
                self.pool.retain(|a| !has(a.is_ipv6()));
                self.pool.extend(found);
                if !(has(false) && has(true)) {
                    self.pool_at = Some(now + self.pool_wait);
                    self.pool_wait = self.pool_wait.doubled(POOL_AGAIN);
                }
                self.set_plain_servers(stack, now);
            }
            (Some(Lookup::Pool), Err(_)) => self.pool_at = Some(now + POOL_RETRY),
            (Some(Lookup::Proving(host)), found) => {
                self.nts.looked_up(stack, host, found.as_deref().unwrap_or(&[]), now);
            }
        }
        true
    }

    /// What to do to the clock, if anything: to be done now, and then [`Timekeeper::poll`] called
    /// again with the clock as it is after it.
    pub fn take_adjustment(&mut self, now: Time) -> Option<Adjustment> {
        let a = self.ntp.take_adjustment()?;
        if a.step {
            // A certificate that looked expired, or not valid yet, may be good after all.
            self.nts.retry(now);
        }
        Some(a)
    }

    /// The next thing for the log.
    pub fn take_news(&mut self) -> Option<News> {
        self.news.pop_front()
    }
}

fn is_link_local(a: &IpAddr) -> bool {
    match a {
        IpAddr::V4(a) => a.is_link_local(),
        IpAddr::V6(a) => a.is_unicast_link_local(),
    }
}

#[cfg(test)]
#[path = "timekeeper_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "timekeeper_world_tests.rs"]
mod world;
