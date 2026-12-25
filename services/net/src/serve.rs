// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What the network service serves (docs/design/0038-network-stack.md, sections 5 and 6):
//! `pbr.network.control` (grants), `pbr.network` (an app's grant) and `pbr.socket` (each socket).
//!
//! **Every call is checked against the grant** it came through: an app granted only `local` may
//! send only to its machine's own networks (`Stack::is_local`) and look up only names that
//! never leave the machine; listening on a port, or receiving on a UDP port of its choosing,
//! needs that port in the grant.
//!
//! **Calls that wait** (a lookup, a connection, a ping, a datagram or a connection not yet
//! there) keep their reply and answer it later: the generated `Reply` is a one-time capability
//! to answer, which can be stored like any value. Dropping one unanswered tells the caller the
//! service has gone.
//!
//! **A socket is a capability derived from the one its call came through** (note 0013, section
//! 2): a child of the app's grant (or, for a connection accepted, of its listener) in the
//! kernel's derivation tree, with a watched badge of its own. So revoking a grant takes every
//! socket made under it, and the kernel tells this service as each one goes.

use crate::rings::{Refused, RingBuffers, Rings, SharedRings};
use crate::{Asker, GRANT, Grant, Service, Timer};
use alloc::boxed::Box;
use alloc::collections::{BTreeSet, VecDeque};
use alloc::vec::Vec;
use granite::endpoint::ReplyCap;
use granite::interface::OutCap;
use granite::memory::Memory;
use granite::message::Incoming;
use granite::notification::Notification;
use granite::sys::rights;
use pbr_interfaces::pbr_network::{self as network, NetworkError};
use pbr_interfaces::pbr_network_control::{self as control, ControlError};
use pbr_interfaces::pbr_socket::{self as socket, SocketError};
use pbr_net::dns::NameError;
use pbr_net::stack::{self, CardId, Event, ListenerId, TcpId, TcpState, UdpId};
use pbr_net::time::{Duration, Time};
use pbr_net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// The largest request any of the three interfaces can bring.
pub const REQUEST_BUFFER: usize =
    max(max(network::REQUEST_BUFFER, socket::REQUEST_BUFFER), control::REQUEST_BUFFER);

const fn max(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

/// The most grants, and the most sockets under one grant (note 0038, section 7).
const MAX_GRANTS: usize = 4096;
const MAX_SOCKETS_PER_GRANT: usize = 256;
/// The rights an app's socket capability has (masked further by its grant's): calls, and
/// passing it on.
const SOCKET_RIGHTS: u32 = rights::SEND | rights::TRANSFER | rights::DUPLICATE;
/// The rights an app's grant has: calls, passing it on, and copies the sandbox manager can
/// revoke.
const GRANT_RIGHTS: u32 = rights::SEND | rights::TRANSFER | rights::DUPLICATE | rights::REVOKE;
/// How long Happy Eyeballs waits for one address before trying the next as well (RFC 8305,
/// section 5's recommended 250 ms).
const NEXT_ATTEMPT: Duration = Duration::ms(250);
/// The longest wait any call may ask for: a minute.
const MAX_WAIT_MS: u32 = 60_000;
/// The bit the service signals on a socket's `to_app`.
const TO_APP: u64 = 1;

/// What a grant allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Local,
    Internet,
}

/// One socket.
pub struct Socket {
    pub grant: u64,
    /// Signalled to wake the app (`pbr.socket`'s `to_app`).
    to_app: Notification,
    kind: Kind,
}

enum Kind {
    Tcp {
        /// The stack's connection, until it closes.
        id: Option<TcpId>,
        rings: SharedRings,
        local: (IpAddr, u16),
        remote: (IpAddr, u16),
        /// Why it closed: `Some(None)` normally.
        closed: Option<Option<stack::Error>>,
    },
    Udp {
        id: UdpId,
        /// A `receive` waiting, and when it gives up.
        waiting: Option<(socket::receive::Reply, Time)>,
    },
    Listener {
        id: ListenerId,
        port: u16,
        /// An `accept` waiting: its rings, and when it gives up.
        waiting: Option<(socket::accept::Reply, SharedRings, Time)>,
    },
}

/// DNS, and DNS over TLS.
const DNS_PORTS: [u16; 2] = [53, 853];

/// A TCP connection being made for `connect`: looked up, then tried address by address as
/// Happy Eyeballs says (RFC 8305).
pub struct Connect {
    reply: Option<network::connect::Reply>,
    grant: u64,
    port: u16,
    rings: SharedRings,
    /// When it gives up.
    deadline: Time,
    /// The addresses not yet tried, in the order to try them.
    left: VecDeque<IpAddr>,
    /// The attempts in flight.
    trying: Vec<TcpId>,
    /// When the next address is tried, if there is one.
    next_at: Option<Time>,
    /// The timer this connection has filed.
    timer: Option<Time>,
    /// What to say if every attempt fails.
    error: NetworkError,
}

// ---- conversions

fn ip_of(v6: bool, bytes: [u8; 16]) -> IpAddr {
    if v6 {
        IpAddr::V6(Ipv6Addr::from(bytes))
    } else {
        IpAddr::V4(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]))
    }
}

fn bytes_of(a: IpAddr) -> (bool, [u8; 16]) {
    match a {
        IpAddr::V4(v4) => {
            let mut b = [0u8; 16];
            b[..4].copy_from_slice(&v4.octets());
            (false, b)
        }
        IpAddr::V6(v6) => (true, v6.octets()),
    }
}

