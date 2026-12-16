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
//! **What is done with them.** Once every server's first burst is in, the middle of the
//! servers' offsets is taken. Under 128 ms, the clock is *slewed*: the kernel moves it smoothly
//! (kernel interface 1.7, at most 500 µs a second), never backwards. A slew takes time to
//! happen (128 ms takes about four minutes), and measurements meanwhile still show what is left
//! of it, so slews are made at most once a polling interval, which is longer. A larger offset
//! *steps* the clock only when at least three servers agree to within 100 ms, by what they
//! agree on: one server, however sure, can't move the clock far. After an adjustment the samples
//! are forgotten (they were measured against the old clock).
//!
//! Like the resolver it is driven from outside and given the wall-clock time with each call
//! (nanoseconds since 1970); it answers with an [`Adjustment`] for the service to make.

use crate::IpAddr;
use crate::stack::{Event, Stack, UdpId};
use crate::time::{Duration, Time, earliest};
use crate::wire::ntp;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// Offsets below this are slewed.
pub const SLEW_LIMIT_NS: i64 = 128_000_000;
/// Servers agreeing within this may step the clock.
pub const AGREE_NS: i64 = 100_000_000;
/// How many must agree to step.
pub const STEP_QUORUM: usize = 3;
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
/// The most servers used.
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
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    offset: i64,
    delay: i64,
}

struct Server {
    addr: IpAddr,
    /// The question in flight: its socket, cookie, wall time sent, and when it times out.
    asking: Option<(UdpId, u64, i128, Time)>,
    samples: VecDeque<Sample>,
    next_at: Time,
    burst_left: u8,
    wait: Duration,
    /// Told by a kiss of death to go away.
    refused: bool,
}

/// The client.
#[derive(Default)]
pub struct Ntp {
    servers: Vec<Server>,
    adjustment: Option<Adjustment>,
    last_adjusted: Option<Time>,
}

impl Ntp {
    /// Sets the servers to use (DHCP's, or a default list), keeping what is known of any
    /// already in use.
    pub fn set_servers(&mut self, stack: &mut Stack, servers: &[IpAddr], now: Time) {
        let mut keep = Vec::new();
        for s in core::mem::take(&mut self.servers) {
            if servers.contains(&s.addr) {
                keep.push(s);
            } else if let Some((sock, ..)) = s.asking {
                stack.udp_close(sock);
            }
        }
        for a in servers.iter().take(MAX_SERVERS) {
            if !keep.iter().any(|s| s.addr == *a) {
                keep.push(Server {
                    addr: *a,
                    asking: None,
                    samples: VecDeque::new(),
                    next_at: now,
                    burst_left: BURST,
                    wait: RETRY,
                    refused: false,
                });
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
        for i in 0..self.servers.len() {
            let s = &mut self.servers[i];
            if let Some((sock, _, _, deadline)) = s.asking
                && deadline <= now
            {
                // No answer: wait longer each time, up to the usual interval.
                stack.udp_close(sock);
                s.asking = None;
                s.next_at = now + s.wait;
                s.wait = s.wait.doubled(POLL);
            }
            if s.refused || s.asking.is_some() || s.next_at > now {
                continue;
            }
            let Ok(sock) = stack.udp_open(0) else { continue };
            let cookie = stack.random_u16() as u64
                | (stack.random_u16() as u64) << 16
                | (stack.random_u16() as u64) << 32
                | (stack.random_u16() as u64) << 48;
            let mut q = Vec::new();
            ntp::write_request(&mut q, cookie);
            if stack.udp_send(sock, s.addr, ntp::PORT, &q, None, now).is_err() {
                stack.udp_close(sock);
                s.next_at = now + RETRY;
                continue;
            }
            s.asking = Some((sock, cookie, wall_ns, now + TIMEOUT));
            if s.burst_left > 0 {
                s.burst_left -= 1;
            }
            s.next_at = now + if s.burst_left > 0 { BURST_GAP } else { POLL };
        }
        self.servers
            .iter()
            .filter(|s| !s.refused)
            .map(|s| earliest(Some(s.next_at), s.asking.map(|a| a.3)))
            .fold(None, earliest)
    }

    /// Takes an event from the stack; answers whether it was the client's.
    pub fn handle(&mut self, stack: &mut Stack, event: &Event, wall_ns: i128, now: Time) -> bool {
        let Event::UdpReadable(sock) = event else { return false };
        let Some(i) = self.servers.iter().position(|s| s.asking.is_some_and(|a| a.0 == *sock))
        else {
            return false;
        };
        while let Some(d) = stack.udp_receive(*sock) {
            let s = &mut self.servers[i];
            let Some((_, cookie, sent_wall, _)) = s.asking else { break };
            if d.from != s.addr || d.port != ntp::PORT {
                continue;
            }
            let Ok(r) = ntp::parse(&d.data) else { continue };
            if r.origin != cookie {
                continue; // not an answer to our question
            }
            stack.udp_close(*sock);
            s.asking = None;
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
            let t1 = sent_wall;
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
        if self.servers.iter().any(|s| !s.refused && s.burst_left > 0) {
            return;
        }
        let mut offsets: Vec<i64> = self
            .servers
            .iter()
            .filter_map(|s| s.samples.iter().min_by_key(|x| x.delay).map(|x| x.offset))
            .collect();
        if offsets.is_empty() {
            return;
        }
        offsets.sort_unstable();
        let median = offsets[offsets.len() / 2];
        let adjustment = if median.abs() < SLEW_LIMIT_NS {
            // At most one slew an interval: the last may still be happening.
            if self.last_adjusted.is_some_and(|t| now - t < POLL) {
                return;
            }
            Some(Adjustment { offset_ns: median, step: false })
        } else {
            // The largest group agreeing within AGREE_NS; its middle, if three or more.
            let mut best: &[i64] = &[];
            for start in 0..offsets.len() {
                let end = offsets[start..]
                    .iter()
                    .take_while(|o| **o - offsets[start] <= AGREE_NS)
                    .count();
                if end > best.len() {
                    best = &offsets[start..start + end];
                }
            }
            (best.len() >= STEP_QUORUM)
                .then(|| Adjustment { offset_ns: best[best.len() / 2], step: true })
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

fn clamp(x: i128) -> i64 {
    x.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

#[cfg(test)]
#[path = "ntp_tests.rs"]
mod tests;
