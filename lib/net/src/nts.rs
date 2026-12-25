// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Agreeing on keys with time servers (NTS key establishment, RFC 8915, section 4; note 0039,
//! section 7), so that the NTP client can tell their answers from a forger's.
//!
//! For each server: its name is looked up, a TLS connection made to it, and the few records of
//! `wire::nts` exchanged. What comes of it, an [`Association`] and where to ask the time, goes to
//! the NTP client (`crate::ntp`), which uses it until the server stops accepting its cookies.
//! A server that fails is tried again after a minute, then less and less often.
//!
//! Like the resolver, it is driven from outside: [`Nts::poll`] when time passes,
//! [`Nts::handle`] with the stack's events. Names are looked up by whoever drives it, since the
//! service has the resolver: [`Nts::take_lookup`] says which, [`Nts::looked_up`] brings the
//! answer.

use crate::IpAddr;
use crate::stack::{Error, Event, SharedBuffers, Stack, TcpId};
use crate::time::{Duration, Time, earliest};
use crate::wire::nts::{self as wire, Agreement, Association};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use pbr_tls::client::{Client, Config, Error as TlsError};

/// How long one address may take, from the first packet to the last cookie.
const TIMEOUT: Duration = Duration::secs(5);
/// How many of a server's addresses are tried, one after another.
const ADDRESSES: usize = 2;
/// The first wait after a failure, doubled each time up to the longest.
const RETRY: Duration = Duration::secs(64);
const LONGEST_WAIT: Duration = Duration::secs(4 * 3600);

/// Why a server gave us no keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Its name, or its time server's, has no address.
    Lookup,
    /// No connection, or it ended early.
    Connection(Option<Error>),
    /// It took too long.
    TimedOut,
    /// TLS refused it: above all, a certificate that doesn't prove its name.
    Tls(TlsError),
    /// It didn't keep to the protocol, or can't do what we ask.
    Agreement(crate::Discard),
}

/// What [`Nts::take_agreed`] hands over: a server's keys, and where to use them.
pub struct Agreed {
    /// The server's number, as in the list [`Nts::new`] was given.
    pub host: usize,
    /// Where it answers NTP.
    pub addr: IpAddr,
    /// On which UDP port.
    pub port: u16,
    /// The keys and cookies.
    pub keys: Association,
}

/// A conversation in progress.
struct Talk {
    tcp: TcpId,
    buffers: SharedBuffers,
    client: Client,
    /// Whether our question has been written (once the handshake is done).
    asked: bool,
    reply: Vec<u8>,
    addr: IpAddr,
    /// The addresses still to try.
    others: VecDeque<IpAddr>,
    until: Time,
}

enum Stage {
    /// Not started: there is no network yet.
    Idle,
    /// To be tried at this time.
    Waiting(Time),
    /// Its name is being looked up.
    Naming,
    Talking(Box<Talk>),
    /// Keys agreed; the time server it named is being looked up. (Also the address that
    /// answered, whose family is known to work.)
    NamingTime(Box<Association>, u16, IpAddr),
    /// The NTP client has its keys.
    Agreed,
}

struct Host {
    name: String,
    stage: Stage,
    /// How long to wait after the next failure. It grows until keys have been not only agreed on
    /// but used with success (RFC 8915, 4.2), or a server whose keys never work, or someone
    /// pretending they don't, would have us agree on new ones every minute.
    wait: Duration,
    /// Whether the first try has ended, well or badly.
    tried: bool,
    /// The network changed during a try, which may have been bound to fail: if it does, it is made
    /// again at once, and doesn't count.
    again: bool,
}

/// Key establishment with a list of servers.
pub struct Nts {
    hosts: Vec<Host>,
    /// Makes a TLS configuration: afresh for each connection, since it holds the time now.
    config: Box<dyn FnMut() -> Config>,
    lookups: VecDeque<(usize, String)>,
    agreed: VecDeque<Agreed>,
    news: VecDeque<(String, Result<(), Failure>)>,
}

impl Nts {
    /// For the servers named `hosts`. `config` must offer the protocol [`wire::ALPN`].
    pub fn new(hosts: &[&str], config: Box<dyn FnMut() -> Config>) -> Nts {
        let host = |name: &&str| Host {
            name: String::from(*name),
            stage: Stage::Idle,
            wait: RETRY,
            tried: false,
            again: false,
        };
        Nts {
            hosts: hosts.iter().map(host).collect(),
            config,
            lookups: VecDeque::new(),
            agreed: VecDeque::new(),
            news: VecDeque::new(),
        }
    }

    /// The network has come up, or changed, or the clock has been stepped (which can make a
    /// certificate good that wasn't): servers that failed are tried again now.
    pub fn retry(&mut self, now: Time) {
        for h in &mut self.hosts {
            if matches!(h.stage, Stage::Idle | Stage::Waiting(_)) {
                h.stage = Stage::Waiting(now);
                h.wait = RETRY;
            } else if !matches!(h.stage, Stage::Agreed) {
                h.again = true;
            }
        }
    }

