// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! TCP in the stack (RFC 9293): the table of connections, listeners and their accept queues,
//! turning a connection's segments into packets, resets for ports nobody holds, and timers.
//! A connection's own logic is in `conn.rs`.
//!
//! **First sequence numbers** (RFC 6528) are a clock plus a keyed hash of the two addresses and
//! ports, so they can't be guessed from outside (a guessed number lets a stranger inject data)
//! yet a reused address pair never starts where an old connection's stray segments could land.
//!
//! **SYN floods** (RFC 4987). A connection that has had only its first SYN costs memory, so
//! once [`MAX_HALF_OPEN`] of them wait, new SYNs are answered without keeping anything: the
//! SYN-ACK's sequence number is a *cookie*, a keyed hash of the connection and the time, with
//! the other end's segment size in three bits (and, when timestamps are used, its window scale
//! and SACK in ours), checked when the final ACK comes back.
//!
//! **Before the app accepts a connection** it has no rings yet, so it advertises a window of
//! zero: the handshake completes, but nothing can be sent to it until the app attaches its
//! rings ([`Stack::tcp_attach`]), at which point the window opens. Nothing is held for an
//! unaccepted connection.

pub mod buffers;
pub mod cc;
pub mod conn;
pub mod rtt;
pub mod seq;
#[cfg(test)]
mod tests;

use super::icmp::Bucket;
use super::{CardId, Error, Event, Limit, Stack};
use crate::checksum::pseudo;
use crate::time::{Duration, Time};
use crate::wire::{ipv4, ipv6, protocol, tcp};
use crate::{Discard, IpAddr};
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;
use buffers::{Buffers, EXPECTED_RING, NoBuffers};
use conn::{Conn, Cookie, Emit, News, Out, Start, State};
use pbr_crypto::sha2::Sha256;
use seq::Seq;

/// A TCP connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TcpId(pub u32);

/// A listening port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ListenerId(pub u32);

pub use conn::State as TcpState;

/// The most TCP connections, of every state (note 0038, section 7).
pub const MAX_CONNECTIONS: usize = 16384;
/// The most connections waiting for the final ACK of their handshake.
pub const MAX_HALF_OPEN: usize = 1024;
/// The most connections waiting for the app to accept them, per listener.
pub const BACKLOG: usize = 64;
type Key = (IpAddr, u16, IpAddr, u16);

struct Listener {
    port: u16,
    /// Connections established and waiting for the app.
    queue: VecDeque<TcpId>,
}

/// TCP's state in the stack.
pub(super) struct Tcp {
    conns: BTreeMap<TcpId, Conn>,
    by_key: BTreeMap<Key, TcpId>,
    listeners: BTreeMap<ListenerId, Listener>,
    ports: BTreeMap<u16, ListenerId>,
    /// Which listener each unaccepted connection came from.
    origin: BTreeMap<TcpId, ListenerId>,
    half_open: usize,
    /// When each connection's next timer is due, the soonest first, so that finding those due
    /// doesn't mean looking at every connection there is.
    deadlines: BTreeSet<(Time, TcpId)>,
    /// The connections in TIME-WAIT, and those their apps have let go of, the longest there
    /// first: when the table is full they make room.
    time_wait: BTreeSet<(Time, TcpId)>,
    orphans: BTreeSet<(Time, TcpId)>,
    /// Until when a SYN cookie we gave out may come back.
    cookies_until: Option<Time>,
    next: u32,
    secret: [u8; 32],
    resets: Bucket,
}

/// Under what a connection is filed in [`Tcp`]'s ordered sets.
#[derive(Clone, Copy, Default)]
pub struct Filed {
    deadline: Option<Time>,
    time_wait: Option<Time>,
    orphan: Option<Time>,
}

impl Tcp {
    pub fn new(secret: [u8; 32]) -> Tcp {
        Tcp {
            conns: BTreeMap::new(),
            by_key: BTreeMap::new(),
            listeners: BTreeMap::new(),
            ports: BTreeMap::new(),
            origin: BTreeMap::new(),
            half_open: 0,
            deadlines: BTreeSet::new(),
            time_wait: BTreeSet::new(),
            orphans: BTreeSet::new(),
            cookies_until: None,
            next: 0,
            secret,
            resets: Bucket::default(),
        }
    }

