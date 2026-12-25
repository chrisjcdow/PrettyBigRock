// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The NTP client (note 0038, section 8): what the clock should be, from several servers, in a
//! way no single liar can steer.
//!
//! Each server is asked four times, two seconds apart, when it is first known (so the first
//! adjustment comes quickly), then about every seventeen minutes; unanswered, it is asked again
//! after a minute, then less and less often. Each answer gives an **offset** (how far our clock
//! is from the server's) and a **delay** (the round trip); of each server's last eight, the one
//! with the least delay is trusted most, since a quick round trip has the least room for error
//! (RFC 5905's clock filter).
//!
//! **Plain and proved servers.** Anyone between us and a plain server can answer in its place.
//! A server we hold NTS keys for (`crate::nts`) proves each answer (note 0039, section 7).
//!
//! **What is done with them.** Once every server's first burst is in, the middle of the
//! servers' offsets is taken: the proved ones', if there are any. Under 128 ms, the clock is
//! *slewed*: the kernel moves it smoothly (kernel interface 1.7, at most 500 µs a second), never
//! backwards. A slew takes time to happen (128 ms takes about four minutes), and measurements
//! meanwhile still show what is left of it, so slews are made at most once a polling interval,
//! which is longer. A larger offset *steps* the clock only on three votes that agree to within
//! 100 ms, a plain server having one and a proved one two: one server, however sure, can't move
//! the clock far. And once a proved answer has ever arrived, plain servers can't step it without
//! one. After an adjustment the samples are forgotten (they were measured against the old
//! clock).
//!
//! Like the resolver it is driven from outside and given the wall-clock time with each call
//! (nanoseconds since 1970); it answers with an [`Adjustment`] for the service to make.

use crate::IpAddr;
use crate::nts::Agreed;
use crate::stack::{Event, Stack, UdpId};
use crate::time::{Duration, Time, earliest};
use crate::wire::ntp;
use crate::wire::nts::{Answer, Association, NONCE_LEN, UNIQUE_ID_LEN};
use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// Offsets below this are slewed.
pub const SLEW_LIMIT_NS: i64 = 128_000_000;
/// Servers agreeing within this may step the clock.
pub const AGREE_NS: i64 = 100_000_000;
/// How many votes a step needs, and how many each kind of server has.
pub const STEP_VOTES: u32 = 3;
const PLAIN_VOTES: u32 = 1;
const PROVED_VOTES: u32 = 2;
/// Unanswered questions in a row after which a proved server's keys are given up: it may have
/// moved, or forgotten them.
const LOST_AFTER: u32 = 4;
/// Samples kept a server.
const SAMPLES: usize = 8;
/// The usual time between questions: 1024 s, about seventeen minutes.
const POLL: Duration = Duration::secs(1024);
/// The first questions' spacing, and how many.
const BURST_GAP: Duration = Duration::secs(2);
const BURST: u8 = 4;
/// How long an answer may take.
const TIMEOUT: Duration = Duration::secs(2);
/// The first wait after no answer.
const RETRY: Duration = Duration::secs(64);
/// The most plain servers used.
pub const MAX_SERVERS: usize = 8;
/// The farthest a server's own time may be from its reference (RFC 5905's MAXDIST).
const MAX_ROOT_DISTANCE_NS: u64 = 1_500_000_000;

/// What the service should do to the clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Adjustment {
    /// How far to move it, in nanoseconds (positive: forwards).
    pub offset_ns: i64,
    /// Move it at once (else slew).
    pub step: bool,
    /// Whether a server that proves its answers had a say in it.
    pub proved: bool,
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    offset: i64,
    delay: i64,
}

/// The question in flight.
#[derive(Clone, Copy)]
struct Asking {
    socket: UdpId,
    /// Our random transmit timestamp, which the answer must repeat.
    stamp: u64,
    /// The same for a proved server: a longer number, inside what is proved.
    id: [u8; UNIQUE_ID_LEN],
    sent_wall: i128,
    until: Time,
}

