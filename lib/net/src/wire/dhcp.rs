// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! DHCP messages (RFC 2131, with the options of RFC 2132): how a machine joining a network asks
//! for an IPv4 address and is told its router, its DNS servers and how long it may keep the
//! address (its **lease**).
//!
//! A message is BOOTP's fixed 236 bytes (RFC 951: the operation, the transaction ID, the
//! addresses, the client's hardware address and two old fields for a server name and a boot
//! file), a "magic cookie", then options: a code, a length and data each. Options may be split
//! into pieces with the same code, joined in order (RFC 3396), and a server short of room may
//! put more in the two old fields, saying so with option 52 ("overload").
//!
//! The client is the only side written: it sends DISCOVER, REQUEST, DECLINE and RELEASE, and
//! reads OFFER, ACK and NAK.

use crate::{Discard, Ipv4Addr, Mac, be16, be32};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// The client's port.
pub const CLIENT_PORT: u16 = 68;
/// The server's port.
pub const SERVER_PORT: u16 = 67;

/// The fixed part's length, before the magic cookie.
const FIXED: usize = 236;
/// The magic cookie: the bytes 99, 130, 83, 99 (RFC 2131, section 3).
const COOKIE: [u8; 4] = [99, 130, 83, 99];

/// Message types (option 53).
pub mod kind {
    /// Client: "any servers?"
    pub const DISCOVER: u8 = 1;
    /// Server: "you may have this address."
    pub const OFFER: u8 = 2;
    /// Client: "I'll take that one" (or "may I keep mine?").
    pub const REQUEST: u8 = 3;
    /// Client: "that address is in use by someone else."
    pub const DECLINE: u8 = 4;
    /// Server: "yes, it's yours."
    pub const ACK: u8 = 5;
    /// Server: "no."
    pub const NAK: u8 = 6;
    /// Client: "I'm done with it."
    pub const RELEASE: u8 = 7;
}

/// Option codes used here.
pub mod option {
    /// The subnet mask.
    pub const SUBNET_MASK: u8 = 1;
    /// Routers.
    pub const ROUTER: u8 = 3;
    /// DNS servers.
    pub const DNS: u8 = 6;
    /// The domain name.
    pub const DOMAIN: u8 = 15;
    /// The link's MTU.
    pub const MTU: u8 = 26;
    /// NTP servers.
    pub const NTP: u8 = 42;
    /// The address asked for.
    pub const REQUESTED_ADDRESS: u8 = 50;
    /// The lease's length, in seconds.
    pub const LEASE: u8 = 51;
    /// Options continue in the `file` (1), `sname` (2) or both (3) fields.
    pub const OVERLOAD: u8 = 52;
    /// The message type.
    pub const MESSAGE_TYPE: u8 = 53;
    /// Which server is speaking (or being answered).
    pub const SERVER_ID: u8 = 54;
    /// The options the client would like.
    pub const PARAMETERS: u8 = 55;
    /// When to renew (T1), in seconds.
    pub const RENEWAL: u8 = 58;
    /// When to rebind (T2), in seconds.
    pub const REBINDING: u8 = 59;
    /// The client's identifier.
    pub const CLIENT_ID: u8 = 61;
    /// Routes, classless (RFC 3442); when given, option 3 is ignored.
    pub const CLASSLESS_ROUTES: u8 = 121;
}

/// The most DNS or NTP servers kept from one message.
pub const MAX_SERVERS: usize = 4;

/// A message from a server, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    /// [`kind::OFFER`], [`kind::ACK`] or [`kind::NAK`].
    pub kind: u8,
    /// The transaction ID it answers.
    pub xid: u32,
    /// The address offered or given.
    pub yiaddr: Ipv4Addr,
    /// The server.
    pub server: Option<Ipv4Addr>,
    /// The subnet mask, as a prefix length.
    pub prefix_len: Option<u8>,
    /// The default router (from option 121's default route if given, else option 3's first).
    pub router: Option<Ipv4Addr>,
    /// DNS servers.
    pub dns: Vec<Ipv4Addr>,
    /// NTP servers.
    pub ntp: Vec<Ipv4Addr>,
    /// The lease, in seconds (`u32::MAX`: for ever).
    pub lease: Option<u32>,
    /// T1, in seconds.
    pub renewal: Option<u32>,
    /// T2, in seconds.
    pub rebinding: Option<u32>,
    /// The link's MTU.
    pub mtu: Option<u16>,
    /// The domain name, if it is printable ASCII.
    pub domain: Option<alloc::string::String>,
}

