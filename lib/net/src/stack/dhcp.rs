// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The DHCP client (RFC 2131), one per card, with RFC 5227's address conflict detection.
//!
//! When a card's link comes up the client broadcasts DISCOVER; it takes the first OFFER by
//! sending REQUEST, and on the server's ACK it checks with ARP that nobody else is using the
//! address (three *probes* sent from 0.0.0.0, a second or two apart). If someone answers it
//! declines the address and starts again after ten seconds; if not, the address is the card's,
//! announced twice by ARP so neighbours update their caches.
//!
//! A lease lasts as long as the server said. At half of it (T1) the client asks the same server
//! to renew; at seven eighths (T2) any server; when it ends without renewal, the address goes.
//! Messages that go unanswered are sent again after 4, 8, 16, 32 and then every 64 seconds, each
//! give or take a second (RFC 2131, section 4.1). When a link comes back while the lease is
//! still good, the client asks to keep the same address (INIT-REBOOT) before anything else.
//!
//! What the client sends follows RFC 7844's anonymity profile: see [`dhcp::write`].

use super::{CardId, Event, Ipv4Config, Stack};
use crate::checksum::pseudo;
use crate::time::{Duration, Time};
use crate::wire::{arp, dhcp, ethernet, ipv4, protocol, udp};
use crate::{Discard, Ipv4Addr, Mac};
use alloc::string::String;
use alloc::vec::Vec;

/// RFC 5227's numbers: wait up to a second, send three probes one to two seconds apart, wait
/// two seconds more for an answer, then announce twice, two seconds apart.
const PROBE_WAIT_MS: u64 = 1000;
const PROBE_NUM: u8 = 3;
const PROBE_MIN_MS: u64 = 1000;
const PROBE_MAX_MS: u64 = 2000;
const ANNOUNCE_WAIT: Duration = Duration::secs(2);
const ANNOUNCE_INTERVAL: Duration = Duration::secs(2);
/// How long to wait after declining an address (RFC 2131, section 3.1, says at least ten
/// seconds).
const AFTER_DECLINE: Duration = Duration::secs(10);
/// How often to ask for the offered address before starting again.
const REQUEST_TRIES: u32 = 4;
/// How often to ask to keep the address from before the link went down. The usual server that
/// won't say yes says nothing (RFC 2131, section 4.3.2), and until then the machine, moved to
/// another network, is trying to use the last one's address there.
const REBOOT_TRIES: u32 = 2;
/// The shortest lease believed: a server saying less would make us renew in a frenzy.
const MIN_LEASE: u32 = 60;
/// The soonest renewal believed, for the same reason: as for the shortest lease.
const MIN_RENEWAL: u32 = MIN_LEASE / 2;
/// After this many addresses in a row were found taken, wait [`RATE_LIMIT`] between tries (RFC
/// 5227, section 2.1.1): a neighbour may be claiming every one, and each costs the server's stock.
const MAX_CONFLICTS: u32 = 10;
const RATE_LIMIT: Duration = Duration::secs(60);

/// What the client knows from its lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    /// The address.
    pub addr: Ipv4Addr,
    /// The network's prefix length (from the subnet mask, or the address's old class).
    pub prefix_len: u8,
    /// The default router.
    pub router: Option<Ipv4Addr>,
    /// The server that gave it.
    pub server: Ipv4Addr,
    /// DNS servers.
    pub dns: Vec<Ipv4Addr>,
    /// NTP servers.
    pub ntp: Vec<Ipv4Addr>,
    /// The largest packet the network carries, if less than the card does.
    pub mtu: Option<usize>,
    /// The domain name.
    pub domain: Option<String>,
    /// When to renew, rebind, and when it ends (`None`: for ever).
    t1: Option<Time>,
    t2: Option<Time>,
    ends: Option<Time>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    /// The link is down.
    Idle,
    /// DISCOVER sent; waiting for an offer.
    Selecting,
    /// REQUEST sent for `offer`.
    Requesting { offer: dhcp::Reply, sent: Time },
    /// ACK received; probing with ARP before using the address. `probes` sent so far.
    Probing { ack: dhcp::Reply, sent: Time, probes: u8 },
    /// Ours; `announcements` still to send.
    Bound { announcements: u8 },
    /// Asking our server to renew.
    Renewing { sent: Time },
    /// Asking any server.
    Rebinding { sent: Time },
    /// After a reconnection: asking to keep `lease`'s address.
    Rebooting { sent: Time },
    /// Waiting before starting again: after declining an address, or being refused one again.
    Waiting,
}