/// The `scope` an address is given: the card's number plus one for an IPv6 link-local address,
/// which means nothing without its card; 0 otherwise.
fn scope_of(a: IpAddr, card: Option<CardId>) -> u32 {
    match (a, card) {
        (IpAddr::V6(v6), Some(c)) if pbr_net::wire::icmpv6::is_link_local(v6) => u32::from(c.0) + 1,
        _ => 0,
    }
}

fn net_address(a: IpAddr, card: Option<CardId>) -> network::Address {
    let (v6, bytes) = bytes_of(a);
    network::Address { v6, bytes, scope: scope_of(a, card) }
}

fn control_address(a: IpAddr, card: Option<CardId>) -> control::Address {
    let (v6, bytes) = bytes_of(a);
    control::Address { v6, bytes, scope: scope_of(a, card) }
}

/// The first `len` bits of `a`: the network a prefix names.
fn prefix_of(a: IpAddr, len: u8) -> IpAddr {
    match a {
        IpAddr::V4(v4) => {
            let len = u32::from(len.min(32));
            let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
            IpAddr::V4(Ipv4Addr::from(u32::from(v4) & mask))
        }
        IpAddr::V6(v6) => {
            let len = u32::from(len.min(128));
            let mask = if len == 0 { 0 } else { u128::MAX << (128 - len) };
            IpAddr::V6(Ipv6Addr::from(u128::from(v6) & mask))
        }
    }
}

fn socket_address(a: IpAddr, card: Option<CardId>) -> socket::Address {
    let (v6, bytes) = bytes_of(a);
    socket::Address { v6, bytes, scope: scope_of(a, card) }
}

/// An address an app gave, and the card its scope names. An IPv4 address's unused bytes must
/// be zero, and only an IPv6 link-local address may name a card.
fn from_app(v6: bool, bytes: [u8; 16], scope: u32) -> Option<(IpAddr, Option<CardId>)> {
    if !v6 && bytes[4..] != [0; 12] {
        return None;
    }
    let a = ip_of(v6, bytes);
    let card = match (a, scope) {
        (_, 0) => None,
        (IpAddr::V6(v6), s) if pbr_net::wire::icmpv6::is_link_local(v6) && s <= 0xffff => {
            Some(CardId((s - 1) as u16))
        }
        _ => return None,
    };
    Some((a, card))
}

fn network_error(e: stack::Error) -> NetworkError {
    match e {
        stack::Error::NoNetwork => NetworkError::NoNetwork,
        stack::Error::Unreachable => NetworkError::Unreachable,
        stack::Error::PortInUse => NetworkError::PortInUse,
        stack::Error::TooMany => NetworkError::TooMany,
        stack::Error::TooBig | stack::Error::BadAddress => NetworkError::BadArgument,
        stack::Error::NotFound => NetworkError::Gone,
        stack::Error::TimedOut => NetworkError::TimedOut,
        stack::Error::Refused => NetworkError::Refused,
        stack::Error::Reset => NetworkError::Reset,
    }
}

fn socket_error(e: stack::Error) -> SocketError {
    match e {
        stack::Error::NoNetwork | stack::Error::Unreachable => SocketError::Unreachable,
        stack::Error::PortInUse | stack::Error::BadAddress => SocketError::BadArgument,
        stack::Error::TooMany => SocketError::TooMany,
        stack::Error::TooBig => SocketError::TooBig,
        stack::Error::NotFound => SocketError::Gone,
        stack::Error::TimedOut => SocketError::TimedOut,
        stack::Error::Refused => SocketError::Refused,
        stack::Error::Reset => SocketError::Reset,
    }
}

fn name_error(e: NameError) -> NetworkError {
    match e {
        NameError::BadName => NetworkError::BadArgument,
        NameError::NotFound => NetworkError::NameNotFound,
        NameError::NoServers => NetworkError::NoNetwork,
        NameError::TimedOut | NameError::ServerFailed => NetworkError::TimedOut,
        NameError::TooMany => NetworkError::TooMany,
    }
}

/// A wait in milliseconds as a deadline, at most [`MAX_WAIT_MS`].
fn deadline(now: Time, ms: u32) -> Time {
    now + Duration::ms(u64::from(ms.min(MAX_WAIT_MS)))
}

/// Whether a name may be looked up under a `local` grant: an address written as text, or a
/// name that never leaves the machine (note 0038, section 4).
fn local_name(name: &str) -> bool {
    let lower = name.trim_end_matches('.').to_ascii_lowercase();
    name.parse::<IpAddr>().is_ok() || lower == "localhost" || lower.ends_with(".localhost")
}

/// Answers a lookup an app asked for.
pub fn resolved(reply: network::resolve::Reply, result: Result<Vec<IpAddr>, NameError>) {
    let _ = match result {
        Ok(addrs) => {
            let list: Vec<network::Address> =
                addrs.iter().take(16).map(|a| net_address(*a, None)).collect();
            reply.ok(&list)
        }
        Err(e) => reply.err(name_error(e)),
    };
}

/// Puts addresses in Happy Eyeballs' order (RFC 8305, section 4): the first family the lookup
/// preferred, then the other, alternating.
fn interleave(addrs: Vec<IpAddr>) -> VecDeque<IpAddr> {
    let first_v6 = addrs.first().is_some_and(IpAddr::is_ipv6);
    let (mut a, mut b): (VecDeque<IpAddr>, VecDeque<IpAddr>) =
        addrs.into_iter().partition(|x| x.is_ipv6() == first_v6);
    let mut out = VecDeque::new();
    loop {
        match (a.pop_front(), b.pop_front()) {
            (None, None) => return out,
            (x, y) => {
                out.extend(x);
                out.extend(y);
            }
        }
    }
}

// ---- the service's side of sockets