/// Reads a server's message to the client with hardware address `mac`.
pub fn parse(p: &[u8], mac: Mac) -> Result<Reply, Discard> {
    if p.len() < FIXED + 4 {
        return Err(Discard::Short);
    }
    // A BOOTREPLY for Ethernet, to us.
    if p[0] != 2 || p[1] != 1 || p[2] != 6 {
        return Err(Discard::Malformed);
    }
    if p[28..34] != mac.0 {
        return Err(Discard::NotForUs);
    }
    if p[FIXED..FIXED + 4] != COOKIE {
        return Err(Discard::Malformed);
    }
    let opts = options(p)?;
    let one = |code: u8| opts.get(&code).map(Vec::as_slice);
    let kind = match one(option::MESSAGE_TYPE) {
        Some([k]) if matches!(*k, kind::OFFER | kind::ACK | kind::NAK) => *k,
        _ => return Err(Discard::Unsupported),
    };
    let addr = |b: &[u8]| Ipv4Addr::new(b[0], b[1], b[2], b[3]);
    let addrs = |code: u8| -> Vec<Ipv4Addr> {
        match one(code) {
            Some(b) if !b.is_empty() && b.len() % 4 == 0 => {
                b.chunks_exact(4).map(addr).filter(|a| is_unicast(*a)).take(MAX_SERVERS).collect()
            }
            _ => Vec::new(),
        }
    };
    let seconds = |code: u8| match one(code) {
        Some(b) if b.len() == 4 => Some(be32(b, 0)),
        _ => None,
    };
    let prefix_len = match one(option::SUBNET_MASK) {
        Some(b) if b.len() == 4 => {
            let m = be32(b, 0);
            // Only a contiguous mask (ones then zeros) means anything.
            if m.leading_ones() + m.trailing_zeros() == 32 {
                Some(m.leading_ones() as u8)
            } else {
                return Err(Discard::Malformed);
            }
        }
        Some(_) => return Err(Discard::Malformed),
        None => None,
    };
    // RFC 3442: when classless routes are given, the router option must be ignored.
    let router = match one(option::CLASSLESS_ROUTES) {
        Some(b) => default_route(b)?,
        None => addrs(option::ROUTER).first().copied(),
    };
    let domain = one(option::DOMAIN).and_then(|b| {
        let b = b.strip_suffix(&[0]).unwrap_or(b);
        let ok = !b.is_empty() && b.len() <= 253 && b.iter().all(|c| c.is_ascii_graphic());
        ok.then(|| alloc::string::String::from_utf8_lossy(b).into_owned())
    });
    Ok(Reply {
        kind,
        xid: be32(p, 4),
        yiaddr: addr(&p[16..20]),
        server: one(option::SERVER_ID).filter(|b| b.len() == 4).map(addr),
        prefix_len,
        router,
        dns: addrs(option::DNS),
        ntp: addrs(option::NTP),
        lease: seconds(option::LEASE),
        renewal: seconds(option::RENEWAL),
        rebinding: seconds(option::REBINDING),
        mtu: one(option::MTU).filter(|b| b.len() == 2).map(|b| be16(b, 0)),
        domain,
    })
}

/// Whether `a` could be a machine's own address.
pub fn is_unicast(a: Ipv4Addr) -> bool {
    !(a.is_unspecified()
        || a.is_broadcast()
        || a.is_multicast()
        || a.is_loopback()
        || a.octets()[0] >= 240
        || a.octets()[0] == 0)
}

/// Gathers the options: from the options field, then (if option 52 says so) the `file` and
/// `sname` fields, pieces with the same code joined (RFC 3396).
fn options(p: &[u8]) -> Result<BTreeMap<u8, Vec<u8>>, Discard> {
    let mut map = BTreeMap::new();
    walk(&p[FIXED + 4..], &mut map)?;
    match map.get(&option::OVERLOAD).map(Vec::as_slice) {
        None => {}
        Some([1]) => walk(&p[108..236], &mut map)?,
        Some([2]) => walk(&p[44..108], &mut map)?,
        Some([3]) => {
            walk(&p[108..236], &mut map)?;
            walk(&p[44..108], &mut map)?;
        }
        Some(_) => return Err(Discard::Malformed),
    }
    Ok(map)
}

fn walk(mut o: &[u8], map: &mut BTreeMap<u8, Vec<u8>>) -> Result<(), Discard> {
    while let [code, rest @ ..] = o {
        match code {
            0 => o = rest,
            255 => return Ok(()),
            _ => {
                let len = usize::from(*rest.first().ok_or(Discard::Malformed)?);
                if rest.len() < 1 + len {
                    return Err(Discard::Malformed);
                }
                let data = &rest[1..1 + len];
                let v: &mut Vec<u8> = map.entry(*code).or_default();
                // A message is at most a datagram, so joining can't grow without bound.
                v.extend_from_slice(data);
                o = &rest[1 + len..];
            }
        }
    }
    // Running off the end without the end option is tolerated, as servers differ.
    Ok(())
}