/// One card's DHCP client.
pub(super) struct Client {
    phase: Phase,
    xid: u32,
    /// When the phase's timer runs out.
    deadline: Option<Time>,
    /// Messages sent in this phase (for backing off).
    tries: u32,
    lease: Option<Lease>,
    /// When we last defended our address against another machine claiming it.
    defended: Option<Time>,
    /// Refusals, and addresses found taken, since the last address we got.
    refusals: u32,
    conflicts: u32,
}

impl Default for Client {
    fn default() -> Client {
        Client {
            phase: Phase::Idle,
            xid: 0,
            deadline: None,
            tries: 0,
            lease: None,
            defended: None,
            refusals: 0,
            conflicts: 0,
        }
    }
}

/// How soon a second conflict makes us give the address up (RFC 5227's DEFEND_INTERVAL).
const DEFEND_INTERVAL: Duration = Duration::secs(10);

impl Client {
    pub fn next_deadline(&self) -> Option<Time> {
        self.deadline
    }

    /// Whether answers may come for an address that isn't the card's yet.
    pub fn asking(&self) -> bool {
        matches!(self.phase, Phase::Selecting | Phase::Requesting { .. } | Phase::Rebooting { .. })
    }

    pub fn lease(&self) -> Option<&Lease> {
        self.lease.as_ref().filter(|_| {
            matches!(
                self.phase,
                Phase::Bound { .. }
                    | Phase::Renewing { .. }
                    | Phase::Rebinding { .. }
                    | Phase::Rebooting { .. }
            )
        })
    }
}

impl Stack {
    /// The card's link came up: start (or resume) asking for an address.
    pub(super) fn dhcp_start(&mut self, card: CardId, now: Time) {
        let xid = self.rng.u32();
        let lease = self.card(card).dhcp.lease.as_ref();
        let rebooting = lease.is_some_and(|l| l.ends.is_none_or(|e| e > now));
        if !rebooting && lease.is_some() {
            // It ended while the link was down.
            self.dhcp_lose(card, now);
        }
        let c = &mut self.card_mut(card).dhcp;
        c.xid = xid;
        c.tries = 0;
        if rebooting {
            c.phase = Phase::Rebooting { sent: now };
            self.dhcp_send(card, dhcp::kind::REQUEST, now);
        } else {
            c.phase = Phase::Selecting;
            self.dhcp_send(card, dhcp::kind::DISCOVER, now);
        }
    }

    /// The link went down: stop (the lease is kept, for asking again when it comes back).
    pub(super) fn dhcp_stop(&mut self, card: CardId) {
        let c = &mut self.card_mut(card).dhcp;
        c.phase = Phase::Idle;
        c.deadline = None;
    }

    /// The time before sending again: 4, 8, 16, 32, then 64 seconds, give or take a second.
    fn dhcp_backoff(&mut self, tries: u32) -> Duration {
        let base = 4000u64 << tries.min(4);
        Duration::ms(base - 1000 + self.rng.below(2001))
    }

