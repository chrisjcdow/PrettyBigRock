// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! One TCP connection: its state machine (RFC 9293, section 3.10.7, "segment arrives"), what it
//! sends and when, and its timers. It neither reads a clock nor sends: each call is given the
//! time and fills an [`Out`] with segments to send and news for the app, which the stack
//! (`tcp/mod.rs`) turns into packets and events.
//!
//! The defences a connection keeps (beyond the RFC's basic checks):
//! - RFC 7323's PAWS: a segment whose timestamp is older than the last is a stale duplicate from
//!   the wrapped sequence space, and is dropped.
//! - RFC 5961: a reset or SYN that isn't exactly where we expect, and an acknowledgement of
//!   data we never sent, get a *challenge ACK* rather than being believed, so someone who can
//!   only guess roughly where the connection is can't break it.
//! - What arrived out of order waits in the app's receive ring itself (in its free room), in at
//!   most [`MAX_RANGES`] pieces, so a hostile sender can't make the stack hold memory.

use super::buffers::{Buffers, NoBuffers};
use super::cc::Congestion;
use super::rtt::Rtt;
use super::seq::Seq;
use crate::stack::Error;
use crate::time::{Duration, Time};
use crate::wire::tcp::{self, MAX_SACK, flag};
use crate::{IpAddr, stack::CardId};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// The most pieces of out-of-order data held, and of the other end's SACK blocks remembered.
pub const MAX_RANGES: usize = 32;
/// How long an acknowledgement may wait for a second segment to share it (RFC 9293 allows up to
/// half a second; RFC 5681 asks for one every second full segment anyway).
const DELAYED_ACK: Duration = Duration::ms(100);
/// How long a short segment held back by the silly window rules may wait when nothing else
/// will prompt it (RFC 1122, section 4.2.3.4's override timeout, 0.1 to 1 second).
const OVERRIDE: Duration = Duration::ms(200);
/// How long TIME-WAIT lasts. RFC 9293 says twice a "maximum segment lifetime" of two minutes;
/// with timestamps guarding against old duplicates (RFC 6191), a minute is ample.
pub const TIME_WAIT: Duration = Duration::secs(60);
/// SYNs (and SYN-ACKs) sent before giving up: about a minute in all.
const SYN_TRIES: u32 = 6;
/// Retransmissions of data before giving up: about five minutes with the timer's doubling.
const DATA_TRIES: u32 = 10;
/// How long a connection the app has let go of may sit in FIN-WAIT-2 waiting for the other
/// end's FIN.
const ORPHAN_FIN_WAIT: Duration = Duration::secs(60);
/// The other end's MSS when it doesn't say (RFC 9293, section 3.7.1; RFC 8200 for IPv6).
const DEFAULT_MSS_V4: u32 = 536;
const DEFAULT_MSS_V6: u32 = 1220;
/// How old a timestamp may be before PAWS stops trusting it (RFC 7323, section 5.5).
const PAWS_IDLE: Duration = Duration::secs(24 * 24 * 3600);
/// The most pieces of our data the other end can say it holds (SACK) that are remembered. An honest
/// path loses far fewer stretches at once; a hostile end could name every other byte.
const MAX_SACKED: usize = 128;
/// How long a connection the app has let go of may go without the other end taking anything, and
/// how long it may last in all: nobody is left to give up on it.
const ORPHAN_STALL: Duration = Duration::secs(2 * 60);
const ORPHAN_MOST: Duration = Duration::secs(60 * 60);
/// How many segments must have come beyond a gap before it counts as a loss, at first (RFC 5681), and
/// at most, on a path that is seen to deliver out of order (as RFC 4653 suggests).
const DUP_THRESH: u32 = 3;
const DUP_THRESH_MOST: u32 = 128;
/// The least wait before probing for a lost end (RFC 8985, section 7.2), and what is added when one
/// segment is on its way, whose acknowledgement the other end may be putting off.
const TAIL_PROBE_LEAST: Duration = Duration::ms(10);
const TAIL_PROBE_ONE: Duration = Duration::ms(200);
/// How often, at most, a segment that isn't acceptable and carries nothing is answered: two ends
/// that disagree about where they are would otherwise answer each other for ever.
const UNWANTED_ACK: Duration = Duration::ms(500);

/// A connection's state (RFC 9293, section 3.3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Our SYN is sent.
    SynSent,
    /// Their SYN came, ours is sent.
    SynReceived,
    /// Open both ways.
    Established,
    /// We have finished sending; our FIN is sent.
    FinWait1,
    /// Our FIN is acknowledged; waiting for theirs.
    FinWait2,
    /// They have finished sending; we may still send.
    CloseWait,
    /// Both FINs sent at once; waiting for ours to be acknowledged.
    Closing,
    /// They finished, then we did; waiting for our FIN's acknowledgement.
    LastAck,
    /// Both finished; lingering in case our last ACK was lost.
    TimeWait,
    /// Gone.
    Closed,
}

/// A segment to send. Its data, if any, is `len` bytes from `data_at` (an offset from the
/// oldest unacknowledged byte) in the send buffer.
#[derive(Clone, Debug)]
pub struct Emit {
    pub seq: Seq,
    pub ack: Seq,
    pub flags: u8,
    pub window: u16,
    pub options: tcp::Options,
    pub data_at: usize,
    pub len: usize,
}

/// News for the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum News {
    /// The connection is open.
    Connected,
    /// There is data to read, or the other end has finished.
    Readable,
    /// Room was freed in the send buffer.
    Writable,
    /// The connection is gone, and why (`None`: closed normally).
    Closed(Option<Error>),
}

/// What a call to a connection produced.
#[derive(Default)]
pub struct Out {
    pub emits: Vec<Emit>,
    pub news: Vec<News>,
    /// A reset to send in answer to this segment, when it isn't acceptable at all:
    /// (seq, ack, with ACK flag).
    pub reset: Option<(Seq, Seq, bool)>,
}

/// What every new connection starts from: its two ends, the card for a link-local peer, our
/// first sequence number, the largest segment the path carries, and its timestamp offset.
#[derive(Clone, Copy, Debug)]
pub struct Start {
    pub local: (IpAddr, u16),
    pub remote: (IpAddr, u16),
    pub only: Option<CardId>,
    pub iss: Seq,
    pub path_mss: u32,
    pub ts_offset: u32,
}

/// What a SYN cookie kept of the other end's SYN (RFC 4987).
#[derive(Clone, Copy, Debug)]
pub struct Cookie {
    /// Their first sequence number.
    pub irs: Seq,
    /// Their segment size, from the cookie's three bits.
    pub mss: u32,
    /// Their window scale, if their SYN had one (kept in our timestamp).
    pub wscale: Option<u8>,
    /// Whether they allow SACK (kept in our timestamp).
    pub sack: bool,
}

/// One connection.
pub struct Conn {
    pub state: State,
    pub local: (IpAddr, u16),
    pub remote: (IpAddr, u16),
    /// The card, for link-local addresses.
    pub only: Option<CardId>,
    pub buffers: Box<dyn Buffers>,
    /// Opened by a listener (for SYN-RECEIVED's reset handling, and the accept queue).
    pub passive: bool,
    /// The app has let go: further data is answered with a reset.
    pub orphan: bool,
    /// Whose it is.
    pub owner: u64,
    /// Where the stack has it filed.
    pub filed: super::Filed,
    /// Counted among the stack's half-open connections (passive, handshake not finished).
    pub half_open: bool,