impl Service {
    /// Whether `grant` may reach `a`.
    fn allowed(&self, grant: &Grant, a: IpAddr) -> bool {
        grant.level == Level::Internet || self.stack.is_local(a)
    }

    /// Whether `grant` may send to `port` at `a`. A `local` app may not ask a DNS server
    /// anything of its own: the home router's is on this network, and passes any question on to
    /// the internet, with whatever the app has written into the name.
    fn allowed_port(&self, grant: &Grant, a: IpAddr, port: u16) -> bool {
        let dns = DNS_PORTS.contains(&port) && !a.is_loopback();
        self.allowed(grant, a) && (grant.level == Level::Internet || !dns)
    }

    /// How many sockets a grant has, with those being made for it and those finishing.
    fn socket_count(&self, grant: u64) -> usize {
        let making = self.connects.values().filter(|c| c.grant == grant).count();
        let open = self.grants.get(&grant).map_or(0, |g| g.sockets.len());
        // (And connections the app let go of that are still finishing: they are still its own.)
        open + making + self.stack.tcp_finishing(grant)
    }

    /// Ends the connections being made for a grant that has gone.
    pub fn cancel_connects(&mut self, grant: u64) {
        let theirs = self.connects.iter().filter(|(_, c)| c.grant == grant);
        for n in theirs.map(|(n, _)| *n).collect::<Vec<u64>>() {
            self.connect_done(n, Err(NetworkError::Gone));
        }
    }

    /// Records a new socket under its grant. Answers its badge, or `None` at the limit.
    fn add_socket(&mut self, grant: u64, kind: Kind) -> Option<u64> {
        let badge = self.socket_badge();
        let to_app = Notification::create().ok()?;
        let g = self.grants.get_mut(&grant)?;
        if g.sockets.len() >= MAX_SOCKETS_PER_GRANT {
            return None;
        }
        g.sockets.insert(badge);
        match &kind {
            Kind::Tcp { id: Some(id), .. } => {
                self.by_tcp.insert(*id, badge);
            }
            Kind::Udp { id, .. } => {
                self.by_udp.insert(*id, badge);
            }
            Kind::Listener { id, .. } => {
                self.by_listener.insert(*id, badge);
            }
            Kind::Tcp { id: None, .. } => {}
        }
        self.sockets.insert(badge, Socket { grant, to_app, kind });
        self.file_socket(badge);
        Some(badge)
    }

    /// Closes a socket: the app let go of it, or its grant went. A connection with data left
    /// unread is reset; otherwise it finishes sending what the app wrote, then closes.
    pub fn close_socket(&mut self, badge: u64) {
        self.end_socket(badge, false);
    }

    /// The same; with `at_once`, a connection is reset whatever is still to be sent (its app has
    /// lost the right to the network).
    pub fn end_socket(&mut self, badge: u64, at_once: bool) {
        let Some(s) = self.sockets.remove(&badge) else { return };
        self.unfile_socket(badge);
        if let Some(g) = self.grants.get_mut(&s.grant) {
            g.sockets.remove(&badge);
        }
        let now = Self::now();
        match s.kind {
            Kind::Tcp { id: Some(id), rings, .. } => {
                self.by_tcp.remove(&id);
                if at_once {
                    self.stack.tcp_abort(id, now);
                } else {
                    let unread = rings.borrow().unread();
                    self.stack.tcp_release(id, unread, now);
                }
            }
            Kind::Tcp { id: None, .. } => {}
            Kind::Udp { id, waiting } => {
                self.by_udp.remove(&id);
                self.stack.udp_close(id);
                if let Some((_, at)) = waiting {
                    self.timers.remove(&(at, Timer::Wait(badge)));
                }
            }
            Kind::Listener { id, waiting, .. } => {
                self.by_listener.remove(&id);
                self.stack.tcp_unlisten(id, now);
                if let Some((_, _, at)) = waiting {
                    self.timers.remove(&(at, Timer::Wait(badge)));
                }
            }
        }
    }

    /// Wakes the app holding a socket.
    pub fn wake_app(&mut self, badge: u64) {
        if let Some(s) = self.sockets.get(&badge) {
            let _ = s.to_app.signal(TO_APP);
        }
    }

    /// An app rang the doorbell bit a socket is under: if its rings moved, the stack sends what
    /// it wrote, or opens the window for what it read.
    pub fn socket_rang(&mut self, badge: u64, now: Time) {
        let Some(Socket { kind: Kind::Tcp { id: Some(id), rings, .. }, .. }) =
            self.sockets.get(&badge)
        else {
            return;
        };
        let (id, moved, broken) = {
            let mut r = rings.borrow_mut();
            (*id, r.progress(), r.broken())
        };
        if broken {
            self.ring_broken(badge, id, now);
        } else if moved {
            self.stack.tcp_ready(id, now);
        }
    }

    /// An app broke its rings: its connection is reset (note 0038, section 6.1).
    fn ring_broken(&mut self, badge: u64, id: TcpId, now: Time) {
        self.stack.tcp_abort(id, now);
        self.tcp_closed(badge, id, Some(stack::Error::Reset));
    }

