// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The NTP client (note 0038, section 8): what the clock should be, from several servers, in a
//! way no single liar can steer.
//!
//! Each server is asked four times, two seconds apart, when it is first known (so the first
//! adjustment comes quickly), then in rounds about seventeen minutes apart, all servers at once: a
//! computer's clock can drift by a tenth of a second between rounds, so answers taken at
//! different times can't be compared. Unanswered, a server is asked again after a minute, then
//! less and less often. Each answer gives an **offset** (how far our clock is from the server's)
//! and a **delay** (the round trip); of a server's last few, the one with the least delay is
//! trusted most, since a quick round trip has the least room for error, less something for its
//! age (RFC 5905's clock filter).
//!
//! **Plain and proved servers.** Anyone between us and a plain server can answer in its place.
//! A server we hold NTS keys for (`crate::nts`) proves each answer (note 0039, section 7).
//!
//! **Who is followed.** Once the servers' first bursts are in, the largest group of servers whose
//! offsets agree to within 100 ms is found. A plain server has one vote and a proved one two. The
//! clock follows a group only if it has more than half of all the votes, or two proved servers.
//! So a liar must agree with somebody honest to within 100 ms, which is then as far as it can
//! lead the clock astray; and forged plain servers, of which there may be many, can't outvote two
//! that prove what they say. A server alone is followed only if nobody else has said anything or
//! is expected to. Where nobody has a majority the clock is left alone.
//!
//! **What is done.** To the middle of the group (of its proved servers, if it has any): under
//! 128 ms, the clock is *slewed*: the kernel moves it smoothly (kernel interface 1.7, at most
//! 500 µs a second), never backwards. A slew takes time to happen (128 ms takes about four
//! minutes), and measurements meanwhile still show what is left of it, so slews are made at most
//! once a round, however often a server joins. A larger offset *steps* the clock, which takes three votes: one server alone,
//! however sure, never can. Those with fewer slew it by 128 ms a round instead: slow, but the
//! only server there is can still bring back a clock that drifted while the network was away. Once a proved answer has ever arrived, a
//! group with no proved server in it can't step the clock, and can slew it only half a second in
//! all: blocking the proved ones gains hardly anything.
//!
//! After an adjustment the samples are forgotten, and so are the questions in flight: both are
//! about the clock as it was. Nor does an answer count that was asked for while a slew was still
//! going on, which would have what is left of it made twice.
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
/// How far plain servers can slew the clock, all told, after a proved answer has arrived and
/// before proof has had a say again.
const UNPROVED_NS: i64 = 500_000_000;
/// The longest a decision waits for servers' first bursts, however many of them there are.
const GATHER: Duration = Duration::secs(12);
/// Unanswered questions in a row after which a proved server's keys are given up: it may have
/// moved, or forgotten them.
const LOST_AFTER: u32 = 4;
/// Samples kept a server.
const SAMPLES: usize = 8;
/// How long a sample counts: two rounds and a half. After that the clock's own drift has made it
/// wrong.
const KEPT: Duration = Duration::secs(5 * 512);
/// How much a sample's age counts against it: as if its round trip had taken 50 millionths of its
/// age longer, which is about how fast an ordinary clock drifts.
const AGE_PPM: u64 = 50;
/// The least time between two slews. (Rounds are further apart; the first may come sooner after
/// the first questions.)
const SLEW_GAP: Duration = Duration::secs(400);
/// How long a slew takes, for each nanosecond of it: the kernel moves the clock by at most 500
/// millionths.
const SLEW_TIME: u64 = 2000;
/// How long to wait, after a server joins, before slewing towards those too few to step: the
/// others may only be slow to join, and a step soon is better than a slew now.
const SETTLED: Duration = Duration::secs(300);
/// The time between rounds of questions: 1024 s, about seventeen minutes.
const POLL: Duration = Duration::secs(1024);
/// The first questions' spacing, and how many.
const BURST_GAP: Duration = Duration::secs(2);
const BURST: u8 = 4;
/// How long an answer may take.
const TIMEOUT: Duration = Duration::secs(2);
/// How long a server that refuses us is left alone, even if it leaves the list and comes back.
const REFUSED: Duration = Duration::secs(24 * 3600);
/// How many such servers are remembered.
const MAX_LEFT_ALONE: usize = 64;
/// The first wait after no answer.
const RETRY: Duration = Duration::secs(64);
/// The most plain servers used.
pub const MAX_SERVERS: usize = 16;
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
    at: Time,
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
    /// How many times the clock had been moved when it was asked.
    clock: u64,
    /// Somebody answered that the server doesn't know our keys. Anyone who saw the question could
    /// have, so the real answer is still waited for (RFC 8915, 5.7).
    refused: bool,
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
    /// Its last answer was no use: it doesn't know the time itself, or wants to be left alone.
    useless: bool,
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
            useless: false,
        }
    }

    /// Whether its first burst may still bring something worth waiting for. (A server that
    /// doesn't answer mustn't hold up the others.)
    fn starting(&self) -> bool {
        self.answering() && (self.burst_left > 0 || self.asking.is_some())
    }

    /// Whether it can be expected to answer: its votes then count towards what a majority is,
    /// even before it has voted, so that the first to answer don't decide without the rest.
    fn answering(&self) -> bool {
        !self.refused && self.unanswered == 0 && !self.useless
    }

    fn votes(&self) -> u32 {
        if self.proof.is_some() { PROVED_VOTES } else { PLAIN_VOTES }
    }

    /// Its answer was no use: don't wait for more of its first ones.
    fn no_use(&mut self) {
        self.useless = true;
        self.burst_left = 0;
    }
}