    // Sending.
    iss: Seq,
    snd_una: Seq,
    snd_nxt: Seq,
    /// The furthest sent (snd_nxt can move back to resend).
    snd_max: Seq,
    snd_wnd: u32,
    snd_wl1: Seq,
    snd_wl2: Seq,
    max_snd_wnd: u32,
    /// The app asked to finish sending.
    fin_queued: bool,
    /// Our FIN has been acknowledged.
    fin_acked: bool,
    /// Our SYN has been acknowledged. (It can't be told from `snd_una` alone: after exactly
    /// 4 GiB that has come round to our first sequence number again.)
    syn_acked: bool,
    /// Where our data ends, once the app has finished. Fixed then: the ring is still in the
    /// app's memory, and what it writes there afterwards isn't part of the connection.
    end: Option<Seq>,
    /// The service hasn't heard yet that the connection it opened is open; nothing of the app's
    /// is sent until it has (the app may have lost the right to the network meanwhile).
    held: bool,
    // Receiving.
    irs: Seq,
    rcv_nxt: Seq,
    /// The right edge of the window last advertised.
    rcv_adv: Seq,
    /// Their FIN's position, once seen (perhaps ahead of a gap).
    fin_at: Option<Seq>,
    fin_received: bool,
    /// Out-of-order pieces held in the receive room, and the last one to arrive.
    ooo: Vec<(Seq, Seq)>,
    last_ooo: Option<(Seq, Seq)>,
    // Options.
    mss_peer: u32,
    path_mss: u32,
    snd_wscale: u8,
    rcv_wscale: u8,
    sack_ok: bool,
    ts_ok: bool,
    ts_recent: u32,
    ts_recent_at: Time,
    ts_offset: u32,
    last_ack_sent: Seq,
    // Their SACK blocks.
    sacked: Vec<(Seq, Seq)>,
    // Timers and recovery.
    rtt: Rtt,
    rtt_sample: Option<(Seq, Time)>,
    rto_at: Option<Time>,
    persist_at: Option<Time>,
    persist_backoff: Duration,
    /// Window probes sent since we last heard anything.
    probes: u32,
    /// For a connection let go of: when to give up on it, now and at the latest.
    give_up_at: Option<Time>,
    give_up_last: Time,
    /// When data was last sent, or acknowledged: since then the connection has been idle.
    active_at: Time,
    /// The congestion window, not the app or the other end, held back the last sending.
    cwnd_limited: bool,
    /// When an unacceptable segment without data was last answered.
    unwanted_at: Option<Time>,
    delack_at: Option<Time>,
    linger_at: Option<Time>,
    /// The override timeout, and whether it has fired (so the next segment may be short).
    override_at: Option<Time>,
    override_now: bool,
    tries: u32,
    dupacks: u32,
    recovery: Option<Seq>,
    rexmit_next: Seq,
    /// Everything they don't hold below here is lost, whatever they hold beyond it.
    lost_to: Seq,
    /// Segments beyond a gap that make it a loss.
    dup_thresh: u32,
    /// Our clock when the recovery's first segment was sent again, and the congestion window from
    /// before: if what was "lost" turns out to have been only late, that is put back (RFC 4015).
    recovery_ts: u32,
    before: Option<Congestion>,
    /// Pacing the recovery (RFC 6937): what was on its way when it began, and what has been
    /// delivered and sent since.
    prr_flight: u32,
    prr_delivered: u32,
    prr_out: u32,
    /// The first gap, sent again, and how far we had sent then: if they come to hold data from
    /// beyond that and not the gap, the second copy was lost too.
    rexmit_mark: Option<(Seq, Seq)>,
    /// After a timeout, how far we had sent: until that is acknowledged everything goes again in
    /// order, and duplicate acknowledgements say nothing new (RFC 6582, section 4).
    rto_recover: Option<Seq>,
    /// When to probe for a lost end of what was sent, and the probe on its way: the end it covers,
    /// and, if it was a second copy, our clock when it was sent.
    tail_at: Option<Time>,
    tail_probe: Option<(Seq, Option<u32>)>,
    /// When the recovery's segments were last sent again from the first gap.
    resent_at: Time,
    /// The first gap when a recovery that had gone silent was last started over.
    rescued: Option<Seq>,
    fin_sent: bool,
    ack_now: bool,
    unacked_segments: u32,
    cc: Congestion,
    told_readable: bool,
    told_writable: bool,
}

impl Conn {
    fn blank(start: Start, buffers: Box<dyn Buffers>, now: Time) -> Conn {
        let Start { local, remote, only, iss, path_mss, ts_offset } = start;
        let default_mss = if remote.0.is_ipv6() { DEFAULT_MSS_V6 } else { DEFAULT_MSS_V4 };
        Conn {
            state: State::Closed,
            local,
            remote,
            only,
            buffers,
            passive: false,
            orphan: false,
            half_open: false,
            owner: 0,
            filed: super::Filed::default(),
            iss,
            snd_una: iss,
            snd_nxt: iss,
            snd_max: iss,
            snd_wnd: 0,
            snd_wl1: Seq(0),
            snd_wl2: Seq(0),
            max_snd_wnd: 0,
            fin_queued: false,
            fin_acked: false,
            syn_acked: false,
            end: None,
            held: false,
            irs: Seq(0),
            rcv_nxt: Seq(0),
            rcv_adv: Seq(0),
            fin_at: None,
            fin_received: false,
            ooo: Vec::new(),
            last_ooo: None,
            mss_peer: default_mss,
            path_mss,
            snd_wscale: 0,
            rcv_wscale: 0,
            sack_ok: false,
            ts_ok: false,
            ts_recent: 0,
            ts_recent_at: now,
            ts_offset,
            last_ack_sent: Seq(0),
            sacked: Vec::new(),
            rtt: Rtt::default(),
            rtt_sample: None,
            rto_at: None,
            persist_at: None,
            persist_backoff: Duration::ZERO,
            probes: 0,
            give_up_at: None,
            give_up_last: now,
            active_at: now,
            cwnd_limited: false,
            unwanted_at: None,
            delack_at: None,
            linger_at: None,
            override_at: None,
            override_now: false,
            tries: 0,
            dupacks: 0,
            recovery: None,
            rexmit_next: iss,
            lost_to: iss,
            dup_thresh: DUP_THRESH,
            recovery_ts: 0,
            before: None,
            prr_flight: 0,
            prr_delivered: 0,
            prr_out: 0,
            rexmit_mark: None,
            rto_recover: None,
            tail_at: None,
            tail_probe: None,
            resent_at: now,
            rescued: None,
            fin_sent: false,
            ack_now: false,
            unacked_segments: 0,
            cc: Congestion::new(path_mss.min(default_mss)),
            told_readable: false,
            told_writable: false,
        }
    }

    /// The window scale we offer: the least that lets the whole receive buffer be advertised.
    fn our_wscale(buffers: &dyn Buffers) -> u8 {
        let cap = buffers.recv_capacity();
        (0..14u8).find(|s| cap >> s <= 0xffff).unwrap_or(14)
    }

    /// A connection we open: SYN-SENT, with its SYN in `out`.
    pub fn connect(start: Start, buffers: Box<dyn Buffers>, now: Time, out: &mut Out) -> Conn {
        let mut c = Conn::blank(start, buffers, now);
        c.rcv_wscale = Conn::our_wscale(c.buffers.as_ref());
        c.state = State::SynSent;
        c.held = true;
        c.send_syn(now, out);
        c
    }

    /// A connection from a SYN that came to a listener: SYN-RECEIVED, with its SYN-ACK in `out`.
    pub fn accept(
        start: Start,
        buffers: Box<dyn Buffers>,
        syn: &tcp::Segment<'_>,
        now: Time,
        out: &mut Out,
    ) -> Conn {
        let mut c = Conn::blank(start, buffers, now);
        c.passive = true;
        c.take_syn(syn, now);
        c.state = State::SynReceived;
        c.send_syn(now, out);
        c
    }

    /// A connection completed by a valid SYN cookie (RFC 4987): ESTABLISHED at once, with the
    /// options the cookie kept.
    pub fn from_cookie(
        start: Start,
        cookie: Cookie,
        buffers: Box<dyn Buffers>,
        ack: &tcp::Segment<'_>,
        now: Time,
    ) -> Conn {
        let Cookie { irs, mss, wscale, sack } = cookie;
        let iss = start.iss;
        let mut c = Conn::blank(start, buffers, now);
        c.passive = true;
        c.irs = irs;
        c.rcv_nxt = irs.add(1);
        // The SYN-ACK the cookie came in offered the room of a new connection's buffers.
        c.rcv_adv = c.rcv_nxt.add(c.buffers.recv_room().min(0xffff) as u32);
        c.mss_peer = mss;
        if let Some(ws) = wscale {
            c.snd_wscale = ws;
            c.rcv_wscale = Conn::our_wscale(c.buffers.as_ref());
        }
        c.sack_ok = sack;
        if let Some((val, _)) = ack.options.timestamps {
            c.ts_ok = true;
            c.ts_recent = val;
        }
        c.syn_acked = true;
        c.snd_una = iss.add(1);
        c.snd_nxt = c.snd_una;
        c.snd_max = c.snd_una;
        c.rexmit_next = c.snd_una;
        c.snd_wnd = u32::from(ack.window) << c.snd_wscale;
        c.max_snd_wnd = c.snd_wnd;
        c.snd_wl1 = Seq(ack.seq);
        c.snd_wl2 = Seq(ack.ack);
        c.cc = Congestion::new(c.mss());
        c.state = State::Established;
        c
    }

    /// Takes in the other end's SYN: its sequence number and options.
    fn take_syn(&mut self, syn: &tcp::Segment<'_>, now: Time) {
        self.irs = Seq(syn.seq);
        self.rcv_nxt = self.irs.add(1);
        self.rcv_adv = self.rcv_nxt;
        if let Some(m) = syn.options.mss {
            // Below 536 (or IPv6's 1220) only an attacker asks; above our path, the path wins.
            let floor = if self.remote.0.is_ipv6() { DEFAULT_MSS_V6 } else { DEFAULT_MSS_V4 };
            self.mss_peer = u32::from(m).max(floor.min(u32::from(m))).max(88);
        }
        if let Some(ws) = syn.options.window_scale {
            self.snd_wscale = ws;
            self.rcv_wscale = Conn::our_wscale(self.buffers.as_ref());
        } else {
            self.snd_wscale = 0;
            self.rcv_wscale = 0;
        }
        self.sack_ok = syn.options.sack_permitted;
        if let Some((val, _)) = syn.options.timestamps {
            self.ts_ok = true;
            self.ts_recent = val;
            self.ts_recent_at = now;
        }
        self.cc = Congestion::new(self.mss());
    }

