// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Ethernet frames (IEEE 802.3, in the "Ethernet II" form of RFC 894 and RFC 2464): the
//! destination and source hardware addresses, then a two-byte **type** saying what the payload
//! is (IPv4, ARP or IPv6). The card has already checked and removed the frame's CRC.

use crate::{Discard, Mac, be16};
use alloc::vec::Vec;

/// The header's length.
pub const HEADER: usize = 14;
/// The shortest frame on the wire, without its CRC: shorter payloads are padded to it.
pub const MIN_FRAME: usize = 60;

/// The payload types this stack takes.
pub mod ethertype {
    /// IPv4.
    pub const IPV4: u16 = 0x0800;
    /// ARP.
    pub const ARP: u16 = 0x0806;
    /// IPv6.
    pub const IPV6: u16 = 0x86dd;
    /// An 802.1Q VLAN tag (refused: no VLANs in M8).
    pub const VLAN: u16 = 0x8100;
}

/// A frame that arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    /// Whom it was sent to.
    pub dst: Mac,
    /// The card that sent it.
    pub src: Mac,
    /// What the payload is ([`ethertype`]).
    pub ethertype: u16,
    /// The payload, perhaps with padding after it: the layer above knows its own length.
    pub payload: &'a [u8],
}

/// Reads a frame. VLAN-tagged frames, the old 802.3 length form (a type below 0x600), and
/// frames sent from a group address (no card has one) are refused.
pub fn parse(frame: &[u8]) -> Result<Frame<'_>, Discard> {
    if frame.len() < HEADER {
        return Err(Discard::Short);
    }
    let mut dst = [0; 6];
    let mut src = [0; 6];
    dst.copy_from_slice(&frame[0..6]);
    src.copy_from_slice(&frame[6..12]);
    let ethertype = be16(frame, 12);
    let src = Mac(src);
    if src.is_group() {
        return Err(Discard::Martian);
    }
    match ethertype {
        ethertype::VLAN => return Err(Discard::Unsupported),
        t if t < 0x0600 => return Err(Discard::Unsupported),
        _ => {}
    }
    Ok(Frame { dst: Mac(dst), src, ethertype, payload: &frame[HEADER..] })
}

/// Starts a frame in `out`: the header, to which the caller appends the payload, then calls
/// [`pad`].
pub fn write_header(out: &mut Vec<u8>, dst: Mac, src: Mac, ethertype: u16) {
    out.extend_from_slice(&dst.0);
    out.extend_from_slice(&src.0);
    out.extend_from_slice(&ethertype.to_be_bytes());
}

/// Pads a finished frame to [`MIN_FRAME`] with zeros, as Ethernet requires.
pub fn pad(out: &mut Vec<u8>) {
    if out.len() < MIN_FRAME {
        out.resize(MIN_FRAME, 0);
    }
}
