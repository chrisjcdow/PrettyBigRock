// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! ICMP and ICMPv6 in the stack: answering pings, our own pings, errors that arrive about
//! packets we sent (passed to the socket concerned, or teaching us a path's MTU), errors we send,
//! and neighbour discovery's solicitations and advertisements.
//!
//! **Errors we send are limited** (note 0038, section 7): ten a second (RFC 1812's token bucket,
//! as RFC 4443 asks for IPv6), and never about another ICMP error, a fragment other than the
//! first, or a packet sent to a group, so the stack can't be used to multiply a flood. Echo
//! replies have a bucket of their own, a hundred a second.
//!
//! **Errors that arrive are checked** (RFC 5927): one is believed only if the packet it quotes
//! came from our own address and concerns a socket we have.

use super::ip::{Route, write_nd_header};
use super::{AddressState, CardId, Error, Event, Limit, Stack, ip};
use crate::time::{Duration, Time};
use crate::wire::{ethernet, icmp, icmpv6, ipv4, ipv6, protocol};
use crate::{Discard, IpAddr, Ipv4Addr, Ipv6Addr, Mac, be16, be32};
use alloc::collections::BTreeMap;

/// A ping we sent, as named to the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PingId(pub u32);

/// The most pings waiting for an answer.
pub const MAX_PINGS: usize = 64;
/// The most of those one app may have.
const MAX_PINGS_EACH: usize = 8;
/// The bytes a ping carries (as the usual `ping` tools send).
const PING_DATA: usize = 56;

/// A token bucket: `rate` tokens a second, holding at most `burst`. Each message takes one.
#[derive(Default)]
pub(super) struct Bucket {
    /// Thousandths of a token; `None` until first used (then full).
    milli: Option<u64>,
    last: Time,
}

impl Bucket {
    pub(super) fn take(&mut self, now: Time, rate: u64, burst: u64) -> bool {
        let full = burst * 1000;
        // `rate` tokens a second is one thousandth of a token each `step` nanoseconds. Only whole
        // steps count, and the clock moves on by just those: what is left of one counts next
        // time, or calls close together would never earn anything.
        let step = 1_000_000 / rate.max(1);
        let steps = (now - self.last).0 / step;
        let have = match self.milli {
            None => full,
            Some(m) => m.saturating_add(steps).min(full),
        };
        self.last = if self.milli.is_none() || have == full {
            now
        } else {
            self.last + Duration(steps * step)
        };
        if have >= 1000 {
            self.milli = Some(have - 1000);
            true
        } else {
            self.milli = Some(have);
            false
        }
    }
}

struct Ping {
    id: PingId,
    owner: u64,
    dst: IpAddr,
    seq: u16,
    sent: Time,
    deadline: Time,
}

/// The packet an ICMP error quotes, as far as it says: ours, or so the error claims.
struct Sent<'a> {
    protocol: u8,
    from: IpAddr,
    to: IpAddr,
    /// The first bytes after its IP header.
    start: &'a [u8],
}

/// ICMP's state in the stack.
#[derive(Default)]
pub(super) struct Icmp {
    errors: Bucket,
    echoes: Bucket,
    /// Pings waiting, by the identifier they were sent with.
    pings: BTreeMap<u16, Ping>,
    next_ping: u32,
}

impl Icmp {
    pub fn next_deadline(&self) -> Option<Time> {
        self.pings.values().map(|p| p.deadline).min()
    }
}

impl Stack {
    // ---- IPv4

