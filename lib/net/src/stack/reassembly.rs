// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Putting fragments back together (RFC 791 for IPv4, RFC 8200 section 4.5 for IPv6).
//!
//! A packet too large for a link arrives in pieces, each saying where its bytes go and whether
//! more follow. The pieces are kept until they cover the whole packet, then handed on as one.
//! Fragments are a favourite of attackers, so (note 0038, section 7):
//! - at most [`MAX_PACKETS`] packets are being put together at once, holding at most
//!   [`MAX_BYTES`] between them, each for at most [`TIMEOUT`];
//! - the memory counted is what a packet *holds*, not what has arrived, so one tiny piece
//!   placed 60 KiB in costs 60 KiB of the allowance;
//! - when there is no room, the packet waiting longest is given up, and one sender may hold no
//!   more than a share ([`MAX_PACKETS_EACH`], [`MAX_BYTES_EACH`]). A whole packet's pieces come
//!   within moments of each other, so it is the abandoned ones that go, and nobody can keep
//!   others out by sending pieces that are never followed by the rest;
//! - a packet may come in at most [`MAX_PIECES`] pieces, since each is looked for among the rest;
//! - pieces that overlap abandon the whole packet (RFC 5722), since overlaps are how one piece
//!   rewrites a header another was checked against; an exact repeat is ignored;
//! - pieces that disagree about where the packet ends abandon it too.

use super::{CardId, Limit, Stack};
use crate::time::{Duration, Time};
use crate::wire::{icmp, icmpv6, ipv4, ipv6};
use crate::{Discard, IpAddr};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// The most packets being reassembled at once.
pub const MAX_PACKETS: usize = 64;
/// The most memory they may hold between them.
pub const MAX_BYTES: usize = 256 * 1024;
/// The most packets being reassembled from one sender.
pub const MAX_PACKETS_EACH: usize = 16;
/// The most memory those may hold: room for the largest packet, and another on its way.
pub const MAX_BYTES_EACH: usize = MAX_BYTES / 2;
/// The most pieces of one packet: enough for the largest over the smallest usual link (576
/// bytes).
pub const MAX_PIECES: usize = 128;
/// How long a packet's pieces are kept (RFC 8900's advice is under a minute).
pub const TIMEOUT: Duration = Duration::secs(30);

/// Which packet a piece belongs to: the addresses, the protocol (IPv4 only) and the
/// identification.
type Key = (IpAddr, IpAddr, u8, u32);

struct Partial {
    card: CardId,
    /// The bytes so far, as long as the furthest piece reaches.
    data: Vec<u8>,
    /// The pieces held: (start, end), kept sorted.
    pieces: Vec<(usize, usize)>,
    /// Where the packet ends, once the last piece arrived.
    end: Option<usize>,
    /// The first piece's packet as it arrived: its headers start the rebuilt packet (IPv6),
    /// and an ICMP error about the packet quotes it.
    first: Option<Vec<u8>>,
    deadline: Time,
}

impl Partial {
    fn holds(&self) -> usize {
        self.data.len() + self.first.as_ref().map_or(0, Vec::len)
    }

    fn complete(&self) -> bool {
        let Some(end) = self.end else { return false };
        let mut reached = 0;
        for (s, e) in &self.pieces {
            if *s > reached {
                return false;
            }
            reached = reached.max(*e);
        }
        reached == end
    }
}

/// The packets being put together.
#[derive(Default)]
pub struct Reassembly {
    partial: BTreeMap<Key, Partial>,
    held: usize,
    /// Packets given up to make room, for counting.
    evicted: usize,
}

/// What became of a piece.
enum Outcome {
    /// Kept; the packet isn't whole yet.
    Kept,
    /// The packet is whole: its payload, and its first piece's packet.
    Whole(Vec<u8>, Vec<u8>),
}