    /// The NTP client has no more use for `host`'s keys (the server refuses them, or has
    /// stopped answering): agree on new ones, in a while.
    pub fn renew(&mut self, host: usize, now: Time) {
        if let Some(h) = self.hosts.get_mut(host)
            && matches!(h.stage, Stage::Agreed)
        {
            h.stage = Stage::Waiting(now + h.wait);
            h.wait = h.wait.doubled(LONGEST_WAIT);
        }
    }

    /// `host`'s keys have been used with success.
    pub fn working(&mut self, host: usize) {
        if let Some(h) = self.hosts.get_mut(host) {
            h.wait = RETRY;
        }
    }

    /// Whether some server's first try hasn't ended yet.
    pub fn first_tries(&self) -> bool {
        self.hosts.iter().any(|h| !h.tried)
    }

    /// The next name to look up, for the server with this number.
    pub fn take_lookup(&mut self) -> Option<(usize, String)> {
        self.lookups.pop_front()
    }

    /// Keys agreed, to give to the NTP client.
    pub fn take_agreed(&mut self) -> Option<Agreed> {
        self.agreed.pop_front()
    }

    /// How a try ended, for the log: the server's name, and why it failed if it did.
    pub fn take_news(&mut self) -> Option<(String, Result<(), Failure>)> {
        self.news.pop_front()
    }

    /// The addresses of the name [`Nts::take_lookup`] gave for `host` (none: it has none).
    pub fn looked_up(&mut self, stack: &mut Stack, host: usize, found: &[IpAddr], now: Time) {
        let Some(h) = self.hosts.get_mut(host) else { return };
        match core::mem::replace(&mut h.stage, Stage::Idle) {
            Stage::Naming => {
                self.connect(stack, host, found.iter().copied().take(ADDRESSES).collect(), now);
            }
            Stage::NamingTime(keys, port, worked) => {
                // An address of the family that just worked, if there is one.
                let same = found.iter().find(|a| a.is_ipv6() == worked.is_ipv6());
                match same.or(found.first()) {
                    Some(addr) => self.succeed(Agreed { host, addr: *addr, port, keys: *keys }),
                    None => self.fail(host, Failure::Lookup, now),
                }
            }
            other => h.stage = other,
        }
    }

    /// Starts what is due and gives up on what took too long; answers when to call again.
    pub fn poll(&mut self, stack: &mut Stack, now: Time) -> Option<Time> {
        for i in 0..self.hosts.len() {
            let h = &mut self.hosts[i];
            match &h.stage {
                Stage::Waiting(at) if *at <= now => {
                    h.stage = Stage::Naming;
                    self.lookups.push_back((i, h.name.clone()));
                }
                Stage::Talking(t) if t.until <= now => {
                    self.next_address(stack, i, Failure::TimedOut, now);
                }
                _ => {}
            }
        }
        let due = self.hosts.iter().map(|h| match &h.stage {
            Stage::Waiting(at) => Some(*at),
            Stage::Talking(t) => Some(t.until),
            _ => None,
        });
        due.fold(None, earliest)
    }

    /// Takes an event from the stack; answers whether it was for one of our connections.
    pub fn handle(&mut self, stack: &mut Stack, event: &Event, now: Time) -> bool {
        let (Event::TcpConnected(id)
        | Event::TcpReadable(id)
        | Event::TcpWritable(id)
        | Event::TcpClosed { id, .. }) = event
        else {
            return false;
        };
        let talking = |h: &Host| matches!(&h.stage, Stage::Talking(t) if t.tcp == *id);
        let Some(i) = self.hosts.iter().position(talking) else { return false };
        let mut result = self.advance(stack, i, now);
        // An ending connection may have brought the last of the answer with it; only if it
        // didn't is it a failure.
        if let (Ok(None), Event::TcpClosed { error, .. }) = (&result, event) {
            result = Err(Failure::Connection(*error));
        }
        match result {
            Ok(None) => {}
            Ok(Some((agreement, keys, addr))) => self.agreement(i, agreement, keys, addr),
            Err(why) => self.next_address(stack, i, why, now),
        }
        true
    }

    /// Opens a connection to the first of `to` that lets us.
    fn connect(&mut self, stack: &mut Stack, i: usize, mut to: VecDeque<IpAddr>, now: Time) {
        let mut why = Failure::Lookup;
        while let Some(addr) = to.pop_front() {
            let buffers = SharedBuffers::new(16 * 1024, 32 * 1024);
            match stack.tcp_connect(addr, wire::KE_PORT, None, buffers.boxed(), now) {
                Ok(tcp) => {
                    let client = Client::new((self.config)(), &self.hosts[i].name);
                    self.hosts[i].stage = Stage::Talking(Box::new(Talk {
                        tcp,
                        buffers,
                        client,
                        asked: false,
                        reply: Vec::new(),
                        addr,
                        others: to,
                        until: now + TIMEOUT,
                    }));
                    return;
                }
                Err(e) => why = Failure::Connection(Some(e)),
            }
        }
        self.fail(i, why, now);
    }

