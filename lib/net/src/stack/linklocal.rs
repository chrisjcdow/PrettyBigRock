// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! IPv4 link-local addresses (RFC 3927, note 0038 section 3): when no DHCP server has answered
//! ten seconds after a link comes up, the card takes an address in 169.254.0.0/16 of its own
//! choosing, so two machines joined by a cable can still talk.
//!
//! The address is chosen at random from 169.254.1.0 to 169.254.254.255 (the first and last
//! 256 are reserved), the first choice seeded from the card's hardware address so a machine
//! tends to get the same one each time (RFC 3927, section 2.1). It is probed with ARP exactly as
//! DHCP's addresses are (RFC 5227's numbers) and announced twice; a conflict means another
//! choice, and after ten conflicts a minute's wait between tries. DHCP keeps trying meanwhile;
//! when it gives an address, that replaces this one.
//!
//! ARP messages from a link-local address are broadcast, replies too (RFC 3927, section 2.5),
//! since two machines can't otherwise find each other's addresses once one has moved.

use super::{CardId, Event, Ipv4Config, Stack};
use crate::Ipv4Addr;
use crate::time::{Duration, Time};
use pbr_crypto::sha2::Sha256;

/// How long DHCP has before a link-local address is taken.
const AFTER: Duration = Duration::secs(10);
/// RFC 5227's numbers, as for DHCP.
const PROBE_WAIT_MS: u64 = 1000;
const PROBE_NUM: u8 = 3;
const PROBE_MIN_MS: u64 = 1000;
const PROBE_MAX_MS: u64 = 2000;
const ANNOUNCE_WAIT: Duration = Duration::secs(2);
const ANNOUNCE_INTERVAL: Duration = Duration::secs(2);
/// After this many conflicts, wait [`RATE_LIMIT`] between tries (RFC 3927, section 2.2.1).
const MAX_CONFLICTS: u32 = 10;
const RATE_LIMIT: Duration = Duration::secs(60);
/// How soon a second conflict makes us give the address up (RFC 3927's DEFEND_INTERVAL).
const DEFEND_INTERVAL: Duration = Duration::secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Waiting to see if DHCP answers (until `deadline`), or switched off by a lease.
    Waiting,
    /// Probing `candidate`, `sent` probes so far.
    Probing { sent: u8 },
    /// Ours; announcements still to send.
    Bound { announcements: u8 },
}

/// One card's link-local state.
pub(super) struct LinkLocal {
    phase: Phase,
    deadline: Option<Time>,
    candidate: Ipv4Addr,
    conflicts: u32,
    defended: Option<Time>,
}

impl Default for LinkLocal {
    fn default() -> LinkLocal {
        LinkLocal {
            phase: Phase::Waiting,
            deadline: None,
            candidate: Ipv4Addr::UNSPECIFIED,
            conflicts: 0,
            defended: None,
        }
    }
}

impl LinkLocal {
    pub fn next_deadline(&self) -> Option<Time> {
        self.deadline
    }
}

/// Whether `a` is an IPv4 link-local address.
pub fn is_link_local(a: Ipv4Addr) -> bool {
    a.octets()[..2] == [169, 254]
}

impl Stack {
    /// The link came up: give DHCP ten seconds.
    pub(super) fn linklocal_start(&mut self, card: CardId, now: Time) {
        let ll = &mut self.card_mut(card).linklocal;
        *ll = LinkLocal { deadline: Some(now + AFTER), ..LinkLocal::default() };
    }

    /// DHCP gave an address, or the link went down: stand aside (keeping the conflict count).
    pub(super) fn linklocal_stop(&mut self, card: CardId) {
        let ll = &mut self.card_mut(card).linklocal;
        ll.phase = Phase::Waiting;
        ll.deadline = None;
    }

    /// The link went down: the address goes with it, to be checked again when the link is back
    /// (RFC 3927, section 2.2), as someone else may have it by then.
    pub(super) fn linklocal_down(&mut self, card: CardId) {
        if self.ipv4(card).is_some_and(|i| self.linklocal_holds(card, i.addr)) {
            self.set_ipv4(card, None);
        }
        self.linklocal_stop(card);
    }

    /// Whether `addr` is an address chosen here. (DHCP may hand out one of this range too.)
    pub(super) fn linklocal_holds(&self, card: CardId, addr: Ipv4Addr) -> bool {
        let ll = &self.card(card).linklocal;
        matches!(ll.phase, Phase::Bound { .. }) && ll.candidate == addr
    }

    /// DHCP lost its address: wait ten seconds again, then take one of our own.
    pub(super) fn linklocal_restart(&mut self, card: CardId, now: Time) {
        let ll = &mut self.card_mut(card).linklocal;
        ll.phase = Phase::Waiting;
        ll.deadline = Some(now + AFTER);
    }

