// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! IP in the stack: which packets a card accepts, ARP, routing (which card, which neighbour,
//! which of our addresses to send from), and sending, cutting a packet into fragments when it is
//! larger than the path carries.
//!
//! **Which packets are ours** (RFC 1122, section 3.2.1.3; note 0038, section 3). A packet is
//! taken only if it is addressed to this card's address, a broadcast or a group the card is in,
//! and arrived on that card: one for another card's address is refused (the *strong host*
//! model), and so is one claiming to come from an address no other machine can have: ours,
//! loopback, a broadcast. A unicast packet that came in a broadcast frame is refused too
//! (RFC 1122, section 3.3.6): it is how some attacks reach machines behind a router.

use super::neighbour::{Action, Lookup};
use super::{AddressState, Card, CardId, Error, LOOPBACK, Stack, same_prefix_v6};
use crate::time::{Duration, Time};
use crate::wire::{arp, ethernet, icmp, icmpv6, ipv4, ipv6, protocol};
use crate::{Discard, IpAddr, Ipv4Addr, Ipv6Addr, Mac};
use alloc::vec::Vec;

/// IPv6's all-nodes group: every machine on the network.
pub const ALL_NODES: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
/// IPv4's all-hosts group.
const ALL_HOSTS: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 1);
/// How long a learnt path MTU is kept (RFC 1191 suggests ten minutes).
const PATH_MTU_FOR: Duration = Duration::secs(10 * 60);
/// The most path MTUs remembered (note 0038, section 7).
const MAX_PATH_MTUS: usize = 256;
/// The smallest IPv4 path MTU believed: smaller ones in an ICMP error are attacks meant to make
/// us send tiny packets (Linux uses the same floor).
const MIN_PATH_MTU_V4: usize = 552;

/// Where a packet goes on its card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Next {
    /// To this neighbour's hardware address, found by ARP or neighbour discovery.
    Neighbour(IpAddr),
    /// To a group hardware address (broadcast or multicast).
    Group(Mac),
    /// Back into this machine (the loopback card).
    Loop,
}

/// How to send a packet to a destination.
#[derive(Clone, Copy, Debug)]
pub(super) struct Route {
    pub card: CardId,
    pub src: IpAddr,
    pub next: Next,
    /// The largest IP packet for this path.
    pub mtu: usize,
}

impl Stack {
    // ---- receiving

    pub(super) fn receive_arp(&mut self, card: CardId, p: &[u8], now: Time) -> Result<(), Discard> {
        let a = arp::parse(p)?;
        if a.sender_ip.is_broadcast() || a.sender_ip.is_multicast() {
            return Err(Discard::Martian);
        }
        // DHCP and link-local addressing watch for anyone else using an address they are about
        // to take.
        self.dhcp_arp(card, &a, now);
        self.linklocal_arp(card, &a, now);
        let c = self.card(card);
        let ours = c.ipv4.as_ref().map(|i| i.addr);
        let mac = c.mac;
        if Some(a.sender_ip) == ours && a.sender_mac != mac {
            // Someone else using our address: defend it, or give it up (RFC 5227, section 2.4;
            // RFC 3927, section 2.5).
            if super::linklocal::is_link_local(a.sender_ip) {
                self.linklocal_defend(card, now);
            } else {
                self.dhcp_defend(card, now);
            }
            return Err(Discard::Martian);
        }
        // A probe (from 0.0.0.0) says nothing about the sender's address; anything else may
        // update an entry we already have.
        if !a.sender_ip.is_unspecified() {
            let solicited = a.op == arp::REPLY && Some(a.target_ip) == ours;
            let answered = self.card_mut(card).neighbours.answer(
                IpAddr::V4(a.sender_ip),
                Some(a.sender_mac),
                solicited,
                true,
                now,
            );
            if let Some((to, frames)) = answered {
                for f in frames {
                    self.send_frame_to(card, to, f);
                }
            }
        }
        if a.op == arp::REQUEST
            && let Some(ours) = ours
            && a.target_ip == ours
        {
            // Answer straight to the asker, without caching it (we haven't asked about it).
            let reply = arp::Arp {
                op: arp::REPLY,
                sender_mac: mac,
                sender_ip: ours,
                target_mac: a.sender_mac,
                target_ip: a.sender_ip,
            };
            // From a link-local address, replies are broadcast too (RFC 3927, section 2.5).
            let to =
                if super::linklocal::is_link_local(ours) { Mac::BROADCAST } else { a.sender_mac };
            let mut f = self.buffer();
            ethernet::write_header(&mut f, to, mac, ethernet::ethertype::ARP);
            arp::write(&mut f, &reply);
            self.queue(card, f);
        }
        Ok(())
    }