    pub(super) fn receive_icmp(
        &mut self,
        card: CardId,
        src: Ipv4Addr,
        dst: Ipv4Addr,
        payload: &[u8],
        group: bool,
        now: Time,
    ) -> Result<(), Discard> {
        match icmp::parse(payload)? {
            icmp::Message::Echo { reply: false, ident, seq, data } => {
                // Pings to a broadcast address go unanswered: answering lets one forged ping
                // make every machine on a network flood its victim.
                if group {
                    return Ok(());
                }
                if !self.icmp.echoes.take(now, 100, 100) {
                    self.limit(Limit::IcmpRate);
                    return Ok(());
                }
                let route = self.route_back(card, src.into(), dst.into())?;
                let len = 8 + data.len();
                let _ = self.send_ip(
                    &route,
                    src.into(),
                    protocol::ICMP,
                    len,
                    |f| {
                        icmp::write_echo(f, true, ident, seq, data);
                    },
                    now,
                );
                Ok(())
            }
            icmp::Message::Echo { reply: true, ident, seq, .. } => {
                self.ping_answered(src.into(), ident, seq, now);
                Ok(())
            }
            icmp::Message::Error { kind, code, mtu, quoted } => {
                let q = Sent {
                    protocol: quoted.protocol,
                    from: quoted.src.into(),
                    to: quoted.dst.into(),
                    start: quoted.transport,
                };
                if !self.sent_that(card, &q) {
                    return Err(Discard::NotForUs);
                }
                if (kind, code)
                    == (icmp::kind::UNREACHABLE, icmp::unreachable::FRAGMENTATION_NEEDED)
                {
                    if mtu != 0 {
                        self.learn_path_mtu(quoted.dst.into(), usize::from(mtu), now);
                    }
                    return Ok(());
                }
                // Every other error says the packet didn't get there.
                self.didnt_get_there(&q, now);
                Ok(())
            }
        }
    }