/// What a proved server's answers are checked with.
struct Proof {
    /// The server's number in `crate::nts`'s list.
    host: usize,
    keys: Association,
}

struct Server {
    addr: IpAddr,
    port: u16,
    proof: Option<Proof>,
    asking: Option<Asking>,
    samples: VecDeque<Sample>,
    next_at: Time,
    burst_left: u8,
    wait: Duration,
    /// Told by a kiss of death to go away.
    refused: bool,
    /// Questions gone unanswered since the last answer.
    unanswered: u32,
}

impl Server {
    fn new(addr: IpAddr, port: u16, proof: Option<Proof>, now: Time) -> Server {
        Server {
            addr,
            port,
            proof,
            asking: None,
            samples: VecDeque::new(),
            next_at: now,
            burst_left: BURST,
            wait: RETRY,
            refused: false,
            unanswered: 0,
        }
    }

    /// Whether its first burst may still bring something worth waiting for. (A server that
    /// doesn't answer mustn't hold up the others.)
    fn starting(&self) -> bool {
        !self.refused && self.unanswered == 0 && (self.burst_left > 0 || self.asking.is_some())
    }
}

/// The client.
#[derive(Default)]
pub struct Ntp {
    servers: Vec<Server>,
    adjustment: Option<Adjustment>,
    last_adjusted: Option<Time>,
    /// Whether a proved answer has ever arrived: from then on a step needs one.
    proved: bool,
    /// Whether to wait before stepping on plain servers' word: NTS is still being tried.
    expecting_proof: bool,
    /// Servers (by `crate::nts`'s numbers) whose keys are no use any more.
    lost: Vec<usize>,
}

impl Ntp {
    /// Says whether proved servers may be about to join, so that plain ones can't step the clock
    /// yet.
    pub fn expect_proof(&mut self, expecting: bool, now: Time) {
        let over = self.expecting_proof && !expecting;
        self.expecting_proof = expecting;
        if over {
            self.decide(now);
        }
    }

    /// Adds a server whose answers can be proved, in place of any it gave before.
    pub fn add_proved(&mut self, stack: &mut Stack, server: Agreed, now: Time) {
        let Agreed { host, addr, port, keys } = server;
        self.drop_proved(stack, host);
        self.servers.push(Server::new(addr, port, Some(Proof { host, keys }), now));
    }

    /// A server that needs new keys, once.
    pub fn take_lost(&mut self) -> Option<usize> {
        self.lost.pop()
    }

    /// Whether the clock now follows servers that prove their answers.
    pub fn is_proved(&self) -> bool {
        self.servers.iter().any(|s| s.proof.is_some() && !s.samples.is_empty())
    }

    fn drop_proved(&mut self, stack: &mut Stack, host: usize) {
        self.servers.retain(|s| {
            let gone = s.proof.as_ref().is_some_and(|p| p.host == host);
            if gone && let Some(a) = s.asking {
                stack.udp_close(a.socket);
            }
            !gone
        });
    }

    /// Sets the plain servers to use (DHCP's, or a default list), keeping what is known of any
    /// already in use.
    pub fn set_servers(&mut self, stack: &mut Stack, servers: &[IpAddr], now: Time) {
        let mut keep = Vec::new();
        for s in core::mem::take(&mut self.servers) {
            if s.proof.is_some() || servers.contains(&s.addr) {
                keep.push(s);
            } else if let Some(a) = s.asking {
                stack.udp_close(a.socket);
            }
        }
        for a in servers.iter().take(MAX_SERVERS) {
            if !keep.iter().any(|s| s.proof.is_none() && s.addr == *a) {
                keep.push(Server::new(*a, ntp::PORT, None, now));
            }
        }
        self.servers = keep;
    }

    /// The adjustment decided on, if any, to make once.
    pub fn take_adjustment(&mut self) -> Option<Adjustment> {
        self.adjustment.take()
    }