    /// Sends a client message of `kind` suited to the current phase, and sets the timer.
    fn dhcp_send(&mut self, card: CardId, kind: u8, now: Time) {
        let c = &self.card(card).dhcp;
        let mac = self.card(card).mac;
        let lease_addr = c.lease.as_ref().map(|l| l.addr);
        let lease_server = c.lease.as_ref().map(|l| l.server);
        let (ciaddr, requested, server, unicast_to) = match &c.phase {
            Phase::Selecting => (Ipv4Addr::UNSPECIFIED, None, None, None),
            Phase::Requesting { offer, .. } => {
                (Ipv4Addr::UNSPECIFIED, Some(offer.yiaddr), offer.server, None)
            }
            Phase::Probing { ack, .. } => {
                // Only a DECLINE is sent here.
                (Ipv4Addr::UNSPECIFIED, Some(ack.yiaddr), ack.server, None)
            }
            Phase::Rebooting { .. } => (Ipv4Addr::UNSPECIFIED, lease_addr, None, None),
            Phase::Renewing { .. } => {
                (lease_addr.unwrap_or(Ipv4Addr::UNSPECIFIED), None, None, lease_server)
            }
            Phase::Rebinding { .. } | Phase::Bound { .. } => {
                (lease_addr.unwrap_or(Ipv4Addr::UNSPECIFIED), None, None, None)
            }
            Phase::Idle | Phase::Waiting => return,
        };
        let msg = dhcp::Request { kind, xid: c.xid, mac, ciaddr, requested, server };
        let mut body = self.buffer();
        dhcp::write(&mut body, &msg);
        let len = udp::HEADER + body.len();
        if let Some(to) = unicast_to {
            // Renewing goes to the server, by the usual route, from our address.
            if let Ok(route) = self.route(to.into(), Some(card)) {
                let ps = pseudo(route.src, to.into(), protocol::UDP, len);
                let _ = self.send_ip(
                    &route,
                    to.into(),
                    protocol::UDP,
                    len,
                    |f| {
                        udp::write(f, dhcp::CLIENT_PORT, dhcp::SERVER_PORT, &body, ps);
                    },
                    now,
                );
            }
        } else {
            // Everything else is broadcast, from our address if we have one, else 0.0.0.0.
            let dst = Ipv4Addr::BROADCAST;
            let mut f = self.buffer();
            ethernet::write_header(&mut f, Mac::BROADCAST, mac, ethernet::ethertype::IPV4);
            let h = ipv4::Header {
                src: ciaddr,
                dst,
                protocol: protocol::UDP,
                ttl: ipv4::DEFAULT_TTL,
                ident: 0,
                dont_fragment: false,
                payload_len: len,
            };
            ipv4::write(&mut f, &h);
            let ps = pseudo(ciaddr.into(), dst.into(), protocol::UDP, len);
            udp::write(&mut f, dhcp::CLIENT_PORT, dhcp::SERVER_PORT, &body, ps);
            self.queue(card, f);
        }
        self.recycle(body);
        let tries = self.card(card).dhcp.tries;
        let wait = match &self.card(card).dhcp.phase {
            Phase::Renewing { .. } | Phase::Rebinding { .. } => {
                // Half the time left before the next stage, but at least a minute
                // (RFC 2131, section 4.4.5).
                let l = self.card(card).dhcp.lease.as_ref();
                let until = match self.card(card).dhcp.phase {
                    Phase::Renewing { .. } => l.and_then(|l| l.t2),
                    _ => l.and_then(|l| l.ends),
                };
                let left = until.map_or(Duration::secs(60), |u| u - now);
                Duration(left.0 / 2).max(Duration::secs(60)).min(left.max(Duration::ms(1)))
            }
            Phase::Rebooting { .. } => {
                // Not past the end of the lease, whose address is in use meanwhile.
                let ends = self.card(card).dhcp.lease.as_ref().and_then(|l| l.ends);
                let left = ends.map_or(Duration(u64::MAX), |e| e - now);
                self.dhcp_backoff(tries).min(left)
            }
            _ => self.dhcp_backoff(tries),
        };
        let c = &mut self.card_mut(card).dhcp;
        c.tries += 1;
        if kind != dhcp::kind::DECLINE {
            c.deadline = Some(now + wait);
        }
    }