    /// The stack's news about sockets.
    pub fn socket_event(&mut self, e: Event, now: Time) {
        match e {
            Event::UdpReadable(id) => {
                if let Some(b) = self.by_udp.get(&id).copied() {
                    self.deliver_datagram(b);
                }
            }
            Event::UdpError { .. } => {}
            Event::Ping { id, result } => {
                if let Some(reply) = self.pings.remove(&id) {
                    let _ = match result {
                        Ok(d) => reply.ok(d.0),
                        Err(e) => reply.err(network_error(e)),
                    };
                }
            }
            Event::TcpConnected(id) => {
                if let Some(n) = self.attempts.get(&id).copied() {
                    self.connected(n, id, now);
                } else if let Some(b) = self.by_tcp.get(&id).copied() {
                    self.wake_app(b);
                }
            }
            Event::TcpIncoming(l) => {
                if let Some(b) = self.by_listener.get(&l).copied() {
                    self.accept_waiting(b, now);
                }
            }
            Event::TcpReadable(id) | Event::TcpWritable(id) => {
                if let Some(b) = self.by_tcp.get(&id).copied() {
                    self.wake_app(b);
                }
            }
            Event::TcpClosed { id, error } => {
                if let Some(n) = self.attempts.remove(&id) {
                    self.attempt_failed(n, id, error, now);
                } else if let Some(b) = self.by_tcp.get(&id).copied() {
                    self.tcp_closed(b, id, error);
                }
            }
            Event::AddressesChanged(_) | Event::Limit(_) => {}
        }
    }

    /// A connection closed: the socket stays, saying why, until the app lets go.
    fn tcp_closed(&mut self, badge: u64, id: TcpId, error: Option<stack::Error>) {
        self.by_tcp.remove(&id);
        if let Some(Socket { kind: Kind::Tcp { id: sid, closed, .. }, .. }) =
            self.sockets.get_mut(&badge)
        {
            *sid = None;
            *closed = Some(error);
        }
        self.wake_app(badge);
    }

    /// Gives a waiting `receive` the next datagram, if there is one.
    fn deliver_datagram(&mut self, badge: u64) {
        let Some(Socket { kind: Kind::Udp { id, waiting }, .. }) = self.sockets.get_mut(&badge)
        else {
            return;
        };
        if waiting.is_none() {
            return;
        }
        let Some(d) = self.stack.udp_receive(*id) else { return };
        let Some((reply, at)) = waiting.take() else { return };
        self.timers.remove(&(at, Timer::Wait(badge)));
        let from = socket_address(d.from, Some(d.card));
        let _ = reply.ok(&from, d.port, &d.data);
    }

    /// Gives a waiting `accept` the next connection, if there is one.
    fn accept_waiting(&mut self, badge: u64, now: Time) {
        let Some(Socket { grant, kind: Kind::Listener { id, waiting, .. }, .. }) =
            self.sockets.get_mut(&badge)
        else {
            return;
        };
        let (grant, lid) = (*grant, *id);
        if waiting.is_none() {
            return;
        }
        let Some(conn) = self.stack.tcp_accept(lid) else { return };
        let Some((reply, rings, at)) = waiting.take() else { return };
        self.timers.remove(&(at, Timer::Wait(badge)));
        let Some((local, remote)) = self.stack.tcp_endpoints(conn) else {
            let _ = reply.err(SocketError::Gone);
            return;
        };
        let _ = self.stack.tcp_attach(grant, conn, Box::new(RingBuffers(rings.clone())), now);
        let kind = Kind::Tcp { id: Some(conn), rings, local, remote, closed: None };
        let Some(new) = self.add_socket(grant, kind) else {
            self.stack.tcp_abort(conn, now);
            let _ = reply.err(SocketError::TooMany);
            return;
        };
        self.watch_rings(new);
        let addr = socket_address(remote.0, None);
        if reply.ok(OutCap::derived(new, SOCKET_RIGHTS), &addr, remote.1).is_err() {
            // The app went while we answered: nothing holds the socket.
            self.close_socket(new);
        }
    }

    /// Lets a socket's rings tell the service when the app should be woken.
    fn watch_rings(&mut self, badge: u64) {
        if let Some(Socket { kind: Kind::Tcp { rings, .. }, .. }) = self.sockets.get(&badge) {
            rings.borrow_mut().watch(badge, self.dirty.clone());
        }
    }

    /// Timers that are due: waits that give up, and connections being made.
    pub fn timers_due(&mut self, now: Time) {
        while let Some(&(at, t)) = self.timers.first() {
            if at > now {
                break;
            }
            self.timers.remove(&(at, t));
            match t {
                Timer::Wait(badge) => self.wait_over(badge),
                Timer::Connect(n) => self.connect_timer(n, now),
            }
        }
    }

    fn wait_over(&mut self, badge: u64) {
        match self.sockets.get_mut(&badge).map(|s| &mut s.kind) {
            Some(Kind::Udp { waiting, .. }) => {
                if let Some((reply, _)) = waiting.take() {
                    let _ = reply.err(SocketError::TimedOut);
                }
            }
            Some(Kind::Listener { waiting, .. }) => {
                if let Some((reply, _, _)) = waiting.take() {
                    let _ = reply.err(SocketError::TimedOut);
                }
            }
            _ => {}
        }
    }

    // ---- connecting (RFC 8305, Happy Eyeballs)

    /// The lookup for a connection finished: try its addresses the grant allows.
    pub fn connect_resolved(&mut self, n: u64, result: Result<Vec<IpAddr>, NameError>, now: Time) {
        let Some(c) = self.connects.get(&n) else { return };
        let grant = c.grant;
        let addrs = match result {
            Ok(a) => a,
            Err(e) => return self.connect_done(n, Err(name_error(e))),
        };
        let Some(g) = self.grants.get(&grant) else {
            return self.connect_done(n, Err(NetworkError::Gone));
        };
        let port = c.port;
        let may = |a: &IpAddr| self.allowed_port(g, *a, port);
        let allowed: Vec<IpAddr> = addrs.iter().copied().filter(may).collect();
        if allowed.is_empty() {
            return self.connect_done(n, Err(NetworkError::NotAllowed));
        }
        if let Some(c) = self.connects.get_mut(&n) {
            c.left = interleave(allowed);
            c.next_at = Some(now);
        }
        self.connect_timer(n, now);
    }

