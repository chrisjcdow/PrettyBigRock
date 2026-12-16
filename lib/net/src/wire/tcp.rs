// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! TCP segments (RFC 9293): the header and its options. What TCP does with them (the
//! connection's states, acknowledging, resending) is the stack's; this only reads and writes.
//!
//! The header is 20 bytes and options: the ports, the **sequence number** (where this segment's
//! bytes go in the stream), the **acknowledgement number** (the next byte the sender expects
//! from us), the header's length, the flags (SYN opens, FIN closes, RST aborts, ACK says the
//! acknowledgement number counts), the **window** (how many more bytes the sender will take),
//! the checksum, and the urgent pointer (a relic this stack ignores, as RFC 6093 advises).
//!
//! The options this stack knows: the largest segment the sender takes (MSS), window scaling
//! (RFC 7323), selective acknowledgements (SACK, RFC 2018) and timestamps (RFC 7323). Others
//! are skipped; any option whose length doesn't fit refuses the segment.

use crate::checksum::Sum;
use crate::{Discard, be16, be32};
use alloc::vec::Vec;

/// The header's length without options.
pub const HEADER: usize = 20;
/// The most option bytes a header can hold.
pub const MAX_OPTIONS: usize = 40;

/// The flag bits.
pub mod flag {
    /// The last of the sender's data.
    pub const FIN: u8 = 0x01;
    /// Open a connection (synchronise sequence numbers).
    pub const SYN: u8 = 0x02;
    /// Abort the connection.
    pub const RST: u8 = 0x04;
    /// Push: hand the data to the program now (this stack always does).
    pub const PSH: u8 = 0x08;
    /// The acknowledgement number is meaningful.
    pub const ACK: u8 = 0x10;
    /// Urgent data (ignored).
    pub const URG: u8 = 0x20;
    /// ECN echo (RFC 3168; ECN comes later).
    pub const ECE: u8 = 0x40;
    /// Congestion window reduced (ECN).
    pub const CWR: u8 = 0x80;
}

/// The most SACK blocks an option can carry (four fit in 40 bytes; three with timestamps).
pub const MAX_SACK: usize = 4;

/// The options of a segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Options {
    /// The largest segment the sender takes (only in a SYN).
    pub mss: Option<u16>,
    /// The window's scale: windows are shifted left this many bits (only in a SYN; at most 14).
    pub window_scale: Option<u8>,
    /// The sender understands selective acknowledgements (only in a SYN).
    pub sack_permitted: bool,
    /// The sender's timestamp and the one it echoes.
    pub timestamps: Option<(u32, u32)>,
    /// Blocks of data the sender has beyond the acknowledgement number: (start, end).
    pub sack: [(u32, u32); MAX_SACK],
    /// How many of `sack` are used.
    pub sack_len: usize,
}

impl Options {
    /// The SACK blocks given.
    pub fn sack_blocks(&self) -> &[(u32, u32)] {
        &self.sack[..self.sack_len]
    }

    /// How many bytes these options take, padded to a multiple of four.
    pub fn len(&self) -> usize {
        let mut n = 0;
        if self.mss.is_some() {
            n += 4;
        }
        if self.window_scale.is_some() {
            n += 4; // NOP and the 3-byte option
        }
        if self.timestamps.is_some() || self.sack_permitted {
            // SACK-permitted (2) shares a word with two NOPs, or with the timestamp's.
            n += if self.timestamps.is_some() { 12 } else { 4 };
        }
        if self.sack_len > 0 {
            n += 4 + 8 * self.sack_len; // two NOPs, kind, length, blocks
        }
        n
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A segment that arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment<'a> {
    /// The sender's port.
    pub src_port: u16,
    /// The port it is for.
    pub dst_port: u16,
    /// The sequence number of its first byte (or of the SYN or FIN).
    pub seq: u32,
    /// The next byte the sender expects, if [`flag::ACK`] is set.
    pub ack: u32,
    /// The flags ([`flag`]).
    pub flags: u8,
    /// The window, not yet scaled.
    pub window: u16,
    /// The options.
    pub options: Options,
    /// The data.
    pub payload: &'a [u8],
}

impl Segment<'_> {
    /// Whether flag `f` is set.
    pub fn has(&self, f: u8) -> bool {
        self.flags & f != 0
    }

    /// How much sequence space it takes: its data, and one each for SYN and FIN.
    pub fn seq_len(&self) -> u32 {
        self.payload.len() as u32 + u32::from(self.has(flag::SYN)) + u32::from(self.has(flag::FIN))
    }
}