    /// A message for the DHCP client arrived on `card`.
    pub(super) fn receive_dhcp(
        &mut self,
        card: CardId,
        payload: &[u8],
        now: Time,
    ) -> Result<(), Discard> {
        let mac = self.card(card).mac;
        let r = dhcp::parse(payload, mac)?;
        let c = &self.card(card).dhcp;
        if r.xid != c.xid {
            return Err(Discard::NotForUs);
        }
        match (c.phase.clone(), r.kind) {
            (Phase::Selecting, dhcp::kind::OFFER) => {
                if !dhcp::is_unicast(r.yiaddr) || r.server.is_none() {
                    return Err(Discard::Malformed);
                }
                let c = &mut self.card_mut(card).dhcp;
                c.phase = Phase::Requesting { offer: r, sent: now };
                c.tries = 0;
                self.dhcp_send(card, dhcp::kind::REQUEST, now);
                Ok(())
            }
            (Phase::Requesting { offer, sent }, dhcp::kind::ACK) => {
                if r.yiaddr != offer.yiaddr || r.lease.is_none() {
                    return Err(Discard::Malformed);
                }
                // Check nobody has the address before using it: wait up to a second, then probe.
                let wait = Duration::ms(self.rng.below(PROBE_WAIT_MS));
                let c = &mut self.card_mut(card).dhcp;
                c.phase = Phase::Probing { ack: r, sent, probes: 0 };
                c.deadline = Some(now + wait);
                Ok(())
            }
            (
                Phase::Rebooting { sent } | Phase::Renewing { sent } | Phase::Rebinding { sent },
                dhcp::kind::ACK,
            ) => {
                let same = c.lease.as_ref().is_some_and(|l| l.addr == r.yiaddr);
                if !same || r.lease.is_none() {
                    // A different address, or no lease: start again properly.
                    self.dhcp_lose(card, now);
                    self.dhcp_start(card, now);
                    return Ok(());
                }
                let announce = matches!(c.phase, Phase::Rebooting { .. });
                self.dhcp_bind(card, &r, sent, if announce { 2 } else { 0 }, now);
                Ok(())
            }
            (
                Phase::Requesting { .. }
                | Phase::Rebooting { .. }
                | Phase::Renewing { .. }
                | Phase::Rebinding { .. },
                dhcp::kind::NAK,
            ) => {
                // Only the server asked may refuse (or any, when rebinding or rebooting).
                let asked = match &c.phase {
                    Phase::Requesting { offer, .. } => offer.server,
                    Phase::Renewing { .. } => c.lease.as_ref().map(|l| l.server),
                    _ => None,
                };
                if asked.is_some() && r.server.is_some_and(|s| Some(s) != asked) {
                    return Err(Discard::NotForUs);
                }
                self.dhcp_lose(card, now);
                let refusals = self.card(card).dhcp.refusals;
                self.card_mut(card).dhcp.refusals = refusals + 1;
                if refusals == 0 {
                    // The usual reason is that the machine has moved to another network: ask for
                    // an address there at once.
                    self.dhcp_start(card, now);
                } else {
                    // A server that refuses what it offers would have us ask without end.
                    let wait = self.dhcp_backoff(refusals - 1);
                    self.dhcp_wait(card, now + wait);
                }
                Ok(())
            }
            _ => Err(Discard::Unsupported),
        }
    }

    /// Starts again at `at`.
    fn dhcp_wait(&mut self, card: CardId, at: Time) {
        let c = &mut self.card_mut(card).dhcp;
        c.phase = Phase::Waiting;
        c.deadline = Some(at);
    }

    /// Takes the lease in `r`, which began when the request was `sent`.
    fn dhcp_bind(
        &mut self,
        card: CardId,
        r: &dhcp::Reply,
        sent: Time,
        announcements: u8,
        now: Time,
    ) {
        let lease_s = r.lease.unwrap_or(u32::MAX);
        let (t1, t2, ends) = if lease_s == u32::MAX {
            (None, None, None)
        } else {
            let lease = lease_s.max(MIN_LEASE);
            // T1 and T2 as the server said, if sensible, else half and seven eighths.
            let t2 =
                r.rebinding.filter(|t| *t < lease && *t > MIN_RENEWAL).unwrap_or(lease / 8 * 7);
            let t1 = r.renewal.filter(|t| *t < t2 && *t >= MIN_RENEWAL);
            let t1 = t1.unwrap_or(if lease / 2 < t2 { lease / 2 } else { t2 / 2 });
            let at = |s: u32| Some(sent + Duration::secs(u64::from(s)));
            (at(t1), at(t2), at(lease))
        };
        let prefix_len = r.prefix_len.unwrap_or_else(|| classful(r.yiaddr));
        let server = r.server.unwrap_or_else(|| {
            self.card(card).dhcp.lease.as_ref().map_or(Ipv4Addr::UNSPECIFIED, |l| l.server)
        });
        let config = Ipv4Config { addr: r.yiaddr, prefix_len, router: None };
        // A router not on our network can't be reached directly: it is ignored. But with a mask of
        // 32 bits, as some clouds give, nothing is on our network, and the router is on the link
        // all the same.
        let direct = |g: &Ipv4Addr| config.on_link(*g) || prefix_len == 32 && dhcp::is_unicast(*g);
        let router = r.router.filter(|g| direct(g) && *g != r.yiaddr);
        let lease = Lease {
            addr: r.yiaddr,
            prefix_len,
            router,
            server,
            dns: r.dns.clone(),
            ntp: r.ntp.clone(),
            // (576 is what every IPv4 network must carry; less is a mistake.)
            mtu: r.mtu.map(usize::from).filter(|m| *m >= 576),
            domain: r.domain.clone(),
            t1,
            t2,
            ends,
        };
        // (Its time and DNS servers count as well: a renewal may name others.)
        let old = self.card(card).dhcp.lease.as_ref();
        let changed = self.ipv4(card) != Some(&Ipv4Config { router, ..config.clone() })
            || old.is_none_or(|l| (&l.ntp, &l.dns) != (&lease.ntp, &lease.dns));
        // A lease replaces any link-local address (RFC 3927, section 1.9).
        self.linklocal_stop(card);
        self.set_ipv4(card, Some(Ipv4Config { router, ..config }));
        let c = &mut self.card_mut(card).dhcp;
        c.lease = Some(lease);
        c.refusals = 0;
        c.conflicts = 0;
        c.phase = Phase::Bound { announcements };
        c.tries = 0;
        c.deadline = if announcements > 0 { Some(now) } else { t1 };
        if changed {
            self.events.push_back(Event::AddressesChanged(card));
        }
        if announcements > 0 {
            self.dhcp_poll_card(card, now);
        }
    }