    /// Starts the next attempt if it is time, gives up at the deadline, and files the next
    /// timer.
    fn connect_timer(&mut self, n: u64, now: Time) {
        let Some(c) = self.connects.get_mut(&n) else { return };
        if let Some(at) = c.timer.take() {
            self.timers.remove(&(at, Timer::Connect(n)));
        }
        if now >= c.deadline {
            return self.connect_done(n, Err(NetworkError::TimedOut));
        }
        if c.next_at.is_some_and(|t| t <= now) {
            match c.left.pop_front() {
                Some(a) => {
                    let (grant, port, rings) = (c.grant, c.port, c.rings.clone());
                    let buffers = Box::new(RingBuffers(rings));
                    match self.stack.tcp_connect_for(grant, a, port, None, buffers, now) {
                        Ok(id) => {
                            self.attempts.insert(id, n);
                            if let Some(c) = self.connects.get_mut(&n) {
                                c.trying.push(id);
                                c.next_at = Some(now + NEXT_ATTEMPT);
                            }
                        }
                        Err(e) => {
                            if let Some(c) = self.connects.get_mut(&n) {
                                c.error = network_error(e);
                                c.next_at = Some(now);
                            }
                        }
                    }
                }
                None => c.next_at = None,
            }
        }
        let Some(c) = self.connects.get_mut(&n) else { return };
        if c.trying.is_empty() && c.next_at.is_none() && c.left.is_empty() {
            let e = c.error;
            return self.connect_done(n, Err(e));
        }
        // An attempt that failed at once leaves the next due now.
        let at = c.next_at.filter(|t| *t < c.deadline).unwrap_or(c.deadline);
        c.timer = Some(at);
        self.timers.insert((at, Timer::Connect(n)));
    }

    /// One attempt failed: the next address is tried at once.
    fn attempt_failed(&mut self, n: u64, id: TcpId, error: Option<stack::Error>, now: Time) {
        let Some(c) = self.connects.get_mut(&n) else { return };
        c.trying.retain(|t| *t != id);
        if let Some(e) = error {
            c.error = network_error(e);
        }
        if !c.left.is_empty() {
            c.next_at = Some(now);
        }
        self.connect_timer(n, now);
    }

    /// One attempt connected: the others are abandoned, and the app is answered.
    fn connected(&mut self, n: u64, id: TcpId, now: Time) {
        self.attempts.remove(&id);
        let Some(c) = self.connects.get_mut(&n) else { return };
        let others: Vec<TcpId> = c.trying.iter().copied().filter(|t| *t != id).collect();
        c.trying.clear();
        for t in others {
            self.attempts.remove(&t);
            self.stack.tcp_abort(t, now);
        }
        self.connect_done(n, Ok(id));
    }

    /// Finishes making connection `n`: answers the app with its socket, or why there is none.
    fn connect_done(&mut self, n: u64, result: Result<TcpId, NetworkError>) {
        let Some(mut c) = self.connects.remove(&n) else { return };
        let now = Self::now();
        if let Some(at) = c.timer.take() {
            self.timers.remove(&(at, Timer::Connect(n)));
        }
        for t in c.trying.drain(..) {
            self.attempts.remove(&t);
            self.stack.tcp_abort(t, now);
        }
        let Some(reply) = c.reply.take() else { return };
        let id = match result {
            Ok(id) => id,
            Err(e) => {
                let _ = reply.err(e);
                return;
            }
        };
        let Some((local, remote)) = self.stack.tcp_endpoints(id) else {
            let _ = reply.err(NetworkError::Reset);
            return;
        };
        let kind = Kind::Tcp { id: Some(id), rings: c.rings, local, remote, closed: None };
        let Some(badge) = self.add_socket(c.grant, kind) else {
            self.stack.tcp_abort(id, now);
            let _ = reply.err(NetworkError::TooMany);
            return;
        };
        self.watch_rings(badge);
        // The app still has the right to it: what it has written may go.
        self.stack.tcp_ready(id, now);
        if reply.ok(OutCap::derived(badge, SOCKET_RIGHTS), &net_address(remote.0, None)).is_err() {
            self.close_socket(badge);
        }
    }
}

// ---- pbr.network.control

struct ControlCalls<'a>(&'a mut Service);

pub fn control_call(s: &mut Service, msg: Incoming, buffer: &[u8], reply: ReplyCap) {
    if let Some((_, r)) = control::dispatch(&mut ControlCalls(s), msg, buffer, reply) {
        granite::interface::unknown(r);
    }
}

