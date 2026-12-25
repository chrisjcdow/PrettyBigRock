// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! ICMPv6 (RFC 4443), and the messages built on it: **neighbour discovery** (RFC 4861), IPv6's
//! replacement for ARP, which also carries routers' announcements of the network's prefix, its
//! DNS servers (RFC 8106) and its MTU; and **MLD** (RFC 3810), with which a machine tells the
//! network which multicast groups it listens to.
//!
//! Neighbour discovery decides where traffic goes, so its messages are checked as RFC 4861's
//! sections 6.1 and 7.1 require. Above all the hop limit must be 255: a router decrements it,
//! so 255 proves the message was sent on this network and not from afar.

use crate::checksum::pseudo_v6;
use crate::wire::protocol;
use crate::{Discard, Ipv6Addr, Mac, be16, be32};
use alloc::vec::Vec;

/// Message types.
pub mod kind {
    /// Destination unreachable.
    pub const UNREACHABLE: u8 = 1;
    /// Packet too big (the MTU of the next link).
    pub const PACKET_TOO_BIG: u8 = 2;
    /// Time exceeded.
    pub const TIME_EXCEEDED: u8 = 3;
    /// Parameter problem.
    pub const PARAMETER_PROBLEM: u8 = 4;
    /// Echo request.
    pub const ECHO_REQUEST: u8 = 128;
    /// Echo reply.
    pub const ECHO_REPLY: u8 = 129;
    /// An MLD query, from a router.
    pub const MLD_QUERY: u8 = 130;
    /// An MLDv1 report: one group this machine listens to.
    pub const MLD1_REPORT: u8 = 131;
    /// Router solicitation: "routers, announce yourselves".
    pub const ROUTER_SOLICITATION: u8 = 133;
    /// Router advertisement.
    pub const ROUTER_ADVERTISEMENT: u8 = 134;
    /// Neighbour solicitation: "who has this address?", or "are you still there?".
    pub const NEIGHBOUR_SOLICITATION: u8 = 135;
    /// Neighbour advertisement: the answer.
    pub const NEIGHBOUR_ADVERTISEMENT: u8 = 136;
    /// Redirect (refused: see [`parse`]).
    pub const REDIRECT: u8 = 137;
    /// An MLDv2 report: the groups this machine listens to.
    pub const MLD2_REPORT: u8 = 143;
}

/// The longest ICMPv6 error this stack sends, IPv6 header included (RFC 4443, section 2.4).
pub const MAX_ERROR: usize = crate::wire::ipv6::MIN_MTU;

/// Most options of one kind kept from one message (prefixes and DNS servers): the rest are
/// ignored (note 0038, section 7).
pub const MAX_PREFIXES: usize = 16;

/// A prefix in a router advertisement (RFC 4861, section 4.6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefix {
    /// The prefix.
    pub prefix: Ipv6Addr,
    /// How many of its leading bits count.
    pub len: u8,
    /// "On-link": addresses under it are reachable directly.
    pub on_link: bool,
    /// "Autonomous": machines may make addresses under it for themselves (SLAAC).
    pub autonomous: bool,
    /// Seconds it stays valid (`u32::MAX` for ever).
    pub valid: u32,
    /// Seconds addresses under it stay preferred for new connections.
    pub preferred: u32,
}

/// A router advertisement.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RouterAdvertisement {
    /// The hop limit to send with (0: unspecified).
    pub hop_limit: u8,
    /// "Managed": addresses come from DHCPv6.
    pub managed: bool,
    /// "Other": other settings come from DHCPv6.
    pub other: bool,
    /// Seconds this router may be the default route (0: it isn't one).
    pub router_lifetime: u16,
    /// Milliseconds a neighbour stays reachable after confirmation (0: unspecified).
    pub reachable_ms: u32,
    /// Milliseconds between neighbour solicitations (0: unspecified).
    pub retrans_ms: u32,
    /// The router's hardware address, if given.
    pub source_mac: Option<Mac>,
    /// The link's MTU, if given.
    pub mtu: Option<u32>,
    /// The prefixes (at most [`MAX_PREFIXES`]).
    pub prefixes: Vec<Prefix>,
    /// DNS servers (RFC 8106) and how many seconds they stay usable.
    pub dns_servers: Vec<(Ipv6Addr, u32)>,
}