    pub(super) fn receive_ipv4(
        &mut self,
        card: CardId,
        link_group: bool,
        p: &[u8],
        now: Time,
    ) -> Result<(), Discard> {
        let pkt = ipv4::parse(p)?;
        let c = self.card(card);
        let (src, dst) = (pkt.src, pkt.dst);
        let config = c.ipv4.as_ref();
        let looped = card == LOOPBACK;
        // Sources no other machine has (except on loopback, where they are the only ones).
        if !looped
            && (src.is_loopback()
                || src.is_unspecified()
                || src.octets()[0] >= 240
                || config.is_some_and(|i| src == i.addr || src == i.broadcast()))
        {
            return Err(Discard::Martian);
        }
        let group =
            dst.is_broadcast() || dst == ALL_HOSTS || config.is_some_and(|i| dst == i.broadcast());
        let ours = config.is_some_and(|i| dst == i.addr) || (looped && dst.is_loopback());
        // Before DHCP has given an address, DHCP's own answers may come addressed to the
        // address being offered; the DHCP client checks they are its own.
        let unconfigured_dhcp = config.is_none() && pkt.protocol == protocol::UDP && !link_group;
        // Not ours (perhaps another card's: the strong host model refuses that too).
        if !(ours || group || unconfigured_dhcp) {
            return Err(Discard::NotForUs);
        }
        if ours && link_group {
            return Err(Discard::NotForUs);
        }
        if pkt.is_fragment() {
            let Some(whole) = self.reassemble_v4(&pkt, card, p, now)? else { return Ok(()) };
            let r = self.deliver(card, src.into(), dst.into(), pkt.protocol, &whole, p, group, now);
            self.recycle(whole);
            return r;
        }
        self.deliver(card, src.into(), dst.into(), pkt.protocol, pkt.payload, p, group, now)
    }

