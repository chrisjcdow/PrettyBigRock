// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The stack: every card, address, neighbour and socket, driven from outside (note 0038,
//! decision 1).
//!
//! The service calls [`Stack::receive`] with each frame a card delivers, [`Stack::poll`] when
//! the time it last returned comes, and the socket calls when apps ask; after each it takes
//! the frames to send from [`Stack::transmit`] and the news from [`Stack::event`]. Nothing here
//! blocks, sleeps or reads a clock.
//!
//! Everything is bounded (note 0038, section 7): each table has a limit, and reaching it drops
//! the newcomer, counts it, and reports the limit once as an [`Event::Limit`].
//!
//! The tables are ordered maps (`BTreeMap`) rather than hash tables: their worst case is the
//! same as their usual case whatever keys arrive, so a flood of chosen addresses can't slow a
//! lookup, which is what keying a hash table with a secret would otherwise have to ensure.

mod dhcp;
mod icmp;
mod ip;
mod linklocal;
mod neighbour;
mod reassembly;
mod slaac;
mod tcp;
#[cfg(test)]
mod tests;
mod udp;

use crate::rng::Rng;
use crate::time::{Duration, Time, earliest};
use crate::wire::ethernet;
use crate::{Discard, IpAddr, Ipv4Addr, Ipv6Addr, Mac};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;
use neighbour::Neighbours;
use reassembly::Reassembly;

pub use dhcp::Lease;
pub use icmp::PingId;
pub use tcp::buffers::{Buffers, SharedBuffers, VecBuffers};
pub use tcp::{ListenerId, MAX_CONNECTIONS as MAX_TCP_CONNECTIONS, TcpId, TcpState};
pub use udp::{Datagram, UdpId};

/// A card the stack was given, by the order cards were added.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CardId(pub u16);

/// A DNS server, and the card to ask it on when its address means something on that card only
/// (an IPv6 link-local address, `fe80::1` say, which many home routers announce).
pub type DnsServer = (IpAddr, Option<CardId>);

/// The loopback card, which every stack has: 127.0.0.1 (all of 127.0.0.0/8) and ::1, and what
/// this machine sends to any other address of its own. What is
/// sent to it comes straight back in, through the same code as everything else, when the
/// service takes frames with [`Stack::transmit`]. It is never one of the service's cards.
pub const LOOPBACK: CardId = CardId(u16::MAX);

/// What can go wrong with a request from a program (note 0038, section 6's `NetworkError`, less
/// what only the service knows, such as the grant).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// No address to send from yet.
    NoNetwork,
    /// No route to the destination.
    Unreachable,
    /// The port is taken.
    PortInUse,
    /// A limit was reached.
    TooMany,
    /// The message is larger than the protocol can carry.
    TooBig,
    /// No such socket (closed, or never opened).
    NotFound,
    /// The address can't be used for this (sending to a multicast address over TCP, say).
    BadAddress,
    /// No answer came in time.
    TimedOut,
    /// The other end refused the connection (nothing listens there).
    Refused,
    /// The other end reset the connection.
    Reset,
}

/// News for the service, taken with [`Stack::event`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A UDP socket has datagrams waiting (said once until they're all read).
    UdpReadable(UdpId),
    /// An ICMP error arrived about a datagram a UDP socket sent.
    UdpError {
        /// The socket.
        socket: UdpId,
        /// Where the datagram was going.
        to: IpAddr,
        /// What the error said.
        error: Error,
    },
    /// A ping was answered (`Ok` with the round trip) or wasn't, in time.
    Ping {
        /// Which.
        id: PingId,
        /// The round trip, or why there was none.
        result: Result<Duration, Error>,
    },
    /// A limit of section 7 was reached for the first time since the stack started.
    Limit(Limit),
    /// A card's addresses changed (DHCP gave or took one, SLAAC made or dropped one): the
    /// service looks again at [`Stack::ipv4`], [`Stack::ipv6`] and [`Stack::lease`].
    AddressesChanged(CardId),
    /// A connection we opened is open. Nothing its app has written is sent until
    /// [`Stack::tcp_ready`] (or a shutdown) says to go on: whoever asked for it may have lost
    /// the right to it meanwhile.
    TcpConnected(TcpId),
    /// A listener has a connection waiting: take it with [`Stack::tcp_accept`].
    TcpIncoming(ListenerId),
    /// A connection has data to read, or the other end has finished (said once until the app
    /// calls [`Stack::tcp_ready`]).
    TcpReadable(TcpId),
    /// Room was freed in a connection's send buffer (said once until [`Stack::tcp_ready`]).
    TcpWritable(TcpId),
    /// A connection is gone, and why (`None`: closed normally). Its id means nothing after.
    TcpClosed {
        /// Which.
        id: TcpId,
        /// Why, if not normally.
        error: Option<Error>,
    },
}