    /// The segment size we send: the smaller of theirs and our path's, less the timestamp
    /// option when used.
    pub fn mss(&self) -> u32 {
        let base = self.mss_peer.min(self.path_mss);
        base.saturating_sub(if self.ts_ok { 12 } else { 0 }).max(64)
    }

    /// The path's MTU changed (an ICMP error): `mss` is what fits now.
    pub fn set_path_mss(&mut self, mss: u32) {
        if mss < self.path_mss {
            self.path_mss = mss;
            self.cc.set_mss(self.mss());
        }
    }

    /// How much data the next segment has room for: less every option it will carry, SACK blocks
    /// too, or the packet would outgrow the path (RFC 6691).
    fn segment_room(&self, now: Time) -> u32 {
        let base = self.mss_peer.min(self.path_mss);
        base.saturating_sub(self.options(now).len() as u32).max(64)
    }

    fn ts_now(&self, now: Time) -> u32 {
        ((now.0 / 1_000_000) as u32).wrapping_add(self.ts_offset)
    }

    /// Our SYN or SYN-ACK.
    fn send_syn(&mut self, now: Time, out: &mut Out) {
        let synack = self.state == State::SynReceived;
        let mut o =
            tcp::Options { mss: Some(self.path_mss.min(0xffff) as u16), ..Default::default() };
        // Options are offered in a SYN, and answered in a SYN-ACK only if offered to us.
        if !synack || self.rcv_wscale != 0 || self.snd_wscale != 0 {
            o.window_scale = Some(self.rcv_wscale);
        }
        if !synack || self.sack_ok {
            o.sack_permitted = true;
        }
        if !synack || self.ts_ok {
            o.timestamps = Some((self.ts_now(now), if synack { self.ts_recent } else { 0 }));
        }
        let flags = if synack { flag::SYN | flag::ACK } else { flag::SYN };
        // A SYN's window is never scaled.
        let window = self.buffers.recv_room().min(0xffff) as u16;
        self.rcv_adv = self.rcv_nxt.add(u32::from(window));
        out.emits.push(Emit {
            seq: self.iss,
            ack: self.rcv_nxt,
            flags,
            window,
            options: o,
            data_at: 0,
            len: 0,
        });
        self.snd_nxt = self.iss.add(1);
        self.snd_max = self.snd_max.max(self.snd_nxt);
        if self.rto_at.is_none() {
            self.rto_at = Some(now + self.rtt.rto());
        }
        if self.rtt_sample.is_none() && self.tries == 0 {
            self.rtt_sample = Some((self.snd_nxt, now));
        }
    }

    // ---- receiving

    /// Handles a segment for this connection (RFC 9293, section 3.10.7.3 and 3.10.7.4).
    pub fn input(&mut self, seg: &tcp::Segment<'_>, now: Time, out: &mut Out) {
        if self.state == State::SynSent {
            self.input_syn_sent(seg, now, out);
            return;
        }
        if self.state == State::Closed {
            return;
        }
        let seq = Seq(seg.seq);
        // A SYN repeated in SYN-RECEIVED (our SYN-ACK was lost): send it again.
        if self.state == State::SynReceived
            && seg.has(flag::SYN)
            && !seg.has(flag::ACK)
            && seq == self.irs
        {
            self.send_syn(now, out);
            return;
        }
        // PAWS (RFC 7323, section 5.3): with timestamps agreed, every segment but a reset must
        // carry one, not older than the last.
        if self.ts_ok && !seg.has(flag::RST) {
            match seg.options.timestamps {
                None => return,
                Some((val, _)) => {
                    let old = (val.wrapping_sub(self.ts_recent) as i32) < 0;
                    if old && now - self.ts_recent_at < PAWS_IDLE {
                        self.answer_unwanted(seg, now, out);
                        return;
                    }
                }
            }
        }
        // 1. Is any of it in the window?
        let window =
            if self.rcv_adv.gt(self.rcv_nxt) { self.rcv_adv.since(self.rcv_nxt) } else { 0 };
        let len = seg.seq_len();
        let acceptable = match (len, window) {
            (0, 0) => seq == self.rcv_nxt,
            // (Or just past it: an acknowledgement of theirs that says where their next byte goes
            // may do so when the window is full.)
            (0, _) => {
                let edge = self.rcv_nxt.add(window);
                seq.within(self.rcv_nxt, edge) || seq == edge
            }
            (_, 0) => false,
            (_, _) => {
                seq.within(self.rcv_nxt, self.rcv_nxt.add(window))
                    || seq.add(len - 1).within(self.rcv_nxt, self.rcv_nxt.add(window))
            }
        };
        // A zero window still takes a segment at exactly rcv_nxt for its ACK, RST and FIN.
        let at_edge = window == 0 && seq == self.rcv_nxt;
        if !acceptable && !at_edge {
            if !seg.has(flag::RST) {
                // Their FIN again in TIME-WAIT (our last ACK was lost): wait the full time
                // again (RFC 9293, section 3.10.7.4).
                if self.state == State::TimeWait && seg.has(flag::FIN) {
                    self.linger_at = Some(now + TIME_WAIT);
                }
                self.answer_unwanted(seg, now, out);
            }
            return;
        }
        // 2. A reset (RFC 5961, section 3.2): believed only exactly at rcv_nxt.
        if seg.has(flag::RST) {
            if seq == self.rcv_nxt {
                let error = match self.state {
                    State::SynReceived if self.passive => None,
                    State::SynReceived => Some(Error::Refused),
                    State::LastAck | State::TimeWait | State::Closing => None,
                    _ => Some(Error::Reset),
                };
                self.close(error, out);
            } else {
                self.challenge(now, out);
            }
            return;
        }
        // 4. A SYN in a synchronised state (RFC 5961, section 4): challenged, never believed.
        if seg.has(flag::SYN) {
            self.challenge(now, out);
            return;
        }
        // 5. Without ACK, nothing more is done.
        if !seg.has(flag::ACK) {
            return;
        }
        let ack = Seq(seg.ack);
        if self.state == State::SynReceived {
            if ack.gt(self.snd_una) && ack.le(self.snd_max) {
                self.state = State::Established;
                self.snd_wnd = u32::from(seg.window) << self.snd_wscale;
                self.max_snd_wnd = self.snd_wnd;
                self.snd_wl1 = seq;
                self.snd_wl2 = ack;
                out.news.push(News::Connected);
            } else {
                out.reset = Some((ack, Seq(0), false));
                return;
            }
        }
        // RFC 5961, section 5.2: an ACK is believed only within what we have sent, give or
        // take the largest window they ever offered.
        let oldest = self.snd_una.sub(self.max_snd_wnd);
        if ack.gt(self.snd_max) || ack.lt(oldest) {
            self.answer_unwanted(seg, now, out);
            return;
        }
        // They are there.
        self.probes = 0;
        if self.orphan && self.give_up_at.is_some() {
            self.give_up_at = Some((now + ORPHAN_STALL).min(self.give_up_last));
        }
        // Timestamps: remember theirs when this segment starts at or before what we last
        // acknowledged (RFC 7323, section 4.3).
        if let (true, Some((val, ecr))) = (self.ts_ok, seg.options.timestamps) {
            if seq.le(self.last_ack_sent) {
                self.ts_recent = val;
                self.ts_recent_at = now;
            }
            if ack.gt(self.snd_una) && ecr != 0 {
                let rtt = self.ts_now(now).wrapping_sub(ecr);
                if rtt < 60_000 {
                    self.rtt.sample(Duration::ms(u64::from(rtt)));
                }
            }
        }
        let held = self.held();
        let new_sack = self.take_sack(&seg.options);
        self.process_ack(seg, ack, new_sack, held, now, out);
        if self.state == State::Closed {
            return;
        }
        // 7. Data, and 8. FIN.
        let data_states =
            matches!(self.state, State::Established | State::FinWait1 | State::FinWait2);
        // (Nothing is taken in, either, until whoever opened the connection has heard that it is
        // open: it may be one of several tried at once with the same buffers.)
        if data_states && !self.held && (!seg.payload.is_empty() || seg.has(flag::FIN)) {
            if self.orphan && !seg.payload.is_empty() {
                // The app is gone and can never read it (RFC 9293, section 3.10.4).
                out.reset = Some((self.snd_nxt, self.rcv_nxt.add(seg.payload.len() as u32), true));
                self.close(None, out);
                return;
            }
            self.take_data(seq, seg.payload, seg.has(flag::FIN), now, out);
        }
        self.output(now, out);
    }

    /// Answers a segment that isn't acceptable with where we are, at most every so often if it
    /// carries nothing: it may itself be such an answer.
    fn answer_unwanted(&mut self, seg: &tcp::Segment<'_>, now: Time, out: &mut Out) {
        if seg.seq_len() == 0 {
            if self.unwanted_at.is_some_and(|t| now - t < UNWANTED_ACK) {
                return;
            }
            self.unwanted_at = Some(now);
        }
        self.ack_now = true;
        self.output(now, out);
    }