impl Reassembly {
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        key: Key,
        card: CardId,
        offset: usize,
        piece: &[u8],
        more: bool,
        packet: &[u8],
        now: Time,
    ) -> Result<Outcome, Discard> {
        let end = offset + piece.len();
        if !self.partial.contains_key(&key) {
            self.make_room(&key, 1, 0);
            self.partial.insert(
                key,
                Partial {
                    card,
                    data: Vec::new(),
                    pieces: Vec::new(),
                    end: None,
                    first: None,
                    deadline: now + TIMEOUT,
                },
            );
        }
        let p = self.partial.get_mut(&key).expect("just made");
        // An exact repeat changes nothing.
        if p.pieces.contains(&(offset, end)) {
            return Ok(Outcome::Kept);
        }
        let overlaps = p.pieces.iter().any(|(s, e)| offset < *e && *s < end);
        let bad_end = match (more, p.end) {
            (false, Some(e)) => e != end,
            (false, None) => p.pieces.iter().any(|(_, e)| *e > end),
            (true, Some(e)) => end > e,
            (true, None) => false,
        };
        if overlaps || bad_end || piece.is_empty() && more {
            self.drop_packet(&key);
            return Err(Discard::Malformed);
        }
        let grow = end.saturating_sub(p.data.len()) + if offset == 0 { packet.len() } else { 0 };
        if p.pieces.len() >= MAX_PIECES || p.holds() + grow > MAX_BYTES_EACH {
            self.drop_packet(&key);
            return Err(Discard::Limit);
        }
        self.make_room(&key, 0, grow);
        let p = self.partial.get_mut(&key).expect("still there");
        if p.data.len() < end {
            p.data.resize(end, 0);
        }
        p.data[offset..end].copy_from_slice(piece);
        let at = p.pieces.partition_point(|(s, _)| *s < offset);
        p.pieces.insert(at, (offset, end));
        if !more {
            p.end = Some(end);
        }
        if offset == 0 {
            p.first = Some(packet.to_vec());
        }
        self.held += grow;
        if p.complete() {
            let p = self.remove(&key).expect("present");
            let first = p.first.unwrap_or_default();
            return Ok(Outcome::Whole(p.data, first));
        }
        Ok(Outcome::Kept)
    }

    /// Gives up the packets waiting longest, but never `key`'s own, until there is room for
    /// `packets` more and `bytes` more from its sender: first in the sender's share, then in all.
    fn make_room(&mut self, key: &Key, packets: usize, bytes: usize) {
        for (sender, max_packets, max_bytes) in
            [(Some(key.0), MAX_PACKETS_EACH, MAX_BYTES_EACH), (None, MAX_PACKETS, MAX_BYTES)]
        {
            loop {
                let theirs = |k: &Key| sender.is_none_or(|s| s == k.0);
                let (mut count, mut held) = (0, 0);
                let mut oldest: Option<(Time, Key)> = None;
                for (k, p) in self.partial.iter().filter(|(k, _)| theirs(k)) {
                    count += 1;
                    held += p.holds();
                    if k != key && oldest.is_none_or(|(d, _)| p.deadline < d) {
                        oldest = Some((p.deadline, *k));
                    }
                }
                if count + packets <= max_packets && held + bytes <= max_bytes {
                    break;
                }
                let Some((_, k)) = oldest else { break };
                self.drop_packet(&k);
                self.evicted += 1;
            }
        }
    }

    fn remove(&mut self, key: &Key) -> Option<Partial> {
        let p = self.partial.remove(key)?;
        self.held -= p.holds();
        Some(p)
    }

    fn drop_packet(&mut self, key: &Key) {
        self.remove(key);
    }

    /// When the oldest packet's time runs out.
    pub fn next_deadline(&self) -> Option<Time> {
        self.partial.values().map(|p| p.deadline).min()
    }

    /// How much memory is held (for tests).
    #[cfg(test)]
    pub fn held(&self) -> usize {
        self.held
    }

    /// How many packets are being put together (for tests).
    #[cfg(test)]
    pub fn packets(&self) -> usize {
        self.partial.len()
    }
}