/// The limits of note 0038, section 7, as reported in [`Event::Limit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Limit {
    /// A card's neighbour cache is full.
    Neighbours,
    /// Fragments being reassembled.
    Fragments,
    /// ICMP errors or echo replies, by rate.
    IcmpRate,
    /// Sockets in all.
    Sockets,
    /// A socket's queue of datagrams waiting.
    SocketQueue,
    /// Frames waiting to be sent.
    Outbox,
    /// Pings waiting for an answer.
    Pings,
    /// Remembered path MTUs.
    PathMtus,
    /// A card's IPv6 addresses.
    Addresses,
}

/// How many [`Limit`]s there are.
const LIMITS: usize = 9;

/// The most IPv6 routers remembered on a card.
const MAX_ROUTERS: usize = 8;

/// The most frames waiting to be taken by [`Stack::transmit`]. The service takes them all
/// after every call, so this is only reached if it stops doing so.
pub const MAX_OUTBOX: usize = 4096;
/// The most bytes in them: frames looped back may be 64 KiB each.
const MAX_OUTBOX_BYTES: usize = 8 * 1024 * 1024;
/// How much one call of [`Stack::transmit`] may loop back: two busy programs talking to each other
/// on this machine would otherwise keep it from ever returning.
const LOOP_AT_ONCE: usize = 1024 * 1024;
/// The most spare buffers kept for reuse, and the largest kept (a card's largest frame).
const MAX_SPARE: usize = 256;
const MAX_SPARE_SIZE: usize = 10_000;

/// Numbers for `pbr.sysinfo`: what arrived, what was sent, and why packets were refused.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Frames received.
    pub received: u64,
    /// Frames queued to send.
    pub sent: u64,
    /// Packets refused, by [`Discard`] reason (`reason as usize`).
    pub discarded: [u64; 8],
    /// Times each [`Limit`] was reached.
    pub limits: [u64; LIMITS],
}

/// A card's IPv4 settings (from DHCP, or set by hand in tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ipv4Config {
    /// Our address.
    pub addr: Ipv4Addr,
    /// How many leading bits are the network's.
    pub prefix_len: u8,
    /// The router packets for other networks go to.
    pub router: Option<Ipv4Addr>,
}

impl Ipv4Config {
    /// Whether `a` is on this network (and so reached directly).
    pub fn on_link(&self, a: Ipv4Addr) -> bool {
        prefix_v4(self.addr, self.prefix_len) == prefix_v4(a, self.prefix_len)
    }

    /// Whether `a` is this network's broadcast address, the last one it has. A network of two
    /// addresses, or of one, has none (RFC 3021): both are machines.
    pub fn is_broadcast(&self, a: Ipv4Addr) -> bool {
        let host_bits = 32 - u32::from(self.prefix_len.min(32));
        let mask = if host_bits == 32 { u32::MAX } else { (1u32 << host_bits) - 1 };
        host_bits > 1 && u32::from(a) == u32::from(self.addr) | mask
    }
}

fn prefix_v4(a: Ipv4Addr, len: u8) -> u32 {
    let len = u32::from(len.min(32));
    if len == 0 { 0 } else { u32::from(a) & (u32::MAX << (32 - len)) }
}

/// Whether the first `len` bits of `a` and `b` agree.
pub fn same_prefix_v6(a: Ipv6Addr, b: Ipv6Addr, len: u8) -> bool {
    let (a, b) = (u128::from(a), u128::from(b));
    let len = u32::from(len.min(128));
    len == 0 || (a ^ b) >> (128 - len) == 0
}