    pub(super) fn receive_ipv6(
        &mut self,
        card: CardId,
        src_mac: Mac,
        link_group: bool,
        p: &[u8],
        now: Time,
    ) -> Result<(), Discard> {
        let pkt = match ipv6::parse(p) {
            Ok(pkt) => pkt,
            Err(r) => {
                // RFC 8200 owes the sender a parameter problem for some refusals, never to an
                // unspecified source.
                if let Some((code, pointer)) = r.problem
                    && p.len() >= ipv6::HEADER
                {
                    let mut s = [0; 16];
                    s.copy_from_slice(&p[8..24]);
                    let src = Ipv6Addr::from(s);
                    if !src.is_unspecified() {
                        self.icmpv6_error(
                            card,
                            src,
                            icmpv6::kind::PARAMETER_PROBLEM,
                            code,
                            pointer,
                            p,
                            now,
                        );
                    }
                }
                return Err(r.reason);
            }
        };
        let (src, dst) = (pkt.src, pkt.dst);
        let c = self.card(card);
        let from_ourselves = src.is_loopback()
            || c.ipv6.iter().any(|a| a.addr == src && a.state != AddressState::Tentative);
        if (from_ourselves && card != LOOPBACK) || src.to_ipv4_mapped().is_some() {
            return Err(Discard::Martian);
        }
        // From `::` only neighbour discovery's duplicate address checks and MLD may come.
        if src.is_unspecified() && pkt.next_header != protocol::ICMPV6 {
            return Err(Discard::Martian);
        }
        let ours = c.ipv6.iter().any(|a| a.addr == dst);
        let group = dst == ALL_NODES
            || (icmpv6::is_solicited_node(dst)
                && c.ipv6.iter().any(|a| icmpv6::solicited_node(a.addr) == dst));
        if !(ours || group) {
            return Err(Discard::NotForUs);
        }
        if ours && link_group {
            return Err(Discard::NotForUs);
        }
        // A tentative address takes only the neighbour discovery that checks it.
        if ours
            && c.ipv6.iter().any(|a| a.addr == dst && a.state == AddressState::Tentative)
            && pkt.next_header != protocol::ICMPV6
        {
            return Err(Discard::NotForUs);
        }
        if let Some(frag) = pkt.fragment {
            let Some(whole) = self.reassemble_v6(&pkt, frag, card, now)? else { return Ok(()) };
            let r = self.receive_ipv6(card, src_mac, false, &whole, now);
            self.recycle(whole);
            return r;
        }
        match pkt.next_header {
            protocol::ICMPV6 => self.receive_icmpv6(card, src_mac, &pkt, group, now),
            protocol::UDP | protocol::TCP => self.deliver(
                card,
                src.into(),
                dst.into(),
                pkt.next_header,
                pkt.payload,
                pkt.packet,
                group,
                now,
            ),
            protocol::NO_NEXT => Ok(()),
            _ => {
                if !group {
                    let at = pkt.next_header_at as u32;
                    self.icmpv6_error(
                        card,
                        src,
                        icmpv6::kind::PARAMETER_PROBLEM,
                        ipv6::problem::NEXT_HEADER,
                        at,
                        pkt.packet,
                        now,
                    );
                }
                Err(Discard::Unsupported)
            }
        }
    }

    /// Hands a whole packet's payload to its protocol. `packet` is the packet as it arrived
    /// (for quoting in ICMP errors); `group` says it was sent to a broadcast or multicast
    /// address, to which no errors are sent.
    #[allow(clippy::too_many_arguments)]
    fn deliver(
        &mut self,
        card: CardId,
        src: IpAddr,
        dst: IpAddr,
        proto: u8,
        payload: &[u8],
        packet: &[u8],
        group: bool,
        now: Time,
    ) -> Result<(), Discard> {
        match (proto, src, dst) {
            (protocol::ICMP, IpAddr::V4(s), IpAddr::V4(d)) => {
                self.receive_icmp(card, s, d, payload, group, now)
            }
            (protocol::UDP, _, _) => self.receive_udp(card, src, dst, payload, packet, group, now),
            (protocol::TCP, _, _) => self.receive_tcp(card, src, dst, payload, group, now),
            _ => {
                // An unknown protocol (and TCP, until it comes): "protocol unreachable" for
                // IPv4 (RFC 1122, section 3.2.2.1).
                if let (false, IpAddr::V4(s)) = (group, src) {
                    self.icmp_error(
                        card,
                        s,
                        icmp::kind::UNREACHABLE,
                        icmp::unreachable::PROTOCOL,
                        0,
                        packet,
                        now,
                    );
                }
                Err(Discard::Unsupported)
            }
        }
    }

    // ---- routing

    /// How to reach `dst`: the card, our address to send from, and the next hop. `only`
    /// restricts it to one card: for addresses that mean something on one card only (IPv6
    /// link-local, as a socket address's scope says), and for answers, which leave by the
    /// card the question came in on.
    pub(super) fn route(&self, dst: IpAddr, only: Option<CardId>) -> Result<Route, Error> {
        // Loopback, from a loopback address of the same family.
        if dst.is_loopback() {
            let src = match dst {
                IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
            };
            return Ok(Route { card: LOOPBACK, src, next: Next::Loop, mtu: self.loopback.mtu });
        }
        match dst {
            IpAddr::V4(d) => self.route_v4(d, only),
            IpAddr::V6(d) => self.route_v6(d, only),
        }
    }