/// A message that arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message<'a> {
    /// A ping or a ping's answer.
    Echo {
        /// Whether it is a reply.
        reply: bool,
        /// The pinger's identifier.
        ident: u16,
        /// The sequence number.
        seq: u16,
        /// The data.
        data: &'a [u8],
    },
    /// An error about a packet we sent.
    Error {
        /// One of the first four [`kind`]s.
        kind: u8,
        /// The code.
        code: u8,
        /// The MTU (packet too big) or pointer (parameter problem); zero otherwise.
        value: u32,
        /// As much of the offending packet as was quoted.
        quoted: &'a [u8],
    },
    /// Someone asking for routers (hosts ignore these).
    RouterSolicitation,
    /// A router announcing itself.
    RouterAdvertisement(RouterAdvertisement),
    /// "Who has `target`?" (or a check that we're still there, or, from `::`, duplicate
    /// address detection).
    NeighbourSolicitation {
        /// The address asked about.
        target: Ipv6Addr,
        /// The asker's hardware address, if it said.
        source_mac: Option<Mac>,
    },
    /// "`target` is at `target_mac`."
    NeighbourAdvertisement {
        /// The address answered for.
        target: Ipv6Addr,
        /// Its hardware address, if given.
        target_mac: Option<Mac>,
        /// Sent by a router.
        router: bool,
        /// An answer to a solicitation (else unasked, after a change).
        solicited: bool,
        /// Replace what is cached.
        override_: bool,
    },
    /// An MLD query: report the groups we're in.
    MldQuery {
        /// From a router that knows only the first version of MLD (RFC 2710).
        version1: bool,
    },
}

/// Reads an ICMPv6 message that arrived from `src` to `dst` with `hop_limit`.
pub fn parse<'a>(
    p: &'a [u8],
    src: Ipv6Addr,
    dst: Ipv6Addr,
    hop_limit: u8,
) -> Result<Message<'a>, Discard> {
    if p.len() < 4 {
        return Err(Discard::Short);
    }
    if !pseudo_v6(src, dst, protocol::ICMPV6, p.len() as u32).add_bytes(p).is_valid() {
        return Err(Discard::Checksum);
    }
    let (kind, code) = (p[0], p[1]);
    let body = &p[4..];
    match kind {
        kind::UNREACHABLE
        | kind::PACKET_TOO_BIG
        | kind::TIME_EXCEEDED
        | kind::PARAMETER_PROBLEM => {
            if body.len() < 4 + 40 + 8 {
                return Err(Discard::Short);
            }
            let value = if kind == kind::PACKET_TOO_BIG || kind == kind::PARAMETER_PROBLEM {
                be32(body, 0)
            } else {
                0
            };
            Ok(Message::Error { kind, code, value, quoted: &body[4..] })
        }
        kind::ECHO_REQUEST | kind::ECHO_REPLY => {
            if code != 0 || body.len() < 4 {
                return Err(Discard::Malformed);
            }
            Ok(Message::Echo {
                reply: kind == kind::ECHO_REPLY,
                ident: be16(body, 0),
                seq: be16(body, 2),
                data: &body[4..],
            })
        }
        kind::MLD_QUERY => {
            // RFC 3810, section 6.2: from a link-local address, with hop limit 1.
            if hop_limit != 1 || !is_link_local(src) || body.len() < 20 {
                return Err(Discard::Forbidden);
            }
            // Section 8.1: a query of exactly 24 bytes is the first version's.
            Ok(Message::MldQuery { version1: p.len() == 24 })
        }
        kind::ROUTER_SOLICITATION
        | kind::ROUTER_ADVERTISEMENT
        | kind::NEIGHBOUR_SOLICITATION
        | kind::NEIGHBOUR_ADVERTISEMENT => {
            // RFC 4861, sections 6.1 and 7.1: hop limit 255 and code 0, always.
            if hop_limit != 255 {
                return Err(Discard::Forbidden);
            }
            if code != 0 {
                return Err(Discard::Malformed);
            }
            neighbour_discovery(kind, body, src, dst)
        }
        // Redirects let any machine on the network steer our traffic; RFC 4861 lets a host
        // ignore them, and we do. Unknown informational messages (128 and above) are
        // ignored as RFC 4443 says; unknown errors would be passed up, but we have none.
        _ => Err(Discard::Unsupported),
    }
}