    /// Answers what may be a forged reset or SYN with a challenge ACK (RFC 5961). The limit on
    /// these is each connection's own: with one for the whole machine, a stranger can see on a
    /// connection of their own whether they have found somebody else's (CVE-2016-5696).
    fn challenge(&mut self, now: Time, out: &mut Out) {
        if self.unwanted_at.is_none_or(|t| now - t >= UNWANTED_ACK) {
            self.unwanted_at = Some(now);
            self.ack_now = true;
            self.output(now, out);
        }
    }

    fn input_syn_sent(&mut self, seg: &tcp::Segment<'_>, now: Time, out: &mut Out) {
        let ack = Seq(seg.ack);
        let ack_ok = seg.has(flag::ACK) && ack.gt(self.iss) && ack.le(self.snd_max);
        if seg.has(flag::ACK) && !ack_ok {
            if !seg.has(flag::RST) {
                out.reset = Some((ack, Seq(0), false));
            }
            return;
        }
        if seg.has(flag::RST) {
            // Only a reset that acknowledges our SYN means "refused" (RFC 5961, section 3.2).
            if ack_ok {
                self.close(Some(Error::Refused), out);
            }
            return;
        }
        if !seg.has(flag::SYN) {
            return;
        }
        // Their SYN, and its options (we offered them all).
        self.take_syn(seg, now);
        if ack_ok {
            self.syn_acked = true;
            self.snd_una = ack;
            self.rexmit_next = ack;
            // (A window in a SYN is never scaled, RFC 7323, section 2.2.)
            self.snd_wnd = u32::from(seg.window);
            self.max_snd_wnd = self.snd_wnd;
            self.snd_wl1 = Seq(seg.seq);
            self.snd_wl2 = ack;
            self.rto_at = None;
            self.tries = 0;
            if let Some((_, at)) = self.rtt_sample.take()
                && !self.ts_ok
            {
                self.rtt.sample(now - at);
            }
            if let (true, Some((_, ecr))) = (self.ts_ok, seg.options.timestamps)
                && ecr != 0
            {
                let rtt = self.ts_now(now).wrapping_sub(ecr);
                if rtt < 60_000 {
                    self.rtt.sample(Duration::ms(u64::from(rtt)));
                }
            }
            self.state = State::Established;
            out.news.push(News::Connected);
            self.ack_now = true;
            self.output(now, out);
        } else {
            // Both opened at once (RFC 9293, section 3.5): answer with a SYN-ACK.
            self.state = State::SynReceived;
            self.send_syn(now, out);
        }
    }

    /// Takes in their SACK blocks: only those within what we have sent and not yet had
    /// acknowledged (RFC 2018 lets them be wrong; we only use them as hints). Answers whether
    /// they say anything new.
    fn take_sack(&mut self, o: &tcp::Options) -> bool {
        if !self.sack_ok {
            return false;
        }
        let mut new = false;
        for &(s, e) in o.sack_blocks() {
            let (s, e) = (Seq(s), Seq(e));
            if !(self.snd_una.lt(s) && s.lt(e) && e.le(self.snd_max)) {
                continue;
            }
            if self.sacked.iter().any(|(a, b)| a.le(s) && e.le(*b)) {
                continue;
            }
            new = true;
            add_range(&mut self.sacked, s, e);
            if self.sacked.len() > MAX_SACKED {
                // Forgetting one only means sending it again for nothing.
                self.sacked.remove(0);
            }
        }
        new
    }

    /// How much they say they hold beyond the first gap.
    fn held(&self) -> u32 {
        self.sacked.iter().map(|(s, e)| e.since(*s)).sum()
    }

    /// Below here, whatever they don't hold is lost: they hold enough beyond it (RFC 6675's
    /// IsLost), or it was sent before something that has arrived since.
    fn lost_edge(&self) -> Seq {
        let mut above = 0;
        let mut edge = self.snd_una;
        for (s, e) in self.sacked.iter().rev() {
            above += e.since(*s);
            // (A little less than whole segments will do: the last may be short.)
            if above > (self.dup_thresh - 1) * self.mss() {
                edge = *s;
                break;
            }
        }
        edge.max(self.lost_to)
    }

    /// How much is on its way, as far as can be told: RFC 6675's "pipe". What they hold has
    /// arrived, and what is lost isn't on its way unless it was sent again.
    fn pipe(&self) -> u32 {
        let edge = if self.recovery.is_some() { self.lost_edge() } else { self.snd_una };
        let mut gone = 0;
        let mut at = self.snd_una;
        // Each gap in what they hold, the last being from there to the end of what was sent.
        let end = (self.snd_nxt, self.snd_nxt);
        for (s, e) in self.sacked.iter().copied().chain([end]) {
            let (s, e) = (s.min(self.snd_nxt), e.min(self.snd_nxt));
            let (from, to) = (at.max(self.rexmit_next), s.min(edge));
            if from.lt(to) {
                gone += to.since(from);
            }
            gone += e.since(s);
            at = e;
        }
        self.snd_nxt.since(self.snd_una).saturating_sub(gone)
    }

    /// A loss is known: recovery begins (RFC 6675, section 5; RFC 6582 without SACK).
    fn enter_recovery(&mut self, now: Time, out: &mut Out) {
        let flight = self.snd_nxt.since(self.snd_una);
        self.recovery = Some(self.snd_max);
        self.before = Some(self.cc.clone());
        self.recovery_ts = self.ts_now(now);
        self.cc.on_loss(u64::from(flight));
        (self.prr_flight, self.prr_delivered, self.prr_out) = (flight.max(1), 0, 0);
        self.rexmit_next = self.snd_una;
        self.resent_at = now;
        self.tail_at = None;
        // The first goes at once, whatever is on its way.
        self.retransmit_hole(true, now, out);
    }

    /// How much may be on its way during a recovery, `delivered` having just arrived. Sending is
    /// paced by what arrives (RFC 6937's proportional rate reduction): when much is lost at once
    /// there is suddenly room for a whole window, and filling it in one burst would only overflow
    /// the same queue again.
    fn pace_recovery(&mut self, delivered: u32) {
        self.prr_delivered = self.prr_delivered.saturating_add(delivered);
        let (pipe, most) = (u64::from(self.pipe()), self.cc.ssthresh);
        let (arrived, sent) = (u64::from(self.prr_delivered), u64::from(self.prr_out));
        let more = if pipe > most {
            (arrived * most).div_ceil(u64::from(self.prr_flight)).saturating_sub(sent)
        } else {
            let grow = arrived.saturating_sub(sent).max(u64::from(delivered));
            (most - pipe).min(grow + u64::from(self.mss()))
        };
        self.cc.cwnd = pipe + more;
    }

