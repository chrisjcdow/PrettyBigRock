// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! IPv6 addresses the machine makes for itself (SLAAC, RFC 4862), router advertisements, and
//! the multicast groups it reports with MLD (RFC 3810).
//!
//! **Making addresses.** When a link comes up the card makes a link-local address (fe80::/64)
//! and, for each prefix routers announce as "autonomous", a *stable* address: the same each
//! time on the same network, but made from a per-machine secret by RFC 7217, so it doesn't give
//! away the card's hardware address and can't be followed from network to network. For
//! connections we make there is also a *temporary* address per prefix (RFC 8981), random, which
//! stops being preferred after at most a day and is replaced.
//!
//! **Checking first.** Every address starts *tentative*: we ask once whether anyone has it
//! (duplicate address detection, RFC 4862 section 5.4) and use it only if nobody says so within a
//! second. A stable address someone else has is made again with a counter bumped (RFC 7217
//! allows three tries); a temporary one is made afresh, also three times at most.
//!
//! **Lifetimes.** Each prefix says how long addresses under it stay preferred and valid. A
//! forged advertisement can't cut a valid lifetime below two hours (RFC 4862, section 5.5.3 e),
//! so a stranger can't take our addresses away by announcing lifetimes of zero.
//!
//! **Full tables.** Anyone on the link can announce prefixes and DNS servers by the dozen, for ever.
//! When a table is full, the newcomer takes the place of what is no longer preferred or was
//! announced longest ago: a real router repeats itself, so it always gets back in.
//!
//! **MLD.** Switches deliver multicast only to ports that asked, so the card reports the groups it
//! listens to (the solicited-node group of each address) when they change and when a router
//! asks.

use super::ip::ALL_NODES;
use super::{AddressState, CardId, Event, Ipv6Address, Stack, same_prefix_v6};
use crate::time::{Duration, Time, earliest};
use crate::wire::icmpv6::{self, RouterAdvertisement};
use crate::wire::{ethernet, ipv6, protocol};
use crate::{IpAddr, Ipv6Addr, Mac};
use alloc::vec::Vec;
use pbr_crypto::sha2::Sha256;

/// How long a check for duplicates waits for an objection (RetransTimer, RFC 4861).
const DAD_WAIT: Duration = Duration::secs(1);
/// The most a first check waits before starting, so machines powered on together don't all
/// ask at once (MAX_RTR_SOLICITATION_DELAY, RFC 4861).
const START_DELAY_MS: u64 = 1000;
/// Router solicitations: three, four seconds apart (RFC 4861, section 10), and then ever less often,
/// each wait twice the last up to an hour (RFC 7559): a router that starts after us, or whose
/// answer was lost, might not speak by itself for half an hour.
const SOLICITATIONS: u8 = 3;
const SOLICITATION_INTERVAL: Duration = Duration::secs(4);
const SOLICITATION_MOST: Duration = Duration::secs(3600);
/// Tries at a stable address before giving up on a prefix (RFC 7217's IDGEN_RETRIES).
const STABLE_TRIES: u8 = 3;
/// The same for a temporary one (RFC 8981's TEMP_IDGEN_RETRIES).
const TEMP_TRIES: u8 = 3;
/// The most temporary addresses under one prefix. Each lasts 48 hours, and is replaced after 14.4 at
/// the soonest (a day less the largest random part), so an ordinary network can need four at once.
const MAX_TEMPORARIES: usize = 4;
/// The two hours of RFC 4862, section 5.5.3 (e).
const TWO_HOURS: Duration = Duration::secs(2 * 3600);
/// RFC 8981's limits for temporary addresses: preferred for at most a day (less a random
/// part, so machines don't all change together), valid for at most two.
const TEMP_PREFERRED: Duration = Duration::secs(24 * 3600);
const TEMP_VALID: Duration = Duration::secs(2 * 24 * 3600);
/// The smallest hop limit believed from a router: with a forged one of 1, nothing we send would
/// get past the first router.
const MIN_HOP_LIMIT: u8 = 32;
/// How long MLD's first version is spoken after a query in it (RFC 3810, section 9.12: twice the
/// usual time between queries, and the ten seconds an answer may take).
const MLD1_FOR: Duration = Duration::secs(2 * 125 + 10);
/// How long before a temporary address stops being preferred to make its successor
/// (RFC 8981's REGEN_ADVANCE).
const REGEN_ADVANCE: Duration = Duration::secs(5);
/// The most prefixes and DNS servers kept a card (note 0038, section 7).
const MAX_PREFIXES: usize = 16;
const MAX_DNS: usize = 8;
/// The most addresses made on one card: a stable one and a temporary one for each prefix, and
/// temporary ones still valid from before. (Each is in a multicast group of its own, and a report
/// of more than about seventy groups doesn't fit in a frame.)
const MAX_ADDRESSES: usize = 64;

