// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! IPv6 packets (RFC 8200).
//!
//! The fixed header is 40 bytes: version, traffic class and flow label, the payload's length,
//! the **next header** (what follows), the hop limit (IPv4's time to live), and two 16-byte
//! addresses. Between it and the payload there may be **extension headers**, each naming the one
//! after it: hop-by-hop options (which must come first), destination options, a routing header
//! and a fragment header. This walks the chain to the payload, applying RFC 8200's rules:
//!
//! - An option this stack doesn't know says by its top two bits what to do: skip it, or drop the
//!   packet, perhaps answering with an ICMPv6 "parameter problem" (section 4.2).
//! - A routing header asks a host to forward the packet on; a host forwards nothing, so one
//!   with segments left is refused with a parameter problem, as RFC 5095 says for the dangerous
//!   type 0 and RFC 8200 for any type it doesn't process.
//! - Jumbograms (payloads over 64 KiB, RFC 2675) aren't taken.

use crate::wire::protocol;
use crate::{Discard, Ipv6Addr, be16, be32};
use alloc::vec::Vec;

/// The fixed header's length.
pub const HEADER: usize = 40;
/// The smallest packet every IPv6 link carries whole (RFC 8200, section 5).
pub const MIN_MTU: usize = 1280;
/// The hop limit this stack sends with.
pub const DEFAULT_HOP_LIMIT: u8 = 64;
/// The most extension headers walked before giving up: a long chain is only ever an attack.
pub const MAX_EXTENSIONS: usize = 8;

/// The fragment header's fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fragment {
    /// Where this piece goes in the fragmentable part, in bytes.
    pub offset: usize,
    /// More pieces follow.
    pub more: bool,
    /// The identification shared by the pieces of one packet.
    pub ident: u32,
    /// The protocol of the reassembled payload.
    pub next_header: u8,
    /// Where the fragment header starts in the packet: what comes before it is the
    /// *unfragmentable part*, the same in every piece, which reassembly keeps from the first.
    pub header_at: usize,
    /// Where the field naming the fragment header is (byte 6, or an extension header's first).
    pub named_at: usize,
}

/// A packet that arrived, with its extension headers walked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet<'a> {
    /// Who sent it.
    pub src: Ipv6Addr,
    /// Whom it is for.
    pub dst: Ipv6Addr,
    /// Its hop limit as it arrived (neighbour discovery requires 255, proving it wasn't routed).
    pub hop_limit: u8,
    /// The traffic class (DSCP and ECN bits).
    pub traffic_class: u8,
    /// The payload's protocol, after any extension headers.
    pub next_header: u8,
    /// Set when the packet is a fragment; then `payload` is this piece, and `next_header` is
    /// [`protocol::FRAGMENT`].
    pub fragment: Option<Fragment>,
    /// Whether it has a fragment header, though it may be the whole packet (an "atomic"
    /// fragment, RFC 6946).
    pub fragment_header: bool,
    /// The whole packet, cut to its stated length (ICMPv6 errors quote it).
    pub packet: &'a [u8],
    /// Where in `packet` the payload starts.
    pub payload_start: usize,
    /// Where in `packet` the field naming the payload's protocol is (6 with no extension
    /// headers), for a parameter problem about an unknown one.
    pub next_header_at: usize,
    /// The payload.
    pub payload: &'a [u8],
}

/// Why a packet was refused, and the ICMPv6 parameter problem RFC 8200 says to answer with, if
/// any: its code and where in the packet the problem is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused {
    /// Why, for counting.
    pub reason: Discard,
    /// `Some((code, pointer))` when an ICMPv6 parameter problem is owed to the sender.
    pub problem: Option<(u8, u32)>,
}

impl From<Discard> for Refused {
    fn from(reason: Discard) -> Refused {
        Refused { reason, problem: None }
    }
}

/// Parameter problem codes (RFC 4443, section 3.4).
pub mod problem {
    /// An erroneous header field.
    pub const FIELD: u8 = 0;
    /// An unrecognised next header.
    pub const NEXT_HEADER: u8 = 1;
    /// An unrecognised option.
    pub const OPTION: u8 = 2;
}

