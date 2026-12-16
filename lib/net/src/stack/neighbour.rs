// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! A card's **neighbour cache**: the hardware address of each machine on its network that we
//! send to, found with ARP (IPv4) or neighbour discovery (IPv6). Both use the state machine of
//! RFC 4861, section 7.3: an entry is *incomplete* while we ask, *reachable* once the neighbour
//! answered recently, *stale* when that was a while ago (still used, but checked again if we
//! send: *delay*, then *probe*).
//!
//! Entries are made only for addresses we send to (note 0038, section 2): a message from a
//! stranger updates an entry we already have but never makes a new one, so a flood of made-up
//! senders can't fill the cache. Each card holds at most [`MAX_ENTRIES`]; packets waiting for an
//! answer are capped too.

use super::Duration;
use crate::time::Time;
use crate::{IpAddr, Mac};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// The most entries a card keeps (note 0038, section 7).
pub const MAX_ENTRIES: usize = 256;
/// The most frames waiting for one neighbour's address (RFC 4861, section 7.2.2, says to keep
/// at least one): enough for a large datagram's fragments.
const MAX_WAITING: usize = 64;
/// The most bytes waiting on one card, for all its neighbours together.
pub const MAX_WAITING_BYTES: usize = 256 * 1024;
/// How many times to ask before giving up (RFC 4861's MAX_MULTICAST_SOLICIT and
/// MAX_UNICAST_SOLICIT).
const MAX_SOLICIT: u8 = 3;
/// The time between asking (RFC 4861's RETRANS_TIMER).
const RETRANS: Duration = Duration::secs(1);
/// How long an answer counts as recent (REACHABLE_TIME; the stack varies it, as RFC 4861 says,
/// with [`Neighbours::reachable_for`]).
pub const REACHABLE: Duration = Duration::secs(30);
/// How long to wait in *delay* for the connection itself to confirm the neighbour before
/// probing (DELAY_FIRST_PROBE_TIME).
const DELAY: Duration = Duration::secs(5);
/// How long a stale entry nobody uses is kept.
const FORGET_STALE: Duration = Duration::secs(20 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Incomplete,
    Reachable,
    Stale,
    Delay,
    Probe,
}

struct Entry {
    mac: Option<Mac>,
    state: State,
    /// When this state's timer runs out.
    deadline: Time,
    /// Solicitations sent in this state.
    asked: u8,
    /// Frames waiting for the address (whole frames, their destination not yet filled in).
    waiting: Vec<Vec<u8>>,
}

/// What [`Neighbours::lookup`] decided about a frame.
pub enum Lookup {
    /// Send it now, to this address.
    Send(Mac, Vec<u8>),
    /// It waits for an answer; if `ask` is set, send the first solicitation now.
    Waiting {
        /// Ask now.
        ask: bool,
    },
    /// The cache is full, or so is the entry's queue: the frame is given back to be dropped.
    Full(Vec<u8>),
}

/// What the timers want done.
pub enum Action {
    /// Ask for `ip`'s address: to the group (`None`, by broadcast or multicast) or the
    /// neighbour itself (probing an address we already have).
    Ask(IpAddr, Option<Mac>),
    /// Nobody answered: these frames that waited are dropped.
    Failed(Vec<Vec<u8>>),
}

/// One card's cache.
#[derive(Default)]
pub struct Neighbours {
    map: BTreeMap<IpAddr, Entry>,
    /// The current REACHABLE_TIME (randomised by the stack around [`REACHABLE`]).
    reachable: Option<Duration>,
    /// Bytes in frames waiting, over every entry.
    waiting_bytes: usize,
}

impl Neighbours {
    /// Sets how long a confirmed neighbour counts as reachable.
    pub fn reachable_for(&mut self, d: Duration) {
        self.reachable = Some(d);
    }

    /// Forgets every entry (the link went down), keeping the settings.
    pub fn forget(&mut self) {
        self.map.clear();
        self.waiting_bytes = 0;
    }

    fn reachable(&self) -> Duration {
        self.reachable.unwrap_or(REACHABLE)
    }