impl control::Server for ControlCalls<'_> {
    fn grant(&mut self, level: control::Level, ports: Vec<u16>, reply: control::grant::Reply) {
        let s = &mut *self.0;
        let distinct: BTreeSet<u16> = ports.iter().copied().collect();
        if distinct.len() != ports.len() || distinct.contains(&0) {
            let _ = reply.err(ControlError::BadArgument);
            return;
        }
        if s.grants.len() >= MAX_GRANTS {
            let _ = reply.err(ControlError::TooMany);
            return;
        }
        let badge = s.grant_badge();
        let (Ok(cap), Ok(doorbell)) =
            (s.endpoint().mint_watched(badge, GRANT_RIGHTS), s.grant_doorbell())
        else {
            let _ = reply.fail();
            return;
        };
        let level = match level {
            control::Level::Local => Level::Local,
            control::Level::Internet => Level::Internet,
        };
        s.grants.insert(badge, Grant { level, ports, doorbell, sockets: BTreeSet::new() });
        // If the answer fails, the capability is closed with it, and the gone notice that
        // follows forgets the grant.
        let _ = reply.ok(cap, badge & !GRANT);
    }

    fn sockets(&mut self, grant: u64, reply: control::sockets::Reply) {
        let s = &*self.0;
        // A grant's number is its badge without the kind (`GRANT`) in the top byte.
        match s.grants.get(&(GRANT | grant)) {
            Some(g) if grant < GRANT => {
                let _ = reply.ok(g.sockets.len() as u32);
            }
            _ => {
                let _ = reply.err(ControlError::NoSuchGrant);
            }
        }
    }

    fn set_secret(&mut self, secret: [u8; 32], reply: control::set_secret::Reply) {
        let s = &mut *self.0;
        s.stack.set_stable_secret(secret, Service::now());
        let _ = reply.ok();
    }

    fn counts(&mut self, reply: control::counts::Reply) {
        let s = &*self.0;
        let _ = reply.ok(s.grants.len() as u32, s.sockets.len() as u32);
    }

    fn status(&mut self, reply: control::status::Reply) {
        let s = &*self.0;
        let mut cards = Vec::new();
        let mut addresses = Vec::new();
        // A set, so that a prefix two addresses share (IPv6's stable and temporary addresses
        // do) is one route.
        let mut routes = BTreeSet::new();
        for (i, c) in s.cards.iter().enumerate().take(16) {
            let n = i as u8;
            cards.push(control::Card {
                model: c.model.chars().take(64).collect(),
                mac: c.mac.0,
                up: c.up,
                megabits: c.megabits,
            });
            let card = Some(c.id);
            if let Some(v4) = s.stack.ipv4(c.id) {
                let a = IpAddr::V4(v4.addr);
                addresses.push(control::CardAddress {
                    card: n,
                    address: control_address(a, card),
                    prefix_len: v4.prefix_len,
                    tentative: false,
                    deprecated: false,
                    temporary: false,
                });
                routes.insert((n, prefix_of(a, v4.prefix_len), v4.prefix_len, None));
                if let Some(r) = v4.router {
                    routes.insert((n, IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0, Some(IpAddr::V4(r))));
                }
            }
            for a in s.stack.ipv6(c.id) {
                let ip = IpAddr::V6(a.addr);
                addresses.push(control::CardAddress {
                    card: n,
                    address: control_address(ip, card),
                    prefix_len: a.prefix_len,
                    tentative: a.state == stack::AddressState::Tentative,
                    deprecated: a.state == stack::AddressState::Deprecated,
                    temporary: a.temporary,
                });
                routes.insert((n, prefix_of(ip, a.prefix_len), a.prefix_len, None));
            }
            for r in s.stack.ipv6_routers(c.id) {
                routes.insert((n, IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0, Some(IpAddr::V6(r))));
            }
        }
        let routes: Vec<control::Route> = routes
            .into_iter()
            .take(64)
            .map(|(n, dest, prefix_len, router)| {
                let card = s.cards.get(usize::from(n)).map(|c| c.id);
                control::Route {
                    card: n,
                    destination: control_address(dest, card),
                    prefix_len,
                    direct: router.is_none(),
                    router: control_address(
                        router.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
                        card,
                    ),
                }
            })
            .collect();
        addresses.truncate(64);
        let dns: Vec<control::Address> = s
            .stack
            .dns_servers()
            .into_iter()
            .take(16)
            .map(|(a, card)| control_address(a, card))
            .collect();
        let _ = reply.ok(&cards, &addresses, &routes, &dns);
    }
}

// ---- pbr.network

struct NetworkCalls<'a>(&'a mut Service);

pub fn network_call(s: &mut Service, msg: Incoming, buffer: &[u8], reply: ReplyCap) {
    if let Some((_, r)) = network::dispatch(&mut NetworkCalls(s), msg, buffer, reply) {
        granite::interface::unknown(r);
    }
}

impl NetworkCalls<'_> {
    /// The caller's grant. A call can arrive after its grant's gone notice (note 0013), so
    /// it may not be there.
    fn granted(&self, badge: u64) -> Option<&Grant> {
        self.0.grants.get(&badge)
    }
}