/// The client.
#[derive(Default)]
pub struct Ntp {
    servers: Vec<Server>,
    adjustment: Option<Adjustment>,
    last_adjusted: Option<Time>,
    /// The round the last slew was made in ([`round_of`]).
    slewed_in: Option<u64>,
    /// When the last slew will be over.
    slewing_until: Time,
    /// When a server last joined.
    joined: Time,
    /// Whether a proved answer has ever arrived: from then on a step needs one.
    proved: bool,
    /// Whether to wait before stepping on plain servers' word: NTS is still being tried.
    expecting_proof: bool,
    /// Servers (by `crate::nts`'s numbers) whose keys are no use any more.
    lost: Vec<usize>,
    /// Servers whose keys have been used with success.
    working: Vec<usize>,
    /// Servers that asked to be left alone, and until when: DHCP may name one again in a moment
    /// (a link that comes and goes), and it would seem to be new.
    left_alone: Vec<(IpAddr, Time)>,
    /// How many times the clock has been moved.
    moved: u64,
    /// How far plain servers have slewed the clock since proof last had a say.
    unproved_ns: i64,
    /// Until when to wait for servers that are only starting.
    gathering: Option<Time>,
    /// Times before this can't be now (nanoseconds since 1970).
    earliest_ns: i128,
}

/// A server's vote: its best offset, how many votes it has.
type Vote = (i64, u32);