/// Reads a segment (the IP payload). `pseudo` is the pseudo-header's sum for its addresses and
/// length.
pub fn parse(p: &[u8], pseudo: Sum) -> Result<Segment<'_>, Discard> {
    if p.len() < HEADER {
        return Err(Discard::Short);
    }
    let header_len = usize::from(p[12] >> 4) * 4;
    if header_len < HEADER || header_len > p.len() {
        return Err(Discard::Malformed);
    }
    if !pseudo.add_bytes(p).is_valid() {
        return Err(Discard::Checksum);
    }
    let (src_port, dst_port) = (be16(p, 0), be16(p, 2));
    if src_port == 0 || dst_port == 0 {
        return Err(Discard::Malformed);
    }
    let flags = p[13];
    // SYN with RST or FIN is never legitimate: such segments probe or attack.
    if flags & flag::SYN != 0 && flags & (flag::RST | flag::FIN) != 0 {
        return Err(Discard::Malformed);
    }
    Ok(Segment {
        src_port,
        dst_port,
        seq: be32(p, 4),
        ack: be32(p, 8),
        flags,
        window: be16(p, 14),
        options: parse_options(&p[HEADER..header_len])?,
        payload: &p[header_len..],
    })
}

fn parse_options(mut o: &[u8]) -> Result<Options, Discard> {
    let mut opts = Options::default();
    while let [kind, rest @ ..] = o {
        match kind {
            0 => break,    // end of the list
            1 => o = rest, // nothing, for alignment
            _ => {
                let len = usize::from(*rest.first().ok_or(Discard::Malformed)?);
                if len < 2 || len > o.len() {
                    return Err(Discard::Malformed);
                }
                let data = &o[2..len];
                match (kind, len) {
                    (2, 4) => opts.mss = Some(be16(data, 0)),
                    // Larger than 14 is treated as 14 (RFC 7323, section 2.3).
                    (3, 3) => opts.window_scale = Some(data[0].min(14)),
                    (4, 2) => opts.sack_permitted = true,
                    (5, _) => {
                        if (len - 2) % 8 != 0 || len == 2 || (len - 2) / 8 > MAX_SACK {
                            return Err(Discard::Malformed);
                        }
                        for (i, b) in data.chunks_exact(8).enumerate() {
                            opts.sack[i] = (be32(b, 0), be32(b, 4));
                        }
                        opts.sack_len = (len - 2) / 8;
                    }
                    (8, 10) => opts.timestamps = Some((be32(data, 0), be32(data, 4))),
                    // A known option with the wrong length.
                    (2..=5 | 8, _) => return Err(Discard::Malformed),
                    _ => {} // unknown: skipped
                }
                o = &o[len..];
            }
        }
    }
    Ok(opts)
}

/// What to put in a segment being sent.
#[derive(Clone, Copy, Debug)]
pub struct Header {
    /// Our port.
    pub src_port: u16,
    /// Theirs.
    pub dst_port: u16,
    /// The sequence number.
    pub seq: u32,
    /// The acknowledgement number (sent when `flags` has ACK).
    pub ack: u32,
    /// The flags.
    pub flags: u8,
    /// The window, already scaled down.
    pub window: u16,
}

/// The length a segment with `options` and `payload_len` bytes of data will have.
pub fn segment_len(options: &Options, payload_len: usize) -> usize {
    HEADER + options.len() + payload_len
}

/// Appends a segment to `out`. `pseudo` is the pseudo-header's sum for its addresses and its
/// length ([`segment_len`]).
pub fn write(out: &mut Vec<u8>, h: &Header, options: &Options, payload: &[u8], pseudo: Sum) {
    let start = out.len();
    let header_len = HEADER + options.len();
    out.extend_from_slice(&h.src_port.to_be_bytes());
    out.extend_from_slice(&h.dst_port.to_be_bytes());
    out.extend_from_slice(&h.seq.to_be_bytes());
    out.extend_from_slice(&h.ack.to_be_bytes());
    out.extend_from_slice(&[((header_len / 4) as u8) << 4, h.flags]);
    out.extend_from_slice(&h.window.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]); // checksum, urgent pointer
    if let Some(mss) = options.mss {
        out.extend_from_slice(&[2, 4]);
        out.extend_from_slice(&mss.to_be_bytes());
    }
    match (options.sack_permitted, options.timestamps) {
        (true, Some((val, ecr))) => {
            out.extend_from_slice(&[4, 2, 8, 10]);
            out.extend_from_slice(&val.to_be_bytes());
            out.extend_from_slice(&ecr.to_be_bytes());
        }
        (false, Some((val, ecr))) => {
            out.extend_from_slice(&[1, 1, 8, 10]);
            out.extend_from_slice(&val.to_be_bytes());
            out.extend_from_slice(&ecr.to_be_bytes());
        }
        (true, None) => out.extend_from_slice(&[1, 1, 4, 2]),
        (false, None) => {}
    }
    if let Some(ws) = options.window_scale {
        out.extend_from_slice(&[1, 3, 3, ws]);
    }
    if options.sack_len > 0 {
        out.extend_from_slice(&[1, 1, 5, (2 + 8 * options.sack_len) as u8]);
        for (s, e) in options.sack_blocks() {
            out.extend_from_slice(&s.to_be_bytes());
            out.extend_from_slice(&e.to_be_bytes());
        }
    }
    debug_assert_eq!(out.len() - start, header_len);
    out.extend_from_slice(payload);
    let c = pseudo.add_bytes(&out[start..]).finish();
    out[start + 16..start + 18].copy_from_slice(&c.to_be_bytes());
}