/// What we know about one of our addresses beyond [`Ipv6Address`].
#[derive(Clone, Debug)]
struct Info {
    addr: Ipv6Addr,
    /// `None`: for ever.
    valid_until: Option<Time>,
    preferred_until: Option<Time>,
    /// While tentative: when the check ends (or starts, if `asked` is false).
    dad_at: Option<Time>,
    asked: bool,
    /// Which try at this address this is (for a stable one, RFC 7217's DAD_Counter).
    tries: u8,
    /// The prefix it was made under (fe80:: for the link-local address).
    prefix: Ipv6Addr,
    temporary: bool,
    /// When it was made.
    made: Time,
    /// For a temporary address, the longest it may be preferred, whatever its prefix's
    /// lifetime: a random time under a day from when it was made.
    preferred_limit: Time,
    /// A successor was made for this temporary address.
    succeeded: bool,
}

/// A prefix routers announced.
#[derive(Clone, Debug)]
struct Prefix {
    prefix: Ipv6Addr,
    len: u8,
    /// Machines under it are on this link, until then. (Each use of a prefix has its own flag in an
    /// advertisement, and only one with the flag set says anything about it.)
    on_link: bool,
    on_link_until: Option<Time>,
    /// We may make addresses under it, for these lifetimes.
    autonomous: bool,
    valid_until: Option<Time>,
    preferred_until: Option<Time>,
    /// When a router last announced it.
    heard: Time,
    /// The routers that announced it.
    routers: Vec<Ipv6Addr>,
}

impl Prefix {
    /// When nothing is left of it (`None`: never).
    fn ends(&self) -> Option<Time> {
        match (self.on_link, self.autonomous) {
            (true, false) => self.on_link_until,
            (false, true) => self.valid_until,
            (true, true) => self.on_link_until.and_then(|a| self.valid_until.map(|b| a.max(b))),
            (false, false) => Some(Time(0)),
        }
    }
}

/// The two-hour rule (RFC 4862, section 5.5.3 e): the valid lifetime an address goes on with, having
/// `until`, when an advertisement says `said` (`None` in either: for ever).
fn two_hour_rule(until: Option<Time>, said: Option<Time>, now: Time) -> Option<Time> {
    let two_hours = now + TWO_HOURS;
    match (until, said) {
        (_, None) => None,
        (_, Some(s)) if s > two_hours => said,
        (Some(u), Some(s)) if s > u => said,
        (Some(u), _) if u <= two_hours => until,
        _ => Some(two_hours),
    }
}

/// One card's SLAAC state.
#[derive(Default)]
pub(super) struct Slaac {
    infos: Vec<Info>,
    prefixes: Vec<Prefix>,
    /// DNS servers from router advertisements, and until when.
    pub dns: Vec<(Ipv6Addr, Option<Time>)>,
    /// Router solicitations sent, and when the next is due.
    solicitations: u8,
    solicit_at: Option<Time>,
    /// A router advertisement has arrived since the link came up.
    heard_router: bool,
    /// When to send an MLD report, and how many more unsolicited ones.
    report_at: Option<Time>,
    reports_left: u8,
    /// Until when to speak MLD's first version.
    mld1_until: Option<Time>,
    /// The hop limit and MTU routers asked for.
    pub hop_limit: Option<u8>,
    pub mtu: Option<usize>,
}

impl Slaac {
    /// When a timer is next due. Lifetimes already past (an address already deprecated, a
    /// successor already made) are left out, or the stack would be called again at once.
    pub fn next_deadline(&self, now: Time) -> Option<Time> {
        let future = |t: Option<Time>| t.filter(|t| *t > now);
        let mut next = earliest(self.solicit_at, self.report_at);
        for i in &self.infos {
            next = earliest(next, i.dad_at);
            next = earliest(next, future(i.valid_until));
            next = earliest(next, future(i.preferred_until));
            if i.temporary && !i.succeeded {
                let regen = i.preferred_until.map(|p| Time(p.0.saturating_sub(REGEN_ADVANCE.0)));
                next = earliest(next, regen.map(|t| t.max(now)));
            }
        }
        for p in &self.prefixes {
            for (is, until) in [(p.on_link, p.on_link_until), (p.autonomous, p.valid_until)] {
                next = earliest(next, future(until.filter(|_| is)));
            }
        }
        for (_, until) in &self.dns {
            next = earliest(next, future(*until));
        }
        next
    }

    /// The valid lifetime of one of our addresses (for tests): `None` if it isn't ours,
    /// `Some(None)` if it lasts for ever.
    #[cfg(test)]
    pub fn valid_until(&self, a: Ipv6Addr) -> Option<Option<Time>> {
        self.infos.iter().find(|i| i.addr == a).map(|i| i.valid_until)
    }