/// Reads an IPv6 packet and walks its extension headers to the payload.
pub fn parse(p: &[u8]) -> Result<Packet<'_>, Refused> {
    if p.len() < HEADER {
        return Err(Discard::Short.into());
    }
    if p[0] >> 4 != 6 {
        return Err(Discard::Malformed.into());
    }
    let payload_len = usize::from(be16(p, 4));
    if HEADER + payload_len > p.len() {
        return Err(Discard::Short.into());
    }
    let p = &p[..HEADER + payload_len];
    let addr = |at: usize| {
        let mut a = [0; 16];
        a.copy_from_slice(&p[at..at + 16]);
        Ipv6Addr::from(a)
    };
    let (src, dst) = (addr(8), addr(24));
    if src.is_multicast() {
        return Err(Discard::Martian.into());
    }
    let dst_multicast = dst.is_multicast();
    let mut next = p[6];
    let mut next_at = 6;
    let mut at = HEADER;
    let mut fragment = None;
    let mut fragment_header = false;
    for n in 0..=MAX_EXTENSIONS {
        match next {
            protocol::HOP_BY_HOP | protocol::DEST_OPTIONS | protocol::ROUTING
                if n == MAX_EXTENSIONS =>
            {
                return Err(Discard::Limit.into());
            }
            protocol::HOP_BY_HOP if at != HEADER => {
                // Hop-by-hop options may only come straight after the fixed header.
                return Err(Refused {
                    reason: Discard::Malformed,
                    problem: Some((problem::NEXT_HEADER, next_at as u32)),
                });
            }
            protocol::HOP_BY_HOP | protocol::DEST_OPTIONS => {
                let len = extension_len(p, at)?;
                options(&p[at..at + len], at, dst_multicast)?;
                next = p[at];
                next_at = at;
                at += len;
            }
            protocol::ROUTING => {
                let len = extension_len(p, at)?;
                let segments_left = p[at + 3];
                if segments_left != 0 {
                    // We forward nothing, so no routing type is one we process (RFC 8200,
                    // section 4.4; RFC 5095 for type 0).
                    return Err(Refused {
                        reason: Discard::Forbidden,
                        problem: Some((problem::FIELD, (at + 2) as u32)),
                    });
                }
                next = p[at];
                next_at = at;
                at += len;
            }
            protocol::FRAGMENT => {
                if p.len() < at + 8 {
                    return Err(Discard::Short.into());
                }
                let bits = be16(p, at + 2);
                let f = Fragment {
                    offset: usize::from(bits & 0xfff8),
                    more: bits & 1 != 0,
                    ident: be32(p, at + 4),
                    next_header: p[at],
                    header_at: at,
                    named_at: next_at,
                };
                let piece = p.len() - (at + 8);
                // Every piece but the last is a multiple of 8 bytes (RFC 8200, section 4.5).
                if f.more && !piece.is_multiple_of(8) {
                    return Err(Refused {
                        reason: Discard::Malformed,
                        problem: Some((problem::FIELD, 4)),
                    });
                }
                if f.offset + piece > 65535 {
                    return Err(Refused {
                        reason: Discard::Malformed,
                        problem: Some((problem::FIELD, (at + 2) as u32)),
                    });
                }
                // A fragment that is in fact the whole packet (offset 0, no more): RFC 8200
                // says to treat it as reassembled at once.
                fragment_header = true;
                next_at = at;
                at += 8;
                if f.offset == 0 && !f.more {
                    next = f.next_header;
                    continue;
                }
                fragment = Some(f);
                next = protocol::FRAGMENT;
                break;
            }
            _ => break,
        }
    }
    Ok(Packet {
        src,
        dst,
        hop_limit: p[7],
        traffic_class: ((be16(p, 0) >> 4) & 0xff) as u8,
        next_header: next,
        fragment,
        fragment_header,
        packet: p,
        payload_start: at,
        next_header_at: next_at,
        payload: &p[at..],
    })
}

