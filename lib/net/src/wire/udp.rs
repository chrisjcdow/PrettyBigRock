// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! UDP datagrams (RFC 768): single messages between programs, addressed by **port** (a number
//! naming one program's socket on a machine), with no promise they arrive, or arrive once, or
//! in order. DNS, DHCP and NTP use it.
//!
//! The header is 8 bytes: source port, destination port, length, checksum. The checksum covers
//! a pseudo-header with the IP addresses too (see [`crate::checksum`]). Over IPv4 a checksum of
//! zero means "none", which RFC 768 allows; over IPv6 it is required (RFC 8200, section 8.1),
//! so a zero there is refused.

use crate::checksum::Sum;
use crate::{Discard, be16};
use alloc::vec::Vec;

/// The header's length.
pub const HEADER: usize = 8;

/// A datagram that arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Datagram<'a> {
    /// The sender's port.
    pub src_port: u16,
    /// The port it is for.
    pub dst_port: u16,
    /// The message.
    pub payload: &'a [u8],
}

/// Reads a datagram (the IP payload). `pseudo` is the pseudo-header's sum for the IP packet's
/// addresses with the UDP length the IP layer gave; `ipv6` says which rules apply.
pub fn parse(p: &[u8], pseudo: Sum, ipv6: bool) -> Result<Datagram<'_>, Discard> {
    if p.len() < HEADER {
        return Err(Discard::Short);
    }
    let len = usize::from(be16(p, 4));
    // The length must cover the header and agree with what IP carried.
    if len < HEADER || len != p.len() {
        return Err(if len > p.len() { Discard::Short } else { Discard::Malformed });
    }
    let checksum = be16(p, 6);
    if checksum == 0 {
        if ipv6 {
            return Err(Discard::Checksum);
        }
    } else if !pseudo.add_bytes(p).is_valid() {
        return Err(Discard::Checksum);
    }
    let dst_port = be16(p, 2);
    if dst_port == 0 {
        return Err(Discard::Malformed);
    }
    Ok(Datagram { src_port: be16(p, 0), dst_port, payload: &p[HEADER..] })
}

/// Appends a datagram to `out`. `pseudo` is the pseudo-header's sum for its addresses and its
/// length (`HEADER + payload.len()`).
pub fn write(out: &mut Vec<u8>, src_port: u16, dst_port: u16, payload: &[u8], pseudo: Sum) {
    let start = out.len();
    out.extend_from_slice(&src_port.to_be_bytes());
    out.extend_from_slice(&dst_port.to_be_bytes());
    out.extend_from_slice(&((HEADER + payload.len()) as u16).to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(payload);
    let mut c = pseudo.add_bytes(&out[start..]).finish();
    // Zero would mean "no checksum"; the same sum written as all ones (RFC 768).
    if c == 0 {
        c = 0xffff;
    }
    out[start + 6..start + 8].copy_from_slice(&c.to_be_bytes());
}
