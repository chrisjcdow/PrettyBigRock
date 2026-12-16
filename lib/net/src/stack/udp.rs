// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! UDP sockets: a port each, and a queue of datagrams that arrived for it.
//!
//! A port chosen by the stack (asked for as 0) is picked at random from the dynamic range
//! 49152 to 65535 (RFC 6335), as RFC 6056 advises, so a stranger can't guess which port a DNS
//! question will come from and forge its answer (RFC 5452). Each queue is bounded; datagrams
//! beyond it are dropped and counted, as UDP allows. A datagram to a port nobody holds is
//! answered with "port unreachable", unless it was sent to a group.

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
/// The largest datagram (65,535 less the IPv4 and UDP headers).
pub const MAX_DATAGRAM: usize = 65507;
/// Where ports the stack chooses come from.
const DYNAMIC: core::ops::RangeInclusive<u16> = 49152..=65535;

struct Socket {
    port: u16,
    queue: VecDeque<Datagram>,
    bytes: usize,
    /// Whether [`Event::UdpReadable`] was sent and the queue not emptied since.
    told: bool,
}

#[derive(Default)]
pub(super) struct Udp {
    sockets: BTreeMap<UdpId, Socket>,
    ports: BTreeMap<u16, UdpId>,
    next: u32,
}

impl Stack {
    /// Opens a UDP socket on `port` (0: one the stack chooses).
    pub fn udp_open(&mut self, port: u16) -> Result<UdpId, Error> {
        if self.udp.sockets.len() >= MAX_SOCKETS {
            self.limit(Limit::Sockets);
            return Err(Error::TooMany);
        }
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
        self.udp.sockets.insert(id, Socket { port, queue: VecDeque::new(), bytes: 0, told: false });
        Ok(id)
    }

    /// Closes a UDP socket; what was waiting in it is dropped.
    pub fn udp_close(&mut self, id: UdpId) {
        if let Some(s) = self.udp.sockets.remove(&id) {
            self.udp.ports.remove(&s.port);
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
        let route = self.route(to, only)?;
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
        let s = self.udp.sockets.get_mut(&id).expect("ports and sockets agree");
        if s.queue.len() >= MAX_QUEUE || s.bytes + d.payload.len() > MAX_QUEUE_BYTES {
            self.limit(Limit::SocketQueue);
            return Err(Discard::Limit);
        }
        s.bytes += d.payload.len();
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

    /// Passes an ICMP error to the socket on `port`.
    pub(super) fn udp_error(&mut self, port: u16, to: IpAddr, error: Error) {
        if let Some(id) = self.udp.ports.get(&port).copied() {
            self.events.push_back(Event::UdpError { socket: id, to, error });
        }
    }
}