impl Ntp {
    /// Says when this system was built (nanoseconds since 1970): a server that says it is earlier
    /// than that is wrong, and a clock set so would make old certificates good again.
    pub fn built(&mut self, unix_ns: i128) {
        self.earliest_ns = unix_ns;
    }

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
        self.joined = now;
        self.servers.push(Server::new(addr, port, Some(Proof { host, keys }), now));
    }

    /// A server that needs new keys, once.
    pub fn take_lost(&mut self) -> Option<usize> {
        self.lost.pop()
    }

    /// Whether [`Ntp::take_lost`] has something to give.
    pub fn has_lost(&self) -> bool {
        !self.lost.is_empty()
    }

    /// A server whose keys have just been used with success, once for each time.
    pub fn take_working(&mut self) -> Option<usize> {
        self.working.pop()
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
                let mut s = Server::new(*a, ntp::PORT, None, now);
                if let Some((_, until)) = self.left_alone.iter().find(|l| l.0 == *a && l.1 > now) {
                    s.next_at = *until;
                    s.no_use();
                }
                keep.push(s);
                self.joined = now;
            }
        }
        self.servers = keep;
    }

    /// The network has come back, or changed: servers that didn't answer may now, and are asked
    /// afresh.
    pub fn retry(&mut self, stack: &mut Stack, now: Time) {
        for s in self.servers.iter_mut().filter(|s| !s.refused && s.unanswered > 0) {
            // (A question on its way went to the network as it was.)
            if let Some(a) = s.asking.take() {
                stack.udp_close(a.socket);
            }
            (s.next_at, s.wait) = (now, RETRY);
            (s.unanswered, s.burst_left) = (0, BURST);
        }
    }

    /// The adjustment decided on, if any, to make once, and now: nothing is asked or decided
    /// between deciding on one and this, and whatever was asked before it doesn't count after.
    /// Call [`Ntp::poll`] again when it is made.
    pub fn take_adjustment(&mut self) -> Option<Adjustment> {
        let a = self.adjustment.take()?;
        self.moved += 1;
        Some(a)
    }

    /// Sends the questions due, gives up on unanswered ones, and answers when to call again.
    pub fn poll(&mut self, stack: &mut Stack, wall_ns: i128, now: Time) -> Option<Time> {
        if self.adjustment.is_some() {
            return None;
        }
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
                // Nobody contradicted whoever said the keys are no use, so new ones are needed.
                if a.refused
                    && let Some(p) = &s.proof
                {
                    self.lost.push(p.host);
                    s.refused = true; // until `add_proved` replaces it
                }
            }
            if s.refused || s.asking.is_some() || s.next_at > now {
                continue;
            }
            // The socket first: a question with proof uses up a cookie, whether it is sent or not.
            let Ok(socket) = stack.udp_open(0) else {
                s.next_at = now + RETRY;
                continue;
            };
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
                        stack.udp_close(socket);
                        self.lost.push(p.host);
                        s.refused = true; // until `add_proved` replaces it
                        continue;
                    }
                }
            }
            if stack.udp_send(socket, s.addr, s.port, &q, None, now).is_err() {
                stack.udp_close(socket);
                s.next_at = now + RETRY;
                s.unanswered += 1;
                missed = true;
                continue;
            }
            s.asking = Some(Asking {
                socket,
                stamp,
                id,
                sent_wall: wall_ns,
                until: now + TIMEOUT,
                clock: self.moved,
                refused: false,
            });
            if s.burst_left > 0 {
                s.burst_left -= 1;
            }
            s.next_at = if s.burst_left > 0 { now + BURST_GAP } else { next_round(now) };
        }
        if missed || self.gathering.is_some_and(|t| t <= now) {
            // It may have been the one the others were waiting for, or they have waited enough.
            self.decide(now);
        }
        self.servers
            .iter()
            .filter(|s| !s.refused)
            // (While it is being asked, nothing is due until it answers or its time is up.)
            .map(|s| Some(s.asking.map_or(s.next_at, |a| a.until)))
            .chain([self.gathering.filter(|t| *t > now)])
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
                    Ok(Answer::Genuine) => {
                        self.proved = true;
                        if r.stratum != 0 {
                            self.working.push(p.host);
                        }
                    }
                    // (See `Asking::refused`.)
                    Ok(Answer::Refused) => {
                        s.asking = Some(Asking { refused: true, ..asked });
                        continue;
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
                    b"DENY" | b"RSTR" => {
                        s.refused = true;
                        // One that can prove itself is one of few, and it may only refuse this
                        // network: it is tried again, less and less often, with new keys.
                        self.lost.extend(s.proof.as_ref().map(|p| p.host));
                    }
                    _ => {}
                }
                s.no_use();
                if s.proof.is_none() && (s.refused || s.next_at > now + POLL) {
                    let until = if s.refused { now + REFUSED } else { s.next_at };
                    let addr = s.addr;
                    self.left_alone.retain(|l| l.0 != addr && l.1 > now);
                    if self.left_alone.len() < MAX_LEFT_ALONE {
                        self.left_alone.push((addr, until));
                    }
                }
                self.decide(now);
                return true;
            }
            let unsynchronised = r.leap == 3 || r.stratum >= 16;
            if unsynchronised
                || r.transmit == 0
                || r.receive == 0
                || r.root_distance_ns > MAX_ROOT_DISTANCE_NS
            {
                s.no_use();
                self.decide(now);
                return true;
            }
            let asked_at = Time(asked.until.0.saturating_sub(TIMEOUT.0));
            let slewing = asked_at < self.slewing_until;
            if asked.clock != self.moved || self.adjustment.is_some() || slewing {
                // Half of it is about the clock as it was: a step in between would read as half
                // a step more. And during a slew it would show what is left of it.
                return true;
            }
            // T1 and T4 ours, T2 and T3 the server's.
            let t1 = asked.sent_wall;
            let t4 = wall_ns;
            let t2 = ntp::to_unix_ns(r.receive, t1);
            let t3 = ntp::to_unix_ns(r.transmit, t4);
            let delay = (t4 - t1) - (t3 - t2);
            let offset = ((t2 - t1) + (t3 - t4)) / 2;
            if !(0..=10_000_000_000).contains(&delay) || t3 < self.earliest_ns {
                s.no_use();
                self.decide(now);
                return true;
            }
            s.useless = false;
            s.wait = RETRY;
            if s.samples.len() == SAMPLES {
                s.samples.pop_front();
            }
            s.samples.push_back(Sample { offset: clamp(offset), delay: clamp(delay), at: now });
            self.decide(now);
            return true;
        }
        true
    }

    /// Whether to wait a little for servers whose first bursts aren't over. Plain ones aren't
    /// waited for when two proved ones have spoken, nor anyone for longer than [`GATHER`].
    fn wait_for_more(&mut self, now: Time) -> bool {
        let spoken = self.servers.iter().filter(|s| s.proof.is_some() && !s.samples.is_empty());
        let enough = spoken.count() >= 2;
        let waiting = self.servers.iter().any(|s| s.starting() && (s.proof.is_some() || !enough));
        if !waiting {
            self.gathering = None;
            return false;
        }
        now < *self.gathering.get_or_insert(now + GATHER)
    }

    /// Everyone's votes, in order of offset, and how many votes there are to be had. An address
    /// has one voice: a server we hold keys for may be named by DHCP or the pool as well.
    fn votes(&mut self, now: Time) -> (Vec<Vote>, u32) {
        for s in &mut self.servers {
            s.samples.retain(|x| now - x.at < KEPT);
        }
        let proved: Vec<IpAddr> =
            self.servers.iter().filter(|s| s.proof.is_some()).map(|s| s.addr).collect();
        let (mut votes, mut all) = (Vec::new(), 0);
        for s in &self.servers {
            if s.proof.is_none() && proved.contains(&s.addr) {
                continue;
            }
            // Of its samples, the quickest there and back, less something for age.
            let age = |x: &Sample| ((now - x.at).0 / 1_000_000 * AGE_PPM) as i64;
            let best = s.samples.iter().min_by_key(|x| x.delay.saturating_add(age(x)));
            votes.extend(best.map(|x| (x.offset, s.votes())));
            if best.is_some() || s.answering() {
                all += s.votes();
            }
        }
        votes.sort_unstable();
        (votes, all)
    }

    /// Decides on an adjustment, if enough servers agree on one.
    fn decide(&mut self, now: Time) {
        if self.adjustment.is_some() || self.wait_for_more(now) {
            return;
        }
        let (votes, all) = self.votes(now);
        let Some(group) = agreeing(&votes, self.proved) else { return };
        let has = count(group);
        let proofs = group.iter().filter(|v| v.1 == PROVED_VOTES).count();
        // One server isn't a group, unless there is nobody else to ask.
        if has * 2 <= all && proofs < 2 || group.len() == 1 && has < all {
            return;
        }
        let Some(mut offset_ns) = middle_of(group) else { return };
        let far = offset_ns.unsigned_abs() >= SLEW_LIMIT_NS as u64;
        if far && proofs == 0 && self.expecting_proof {
            return;
        }
        let unproved = self.proved && proofs == 0;
        let step = far && has >= STEP_VOTES && !unproved;
        if !step {
            // At most one slew a round; and if a step is what it needs, not before those who could
            // make one have had time to join.
            if self.last_adjusted.is_some_and(|t| now - t < SLEW_GAP)
                || self.slewed_in == Some(round_of(now))
                || far && now - self.joined < SETTLED
            {
                return;
            }
            offset_ns = offset_ns.clamp(1 - SLEW_LIMIT_NS, SLEW_LIMIT_NS - 1);
            if unproved {
                // Not while there is a proved server to ask, and then only so far.
                if self.servers.iter().any(|s| s.proof.is_some() && s.answering()) {
                    return;
                }
                let left = UNPROVED_NS - self.unproved_ns;
                offset_ns = offset_ns.clamp(-left, left);
                if left == 0 {
                    return;
                }
                self.unproved_ns += offset_ns.abs();
            }
            self.slewed_in = Some(round_of(now));
            self.slewing_until = now + Duration(offset_ns.unsigned_abs() * SLEW_TIME);
        }
        if proofs > 0 {
            self.unproved_ns = 0;
        }
        self.adjustment = Some(Adjustment { offset_ns, step, proved: proofs > 0 });
        self.last_adjusted = Some(now);
        // The samples were against the old clock.
        for s in &mut self.servers {
            s.samples.clear();
        }
    }
}