    /// Moves what has arrived through TLS and what TLS has to say to the connection. Answers the
    /// agreement, the keys and the address they came from once the server has said everything.
    #[allow(clippy::type_complexity)] // three things, once
    fn advance(
        &mut self,
        stack: &mut Stack,
        i: usize,
        now: Time,
    ) -> Result<Option<(Agreement, Association, IpAddr)>, Failure> {
        let Stage::Talking(t) = &mut self.hosts[i].stage else { return Ok(None) };
        let arrived = t.buffers.0.borrow_mut().read_all();
        let received = if arrived.is_empty() { Ok(()) } else { t.client.receive(&arrived) };
        if received.is_ok() && t.client.is_connected() && !t.asked {
            // A server that doesn't name the protocol might be something else entirely, which
            // would take our records for its own (section 4: it must be negotiated).
            if t.client.alpn() != Some(wire::ALPN) {
                return Err(Failure::Agreement(crate::Discard::Unsupported));
            }
            t.asked = true;
            t.client.write(&wire::agreement_request()).map_err(Failure::Tls)?;
        }
        // (Sent even after an error: it holds the alert that tells the server.)
        let out = t.client.take_outgoing();
        if t.buffers.0.borrow_mut().write(&out) < out.len() {
            return Err(Failure::Connection(None)); // never: we say far less than 16 KiB
        }
        stack.tcp_ready(t.tcp, now);
        received.map_err(Failure::Tls)?;
        let mut piece = [0u8; 1024];
        loop {
            match t.client.read(&mut piece) {
                0 => break,
                n => t.reply.extend_from_slice(&piece[..n]),
            }
        }
        let Some(agreement) = wire::parse_agreement(&t.reply).map_err(Failure::Agreement)? else {
            return Ok(None);
        };
        let draw = |to_us| t.client.export(wire::EXPORT_LABEL, &wire::export_context(to_us), 32);
        let keys = match (draw(false), draw(true)) {
            (Some(ours), Some(theirs)) => {
                Association::new(&ours, &theirs, agreement.cookies.clone())
            }
            _ => None,
        };
        let keys = keys.ok_or(Failure::Agreement(crate::Discard::Malformed))?;
        t.client.close();
        let _ = t.buffers.0.borrow_mut().write(&t.client.take_outgoing());
        stack.tcp_ready(t.tcp, now);
        stack.tcp_shutdown(t.tcp, now);
        stack.tcp_release(t.tcp, false, now);
        Ok(Some((agreement, keys, t.addr)))
    }

    /// Keys were agreed on: hand them over, or first look up the time server they are for.
    fn agreement(&mut self, i: usize, a: Agreement, keys: Association, addr: IpAddr) {
        match a.server {
            None => self.succeed(Agreed { host: i, addr, port: a.port, keys }),
            Some(name) => {
                self.hosts[i].stage = Stage::NamingTime(Box::new(keys), a.port, addr);
                self.lookups.push_back((i, name));
            }
        }
    }

    /// For a simulator without TLS: the server at the other end of the connection in progress
    /// agrees on keys, or fails.
    #[cfg(test)]
    pub(crate) fn test_agree(&mut self, stack: &mut Stack, host: usize, ok: bool, now: Time) {
        let Stage::Talking(t) = &self.hosts[host].stage else { return };
        let (tcp, addr) = (t.tcp, t.addr);
        if ok {
            stack.tcp_release(tcp, false, now);
            let keys = wire::tests::association(8);
            self.succeed(Agreed { host, addr, port: 123, keys });
        } else {
            self.next_address(stack, host, Failure::TimedOut, now);
        }
    }

    /// Which address is being talked to.
    #[cfg(test)]
    pub(crate) fn test_talking(&self, host: usize) -> Option<IpAddr> {
        match &self.hosts[host].stage {
            Stage::Talking(t) => Some(t.addr),
            _ => None,
        }
    }

    fn succeed(&mut self, agreed: Agreed) {
        let h = &mut self.hosts[agreed.host];
        h.stage = Stage::Agreed;
        h.again = false;
        h.tried = true;
        self.news.push_back((h.name.clone(), Ok(())));
        self.agreed.push_back(agreed);
    }

    /// This address failed: the server's next one, or give up for now.
    fn next_address(&mut self, stack: &mut Stack, i: usize, why: Failure, now: Time) {
        let Stage::Talking(t) = &mut self.hosts[i].stage else { return };
        stack.tcp_release(t.tcp, false, now);
        let others = core::mem::take(&mut t.others);
        if others.is_empty() {
            self.fail(i, why, now);
        } else {
            self.connect(stack, i, others, now);
        }
    }

    fn fail(&mut self, i: usize, why: Failure, now: Time) {
        let h = &mut self.hosts[i];
        if core::mem::take(&mut h.again) {
            h.stage = Stage::Waiting(now);
            return;
        }
        h.stage = Stage::Waiting(now + h.wait);
        h.wait = h.wait.doubled(LONGEST_WAIT);
        h.tried = true;
        self.news.push_back((h.name.clone(), Err(why)));
    }
}

#[cfg(test)]
#[path = "nts_tests.rs"]
mod tests;