    pub fn next_deadline(&self) -> Option<Time> {
        self.deadlines.first().map(|(t, _)| *t)
    }

    /// A number no connection or listener has. (They come round after 4,294,967,295.)
    fn fresh(&mut self) -> u32 {
        loop {
            self.next = self.next.wrapping_add(1);
            let n = self.next;
            if !self.conns.contains_key(&TcpId(n)) && !self.listeners.contains_key(&ListenerId(n)) {
                return n;
            }
        }
    }

    /// Files connection `id` by its state and its next timer.
    fn file(&mut self, id: TcpId, c: &mut Conn, now: Time) {
        let state = |filed: Option<Time>, is: bool| is.then(|| filed.unwrap_or(now));
        let new = Filed {
            deadline: c.deadline(),
            time_wait: state(c.filed.time_wait, c.state == State::TimeWait),
            orphan: state(c.filed.orphan, c.orphan && c.state != State::TimeWait),
        };
        self.refile(id, c.filed, new);
        c.filed = new;
    }

    fn refile(&mut self, id: TcpId, old: Filed, new: Filed) {
        for (set, old, new) in [
            (&mut self.deadlines, old.deadline, new.deadline),
            (&mut self.time_wait, old.time_wait, new.time_wait),
            (&mut self.orphans, old.orphan, new.orphan),
        ] {
            if old != new {
                old.map(|t| set.remove(&(t, id)));
                new.map(|t| set.insert((t, id)));
            }
        }
    }

    fn hash(&self, key: &Key, extra: &[u8]) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(&self.secret);
        for a in [key.0, key.2] {
            match a {
                IpAddr::V4(v) => h.update(&v.octets()),
                IpAddr::V6(v) => h.update(&v.octets()),
            }
        }
        h.update(&key.1.to_be_bytes());
        h.update(&key.3.to_be_bytes());
        h.update(extra);
        h.finish()
    }

    /// RFC 6528's first sequence number: a 4-microsecond clock plus the keyed hash.
    fn iss(&self, key: &Key, now: Time) -> Seq {
        let h = self.hash(key, b"iss");
        let f = u32::from_be_bytes([h[0], h[1], h[2], h[3]]);
        Seq(((now.0 / 4000) as u32).wrapping_add(f))
    }

    /// A per-connection offset for our timestamps (RFC 7323, section 7.1), so they don't say
    /// how long the machine has been up.
    fn ts_offset(&self, key: &Key) -> u32 {
        let h = self.hash(key, b"ts");
        u32::from_be_bytes([h[0], h[1], h[2], h[3]])
    }
}

/// How long after a SYN cookie was given out one may come back: the two time slots it is good for.
const COOKIE_FOR: Duration = Duration::secs(2 * 64);

/// The segment sizes a SYN cookie can say, in three bits.
const COOKIE_MSS: [u16; 8] = [536, 1200, 1220, 1360, 1400, 1440, 1460, 8960];

impl Stack {
    // ---- what the service asks

    /// Opens a connection to `to`, port `port`, with `buffers` for its data. [`Event::TcpConnected`]
    /// says when it is open, or [`Event::TcpClosed`] why not.
    pub fn tcp_connect(
        &mut self,
        to: IpAddr,
        port: u16,
        only: Option<CardId>,
        buffers: Box<dyn Buffers>,
        now: Time,
    ) -> Result<TcpId, Error> {
        self.tcp_connect_for(0, to, port, only, buffers, now)
    }