    fn cards(&self) -> impl Iterator<Item = (CardId, &Card)> {
        self.cards.iter().enumerate().map(|(i, c)| (CardId(i as u16), c)).filter(|(_, c)| c.up)
    }

    fn route_v4(&self, d: Ipv4Addr, only: Option<CardId>) -> Result<Route, Error> {
        if d.is_loopback() || d.is_unspecified() {
            return Err(Error::Unreachable);
        }
        let mut any = false;
        let mut via_router = None;
        for (id, c) in self.cards().filter(|(id, _)| only.is_none_or(|o| o == *id)) {
            let Some(i) = &c.ipv4 else { continue };
            any = true;
            let src = IpAddr::V4(i.addr);
            let mtu = self.mtu_for(c, d.into());
            if d.is_broadcast() || d == i.broadcast() {
                return Ok(Route { card: id, src, next: Next::Group(Mac::BROADCAST), mtu });
            }
            if d.is_multicast() {
                let next = Next::Group(Mac::for_ipv4_multicast(d));
                return Ok(Route { card: id, src, next, mtu });
            }
            if i.on_link(d) {
                return Ok(Route { card: id, src, next: Next::Neighbour(d.into()), mtu });
            }
            if via_router.is_none()
                && let Some(r) = i.router
            {
                via_router = Some(Route { card: id, src, next: Next::Neighbour(r.into()), mtu });
            }
        }
        via_router.ok_or(if any { Error::Unreachable } else { Error::NoNetwork })
    }

    fn route_v6(&self, d: Ipv6Addr, only: Option<CardId>) -> Result<Route, Error> {
        if d.is_loopback() || d.is_unspecified() || d.to_ipv4_mapped().is_some() {
            return Err(Error::Unreachable);
        }
        let link_scope =
            icmpv6::is_link_local(d) || (d.is_multicast() && d.segments()[0] & 0xf == 2);
        let mut fallback = None;
        let mut any = false;
        for (id, c) in self.cards().filter(|(id, _)| only.is_none_or(|o| o == *id)) {
            let Some(src) = select_source(c, d) else { continue };
            any = true;
            let mtu = self.mtu_for(c, d.into());
            let route = |next| Route { card: id, src: IpAddr::V6(src), next, mtu };
            if d.is_multicast() {
                return Ok(route(Next::Group(Mac::for_ipv6_multicast(d))));
            }
            let on_link = link_scope
                || c.slaac.on_link(d)
                || c.ipv6.iter().any(|a| !a.temporary && same_prefix_v6(a.addr, d, a.prefix_len));
            if on_link {
                return Ok(route(Next::Neighbour(d.into())));
            }
            if fallback.is_none()
                && let Some((r, _)) = c.routers_v6.first()
            {
                fallback = Some(route(Next::Neighbour((*r).into())));
            }
        }
        fallback.ok_or(if any { Error::Unreachable } else { Error::NoNetwork })
    }

    /// The largest packet for `dst` from card `c`: the card's MTU, or less if a router said so.
    fn mtu_for(&self, c: &Card, dst: IpAddr) -> usize {
        let learnt = self.path_mtu.get(&dst).map_or(usize::MAX, |(m, _)| *m);
        let floor = if dst.is_ipv6() { ipv6::MIN_MTU } else { MIN_PATH_MTU_V4 };
        // Routers may announce a smaller MTU for IPv6 on the link.
        let link = if dst.is_ipv6() { c.slaac.mtu.unwrap_or(c.mtu) } else { c.mtu };
        link.min(learnt).max(floor.min(link))
    }