    fn process_ack(
        &mut self,
        seg: &tcp::Segment<'_>,
        ack: Seq,
        new_sack: bool,
        held: u32,
        now: Time,
        out: &mut Out,
    ) {
        let seq = Seq(seg.seq);
        // Our clock as they last heard it, which tells the first copy of a segment from the second.
        let echo = seg.options.timestamps.filter(|t| self.ts_ok && t.1 != 0).map(|t| t.1);
        let after = |t: u32| echo.is_none_or(|e| e.wrapping_sub(t) as i32 >= 0);
        let mut delivered = ack.0.wrapping_sub(self.snd_una.0) as i32;
        let wnd = u32::from(seg.window) << self.snd_wscale;
        let flight = self.snd_nxt.since(self.snd_una);
        if ack.gt(self.snd_una) {
            let acked = ack.since(self.snd_una);
            // How much of it is data (not our SYN or FIN).
            let syn = u32::from(!self.syn_acked);
            let data_end = self.data_end();
            let fin_acked = self.fin_queued && !self.fin_acked && ack.gt(data_end);
            if fin_acked {
                self.fin_acked = true;
            }
            let data_acked = acked - syn - u32::from(fin_acked);
            self.buffers.send_release(data_acked as usize);
            if data_acked > 0 && !self.told_writable {
                self.told_writable = true;
                out.news.push(News::Writable);
            }
            self.syn_acked = true;
            self.snd_una = ack;
            self.active_at = now;
            if self.orphan {
                self.give_up_at = Some((now + ORPHAN_STALL).min(self.give_up_last));
            }
            if self.snd_nxt.lt(ack) {
                self.snd_nxt = ack;
            }
            if self.rexmit_next.lt(ack) {
                self.rexmit_next = ack;
            }
            self.sacked.retain(|(_, e)| e.gt(ack));
            for r in self.sacked.iter_mut() {
                r.0 = r.0.max(ack);
            }
            // Karn's rule: time only segments never resent.
            if let Some((until, at)) = self.rtt_sample
                && ack.ge(until)
            {
                if !self.ts_ok {
                    self.rtt.sample(now - at);
                }
                self.rtt_sample = None;
            }
            self.tries = 0;
            // (Asked for again if there is still something to send, and nowhere to send it.)
            self.persist_at = None;
            self.lost_to = self.lost_to.max(ack);
            if self.rto_recover.is_some_and(|r| ack.ge(r)) {
                self.rto_recover = None;
            }
            // What was taken for lost came after all, the first copy of it: it was only overtaken.
            // Back to how things were, and next time wait for more before calling it a loss.
            let only_late = echo.is_some() && !after(self.recovery_ts);
            if let (Some(before), true) = (self.before.take(), only_late && self.recovery.is_some())
            {
                self.cc = before;
                self.recovery = None;
                self.dupacks = 0;
                let overtaken = held / self.mss() + 1;
                self.dup_thresh = self.dup_thresh.max(overtaken).min(DUP_THRESH_MOST);
            }
            // Recovery (RFC 6582, with SACK telling which holes to fill).
            match self.recovery {
                Some(recover) if ack.ge(recover) => {
                    self.recovery = None;
                    self.dupacks = 0;
                    self.cc.cwnd = self.cc.ssthresh.max(u64::from(self.mss()));
                }
                Some(recover) if self.sack_ok => {
                    // What was sent again has arrived, so all that was sent before it has too, or
                    // never will. (Unless it was the first copy, only late. Their echo has told
                    // that apart above; without one, the second can't be back within a round trip.)
                    let round_trip = self.rtt.srtt().unwrap_or(Duration::ZERO);
                    if echo.is_some() || now - self.resent_at >= round_trip {
                        self.lost_to = recover;
                    }
                }
                Some(_) => {
                    // A partial acknowledgement: the next segment is lost too. What was let out for
                    // each duplicate is taken back by as much as arrived (RFC 6582, 3.2, step 3).
                    let (extra, arrived) = (self.dupacks.saturating_sub(3), acked / self.mss());
                    self.dupacks = 3 + extra.saturating_sub(arrived) + u32::from(arrived > 0);
                    self.retransmit_hole(true, now, out);
                }
                None => {
                    self.dupacks = 0;
                    // The window grows only while it is what holds us back; one never filled says
                    // nothing about the path (RFC 9438, section 5.8). In slow start, half full is
                    // near enough, as it doubles each round trip.
                    let half_full = self.cc.slow_start() && 2 * u64::from(flight) > self.cc.cwnd;
                    if self.cwnd_limited || half_full {
                        let srtt = self.rtt.srtt().unwrap_or(Duration::ms(100));
                        self.cc.on_ack(u64::from(data_acked), now, srtt);
                    }
                }
            }
            self.rto_at = (self.snd_una != self.snd_max).then(|| now + self.rtt.rto());
            self.tail_at = None;
            if let Some((end, sent)) = self.tail_probe
                && ack.ge(end)
            {
                self.tail_probe = None;
                // They may say that they had it already (a D-SACK, RFC 2883: a block below what they
                // acknowledge): then only their acknowledgement was lost.
                let twice = seg.options.sack_blocks().first().is_some_and(|b| Seq(b.1).le(ack));
                if echo.is_some() && sent.is_some_and(after) && !twice {
                    // It was the second copy that arrived, and not the first: a loss like any other,
                    // though already repaired (RFC 8985, section 7.4.2). A probe that carried
                    // something new says nothing of the kind.
                    self.cc.on_loss(u64::from(flight));
                }
            }
            self.arm_tail_probe(now);
            // Our FIN acknowledged.
            if fin_acked {
                match self.state {
                    State::FinWait1 => {
                        self.state = State::FinWait2;
                        if self.orphan {
                            self.linger_at = Some(now + ORPHAN_FIN_WAIT);
                        }
                    }
                    State::Closing => self.time_wait(now),
                    State::LastAck => {
                        self.close(None, out);
                        return;
                    }
                    _ => {}
                }
            }
        } else if ack == self.snd_una
            && flight > 0
            && (new_sack
                || !self.sack_ok
                    && seg.payload.is_empty()
                    && !seg.has(flag::FIN)
                    && wnd == self.snd_wnd)
        {
            // A duplicate acknowledgement: three in a row mean a segment was lost (RFC 5681,
            // section 3.2), unless we're already recovering below this point (RFC 6582, 4.1).
            // With SACK, one is an acknowledgement that names something new they hold, whatever
            // else it says (RFC 6675, section 2): their window moves as their app reads.
            self.dupacks += 1;
            if self.sack_ok {
                if self.dupacks >= self.dup_thresh
                    && self.recovery.is_none()
                    && self.rto_recover.is_none()
                {
                    self.enter_recovery(now, out);
                }
            } else if self.recovery.is_some() {
                self.retransmit_hole(true, now, out);
            } else if self.dupacks == DUP_THRESH && self.rto_recover.is_none() {
                self.enter_recovery(now, out);
            }
        }
        if self.sack_ok {
            delivered += self.held() as i32 - held as i32;
            self.sack_recovery(delivered.max(0) as u32, now, out);
        }
        // The window they offer (RFC 9293, section 3.10.7.4, using SND.WL1 and SND.WL2 so that
        // an old segment can't reopen it).
        if self.snd_wl1.lt(seq) || (self.snd_wl1 == seq && self.snd_wl2.le(ack)) {
            self.snd_wnd = wnd;
            self.snd_wl1 = seq;
            self.snd_wl2 = ack;
            self.max_snd_wnd = self.max_snd_wnd.max(wnd);
            if wnd > 0 {
                self.persist_at = None;
            }
        }
    }

    /// What an acknowledgement means for recovery, when they say what they hold (SACK): `delivered`
    /// bytes have just arrived.
    fn sack_recovery(&mut self, delivered: u32, now: Time, out: &mut Out) {
        // The probe for a lost end arrived, and something sent long before it hasn't: that is lost.
        if let Some((end, _)) = self.tail_probe
            && self.sacked.iter().any(|(_, e)| e.ge(end))
        {
            self.tail_probe = None;
            self.lost_to = self.lost_to.max(end);
        }
        // One acknowledgement that shows enough beyond a gap is as good as three (RFC 6675, section
        // 5, step 2): many receivers send one for a whole train. So is what they already held when
        // the last recovery ended.
        let lost = self.snd_una.lt(self.lost_edge());
        if self.recovery.is_none() {
            if !lost || self.rto_recover.is_some() {
                return;
            }
            self.enter_recovery(now, out);
        }
        // The copy of the first gap was lost too, if they hold enough sent after it.
        if let Some((gap, high)) = self.rexmit_mark {
            let beyond = self.sacked.iter().filter(|(_, e)| e.gt(high));
            let beyond: u32 = beyond.map(|(s, e)| e.since(s.max(high))).sum();
            if gap == self.snd_una && beyond > (self.dup_thresh - 1) * self.mss() {
                self.start_over(now, out);
            }
        }
        self.pace_recovery(delivered);
        // Resend what is lost for as long as there is room (section 5, step C); new data follows.
        while u64::from(self.pipe() + self.mss()) <= self.cc.cwnd {
            if !self.retransmit_hole(false, now, out) {
                break;
            }
        }
        self.arm_tail_probe(now);
    }

    /// In a recovery, what was sent again was lost too: it all goes once more. That is a second sign
    /// of congestion, and the window is cut a second time (RFC 5681, section 4.3).
    fn start_over(&mut self, now: Time, out: &mut Out) {
        let flight = self.prr_flight.min(self.snd_nxt.since(self.snd_una));
        // (From what the recovery was coming down to, not from the window that paces it.)
        self.cc.cwnd = self.cc.ssthresh;
        self.cc.on_loss(u64::from(flight));
        (self.prr_flight, self.prr_delivered, self.prr_out) = (flight.max(1), 0, 0);
        self.before = None;
        self.rexmit_next = self.snd_una;
        self.resent_at = now;
        self.retransmit_hole(true, now, out);
    }

    /// Sets the time to probe for a lost end (RFC 8985, section 7.2). The last segments sent have
    /// nothing after them to show that they are missing, and the retransmission timer waits a
    /// second at least, for want of knowing better.
    fn arm_tail_probe(&mut self, now: Time) {
        let flight = self.snd_max.since(self.snd_una);
        // (During a recovery too, once for each first gap: when nothing comes any more, what was sent
        // again was lost with the rest.)
        let quiet = self.rto_recover.is_none()
            && match self.recovery {
                Some(_) => self.rescued != Some(self.snd_una),
                None => self.tail_probe.is_none(),
            };
        let (Some(srtt), Some(rto), true) = (self.rtt.srtt(), self.rto_at, self.sack_ok && quiet)
        else {
            return;
        };
        if flight == 0 || self.snd_wnd == 0 {
            return;
        }
        let one = if flight <= self.mss() { TAIL_PROBE_ONE } else { Duration::ZERO };
        let at = now + Duration(2 * srtt.0).max(TAIL_PROBE_LEAST) + one;
        self.tail_at = (at < rto).then_some(at);
    }