    /// The lease's address is gone (expired, refused, or replaced). Only DHCP's own address is
    /// taken away; then link-local addressing gets its ten seconds again.
    fn dhcp_lose(&mut self, card: CardId, now: Time) {
        let leased = self.card(card).dhcp.lease.as_ref().map(|l| l.addr);
        if leased.is_some() && self.ipv4(card).map(|i| i.addr) == leased {
            self.set_ipv4(card, None);
            self.events.push_back(Event::AddressesChanged(card));
        }
        self.card_mut(card).dhcp.lease = None;
        // (Not without a lease to lose: link-local addressing is at work already, and a server that
        // goes on refusing would keep putting it off.)
        if leased.is_some() {
            self.linklocal_restart(card, now);
        }
    }

    /// Looks at an ARP message for conflicts with an address being probed (RFC 5227,
    /// section 2.1.1): anyone saying it is theirs, or probing for it too.
    pub(super) fn dhcp_arp(&mut self, card: CardId, a: &arp::Arp, now: Time) {
        let mac = self.card(card).mac;
        let Phase::Probing { ack, .. } = &self.card(card).dhcp.phase else { return };
        let candidate = ack.yiaddr;
        let conflict = a.sender_mac != mac
            && (a.sender_ip == candidate
                || (a.sender_ip.is_unspecified()
                    && a.op == arp::REQUEST
                    && a.target_ip == candidate));
        if conflict {
            self.dhcp_send(card, dhcp::kind::DECLINE, now);
            let c = &mut self.card_mut(card).dhcp;
            c.conflicts += 1;
            let wait = if c.conflicts >= MAX_CONFLICTS { RATE_LIMIT } else { AFTER_DECLINE };
            self.dhcp_wait(card, now + wait);
        }
    }

    /// Another machine says our address is its own (RFC 5227, section 2.4, choice (b)): the
    /// first time, announce ours once; a second time within ten seconds, give the address up
    /// and ask for another.
    pub(super) fn dhcp_defend(&mut self, card: CardId, now: Time) {
        let Some(addr) = self.ipv4(card).map(|i| i.addr) else { return };
        let recent = self.card(card).dhcp.defended.is_some_and(|t| now - t < DEFEND_INTERVAL);
        if recent {
            self.card_mut(card).dhcp.defended = None;
            self.dhcp_lose(card, now);
            self.dhcp_start(card, now);
        } else {
            self.card_mut(card).dhcp.defended = Some(now);
            self.arp_probe(card, addr, addr);
        }
    }

    /// Runs every card's DHCP timer due by `now`.
    pub(super) fn poll_dhcp(&mut self, now: Time) {
        for i in 0..self.cards.len() {
            let card = CardId(i as u16);
            if self.card(card).dhcp.deadline.is_some_and(|d| d <= now) {
                self.dhcp_poll_card(card, now);
            }
        }
    }

