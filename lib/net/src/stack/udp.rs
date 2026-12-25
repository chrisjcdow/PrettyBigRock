// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! UDP sockets: a port each, and a queue of datagrams that arrived for it.
//!
//! A port chosen by the stack (asked for as 0) is picked at random from the dynamic range
//! 49152 to 65535 (RFC 6335), as RFC 6056 advises, so a stranger can't guess which port a DNS
//! question will come from and forge its answer (RFC 5452). Each queue is bounded; datagrams
//! beyond it are dropped and counted, as UDP allows. A datagram to a port nobody holds is
//! answered with "port unreachable", unless it was sent to a group.
//!
//! **An exchange keeps its address.** A socket remembers, for each address it talks to, which of ours
//! it was spoken to at, or last sent from, and goes on from there: a server asked at its published
//! address must not answer from the day's temporary one, or by another card, or the answer isn't
//! recognised.
//!
//! **A port the stack chose hears only answers**: datagrams from the addresses its socket has sent
//! to. An app needs the right to listen on a port to be reached on one (note 0038, section 5), and
//! without this rule any socket would be such a port, only with a number to be guessed or told.

use super::{CardId, Error, Event, Limit, Stack};
use crate::checksum::pseudo;
use crate::time::Time;
use crate::wire::{icmp, icmpv6, protocol, udp};
use crate::{Discard, IpAddr};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

/// A UDP socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UdpId(pub u32);

/// A datagram that arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Datagram {
    /// The sender.
    pub from: IpAddr,
    /// The sender's port.
    pub port: u16,
    /// Whom it was sent to: our address, or a group's.
    pub to: IpAddr,
    /// The card it came in on.
    pub card: CardId,
    /// The message.
    pub data: Vec<u8>,
}

/// The most UDP sockets.
pub const MAX_SOCKETS: usize = 16384;
/// The most datagrams waiting in one socket.
pub const MAX_QUEUE: usize = 64;
/// The most bytes waiting in one socket.
pub const MAX_QUEUE_BYTES: usize = 256 * 1024;
/// The most bytes waiting in all the sockets of one owner. A socket's own limit isn't enough:
/// an app may have hundreds, and the memory is the network service's.
pub const MAX_UNREAD_EACH: usize = 4 * 1024 * 1024;
/// The largest datagram (65,535 less the IPv4 and UDP headers).
pub const MAX_DATAGRAM: usize = 65507;
/// Where ports the stack chooses come from.
const DYNAMIC: core::ops::RangeInclusive<u16> = 49152..=65535;

/// Another machine a socket talks to.
struct Peer {
    /// When it was last heard from or sent to (by the socket's counter).
    used: u64,
    /// Whether anything was sent to it.
    sent: bool,
    /// The address of ours this goes on at.
    local: Option<IpAddr>,
}

/// The most of those a socket remembers; the one longest unused is forgotten.
const MAX_PEERS: usize = 256;

struct Socket {
    port: u16,
    owner: u64,
    /// Whether the port was asked for by number, and so hears from anyone.
    listening: bool,
    peers: BTreeMap<IpAddr, Peer>,
    uses: u64,
    queue: VecDeque<Datagram>,
    bytes: usize,
    /// Whether [`Event::UdpReadable`] was sent and the queue not emptied since.
    told: bool,
}

#[derive(Default)]
pub(super) struct Udp {
    sockets: BTreeMap<UdpId, Socket>,
    ports: BTreeMap<u16, UdpId>,
    /// The bytes waiting, by owner.
    unread: BTreeMap<u64, usize>,
    next: u32,
}

impl Socket {
    /// Remembers an exchange with `with`, at our address `local`. On a port the stack chose, one a
    /// stranger began never pushes out one we did; a server, all of whose are begun by strangers,
    /// forgets the one longest quiet.
    fn talks_to(&mut self, with: IpAddr, local: Option<IpAddr>, sent: bool) {
        self.uses += 1;
        let used = self.uses;
        if let Some(p) = self.peers.get_mut(&with) {
            *p = Peer { used, sent: p.sent || sent, local };
            return;
        }
        if self.peers.len() >= MAX_PEERS {
            let ours = |p: &Peer| p.sent && !self.listening;
            let oldest = self.peers.iter().min_by_key(|(_, p)| (ours(p), p.used));
            match oldest.map(|(a, p)| (*a, ours(p))) {
                Some((_, true)) if !sent => return,
                Some((a, _)) => _ = self.peers.remove(&a),
                None => {}
            }
        }
        self.peers.insert(with, Peer { used, sent, local });
    }
}