    /// Sends the questions due, gives up on unanswered ones, and answers when to call again.
    pub fn poll(&mut self, stack: &mut Stack, wall_ns: i128, now: Time) -> Option<Time> {
        let mut missed = false;
        for s in &mut self.servers {
            if let Some(a) = s.asking
                && a.until <= now
            {
                // No answer: wait longer each time, up to the usual interval.
                stack.udp_close(a.socket);
                s.asking = None;
                s.next_at = now + s.wait;
                s.wait = s.wait.doubled(POLL);
                s.unanswered += 1;
                missed = true;
            }
            if s.refused || s.asking.is_some() || s.next_at > now {
                continue;
            }
            let mut stamp = [0; 8];
            stack.random_bytes(&mut stamp);
            let stamp = u64::from_le_bytes(stamp);
            let mut id = [0; UNIQUE_ID_LEN];
            let mut q = Vec::new();
            match &mut s.proof {
                None => ntp::write_request(&mut q, stamp),
                Some(p) => {
                    let mut nonce = [0; NONCE_LEN];
                    stack.random_bytes(&mut id);
                    stack.random_bytes(&mut nonce);
                    let asked = p.keys.question(&mut q, stamp, &id, &nonce);
                    if !asked || s.unanswered >= LOST_AFTER {
                        self.lost.push(p.host);
                        s.refused = true; // until `add_proved` replaces it
                        continue;
                    }
                }
            }
            let Ok(socket) = stack.udp_open(0) else { continue };
            if stack.udp_send(socket, s.addr, s.port, &q, None, now).is_err() {
                stack.udp_close(socket);
                s.next_at = now + RETRY;
                s.unanswered += 1;
                missed = true;
                continue;
            }
            s.asking = Some(Asking { socket, stamp, id, sent_wall: wall_ns, until: now + TIMEOUT });
            if s.burst_left > 0 {
                s.burst_left -= 1;
            }
            s.next_at = now + if s.burst_left > 0 { BURST_GAP } else { POLL };
        }
        if missed {
            // It may have been the one the others were waiting for.
            self.decide(now);
        }
        self.servers
            .iter()
            .filter(|s| !s.refused)
            .map(|s| earliest(Some(s.next_at), s.asking.map(|a| a.until)))
            .fold(None, earliest)
    }

    /// Takes an event from the stack; answers whether it was the client's.
    pub fn handle(&mut self, stack: &mut Stack, event: &Event, wall_ns: i128, now: Time) -> bool {
        let Event::UdpReadable(sock) = event else { return false };
        let asked = |s: &Server| s.asking.is_some_and(|a| a.socket == *sock);
        let Some(i) = self.servers.iter().position(asked) else {
            return false;
        };
        while let Some(d) = stack.udp_receive(*sock) {
            let s = &mut self.servers[i];
            let Some(asked) = s.asking else { break };
            if d.from != s.addr || d.port != s.port {
                continue;
            }
            let Ok(r) = ntp::parse(&d.data) else { continue };
            if r.origin != asked.stamp {
                continue; // not an answer to our question
            }
            if let Some(p) = &mut s.proof {
                match p.keys.open(&d.data, &asked.id) {
                    Ok(Answer::Genuine) => self.proved = true,
                    // Anyone who saw the question could have written this one, so it only ends
                    // these keys, which costs a new agreement. The time isn't touched.
                    Ok(Answer::Refused) => {
                        stack.udp_close(*sock);
                        s.asking = None;
                        s.refused = true;
                        self.lost.push(p.host);
                        self.decide(now);
                        return true;
                    }
                    // Not from the server: keep waiting for the one that is.
                    Err(_) => continue,
                }
            }
            stack.udp_close(*sock);
            s.asking = None;
            s.unanswered = 0;
            if r.stratum == 0 {
                // A kiss of death (RFC 5905, section 7.4).
                match &r.refid {
                    b"RATE" => s.next_at = now + POLL.doubled(Duration::secs(4 * 1024)),
                    b"DENY" | b"RSTR" => s.refused = true,
                    _ => {}
                }
                return true;
            }
            let unsynchronised = r.leap == 3 || r.stratum >= 16;
            if unsynchronised
                || r.transmit == 0
                || r.receive == 0
                || r.root_distance_ns > MAX_ROOT_DISTANCE_NS
            {
                return true;
            }
            // T1 and T4 ours, T2 and T3 the server's.
            let t1 = asked.sent_wall;
            let t4 = wall_ns;
            let t2 = ntp::to_unix_ns(r.receive, t1);
            let t3 = ntp::to_unix_ns(r.transmit, t4);
            let delay = (t4 - t1) - (t3 - t2);
            let offset = ((t2 - t1) + (t3 - t4)) / 2;
            if !(0..=10_000_000_000).contains(&delay) {
                return true;
            }
            s.wait = RETRY;
            if s.samples.len() == SAMPLES {
                s.samples.pop_front();
            }
            s.samples.push_back(Sample { offset: clamp(offset), delay: clamp(delay) });
            self.decide(now);
            return true;
        }
        true
    }