    fn dhcp_poll_card(&mut self, card: CardId, now: Time) {
        let c = &self.card(card).dhcp;
        match c.phase.clone() {
            Phase::Idle => {}
            Phase::Selecting => self.dhcp_send(card, dhcp::kind::DISCOVER, now),
            Phase::Requesting { .. } => {
                if c.tries >= REQUEST_TRIES {
                    self.dhcp_start(card, now);
                } else {
                    self.dhcp_send(card, dhcp::kind::REQUEST, now);
                }
            }
            Phase::Rebooting { .. } => {
                let ended = c.lease.as_ref().and_then(|l| l.ends).is_some_and(|e| e <= now);
                if c.tries >= REBOOT_TRIES || ended {
                    // No server answers about our old address: start afresh.
                    self.dhcp_lose(card, now);
                    self.dhcp_start(card, now);
                } else {
                    self.dhcp_send(card, dhcp::kind::REQUEST, now);
                }
            }
            Phase::Probing { ack, sent, probes } => {
                if probes < PROBE_NUM {
                    self.arp_probe(card, ack.yiaddr, Ipv4Addr::UNSPECIFIED);
                    let wait = if probes + 1 < PROBE_NUM {
                        Duration::ms(PROBE_MIN_MS + self.rng.below(PROBE_MAX_MS - PROBE_MIN_MS + 1))
                    } else {
                        ANNOUNCE_WAIT
                    };
                    let c = &mut self.card_mut(card).dhcp;
                    c.phase = Phase::Probing { ack, sent, probes: probes + 1 };
                    c.deadline = Some(now + wait);
                } else {
                    // Nobody objected: the address is ours.
                    self.dhcp_bind(card, &ack, sent, 2, now);
                }
            }
            Phase::Bound { announcements } if announcements > 0 => {
                let Some(addr) = c.lease.as_ref().map(|l| l.addr) else { return };
                let t1 = c.lease.as_ref().and_then(|l| l.t1);
                self.arp_probe(card, addr, addr);
                let c = &mut self.card_mut(card).dhcp;
                c.phase = Phase::Bound { announcements: announcements - 1 };
                c.deadline = if announcements > 1 { Some(now + ANNOUNCE_INTERVAL) } else { t1 };
            }
            Phase::Bound { .. } | Phase::Renewing { .. } | Phase::Rebinding { .. } => {
                let Some(l) = c.lease.clone() else { return };
                if l.ends.is_some_and(|e| e <= now) {
                    // The lease ran out.
                    self.dhcp_lose(card, now);
                    self.dhcp_start(card, now);
                } else if l.t2.is_some_and(|t| t <= now) {
                    let sent = match c.phase {
                        Phase::Rebinding { sent } => sent,
                        _ => now,
                    };
                    if !matches!(c.phase, Phase::Rebinding { .. }) {
                        let xid = self.rng.u32();
                        self.card_mut(card).dhcp.xid = xid;
                    }
                    self.card_mut(card).dhcp.phase = Phase::Rebinding { sent };
                    self.dhcp_send(card, dhcp::kind::REQUEST, now);
                } else if l.t1.is_some_and(|t| t <= now) {
                    let sent = match c.phase {
                        Phase::Renewing { sent } => sent,
                        _ => now,
                    };
                    if !matches!(c.phase, Phase::Renewing { .. }) {
                        let xid = self.rng.u32();
                        self.card_mut(card).dhcp.xid = xid;
                    }
                    self.card_mut(card).dhcp.phase = Phase::Renewing { sent };
                    self.dhcp_send(card, dhcp::kind::REQUEST, now);
                } else {
                    self.card_mut(card).dhcp.deadline = l.t1;
                }
            }
            Phase::Waiting => self.dhcp_start(card, now),
        }
    }

    /// Sends an ARP probe (`sender` 0.0.0.0) or announcement (`sender` the address itself) for
    /// `target`, by broadcast.
    pub(super) fn arp_probe(&mut self, card: CardId, target: Ipv4Addr, sender: Ipv4Addr) {
        let mac = self.card(card).mac;
        let a = arp::Arp {
            op: arp::REQUEST,
            sender_mac: mac,
            sender_ip: sender,
            target_mac: Mac([0; 6]),
            target_ip: target,
        };
        let mut f = self.buffer();
        ethernet::write_header(&mut f, Mac::BROADCAST, mac, ethernet::ethertype::ARP);
        arp::write(&mut f, &a);
        self.queue(card, f);
    }

    /// A card's lease, if it has one.
    pub fn lease(&self, card: CardId) -> Option<&Lease> {
        self.cards.get(usize::from(card.0))?.dhcp.lease()
    }
}

/// The prefix length an address's old class implies, for a server that sends no mask.
fn classful(a: Ipv4Addr) -> u8 {
    match a.octets()[0] {
        0..=127 => 8,
        128..=191 => 16,
        _ => 24,
    }
}
