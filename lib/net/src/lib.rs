// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The network protocols (docs/design/0038-network-stack.md): what turns the frames a network
//! card moves (note 0037) into addresses, names, connections and the time.
//!
//! **No I/O** ("sans-I/O", decision 1). This library never touches a device, a clock or a
//! capability. It is handed each frame that arrives and the time, and answers with frames to
//! send and events; the network service (`services/net`) does the moving. So the whole stack
//! runs on the host in tests, deterministically, two copies joined by a simulated wire that
//! loses and reorders packets, and under the fuzzer, at millions of packets a second.
//!
//! **Every byte that arrives is hostile** until checked (decision 2). The parsers in [`wire`]
//! follow the RFCs strictly: anything malformed is refused with a [`Discard`] reason, which the
//! stack counts, and never guessed at. Accepting broken input "to be helpful" is how most
//! network attacks begin (RFC 9413).
//!
//! The layers, from the wire up (a packet of one layer is the payload of the one below):
//! - **Ethernet** frames carry a packet from one card to another on the same network, addressed
//!   by the cards' hardware (MAC) addresses.
//! - **IP** (versions 4 and 6) carries a packet across networks, addressed by IP address;
//!   **ARP** (IPv4) and **neighbour discovery** (IPv6) find the hardware address for an IP
//!   address on the same network.
//! - **ICMP** carries errors and pings for IP.
//! - **UDP** carries single messages between programs (ports); **TCP** carries a reliable,
//!   ordered stream of bytes, resending what is lost.
//!
//! `no_std`: the library runs inside PrettyBigRock's own programs, which have no standard
//! library, only `core` and `alloc` (for `Vec` and the like). Tests run with the standard
//! library on the host.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod checksum;
pub mod dns;
pub mod ntp;
pub mod nts;
pub mod rng;
pub mod stack;
pub mod time;
pub mod timekeeper;
pub mod wire;

pub use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Why an arriving packet was refused. The stack counts each reason (`pbr.sysinfo` shows them),
/// so a flood of one kind of bad packet can be seen without logging every packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Discard {
    /// Shorter than its own headers say, or than any packet of its kind can be.
    Short,
    /// The checksum doesn't match.
    Checksum,
    /// A field holds a value the RFC forbids, or lengths that don't add up.
    Malformed,
    /// Well formed, but something this stack doesn't take (a VLAN tag, an unknown protocol,
    /// an option that must not be ignored).
    Unsupported,
    /// Refused on purpose for safety, though well formed: source routing, a type 0 routing
    /// header, a neighbour discovery message from beyond the local network.
    Forbidden,
    /// Not addressed to this machine.
    NotForUs,
    /// From an address no real machine sends from (a multicast or broadcast source, or this
    /// machine's own address arriving from outside).
    Martian,
    /// A limit was reached (note 0038, section 7): the packet would need more memory than
    /// allowed.
    Limit,
}

impl Discard {
    /// Every reason, in order, for counters indexed by `reason as usize`.
    pub const ALL: [Discard; 8] = [
        Discard::Short,
        Discard::Checksum,
        Discard::Malformed,
        Discard::Unsupported,
        Discard::Forbidden,
        Discard::NotForUs,
        Discard::Martian,
        Discard::Limit,
    ];

    /// A short name for logs and `pbr.sysinfo`.
    pub fn name(self) -> &'static str {
        match self {
            Discard::Short => "short",
            Discard::Checksum => "checksum",
            Discard::Malformed => "malformed",
            Discard::Unsupported => "unsupported",
            Discard::Forbidden => "forbidden",
            Discard::NotForUs => "not for us",
            Discard::Martian => "martian",
            Discard::Limit => "limit",
        }
    }
}

/// A card's hardware address (its MAC address): six bytes, fixed at the factory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Mac(pub [u8; 6]);

impl Mac {
    /// The broadcast address, which every card on the network receives.
    pub const BROADCAST: Mac = Mac([0xff; 6]);

    /// Whether frames to this address go to a group of cards (multicast or broadcast): the
    /// lowest bit of the first byte says so.
    pub fn is_group(self) -> bool {
        self.0[0] & 1 != 0
    }

    /// The Ethernet address IPv6 multicast to `ip` is sent to: 33:33 and its last four bytes
    /// (RFC 2464, section 7).
    pub fn for_ipv6_multicast(ip: Ipv6Addr) -> Mac {
        let o = ip.octets();
        Mac([0x33, 0x33, o[12], o[13], o[14], o[15]])
    }

    /// The Ethernet address IPv4 multicast to `ip` is sent to: 01:00:5e and its low 23 bits
    /// (RFC 1112, section 6.4).
    pub fn for_ipv4_multicast(ip: Ipv4Addr) -> Mac {
        let o = ip.octets();
        Mac([0x01, 0x00, 0x5e, o[1] & 0x7f, o[2], o[3]])
    }
}

impl core::fmt::Display for Mac {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let m = self.0;
        write!(f, "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
    }
}

/// Reads a big-endian ("network order") `u16` at `at`. Network protocols put the most
/// significant byte first; callers have checked the length.
fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

/// Reads a big-endian `u32` at `at`.
fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

#[cfg(test)]
mod tests;