impl network::Server for NetworkCalls<'_> {
    fn resolve(&mut self, name: alloc::string::String, reply: network::resolve::Reply) {
        let grant = reply.badge();
        let Some(g) = self.granted(grant) else {
            let _ = reply.err(NetworkError::Gone);
            return;
        };
        if g.level == Level::Local && !local_name(&name) {
            let _ = reply.err(NetworkError::NotAllowed);
            return;
        }
        let s = &mut *self.0;
        // A lookup refused at once (a malformed name) answers at once; anything else answers
        // when the resolver finishes it.
        let q = s.resolver.resolve_for(grant, &mut s.stack, &name, Service::now());
        match q {
            Ok(q) => {
                s.lookups.insert(q, Asker::App(reply));
            }
            Err(e) => {
                let _ = reply.err(name_error(e));
            }
        }
    }

    fn connect(
        &mut self,
        host: alloc::string::String,
        port: u16,
        timeout_ms: u32,
        rings: Memory,
        reply: network::connect::Reply,
    ) {
        let grant = reply.badge();
        let Some(g) = self.granted(grant) else {
            let _ = reply.err(NetworkError::Gone);
            return;
        };
        if port == 0 {
            let _ = reply.err(NetworkError::BadArgument);
            return;
        }
        if g.level == Level::Local && !local_name(&host) {
            let _ = reply.err(NetworkError::NotAllowed);
            return;
        }
        if self.0.socket_count(grant) >= MAX_SOCKETS_PER_GRANT {
            let _ = reply.err(NetworkError::TooMany);
            return;
        }
        let rings = match Rings::new(rings) {
            Ok(r) => r,
            Err(Refused::NotOriginal | Refused::WrongSize | Refused::Map) => {
                let _ = reply.err(NetworkError::BadArgument);
                return;
            }
        };
        let s = &mut *self.0;
        let now = Service::now();
        let n = s.fresh();
        s.connects.insert(
            n,
            Connect {
                reply: Some(reply),
                grant,
                port,
                rings,
                deadline: deadline(now, timeout_ms),
                left: VecDeque::new(),
                trying: Vec::new(),
                next_at: None,
                timer: None,
                error: NetworkError::Unreachable,
            },
        );
        if let Err(e) = s.lookup(grant, &host, Asker::Connect(n), now) {
            s.connect_done(n, Err(name_error(e)));
            return;
        }
        // The deadline holds while the name is looked up, too.
        let at = s.connects[&n].deadline;
        if let Some(c) = s.connects.get_mut(&n) {
            c.timer = Some(at);
        }
        s.timers.insert((at, Timer::Connect(n)));
    }

    fn udp(&mut self, port: u16, reply: network::udp::Reply) {
        let grant = reply.badge();
        let Some(g) = self.granted(grant) else {
            let _ = reply.err(NetworkError::Gone);
            return;
        };
        // Any free port is anyone's; a port of its own choosing needs it in the grant.
        if port != 0 && !g.ports.contains(&port) {
            let _ = reply.err(NetworkError::NotAllowed);
            return;
        }
        let s = &mut *self.0;
        let id = match s.stack.udp_open_for(grant, port) {
            Ok(id) => id,
            Err(e) => {
                let _ = reply.err(network_error(e));
                return;
            }
        };
        let Some(badge) = s.add_socket(grant, Kind::Udp { id, waiting: None }) else {
            s.stack.udp_close(id);
            let _ = reply.err(NetworkError::TooMany);
            return;
        };
        if reply.ok(OutCap::derived(badge, SOCKET_RIGHTS)).is_err() {
            s.close_socket(badge);
        }
    }

    fn listen(&mut self, port: u16, reply: network::listen::Reply) {
        let grant = reply.badge();
        let Some(g) = self.granted(grant) else {
            let _ = reply.err(NetworkError::Gone);
            return;
        };
        if port == 0 {
            let _ = reply.err(NetworkError::BadArgument);
            return;
        }
        if !g.ports.contains(&port) {
            let _ = reply.err(NetworkError::NotAllowed);
            return;
        }
        let s = &mut *self.0;
        let id = match s.stack.tcp_listen(port) {
            Ok(id) => id,
            Err(e) => {
                let _ = reply.err(network_error(e));
                return;
            }
        };
        let Some(badge) = s.add_socket(grant, Kind::Listener { id, port, waiting: None }) else {
            s.stack.tcp_unlisten(id, Service::now());
            let _ = reply.err(NetworkError::TooMany);
            return;
        };
        if reply.ok(OutCap::derived(badge, SOCKET_RIGHTS)).is_err() {
            s.close_socket(badge);
        }
    }

    fn ping(&mut self, address: network::Address, timeout_ms: u32, reply: network::ping::Reply) {
        let grant = reply.badge();
        let Some(g) = self.granted(grant) else {
            let _ = reply.err(NetworkError::Gone);
            return;
        };
        let Some((a, card)) = from_app(address.v6, address.bytes, address.scope) else {
            let _ = reply.err(NetworkError::BadArgument);
            return;
        };
        if !self.0.allowed(g, a) {
            let _ = reply.err(NetworkError::NotAllowed);
            return;
        }
        let s = &mut *self.0;
        let wait = Duration::ms(u64::from(timeout_ms.min(MAX_WAIT_MS)));
        match s.stack.ping_for(grant, card, a, wait, Service::now()) {
            Ok(id) => {
                s.pings.insert(id, reply);
            }
            Err(e) => {
                let _ = reply.err(network_error(e));
            }
        }
    }

    fn grant(&mut self, reply: network::grant::Reply) {
        let Some(g) = self.0.grants.get(&reply.badge()) else {
            let _ = reply.fail();
            return;
        };
        let level = match g.level {
            Level::Local => network::Level::Local,
            Level::Internet => network::Level::Internet,
        };
        let ports = g.ports.clone();
        let _ = reply.ok(level, &ports);
    }
}

// ---- pbr.socket

struct SocketCalls<'a>(&'a mut Service);

pub fn socket_call(s: &mut Service, msg: Incoming, buffer: &[u8], reply: ReplyCap) {
    if let Some((_, r)) = socket::dispatch(&mut SocketCalls(s), msg, buffer, reply) {
        granite::interface::unknown(r);
    }
}