/// The state of one of our IPv6 addresses (RFC 4862).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressState {
    /// Being checked for duplicates: not yet ours to use.
    Tentative,
    /// Ours, and preferred for new connections.
    Preferred,
    /// Still ours, but new connections should use another.
    Deprecated,
}

/// One of a card's IPv6 addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv6Address {
    /// The address.
    pub addr: Ipv6Addr,
    /// Its prefix's length.
    pub prefix_len: u8,
    /// Its state.
    pub state: AddressState,
    /// A temporary address (RFC 8981), preferred for connections we make.
    pub temporary: bool,
}

/// A card and what the stack knows on it.
struct Card {
    mac: Mac,
    /// The largest IP packet the card sends.
    mtu: usize,
    up: bool,
    ipv4: Option<Ipv4Config>,
    ipv6: Vec<Ipv6Address>,
    /// IPv6 routers that may be the default route, and until when.
    routers_v6: Vec<(Ipv6Addr, Time)>,
    neighbours: Neighbours,
    dhcp: dhcp::Client,
    slaac: slaac::Slaac,
    linklocal: linklocal::LinkLocal,
}

impl Card {
    /// Whether `a` is reached on this card directly, not through a router: when a router said so
    /// of its prefix, or it is under an address set by hand. An address we made ourselves under
    /// an announced prefix says nothing about its neighbours (RFC 5942, section 4): where
    /// machines are kept apart, each reaches the others only through the router.
    fn on_link_v6(&self, a: Ipv6Addr) -> bool {
        let by_hand = |x: &&Ipv6Address| !x.temporary && !self.slaac.made(x.addr);
        self.slaac.on_link(a)
            || self.ipv6.iter().filter(by_hand).any(|x| same_prefix_v6(x.addr, a, x.prefix_len))
    }

    /// The IPv6 router to send through: the first of those that seem to work best, or, to send from
    /// an address there is already (`src`), of those that announced its prefix.
    fn router_v6(&self, src: Option<Ipv6Addr>) -> Option<Ipv6Addr> {
        let routers = self.routers_v6.iter().map(|(r, _)| *r);
        routers.min_by_key(|r| {
            let rank = self.neighbours.router_rank((*r).into());
            match src {
                Some(a) => (u8::from(!self.slaac.announced_by(a, *r)), rank),
                None => (rank, u8::from(!self.slaac.announces(*r))),
            }
        })
    }
}

/// The whole stack.
pub struct Stack {
    cards: Vec<Card>,
    rng: Rng,
    outbox: VecDeque<(CardId, Vec<u8>)>,
    outbox_bytes: usize,
    spare: Vec<Vec<u8>>,
    events: VecDeque<Event>,
    counters: Counters,
    reported: [bool; LIMITS],
    reassembly: Reassembly,
    icmp: icmp::Icmp,
    udp: udp::Udp,
    /// Path MTUs learnt from ICMP, by destination, and until when (RFC 1191, RFC 8201).
    path_mtu: BTreeMap<IpAddr, (usize, Time)>,
    /// The same, learnt from errors about anything but TCP, and used for that only.
    path_mtu_datagrams: BTreeMap<IpAddr, (usize, Time)>,
    /// The secret stable IPv6 addresses are made from (RFC 7217).
    stable_secret: [u8; 32],
    tcp: tcp::Tcp,
    /// DNS servers given by hand (tests, fixed settings), asked before those learnt.
    fixed_dns: Vec<IpAddr>,
    loopback: Card,
    /// The latest time the stack was given (for frames looped back while being taken).
    clock: Time,
}

