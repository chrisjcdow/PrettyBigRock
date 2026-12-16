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
use crate::{Discard, IpAddr, Ipv4Addr, Ipv6Addr, Mac, be16};
use alloc::collections::BTreeMap;

/// A ping we sent, as named to the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PingId(pub u32);

/// The most pings waiting for an answer.
pub const MAX_PINGS: usize = 64;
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
        let have = match self.milli {
            None => full,
            Some(m) => (m + (now - self.last).as_ms() * rate).min(full),
        };
        self.last = now;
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
    dst: IpAddr,
    seq: u16,
    sent: Time,
    deadline: Time,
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
                if !self.is_ours(card, quoted.src.into()) {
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
                // Every other error says the datagram didn't get there.
                if quoted.protocol == protocol::UDP {
                    let port = be16(quoted.transport, 0);
                    self.udp_error(port, quoted.dst.into(), Error::Unreachable);
                }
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
                if group || src.is_unspecified() {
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
                if !self.is_ours(card, Ipv6Addr::from(a).into()) {
                    return Err(Discard::NotForUs);
                }
                a.copy_from_slice(&quoted[24..40]);
                let about = Ipv6Addr::from(a);
                if kind == icmpv6::kind::PACKET_TOO_BIG {
                    self.learn_path_mtu(about.into(), value as usize, now);
                    return Ok(());
                }
                // The ports, when the quoted packet is UDP with no extension headers (all we
                // send).
                if quoted[6] == protocol::UDP && quoted.len() >= ipv6::HEADER + 4 {
                    let port = be16(quoted, ipv6::HEADER);
                    self.udp_error(port, about.into(), Error::Unreachable);
                }
                Ok(())
            }
            icmpv6::Message::NeighbourSolicitation { target, source_mac } => {
                self.receive_solicitation(card, src, src_mac, target, source_mac, now)
            }
            icmpv6::Message::NeighbourAdvertisement {
                target,
                target_mac,
                solicited,
                override_,
                ..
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
                Ok(())
            }
            icmpv6::Message::RouterAdvertisement(ra) => {
                self.slaac_advertisement(card, src, &ra, now);
                Ok(())
            }
            icmpv6::Message::MldQuery => {
                self.mld_query(card, now);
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
        if !self.icmp.errors.take(now, 10, 10) {
            self.limit(Limit::IcmpRate);
            return;
        }
        let mut d = [0; 16];
        d.copy_from_slice(&packet[24..40]);
        let Ok(route) = self.route_back(card, to.into(), Ipv6Addr::from(d).into()) else { return };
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
        Ok(r)
    }

    // ---- our own pings

    /// Sends a ping to `dst`; [`Event::Ping`] says how it went, within `timeout`.
    pub fn ping(&mut self, dst: IpAddr, timeout: Duration, now: Time) -> Result<PingId, Error> {
        if self.icmp.pings.len() >= MAX_PINGS {
            self.limit(Limit::Pings);
            return Err(Error::TooMany);
        }
        let route = self.route(dst, None)?;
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
        self.icmp.pings.insert(ident, Ping { id, dst, seq, sent: now, deadline: now + timeout });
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