impl socket::Server for SocketCalls<'_> {
    fn rings(&mut self, reply: socket::rings::Reply) {
        let badge = reply.badge();
        let s = &*self.0;
        let Some(sock) = s.sockets.get(&badge) else {
            let _ = reply.err(SocketError::Gone);
            return;
        };
        if !matches!(sock.kind, Kind::Tcp { .. }) {
            let _ = reply.err(SocketError::WrongKind);
            return;
        }
        let Some(g) = s.grants.get(&sock.grant) else {
            let _ = reply.err(SocketError::Gone);
            return;
        };
        let to_service = g.doorbell.0.duplicate(rights::SIGNAL | rights::TRANSFER);
        let to_app = sock.to_app.0.duplicate(rights::WAIT | rights::TRANSFER);
        let (Ok(to_service), Ok(to_app)) = (to_service, to_app) else {
            let _ = reply.fail();
            return;
        };
        let _ =
            reply.ok(Notification(to_service), Service::bucket_bits(badge), Notification(to_app));
    }

    fn shutdown(&mut self, reply: socket::shutdown::Reply) {
        let s = &mut *self.0;
        match s.sockets.get(&reply.badge()).map(|x| &x.kind) {
            Some(Kind::Tcp { id: Some(id), .. }) => {
                s.stack.tcp_shutdown(*id, Service::now());
                let _ = reply.ok();
            }
            Some(Kind::Tcp { id: None, .. }) | None => {
                let _ = reply.err(SocketError::Gone);
            }
            Some(_) => {
                let _ = reply.err(SocketError::WrongKind);
            }
        }
    }

    fn state(&mut self, reply: socket::state::Reply) {
        use socket::{Kind as K, State};
        let s = &*self.0;
        let Some(sock) = s.sockets.get(&reply.badge()) else {
            let _ = reply.err(SocketError::Gone);
            return;
        };
        let none = socket_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED), None);
        let _ = match &sock.kind {
            Kind::Tcp { id, local, remote, closed, .. } => {
                // What the app needs to know: whether it may still read (the other end
                // hasn't finished), and whether it may still write (we haven't).
                let peer_done = id.is_some_and(|i| s.stack.tcp_peer_finished(i));
                let (state, error) = match (closed, id.and_then(|i| s.stack.tcp_state(i))) {
                    (Some(None), _) => (State::Closed, SocketError::None),
                    (Some(Some(e)), _) => (State::Failed, socket_error(*e)),
                    (None, Some(TcpState::SynSent | TcpState::SynReceived)) => {
                        (State::Connecting, SocketError::None)
                    }
                    (None, Some(TcpState::Closed) | None) => (State::Closed, SocketError::None),
                    (None, Some(_)) if peer_done => (State::Finished, SocketError::None),
                    (None, Some(TcpState::Established)) => (State::Open, SocketError::None),
                    (None, Some(_)) => (State::Closing, SocketError::None),
                };
                reply.ok(
                    K::Tcp,
                    state,
                    &socket_address(local.0, None),
                    local.1,
                    &socket_address(remote.0, None),
                    remote.1,
                    error,
                )
            }
            Kind::Udp { id, .. } => {
                let port = s.stack.udp_port(*id).unwrap_or(0);
                reply.ok(K::Udp, State::Open, &none, port, &none, 0, SocketError::None)
            }
            Kind::Listener { port, .. } => {
                reply.ok(K::Listener, State::Open, &none, *port, &none, 0, SocketError::None)
            }
        };
    }

    fn send_to(
        &mut self,
        address: socket::Address,
        port: u16,
        data: Vec<u8>,
        reply: socket::send_to::Reply,
    ) {
        let s = &mut *self.0;
        let Some(sock) = s.sockets.get(&reply.badge()) else {
            let _ = reply.err(SocketError::Gone);
            return;
        };
        let Kind::Udp { id, .. } = sock.kind else {
            let _ = reply.err(SocketError::WrongKind);
            return;
        };
        let Some((a, card)) = from_app(address.v6, address.bytes, address.scope) else {
            let _ = reply.err(SocketError::BadArgument);
            return;
        };
        let Some(g) = s.grants.get(&sock.grant) else {
            let _ = reply.err(SocketError::Gone);
            return;
        };
        if port == 0 {
            let _ = reply.err(SocketError::BadArgument);
            return;
        }
        if !s.allowed_port(g, a, port) {
            let _ = reply.err(SocketError::NotAllowed);
            return;
        }
        let _ = match s.stack.udp_send(id, a, port, &data, card, Service::now()) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(socket_error(e)),
        };
    }

    fn receive(&mut self, timeout_ms: u32, reply: socket::receive::Reply) {
        let badge = reply.badge();
        let s = &mut *self.0;
        let at = deadline(Service::now(), timeout_ms);
        match s.sockets.get_mut(&badge).map(|x| &mut x.kind) {
            Some(Kind::Udp { waiting, .. }) => {
                if waiting.is_some() {
                    // One call waits at a time.
                    let _ = reply.err(SocketError::TooMany);
                    return;
                }
                *waiting = Some((reply, at));
            }
            Some(_) => {
                let _ = reply.err(SocketError::WrongKind);
                return;
            }
            None => {
                let _ = reply.err(SocketError::Gone);
                return;
            }
        }
        s.timers.insert((at, Timer::Wait(badge)));
        s.deliver_datagram(badge);
    }

    fn accept(&mut self, rings: Memory, timeout_ms: u32, reply: socket::accept::Reply) {
        let badge = reply.badge();
        let s = &mut *self.0;
        let at = deadline(Service::now(), timeout_ms);
        match s.sockets.get(&badge).map(|x| &x.kind) {
            Some(Kind::Listener { waiting: None, .. }) => {}
            Some(Kind::Listener { .. }) => {
                let _ = reply.err(SocketError::TooMany);
                return;
            }
            Some(_) => {
                let _ = reply.err(SocketError::WrongKind);
                return;
            }
            None => {
                let _ = reply.err(SocketError::Gone);
                return;
            }
        }
        let rings = match Rings::new(rings) {
            Ok(r) => r,
            Err(_) => {
                let _ = reply.err(SocketError::BadArgument);
                return;
            }
        };
        if let Some(Socket { kind: Kind::Listener { waiting, .. }, .. }) = s.sockets.get_mut(&badge)
        {
            *waiting = Some((reply, rings, at));
        }
        s.timers.insert((at, Timer::Wait(badge)));
        s.accept_waiting(badge, Service::now());
    }
}