impl Stack {
    /// A stack with no cards. `seed` must be random (from note 0036's generator), except in
    /// tests.
    pub fn new(seed: [u8; 32]) -> Stack {
        let mut rng = Rng::new(seed);
        let stable_secret = rng.secret();
        let tcp = tcp::Tcp::new(rng.secret());
        Stack {
            cards: Vec::new(),
            rng,
            outbox: VecDeque::new(),
            outbox_bytes: 0,
            spare: Vec::new(),
            events: VecDeque::new(),
            counters: Counters::default(),
            reported: [false; LIMITS],
            reassembly: Reassembly::default(),
            icmp: icmp::Icmp::default(),
            udp: udp::Udp::default(),
            path_mtu: BTreeMap::new(),
            path_mtu_datagrams: BTreeMap::new(),
            stable_secret,
            tcp,
            fixed_dns: Vec::new(),
            loopback: Card {
                mac: Mac([0; 6]),
                mtu: 65535,
                up: true,
                ipv4: Some(Ipv4Config { addr: Ipv4Addr::LOCALHOST, prefix_len: 8, router: None }),
                ipv6: alloc::vec![Ipv6Address {
                    addr: Ipv6Addr::LOCALHOST,
                    prefix_len: 128,
                    state: AddressState::Preferred,
                    temporary: false,
                }],
                routers_v6: Vec::new(),
                neighbours: Neighbours::default(),
                dhcp: dhcp::Client::default(),
                slaac: slaac::Slaac::default(),
                linklocal: linklocal::LinkLocal::default(),
            },
            clock: Time(0),
        }
    }

    /// Adds a card with hardware address `mac` whose frames carry at most `mtu` bytes of IP.
    pub fn add_card(&mut self, mac: Mac, mtu: usize) -> CardId {
        let id = CardId(self.cards.len() as u16);
        // How long a confirmed neighbour counts as reachable: a random time between half and
        // one and a half times the usual 30 seconds (RFC 4861, section 6.3.2), so machines
        // don't all check their neighbours again at once.
        let base = neighbour::REACHABLE.0;
        let reachable = Duration(base / 2 + self.rng.below(base));
        let mut neighbours = Neighbours::default();
        neighbours.reachable_for(reachable);
        self.cards.push(Card {
            mac,
            mtu: mtu.clamp(576, 9000),
            up: false,
            ipv4: None,
            ipv6: Vec::new(),
            routers_v6: Vec::new(),
            neighbours,
            dhcp: dhcp::Client::default(),
            slaac: slaac::Slaac::default(),
            linklocal: linklocal::LinkLocal::default(),
        });
        id
    }

    /// Tells the stack a card's link came up or went down. Coming up starts DHCP; going down
    /// stops it and forgets the card's neighbours (they may be different machines when it
    /// comes back).
    pub fn set_link(&mut self, card: CardId, up: bool, now: Time) {
        let Some(c) = self.cards.get_mut(usize::from(card.0)) else { return };
        let was = c.up;
        c.up = up;
        match (was, up) {
            (false, true) => {
                self.dhcp_start(card, now);
                self.slaac_start(card, now);
                self.linklocal_start(card, now);
            }
            (true, false) => {
                self.card_mut(card).neighbours.forget();
                self.dhcp_stop(card);
                self.slaac_stop(card);
                self.linklocal_down(card);
                // Its addresses and servers no longer count, and whoever uses them should know.
                self.events.push_back(Event::AddressesChanged(card));
            }
            _ => {}
        }
    }

    /// Sets up a card without DHCP (tests, and fixed addresses in M14): its link up, its
    /// IPv4 settings given.
    pub fn set_link_static(&mut self, card: CardId, config: Option<Ipv4Config>) {
        if let Some(c) = self.cards.get_mut(usize::from(card.0)) {
            c.up = true;
            c.ipv4 = config;
        }
    }

    /// Sets (or clears) a card's IPv4 settings. DHCP does this; tests and fixed addresses (M14)
    /// call it directly.
    pub fn set_ipv4(&mut self, card: CardId, config: Option<Ipv4Config>) {
        if let Some(c) = self.cards.get_mut(usize::from(card.0)) {
            c.ipv4 = config;
        }
    }

    /// A card's IPv4 settings.
    pub fn ipv4(&self, card: CardId) -> Option<&Ipv4Config> {
        self.cards.get(usize::from(card.0))?.ipv4.as_ref()
    }

    /// The cards whose link is up.
    pub fn cards_up(&self) -> Vec<CardId> {
        let up = self.cards.iter().enumerate().filter(|(_, c)| c.up);
        up.map(|(i, _)| CardId(i as u16)).collect()
    }