    /// Remembers a smaller MTU for `dst` from an ICMP error (never below the floor, never
    /// above what we already use).
    pub(super) fn learn_path_mtu(&mut self, dst: IpAddr, mtu: usize, now: Time) {
        let floor = if dst.is_ipv6() { ipv6::MIN_MTU } else { MIN_PATH_MTU_V4 };
        let mtu = mtu.max(floor);
        if self.path_mtu.len() >= MAX_PATH_MTUS && !self.path_mtu.contains_key(&dst) {
            self.limit(super::Limit::PathMtus);
            return;
        }
        let e = self.path_mtu.entry(dst).or_insert((usize::MAX, now));
        e.0 = e.0.min(mtu);
        e.1 = now + PATH_MTU_FOR;
        let mtu = e.0;
        self.tcp_path_mtu(dst, mtu);
    }

    // ---- sending

    /// Sends an IP packet along `route` to `dst`: `len` bytes of `proto`, which `write`
    /// appends. A packet larger than the route's MTU is sent in fragments.
    pub(super) fn send_ip(
        &mut self,
        route: &Route,
        dst: IpAddr,
        proto: u8,
        len: usize,
        write: impl FnOnce(&mut Vec<u8>),
        now: Time,
    ) -> Result<(), Error> {
        self.clock = self.clock.max(now);
        let header = if dst.is_ipv6() { ipv6::HEADER } else { ipv4::HEADER };
        let max = if dst.is_ipv6() { 65535 + ipv6::HEADER } else { ipv4::MAX_PACKET };
        if header + len > max {
            return Err(Error::TooBig);
        }
        if header + len <= route.mtu {
            let mut f = self.start_frame(route, dst);
            let hop = self.card(route.card).slaac.hop_limit.unwrap_or(ipv6::DEFAULT_HOP_LIMIT);
            self.write_ip_header(&mut f, route.src, dst, proto, len, hop);
            write(&mut f);
            self.send_on(route, f, now);
            return Ok(());
        }
        let mut whole = self.buffer();
        write(&mut whole);
        let r = self.send_fragments(route, dst, proto, &whole, now);
        self.recycle(whole);
        r
    }

    /// An Ethernet header for a frame along `route` (its destination filled in when known).
    fn start_frame(&mut self, route: &Route, dst: IpAddr) -> Vec<u8> {
        let mut f = self.buffer();
        let mac = self.card(route.card).mac;
        let kind =
            if dst.is_ipv6() { ethernet::ethertype::IPV6 } else { ethernet::ethertype::IPV4 };
        ethernet::write_header(&mut f, Mac([0; 6]), mac, kind);
        f
    }

    /// Writes an IP header for `len` bytes of `proto`; `hop` is IPv6's hop limit.
    fn write_ip_header(
        &mut self,
        f: &mut Vec<u8>,
        src: IpAddr,
        dst: IpAddr,
        proto: u8,
        len: usize,
        hop: u8,
    ) {
        match (src, dst) {
            (IpAddr::V4(s), IpAddr::V4(d)) => {
                // TCP finds the path's MTU by forbidding fragmentation; other protocols let
                // routers fragment, with a fresh identification each (RFC 6864).
                let ident = self.next_ident_v4();
                let h = ipv4::Header {
                    src: s,
                    dst: d,
                    protocol: proto,
                    ttl: ipv4::DEFAULT_TTL,
                    ident,
                    dont_fragment: proto == protocol::TCP,
                    payload_len: len,
                };
                ipv4::write(f, &h);
            }
            (IpAddr::V6(s), IpAddr::V6(d)) => {
                let h = ipv6::Header {
                    src: s,
                    dst: d,
                    next_header: proto,
                    hop_limit: hop,
                    payload_len: len,
                    router_alert: false,
                };
                ipv6::write(f, &h);
            }
            _ => unreachable!("a route's source matches its destination's version"),
        }
    }

    fn next_ident_v4(&mut self) -> u16 {
        self.ident_v4 = self.ident_v4.wrapping_add(1);
        self.ident_v4
    }