    /// Whether `a` is on the link through an announced prefix.
    pub fn on_link(&self, a: Ipv6Addr) -> bool {
        self.prefixes.iter().any(|p| p.on_link && same_prefix_v6(p.prefix, a, p.len))
    }

    /// Whether router `r` announced a prefix `a` is under.
    pub fn announced_by(&self, a: Ipv6Addr, r: Ipv6Addr) -> bool {
        let mut over = self.prefixes.iter().filter(|p| same_prefix_v6(p.prefix, a, p.len));
        over.any(|p| p.routers.contains(&r))
    }

    /// Whether router `r` announced any prefix.
    pub fn announces(&self, r: Ipv6Addr) -> bool {
        self.prefixes.iter().any(|p| p.routers.contains(&r))
    }

    /// Whether `a` is an address made here.
    pub fn made(&self, a: Ipv6Addr) -> bool {
        self.infos.iter().any(|i| i.addr == a)
    }
}

/// Whether an interface identifier is reserved (RFC 5453): all zeros (the subnet-router
/// anycast address) or the top range kept for anycast.
fn reserved(iid: u64) -> bool {
    iid == 0 || iid >= 0xfdff_ffff_ffff_ff80
}

fn join(prefix: Ipv6Addr, iid: u64) -> Ipv6Addr {
    Ipv6Addr::from((u128::from(prefix) & !0xffff_ffff_ffff_ffffu128) | u128::from(iid))
}

impl Stack {
    /// Sets the per-machine secret stable addresses are made from (note 0038, section 3: kept in
    /// `/System/network/secret`, so they stay the same from one start to the next). Without it,
    /// one random for this start is used.
    ///
    /// It is given when the system volume can be read, which may be after a card's link has come
    /// up: a card whose addresses were made from another secret makes its IPv6 addresses again,
    /// as if its link had gone down and come back (its IPv4 address stays). That happens
    /// moments after the system starts, before anything is connected over them.
    pub fn set_stable_secret(&mut self, secret: [u8; 32], now: Time) {
        if secret == self.stable_secret {
            return;
        }
        self.stable_secret = secret;
        for i in 0..self.cards.len() {
            let card = CardId(i as u16);
            if self.card(card).up {
                self.slaac_stop(card);
                self.slaac_start(card, now);
                self.events.push_back(Event::AddressesChanged(card));
            }
        }
    }