    /// The same for `owner`, a number that tells one app from another (0 is the service itself).
    /// It stays the connection's when the app lets go of it, until it ends.
    pub fn tcp_connect_for(
        &mut self,
        owner: u64,
        to: IpAddr,
        port: u16,
        only: Option<CardId>,
        buffers: Box<dyn Buffers>,
        now: Time,
    ) -> Result<TcpId, Error> {
        if port == 0 || to.is_multicast() || to == IpAddr::V4(crate::Ipv4Addr::BROADCAST) {
            return Err(Error::BadAddress);
        }
        if !self.tcp_room(now) {
            return Err(Error::TooMany);
        }
        let route = self.route(to, only)?;
        // A random local port with this pair of addresses unused (RFC 6056).
        let span = 16384u64;
        let start = self.rng.below(span);
        let local_port = (0..span)
            .map(|i| 49152 + ((start + i) % span) as u16)
            .find(|p| {
                !self.tcp.by_key.contains_key(&(route.src, *p, to, port))
                    && !self.tcp.ports.contains_key(p)
                    // (Not itself, which would answer: RFC 9293's simultaneous open.)
                    && !(route.src == to && *p == port)
            })
            .ok_or(Error::TooMany)?;
        let key = (route.src, local_port, to, port);
        let iss = self.tcp.iss(&key, now);
        let ts = self.tcp.ts_offset(&key);
        let mut out = Out::default();
        let mss = path_mss(route.mtu, to);
        let start = Start {
            local: (route.src, local_port),
            remote: (to, port),
            only,
            iss,
            path_mss: mss,
            ts_offset: ts,
        };
        let mut conn = Conn::connect(start, buffers, now, &mut out);
        conn.owner = owner;
        let id = self.tcp_insert(key, conn);
        self.tcp_finish(id, out, now);
        Ok(id)
    }

    /// Listens on `port` (every address of ours).
    pub fn tcp_listen(&mut self, port: u16) -> Result<ListenerId, Error> {
        if port == 0 {
            return Err(Error::BadAddress);
        }
        if self.tcp.ports.contains_key(&port) {
            return Err(Error::PortInUse);
        }
        let id = ListenerId(self.tcp.fresh());
        self.tcp.ports.insert(port, id);
        self.tcp.listeners.insert(id, Listener { port, queue: VecDeque::new() });
        Ok(id)
    }

    /// Stops listening; connections not yet accepted are reset.
    pub fn tcp_unlisten(&mut self, id: ListenerId, now: Time) {
        let Some(l) = self.tcp.listeners.remove(&id) else { return };
        self.tcp.ports.remove(&l.port);
        let orphans: Vec<TcpId> =
            self.tcp.origin.iter().filter(|(_, o)| **o == id).map(|(c, _)| *c).collect();
        for c in orphans {
            self.tcp_abort(c, now);
        }
    }

    /// The next connection waiting on a listener, if any. Give it buffers with
    /// [`Stack::tcp_attach`].
    pub fn tcp_accept(&mut self, id: ListenerId) -> Option<TcpId> {
        let c = self.tcp.listeners.get_mut(&id)?.queue.pop_front()?;
        self.tcp.origin.remove(&c);
        Some(c)
    }

    /// Gives an accepted connection its buffers, opening its window.
    /// The connection is `owner`'s from now on.
    pub fn tcp_attach(
        &mut self,
        owner: u64,
        id: TcpId,
        buffers: Box<dyn Buffers>,
        now: Time,
    ) -> Result<(), Error> {
        let c = self.tcp.conns.get_mut(&id).ok_or(Error::NotFound)?;
        c.buffers = buffers;
        c.owner = owner;
        self.tcp_ready(id, now);
        Ok(())
    }

    /// The app wrote data or read some: send what may go, and open the window.
    pub fn tcp_ready(&mut self, id: TcpId, now: Time) {
        self.tcp_with(id, now, |c, now, out| c.ready(now, out));
    }

    /// The app has no more to send: a FIN follows what is queued.
    pub fn tcp_shutdown(&mut self, id: TcpId, now: Time) {
        self.tcp_with(id, now, |c, now, out| c.shutdown(now, out));
    }

    /// The app let go of the connection; `unread` says data was left unread (which resets
    /// it). Otherwise it finishes sending and closes by itself; no more events come for it.
    pub fn tcp_release(&mut self, id: TcpId, unread: bool, now: Time) {
        self.tcp_with(id, now, |c, now, out| c.release(unread, now, out));
    }