    /// Adds an IPv6 address to a card as already checked (SLAAC adds its own after duplicate
    /// address detection; tests call this).
    pub fn add_ipv6(&mut self, card: CardId, addr: Ipv6Address) {
        if let Some(c) = self.cards.get_mut(usize::from(card.0)) {
            c.ipv6.retain(|a| a.addr != addr.addr);
            c.ipv6.push(addr);
        }
    }

    /// A card's IPv6 addresses.
    pub fn ipv6(&self, card: CardId) -> &[Ipv6Address] {
        self.cards.get(usize::from(card.0)).map_or(&[], |c| &c.ipv6)
    }

    /// Adds an IPv6 default router on `card` until `until` (router advertisements do this).
    pub fn add_ipv6_router(&mut self, card: CardId, router: Ipv6Addr, until: Time) {
        if let Some(c) = self.cards.get_mut(usize::from(card.0)) {
            // (In its place, if it is there: the first is the one used, and changing over at each
            // advertisement would send one connection's packets now this way, now that.)
            if let Some(known) = c.routers_v6.iter_mut().find(|(r, _)| *r == router) {
                known.1 = until;
                return;
            }
            if c.routers_v6.len() >= MAX_ROUTERS {
                // The one that seems to work least, or was going to be forgotten first, goes.
                let rank = |(r, t): &(Ipv6Addr, Time)| {
                    (core::cmp::Reverse(c.neighbours.router_rank((*r).into())), *t)
                };
                let worst = c.routers_v6.iter().enumerate().min_by_key(|(_, r)| rank(r));
                if let Some((i, _)) = worst {
                    c.routers_v6.remove(i);
                }
            }
            c.routers_v6.push((router, until));
        }
    }

    /// The IPv6 routers a card may send through (from router advertisements).
    pub fn ipv6_routers(&self, card: CardId) -> Vec<Ipv6Addr> {
        self.cards
            .get(usize::from(card.0))
            .map_or(Vec::new(), |c| c.routers_v6.iter().map(|(r, _)| *r).collect())
    }

    /// Sets DNS servers by hand, asked before those DHCP and routers name.
    pub fn set_dns_servers(&mut self, servers: &[IpAddr]) {
        self.fixed_dns = servers.to_vec();
    }

    /// A random number from the stack's generator, for protocols built on it (DNS's IDs).
    pub fn random_u16(&mut self) -> u16 {
        self.rng.u16()
    }

    /// Mixes more random bytes into the generator ([`Rng::add`]).
    pub fn add_random(&mut self, seed: &[u8; 32]) {
        self.rng.add(seed);
    }

    /// Fills `out` with random bytes from the same generator.
    pub fn random_bytes(&mut self, out: &mut [u8]) {
        self.rng.fill(out);
    }

    /// Whether some card can reach beyond its own link over IPv6: an address that is
    /// preferred and not link-local, and a router (RFC 6724's reason to prefer IPv6).
    pub fn has_ipv6_beyond_link(&self) -> bool {
        self.cards.iter().any(|c| {
            c.up && !c.routers_v6.is_empty()
                && c.ipv6.iter().any(|a| {
                    a.state == AddressState::Preferred
                        && !crate::wire::icmpv6::is_link_local(a.addr)
                })
        })
    }