impl Udp {
    /// `bytes` of `owner`'s were read, or thrown away.
    fn freed(&mut self, owner: u64, bytes: usize) {
        if let Some(n) = self.unread.get_mut(&owner) {
            *n -= bytes;
            if *n == 0 {
                self.unread.remove(&owner);
            }
        }
    }
}

impl Stack {
    /// Opens a UDP socket of the service's own on `port` (0: one the stack chooses).
    pub fn udp_open(&mut self, port: u16) -> Result<UdpId, Error> {
        self.udp_open_for(0, port)
    }

    /// The same for `owner`, any number that tells one app from another: what waits unread in
    /// all of an owner's sockets has a limit ([`MAX_UNREAD_EACH`]).
    pub fn udp_open_for(&mut self, owner: u64, port: u16) -> Result<UdpId, Error> {
        if self.udp.sockets.len() >= MAX_SOCKETS {
            self.limit(Limit::Sockets);
            return Err(Error::TooMany);
        }
        let listening = port != 0;
        // DHCP's client port is the stack's own.
        if port == crate::wire::dhcp::CLIENT_PORT {
            return Err(Error::PortInUse);
        }
        let port = if port == 0 {
            // A random free port; with at most 16,384 sockets in 16,384 ports, a free one is
            // found by a random start and a walk.
            let span = u32::from(DYNAMIC.end() - DYNAMIC.start()) + 1;
            let start = self.rng.below(u64::from(span)) as u32;
            (0..span)
                .map(|i| DYNAMIC.start() + ((start + i) % span) as u16)
                .find(|p| !self.udp.ports.contains_key(p))
                .ok_or(Error::TooMany)?
        } else if self.udp.ports.contains_key(&port) {
            return Err(Error::PortInUse);
        } else {
            port
        };
        self.udp.next = self.udp.next.wrapping_add(1);
        let id = UdpId(self.udp.next);
        self.udp.ports.insert(port, id);
        self.udp.sockets.insert(
            id,
            Socket {
                port,
                owner,
                listening,
                peers: BTreeMap::new(),
                uses: 0,
                queue: VecDeque::new(),
                bytes: 0,
                told: false,
            },
        );
        Ok(id)
    }

    /// Closes a UDP socket; what was waiting in it is dropped.
    pub fn udp_close(&mut self, id: UdpId) {
        if let Some(s) = self.udp.sockets.remove(&id) {
            self.udp.ports.remove(&s.port);
            self.udp.freed(s.owner, s.bytes);
        }
    }

    /// The port a socket has.
    pub fn udp_port(&self, id: UdpId) -> Option<u16> {
        self.udp.sockets.get(&id).map(|s| s.port)
    }

    /// Sends `data` to `to`, port `port`. `only` names the card for a link-local or link-scope
    /// multicast address.
    pub fn udp_send(
        &mut self,
        id: UdpId,
        to: IpAddr,
        port: u16,
        data: &[u8],
        only: Option<CardId>,
        now: Time,
    ) -> Result<(), Error> {
        let src_port = self.udp.sockets.get(&id).ok_or(Error::NotFound)?.port;
        if data.len() > MAX_DATAGRAM {
            return Err(Error::TooBig);
        }
        if port == 0 {
            return Err(Error::BadAddress);
        }
        let peer = self.udp.sockets.get(&id).and_then(|s| s.peers.get(&to));
        // (If that address has gone, from whichever is right now.)
        let same = peer.and_then(|p| p.local).and_then(|l| self.route_from(l, to, only).ok());
        let route = match same {
            Some(r) => r,
            None => self.route(to, only)?,
        };
        if let Some(s) = self.udp.sockets.get_mut(&id) {
            s.talks_to(to, Some(route.src), true);
        }
        let len = udp::HEADER + data.len();
        let ps = pseudo(route.src, to, protocol::UDP, len);
        self.send_ip(
            &route,
            to,
            protocol::UDP,
            len,
            |f| udp::write(f, src_port, port, data, ps),
            now,
        )
    }