    /// Ends a connection at once with a reset.
    pub fn tcp_abort(&mut self, id: TcpId, now: Time) {
        self.tcp_with(id, now, |c, _, out| c.abort(out));
    }

    /// Ends every connection of `owner`'s at once, those its app has let go of too: they read their
    /// data from the app's memory when they send it, whatever that is by then.
    pub fn tcp_abort_owner(&mut self, owner: u64, now: Time) {
        for id in self.tcp_owned(|c| c.owner == owner) {
            self.tcp_abort(id, now);
        }
    }

    /// How many connections of `owner`'s are still finishing after its app let go of them.
    pub fn tcp_finishing(&self, owner: u64) -> usize {
        let orphans = self.tcp.orphans.iter().filter_map(|(_, id)| self.tcp.conns.get(id));
        orphans.filter(|c| c.owner == owner).count()
    }

    fn tcp_owned(&self, of: impl Fn(&Conn) -> bool) -> Vec<TcpId> {
        self.tcp.conns.iter().filter(|(_, c)| of(c)).map(|(id, _)| *id).collect()
    }

    /// A connection's state.
    pub fn tcp_state(&self, id: TcpId) -> Option<TcpState> {
        self.tcp.conns.get(&id).map(|c| c.state)
    }

    /// A connection's two ends: (ours, theirs).
    pub fn tcp_endpoints(&self, id: TcpId) -> Option<((IpAddr, u16), (IpAddr, u16))> {
        self.tcp.conns.get(&id).map(|c| (c.local, c.remote))
    }

    /// Whether the other end has finished sending (the app reads to the end, then sees EOF).
    pub fn tcp_peer_finished(&self, id: TcpId) -> bool {
        self.tcp.conns.get(&id).is_some_and(Conn::peer_finished)
    }

    /// How many TCP connections there are, of every state.
    pub fn tcp_count(&self) -> usize {
        self.tcp.conns.len()
    }

    // ---- inside the stack

    /// Whether there is room for another connection. When the table is full, one whose work is
    /// done makes room: the longest in TIME-WAIT, or else the longest without its app.
    fn tcp_room(&mut self, now: Time) -> bool {
        if self.tcp.conns.len() < MAX_CONNECTIONS {
            return true;
        }
        self.limit(Limit::Sockets);
        if let Some((_, id)) = self.tcp.time_wait.first().copied() {
            self.tcp_with(id, now, |c, _, out| c.cut_time_wait(out));
        } else if let Some((_, id)) = self.tcp.orphans.first().copied() {
            self.tcp_abort(id, now);
        }
        self.tcp.conns.len() < MAX_CONNECTIONS
    }

    fn tcp_insert(&mut self, key: Key, conn: Conn) -> TcpId {
        let id = TcpId(self.tcp.fresh());
        self.tcp.by_key.insert(key, id);
        self.tcp.conns.insert(id, conn);
        id
    }

    /// Runs `f` on connection `id` with an [`Out`], then acts on it.
    fn tcp_with(&mut self, id: TcpId, now: Time, f: impl FnOnce(&mut Conn, Time, &mut Out)) {
        let Some(c) = self.tcp.conns.get_mut(&id) else { return };
        let mut out = Out::default();
        f(c, now, &mut out);
        self.tcp_finish(id, out, now);
    }