/// The number of the round `now` is in.
fn round_of(now: Time) -> u64 {
    now.0 / POLL.0
}

/// The next round of questions: every server's is at the same time, whenever it joined. (One that
/// is almost now is left out.)
fn next_round(now: Time) -> Time {
    let next = Time((round_of(now) + 1) * POLL.0);
    if next - now < Duration(POLL.0 / 2) { next + POLL } else { next }
}

fn count(group: &[Vote]) -> u32 {
    group.iter().map(|v| v.1).sum()
}

/// The servers agreeing to within [`AGREE_NS`] that have the most votes between them, of
/// `votes` (in order). If proof has ever been seen, groups with some are looked at first, and
/// the others only if no server that can prove anything has voted. `None` if two separate groups
/// are equally large.
fn agreeing(votes: &[Vote], need_proof: bool) -> Option<&[Vote]> {
    let proved = |g: &[Vote]| g.iter().any(|v| v.1 == PROVED_VOTES);
    let need_proof = need_proof && proved(votes);
    // (Where the best group starts and ends, and whether another is as large.)
    let (mut best, mut tie) = (0..0, false);
    for start in 0..votes.len() {
        let near = |v: &&Vote| v.0.saturating_sub(votes[start].0) <= AGREE_NS;
        let group = start..start + votes[start..].iter().take_while(near).count();
        if need_proof && !proved(&votes[group.clone()]) {
            continue;
        }
        let (this, most) = (count(&votes[group.clone()]), count(&votes[best.clone()]));
        if this > most {
            (best, tie) = (group, false);
        } else if this == most && group.start >= best.end {
            tie = true;
        }
    }
    (!best.is_empty() && !tie).then(|| &votes[best])
}

/// The middle offset of `group` (in order): of the proved ones, if there are any. Of two in the
/// middle, the one that moves the clock less.
fn middle_of(group: &[Vote]) -> Option<i64> {
    let most = group.iter().map(|v| v.1).max()?;
    let trusted: Vec<i64> = group.iter().filter(|v| v.1 == most).map(|v| v.0).collect();
    let (low, high) = (trusted[(trusted.len() - 1) / 2], trusted[trusted.len() / 2]);
    Some(if low.unsigned_abs() < high.unsigned_abs() { low } else { high })
}

fn clamp(x: i128) -> i64 {
    x.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

#[cfg(test)]
#[path = "ntp_tests.rs"]
mod tests;
