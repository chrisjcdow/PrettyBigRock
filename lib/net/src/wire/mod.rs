// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Each protocol's packet format: reading one that arrived (`parse`, which checks everything the
//! RFC requires and refuses the rest with a [`Discard`](crate::Discard)) and writing one to send.
//!
//! Parsing never copies: a parsed packet borrows the bytes it came in, and its payload is a
//! slice of them. Writing appends to a `Vec<u8>`, outermost header first, so a frame is built
//! in one buffer.

pub mod arp;
pub mod dhcp;
pub mod dns;
pub mod ethernet;
pub mod icmp;
pub mod icmpv6;
pub mod ipv4;
pub mod ipv6;
pub mod ntp;
pub mod nts;
pub mod tcp;
pub mod udp;

/// IP's protocol numbers (IPv4's "protocol", IPv6's "next header"): what the payload is.
pub mod protocol {
    /// IPv6's hop-by-hop options header.
    pub const HOP_BY_HOP: u8 = 0;
    /// ICMP for IPv4.
    pub const ICMP: u8 = 1;
    /// TCP.
    pub const TCP: u8 = 6;
    /// UDP.
    pub const UDP: u8 = 17;
    /// IPv6's routing header.
    pub const ROUTING: u8 = 43;
    /// IPv6's fragment header.
    pub const FRAGMENT: u8 = 44;
    /// ICMPv6.
    pub const ICMPV6: u8 = 58;
    /// Nothing follows (IPv6).
    pub const NO_NEXT: u8 = 59;
    /// IPv6's destination options header.
    pub const DEST_OPTIONS: u8 = 60;
}
