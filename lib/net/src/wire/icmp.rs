// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! ICMP for IPv4 (RFC 792, with RFC 1122's rules for hosts): echo requests and replies (ping),
//! and the error messages routers and hosts send back about a packet: "destination
//! unreachable", "time exceeded", "parameter problem". An error quotes the start of the packet
//! that caused it, so the stack can tell which connection it concerns.
//!
//! The rest of ICMPv4's old types (timestamps, information requests, redirects, source quench)
//! are refused: hosts don't need them, and redirects in particular let anyone on the network
//! reroute a machine's traffic.

use crate::checksum::Sum;
use crate::{Discard, Ipv4Addr, be16, be32};
use alloc::vec::Vec;

/// Message types.
pub mod kind {
    /// Echo reply.
    pub const ECHO_REPLY: u8 = 0;
    /// Destination unreachable.
    pub const UNREACHABLE: u8 = 3;
    /// Echo request.
    pub const ECHO_REQUEST: u8 = 8;
    /// Time exceeded.
    pub const TIME_EXCEEDED: u8 = 11;
    /// Parameter problem.
    pub const PARAMETER_PROBLEM: u8 = 12;
}

/// Codes of "destination unreachable".
pub mod unreachable {
    /// The network can't be reached.
    pub const NET: u8 = 0;
    /// The host can't be reached.
    pub const HOST: u8 = 1;
    /// The protocol isn't spoken there.
    pub const PROTOCOL: u8 = 2;
    /// Nothing listens on the port.
    pub const PORT: u8 = 3;
    /// The packet needed fragmenting but said "don't fragment": the next hop's MTU is given.
    pub const FRAGMENTATION_NEEDED: u8 = 4;
}

/// The longest ICMP error this stack sends, its IP header included (RFC 1812, section 4.3.2.3).
pub const MAX_ERROR: usize = 576;

/// A message that arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message<'a> {
    /// A ping, to answer, or a ping's answer.
    Echo {
        /// Whether it is a reply (else a request).
        reply: bool,
        /// The identifier the pinger chose.
        ident: u16,
        /// The sequence number.
        seq: u16,
        /// The data, to send back unchanged.
        data: &'a [u8],
    },
    /// An error about a packet we sent.
    Error {
        /// [`kind::UNREACHABLE`], [`kind::TIME_EXCEEDED`] or [`kind::PARAMETER_PROBLEM`].
        kind: u8,
        /// The code.
        code: u8,
        /// For "fragmentation needed", the next hop's MTU (zero if the router didn't say).
        mtu: u16,
        /// The packet it is about.
        quoted: Quoted<'a>,
    },
}

/// The start of the packet an error is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quoted<'a> {
    /// Its sender (this machine, if the error is genuine).
    pub src: Ipv4Addr,
    /// Where it was going.
    pub dst: Ipv4Addr,
    /// Its protocol.
    pub protocol: u8,
    /// At least the first 8 bytes of its payload: for UDP and TCP, the ports (and TCP's
    /// sequence number, which RFC 5927 says to check before believing the error).
    pub transport: &'a [u8],
}

/// Reads an ICMP message (the IPv4 payload).
pub fn parse(p: &[u8]) -> Result<Message<'_>, Discard> {
    if p.len() < 8 {
        return Err(Discard::Short);
    }
    if !Sum::new().add_bytes(p).is_valid() {
        return Err(Discard::Checksum);
    }
    let (kind, code) = (p[0], p[1]);
    match kind {
        kind::ECHO_REQUEST | kind::ECHO_REPLY => {
            if code != 0 {
                return Err(Discard::Malformed);
            }
            Ok(Message::Echo {
                reply: kind == kind::ECHO_REPLY,
                ident: be16(p, 4),
                seq: be16(p, 6),
                data: &p[8..],
            })
        }
        kind::UNREACHABLE | kind::TIME_EXCEEDED | kind::PARAMETER_PROBLEM => {
            let mtu = if kind == kind::UNREACHABLE && code == unreachable::FRAGMENTATION_NEEDED {
                (be32(p, 4) & 0xffff) as u16
            } else {
                0
            };
            Ok(Message::Error { kind, code, mtu, quoted: quoted(&p[8..])? })
        }
        _ => Err(Discard::Unsupported),
    }
}

/// Reads the quoted packet's header and the start of its payload. Its checksum isn't checked:
/// routers may have changed it (the time to live) before the error was made.
fn quoted(q: &[u8]) -> Result<Quoted<'_>, Discard> {
    if q.len() < 20 || q[0] >> 4 != 4 {
        return Err(Discard::Malformed);
    }
    let header_len = usize::from(q[0] & 0x0f) * 4;
    if header_len < 20 || q.len() < header_len + 8 {
        return Err(Discard::Short);
    }
    Ok(Quoted {
        src: Ipv4Addr::new(q[12], q[13], q[14], q[15]),
        dst: Ipv4Addr::new(q[16], q[17], q[18], q[19]),
        protocol: q[9],
        transport: &q[header_len..],
    })
}

/// Appends an echo message (request or reply) to `out`.
pub fn write_echo(out: &mut Vec<u8>, reply: bool, ident: u16, seq: u16, data: &[u8]) {
    let start = out.len();
    let kind = if reply { kind::ECHO_REPLY } else { kind::ECHO_REQUEST };
    out.extend_from_slice(&[kind, 0, 0, 0]);
    out.extend_from_slice(&ident.to_be_bytes());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(data);
    finish(out, start);
}

/// Appends an error about `packet` (the offending IPv4 packet, header first), quoting as much
/// of it as fits in [`MAX_ERROR`] with a 20-byte IP header in front. `extra` is the word after
/// the code (the MTU for "fragmentation needed", the pointer for a parameter problem).
pub fn write_error(out: &mut Vec<u8>, kind: u8, code: u8, extra: u32, packet: &[u8]) {
    let start = out.len();
    out.extend_from_slice(&[kind, code, 0, 0]);
    out.extend_from_slice(&extra.to_be_bytes());
    let room = MAX_ERROR - 20 - 8;
    out.extend_from_slice(&packet[..packet.len().min(room)]);
    finish(out, start);
}

/// The length [`write_error`] will make for `packet`.
pub fn error_len(packet: &[u8]) -> usize {
    8 + packet.len().min(MAX_ERROR - 20 - 8)
}

fn finish(out: &mut [u8], start: usize) {
    let c = Sum::new().add_bytes(&out[start..]).finish();
    out[start + 2..start + 4].copy_from_slice(&c.to_be_bytes());
}