    /// The next datagram waiting in a socket.
    pub fn udp_receive(&mut self, id: UdpId) -> Option<Datagram> {
        let s = self.udp.sockets.get_mut(&id)?;
        let d = s.queue.pop_front()?;
        s.bytes -= d.data.len();
        if s.queue.is_empty() {
            s.told = false;
        }
        let owner = s.owner;
        self.udp.freed(owner, d.data.len());
        Some(d)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn receive_udp(
        &mut self,
        card: CardId,
        src: IpAddr,
        dst: IpAddr,
        payload: &[u8],
        packet: &[u8],
        group: bool,
        now: Time,
    ) -> Result<(), Discard> {
        let ps = pseudo(src, dst, protocol::UDP, payload.len());
        let d = udp::parse(payload, ps, src.is_ipv6())?;
        if let (IpAddr::V4(_), crate::wire::dhcp::CLIENT_PORT, crate::wire::dhcp::SERVER_PORT) =
            (src, d.dst_port, d.src_port)
        {
            return self.receive_dhcp(card, d.payload, now);
        }
        // Before DHCP gives an address, IPv4 takes unicast datagrams for any address, for
        // DHCP's sake; nothing else may have them.
        if !group && !self.is_ours(card, dst) {
            return Err(Discard::NotForUs);
        }
        let Some(id) = self.udp.ports.get(&d.dst_port).copied() else {
            if !group {
                match (src, dst) {
                    (IpAddr::V4(s), _) => self.icmp_error(
                        card,
                        s,
                        icmp::kind::UNREACHABLE,
                        icmp::unreachable::PORT,
                        0,
                        packet,
                        now,
                    ),
                    (IpAddr::V6(s), _) => {
                        self.icmpv6_error(card, s, icmpv6::kind::UNREACHABLE, 4, 0, packet, now)
                    }
                }
            }
            return Err(Discard::NotForUs);
        };
        if !self.udp_welcome(id, card, src, d.src_port) {
            return Err(Discard::NotForUs);
        }
        let s = self.udp.sockets.get_mut(&id).expect("ports and sockets agree");
        let unread = self.udp.unread.get(&s.owner).copied().unwrap_or(0) + d.payload.len();
        if s.queue.len() >= MAX_QUEUE
            || s.bytes + d.payload.len() > MAX_QUEUE_BYTES
            || unread > MAX_UNREAD_EACH
        {
            self.limit(Limit::SocketQueue);
            return Err(Discard::Limit);
        }
        s.talks_to(src, (!group).then_some(dst), false);
        s.bytes += d.payload.len();
        if unread > 0 {
            self.udp.unread.insert(s.owner, unread);
        }
        s.queue.push_back(Datagram {
            from: src,
            port: d.src_port,
            to: dst,
            card,
            data: d.payload.to_vec(),
        });
        if !s.told {
            s.told = true;
            self.events.push_back(Event::UdpReadable(id));
        }
        Ok(())
    }

    /// Whether socket `id` hears a datagram from `src`, port `port`, that came in on `card`.
    fn udp_welcome(&self, id: UdpId, card: CardId, src: IpAddr, port: u16) -> bool {
        let Some(s) = self.udp.sockets.get(&id) else { return false };
        if s.listening {
            return true;
        }
        let sent_to = |a: &IpAddr| s.peers.get(a).is_some_and(|p| p.sent);
        if card == super::LOOPBACK {
            // From this machine: the same app, or one that listens and is being answered. Two that
            // may not listen can't reach each other, even if both want to.
            let from = self.udp.ports.get(&port).and_then(|f| self.udp.sockets.get(f));
            return from.is_some_and(|f| f.owner == s.owner || f.listening && sent_to(&src));
        }
        // Whoever is sent something through a group may answer it, from an address of their own.
        let group = |a: &IpAddr| match a {
            IpAddr::V4(v4) => {
                let c = self.card(card).ipv4.as_ref();
                v4.is_multicast() || v4.is_broadcast() || c.is_some_and(|c| c.is_broadcast(*v4))
            }
            IpAddr::V6(v6) => v6.is_multicast(),
        };
        sent_to(&src) || s.peers.iter().any(|(a, p)| p.sent && group(a)) && self.is_local(src)
    }

    /// Whether the socket on `port` has sent anything to `to`.
    pub(super) fn udp_sent(&self, port: u16, to: IpAddr) -> bool {
        let socket = self.udp.ports.get(&port).and_then(|id| self.udp.sockets.get(id));
        socket.and_then(|s| s.peers.get(&to)).is_some_and(|p| p.sent)
    }

    /// Passes an ICMP error to the socket on `port`.
    pub(super) fn udp_error(&mut self, port: u16, to: IpAddr, error: Error) {
        if let Some(id) = self.udp.ports.get(&port).copied() {
            self.events.push_back(Event::UdpError { socket: id, to, error });
        }
    }
}
