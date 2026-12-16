// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! IPv4 packets (RFC 791, with RFC 1122's rules for hosts and RFC 6864's for the
//! identification field).
//!
//! The header is 20 bytes plus options: version and header length, the total length, an
//! identification and fragment fields (a packet too big for a network is cut into
//! **fragments**, each saying where its piece goes), the time to live (decremented by each
//! router, so a packet in a loop dies), the protocol of the payload, a header checksum, and the
//! two addresses.
//!
//! Options are checked for shape and otherwise ignored, except **source routing** (the sender
//! choosing the path), which is refused outright: it lets a packet pretend to come from
//! somewhere it doesn't (note 0038, section 2).

use crate::checksum::Sum;
use crate::{Discard, Ipv4Addr, be16};
use alloc::vec::Vec;

/// The header's length without options.
pub const HEADER: usize = 20;
/// The largest IPv4 packet.
pub const MAX_PACKET: usize = 65535;
/// The time to live this stack sends with (RFC 1700's recommended default).
pub const DEFAULT_TTL: u8 = 64;

/// A packet that arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet<'a> {
    /// Who sent it.
    pub src: Ipv4Addr,
    /// Whom it is for.
    pub dst: Ipv4Addr,
    /// What the payload is ([`protocol`](super::protocol)).
    pub protocol: u8,
    /// Its time to live as it arrived.
    pub ttl: u8,
    /// The type-of-service byte (DSCP and ECN bits).
    pub tos: u8,
    /// The identification, which ties fragments of one packet together.
    pub ident: u16,
    /// "Don't fragment".
    pub dont_fragment: bool,
    /// "More fragments": not the last piece.
    pub more_fragments: bool,
    /// Where this fragment's payload goes in the whole packet's payload, in bytes.
    pub fragment_offset: usize,
    /// The header, options included (ICMP errors quote it).
    pub header: &'a [u8],
    /// The payload, cut to the length the header gives (Ethernet's padding removed).
    pub payload: &'a [u8],
}

impl Packet<'_> {
    /// Whether this is a fragment rather than a whole packet.
    pub fn is_fragment(&self) -> bool {
        self.more_fragments || self.fragment_offset != 0
    }
}

/// Reads an IPv4 packet.
pub fn parse(p: &[u8]) -> Result<Packet<'_>, Discard> {
    if p.len() < HEADER {
        return Err(Discard::Short);
    }
    if p[0] >> 4 != 4 {
        return Err(Discard::Malformed);
    }
    let header_len = usize::from(p[0] & 0x0f) * 4;
    let total = usize::from(be16(p, 2));
    if header_len < HEADER || total < header_len {
        return Err(Discard::Malformed);
    }
    if total > p.len() {
        return Err(Discard::Short);
    }
    let header = &p[..header_len];
    if !Sum::new().add_bytes(header).is_valid() {
        return Err(Discard::Checksum);
    }
    let flags = be16(p, 6);
    // The first flag bit is reserved and must be zero (RFC 791).
    if flags & 0x8000 != 0 {
        return Err(Discard::Malformed);
    }
    let more_fragments = flags & 0x2000 != 0;
    let fragment_offset = usize::from(flags & 0x1fff) * 8;
    let payload = &p[header_len..total];
    // Every fragment but the last carries a multiple of 8 bytes, and no piece may reach past
    // the largest packet.
    if (more_fragments && !payload.len().is_multiple_of(8))
        || fragment_offset + payload.len() + header_len > MAX_PACKET
    {
        return Err(Discard::Malformed);
    }
    check_options(&header[HEADER..])?;
    let src = Ipv4Addr::new(p[12], p[13], p[14], p[15]);
    let dst = Ipv4Addr::new(p[16], p[17], p[18], p[19]);
    // No machine sends from a group address; one claiming to is forged.
    if src.is_multicast() || src.is_broadcast() {
        return Err(Discard::Martian);
    }
    Ok(Packet {
        src,
        dst,
        protocol: p[9],
        ttl: p[8],
        tos: p[1],
        ident: be16(p, 4),
        dont_fragment: flags & 0x4000 != 0,
        more_fragments,
        fragment_offset,
        header,
        payload,
    })
}

/// Walks the options: each must fit; source routing is refused.
fn check_options(mut o: &[u8]) -> Result<(), Discard> {
    while let [kind, rest @ ..] = o {
        match kind {
            0 => return Ok(()), // the end of the list
            1 => o = rest,      // nothing, for alignment
            _ => {
                let len = usize::from(*rest.first().ok_or(Discard::Malformed)?);
                if len < 2 || len > o.len() {
                    return Err(Discard::Malformed);
                }
                // Loose and strict source routing (RFC 791), refused (RFC 1122 lets a host
                // refuse; we always do).
                if *kind == 131 || *kind == 137 {
                    return Err(Discard::Forbidden);
                }
                o = &o[len..];
            }
        }
    }
    Ok(())
}

/// What to put in the header of a packet being sent (no options: this stack sends none).
#[derive(Clone, Copy, Debug)]
pub struct Header {
    /// The sender (this machine's address on the card, or 0.0.0.0 before it has one).
    pub src: Ipv4Addr,
    /// The receiver.
    pub dst: Ipv4Addr,
    /// The payload's protocol.
    pub protocol: u8,
    /// The time to live.
    pub ttl: u8,
    /// The identification: for packets that may be fragmented it must not repeat soon for the
    /// same addresses and protocol; others may use zero (RFC 6864).
    pub ident: u16,
    /// Forbid routers to fragment it (for TCP's path MTU discovery).
    pub dont_fragment: bool,
    /// The payload's length.
    pub payload_len: usize,
}

/// Appends the header for `h` to `out`; the caller appends the payload.
pub fn write(out: &mut Vec<u8>, h: &Header) {
    let start = out.len();
    let total = (HEADER + h.payload_len) as u16;
    let flags: u16 = if h.dont_fragment { 0x4000 } else { 0 };
    out.extend_from_slice(&[0x45, 0]);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(&h.ident.to_be_bytes());
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(&[h.ttl, h.protocol, 0, 0]);
    out.extend_from_slice(&h.src.octets());
    out.extend_from_slice(&h.dst.octets());
    let c = Sum::new().add_bytes(&out[start..]).finish();
    out[start + 10..start + 12].copy_from_slice(&c.to_be_bytes());
}
