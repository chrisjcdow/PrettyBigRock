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
use super::{AddressState, Card, CardId, Error, LOOPBACK, Stack};
use crate::time::{Duration, Time};
use crate::wire::{arp, ethernet, icmp, icmpv6, ipv4, ipv6, protocol};
use crate::{Discard, IpAddr, Ipv4Addr, Ipv6Addr, Mac};
use alloc::collections::BTreeMap;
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
    /// The same for anything but TCP, whose errors are easier to forge ([`Stack::sent_that`]).
    pub mtu_datagrams: usize,
    /// It is for an answer to something that came unasked (see `neighbour.rs`).
    pub answering: bool,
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
            if self.linklocal_holds(card, a.sender_ip) {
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
            self.neighbour_says(card, a.sender_ip.into(), Some(a.sender_mac), solicited, true, now);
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
                || config.is_some_and(|i| i.is_broadcast(src))
                || self.card_with(src.into(), None).is_some())
        {
            return Err(Discard::Martian);
        }
        let group =
            dst.is_broadcast() || dst == ALL_HOSTS || config.is_some_and(|i| i.is_broadcast(dst));
        let ours =
            config.is_some_and(|i| dst == i.addr) || (looped && self.is_ours(card, dst.into()));
        // While DHCP is asking for an address, its answers may come addressed to the one being
        // offered (RFC 2131, section 4.1), whatever address the card has meanwhile (one it made for
        // itself, or an old network's); the DHCP client checks they are its own.
        let for_dhcp = c.dhcp.asking() && pkt.protocol == protocol::UDP && !link_group;
        // Not ours (perhaps another card's: the strong host model refuses that too).
        if !(ours || group || for_dhcp) {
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

    /// `rebuilt` says the packet arrived in fragments.
    pub(super) fn receive_ipv6(
        &mut self,
        card: CardId,
        src_mac: Mac,
        link_group: bool,
        p: &[u8],
        rebuilt: bool,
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
        let from_ourselves = src.is_loopback() || self.card_with(src.into(), None).is_some();
        if (from_ourselves && card != LOOPBACK) || src.to_ipv4_mapped().is_some() {
            return Err(Discard::Martian);
        }
        // From `::` only neighbour discovery's duplicate address checks and MLD may come.
        if src.is_unspecified() && pkt.next_header != protocol::ICMPV6 {
            return Err(Discard::Martian);
        }
        let ours = c.ipv6.iter().any(|a| a.addr == dst)
            || (card == LOOPBACK && self.is_ours(card, dst.into()));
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
            let r = self.receive_ipv6(card, src_mac, false, &whole, true, now);
            self.recycle(whole);
            return r;
        }
        match pkt.next_header {
            // Neighbour discovery never needs fragments; hiding it in them is how a forged router
            // advertisement gets past the switch that would stop it (RFC 6980, section 5).
            protocol::ICMPV6
                if (rebuilt || pkt.fragment_header)
                    && pkt.payload.first().is_some_and(|t| (133..=137).contains(t)) =>
            {
                Err(Discard::Forbidden)
            }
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
            return Ok(Route {
                card: LOOPBACK,
                src,
                next: Next::Loop,
                mtu: self.loopback.mtu,
                mtu_datagrams: self.loopback.mtu,
                answering: false,
            });
        }
        // To ourselves: no cable would bring it back.
        if self.card_with(dst, only.filter(|c| *c != LOOPBACK)).is_some() {
            return Ok(Route {
                card: LOOPBACK,
                src: dst,
                next: Next::Loop,
                mtu: self.loopback.mtu,
                mtu_datagrams: self.loopback.mtu,
                answering: false,
            });
        }
        match dst {
            IpAddr::V4(d) => self.route_v4(d, only),
            IpAddr::V6(d) => self.route_v6(d, only),
        }
    }

    /// How to reach `remote` from `local`, for an exchange already under way: whichever address
    /// [`Stack::route`] would start a new one from, this one goes on from the address it has, for
    /// as long as that is ours.
    pub(super) fn route_from(
        &self,
        local: IpAddr,
        remote: IpAddr,
        only: Option<CardId>,
    ) -> Result<Route, Error> {
        // (`only` may be the loopback card, for a link-local address of our own.)
        let only = only.filter(|c| *c != LOOPBACK);
        let route = if local.is_loopback() {
            self.route(remote, None)?
        } else {
            let card = self.card_with(local, only).ok_or(Error::NoNetwork)?;
            // (`remote` may be an address of ours on another card.)
            let own = self.card_with(remote, only).is_some();
            self.route(remote, if own { None } else { Some(card) })?
        };
        let mut route = Route { src: local, ..route };
        self.router_for_source(&mut route, remote);
        Ok(route)
    }

    /// If `route` goes through an IPv6 router, makes it one that announced the prefix its source
    /// address is under, if there is one.
    pub(super) fn router_for_source(&self, route: &mut Route, remote: IpAddr) {
        if let (Next::Neighbour(via), IpAddr::V6(src)) = (route.next, route.src)
            && via != remote
            && let Some(r) = self.card(route.card).router_v6(Some(src))
        {
            route.next = Next::Neighbour(r.into());
        }
    }

    /// The address and card a packet for `to` would go from now: where its answer will come.
    pub fn source_for(&self, to: IpAddr, only: Option<CardId>) -> Option<(IpAddr, CardId)> {
        self.route(to, only).ok().map(|r| (r.src, r.card))
    }

    fn cards(&self) -> impl Iterator<Item = (CardId, &Card)> {
        self.cards.iter().enumerate().map(|(i, c)| (CardId(i as u16), c)).filter(|(_, c)| c.up)
    }

    fn route_v4(&self, d: Ipv4Addr, only: Option<CardId>) -> Result<Route, Error> {
        if d.is_loopback() || d.is_unspecified() {
            return Err(Error::Unreachable);
        }
        let link_local = super::linklocal::is_link_local(d);
        let mut any = false;
        let mut fallback = None;
        for (id, c) in self.cards().filter(|(id, _)| only.is_none_or(|o| o == *id)) {
            let Some(i) = &c.ipv4 else { continue };
            any = true;
            let src = IpAddr::V4(i.addr);
            let (mtu, mtu_datagrams) = self.mtu_for(c, d.into());
            let route = |next| Route { card: id, src, next, mtu, mtu_datagrams, answering: false };
            if d.is_broadcast() || i.is_broadcast(d) {
                return Ok(route(Next::Group(Mac::BROADCAST)));
            }
            if d.is_multicast() {
                return Ok(route(Next::Group(Mac::for_ipv4_multicast(d))));
            }
            if i.on_link(d) {
                return Ok(route(Next::Neighbour(d.into())));
            }
            // 169.254.0.0/16 is on every link and beyond none: straight to it, never through a
            // router (RFC 3927, section 2.6.2), by a card with such an address if there is one.
            let next = if link_local { Some(d) } else { i.router };
            fallback = fallback.or(next.map(|n| route(Next::Neighbour(n.into()))));
        }
        fallback.ok_or(if any { Error::Unreachable } else { Error::NoNetwork })
    }

    fn route_v6(&self, d: Ipv6Addr, only: Option<CardId>) -> Result<Route, Error> {
        if d.is_loopback() || d.is_unspecified() || d.to_ipv4_mapped().is_some() {
            return Err(Error::Unreachable);
        }
        let link_scope =
            icmpv6::is_link_local(d) || (d.is_multicast() && d.segments()[0] & 0xf == 2);
        let mut fallback: Option<Route> = None;
        let mut any = false;
        for (id, c) in self.cards().filter(|(id, _)| only.is_none_or(|o| o == *id)) {
            let direct = link_scope || d.is_multicast() || c.on_link_v6(d);
            // Through a router, the router comes first and then an address under a prefix it
            // announced: with two providers, each drops what comes from the other's addresses (RFC
            // 6724, rule 5.5; RFC 8028).
            let router = if direct { None } else { c.router_v6(None) };
            let Some(src) = select_source(c, d, router) else { continue };
            any = true;
            let (mtu, mtu_datagrams) = self.mtu_for(c, d.into());
            let src = IpAddr::V6(src);
            let route = |next| Route { card: id, src, next, mtu, mtu_datagrams, answering: false };
            if d.is_multicast() {
                return Ok(route(Next::Group(Mac::for_ipv6_multicast(d))));
            }
            if direct {
                return Ok(route(Next::Neighbour(d.into())));
            }
            // Of the first card with an address that means something beyond its link, or failing
            // that of the first with any.
            let global = |s: IpAddr| matches!(s, IpAddr::V6(a) if !icmpv6::is_link_local(a));
            if fallback.is_none_or(|f| !global(f.src) && global(src))
                && let (Some(_), IpAddr::V6(from)) = (router, src)
                // (The best address may after all be under another router's prefix, the first having
                // announced only a private one, say.)
                && let Some(r) = c.router_v6(Some(from))
            {
                fallback = Some(route(Next::Neighbour(r.into())));
            }
        }
        fallback.ok_or(if any { Error::Unreachable } else { Error::NoNetwork })
    }

    /// The largest packet for `dst` from card `c`, for TCP and for anything else: the card's MTU, or
    /// less if a router on the way, or the network's own settings, said so.
    fn mtu_for(&self, c: &Card, dst: IpAddr) -> (usize, usize) {
        let learnt = |m: &BTreeMap<IpAddr, (usize, Time)>| m.get(&dst).map_or(usize::MAX, |m| m.0);
        let tcp = learnt(&self.path_mtu);
        let datagrams = tcp.min(learnt(&self.path_mtu_datagrams));
        let floor = if dst.is_ipv6() { ipv6::MIN_MTU } else { MIN_PATH_MTU_V4 };
        // Routers may announce a smaller MTU for IPv6 on the link.
        // (And DHCP servers for IPv4: networks inside tunnels, as many clouds are, have less.)
        let said = if dst.is_ipv6() { c.slaac.mtu } else { c.dhcp.lease().and_then(|l| l.mtu) };
        let link = said.map_or(c.mtu, |m| m.min(c.mtu));
        let most = |learnt: usize| link.min(learnt).max(floor.min(link));
        (most(tcp), most(datagrams))
    }

    /// Remembers a smaller MTU for `dst` from an ICMP error (never below the floor, never
    /// above what we already use). The caller has checked that the error is about something
    /// we sent.
    pub(super) fn learn_path_mtu(&mut self, dst: IpAddr, mtu: usize, now: Time) {
        let (mtu, full) = remember_mtu(&mut self.path_mtu, dst, mtu, now);
        if full {
            self.limit(super::Limit::PathMtus);
        }
        self.tcp_path_mtu(dst, mtu);
    }

    /// The same from an error about something other than TCP. It is kept apart, and doesn't touch
    /// TCP: such an error is far easier to make up, having no sequence number to guess.
    pub(super) fn learn_datagram_mtu(&mut self, dst: IpAddr, mtu: usize, now: Time) {
        let (_, full) = remember_mtu(&mut self.path_mtu_datagrams, dst, mtu, now);
        if full {
            self.limit(super::Limit::PathMtus);
        }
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
        let mtu = if proto == protocol::TCP { route.mtu } else { route.mtu_datagrams };
        let route = &Route { mtu, ..*route };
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
                // routers fragment, with a fresh identification each (RFC 6864). It is random: a
                // counter would let any stranger count what we send to everyone else.
                let dont_fragment = proto == protocol::TCP;
                let ident = if dont_fragment { 0 } else { self.rng.u16() };
                let h = ipv4::Header {
                    src: s,
                    dst: d,
                    protocol: proto,
                    ttl: ipv4::DEFAULT_TTL,
                    ident,
                    dont_fragment,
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

    /// Sends a finished frame along `route`: straight out for a group, or to the neighbour
    /// once its hardware address is known.
    pub(super) fn send_on(&mut self, route: &Route, f: Vec<u8>, now: Time) {
        match route.next {
            Next::Group(mac) => self.send_frame_to(route.card, mac, f),
            Next::Neighbour(ip) => self.send_to_neighbour(route.card, ip, f, route.answering, now),
            Next::Loop => self.send_frame_to(LOOPBACK, Mac([0; 6]), f),
        }
    }

    /// Sends `f` to neighbour `ip` on `card`, asking for its address first if need be.
    fn send_to_neighbour(
        &mut self,
        card: CardId,
        ip: IpAddr,
        f: Vec<u8>,
        answering: bool,
        now: Time,
    ) {
        // (Each field borrowed on its own, so that one can change while the others are read.)
        let Card { neighbours, routers_v6, ipv4, .. } = self.card_mut(card);
        let router = |a: IpAddr| match a {
            IpAddr::V4(a) => ipv4.as_ref().is_some_and(|i| i.router == Some(a)),
            IpAddr::V6(a) => routers_v6.iter().any(|(r, _)| *r == a),
        };
        let lookup = neighbours.lookup(ip, f, answering, router, now);
        if core::mem::take(&mut neighbours.crowded) {
            self.limit(super::Limit::Neighbours);
        }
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
                // (From a link-local address always by broadcast, so that anyone else using it
                // hears; RFC 3927, section 2.5.)
                let mac = mac.filter(|_| !super::linklocal::is_link_local(sender_ip));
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
                let Some(src) = select_source(c, target, None) else { return };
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
                let ident = self.rng.u16();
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

/// Keeps a path's MTU in `table`, never more than was known already. Answers what is known now, and
/// whether the table was full, so that the one learnt longest ago made room.
fn remember_mtu(
    table: &mut BTreeMap<IpAddr, (usize, Time)>,
    dst: IpAddr,
    mtu: usize,
    now: Time,
) -> (usize, bool) {
    let floor = if dst.is_ipv6() { ipv6::MIN_MTU } else { MIN_PATH_MTU_V4 };
    let full = table.len() >= MAX_PATH_MTUS && !table.contains_key(&dst);
    if full {
        let oldest = table.iter().min_by_key(|(_, (_, until))| *until).map(|e| *e.0);
        table.remove(&oldest.unwrap_or(dst));
    }
    let e = table.entry(dst).or_insert((usize::MAX, now));
    *e = (e.0.min(mtu.max(floor)), now + PATH_MTU_FOR);
    (e.0, full)
}

/// What kind of address `a` is, as far as reaching one kind from another goes (RFC 6724's policy
/// table, section 2.1): a private one (fd00::/8 and the like) is of no use for reaching the
/// internet, nor those of the old ways of carrying IPv6 over IPv4.
fn label(a: Ipv6Addr) -> u8 {
    match a.segments() {
        [s, ..] if s & 0xfe00 == 0xfc00 => 13,
        [0x2002, ..] => 2,
        [0x2001, 0, ..] => 5,
        _ => 1,
    }
}

/// Which of card `c`'s addresses to send to `dst` from, through `router` if one is given (RFC
/// 6724, section 5, the rules that apply to a host with one interface's addresses to choose from):
/// the same scope as `dst` (link-local for link-local), not tentative, the same kind of address,
/// preferred over deprecated, one the router gave the prefix of, temporary addresses for connections
/// we make (RFC 8981), then the longest prefix in common. (The kind comes sooner than in the RFC: a
/// deprecated address that can be answered is better than a private one that can't.)
pub(super) fn select_source(c: &Card, dst: Ipv6Addr, router: Option<Ipv6Addr>) -> Option<Ipv6Addr> {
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
            let kind = label(a.addr) == label(dst);
            let preferred = a.state == AddressState::Preferred;
            let from_router = router.is_some_and(|r| c.slaac.announced_by(a.addr, r));
            let common = (u128::from(a.addr) ^ u128::from(dst)).leading_zeros();
            (scope_match, kind, preferred, from_router, a.temporary, common)
        })
        .map(|a| a.addr)
}
