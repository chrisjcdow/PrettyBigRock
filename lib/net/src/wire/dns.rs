// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! DNS messages (RFC 1035, with EDNS of RFC 6891): the questions a resolver asks and the
//! answers servers give.
//!
//! A message is a 12-byte header (an ID, flags, and how many records each section holds), the
//! question, and three sections of *resource records*: answers, authority (who is responsible
//! for the name, used for "no such name"), and additional. A record is an owner name, a type
//! (A for an IPv4 address, AAAA for IPv6, CNAME for "this name is an alias of that one", SOA
//! for the zone's details), a class, a lifetime in seconds (TTL) and its data.
//!
//! Names are labels of up to 63 bytes, at most 255 bytes in all. To save room a name may end in
//! a **pointer** to a name earlier in the message. Pointers are where DNS parsers go wrong, so
//! here every pointer must point strictly backwards (which makes loops impossible) and a name
//! may follow at most [`MAX_POINTERS`] of them.
//!
//! Names are compared without regard to ASCII case (RFC 4343), as DNS requires.

use crate::{Discard, Ipv4Addr, Ipv6Addr, be16, be32};
use alloc::vec::Vec;

/// Record types.
pub mod kind {
    /// An IPv4 address.
    pub const A: u16 = 1;
    /// An alias.
    pub const CNAME: u16 = 5;
    /// The start of a zone of authority.
    pub const SOA: u16 = 6;
    /// An IPv6 address.
    pub const AAAA: u16 = 28;
    /// EDNS's pseudo-record (RFC 6891).
    pub const OPT: u16 = 41;
}

/// Response codes.
pub mod rcode {
    /// No error.
    pub const OK: u8 = 0;
    /// The server couldn't read the question.
    pub const FORMERR: u8 = 1;
    /// The server failed.
    pub const SERVFAIL: u8 = 2;
    /// No such name.
    pub const NXDOMAIN: u8 = 3;
    /// The server doesn't do what was asked.
    pub const NOTIMP: u8 = 4;
    /// The server refuses to answer.
    pub const REFUSED: u8 = 5;
}

/// The longest name, in its wire form.
pub const MAX_NAME: usize = 255;
/// The most compression pointers one name may follow.
pub const MAX_POINTERS: usize = 32;
/// The most records read from one message (the rest are ignored).
pub const MAX_RECORDS: usize = 64;
/// The UDP size we offer with EDNS: what fits any path without fragments (the 2020 "DNS flag
/// day" value).
pub const EDNS_SIZE: u16 = 1232;

/// A domain name in its wire form (length-prefixed labels, ending with the empty label),
/// lower-cased.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Name(Vec<u8>);

impl Name {
    /// The name for `text` ("www.example.com", with or without the final dot), or `None` if
    /// it isn't a valid name: empty labels, labels over 63 bytes, over 253 characters, or bytes
    /// other than letters, digits, hyphens and underscores (internationalised names come
    /// through IDNA later).
    pub fn parse(text: &str) -> Option<Name> {
        let text = text.strip_suffix('.').unwrap_or(text);
        if text.is_empty() || text.len() > 253 {
            return None;
        }
        let mut out = Vec::with_capacity(text.len() + 2);
        for label in text.split('.') {
            let ok = !label.is_empty()
                && label.len() <= 63
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
            if !ok {
                return None;
            }
            out.push(label.len() as u8);
            out.extend(label.bytes().map(|b| b.to_ascii_lowercase()));
        }
        out.push(0);
        Some(Name(out))
    }

    /// The wire form.
    pub fn wire(&self) -> &[u8] {
        &self.0
    }

    /// The name as text, without the final dot.
    pub fn to_text(&self) -> alloc::string::String {
        let mut s = alloc::string::String::new();
        let mut at = 0;
        while let Some(&len) = self.0.get(at) {
            if len == 0 {
                break;
            }
            if !s.is_empty() {
                s.push('.');
            }
            for &b in &self.0[at + 1..at + 1 + usize::from(len)] {
                s.push(if b.is_ascii_graphic() { b as char } else { '?' });
            }
            at += 1 + usize::from(len);
        }
        s
    }

    /// Whether this name is `zone` or under it.
    pub fn is_under(&self, zone: &Name) -> bool {
        self.0.ends_with(&zone.0) && {
            // On a label boundary: walk the labels to the suffix's start.
            let start = self.0.len() - zone.0.len();
            let mut at = 0;
            while at < start {
                at += 1 + usize::from(self.0[at]);
            }
            at == start
        }
    }
}

/// Reads the name at `at` in message `m`: answers it and where the bytes after it start.
fn read_name(m: &[u8], at: usize) -> Result<(Name, usize), Discard> {
    let mut out = Vec::new();
    let mut pos = at;
    let mut after = None;
    let mut pointers = 0;
    loop {
        let len = *m.get(pos).ok_or(Discard::Short)?;
        match len >> 6 {
            0 => {
                let len = usize::from(len);
                if len == 0 {
                    out.push(0);
                    break;
                }
                let label = m.get(pos + 1..pos + 1 + len).ok_or(Discard::Short)?;
                out.push(len as u8);
                out.extend(label.iter().map(|b| b.to_ascii_lowercase()));
                if out.len() + 1 > MAX_NAME {
                    return Err(Discard::Malformed);
                }
                pos += 1 + len;
            }
            3 => {
                let target =
                    usize::from(be16(m.get(pos..pos + 2).ok_or(Discard::Short)?, 0) & 0x3fff);
                // Strictly backwards: no loops, and no reading ahead into what isn't parsed.
                if target >= pos || pointers == MAX_POINTERS {
                    return Err(Discard::Malformed);
                }
                pointers += 1;
                after.get_or_insert(pos + 2);
                pos = target;
            }
            _ => return Err(Discard::Unsupported), // the old extended label types
        }
    }
    Ok((Name(out), after.unwrap_or(pos + 1)))
}