/// The default route from option 121: entries of a prefix length, the prefix's significant
/// bytes, and a router. Only the default route (length 0) is used; a malformed list refuses
/// the message.
fn default_route(mut b: &[u8]) -> Result<Option<Ipv4Addr>, Discard> {
    let mut router = None;
    while let [len, rest @ ..] = b {
        if *len > 32 {
            return Err(Discard::Malformed);
        }
        let bytes = usize::from(*len).div_ceil(8);
        if rest.len() < bytes + 4 {
            return Err(Discard::Malformed);
        }
        let r = &rest[bytes..bytes + 4];
        if *len == 0 && router.is_none() {
            let a = Ipv4Addr::new(r[0], r[1], r[2], r[3]);
            if is_unicast(a) {
                router = Some(a);
            }
        }
        b = &rest[bytes + 4..];
    }
    Ok(router)
}

/// A message from the client.
#[derive(Clone, Copy, Debug)]
pub struct Request {
    /// [`kind::DISCOVER`], [`kind::REQUEST`], [`kind::DECLINE`] or [`kind::RELEASE`].
    pub kind: u8,
    /// The transaction ID.
    pub xid: u32,
    /// Our hardware address.
    pub mac: Mac,
    /// Our current address, when renewing, rebinding or releasing (else 0.0.0.0).
    pub ciaddr: Ipv4Addr,
    /// The address asked for (when choosing an offer, or declining one).
    pub requested: Option<Ipv4Addr>,
    /// The server being answered (when choosing an offer, declining, releasing).
    pub server: Option<Ipv4Addr>,
}

/// The options this client asks for: only those it uses (RFC 7844, section 3.7, asks for a
/// short, common list, which says little about the machine).
const PARAMETERS: [u8; 7] = [
    option::SUBNET_MASK,
    option::ROUTER,
    option::DNS,
    option::DOMAIN,
    option::MTU,
    option::NTP,
    option::CLASSLESS_ROUTES,
];

/// Appends a client message to `out`. Following RFC 7844's anonymity profile, it carries no
/// host name, vendor or anything else about the machine or its user: only the message type, the
/// hardware address as client identifier (section 3.5), what is being asked for, and the list
/// of wanted options (left out of DECLINE and RELEASE, which RFC 2131 says carry none).
pub fn write(out: &mut Vec<u8>, r: &Request) {
    let start = out.len();
    out.extend_from_slice(&[1, 1, 6, 0]);
    out.extend_from_slice(&r.xid.to_be_bytes());
    out.extend_from_slice(&[0; 4]); // seconds and flags: RFC 7844 leaves both zero
    out.extend_from_slice(&r.ciaddr.octets());
    out.extend_from_slice(&[0; 12]); // yiaddr, siaddr, giaddr
    out.extend_from_slice(&r.mac.0);
    out.resize(start + FIXED, 0);
    out.extend_from_slice(&COOKIE);
    out.extend_from_slice(&[option::MESSAGE_TYPE, 1, r.kind]);
    out.extend_from_slice(&[option::CLIENT_ID, 7, 1]);
    out.extend_from_slice(&r.mac.0);
    if let Some(a) = r.requested {
        out.extend_from_slice(&[option::REQUESTED_ADDRESS, 4]);
        out.extend_from_slice(&a.octets());
    }
    if let Some(s) = r.server {
        out.extend_from_slice(&[option::SERVER_ID, 4]);
        out.extend_from_slice(&s.octets());
    }
    if matches!(r.kind, kind::DISCOVER | kind::REQUEST) {
        out.extend_from_slice(&[option::PARAMETERS, PARAMETERS.len() as u8]);
        out.extend_from_slice(&PARAMETERS);
    }
    out.push(255);
    // Some old servers ignore messages shorter than BOOTP's 300 bytes.
    if out.len() - start < 300 {
        out.resize(start + 300, 0);
    }
}

/// A server's message, for tests here and in the stack: the fixed part, the cookie, `options`
/// (already encoded) and the end.
#[cfg(test)]
pub fn write_reply(out: &mut Vec<u8>, xid: u32, mac: Mac, yiaddr: Ipv4Addr, options: &[u8]) {
    let start = out.len();
    out.extend_from_slice(&[2, 1, 6, 0]);
    out.extend_from_slice(&xid.to_be_bytes());
    out.extend_from_slice(&[0; 8]);
    out.extend_from_slice(&yiaddr.octets());
    out.extend_from_slice(&[0; 8]);
    out.extend_from_slice(&mac.0);
    out.resize(start + FIXED, 0);
    out.extend_from_slice(&COOKIE);
    out.extend_from_slice(options);
    out.push(255);
}