    /// Whether `a` is on this machine's own networks (note 0038, section 5's `network local`):
    /// a loopback address; a link-local one (169.254.0.0/16, fe80::/10); a multicast address
    /// that stays on the link (224.0.0.0/24, ff02::/16 and narrower scopes); the broadcast
    /// address; or an address on the prefix of a card whose link is up, from DHCP or a router
    /// advertisement. An app granted only `local` may send to these and nowhere else.
    pub fn is_local(&self, a: IpAddr) -> bool {
        if a.is_loopback() {
            return true;
        }
        match a {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                v4 == Ipv4Addr::BROADCAST
                    || linklocal::is_link_local(v4)
                    || (o[0], o[1], o[2]) == (224, 0, 0)
                    || self.cards.iter().any(|c| {
                        c.up && c.ipv4.as_ref().is_some_and(|i| i.on_link(v4) || i.is_broadcast(v4))
                    })
            }
            IpAddr::V6(v6) => {
                // A multicast address's scope is its second byte's low four bits: 1 is this
                // machine, 2 the link (RFC 4291, section 2.7).
                let o = v6.octets();
                (o[0] == 0xff && o[1] & 0x0f <= 2)
                    || crate::wire::icmpv6::is_link_local(v6)
                    || self.cards.iter().any(|c| c.up && c.on_link_v6(v6))
            }
        }
    }

    /// The multicast hardware addresses `card` must receive, beyond its own and broadcast, for
    /// the card's filter (`pbr.net`'s `set_multicast`): IPv6's all-nodes group, and the
    /// solicited-node group of each of its IPv6 addresses, tentative ones included (duplicate
    /// address detection listens there; RFC 4862). The service sets them again when
    /// [`Event::AddressesChanged`] says the addresses changed. In order, without repeats.
    pub fn multicast_macs(&self, card: CardId) -> Vec<Mac> {
        let Some(c) = self.cards.get(usize::from(card.0)) else { return Vec::new() };
        let mut macs: Vec<Mac> = core::iter::once(ip::ALL_NODES)
            .chain(c.ipv6.iter().map(|a| crate::wire::icmpv6::solicited_node(a.addr)))
            .map(Mac::for_ipv6_multicast)
            .collect();
        macs.sort();
        macs.dedup();
        macs
    }

    /// The counters.
    pub fn counters(&self) -> &Counters {
        &self.counters
    }

    /// The next frame to send, and the card to send it on. Give the buffer back with
    /// [`Stack::recycle`] once it is sent, so it is reused. `None` may also mean that a good deal has
    /// been looped back and others should have a turn: [`Stack::has_frames`] tells.
    pub fn transmit(&mut self) -> Option<(CardId, Vec<u8>)> {
        let mut looped = 0;
        while looped < LOOP_AT_ONCE {
            let (card, f) = self.outbox.pop_front()?;
            self.outbox_bytes -= f.len();
            if card != LOOPBACK {
                return Some((card, f));
            }
            // Looped back: in again at once.
            looped += f.len();
            let now = self.clock;
            self.receive(LOOPBACK, &f, now);
            self.recycle(f);
        }
        None
    }

    /// Whether frames are waiting to be taken with [`Stack::transmit`].
    pub fn has_frames(&self) -> bool {
        !self.outbox.is_empty()
    }

    /// Gives back a buffer from [`Stack::transmit`].
    pub fn recycle(&mut self, mut buf: Vec<u8>) {
        if self.spare.len() < MAX_SPARE && buf.capacity() <= MAX_SPARE_SIZE {
            buf.clear();
            self.spare.push(buf);
        }
    }

    /// The next piece of news.
    pub fn event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// Handles a frame that arrived on `card` at `now`.
    pub fn receive(&mut self, card: CardId, frame: &[u8], now: Time) {
        self.counters.received += 1;
        self.clock = self.clock.max(now);
        if card != LOOPBACK && usize::from(card.0) >= self.cards.len() {
            return;
        }
        let c = self.card(card);
        // Frames may still be waiting from before the link went down; what they would start (an
        // address from a router's advertisement, say) has no business on a card that is down.
        if !c.up {
            return self.discard(Discard::NotForUs);
        }
        let f = match ethernet::parse(frame) {
            Ok(f) => f,
            Err(d) => return self.discard(d),
        };
        // The card filters by address, but may be told to take everything; we take only
        // what is for us: our address, broadcast, or a multicast group (each protocol checks
        // its own groups).
        if f.dst != c.mac && !f.dst.is_group() {
            return self.discard(Discard::NotForUs);
        }
        // Our own frame, sent back to us by cabling in a loop or an access point that repeats what
        // it hears: taken for a neighbour's, our own check for a duplicate address would say
        // there is one.
        if f.src == c.mac && card != LOOPBACK {
            return self.discard(Discard::Martian);
        }
        let result = match f.ethertype {
            ethernet::ethertype::ARP => self.receive_arp(card, f.payload, now),
            ethernet::ethertype::IPV4 => self.receive_ipv4(card, f.dst.is_group(), f.payload, now),
            ethernet::ethertype::IPV6 => {
                self.receive_ipv6(card, f.src, f.dst.is_group(), f.payload, false, now)
            }
            _ => Err(Discard::Unsupported),
        };
        if let Err(d) = result {
            self.discard(d);
        }
    }

    /// Runs every timer due by `now`, and answers when to call again (`None`: nothing is
    /// waiting on time).
    pub fn poll(&mut self, now: Time) -> Option<Time> {
        self.clock = self.clock.max(now);
        self.poll_neighbours(now);
        self.poll_dhcp(now);
        self.poll_slaac(now);
        self.poll_linklocal(now);
        self.poll_reassembly(now);
        self.poll_pings(now);
        self.poll_tcp(now);
        self.path_mtu.retain(|_, (_, until)| *until > now);
        self.path_mtu_datagrams.retain(|_, (_, until)| *until > now);
        let mut next = None;
        for c in self.cards.iter().filter(|c| c.up) {
            next = earliest(next, c.neighbours.next_deadline());
            next = earliest(next, c.dhcp.next_deadline());
            next = earliest(next, c.slaac.next_deadline(now));
            next = earliest(next, c.linklocal.next_deadline());
        }
        next = earliest(next, self.reassembly.next_deadline());
        next = earliest(next, self.icmp.next_deadline());
        next = earliest(next, self.tcp.next_deadline());
        next
    }

    // ---- shared helpers

    fn discard(&mut self, d: Discard) {
        self.counters.discarded[d as usize] += 1;
    }

    /// Counts a limit reached, and reports it the first time.
    fn limit(&mut self, l: Limit) {
        self.counters.limits[l as usize] += 1;
        if !self.reported[l as usize] {
            self.reported[l as usize] = true;
            self.events.push_back(Event::Limit(l));
        }
    }

    fn card(&self, id: CardId) -> &Card {
        if id == LOOPBACK { &self.loopback } else { &self.cards[usize::from(id.0)] }
    }

    fn card_mut(&mut self, id: CardId) -> &mut Card {
        if id == LOOPBACK { &mut self.loopback } else { &mut self.cards[usize::from(id.0)] }
    }

    /// An empty buffer, reused if one is spare.
    fn buffer(&mut self) -> Vec<u8> {
        self.spare.pop().unwrap_or_default()
    }

    /// Queues a finished frame.
    fn queue(&mut self, card: CardId, mut frame: Vec<u8>) {
        if self.outbox.len() >= MAX_OUTBOX || self.outbox_bytes + frame.len() > MAX_OUTBOX_BYTES {
            self.limit(Limit::Outbox);
            self.recycle(frame);
            return;
        }
        ethernet::pad(&mut frame);
        self.counters.sent += 1;
        self.outbox_bytes += frame.len();
        self.outbox.push_back((card, frame));
    }

    /// The card that is up and has address `a` (only `only`, if given).
    fn card_with(&self, a: IpAddr, only: Option<CardId>) -> Option<CardId> {
        let mut up = (0..self.cards.len()).map(|i| CardId(i as u16));
        up.find(|c| only.is_none_or(|o| o == *c) && self.card(*c).up && self.is_ours(*c, a))
    }

    /// Takes in what neighbour `ip` said about itself ([`Neighbours::answer`]), and sends what was
    /// waiting to know it.
    fn neighbour_says(
        &mut self,
        card: CardId,
        ip: IpAddr,
        mac: Option<Mac>,
        solicited: bool,
        override_: bool,
        now: Time,
    ) {
        let said = self.card_mut(card).neighbours.answer(ip, mac, solicited, override_, now);
        if let Some((to, frames)) = said {
            for f in frames {
                self.send_frame_to(card, to, f);
            }
        }
    }

    /// Whether `a` is one of `card`'s addresses (IPv6 ones only when no longer tentative).
    fn is_ours(&self, card: CardId, a: IpAddr) -> bool {
        // On the loopback card, every loopback address (all of 127.0.0.0/8), and any card's, since
        // that is how this machine reaches itself.
        if card == LOOPBACK {
            return a.is_loopback() || self.card_with(a, None).is_some();
        }
        let c = self.card(card);
        match a {
            IpAddr::V4(v4) => c.ipv4.as_ref().is_some_and(|i| i.addr == v4),
            IpAddr::V6(v6) => {
                c.ipv6.iter().any(|x| x.addr == v6 && x.state != AddressState::Tentative)
            }
        }
    }
}