    /// Probes for a lost end: with a segment that hasn't gone yet, or the last one again. Whatever
    /// they answer says what is missing.
    fn probe_tail(&mut self, now: Time, out: &mut Out) {
        if self.recovery.is_some() {
            self.rescued = Some(self.snd_una);
            // Two round trips of silence: all that they don't hold is lost, what was sent since the
            // recovery began too.
            self.lost_to = self.snd_max;
            self.recovery = Some(self.snd_max);
            self.start_over(now, out);
            return;
        }
        let room = self.segment_room(now);
        let data_end = self.data_end();
        let edge = self.snd_una.add(self.snd_wnd);
        let new =
            self.snd_nxt == self.snd_max && self.snd_nxt.lt(data_end) && self.snd_nxt.lt(edge);
        let (seq, len) = if new {
            (self.snd_nxt, data_end.min(edge).since(self.snd_nxt).min(room))
        } else {
            let end = self.snd_max.min(data_end);
            if !self.snd_una.lt(end) {
                return; // only our FIN is left, which the timer sends again
            }
            let len = end.since(self.snd_una).min(room);
            (end.sub(len), len)
        };
        self.push_data(seq, len, now, out);
        if new {
            self.snd_nxt = seq.add(len);
            self.snd_max = self.snd_nxt;
        }
        self.tail_probe = Some((seq.add(len), (!new).then(|| self.ts_now(now))));
        self.rtt_sample = None;
        self.rto_at = Some(now + self.rtt.rto());
    }

    /// Queues a segment of the app's data.
    fn push_data(&mut self, seq: Seq, len: u32, now: Time, out: &mut Out) {
        let e = Emit {
            seq,
            ack: self.rcv_nxt,
            flags: flag::ACK,
            window: 0,
            options: tcp::Options::default(),
            data_at: seq.since(self.snd_una) as usize,
            len: len as usize,
        };
        self.push_emit(e, now, out);
        self.active_at = now;
        if self.recovery.is_some() {
            self.prr_out = self.prr_out.saturating_add(len);
        }
    }

    /// The connection is over; its last acknowledgement may have been lost, so it lingers to
    /// send it again. It carries nothing more, so the app's memory is let go of.
    fn time_wait(&mut self, now: Time) {
        self.state = State::TimeWait;
        self.linger_at = Some(now + TIME_WAIT);
        self.give_up_at = None;
        self.buffers = Box::new(NoBuffers);
    }