    /// The address for `ip` if it is known; otherwise `frame` waits and we may need to ask.
    pub fn lookup(&mut self, ip: IpAddr, frame: Vec<u8>, now: Time) -> Lookup {
        if let Some(e) = self.map.get_mut(&ip) {
            match (e.state, e.mac) {
                (State::Stale, Some(mac)) => {
                    // Using a stale entry: wait a little for the connection to confirm it,
                    // then probe (RFC 4861, section 7.3.3).
                    e.state = State::Delay;
                    e.deadline = now + DELAY;
                    return Lookup::Send(mac, frame);
                }
                (_, Some(mac)) => return Lookup::Send(mac, frame),
                (_, None) => {
                    if self.waiting_bytes + frame.len() > MAX_WAITING_BYTES {
                        return Lookup::Full(frame);
                    }
                    if e.waiting.len() >= MAX_WAITING {
                        // RFC 4861: the oldest waiting packet makes room for the newest.
                        let old = e.waiting.remove(0);
                        self.waiting_bytes -= old.len();
                    }
                    self.waiting_bytes += frame.len();
                    e.waiting.push(frame);
                    return Lookup::Waiting { ask: false };
                }
            }
        }
        if (self.map.len() >= MAX_ENTRIES && !self.evict(now))
            || self.waiting_bytes + frame.len() > MAX_WAITING_BYTES
        {
            return Lookup::Full(frame);
        }
        self.waiting_bytes += frame.len();
        let waiting = alloc::vec![frame];
        self.map.insert(
            ip,
            Entry {
                mac: None,
                state: State::Incomplete,
                deadline: now + RETRANS,
                asked: 1,
                waiting,
            },
        );
        Lookup::Waiting { ask: true }
    }

    /// Makes room by forgetting the stale entry unused longest. Entries in use stay.
    fn evict(&mut self, _now: Time) -> bool {
        let victim = self
            .map
            .iter()
            .filter(|(_, e)| e.state == State::Stale)
            .min_by_key(|(_, e)| e.deadline)
            .map(|(ip, _)| *ip);
        match victim {
            Some(ip) => {
                self.map.remove(&ip);
                true
            }
            None => false,
        }
    }

    /// Takes in what a neighbour said about itself (RFC 4861, section 7.2.5): its address
    /// `mac`, whether this answers our question (`solicited`), and whether it should replace
    /// what we have (`override_`). Only entries we already have are changed. Returns the
    /// frames that were waiting, now with somewhere to go.
    pub fn answer(
        &mut self,
        ip: IpAddr,
        mac: Option<Mac>,
        solicited: bool,
        override_: bool,
        now: Time,
    ) -> Option<(Mac, Vec<Vec<u8>>)> {
        let reachable = self.reachable();
        let e = self.map.get_mut(&ip)?;
        if e.state == State::Incomplete {
            let mac = mac?;
            e.mac = Some(mac);
            if solicited {
                e.state = State::Reachable;
                e.deadline = now + reachable;
            } else {
                e.state = State::Stale;
                e.deadline = now + FORGET_STALE;
            }
            e.asked = 0;
            let frames = core::mem::take(&mut e.waiting);
            self.waiting_bytes -= frames.iter().map(Vec::len).sum::<usize>();
            return Some((mac, frames));
        }
        let changed = mac.is_some() && mac != e.mac;
        if !override_ && changed {
            // A different address without the right to replace ours: note only that ours may
            // be out of date.
            if e.state == State::Reachable {
                e.state = State::Stale;
                e.deadline = now + FORGET_STALE;
            }
            return None;
        }
        if let Some(m) = mac {
            e.mac = Some(m);
        }
        if solicited {
            e.state = State::Reachable;
            e.deadline = now + reachable;
            e.asked = 0;
        } else if changed {
            e.state = State::Stale;
            e.deadline = now + FORGET_STALE;
        }
        None
    }

    /// Runs the timers due by `now`.
    pub fn poll(&mut self, now: Time) -> Vec<Action> {
        let mut actions = Vec::new();
        let mut gone = Vec::new();
        for (ip, e) in self.map.iter_mut() {
            if e.deadline > now {
                continue;
            }
            match e.state {
                State::Incomplete | State::Probe if e.asked >= MAX_SOLICIT => {
                    gone.push(*ip);
                }
                State::Incomplete => {
                    e.asked += 1;
                    e.deadline = now + RETRANS;
                    actions.push(Action::Ask(*ip, None));
                }
                State::Probe => {
                    e.asked += 1;
                    e.deadline = now + RETRANS;
                    actions.push(Action::Ask(*ip, e.mac));
                }
                State::Reachable => {
                    e.state = State::Stale;
                    e.deadline = now + FORGET_STALE;
                }
                State::Delay => {
                    e.state = State::Probe;
                    e.asked = 1;
                    e.deadline = now + RETRANS;
                    actions.push(Action::Ask(*ip, e.mac));
                }
                State::Stale => gone.push(*ip),
            }
        }
        for ip in gone {
            if let Some(e) = self.map.remove(&ip) {
                self.waiting_bytes -= e.waiting.iter().map(Vec::len).sum::<usize>();
                actions.push(Action::Failed(e.waiting));
            }
        }
        actions
    }

    /// When the next timer is due.
    pub fn next_deadline(&self) -> Option<Time> {
        self.map.values().map(|e| e.deadline).min()
    }

    /// How many entries there are.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}