    /// RFC 7217's identifier for `prefix` on `card`, try `tries`: the first 64 bits of
    /// SHA-256 over the prefix, the card's hardware address, the try and the secret.
    fn stable_iid(&self, card: CardId, prefix: Ipv6Addr, tries: u8) -> u64 {
        let mut h = Sha256::new();
        h.update(&prefix.octets()[..8]);
        h.update(&self.card(card).mac.0);
        h.update(&[tries]);
        h.update(&self.stable_secret);
        let d = h.finish();
        u64::from_be_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]])
    }

    /// The link came up: make the link-local address and start soliciting routers.
    pub(super) fn slaac_start(&mut self, card: CardId, now: Time) {
        let ll = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0);
        self.slaac_make_stable(card, ll, 0, None, None, now);
        let s = &mut self.card_mut(card).slaac;
        s.solicitations = 0;
        s.heard_router = false;
    }

    /// The link went down: forget the addresses and what routers said (they are made again
    /// when it comes back, the stable ones the same).
    pub(super) fn slaac_stop(&mut self, card: CardId) {
        let c = self.card_mut(card);
        c.slaac = Slaac::default();
        c.ipv6.clear();
        c.routers_v6.clear();
    }

    /// Makes a stable address under `prefix` (try `tries`) and starts checking it.
    fn slaac_make_stable(
        &mut self,
        card: CardId,
        prefix: Ipv6Addr,
        tries: u8,
        valid_until: Option<Time>,
        preferred_until: Option<Time>,
        now: Time,
    ) {
        let mut tries = tries;
        let iid = loop {
            let iid = self.stable_iid(card, prefix, tries);
            if !reserved(iid) {
                break iid;
            }
            tries += 1;
        };
        let info = Info {
            addr: join(prefix, iid),
            valid_until,
            preferred_until,
            dad_at: None,
            asked: false,
            tries,
            prefix,
            temporary: false,
            made: now,
            preferred_limit: now,
            succeeded: false,
        };
        self.slaac_add(card, info, now);
    }

    /// Makes a temporary address under `p` (RFC 8981, section 3.4), unless it would be due for
    /// replacing at once (item 5): anyone on the network can say that a prefix is preferred for only
    /// a few seconds more, and each address made then would be followed by another, without end.
    /// Nor is one made beyond [`MAX_TEMPORARIES`]. `tries` counts those made before it that a
    /// neighbour said it had.
    fn slaac_make_temporary(&mut self, card: CardId, p: &Prefix, tries: u8, now: Time) {
        if p.preferred_until.is_some_and(|t| t <= now + REGEN_ADVANCE) {
            return;
        }
        let infos = &self.card(card).slaac.infos;
        if infos.iter().filter(|i| i.temporary && i.prefix == p.prefix).count() >= MAX_TEMPORARIES {
            self.limit(super::Limit::Addresses);
            return;
        }
        let iid = loop {
            let iid = self.rng.u64();
            if !reserved(iid) {
                break iid;
            }
        };
        // Preferred for a day less a random part of up to 0.4 of it (DESYNC_FACTOR), so
        // machines that started together don't all change at once.
        let desync = Duration(self.rng.below(TEMP_PREFERRED.0 * 2 / 5));
        let preferred_limit = now + Duration(TEMP_PREFERRED.0 - desync.0);
        let preferred_until =
            Some(p.preferred_until.map_or(preferred_limit, |t| t.min(preferred_limit)));
        let valid_until = Some(p.valid_until.map_or(now + TEMP_VALID, |t| t.min(now + TEMP_VALID)));
        let info = Info {
            addr: join(p.prefix, iid),
            valid_until,
            preferred_until,
            dad_at: None,
            asked: false,
            tries,
            prefix: p.prefix,
            temporary: true,
            made: now,
            preferred_limit,
            succeeded: false,
        };
        self.slaac_add(card, info, now);
    }

    /// Adds `info`'s address as tentative and schedules its check after a random short wait.
    fn slaac_add(&mut self, card: CardId, mut info: Info, now: Time) {
        let wait = Duration::ms(self.rng.below(START_DELAY_MS));
        info.dad_at = Some(now + wait);
        let c = self.card_mut(card);
        if c.slaac.infos.len() >= MAX_ADDRESSES {
            // Room is made by one that is no longer preferred: a temporary one if there is any, and
            // the oldest.
            let s = &c.slaac;
            let old = |i: &&Info| {
                i.preferred_until.is_some_and(|t| t <= now) && !icmpv6::is_link_local(i.addr)
            };
            let victim = s.infos.iter().filter(old).min_by_key(|i| (!i.temporary, i.made));
            let victim = victim.map(|i| i.addr);
            if let Some(a) = victim {
                c.slaac.infos.retain(|i| i.addr != a);
                c.ipv6.retain(|x| x.addr != a);
            }
            self.limit(super::Limit::Addresses);
            if victim.is_none() {
                return;
            }
        }
        let c = self.card_mut(card);
        c.ipv6.retain(|a| a.addr != info.addr);
        c.slaac.infos.retain(|i| i.addr != info.addr);
        c.ipv6.push(Ipv6Address {
            addr: info.addr,
            prefix_len: 64,
            state: AddressState::Tentative,
            temporary: info.temporary,
        });
        c.slaac.infos.push(info);
        // The address's solicited-node group is new: report it (before asking, RFC 4862
        // section 5.4.2), and have the card let it in, which the service does at this event.
        self.mld_changed(card, now);
        self.events.push_back(Event::AddressesChanged(card));
    }

    /// Someone else has `addr`, which we were checking (RFC 4862, section 5.4.5).
    pub(super) fn slaac_duplicate(&mut self, card: CardId, addr: Ipv6Addr, now: Time) {
        let c = self.card_mut(card);
        let Some(at) = c.slaac.infos.iter().position(|i| i.addr == addr) else { return };
        let info = c.slaac.infos.remove(at);
        c.ipv6.retain(|a| a.addr != addr);
        if info.temporary {
            let prefix =
                c.slaac.prefixes.iter().find(|p| p.prefix == info.prefix && p.autonomous).cloned();
            if let Some(p) = prefix
                && info.tries + 1 < TEMP_TRIES
            {
                self.slaac_make_temporary(card, &p, info.tries + 1, now);
            }
        } else if info.tries + 1 < STABLE_TRIES {
            self.slaac_make_stable(
                card,
                info.prefix,
                info.tries + 1,
                info.valid_until,
                info.preferred_until,
                now,
            );
        }
        self.events.push_back(Event::AddressesChanged(card));
    }

    /// Whether `addr` is one of `card`'s addresses still being checked.
    pub(super) fn is_tentative(&self, card: CardId, addr: Ipv6Addr) -> bool {
        self.card(card).ipv6.iter().any(|a| a.addr == addr && a.state == AddressState::Tentative)
    }

    /// Takes in a router advertisement from `router` (RFC 4861 section 6.3.4, RFC 4862 section
    /// 5.5.3, RFC 8106 section 5.3).
    pub(super) fn slaac_advertisement(
        &mut self,
        card: CardId,
        router: Ipv6Addr,
        ra: &RouterAdvertisement,
        now: Time,
    ) {
        let card_mtu = self.card(card).mtu;
        {
            let s = &mut self.card_mut(card).slaac;
            // (One that isn't a default router, such as a smart-home hub that announces only its own
            // devices' prefix, doesn't end the search for one: RFC 4861, section 6.3.7.)
            if ra.router_lifetime != 0 {
                s.heard_router = true;
                s.solicit_at = None;
            }
            if ra.hop_limit >= MIN_HOP_LIMIT {
                s.hop_limit = Some(ra.hop_limit);
            }
            if let Some(m) = ra.mtu {
                let m = m as usize;
                if (ipv6::MIN_MTU..=card_mtu).contains(&m) {
                    s.mtu = Some(m);
                }
            }
        }
        if ra.router_lifetime == 0 {
            self.card_mut(card).routers_v6.retain(|(r, _)| *r != router);
        } else {
            let until = now + Duration::secs(u64::from(ra.router_lifetime));
            self.add_ipv6_router(card, router, until);
        }
        if ra.reachable_ms != 0 {
            let base = u64::from(ra.reachable_ms).min(3_600_000) * 1_000_000;
            let r = Duration(base / 2 + self.rng.below(base.max(1)));
            self.card_mut(card).neighbours.reachable_for(r);
        }
        if let Some(mac) = ra.source_mac {
            self.neighbour_says(card, router.into(), Some(mac), false, true, now);
        }
        for p in &ra.prefixes {
            self.slaac_prefix(card, router, p, now);
        }
        let mut dns_changed = false;
        for (server, lifetime) in &ra.dns_servers {
            if server.is_unspecified() || server.is_loopback() || server.is_multicast() {
                continue;
            }
            let s = &mut self.card_mut(card).slaac;
            let known = s.dns.iter().position(|(a, _)| a == server);
            let until = (*lifetime != u32::MAX).then(|| now + Duration::secs(u64::from(*lifetime)));
            match known {
                Some(i) if *lifetime == 0 => _ = s.dns.remove(i),
                Some(i) => {
                    s.dns[i].1 = until;
                    continue;
                }
                None if *lifetime == 0 => continue,
                None => {
                    if s.dns.len() >= MAX_DNS {
                        // The one that would go first (RFC 8106, section 5.3.1).
                        let ends = |t: Option<Time>| t.unwrap_or(Time(u64::MAX));
                        let first = s.dns.iter().enumerate().min_by_key(|(_, (_, t))| ends(*t));
                        let first = first.map_or(0, |(i, _)| i);
                        s.dns.remove(first);
                    }
                    s.dns.push((*server, until));
                }
            }
            dns_changed = true;
        }
        if dns_changed {
            self.events.push_back(Event::AddressesChanged(card));
        }
    }

    fn slaac_prefix(&mut self, card: CardId, router: Ipv6Addr, p: &icmpv6::Prefix, now: Time) {
        // RFC 4862, section 5.5.3: link-local prefixes and preferred > valid are ignored. So are
        // those no machine can have an address under: groups, and the one `::` and `::1` are in.
        let reserved = p.prefix.is_multicast() || p.prefix.octets()[0] == 0;
        if icmpv6::is_link_local(p.prefix) || reserved || p.preferred > p.valid || p.len > 128 {
            return;
        }
        let at = |s: u32| (s != u32::MAX).then(|| now + Duration::secs(u64::from(s)));
        let prefix =
            Ipv6Addr::from(u128::from(p.prefix) & (u128::MAX << (128 - u32::from(p.len.max(1)))));
        let s = &mut self.card_mut(card).slaac;
        let known = s.prefixes.iter().position(|q| q.prefix == prefix && q.len == p.len);
        let i = match known {
            Some(i) => i,
            None if p.valid == 0 || !(p.on_link || p.autonomous) => return,
            None => {
                if s.prefixes.len() >= MAX_PREFIXES {
                    let stale = |q: &Prefix| q.preferred_until.is_none_or(|t| t > now);
                    let oldest =
                        s.prefixes.iter().enumerate().min_by_key(|(_, q)| (stale(q), q.heard));
                    let oldest = oldest.map_or(0, |(i, _)| i);
                    s.prefixes.remove(oldest);
                }
                s.prefixes.push(Prefix {
                    prefix,
                    len: p.len,
                    on_link: false,
                    on_link_until: None,
                    autonomous: false,
                    valid_until: at(p.valid),
                    preferred_until: at(p.preferred),
                    heard: now,
                    routers: Vec::new(),
                });
                s.prefixes.len() - 1
            }
        };
        let q = &mut s.prefixes[i];
        q.heard = now;
        if !q.routers.contains(&router) {
            if q.routers.len() >= super::MAX_ROUTERS {
                q.routers.remove(0);
            }
            q.routers.push(router);
        }
        if p.on_link {
            // (No two hours here: RFC 4861, section 6.3.4, takes it at its word.)
            q.on_link = p.valid != 0;
            q.on_link_until = at(p.valid);
        }
        if p.autonomous {
            let known = q.autonomous;
            q.autonomous = true;
            q.preferred_until = at(p.preferred);
            q.valid_until =
                if known { two_hour_rule(q.valid_until, at(p.valid), now) } else { at(p.valid) };
        }
        let prefix_info = q.clone();
        // Addresses only under 64-bit prefixes: the identifier takes the other 64 bits.
        if !p.autonomous || p.len != 64 {
            return;
        }
        let mut have_stable = false;
        let mut have_temporary = false;
        for i in s.infos.iter_mut().filter(|i| i.prefix == prefix) {
            if i.temporary {
                // A temporary address's lifetimes never go past its own limits.
                let most = i.made + TEMP_VALID;
                let valid = two_hour_rule(i.valid_until, at(p.valid), now);
                i.valid_until = Some(valid.map_or(most, |t| t.min(most)));
                let most = i.preferred_limit;
                i.preferred_until = Some(at(p.preferred).map_or(most, |t| t.min(most)));
                if i.preferred_until.is_some_and(|t| t > now) {
                    have_temporary = true;
                }
                continue;
            }
            have_stable = true;
            i.preferred_until = at(p.preferred);
            i.valid_until = two_hour_rule(i.valid_until, at(p.valid), now);
        }
        // A temporary address that got no successor, as the prefix seemed about to go, is due one in
        // its time after all, now that the prefix stays.
        let mut temporaries: Vec<&mut Info> =
            s.infos.iter_mut().filter(|i| i.temporary && i.prefix == prefix).collect();
        if temporaries.iter().all(|i| i.succeeded)
            && let Some(newest) = temporaries.iter_mut().max_by_key(|i| i.made)
            && newest.preferred_until.is_some_and(|t| t > now + REGEN_ADVANCE)
        {
            newest.succeeded = false;
        }
        let valid = at(p.valid);
        let preferred = at(p.preferred);
        if !have_stable && p.valid != 0 {
            self.slaac_make_stable(card, prefix, 0, valid, preferred, now);
        }
        if !have_temporary && p.preferred != 0 {
            self.slaac_make_temporary(card, &prefix_info, 0, now);
        }
        self.slaac_states(card, now);
    }

    /// Updates addresses' states from their lifetimes; reports changes.
    fn slaac_states(&mut self, card: CardId, now: Time) {
        let mut changed = false;
        let c = self.card_mut(card);
        let gone: Vec<Ipv6Addr> = c
            .slaac
            .infos
            .iter()
            .filter(|i| i.valid_until.is_some_and(|t| t <= now))
            .map(|i| i.addr)
            .collect();
        for a in &gone {
            c.slaac.infos.retain(|i| i.addr != *a);
            c.ipv6.retain(|x| x.addr != *a);
            changed = true;
        }
        for i in &c.slaac.infos {
            let Some(x) = c.ipv6.iter_mut().find(|x| x.addr == i.addr) else { continue };
            if x.state == AddressState::Tentative {
                continue;
            }
            let state = if i.preferred_until.is_some_and(|t| t <= now) {
                AddressState::Deprecated
            } else {
                AddressState::Preferred
            };
            if x.state != state {
                x.state = state;
                changed = true;
            }
        }
        if changed {
            self.events.push_back(Event::AddressesChanged(card));
            if !gone.is_empty() {
                self.mld_changed(card, now);
            }
        }
    }

    /// Runs the card's SLAAC timers.
    pub(super) fn poll_slaac(&mut self, now: Time) {
        for i in 0..self.cards.len() {
            let card = CardId(i as u16);
            if !self.card(card).up {
                continue;
            }
            self.slaac_dad(card, now);
            self.slaac_states(card, now);
            self.slaac_regenerate(card, now);
            self.slaac_solicit(card, now);
            self.mld_poll(card, now);
            let c = self.card_mut(card);
            for p in &mut c.slaac.prefixes {
                p.on_link &= p.on_link_until.is_none_or(|t| t > now);
                p.autonomous &= p.valid_until.is_none_or(|t| t > now);
            }
            c.slaac.prefixes.retain(|p| p.ends().is_none_or(|t| t > now));
            let servers = c.slaac.dns.len();
            c.slaac.dns.retain(|(_, t)| t.is_none_or(|t| t > now));
            let expired = c.slaac.dns.len() != servers;
            c.routers_v6.retain(|(_, t)| *t > now);
            if expired {
                self.events.push_back(Event::AddressesChanged(card));
            }
        }
    }

    /// Checks for duplicates: sends the question, or, a second later, takes the address.
    fn slaac_dad(&mut self, card: CardId, now: Time) {
        let due: Vec<(Ipv6Addr, bool)> = self
            .card(card)
            .slaac
            .infos
            .iter()
            .filter(|i| i.dad_at.is_some_and(|t| t <= now))
            .map(|i| (i.addr, i.asked))
            .collect();
        for (addr, asked) in due {
            if !asked {
                self.send_dad(card, addr);
                let c = self.card_mut(card);
                if let Some(i) = c.slaac.infos.iter_mut().find(|i| i.addr == addr) {
                    i.asked = true;
                    i.dad_at = Some(now + DAD_WAIT);
                }
                continue;
            }
            let c = self.card_mut(card);
            let Some(i) = c.slaac.infos.iter_mut().find(|i| i.addr == addr) else { continue };
            i.dad_at = None;
            let deprecated = i.preferred_until.is_some_and(|t| t <= now);
            let link_local = icmpv6::is_link_local(addr);
            if let Some(x) = c.ipv6.iter_mut().find(|x| x.addr == addr) {
                x.state =
                    if deprecated { AddressState::Deprecated } else { AddressState::Preferred };
            }
            self.events.push_back(Event::AddressesChanged(card));
            if link_local {
                // The groups were reported from `::` until now, which some switches and routers
                // don't take as a report: again, from an address (RFC 3590, section 4).
                self.mld_changed(card, now);
            }
            // With a link-local address, ask routers to announce themselves (after a random
            // wait of up to a second, RFC 4861 section 6.3.7).
            if link_local && !self.card(card).slaac.heard_router {
                let wait = Duration::ms(self.rng.below(START_DELAY_MS));
                self.card_mut(card).slaac.solicit_at = Some(now + wait);
            }
        }
    }

    /// Makes successors for temporary addresses about to stop being preferred (RFC 8981,
    /// section 3.4).
    fn slaac_regenerate(&mut self, card: CardId, now: Time) {
        let s = &self.card(card).slaac;
        let mut due: Vec<Ipv6Addr> = s
            .infos
            .iter()
            .filter(|i| i.temporary && !i.succeeded)
            .filter(|i| {
                i.preferred_until.is_some_and(|t| Time(t.0.saturating_sub(REGEN_ADVANCE.0)) <= now)
            })
            .map(|i| i.prefix)
            .collect();
        due.sort();
        due.dedup();
        for prefix in due {
            let p = self
                .card(card)
                .slaac
                .prefixes
                .iter()
                .find(|p| p.prefix == prefix && p.autonomous)
                .cloned();
            let c = self.card_mut(card);
            for i in c.slaac.infos.iter_mut().filter(|i| i.temporary && i.prefix == prefix) {
                i.succeeded = true;
            }
            if let Some(p) = p
                && p.preferred_until.is_none_or(|t| t > now)
            {
                self.slaac_make_temporary(card, &p, 0, now);
            }
        }
    }

    /// Sends router solicitations until a router answers.
    fn slaac_solicit(&mut self, card: CardId, now: Time) {
        let s = &self.card(card).slaac;
        if s.heard_router || s.solicit_at.is_none_or(|t| t > now) {
            return;
        }
        let sent = s.solicitations;
        let c = self.card(card);
        let mac = c.mac;
        let src = c
            .ipv6
            .iter()
            .find(|a| icmpv6::is_link_local(a.addr) && a.state != AddressState::Tentative)
            .map(|a| a.addr);
        let all_routers = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 2);
        let from = src.unwrap_or(Ipv6Addr::UNSPECIFIED);
        let len = icmpv6::router_solicitation_len(src.is_some());
        let mut f = self.buffer();
        ethernet::write_header(
            &mut f,
            Mac::for_ipv6_multicast(all_routers),
            mac,
            ethernet::ethertype::IPV6,
        );
        super::ip::write_nd_header(&mut f, from, all_routers, len);
        icmpv6::write_router_solicitation(&mut f, from, all_routers, src.map(|_| mac));
        self.queue(card, f);
        let s = &mut self.card_mut(card).slaac;
        s.solicitations = sent.saturating_add(1);
        let doublings = s.solicitations.saturating_sub(SOLICITATIONS - 1).min(10);
        let wait = Duration(SOLICITATION_INTERVAL.0 << doublings);
        s.solicit_at = Some(now + wait.min(SOLICITATION_MOST));
    }

    /// Sends the neighbour solicitation that checks `addr` is free: from `::`, to its
    /// solicited-node group.
    fn send_dad(&mut self, card: CardId, addr: Ipv6Addr) {
        let mac = self.card(card).mac;
        let dst = icmpv6::solicited_node(addr);
        let src = Ipv6Addr::UNSPECIFIED;
        let len = icmpv6::solicitation_len(false);
        let mut f = self.buffer();
        ethernet::write_header(
            &mut f,
            Mac::for_ipv6_multicast(dst),
            mac,
            ethernet::ethertype::IPV6,
        );
        super::ip::write_nd_header(&mut f, src, dst, len);
        icmpv6::write_solicitation(&mut f, src, dst, addr, None);
        self.queue(card, f);
    }

    // ---- MLD

    /// The groups to report: each address's solicited-node group (all-nodes is never
    /// reported, RFC 3810 section 6).
    fn mld_groups(&self, card: CardId) -> Vec<Ipv6Addr> {
        let mut g: Vec<Ipv6Addr> =
            self.card(card).ipv6.iter().map(|a| icmpv6::solicited_node(a.addr)).collect();
        g.sort();
        g.dedup();
        g.retain(|x| *x != ALL_NODES);
        g
    }

    /// The groups changed: report now and once more a second later (RFC 3810's robustness
    /// of two).
    fn mld_changed(&mut self, card: CardId, now: Time) {
        let s = &mut self.card_mut(card).slaac;
        s.reports_left = 2;
        s.report_at = Some(now);
        self.mld_poll(card, now);
    }

    /// A router asked which groups we're in: answer within a second.
    pub(super) fn mld_query(&mut self, card: CardId, version1: bool, now: Time) {
        let wait = Duration::ms(self.rng.below(1000));
        let s = &mut self.card_mut(card).slaac;
        if version1 {
            s.mld1_until = Some(now + MLD1_FOR);
        }
        if s.report_at.is_none() {
            s.reports_left = 1;
            s.report_at = Some(now + wait);
        }
    }

    /// Sends an MLD message of `len` bytes, which `write` appends, to the group `dst`.
    fn mld_send(
        &mut self,
        card: CardId,
        mac: Mac,
        src: Ipv6Addr,
        dst: Ipv6Addr,
        len: usize,
        write: impl FnOnce(&mut Vec<u8>),
    ) {
        let mut f = self.buffer();
        ethernet::write_header(
            &mut f,
            Mac::for_ipv6_multicast(dst),
            mac,
            ethernet::ethertype::IPV6,
        );
        let h = ipv6::Header {
            src,
            dst,
            next_header: protocol::ICMPV6,
            hop_limit: 1,
            payload_len: len,
            router_alert: true,
        };
        ipv6::write(&mut f, &h);
        write(&mut f);
        self.queue(card, f);
    }

    fn mld_poll(&mut self, card: CardId, now: Time) {
        let s = &self.card(card).slaac;
        if s.report_at.is_none_or(|t| t > now) {
            return;
        }
        let left = s.reports_left.saturating_sub(1);
        let groups = self.mld_groups(card);
        let c = self.card(card);
        let mac = c.mac;
        // From our link-local address, or `::` while it is still being checked (RFC 3810,
        // section 5.2.13).
        let src = c
            .ipv6
            .iter()
            .find(|a| icmpv6::is_link_local(a.addr) && a.state != AddressState::Tentative)
            .map_or(Ipv6Addr::UNSPECIFIED, |a| a.addr);
        if c.slaac.mld1_until.is_some_and(|t| t > now) {
            // The first version: a message for each group, to the group.
            for g in groups {
                self.mld_send(card, mac, src, g, icmpv6::MLD1_REPORT_LEN, |f| {
                    icmpv6::write_mld1_report(f, src, g)
                });
            }
        } else if !groups.is_empty() {
            let len = icmpv6::mld_report_len(groups.len());
            self.mld_send(card, mac, src, icmpv6::MLD_ROUTERS, len, |f| {
                icmpv6::write_mld_report(f, src, &groups)
            });
        }
        let s = &mut self.card_mut(card).slaac;
        s.reports_left = left;
        s.report_at = (left > 0).then(|| now + Duration::secs(1));
    }

    /// The DNS servers to ask: any set by hand, then what each card has learnt (DHCP's, then
    /// router advertisements').
    pub fn dns_servers(&self) -> Vec<super::DnsServer> {
        let mut out: Vec<super::DnsServer> = self.fixed_dns.iter().map(|a| (*a, None)).collect();
        for (i, c) in self.cards.iter().enumerate() {
            if !c.up {
                continue;
            }
            if let Some(l) = self.lease(CardId(i as u16)) {
                out.extend(l.dns.iter().map(|a| (IpAddr::V4(*a), None)));
            }
            out.extend(c.slaac.dns.iter().map(|(a, _)| {
                (IpAddr::V6(*a), icmpv6::is_link_local(*a).then_some(CardId(i as u16)))
            }));
        }
        out.dedup();
        out
    }
}