    /// Sends an ICMP error about `packet` (which arrived on `card` from `to`), if the rules
    /// and the rate allow.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn icmp_error(
        &mut self,
        card: CardId,
        to: Ipv4Addr,
        kind: u8,
        code: u8,
        extra: u32,
        packet: &[u8],
        now: Time,
    ) {
        let Ok(p) = ipv4::parse(packet) else { return };
        // Never about an ICMP error, nor about a fragment other than the first (RFC 1122,
        // section 3.2.2).
        let about_error = p.protocol == protocol::ICMP
            && p.payload
                .first()
                .is_some_and(|t| !matches!(*t, icmp::kind::ECHO_REQUEST | icmp::kind::ECHO_REPLY));
        if about_error || p.fragment_offset != 0 || to.is_unspecified() {
            return;
        }
        // Nor about a packet sent to a group: one with a forged sender would have every machine
        // on the network answer the victim.
        if !self.is_ours(card, p.dst.into()) {
            return;
        }
        if !self.icmp.errors.take(now, 10, 10) {
            self.limit(Limit::IcmpRate);
            return;
        }
        let Ok(route) = self.route_back(card, to.into(), p.dst.into()) else { return };
        let packet = &packet[..p.header.len() + p.payload.len()];
        let len = icmp::error_len(packet);
        let _ = self.send_ip(
            &route,
            to.into(),
            protocol::ICMP,
            len,
            |f| {
                icmp::write_error(f, kind, code, extra, packet);
            },
            now,
        );
    }

    // ---- IPv6

    pub(super) fn receive_icmpv6(
        &mut self,
        card: CardId,
        src_mac: Mac,
        pkt: &ipv6::Packet<'_>,
        group: bool,
        now: Time,
    ) -> Result<(), Discard> {
        let (src, dst) = (pkt.src, pkt.dst);
        match icmpv6::parse(pkt.payload, src, dst, pkt.hop_limit)? {
            icmpv6::Message::Echo { reply: false, ident, seq, data } => {
                // (Nor for an address still being checked, RFC 4862, section 5.4.)
                if group || src.is_unspecified() || !self.is_ours(card, dst.into()) {
                    return Ok(());
                }
                if !self.icmp.echoes.take(now, 100, 100) {
                    self.limit(Limit::IcmpRate);
                    return Ok(());
                }
                let route = self.route_back(card, src.into(), dst.into())?;
                let IpAddr::V6(from) = route.src else { return Ok(()) };
                let len = icmpv6::echo_len(data);
                let _ = self.send_ip(
                    &route,
                    src.into(),
                    protocol::ICMPV6,
                    len,
                    |f| {
                        icmpv6::write_echo(f, from, src, true, ident, seq, data);
                    },
                    now,
                );
                Ok(())
            }
            icmpv6::Message::Echo { reply: true, ident, seq, .. } => {
                self.ping_answered(src.into(), ident, seq, now);
                Ok(())
            }
            icmpv6::Message::Error { kind, value, quoted, .. } => {
                if quoted.len() < ipv6::HEADER {
                    return Err(Discard::Short);
                }
                let mut a = [0; 16];
                a.copy_from_slice(&quoted[8..24]);
                let from = Ipv6Addr::from(a);
                a.copy_from_slice(&quoted[24..40]);
                let about = Ipv6Addr::from(a);
                // We send no extension headers but a fragment header, whose first piece holds the
                // start of what was sent.
                let (protocol, start) = match quoted[6] {
                    protocol::FRAGMENT => match quoted.get(ipv6::HEADER..ipv6::HEADER + 8) {
                        Some(f) if be16(f, 2) & 0xfff8 == 0 => (f[0], ipv6::HEADER + 8),
                        _ => return Err(Discard::NotForUs),
                    },
                    p => (p, ipv6::HEADER),
                };
                let start = quoted.get(start..).unwrap_or(&[]);
                let q = Sent { protocol, from: from.into(), to: about.into(), start };
                if !self.sent_that(card, &q) {
                    return Err(Discard::NotForUs);
                }
                if kind == icmpv6::kind::PACKET_TOO_BIG {
                    self.learn_path_mtu(about.into(), value as usize, now);
                } else {
                    self.didnt_get_there(&q, now);
                }
                Ok(())
            }
            icmpv6::Message::NeighbourSolicitation { target, source_mac } => {
                self.receive_solicitation(card, src, src_mac, target, source_mac, now)
            }
            icmpv6::Message::NeighbourAdvertisement {
                target,
                target_mac,
                router,
                solicited,
                override_,
            } => {
                let c = self.card(card);
                if self.is_tentative(card, target) {
                    // Someone has the address we were checking (RFC 4862, section 5.4.4).
                    self.slaac_duplicate(card, target, now);
                    return Ok(());
                }
                if c.ipv6.iter().any(|a| a.addr == target) {
                    // Someone else claims an address we already use: refused.
                    return Err(Discard::Martian);
                }
                let answered = self.card_mut(card).neighbours.answer(
                    target.into(),
                    target_mac,
                    solicited,
                    override_,
                    now,
                );
                if let Some((to, frames)) = answered {
                    for f in frames {
                        self.send_frame_to(card, to, f);
                    }
                }
                // A neighbour we know that says it isn't a router any more isn't one (RFC 4861,
                // section 7.2.5).
                let c = self.card_mut(card);
                let known = c.neighbours.mac(target.into());
                if !router && known.is_some() && target_mac.is_none_or(|m| known == Some(m)) {
                    c.routers_v6.retain(|(r, _)| *r != target);
                }
                Ok(())
            }
            icmpv6::Message::RouterAdvertisement(ra) => {
                self.slaac_advertisement(card, src, &ra, now);
                Ok(())
            }
            icmpv6::Message::MldQuery { version1 } => {
                self.mld_query(card, version1, now);
                Ok(())
            }
            // Hosts don't answer router solicitations.
            icmpv6::Message::RouterSolicitation => Ok(()),
        }
    }

    /// Answers a neighbour solicitation for one of our addresses (RFC 4861, section 7.2.4).
    fn receive_solicitation(
        &mut self,
        card: CardId,
        src: Ipv6Addr,
        src_mac: Mac,
        target: Ipv6Addr,
        source_mac: Option<Mac>,
        now: Time,
    ) -> Result<(), Discard> {
        let c = self.card(card);
        let Some(ours) = c.ipv6.iter().find(|a| a.addr == target) else {
            return Err(Discard::NotForUs);
        };
        if ours.state == AddressState::Tentative {
            // Someone else checking the same address at the same time: neither may have it
            // (RFC 4862, section 5.4.3). From an ordinary address it is ignored.
            if src.is_unspecified() {
                self.slaac_duplicate(card, target, now);
            }
            return Ok(());
        }
        let mac = c.mac;
        // Update what we have for the asker (never making an entry: we didn't ask).
        if let Some(m) = source_mac
            && !src.is_unspecified()
        {
            self.card_mut(card).neighbours.answer(src.into(), Some(m), false, true, now);
        }
        // From `::`, someone is checking whether our address is free: tell everyone it isn't.
        let (dst, to_mac, solicited) = if src.is_unspecified() {
            (ip::ALL_NODES, Mac::for_ipv6_multicast(ip::ALL_NODES), false)
        } else {
            (src, source_mac.unwrap_or(src_mac), true)
        };
        let mut f = self.buffer();
        ethernet::write_header(&mut f, to_mac, mac, ethernet::ethertype::IPV6);
        write_nd_header(&mut f, target, dst, icmpv6::ADVERTISEMENT_LEN);
        icmpv6::write_advertisement(&mut f, target, dst, target, mac, solicited);
        self.queue(card, f);
        Ok(())
    }

    /// Sends an ICMPv6 error about `packet` to `to`, if the rules and the rate allow
    /// (RFC 4443, section 2.4).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn icmpv6_error(
        &mut self,
        card: CardId,
        to: Ipv6Addr,
        kind: u8,
        code: u8,
        value: u32,
        packet: &[u8],
        now: Time,
    ) {
        if packet.len() < ipv6::HEADER || to.is_unspecified() || to.is_multicast() {
            return;
        }
        // Never about an ICMPv6 error (types below 128), when we can see one.
        if packet[6] == protocol::ICMPV6 && packet.get(ipv6::HEADER).is_some_and(|t| *t < 128) {
            return;
        }
        let mut d = [0; 16];
        d.copy_from_slice(&packet[24..40]);
        let about = Ipv6Addr::from(d);
        // Nor about a packet to a group, which could have every machine on the network answer a
        // forged sender, or one that isn't for us. The one exception is an option that asks to be
        // answered (code 2), to a group we are in.
        let option = kind == icmpv6::kind::PARAMETER_PROBLEM && code == ipv6::problem::OPTION;
        let joined = about == ip::ALL_NODES
            || self.card(card).ipv6.iter().any(|a| icmpv6::solicited_node(a.addr) == about);
        if !(self.is_ours(card, about.into()) || option && joined) {
            return;
        }
        if !self.icmp.errors.take(now, 10, 10) {
            self.limit(Limit::IcmpRate);
            return;
        }
        let Ok(route) = self.route_back(card, to.into(), about.into()) else { return };
        let IpAddr::V6(from) = route.src else { return };
        let len = icmpv6::error_len(packet);
        let _ = self.send_ip(
            &route,
            to.into(),
            protocol::ICMPV6,
            len,
            |f| {
                icmpv6::write_error(f, from, to, kind, code, value, packet);
            },
            now,
        );
    }

    // ---- answering on the card a packet came in on

    /// The route back to `remote` for an answer to a packet that came in on `card` addressed
    /// to `local`: out of the same card (the strong host model), from `local` when it is one
    /// of ours (else the card's usual address, for answers to groups).
    pub(super) fn route_back(
        &self,
        card: CardId,
        remote: IpAddr,
        local: IpAddr,
    ) -> Result<Route, Discard> {
        let mut r = self.route(remote, Some(card)).map_err(|_| Discard::Unsupported)?;
        if r.card != card {
            return Err(Discard::Unsupported);
        }
        if self.is_ours(card, local) {
            r.src = local;
        }
        r.answering = true;
        Ok(r)
    }

    // ---- errors about what we sent

    /// Whether a packet quoted in an ICMP error is one we may have sent: from our address, and
    /// belonging to a socket, connection or ping we have. For TCP its sequence number must be
    /// among those on their way, which a stranger can only guess (RFC 5927, section 4).
    fn sent_that(&self, card: CardId, q: &Sent<'_>) -> bool {
        if !self.is_ours(card, q.from) || q.start.len() < 8 {
            return false;
        }
        let (a, b) = (be16(q.start, 0), be16(q.start, 2));
        match q.protocol {
            protocol::UDP => self.udp_has_port(a),
            protocol::TCP => self.tcp_sent((q.from, a, q.to, b), be32(q.start, 4)).is_some(),
            // A ping: type, code and checksum, then its identifier.
            protocol::ICMP | protocol::ICMPV6 => {
                self.icmp.pings.get(&be16(q.start, 4)).is_some_and(|p| p.dst == q.to)
            }
            _ => false,
        }
    }

    /// Tells whoever sent `q` (checked by [`Stack::sent_that`]) that it didn't arrive.
    fn didnt_get_there(&mut self, q: &Sent<'_>, now: Time) {
        match q.protocol {
            protocol::UDP => self.udp_error(be16(q.start, 0), q.to, Error::Unreachable),
            protocol::TCP => {
                let key = (q.from, be16(q.start, 0), q.to, be16(q.start, 2));
                if let Some(id) = self.tcp_sent(key, be32(q.start, 4)) {
                    self.tcp_unreachable(id, now);
                }
            }
            // A ping waits for its time to run out: another router may find a way.
            _ => {}
        }
    }

    // ---- our own pings

    /// Sends a ping to `dst`; [`Event::Ping`] says how it went, within `timeout`.
    pub fn ping(&mut self, dst: IpAddr, timeout: Duration, now: Time) -> Result<PingId, Error> {
        self.ping_for(0, None, dst, timeout, now)
    }

    /// Forgets `owner`'s pings: nobody waits for them any more.
    pub fn ping_cancel(&mut self, owner: u64) {
        self.icmp.pings.retain(|_, p| p.owner != owner);
    }

    /// The same for `owner`, a number that tells one app from another (0 is the service itself),
    /// and from card `only` if given: for a link-local address, which means something on one card
    /// only.
    pub fn ping_for(
        &mut self,
        owner: u64,
        only: Option<CardId>,
        dst: IpAddr,
        timeout: Duration,
        now: Time,
    ) -> Result<PingId, Error> {
        let theirs = self.icmp.pings.values().filter(|p| p.owner == owner).count();
        if self.icmp.pings.len() >= MAX_PINGS || owner != 0 && theirs >= MAX_PINGS_EACH {
            self.limit(Limit::Pings);
            return Err(Error::TooMany);
        }
        let route = self.route(dst, only)?;
        let ident = loop {
            let i = self.rng.u16();
            if !self.icmp.pings.contains_key(&i) {
                break i;
            }
        };
        self.icmp.next_ping = self.icmp.next_ping.wrapping_add(1);
        let id = PingId(self.icmp.next_ping);
        let seq = 1;
        let mut data = [0u8; PING_DATA];
        for (i, b) in data.iter_mut().enumerate() {
            *b = i as u8;
        }
        match (route.src, dst) {
            (IpAddr::V4(_), _) => {
                self.send_ip(
                    &route,
                    dst,
                    protocol::ICMP,
                    8 + PING_DATA,
                    |f| {
                        icmp::write_echo(f, false, ident, seq, &data);
                    },
                    now,
                )?;
            }
            (IpAddr::V6(from), IpAddr::V6(to)) => {
                self.send_ip(
                    &route,
                    dst,
                    protocol::ICMPV6,
                    icmpv6::echo_len(&data),
                    |f| {
                        icmpv6::write_echo(f, from, to, false, ident, seq, &data);
                    },
                    now,
                )?;
            }
            _ => return Err(Error::BadAddress),
        }
        self.icmp
            .pings
            .insert(ident, Ping { id, owner, dst, seq, sent: now, deadline: now + timeout });
        Ok(id)
    }

    fn ping_answered(&mut self, from: IpAddr, ident: u16, seq: u16, now: Time) {
        let matches = self.icmp.pings.get(&ident).is_some_and(|p| p.dst == from && p.seq == seq);
        if matches && let Some(p) = self.icmp.pings.remove(&ident) {
            self.events.push_back(Event::Ping { id: p.id, result: Ok(now - p.sent) });
        }
    }

    /// Reports pings whose time ran out.
    pub(super) fn poll_pings(&mut self, now: Time) {
        let late: alloc::vec::Vec<u16> =
            self.icmp.pings.iter().filter(|(_, p)| p.deadline <= now).map(|(i, _)| *i).collect();
        for i in late {
            if let Some(p) = self.icmp.pings.remove(&i) {
                self.events.push_back(Event::Ping { id: p.id, result: Err(Error::TimedOut) });
            }
        }
    }
}