/// A record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Whose it is.
    pub name: Name,
    /// Its type.
    pub kind: u16,
    /// Its lifetime in seconds.
    pub ttl: u32,
    /// What it says.
    pub data: Data,
}

/// A record's data, for the types used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Data {
    /// An IPv4 address.
    A(Ipv4Addr),
    /// An IPv6 address.
    Aaaa(Ipv6Addr),
    /// The name this one is an alias of.
    Cname(Name),
    /// A zone's SOA: its MINIMUM field, the lifetime of "no such name" (RFC 2308).
    Soa {
        /// The MINIMUM field.
        minimum: u32,
    },
    /// Some other type, ignored.
    Other,
}

/// A message from a server, checked as far as the format goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    /// The ID it answers.
    pub id: u16,
    /// The response code.
    pub rcode: u8,
    /// "Truncated": the answer didn't fit; ask again over TCP.
    pub truncated: bool,
    /// The question, as the server repeated it.
    pub question: (Name, u16),
    /// The answer section.
    pub answers: Vec<Record>,
    /// The authority section.
    pub authority: Vec<Record>,
}

/// Whether `m` is a server's answer to question `id` that says only that it can't be read, without
/// repeating the question, as a server that can't read it may (RFC 1035, section 4.1.1).
pub fn is_bare_refusal(m: &[u8], id: u16) -> bool {
    if m.len() < 12 || be16(m, 0) != id {
        return false;
    }
    let flags = be16(m, 2);
    let code = (flags & 0xf) as u8;
    flags & 0x8000 != 0 && be16(m, 4) == 0 && matches!(code, rcode::FORMERR | rcode::NOTIMP)
}

/// Reads a server's response.
pub fn parse(m: &[u8]) -> Result<Response, Discard> {
    if m.len() < 12 {
        return Err(Discard::Short);
    }
    let flags = be16(m, 2);
    // A response (QR set) to a standard query (opcode 0).
    if flags & 0x8000 == 0 || (flags >> 11) & 0xf != 0 {
        return Err(Discard::Malformed);
    }
    let (qd, an, ns) = (be16(m, 4), usize::from(be16(m, 6)), usize::from(be16(m, 8)));
    let truncated = flags & 0x0200 != 0;
    if qd != 1 {
        return Err(Discard::Malformed);
    }
    let (qname, mut at) = read_name(m, 12)?;
    let q = m.get(at..at + 4).ok_or(Discard::Short)?;
    let question = (qname, be16(q, 0));
    if be16(q, 2) != 1 {
        return Err(Discard::Unsupported); // only class IN
    }
    at += 4;
    let mut answers = Vec::new();
    let mut authority = Vec::new();
    for i in 0..(an + ns).min(MAX_RECORDS) {
        // A truncated message may stop part-way: keep what was complete.
        let r = match read_record(m, at) {
            Ok(r) => r,
            Err(_) if truncated => break,
            Err(e) => return Err(e),
        };
        at = r.1;
        if i < an { answers.push(r.0) } else { authority.push(r.0) }
    }
    Ok(Response {
        id: be16(m, 0),
        rcode: (flags & 0xf) as u8,
        truncated,
        question,
        answers,
        authority,
    })
}

fn read_record(m: &[u8], at: usize) -> Result<(Record, usize), Discard> {
    let (name, at) = read_name(m, at)?;
    let h = m.get(at..at + 10).ok_or(Discard::Short)?;
    let (kind, class, ttl, len) = (be16(h, 0), be16(h, 2), be32(h, 4), usize::from(be16(h, 8)));
    let start = at + 10;
    let data = m.get(start..start + len).ok_or(Discard::Short)?;
    // A TTL with the top bit set is treated as zero (RFC 2181, section 8).
    let ttl = if ttl & 0x8000_0000 != 0 { 0 } else { ttl };
    let data = match (kind, class) {
        (kind::A, 1) if len == 4 => Data::A(Ipv4Addr::new(data[0], data[1], data[2], data[3])),
        (kind::AAAA, 1) if len == 16 => {
            let mut a = [0; 16];
            a.copy_from_slice(data);
            Data::Aaaa(Ipv6Addr::from(a))
        }
        (kind::CNAME, 1) => {
            let (target, end) = read_name(m, start)?;
            if end != start + len {
                return Err(Discard::Malformed);
            }
            Data::Cname(target)
        }
        (kind::SOA, 1) => {
            let (_, a) = read_name(m, start)?;
            let (_, b) = read_name(m, a)?;
            if b + 20 != start + len {
                return Err(Discard::Malformed);
            }
            Data::Soa { minimum: be32(m, b + 16) }
        }
        (kind::A | kind::AAAA, 1) => return Err(Discard::Malformed),
        _ => Data::Other,
    };
    Ok((Record { name, kind, ttl, data }, start + len))
}

/// Appends a query for `name` of type `kind` with `id`, asking for recursion and, with `edns`,
/// offering EDNS with [`EDNS_SIZE`] (RFC 6891).
pub fn write_query(out: &mut Vec<u8>, id: u16, name: &Name, kind: u16, edns: bool) {
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&[0x01, 0x00]); // recursion desired
    // One question and, with EDNS, one additional record (OPT).
    out.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, u8::from(edns)]);
    out.extend_from_slice(name.wire());
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&[0, 1]); // class IN
    if !edns {
        return;
    }
    // OPT: the root name, type 41, our UDP size as its class, no extended flags, no data.
    out.push(0);
    out.extend_from_slice(&kind::OPT.to_be_bytes());
    out.extend_from_slice(&EDNS_SIZE.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
}