/// Whether `a` is a link-local unicast address (fe80::/10).
pub fn is_link_local(a: Ipv6Addr) -> bool {
    a.segments()[0] & 0xffc0 == 0xfe80
}

/// Whether `a` is the solicited-node multicast address of some address (ff02::1:ffXX:XXXX).
pub fn is_solicited_node(a: Ipv6Addr) -> bool {
    let o = a.octets();
    o[..13] == [0xff, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xff]
}

/// The solicited-node multicast address for `a` (RFC 4291, section 2.7.1): where neighbour
/// solicitations for `a` are sent.
pub fn solicited_node(a: Ipv6Addr) -> Ipv6Addr {
    let o = a.octets();
    Ipv6Addr::from([0xff, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xff, o[13], o[14], o[15]])
}

/// The checks of RFC 4861, sections 6.1 and 7.1, past the hop limit and code.
fn neighbour_discovery<'a>(
    kind: u8,
    body: &'a [u8],
    src: Ipv6Addr,
    dst: Ipv6Addr,
) -> Result<Message<'a>, Discard> {
    let fixed = match kind {
        kind::ROUTER_SOLICITATION => 4,
        kind::ROUTER_ADVERTISEMENT => 12,
        _ => 20, // solicitations and advertisements: 4 bytes and the target
    };
    if body.len() < fixed {
        return Err(Discard::Short);
    }
    let opts = Options::parse(&body[fixed..])?;
    let target = || {
        let mut a = [0; 16];
        a.copy_from_slice(&body[4..20]);
        Ipv6Addr::from(a)
    };
    match kind {
        kind::ROUTER_SOLICITATION => Ok(Message::RouterSolicitation),
        kind::ROUTER_ADVERTISEMENT => {
            // Routers speak from their link-local address (section 6.1.2).
            if !is_link_local(src) {
                return Err(Discard::Forbidden);
            }
            let mut ra = RouterAdvertisement {
                hop_limit: body[0],
                managed: body[1] & 0x80 != 0,
                other: body[1] & 0x40 != 0,
                router_lifetime: be16(body, 2),
                reachable_ms: be32(body, 4),
                retrans_ms: be32(body, 8),
                source_mac: opts.source_mac,
                mtu: None,
                prefixes: Vec::new(),
                dns_servers: Vec::new(),
            };
            for (t, data) in opts.iter() {
                match t {
                    5 if data.len() == 6 => ra.mtu = Some(be32(data, 2)),
                    3 if data.len() == 30 && ra.prefixes.len() < MAX_PREFIXES => {
                        let mut a = [0; 16];
                        a.copy_from_slice(&data[14..30]);
                        let len = data[0];
                        if len > 128 {
                            continue;
                        }
                        ra.prefixes.push(Prefix {
                            prefix: Ipv6Addr::from(a),
                            len,
                            on_link: data[1] & 0x80 != 0,
                            autonomous: data[1] & 0x40 != 0,
                            valid: be32(data, 2),
                            preferred: be32(data, 6),
                        });
                    }
                    // RDNSS: two reserved bytes, a lifetime, then whole addresses.
                    25 if data.len() >= 22 && (data.len() - 6) % 16 == 0 => {
                        let lifetime = be32(data, 2);
                        for a in data[6..].chunks_exact(16) {
                            if ra.dns_servers.len() < MAX_PREFIXES {
                                let mut b = [0; 16];
                                b.copy_from_slice(a);
                                ra.dns_servers.push((Ipv6Addr::from(b), lifetime));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Message::RouterAdvertisement(ra))
        }
        kind::NEIGHBOUR_SOLICITATION => {
            let target = target();
            if target.is_multicast() {
                return Err(Discard::Malformed);
            }
            // From `::` (duplicate address detection): only to a solicited-node address, and
            // with no hardware address (section 7.1.1).
            if src.is_unspecified() && (!is_solicited_node(dst) || opts.source_mac.is_some()) {
                return Err(Discard::Malformed);
            }
            Ok(Message::NeighbourSolicitation { target, source_mac: opts.source_mac })
        }
        _ => {
            let target = target();
            let flags = body[0];
            let solicited = flags & 0x40 != 0;
            // Section 7.1.2: never multicast targets; a solicited answer is never multicast.
            if target.is_multicast() || (dst.is_multicast() && solicited) {
                return Err(Discard::Malformed);
            }
            Ok(Message::NeighbourAdvertisement {
                target,
                target_mac: opts.target_mac,
                router: flags & 0x80 != 0,
                solicited,
                override_: flags & 0x20 != 0,
            })
        }
    }
}

/// Neighbour discovery's options: type, length in units of 8 bytes, data. Every option must
/// have a length above zero, or the whole message is dropped (RFC 4861, section 4.6).
struct Options<'a> {
    raw: &'a [u8],
    source_mac: Option<Mac>,
    target_mac: Option<Mac>,
}

impl<'a> Options<'a> {
    fn parse(raw: &'a [u8]) -> Result<Options<'a>, Discard> {
        let mut o = Options { raw, source_mac: None, target_mac: None };
        let mut rest = raw;
        while !rest.is_empty() {
            if rest.len() < 2 {
                return Err(Discard::Malformed);
            }
            let len = usize::from(rest[1]) * 8;
            if len == 0 || len > rest.len() {
                return Err(Discard::Malformed);
            }
            if (rest[0] == 1 || rest[0] == 2) && len == 8 {
                let mut m = [0; 6];
                m.copy_from_slice(&rest[2..8]);
                let mac = Mac(m);
                if mac.is_group() {
                    return Err(Discard::Martian);
                }
                if rest[0] == 1 { o.source_mac = Some(mac) } else { o.target_mac = Some(mac) }
            }
            rest = &rest[len..];
        }
        Ok(o)
    }

    /// Each option's type and data (after the type and length bytes).
    fn iter(&self) -> impl Iterator<Item = (u8, &'a [u8])> {
        let mut rest = self.raw;
        core::iter::from_fn(move || {
            if rest.len() < 2 {
                return None;
            }
            let len = usize::from(rest[1]) * 8;
            let (one, more) = rest.split_at(len);
            rest = more;
            Some((one[0], &one[2..]))
        })
    }
}

/// Appends an echo message to `out`.
pub fn write_echo(
    out: &mut Vec<u8>,
    src: Ipv6Addr,
    dst: Ipv6Addr,
    reply: bool,
    ident: u16,
    seq: u16,
    data: &[u8],
) {
    let start = out.len();
    let kind = if reply { kind::ECHO_REPLY } else { kind::ECHO_REQUEST };
    out.extend_from_slice(&[kind, 0, 0, 0]);
    out.extend_from_slice(&ident.to_be_bytes());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(data);
    finish(out, start, src, dst);
}

/// The length [`write_echo`] makes.
pub fn echo_len(data: &[u8]) -> usize {
    8 + data.len()
}

/// Appends a neighbour solicitation for `target`, with our hardware address unless sending from
/// `::` (duplicate address detection).
pub fn write_solicitation(
    out: &mut Vec<u8>,
    src: Ipv6Addr,
    dst: Ipv6Addr,
    target: Ipv6Addr,
    mac: Option<Mac>,
) {
    let start = out.len();
    out.extend_from_slice(&[kind::NEIGHBOUR_SOLICITATION, 0, 0, 0, 0, 0, 0, 0]);
    out.extend_from_slice(&target.octets());
    if let Some(m) = mac {
        out.extend_from_slice(&[1, 1]);
        out.extend_from_slice(&m.0);
    }
    finish(out, start, src, dst);
}

/// The length [`write_solicitation`] makes.
pub fn solicitation_len(mac: bool) -> usize {
    24 + if mac { 8 } else { 0 }
}

/// Appends a neighbour advertisement for `target` at `mac`.
pub fn write_advertisement(
    out: &mut Vec<u8>,
    src: Ipv6Addr,
    dst: Ipv6Addr,
    target: Ipv6Addr,
    mac: Mac,
    solicited: bool,
) {
    let start = out.len();
    // We are never a router; answers override what was cached, as for our own address.
    let flags = 0x20 | if solicited { 0x40 } else { 0 };
    out.extend_from_slice(&[kind::NEIGHBOUR_ADVERTISEMENT, 0, 0, 0, flags, 0, 0, 0]);
    out.extend_from_slice(&target.octets());
    out.extend_from_slice(&[2, 1]);
    out.extend_from_slice(&mac.0);
    finish(out, start, src, dst);
}

/// The length [`write_advertisement`] makes.
pub const ADVERTISEMENT_LEN: usize = 32;

/// Appends a router solicitation, with our hardware address unless from `::`.
pub fn write_router_solicitation(
    out: &mut Vec<u8>,
    src: Ipv6Addr,
    dst: Ipv6Addr,
    mac: Option<Mac>,
) {
    let start = out.len();
    out.extend_from_slice(&[kind::ROUTER_SOLICITATION, 0, 0, 0, 0, 0, 0, 0]);
    if let Some(m) = mac {
        out.extend_from_slice(&[1, 1]);
        out.extend_from_slice(&m.0);
    }
    finish(out, start, src, dst);
}

/// The length [`write_router_solicitation`] makes.
pub fn router_solicitation_len(mac: bool) -> usize {
    8 + if mac { 8 } else { 0 }
}

/// Appends an MLDv2 report saying we listen to every group in `groups` (RFC 3810, section 5.2:
/// each a record of type 4, "change to exclude" with no sources, meaning "all of it").
pub fn write_mld_report(out: &mut Vec<u8>, src: Ipv6Addr, groups: &[Ipv6Addr]) {
    let start = out.len();
    out.extend_from_slice(&[kind::MLD2_REPORT, 0, 0, 0, 0, 0]);
    out.extend_from_slice(&(groups.len() as u16).to_be_bytes());
    for g in groups {
        out.extend_from_slice(&[4, 0, 0, 0]);
        out.extend_from_slice(&g.octets());
    }
    finish(out, start, src, MLD_ROUTERS);
}

/// Appends an MLDv1 report that we listen to `group` (RFC 2710, section 3), which is sent to the
/// group itself. Always [`MLD1_REPORT_LEN`] bytes.
pub fn write_mld1_report(out: &mut Vec<u8>, src: Ipv6Addr, group: Ipv6Addr) {
    let start = out.len();
    out.extend_from_slice(&[kind::MLD1_REPORT, 0, 0, 0, 0, 0, 0, 0]);
    out.extend_from_slice(&group.octets());
    finish(out, start, src, group);
}

/// The length of an MLDv1 report.
pub const MLD1_REPORT_LEN: usize = 24;

/// The length [`write_mld_report`] makes.
pub fn mld_report_len(groups: usize) -> usize {
    8 + 20 * groups
}

/// Where MLDv2 reports go: all MLDv2-capable routers.
pub const MLD_ROUTERS: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0x16);

/// Appends an error about `packet` (the offending IPv6 packet), quoting as much as fits in
/// [`MAX_ERROR`] with a 40-byte header in front. `value` is the MTU or pointer.
pub fn write_error(
    out: &mut Vec<u8>,
    src: Ipv6Addr,
    dst: Ipv6Addr,
    kind: u8,
    code: u8,
    value: u32,
    packet: &[u8],
) {
    let start = out.len();
    out.extend_from_slice(&[kind, code, 0, 0]);
    out.extend_from_slice(&value.to_be_bytes());
    out.extend_from_slice(&packet[..packet.len().min(MAX_ERROR - 40 - 8)]);
    finish(out, start, src, dst);
}

/// The length [`write_error`] makes for `packet`.
pub fn error_len(packet: &[u8]) -> usize {
    8 + packet.len().min(MAX_ERROR - 40 - 8)
}

fn finish(out: &mut [u8], start: usize, src: Ipv6Addr, dst: Ipv6Addr) {
    let len = (out.len() - start) as u32;
    let c = pseudo_v6(src, dst, protocol::ICMPV6, len).add_bytes(&out[start..]).finish();
    out[start + 2..start + 4].copy_from_slice(&c.to_be_bytes());
}