    /// Sends a finished frame along `route`: straight out for a group, or to the neighbour
    /// once its hardware address is known.
    pub(super) fn send_on(&mut self, route: &Route, f: Vec<u8>, now: Time) {
        match route.next {
            Next::Group(mac) => self.send_frame_to(route.card, mac, f),
            Next::Neighbour(ip) => self.send_to_neighbour(route.card, ip, f, now),
            Next::Loop => self.send_frame_to(LOOPBACK, Mac([0; 6]), f),
        }
    }

    /// Sends `f` to neighbour `ip` on `card`, asking for its address first if need be.
    pub(super) fn send_to_neighbour(&mut self, card: CardId, ip: IpAddr, f: Vec<u8>, now: Time) {
        let lookup = self.card_mut(card).neighbours.lookup(ip, f, now);
        match lookup {
            Lookup::Send(mac, f) => self.send_frame_to(card, mac, f),
            Lookup::Waiting { ask } => {
                if ask {
                    self.ask_for(card, ip, None);
                }
            }
            Lookup::Full(f) => {
                self.limit(super::Limit::Neighbours);
                self.recycle(f);
            }
        }
    }

    /// Fills in a frame's destination and queues it.
    pub(super) fn send_frame_to(&mut self, card: CardId, mac: Mac, mut f: Vec<u8>) {
        f[..6].copy_from_slice(&mac.0);
        self.queue(card, f);
    }

    /// Asks for `ip`'s hardware address on `card`: by broadcast (ARP) or multicast (IPv6), or
    /// straight to `mac` when probing an address we have.
    fn ask_for(&mut self, card: CardId, ip: IpAddr, mac: Option<Mac>) {
        let c = self.card(card);
        let ours = c.mac;
        match ip {
            IpAddr::V4(target) => {
                let sender_ip = c.ipv4.as_ref().map_or(Ipv4Addr::UNSPECIFIED, |i| i.addr);
                let a = arp::Arp {
                    op: arp::REQUEST,
                    sender_mac: ours,
                    sender_ip,
                    target_mac: Mac([0; 6]),
                    target_ip: target,
                };
                let mut f = self.buffer();
                ethernet::write_header(
                    &mut f,
                    mac.unwrap_or(Mac::BROADCAST),
                    ours,
                    ethernet::ethertype::ARP,
                );
                arp::write(&mut f, &a);
                self.queue(card, f);
            }
            IpAddr::V6(target) => {
                let Some(src) = select_source(c, target) else { return };
                let dst = if mac.is_some() { target } else { icmpv6::solicited_node(target) };
                let len = icmpv6::solicitation_len(true);
                let mut f = self.buffer();
                let to = mac.unwrap_or(Mac::for_ipv6_multicast(dst));
                ethernet::write_header(&mut f, to, ours, ethernet::ethertype::IPV6);
                write_nd_header(&mut f, src, dst, len);
                icmpv6::write_solicitation(&mut f, src, dst, target, Some(ours));
                self.queue(card, f);
            }
        }
    }

    /// Runs every card's neighbour timers.
    pub(super) fn poll_neighbours(&mut self, now: Time) {
        for i in 0..self.cards.len() {
            let card = CardId(i as u16);
            for action in self.card_mut(card).neighbours.poll(now) {
                match action {
                    Action::Ask(ip, mac) => self.ask_for(card, ip, mac),
                    Action::Failed(frames) => {
                        for f in frames {
                            self.recycle(f);
                        }
                    }
                }
            }
        }
    }