    /// Resends the first stretch not yet acknowledged or SACKed, from `rexmit_next`: one that is
    /// surely lost, or, if `any`, one below something they hold. Answers whether there was one.
    fn retransmit_hole(&mut self, any: bool, now: Time, out: &mut Out) -> bool {
        let mss = self.segment_room(now);
        let mut at = self.rexmit_next.max(self.snd_una);
        // Skip what they hold.
        loop {
            let mut moved = false;
            for (s, e) in &self.sacked {
                if at.within(*s, *e) {
                    at = *e;
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
        // Holes only below the highest data they've told us about (or our first unacked byte
        // when they haven't).
        let highest = if any {
            self.sacked.iter().map(|(_, e)| *e).fold(self.snd_una.add(1), Seq::max)
        } else {
            self.lost_edge()
        };
        if !at.lt(highest) || !at.lt(self.snd_max) {
            return false;
        }
        let next_sacked = self
            .sacked
            .iter()
            .map(|(s, _)| *s)
            .filter(|s| s.gt(at))
            .fold(self.snd_max, |a, b| if b.lt(a) { b } else { a });
        let data_end = self.data_end();
        if at == data_end && self.fin_sent && !self.fin_acked {
            self.push_fin(now, out);
            self.rexmit_next = data_end.add(1);
            return true;
        }
        if !at.lt(data_end) {
            return false;
        }
        let len = next_sacked.since(at).min(mss).min(data_end.since(at)) as usize;
        if len == 0 {
            return false;
        }
        if at == self.snd_una {
            self.rexmit_mark = Some((at, self.snd_max));
        }
        self.push_data(at, len as u32, now, out);
        self.rexmit_next = at.add(len as u32);
        // A resent segment can't be timed.
        self.rtt_sample = None;
        if self.rto_at.is_none() {
            self.rto_at = Some(now + self.rtt.rto());
        }
        true
    }

    /// Places data (and perhaps a FIN) that arrived at `seq` (RFC 9293, section 3.10.7.4,
    /// seventh and eighth).
    fn take_data(&mut self, seq: Seq, data: &[u8], fin: bool, now: Time, out: &mut Out) {
        // Trim what we already have from the front, and what lies past the window.
        let mut seq = seq;
        let mut data = data;
        if seq.lt(self.rcv_nxt) {
            let skip = (self.rcv_nxt.since(seq) as usize).min(data.len());
            data = &data[skip..];
            seq = self.rcv_nxt;
        }
        let room = self.buffers.recv_room() as u32;
        let offset = seq.since(self.rcv_nxt);
        let fits = room.saturating_sub(offset) as usize;
        let mut fin = fin;
        if data.len() > fits {
            data = &data[..fits];
            fin = false;
            // Some of it didn't fit: say at once where we are and how much room there is. For
            // a probe of a shut window this ACK is the whole answer (RFC 9293, section
            // 3.8.6.1); without it the sender can't tell a full reader from a dead one.
            self.ack_now = true;
        }
        let gap_before = !self.ooo.is_empty();
        if !data.is_empty() {
            let end = seq.add(data.len() as u32);
            let mut ranges = self.ooo.clone();
            add_range(&mut ranges, seq, end);
            if ranges.len() > MAX_RANGES {
                // Too many pieces: this one is dropped, and will be sent again. But never what comes
                // next in order, without which nothing would ever move again: then it is the
                // furthest that goes (RFC 2018, section 8, lets a receiver do so).
                self.ack_now = true;
                if offset > 0 {
                    return;
                }
                ranges.pop();
            }
            self.ooo = ranges;
            self.buffers.recv_write(offset as usize, data);
            self.last_ooo = Some((seq, end));
        }
        if fin {
            self.fin_at = Some(seq.add(data.len() as u32));
        }
        // Hand over whatever is now in order.
        let mut committed = 0u32;
        while let Some(&(s, e)) = self.ooo.first() {
            if s.gt(self.rcv_nxt) {
                break;
            }
            let n = e.since(self.rcv_nxt);
            committed += n;
            self.buffers.recv_commit(n as usize);
            self.rcv_nxt = e;
            self.ooo.remove(0);
        }
        let mut finished = false;
        if self.fin_at == Some(self.rcv_nxt) && !self.fin_received {
            finished = true;
            self.fin_received = true;
            self.rcv_nxt = self.rcv_nxt.add(1);
            self.ack_now = true;
            match self.state {
                State::Established => self.state = State::CloseWait,
                State::FinWait1 => self.state = State::Closing,
                State::FinWait2 => self.time_wait(now),
                _ => {}
            }
            committed += 1;
        }
        // (The end is always told: an app that has read everything so far waits for it, and nothing
        // else will come to wake it.)
        if committed > 0 && !self.told_readable || finished {
            self.told_readable = true;
            out.news.push(News::Readable);
        }
        // Acknowledge at once when something is out of order or a gap was filled (RFC 5681,
        // section 4.2), else every second segment, else after a short wait.
        if offset > 0 || !self.ooo.is_empty() || gap_before {
            self.ack_now = true;
        } else if committed > 0 {
            self.unacked_segments += 1;
            if self.unacked_segments >= 2 {
                self.ack_now = true;
            } else if self.delack_at.is_none() {
                self.delack_at = Some(now + DELAYED_ACK);
            }
        }
    }

    // ---- sending

    /// Where the app's data ends in sequence space (our FIN, if any, comes after).
    fn data_end(&self) -> Seq {
        self.end.unwrap_or_else(|| self.written_end())
    }

    /// Where what the app has written ends now.
    fn written_end(&self) -> Seq {
        self.snd_una.add(self.buffers.send_len() as u32).add(u32::from(!self.syn_acked))
    }

    /// Whether the app's ring still holds everything it owes: what is sent and not acknowledged,
    /// and, once it has finished, everything up to the end. An app that takes back what it wrote
    /// (the ring is its own memory) has broken its connection.
    fn ring_holds_what_it_owes(&self) -> bool {
        let written = self.written_end();
        match self.end {
            _ if self.fin_acked => true,
            Some(end) => written.ge(end) && end.add(u32::from(self.fin_sent)).ge(self.snd_max),
            None => written.ge(self.snd_max) || !self.syn_acked,
        }
    }

    /// The window to advertise, never shrinking it and not opening it by small amounts (the
    /// receiver's side of silly window syndrome avoidance, RFC 9293 section 3.8.6.2.2).
    fn advertise(&mut self) -> u16 {
        let room = self.buffers.recv_room().min(0xffff << self.rcv_wscale) as u32;
        let current =
            if self.rcv_adv.gt(self.rcv_nxt) { self.rcv_adv.since(self.rcv_nxt) } else { 0 };
        let step = self.mss().min((self.buffers.recv_capacity() / 2) as u32).max(1);
        let mut win = room;
        if room > current && room - current < step {
            win = current;
        }
        win = win.max(current.min(room));
        self.rcv_adv = self.rcv_nxt.add(win);
        (win >> self.rcv_wscale).min(0xffff) as u16
    }

    /// The options every segment after the SYN carries: timestamps, and SACK blocks when we
    /// hold data out of order (the most recent piece first, RFC 2018 section 4).
    fn options(&self, now: Time) -> tcp::Options {
        let mut o = tcp::Options::default();
        if self.ts_ok {
            o.timestamps = Some((self.ts_now(now), self.ts_recent));
        }
        if self.sack_ok && !self.ooo.is_empty() {
            let max = if self.ts_ok { MAX_SACK - 1 } else { MAX_SACK };
            let first = self
                .last_ooo
                .and_then(|(s, _)| self.ooo.iter().find(|(a, b)| s.within(*a, *b)).copied());
            let mut blocks: Vec<(Seq, Seq)> = first.into_iter().collect();
            for r in self.ooo.iter().rev() {
                if blocks.len() == max {
                    break;
                }
                if Some(*r) != first {
                    blocks.push(*r);
                }
            }
            for (i, (s, e)) in blocks.iter().enumerate() {
                o.sack[i] = (s.0, e.0);
            }
            o.sack_len = blocks.len();
        }
        o
    }

    /// Fills in the parts every segment shares and queues it.
    fn push_emit(&mut self, mut e: Emit, now: Time, out: &mut Out) {
        e.ack = self.rcv_nxt;
        e.window = self.advertise();
        e.options = self.options(now);
        self.last_ack_sent = self.rcv_nxt;
        self.ack_now = false;
        self.delack_at = None;
        self.unacked_segments = 0;
        out.emits.push(e);
    }

    /// Sends what may be sent now: new data within the windows, our FIN, and any ACK owed.
    pub fn output(&mut self, now: Time, out: &mut Out) {
        // (Not even the acknowledgement that finishes the handshake: that promises a window.)
        if self.held && self.state != State::SynSent {
            return;
        }
        let sending = matches!(
            self.state,
            State::Established
                | State::CloseWait
                | State::FinWait1
                | State::Closing
                | State::LastAck
        );
        if sending {
            if !self.ring_holds_what_it_owes() {
                out.reset = Some((self.snd_nxt, self.rcv_nxt, true));
                self.close(Some(Error::Reset), out);
                return;
            }
            self.send_data(now, out);
        }
        if self.ack_now && !matches!(self.state, State::SynSent | State::Closed) {
            let e = Emit {
                seq: self.snd_nxt,
                ack: self.rcv_nxt,
                flags: flag::ACK,
                window: 0,
                options: tcp::Options::default(),
                data_at: 0,
                len: 0,
            };
            self.push_emit(e, now, out);
        }
    }

    fn send_data(&mut self, now: Time, out: &mut Out) {
        if self.snd_nxt == self.snd_una && now - self.active_at > self.rtt.rto() {
            self.cc.on_idle();
        }
        self.cwnd_limited = false;
        loop {
            let mss = self.segment_room(now);
            let data_end = self.data_end();
            // Going through it again after a timeout: not what they say they hold.
            if self.snd_nxt.lt(self.snd_max)
                && let Some((_, e)) =
                    self.sacked.iter().find(|(s, e)| self.snd_nxt.within(*s, *e)).copied()
            {
                self.snd_nxt = e;
            }
            let gap_end = self.sacked.iter().map(|r| r.0).find(|s| s.gt(self.snd_nxt));
            let unsent = if self.snd_nxt.lt(data_end) { data_end.since(self.snd_nxt) } else { 0 };
            // In recovery without SACK, each duplicate ACK lets one more segment out (RFC 5681's
            // inflation). With it, `pipe` knows what has arrived.
            let inflate = if self.recovery.is_some() && !self.sack_ok {
                u64::from(self.dupacks.saturating_sub(3)) * u64::from(mss)
            } else {
                0
            };
            let cwnd = (self.cc.cwnd + inflate).min(u64::from(u32::MAX)) as u32;
            // Their window is a place in the stream, which nothing may be sent beyond, whatever
            // they hold already; ours limits what is on its way.
            let theirs = self.snd_wnd.saturating_sub(self.snd_nxt.since(self.snd_una));
            let ours = cwnd.saturating_sub(self.pipe());
            if unsent == 0 {
                break;
            }
            let to_gap = gap_end.map_or(u32::MAX, |s| s.since(self.snd_nxt));
            let len = unsent.min(mss).min(theirs).min(ours).min(to_gap);
            self.cwnd_limited = ours < unsent.min(mss).min(theirs);
            if len == 0 {
                // A closed window with data waiting: probe it now and then (RFC 9293, 3.8.6.1).
                if self.snd_wnd == 0 && self.rto_at.is_none() && self.persist_at.is_none() {
                    self.persist_backoff = self.rtt.rto();
                    self.persist_at = Some(now + self.persist_backoff);
                }
                break;
            }
            // Nagle (RFC 9293, section 3.7.4) and the sender's silly window avoidance: send a
            // short segment only when it is all there is and nothing is unacknowledged, or it
            // is at least half the largest window they have offered.
            let full = len == mss || len == to_gap;
            let last = len == unsent && self.snd_nxt == self.snd_una;
            let big = len >= self.max_snd_wnd / 2 && self.max_snd_wnd > 0;
            if !(full || last || big || self.override_now) {
                // With nothing in flight, no acknowledgement will come to change this: send
                // what fits after a short wait.
                if self.snd_nxt == self.snd_una && self.override_at.is_none() {
                    self.override_at = Some(now + OVERRIDE);
                }
                break;
            }
            self.override_now = false;
            self.override_at = None;
            let flags = if len == unsent { flag::ACK | flag::PSH } else { flag::ACK };
            let data_at = self.snd_nxt.since(self.snd_una) as usize;
            let seq = self.snd_nxt;
            let e = Emit {
                seq,
                ack: self.rcv_nxt,
                flags,
                window: 0,
                options: tcp::Options::default(),
                data_at,
                len: len as usize,
            };
            self.push_emit(e, now, out);
            let resend = self.snd_nxt.lt(self.snd_max);
            self.snd_nxt = self.snd_nxt.add(len);
            self.snd_max = self.snd_max.max(self.snd_nxt);
            self.active_at = now;
            if self.recovery.is_some() {
                self.prr_out = self.prr_out.saturating_add(len);
            }
            if !resend && self.rtt_sample.is_none() {
                self.rtt_sample = Some((self.snd_nxt, now));
            }
            if self.rto_at.is_none() {
                self.rto_at = Some(now + self.rtt.rto());
            }
            self.arm_tail_probe(now);
        }
        // Our FIN, once everything before it is sent. (Once refused by a shut window, it waits for
        // room like any data: a receiver may take nothing but acknowledgements then.)
        let data_end = self.data_end();
        let refused = self.fin_sent && self.snd_wnd == 0 && self.snd_nxt.lt(self.snd_max);
        if self.fin_queued
            && !self.fin_acked
            && !refused
            && self.snd_nxt == data_end
            && matches!(
                self.state,
                State::Established
                    | State::CloseWait
                    | State::FinWait1
                    | State::Closing
                    | State::LastAck
            )
        {
            self.push_fin(now, out);
            self.snd_nxt = data_end.add(1);
            self.snd_max = self.snd_max.max(self.snd_nxt);
            match self.state {
                State::Established => self.state = State::FinWait1,
                State::CloseWait => self.state = State::LastAck,
                _ => {}
            }
            if self.rto_at.is_none() {
                self.rto_at = Some(now + self.rtt.rto());
            }
        }
    }

    fn push_fin(&mut self, now: Time, out: &mut Out) {
        let e = Emit {
            seq: self.data_end(),
            ack: self.rcv_nxt,
            flags: flag::FIN | flag::ACK,
            window: 0,
            options: tcp::Options::default(),
            data_at: 0,
            len: 0,
        };
        self.push_emit(e, now, out);
        self.fin_sent = true;
        self.active_at = now;
    }

    // ---- what the app asks

    /// The app wrote, or read: send what may go, and open the window if it grew enough.
    pub fn ready(&mut self, now: Time, out: &mut Out) {
        self.told_readable = false;
        self.told_writable = false;
        if matches!(self.state, State::SynSent | State::SynReceived | State::Closed) {
            return;
        }
        // (The handshake's last acknowledgement has waited for this.)
        self.ack_now |= core::mem::take(&mut self.held);
        let current =
            if self.rcv_adv.gt(self.rcv_nxt) { self.rcv_adv.since(self.rcv_nxt) } else { 0 };
        let room = self.buffers.recv_room().min(0xffff << self.rcv_wscale) as u32;
        let step = (2 * self.mss()).min((self.buffers.recv_capacity() / 2) as u32);
        if room >= current + step || (current == 0 && room > 0) {
            self.ack_now = true;
        }
        self.output(now, out);
    }

    /// The app has nothing more to send: our FIN goes after what is queued.
    pub fn shutdown(&mut self, now: Time, out: &mut Out) {
        if self.fin_queued {
            return;
        }
        match self.state {
            State::SynSent => self.close(None, out),
            State::SynReceived | State::Established | State::CloseWait => {
                self.fin_queued = true;
                self.ack_now |= core::mem::take(&mut self.held);
                self.end = Some(self.written_end());
                self.output(now, out);
            }
            _ => {}
        }
    }

    /// The app let go of the connection. With data it never read, the other end is told at once
    /// with a reset (RFC 9293, section 3.10.4); otherwise the connection finishes by itself.
    pub fn release(&mut self, unread: bool, now: Time, out: &mut Out) {
        self.orphan = true;
        if unread || self.state == State::SynSent {
            self.abort(out);
            return;
        }
        self.give_up_last = now + ORPHAN_MOST;
        self.give_up_at = Some(now + ORPHAN_STALL);
        self.shutdown(now, out);
        if self.state == State::TimeWait {
            self.give_up_at = None;
        }
        if self.state == State::FinWait2 {
            self.linger_at = Some(now + ORPHAN_FIN_WAIT);
        }
    }

    /// Ends the connection at once with a reset.
    pub fn abort(&mut self, out: &mut Out) {
        if !matches!(self.state, State::SynSent | State::Closed | State::TimeWait) {
            out.reset = Some((self.snd_nxt, self.rcv_nxt, true));
        }
        self.close(None, out);
    }

    /// Whether `seq` is a sequence number we have sent and not had acknowledged.
    pub fn on_its_way(&self, seq: Seq) -> bool {
        self.snd_una.le(seq) && seq.lt(self.snd_max)
    }

    /// The network says our segments can't be delivered.
    pub fn unreachable(&mut self, out: &mut Out) {
        if self.state == State::SynSent {
            self.close(Some(Error::Unreachable), out);
        }
    }

    fn close(&mut self, error: Option<Error>, out: &mut Out) {
        self.state = State::Closed;
        self.rto_at = None;
        self.persist_at = None;
        self.delack_at = None;
        self.linger_at = None;
        self.override_at = None;
        self.give_up_at = None;
        self.tail_at = None;
        out.news.push(News::Closed(error));
    }

    /// Ends a connection in TIME-WAIT early, to make room.
    pub fn cut_time_wait(&mut self, out: &mut Out) {
        self.close(None, out);
    }

    /// The sequence and acknowledgement numbers of a reset the other end will believe.
    pub fn reset_numbers(&self) -> (Seq, Seq) {
        (self.snd_nxt, self.rcv_nxt)
    }

    // ---- timers

    /// When this connection's next timer is due.
    pub fn deadline(&self) -> Option<Time> {
        let timers = [
            self.rto_at,
            self.persist_at,
            self.delack_at,
            self.linger_at,
            self.override_at,
            self.give_up_at,
            self.tail_at,
        ];
        timers.into_iter().flatten().min()
    }

    /// Runs the timers due by `now`.
    pub fn timers(&mut self, now: Time, out: &mut Out) {
        if self.linger_at.is_some_and(|t| t <= now) {
            self.close(None, out);
            return;
        }
        if self.give_up_at.is_some_and(|t| t <= now) {
            self.abort(out);
            return;
        }
        if self.override_at.is_some_and(|t| t <= now) {
            self.override_at = None;
            self.override_now = true;
            self.output(now, out);
            self.override_now = false;
        }
        if self.delack_at.is_some_and(|t| t <= now) {
            self.delack_at = None;
            self.ack_now = true;
            self.output(now, out);
        }
        if self.persist_at.is_some_and(|t| t <= now) {
            if self.probes >= DATA_TRIES {
                // Nobody is there.
                out.reset = Some((self.snd_nxt, self.rcv_nxt, true));
                self.close(Some(Error::TimedOut), out);
                return;
            }
            self.probes += 1;
            // A window probe: an ACK just behind what they have acknowledged, which they must
            // answer with their window.
            self.persist_backoff = self.persist_backoff.doubled(super::rtt::MAX);
            self.persist_at = Some(now + self.persist_backoff);
            let e = Emit {
                seq: self.snd_una.sub(1),
                ack: self.rcv_nxt,
                flags: flag::ACK,
                window: 0,
                options: tcp::Options::default(),
                data_at: 0,
                len: 0,
            };
            self.push_emit(e, now, out);
        }
        if self.tail_at.is_some_and(|t| t <= now) {
            self.tail_at = None;
            self.probe_tail(now, out);
        }
        if self.rto_at.is_some_and(|t| t <= now) {
            self.retransmit_timeout(now, out);
        }
    }

    fn retransmit_timeout(&mut self, now: Time, out: &mut Out) {
        self.rto_at = None;
        self.tail_at = None;
        self.tail_probe = None;
        self.rescued = None;
        self.rexmit_mark = None;
        self.before = None;
        self.lost_to = self.snd_una;
        if self.snd_wnd == 0 && self.syn_acked && self.snd_una.lt(self.snd_max) {
            // They shut the window with data (or our FIN) on its way, and it was dropped. It can't be sent
            // again until there is room, so ask for that instead: this is no try that failed.
            self.sacked.clear();
            self.recovery = None;
            self.dupacks = 0;
            self.rtt_sample = None;
            self.snd_nxt = self.snd_una;
            self.rexmit_next = self.snd_una;
            self.persist_backoff = self.rtt.rto();
            self.persist_at = Some(now + self.persist_backoff);
            return;
        }
        self.tries += 1;
        self.rtt.back_off();
        self.rtt_sample = None;
        match self.state {
            State::SynSent | State::SynReceived => {
                if self.tries >= SYN_TRIES {
                    let error = if self.passive { None } else { Some(Error::TimedOut) };
                    self.close(error, out);
                } else {
                    self.send_syn(now, out);
                }
            }
            State::Closed | State::TimeWait | State::FinWait2 => {}
            _ => {
                if self.tries >= DATA_TRIES {
                    out.reset = Some((self.snd_nxt, self.rcv_nxt, true));
                    self.close(Some(Error::TimedOut), out);
                    return;
                }
                // A path that swallowed a full-size segment twice may be dropping large packets,
                // and the ICMP that would have said so (RFC 4821's "black hole"): fall back to
                // a size every path carries (its section 7.2's floor of 1024 bytes for IPv4;
                // IPv6's minimum MTU).
                let floor = if self.remote.0.is_ipv6() { 1280 - 60 } else { 1024 - 40 };
                if self.tries == 2 && self.path_mss > floor {
                    self.path_mss = floor;
                    self.cc.set_mss(self.mss());
                }
                // Everything unacknowledged is presumed lost: start again from one segment.
                let flight = self.snd_max.since(self.snd_una);
                self.cc.on_timeout(u64::from(flight));
                self.sacked.clear();
                self.recovery = None;
                self.rto_recover = Some(self.snd_max);
                self.dupacks = 0;
                // Going back to the oldest unacknowledged byte resends a FIN already sent too,
                // since `send_data` sends it whenever everything before it has gone.
                self.snd_nxt = self.snd_una;
                self.rexmit_next = self.snd_una;
                self.rto_at = Some(now + self.rtt.rto());
                self.output(now, out);
                if self.rto_at.is_none() {
                    self.rto_at = Some(now + self.rtt.rto());
                }
            }
        }
    }

    // ---- for the stack

    /// Whether the other end has finished sending.
    pub fn peer_finished(&self) -> bool {
        self.fin_received
    }
}

/// Adds `[s, e)` to sorted, non-overlapping `ranges`, merging what touches it.
fn add_range(ranges: &mut Vec<(Seq, Seq)>, s: Seq, e: Seq) {
    let (mut s, mut e) = (s, e);
    ranges.retain(|&(a, b)| {
        if a.le(e) && s.le(b) {
            if a.lt(s) {
                s = a;
            }
            if b.gt(e) {
                e = b;
            }
            false
        } else {
            true
        }
    });
    let at = ranges.partition_point(|(a, _)| a.lt(s));
    ranges.insert(at, (s, e));
}

#[cfg(test)]
mod by_hand_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_merge() {
        let mut r = Vec::new();
        add_range(&mut r, Seq(10), Seq(20));
        add_range(&mut r, Seq(30), Seq(40));
        add_range(&mut r, Seq(20), Seq(30));
        assert_eq!(r, [(Seq(10), Seq(40))]);
        add_range(&mut r, Seq(5), Seq(6));
        add_range(&mut r, Seq(50), Seq(60));
        assert_eq!(r, [(Seq(5), Seq(6)), (Seq(10), Seq(40)), (Seq(50), Seq(60))]);
        add_range(&mut r, Seq(0), Seq(100));
        assert_eq!(r, [(Seq(0), Seq(100))]);
    }
}