    /// Looks at every server's best sample; decides on an adjustment once the first bursts
    /// are over.
    fn decide(&mut self, now: Time) {
        if self.servers.iter().any(Server::starting) {
            return;
        }
        // Each server's best offset, and its votes; in order, for finding who agrees.
        let proved = |group: &[(i64, u32)]| group.iter().any(|g| g.1 == PROVED_VOTES);
        let mut offsets: Vec<(i64, u32)> = self
            .servers
            .iter()
            .filter_map(|s| {
                let votes = if s.proof.is_some() { PROVED_VOTES } else { PLAIN_VOTES };
                s.samples.iter().min_by_key(|x| x.delay).map(|x| (x.offset, votes))
            })
            .collect();
        offsets.sort_unstable();
        let Some(middle) = middle_of(&offsets) else { return };
        let adjustment = if middle.unsigned_abs() < SLEW_LIMIT_NS as u64 {
            // At most one slew an interval: the last may still be happening.
            if self.last_adjusted.is_some_and(|t| now - t < POLL) {
                return;
            }
            Some(Adjustment { offset_ns: middle, step: false, proved: proved(&offsets) })
        } else {
            // The servers agreeing within AGREE_NS with the most votes between them. If proof is
            // needed, only those among whom somebody has some.
            let votes = |group: &[(i64, u32)]| group.iter().map(|g| g.1).sum::<u32>();
            let mut best: &[(i64, u32)] = &[];
            for start in 0..offsets.len() {
                let near = |o: &&(i64, u32)| o.0.saturating_sub(offsets[start].0) <= AGREE_NS;
                let end = start + offsets[start..].iter().take_while(near).count();
                let group = &offsets[start..end];
                let allowed = proved(group) || !(self.proved || self.expecting_proof);
                if allowed && votes(group) > votes(best) {
                    best = group;
                }
            }
            (votes(best) >= STEP_VOTES)
                .then(|| middle_of(best))
                .flatten()
                .map(|offset_ns| Adjustment { offset_ns, step: true, proved: proved(best) })
        };
        if let Some(a) = adjustment {
            self.adjustment = Some(a);
            self.last_adjusted = Some(now);
            // The samples were against the old clock.
            for s in &mut self.servers {
                s.samples.clear();
            }
        }
    }
}

/// The middle offset of `offsets` (in order): of the proved ones, if there are any.
fn middle_of(offsets: &[(i64, u32)]) -> Option<i64> {
    let most = offsets.iter().map(|o| o.1).max()?;
    let trusted: Vec<i64> = offsets.iter().filter(|o| o.1 == most).map(|o| o.0).collect();
    trusted.get(trusted.len() / 2).copied()
}

fn clamp(x: i128) -> i64 {
    x.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

#[cfg(test)]
#[path = "ntp_tests.rs"]
mod tests;