    /// The address to try: the first seeded from the hardware address, later ones random.
    fn linklocal_choose(&mut self, card: CardId) -> Ipv4Addr {
        let n = if self.card(card).linklocal.conflicts == 0 {
            let d = Sha256::digest(&self.card(card).mac.0);
            u64::from(u16::from_be_bytes([d[0], d[1]]))
        } else {
            u64::from(self.rng.u16())
        };
        // 169.254.1.0 to 169.254.254.255: 254 times 256 addresses.
        let i = (n % (254 * 256)) as u32 + 256;
        Ipv4Addr::new(169, 254, (i >> 8) as u8, i as u8)
    }

    /// Runs every card's link-local timer.
    pub(super) fn poll_linklocal(&mut self, now: Time) {
        for i in 0..self.cards.len() {
            let card = CardId(i as u16);
            let due = self.card(card).linklocal.deadline.is_some_and(|d| d <= now);
            if due && self.card(card).up {
                self.linklocal_step(card, now);
            }
        }
    }

    fn linklocal_step(&mut self, card: CardId, now: Time) {
        let ll = &self.card(card).linklocal;
        match ll.phase {
            Phase::Waiting => {
                // DHCP got there first: nothing to do.
                if self.lease(card).is_some() {
                    self.card_mut(card).linklocal.deadline = None;
                    return;
                }
                let candidate = self.linklocal_choose(card);
                let wait = Duration::ms(self.rng.below(PROBE_WAIT_MS));
                let ll = &mut self.card_mut(card).linklocal;
                ll.candidate = candidate;
                ll.phase = Phase::Probing { sent: 0 };
                ll.deadline = Some(now + wait);
            }
            Phase::Probing { sent } if sent < PROBE_NUM => {
                let target = ll.candidate;
                self.arp_probe(card, target, Ipv4Addr::UNSPECIFIED);
                let wait = if sent + 1 < PROBE_NUM {
                    Duration::ms(PROBE_MIN_MS + self.rng.below(PROBE_MAX_MS - PROBE_MIN_MS + 1))
                } else {
                    ANNOUNCE_WAIT
                };
                let ll = &mut self.card_mut(card).linklocal;
                ll.phase = Phase::Probing { sent: sent + 1 };
                ll.deadline = Some(now + wait);
            }
            Phase::Probing { .. } => {
                if self.lease(card).is_some() {
                    self.linklocal_stop(card);
                    return;
                }
                // Nobody objected.
                let addr = ll.candidate;
                self.set_ipv4(card, Some(Ipv4Config { addr, prefix_len: 16, router: None }));
                self.events.push_back(Event::AddressesChanged(card));
                let ll = &mut self.card_mut(card).linklocal;
                ll.phase = Phase::Bound { announcements: 2 };
                ll.deadline = Some(now);
                self.linklocal_step(card, now);
            }
            Phase::Bound { announcements } if announcements > 0 => {
                let addr = ll.candidate;
                self.arp_probe(card, addr, addr);
                let ll = &mut self.card_mut(card).linklocal;
                ll.phase = Phase::Bound { announcements: announcements - 1 };
                ll.deadline = (announcements > 1).then_some(now + ANNOUNCE_INTERVAL);
            }
            Phase::Bound { .. } => self.card_mut(card).linklocal.deadline = None,
        }
    }

    /// An ARP message: a conflict with the address being probed means another choice (RFC
    /// 3927, section 2.2.1).
    pub(super) fn linklocal_arp(&mut self, card: CardId, a: &crate::wire::arp::Arp, now: Time) {
        let mac = self.card(card).mac;
        let ll = &self.card(card).linklocal;
        let Phase::Probing { .. } = ll.phase else { return };
        let candidate = ll.candidate;
        let conflict = a.sender_mac != mac
            && (a.sender_ip == candidate
                || (a.sender_ip.is_unspecified() && a.target_ip == candidate));
        if conflict {
            let ll = &mut self.card_mut(card).linklocal;
            ll.conflicts += 1;
            ll.phase = Phase::Waiting;
            let wait = if ll.conflicts >= MAX_CONFLICTS { RATE_LIMIT } else { Duration::ZERO };
            ll.deadline = Some(now + wait);
        }
    }

    /// Another machine claims our link-local address: defend it once; a second time within
    /// ten seconds, give it up and choose again (RFC 3927, section 2.5).
    pub(super) fn linklocal_defend(&mut self, card: CardId, now: Time) {
        let addr = self.card(card).linklocal.candidate;
        let recent = self.card(card).linklocal.defended.is_some_and(|t| now - t < DEFEND_INTERVAL);
        if recent {
            self.set_ipv4(card, None);
            self.events.push_back(Event::AddressesChanged(card));
            let ll = &mut self.card_mut(card).linklocal;
            ll.defended = None;
            ll.conflicts += 1;
            ll.phase = Phase::Waiting;
            let wait = if ll.conflicts >= MAX_CONFLICTS { RATE_LIMIT } else { Duration::ZERO };
            ll.deadline = Some(now + wait);
        } else {
            self.card_mut(card).linklocal.defended = Some(now);
            self.arp_probe(card, addr, addr);
        }
    }
}