    /// Sends what a connection produced, passes on its news, and removes it if it closed.
    fn tcp_finish(&mut self, id: TcpId, out: Out, now: Time) {
        let Some(c) = self.tcp.conns.remove(&id) else { return };
        for e in &out.emits {
            self.tcp_send(&c, e, now);
        }
        if let Some((seq, ack, with_ack)) = out.reset {
            // One that ends a connection of ours goes whatever a flood has used up.
            let ends = c.state == State::Closed;
            if ends || self.tcp.resets.take(now, 100, 100) {
                self.tcp_reset_to(c.local, c.remote, c.only, seq, ack, with_ack, now);
            }
        }
        let mut c = c;
        let unaccepted = self.tcp.origin.contains_key(&id);
        let mut gone = false;
        for n in out.news {
            match n {
                News::Connected if unaccepted => {
                    self.leave_half_open(&mut c);
                    let l = self.tcp.origin[&id];
                    match self.tcp.listeners.get_mut(&l) {
                        Some(listener) if listener.queue.len() < BACKLOG => {
                            listener.queue.push_back(id);
                            self.events.push_back(Event::TcpIncoming(l));
                        }
                        _ => {
                            // No room to wait: refused with a reset.
                            self.limit(Limit::Sockets);
                            let (seq, ack) = c.reset_numbers();
                            self.tcp_reset_to(c.local, c.remote, c.only, seq, ack, true, now);
                            gone = true;
                        }
                    }
                }
                News::Connected => self.events.push_back(Event::TcpConnected(id)),
                News::Readable if !unaccepted && !c.orphan => {
                    self.events.push_back(Event::TcpReadable(id))
                }
                News::Writable if !unaccepted && !c.orphan => {
                    self.events.push_back(Event::TcpWritable(id))
                }
                News::Readable | News::Writable => {}
                News::Closed(error) => {
                    // A connection never accepted has nobody to tell; nor has one let go of.
                    if !unaccepted && !c.orphan {
                        self.events.push_back(Event::TcpClosed { id, error });
                    }
                    gone = true;
                }
            }
        }
        if gone || c.state == State::Closed {
            self.leave_half_open(&mut c);
            if let Some(l) = self.tcp.origin.remove(&id)
                && let Some(listener) = self.tcp.listeners.get_mut(&l)
            {
                listener.queue.retain(|x| *x != id);
            }
            self.tcp.by_key.remove(&(c.local.0, c.local.1, c.remote.0, c.remote.1));
            self.tcp.refile(id, c.filed, Filed::default());
            return;
        }
        self.tcp.file(id, &mut c, now);
        self.tcp.conns.insert(id, c);
    }

    /// A connection stops counting as half-open.
    fn leave_half_open(&mut self, c: &mut Conn) {
        if c.half_open {
            c.half_open = false;
            self.tcp.half_open -= 1;
        }
    }

    /// Turns `e` into a packet from `c`.
    fn tcp_send(&mut self, c: &Conn, e: &Emit, now: Time) {
        // Always from the address the connection has, though a new one might start from another
        // (IPv6's temporary addresses are replaced every day, and the old one goes on working for
        // the connections that have it). If it is gone (a lease ended), nothing can be sent.
        let Ok(mut route) = self.route_from(c.local.0, c.remote.0, c.only) else { return };
        route.answering = c.half_open;
        let mut data = self.buffer();
        data.resize(e.len, 0);
        let n = c.buffers.send_read(e.data_at, &mut data);
        data.truncate(n);
        let h = tcp::Header {
            src_port: c.local.1,
            dst_port: c.remote.1,
            seq: e.seq.0,
            ack: if e.flags & tcp::flag::ACK != 0 { e.ack.0 } else { 0 },
            flags: e.flags,
            window: e.window,
        };
        let len = tcp::segment_len(&e.options, data.len());
        let ps = pseudo(route.src, c.remote.0, protocol::TCP, len);
        let _ = self.send_ip(
            &route,
            c.remote.0,
            protocol::TCP,
            len,
            |f| tcp::write(f, &h, &e.options, &data, ps),
            now,
        );
        self.recycle(data);
    }

    /// Sends a reset from `local` to `remote`. (Those that answer strangers are limited to a hundred a
    /// second, by the caller.)
    #[allow(clippy::too_many_arguments)]
    fn tcp_reset_to(
        &mut self,
        local: (IpAddr, u16),
        remote: (IpAddr, u16),
        only: Option<CardId>,
        seq: Seq,
        ack: Seq,
        with_ack: bool,
        now: Time,
    ) {
        let Ok(mut route) = self.route_from(local.0, remote.0, only) else { return };
        route.answering = true;
        let flags = tcp::flag::RST | if with_ack { tcp::flag::ACK } else { 0 };
        let h = tcp::Header {
            src_port: local.1,
            dst_port: remote.1,
            seq: seq.0,
            ack: ack.0,
            flags,
            window: 0,
        };
        let o = tcp::Options::default();
        let len = tcp::segment_len(&o, 0);
        let ps = pseudo(local.0, remote.0, protocol::TCP, len);
        let _ = self.send_ip(
            &route,
            remote.0,
            protocol::TCP,
            len,
            |f| tcp::write(f, &h, &o, &[], ps),
            now,
        );
    }