    /// Sends `whole` (a transport payload too big for the route) in fragments.
    fn send_fragments(
        &mut self,
        route: &Route,
        dst: IpAddr,
        proto: u8,
        whole: &[u8],
        now: Time,
    ) -> Result<(), Error> {
        match (route.src, dst) {
            (IpAddr::V4(s), IpAddr::V4(d)) => {
                // Pieces are multiples of 8 bytes, each with its own header.
                let room = (route.mtu - ipv4::HEADER) & !7;
                let ident = self.next_ident_v4();
                for (i, piece) in whole.chunks(room).enumerate() {
                    let offset = i * room;
                    let more = offset + piece.len() < whole.len();
                    let mut f = self.start_frame(route, dst);
                    let start = f.len();
                    let h = ipv4::Header {
                        src: s,
                        dst: d,
                        protocol: proto,
                        ttl: ipv4::DEFAULT_TTL,
                        ident,
                        dont_fragment: false,
                        payload_len: piece.len(),
                    };
                    ipv4::write(&mut f, &h);
                    let flags = (if more { 0x2000u16 } else { 0 }) | (offset / 8) as u16;
                    f[start + 6..start + 8].copy_from_slice(&flags.to_be_bytes());
                    f[start + 10] = 0;
                    f[start + 11] = 0;
                    let c = crate::checksum::Sum::new().add_bytes(&f[start..start + 20]).finish();
                    f[start + 10..start + 12].copy_from_slice(&c.to_be_bytes());
                    f.extend_from_slice(piece);
                    self.send_on(route, f, now);
                }
                Ok(())
            }
            (IpAddr::V6(s), IpAddr::V6(d)) => {
                let room = (route.mtu - ipv6::HEADER - 8) & !7;
                let ident = self.rng.u32();
                for (i, piece) in whole.chunks(room).enumerate() {
                    let offset = i * room;
                    let more = offset + piece.len() < whole.len();
                    let mut f = self.start_frame(route, dst);
                    let h = ipv6::Header {
                        src: s,
                        dst: d,
                        next_header: protocol::FRAGMENT,
                        hop_limit: ipv6::DEFAULT_HOP_LIMIT,
                        payload_len: 8 + piece.len(),
                        router_alert: false,
                    };
                    ipv6::write(&mut f, &h);
                    let bits = offset as u16 | u16::from(more);
                    f.extend_from_slice(&[proto, 0]);
                    f.extend_from_slice(&bits.to_be_bytes());
                    f.extend_from_slice(&ident.to_be_bytes());
                    f.extend_from_slice(piece);
                    self.send_on(route, f, now);
                }
                Ok(())
            }
            _ => Err(Error::BadAddress),
        }
    }
}

/// Writes an IPv6 header for neighbour discovery: hop limit 255, as RFC 4861 requires.
pub(super) fn write_nd_header(f: &mut Vec<u8>, src: Ipv6Addr, dst: Ipv6Addr, len: usize) {
    let h = ipv6::Header {
        src,
        dst,
        next_header: protocol::ICMPV6,
        hop_limit: 255,
        payload_len: len,
        router_alert: false,
    };
    ipv6::write(f, &h);
}

/// Which of card `c`'s addresses to send to `dst` from (RFC 6724, section 5, the rules that
/// apply to a host with one interface's addresses to choose from): the same scope as `dst`
/// (link-local for link-local), not tentative, preferred over deprecated, temporary
/// addresses for connections we make (RFC 8981), then the longest prefix in common.
pub(super) fn select_source(c: &Card, dst: Ipv6Addr) -> Option<Ipv6Addr> {
    let dst_link =
        icmpv6::is_link_local(dst) || (dst.is_multicast() && dst.segments()[0] & 0xf == 2);
    c.ipv6
        .iter()
        .filter(|a| a.state != AddressState::Tentative)
        .filter(|a| {
            icmpv6::is_link_local(a.addr) == dst_link || !dst_link && icmpv6::is_link_local(a.addr)
        })
        .max_by_key(|a| {
            let scope_match = icmpv6::is_link_local(a.addr) == dst_link;
            let preferred = a.state == AddressState::Preferred;
            let common = (u128::from(a.addr) ^ u128::from(dst)).leading_zeros();
            (scope_match, preferred, a.temporary, common)
        })
        .map(|a| a.addr)
}