/// Whether a first fragment's piece `p`, whose first header is of kind `next`, holds every header
/// up to and including the payload's own (RFC 8200, section 4.5; RFC 7112). One that doesn't
/// hides what it carries from a firewall that looks at first fragments, which is all it is for.
pub fn whole_header_chain(mut next: u8, p: &[u8]) -> bool {
    let mut at = 0;
    for _ in 0..=MAX_EXTENSIONS {
        let own = match next {
            protocol::HOP_BY_HOP | protocol::DEST_OPTIONS | protocol::ROUTING => {
                let Ok(len) = extension_len(p, at) else { return false };
                next = p[at];
                at += len;
                continue;
            }
            protocol::TCP => crate::wire::tcp::HEADER,
            protocol::UDP | protocol::ICMPV6 => 8,
            _ => 0,
        };
        return p.len() - at >= own;
    }
    false
}

/// The length of the extension header at `at` (8 bytes per unit, the first 8 not counted).
fn extension_len(p: &[u8], at: usize) -> Result<usize, Refused> {
    if p.len() < at + 8 {
        return Err(Discard::Short.into());
    }
    let len = (usize::from(p[at + 1]) + 1) * 8;
    if p.len() < at + len {
        return Err(Discard::Short.into());
    }
    Ok(len)
}

/// Walks a hop-by-hop or destination options header (`h`, which starts at `at` in the packet).
fn options(h: &[u8], at: usize, dst_multicast: bool) -> Result<(), Refused> {
    let mut i = 2;
    while i < h.len() {
        let kind = h[i];
        if kind == 0 {
            i += 1; // Pad1
            continue;
        }
        if i + 2 > h.len() {
            return Err(Discard::Malformed.into());
        }
        let len = usize::from(h[i + 1]);
        if i + 2 + len > h.len() {
            return Err(Discard::Malformed.into());
        }
        match kind {
            1 => {} // PadN
            // The router alert (RFC 2711), which MLD's own messages carry: nothing for a host.
            5 if len == 2 => {}
            _ => {
                let pointer = (at + i) as u32;
                match kind >> 6 {
                    0 => {} // skip it
                    1 => return Err(Discard::Unsupported.into()),
                    2 => {
                        return Err(Refused {
                            reason: Discard::Unsupported,
                            problem: Some((problem::OPTION, pointer)),
                        });
                    }
                    _ => {
                        return Err(Refused {
                            reason: Discard::Unsupported,
                            problem: (!dst_multicast).then_some((problem::OPTION, pointer)),
                        });
                    }
                }
            }
        }
        i += 2 + len;
    }
    Ok(())
}

/// What to put in the header of a packet being sent.
#[derive(Clone, Copy, Debug)]
pub struct Header {
    /// The sender.
    pub src: Ipv6Addr,
    /// The receiver.
    pub dst: Ipv6Addr,
    /// The payload's protocol.
    pub next_header: u8,
    /// The hop limit (255 for neighbour discovery, 1 for MLD).
    pub hop_limit: u8,
    /// The payload's length.
    pub payload_len: usize,
    /// Add a hop-by-hop header with the router alert option (RFC 2711), as MLD reports must
    /// carry (RFC 3810, section 5).
    pub router_alert: bool,
}

/// Appends the header for `h` (and its hop-by-hop header, if asked) to `out`; the caller
/// appends the payload.
pub fn write(out: &mut Vec<u8>, h: &Header) {
    let extra = if h.router_alert { 8 } else { 0 };
    out.extend_from_slice(&[0x60, 0, 0, 0]);
    out.extend_from_slice(&((h.payload_len + extra) as u16).to_be_bytes());
    let next = if h.router_alert { protocol::HOP_BY_HOP } else { h.next_header };
    out.extend_from_slice(&[next, h.hop_limit]);
    out.extend_from_slice(&h.src.octets());
    out.extend_from_slice(&h.dst.octets());
    if h.router_alert {
        // Next header, length 0 (8 bytes), router alert with value 0 (MLD), PadN of 0.
        out.extend_from_slice(&[h.next_header, 0, 5, 2, 0, 0, 1, 0]);
    }
}