impl Stack {
    /// Takes an IPv4 fragment; answers the whole payload once every piece is in.
    pub(super) fn reassemble_v4(
        &mut self,
        pkt: &ipv4::Packet<'_>,
        card: CardId,
        packet: &[u8],
        now: Time,
    ) -> Result<Option<Vec<u8>>, Discard> {
        let key = (pkt.src.into(), pkt.dst.into(), pkt.protocol, u32::from(pkt.ident));
        // The packet as it arrived, without Ethernet's padding.
        let packet = &packet[..pkt.header.len() + pkt.payload.len()];
        let (offset, more) = (pkt.fragment_offset, pkt.more_fragments);
        let r = self.reassembly.add(key, card, offset, pkt.payload, more, packet, now);
        self.count_evicted();
        match r {
            Ok(Outcome::Kept) => Ok(None),
            // Only the payload goes on: the addresses and protocol are the same in every piece.
            Ok(Outcome::Whole(data, _first)) => Ok(Some(data)),
            Err(Discard::Limit) => {
                self.limit(Limit::Fragments);
                Err(Discard::Limit)
            }
            Err(d) => Err(d),
        }
    }

    /// Takes an IPv6 fragment; answers the whole packet, rebuilt without its fragment header,
    /// once every piece is in, to be read again from the top.
    pub(super) fn reassemble_v6(
        &mut self,
        pkt: &ipv6::Packet<'_>,
        frag: ipv6::Fragment,
        card: CardId,
        now: Time,
    ) -> Result<Option<Vec<u8>>, Discard> {
        let key = (pkt.src.into(), pkt.dst.into(), 0, frag.ident);
        if frag.offset == 0 && !ipv6::whole_header_chain(frag.next_header, pkt.payload) {
            return Err(Discard::Malformed);
        }
        let r =
            self.reassembly.add(key, card, frag.offset, pkt.payload, frag.more, pkt.packet, now);
        self.count_evicted();
        match r {
            Ok(Outcome::Kept) => Ok(None),
            Ok(Outcome::Whole(data, first)) => {
                // The first piece's unfragmentable part, its "next header" now naming what the
                // fragment header named, and the length fixed (RFC 8200, section 4.5).
                let first_frag = ipv6::parse(&first).ok().and_then(|p| p.fragment);
                let Some(f) = first_frag else { return Err(Discard::Malformed) };
                let total = f.header_at - ipv6::HEADER + data.len();
                if total > 65535 {
                    return Err(Discard::Malformed);
                }
                let mut whole = self.buffer();
                whole.extend_from_slice(&first[..f.header_at]);
                whole[f.named_at] = f.next_header;
                whole[4..6].copy_from_slice(&(total as u16).to_be_bytes());
                whole.extend_from_slice(&data);
                Ok(Some(whole))
            }
            Err(Discard::Limit) => {
                self.limit(Limit::Fragments);
                Err(Discard::Limit)
            }
            Err(d) => Err(d),
        }
    }

    /// Counts the packets given up to make room as the limit reached.
    fn count_evicted(&mut self) {
        for _ in 0..core::mem::take(&mut self.reassembly.evicted) {
            self.limit(Limit::Fragments);
        }
    }

    /// Gives up on packets whose time ran out, telling the sender when its first piece came
    /// (RFC 792 and RFC 8200: "time exceeded", fragment reassembly).
    pub(super) fn poll_reassembly(&mut self, now: Time) {
        let expired: Vec<Key> = self
            .reassembly
            .partial
            .iter()
            .filter(|(_, p)| p.deadline <= now)
            .map(|(k, _)| *k)
            .collect();
        for key in expired {
            let Some(p) = self.reassembly.remove(&key) else { continue };
            let Some(first) = p.first else { continue };
            match key.0 {
                IpAddr::V4(src) => {
                    self.icmp_error(p.card, src, icmp::kind::TIME_EXCEEDED, 1, 0, &first, now);
                }
                IpAddr::V6(src) => {
                    self.icmpv6_error(p.card, src, icmpv6::kind::TIME_EXCEEDED, 1, 0, &first, now);
                }
            }
        }
    }
}