    /// A segment arrived.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn receive_tcp(
        &mut self,
        card: CardId,
        src: IpAddr,
        dst: IpAddr,
        payload: &[u8],
        group: bool,
        now: Time,
    ) -> Result<(), Discard> {
        // TCP is between two machines only.
        if group || !self.is_ours(card, dst) {
            return Err(Discard::NotForUs);
        }
        let ps = pseudo(src, dst, protocol::TCP, payload.len());
        let seg = tcp::parse(payload, ps)?;
        let key = (dst, seg.dst_port, src, seg.src_port);
        if let Some(id) = self.tcp.by_key.get(&key).copied() {
            let mut out = Out::default();
            if let Some(c) = self.tcp.conns.get_mut(&id) {
                c.input(&seg, now, &mut out);
            }
            self.tcp_finish(id, out, now);
            return Ok(());
        }
        if let Some(l) = self.tcp.ports.get(&seg.dst_port).copied() {
            return self.tcp_listener(l, card, key, &seg, now);
        }
        // Nobody here: a reset, unless it is one (RFC 9293, section 3.10.7.1).
        self.tcp_refuse(key, scope(&key, card), &seg, now);
        Err(Discard::NotForUs)
    }

    /// Answers a segment for no connection with a reset.
    fn tcp_refuse(&mut self, key: Key, only: Option<CardId>, seg: &tcp::Segment<'_>, now: Time) {
        if seg.has(tcp::flag::RST) || !self.tcp.resets.take(now, 100, 100) {
            return;
        }
        let (local, remote) = ((key.0, key.1), (key.2, key.3));
        if seg.has(tcp::flag::ACK) {
            self.tcp_reset_to(local, remote, only, Seq(seg.ack), Seq(0), false, now);
        } else {
            let ack = Seq(seg.seq).add(seg.seq_len());
            self.tcp_reset_to(local, remote, only, Seq(0), ack, true, now);
        }
    }

    /// A segment for a listening port with no connection yet.
    fn tcp_listener(
        &mut self,
        l: ListenerId,
        card: CardId,
        key: Key,
        seg: &tcp::Segment<'_>,
        now: Time,
    ) -> Result<(), Discard> {
        if seg.has(tcp::flag::RST) {
            return Ok(());
        }
        let only = scope(&key, card);
        if seg.has(tcp::flag::ACK) {
            // Perhaps the end of a handshake we answered with a cookie.
            if !seg.has(tcp::flag::SYN) && self.tcp_cookie(l, key, only, seg, now).is_some() {
                return Ok(());
            }
            self.tcp_refuse(key, only, seg, now);
            return Err(Discard::NotForUs);
        }
        if !seg.has(tcp::flag::SYN) {
            return Err(Discard::Malformed);
        }
        let backlog_full = self.tcp.listeners.get(&l).is_some_and(|x| x.queue.len() >= BACKLOG);
        if backlog_full {
            self.limit(Limit::Sockets);
        }
        if backlog_full || !self.tcp_room(now) {
            return Err(Discard::Limit);
        }
        let Ok(route) = self.route_from(key.0, key.2, only) else {
            return Err(Discard::Unsupported);
        };
        let mss = path_mss(route.mtu, key.2);
        if self.tcp.half_open >= MAX_HALF_OPEN {
            self.tcp_syn_cookie(key, only, seg, mss, now);
            return Ok(());
        }
        let iss = self.tcp.iss(&key, now);
        let ts = self.tcp.ts_offset(&key);
        let mut out = Out::default();
        let start = Start {
            local: (key.0, key.1),
            remote: (key.2, key.3),
            only,
            iss,
            path_mss: mss,
            ts_offset: ts,
        };
        let mut conn = Conn::accept(start, Box::new(NoBuffers), seg, now, &mut out);
        conn.half_open = true;
        self.tcp.half_open += 1;
        let id = self.tcp_insert(key, conn);
        self.tcp.origin.insert(id, l);
        self.tcp_finish(id, out, now);
        Ok(())
    }

    // ---- SYN cookies

    /// The cookie's hash part: 24 bits from the connection, its first sequence number, the
    /// time slot and the size index.
    fn cookie_hash(&self, key: &Key, irs: Seq, slot: u32, index: u32) -> u32 {
        let mut extra = [0u8; 12];
        extra[..4].copy_from_slice(&irs.0.to_be_bytes());
        extra[4..8].copy_from_slice(&slot.to_be_bytes());
        extra[8..].copy_from_slice(&index.to_be_bytes());
        let h = self.tcp.hash(key, &extra);
        u32::from_be_bytes([0, h[0], h[1], h[2]])
    }

    /// Answers a SYN with a cookie, keeping nothing.
    fn tcp_syn_cookie(
        &mut self,
        key: Key,
        only: Option<CardId>,
        seg: &tcp::Segment<'_>,
        path: u32,
        now: Time,
    ) {
        let peer_mss = seg.options.mss.unwrap_or(536).min(path.min(0xffff) as u16);
        let index = COOKIE_MSS.iter().rposition(|m| *m <= peer_mss).unwrap_or(0) as u32;
        let slot = (now.0 / 64_000_000_000) as u32 & 31;
        let irs = Seq(seg.seq);
        let cookie = (slot << 27) | (index << 24) | self.cookie_hash(&key, irs, slot, index);
        let mut o = tcp::Options { mss: Some(path.min(0xffff) as u16), ..Default::default() };
        // With timestamps, our timestamp's low five bits keep their window scale (15: none)
        // and whether they allow SACK, as Linux does.
        if let Some((val, _)) = seg.options.timestamps {
            let ws = seg.options.window_scale.map_or(15, u32::from);
            let ts = ((now.0 / 1_000_000) as u32).wrapping_add(self.tcp.ts_offset(&key));
            let mine = (ts & !0x1f) | ws | (u32::from(seg.options.sack_permitted) << 4);
            // Never ahead of the clock, or what we send next would look older than this.
            let ahead = (mine.wrapping_sub(ts) as i32) > 0;
            let mine = if ahead { mine.wrapping_sub(0x20) } else { mine };
            o.timestamps = Some((mine, val));
            if seg.options.window_scale.is_some() {
                o.window_scale =
                    Some((0..14u8).find(|s| EXPECTED_RING >> s <= 0xffff).unwrap_or(14));
            }
            o.sack_permitted = seg.options.sack_permitted;
        }
        self.tcp.cookies_until = Some(now + COOKIE_FOR);
        let h = tcp::Header {
            src_port: key.1,
            dst_port: key.3,
            seq: cookie,
            ack: irs.add(1).0,
            flags: tcp::flag::SYN | tcp::flag::ACK,
            window: 0,
        };
        let Ok(mut route) = self.route_from(key.0, key.2, only) else { return };
        route.answering = true;
        let len = tcp::segment_len(&o, 0);
        let ps = pseudo(key.0, key.2, protocol::TCP, len);
        let _ = self.send_ip(
            &route,
            key.2,
            protocol::TCP,
            len,
            |f| tcp::write(f, &h, &o, &[], ps),
            now,
        );
    }

    /// Checks an ACK against the cookies we may have sent in the last two minutes; makes the
    /// connection if it holds one.
    fn tcp_cookie(
        &mut self,
        l: ListenerId,
        key: Key,
        only: Option<CardId>,
        seg: &tcp::Segment<'_>,
        now: Time,
    ) -> Option<TcpId> {
        // Only while some may still come back: at any other time an ACK that looks like one is a
        // guess.
        if self.tcp.cookies_until.is_none_or(|t| t < now) {
            return None;
        }
        let cookie = seg.ack.wrapping_sub(1);
        let slot = cookie >> 27;
        let index = (cookie >> 24) & 7;
        let now_slot = (now.0 / 64_000_000_000) as u32 & 31;
        if now_slot.wrapping_sub(slot) & 31 > 1 {
            return None;
        }
        let irs = Seq(seg.seq).sub(1);
        if cookie & 0x00ff_ffff != self.cookie_hash(&key, irs, slot, index) {
            return None;
        }
        if self.tcp.listeners.get(&l).is_none_or(|x| x.queue.len() >= BACKLOG) {
            self.limit(Limit::Sockets);
            return None;
        }
        if !self.tcp_room(now) {
            return None;
        }
        let (wscale, sack) = match seg.options.timestamps {
            Some((_, ecr)) => {
                let ws = ecr & 0xf;
                ((ws != 15).then_some(ws as u8), ecr & 0x10 != 0)
            }
            None => (None, false),
        };
        let route = self.route_from(key.0, key.2, only).ok()?;
        let mss = path_mss(route.mtu, key.2);
        let ts = self.tcp.ts_offset(&key);
        let peer_mss = u32::from(COOKIE_MSS[index as usize]);
        let start = Start {
            local: (key.0, key.1),
            remote: (key.2, key.3),
            only,
            iss: Seq(cookie),
            path_mss: mss,
            ts_offset: ts,
        };
        let kept = Cookie { irs, mss: peer_mss, wscale, sack };
        let conn = Conn::from_cookie(start, kept, Box::new(NoBuffers), seg, now);
        let id = self.tcp_insert(key, conn);
        self.tcp.origin.insert(id, l);
        let mut out = Out::default();
        out.news.push(News::Connected);
        // Any data or FIN in the ACK is handled as usual (it can't fit a zero window yet).
        self.tcp_finish(id, out, now);
        Some(id)
    }

    /// Runs the connections' timers due by `now`.
    pub(super) fn poll_tcp(&mut self, now: Time) {
        let due: Vec<TcpId> =
            self.tcp.deadlines.iter().take_while(|(t, _)| *t <= now).map(|(_, id)| *id).collect();
        for id in due {
            self.tcp_with(id, now, |c, now, out| c.timers(now, out));
        }
    }

    /// The connection an ICMP error's quoted segment belongs to, if its sequence number is one of
    /// those on their way.
    pub(super) fn tcp_sent(&self, key: Key, seq: u32) -> Option<TcpId> {
        let id = *self.tcp.by_key.get(&key)?;
        self.tcp.conns.get(&id)?.on_its_way(Seq(seq)).then_some(id)
    }

    /// A segment of connection `id` couldn't be delivered. One being opened gives up at once, so
    /// that the app can try the name's next address (RFC 5461, section 4.1); one that is open
    /// goes on trying, since the way may come back.
    pub(super) fn tcp_unreachable(&mut self, id: TcpId, now: Time) {
        self.tcp_with(id, now, |c, _, out| c.unreachable(out));
    }

    /// A path's MTU became smaller: connections to it send smaller segments.
    pub(super) fn tcp_path_mtu(&mut self, dst: IpAddr, mtu: usize) {
        let mss = path_mss(mtu, dst);
        for c in self.tcp.conns.values_mut().filter(|c| c.remote.0 == dst) {
            c.set_path_mss(mss);
        }
    }
}

/// The card an answer to `key`'s other end must leave by, having come in on `card`: that one if
/// the other end's address is link-local, and means something there only.
fn scope(key: &Key, card: CardId) -> Option<CardId> {
    match key.2 {
        IpAddr::V6(a) if crate::wire::icmpv6::is_link_local(a) => Some(card),
        _ => None,
    }
}

/// The largest segment's data along a path of `mtu`: less the IP and TCP headers.
fn path_mss(mtu: usize, to: IpAddr) -> u32 {
    let ip = if to.is_ipv6() { ipv6::HEADER } else { ipv4::HEADER };
    (mtu - ip - tcp::HEADER) as u32
}
