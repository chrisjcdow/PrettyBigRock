// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! ARP, the Address Resolution Protocol (RFC 826): how a machine finds the hardware address
//! that goes with an IPv4 address on its own network. It broadcasts "who has 192.168.1.7?"
//! (a request) and the owner answers with its hardware address (a reply). RFC 5227 uses the
//! same messages to check nobody else already has an address ("probes" and "announcements").
//!
//! Only Ethernet hardware addresses and IPv4 addresses are taken.

use crate::{Discard, Ipv4Addr, Mac, be16};
use alloc::vec::Vec;

/// An ARP message's length for Ethernet and IPv4.
pub const LEN: usize = 28;

/// "Who has `target_ip`?"
pub const REQUEST: u16 = 1;
/// "`sender_ip` is at `sender_mac`."
pub const REPLY: u16 = 2;

/// An ARP message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arp {
    /// [`REQUEST`] or [`REPLY`].
    pub op: u16,
    /// The sender's hardware address.
    pub sender_mac: Mac,
    /// The sender's IPv4 address (0.0.0.0 in a probe, RFC 5227).
    pub sender_ip: Ipv4Addr,
    /// The target's hardware address (zero, unused, in a request).
    pub target_mac: Mac,
    /// The address asked about, or answered to.
    pub target_ip: Ipv4Addr,
}

/// Reads an ARP message (perhaps followed by Ethernet's padding).
pub fn parse(p: &[u8]) -> Result<Arp, Discard> {
    if p.len() < LEN {
        return Err(Discard::Short);
    }
    // Hardware type 1 (Ethernet), protocol type IPv4, address lengths 6 and 4.
    if be16(p, 0) != 1 || be16(p, 2) != 0x0800 || p[4] != 6 || p[5] != 4 {
        return Err(Discard::Unsupported);
    }
    let op = be16(p, 6);
    if op != REQUEST && op != REPLY {
        return Err(Discard::Unsupported);
    }
    let mac = |at: usize| {
        let mut m = [0; 6];
        m.copy_from_slice(&p[at..at + 6]);
        Mac(m)
    };
    let ip = |at: usize| Ipv4Addr::new(p[at], p[at + 1], p[at + 2], p[at + 3]);
    let a =
        Arp { op, sender_mac: mac(8), sender_ip: ip(14), target_mac: mac(18), target_ip: ip(24) };
    if a.sender_mac.is_group() {
        return Err(Discard::Martian);
    }
    Ok(a)
}

/// Appends `a` to `out` (after an Ethernet header of type ARP).
pub fn write(out: &mut Vec<u8>, a: &Arp) {
    out.extend_from_slice(&[0, 1, 0x08, 0x00, 6, 4]);
    out.extend_from_slice(&a.op.to_be_bytes());
    out.extend_from_slice(&a.sender_mac.0);
    out.extend_from_slice(&a.sender_ip.octets());
    out.extend_from_slice(&a.target_mac.0);
    out.extend_from_slice(&a.target_ip.octets());
}
