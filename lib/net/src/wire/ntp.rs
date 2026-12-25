// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! NTP packets (RFC 5905): how a machine asks a server the time.
//!
//! A packet is 48 bytes: leap indicator, version and mode; the server's stratum (its distance
//! from a reference clock: 1 is a server with its own atomic or GPS clock); poll and precision;
//! the server's root delay and dispersion (how far, and how uncertain, its own time is); a
//! reference ID; and four timestamps. A **timestamp** is 64 bits: seconds since 1900 in the
//! top half and fractions of a second in the bottom, wrapping every 136 years (the next wrap,
//! the start of "era 1", is in 2036).
//!
//! A client's question carries only its mode, version, and a transmit timestamp, which this
//! client makes random (as the NTP data-minimisation draft advises): it says nothing about our
//! clock, and the server's copy of it in the answer's origin field proves the answer is to us.

use crate::{Discard, be32};
use alloc::vec::Vec;

/// The NTP port.
pub const PORT: u16 = 123;
/// A packet's length without extensions.
pub const LEN: usize = 48;
/// A time that has passed (1 December 2026, in nanoseconds since 1970): no clock should say less.
const PAST: i128 = 1_796_083_200_000_000_000;
/// Seconds from 1900 to 1970.
const UNIX_OFFSET: i128 = 2_208_988_800;

/// A server's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    /// The leap indicator; 3 means "not synchronised".
    pub leap: u8,
    /// The stratum; 0 is a "kiss of death" (see `refid`), 16 and above unsynchronised.
    pub stratum: u8,
    /// The server's root delay plus half its root dispersion, in nanoseconds: how far its time
    /// may be from the reference's.
    pub root_distance_ns: u64,
    /// The reference ID (for a kiss of death, its code in ASCII: "RATE", "DENY", "RSTR").
    pub refid: [u8; 4],
    /// The origin timestamp: our transmit timestamp, copied back.
    pub origin: u64,
    /// When the question reached the server.
    pub receive: u64,
    /// When the answer left it.
    pub transmit: u64,
}

/// Reads a server's answer (mode 4, version 3 or 4).
pub fn parse(p: &[u8]) -> Result<Reply, Discard> {
    if p.len() < LEN {
        return Err(Discard::Short);
    }
    let (leap, version, mode) = (p[0] >> 6, (p[0] >> 3) & 7, p[0] & 7);
    if mode != 4 || !(3..=4).contains(&version) {
        return Err(Discard::Unsupported);
    }
    let ts = |at: usize| u64::from(be32(p, at)) << 32 | u64::from(be32(p, at + 4));
    // 16.16 seconds to nanoseconds.
    let short = |at: usize| (u64::from(be32(p, at)) * 1_000_000_000) >> 16;
    let mut refid = [0; 4];
    refid.copy_from_slice(&p[12..16]);
    Ok(Reply {
        leap,
        stratum: p[1],
        root_distance_ns: short(4) + short(8) / 2,
        refid,
        origin: ts(24),
        receive: ts(32),
        transmit: ts(40),
    })
}

/// Appends a client's question with transmit timestamp `cookie`.
pub fn write_request(out: &mut Vec<u8>, cookie: u64) {
    out.push(4 << 3 | 3); // no leap warning, version 4, client
    out.extend_from_slice(&[0; 39]);
    out.extend_from_slice(&cookie.to_be_bytes());
}

/// A wall-clock time (nanoseconds since 1970) as an NTP timestamp.
pub fn from_unix_ns(ns: i128) -> u64 {
    let secs = ns.div_euclid(1_000_000_000) + UNIX_OFFSET;
    let frac = ns.rem_euclid(1_000_000_000) as u64;
    ((secs as u64 & 0xffff_ffff) << 32) | ((frac << 32) / 1_000_000_000)
}

/// An NTP timestamp as nanoseconds since 1970, in whichever 136-year era puts it nearest
/// `near` (also nanoseconds since 1970): so a clock decades wrong still reads it right. A clock
/// that is before this was written is no guide at all (many start at 1970, from which 2040 is
/// farther than 1904).
pub fn to_unix_ns(ts: u64, near: i128) -> i128 {
    let near = near.max(PAST);
    let secs = i128::from(ts >> 32);
    let frac = i128::from(((ts & 0xffff_ffff) * 1_000_000_000) >> 32);
    let era_len = 1i128 << 32;
    let near_secs = near.div_euclid(1_000_000_000) + UNIX_OFFSET;
    let era = near_secs.div_euclid(era_len);
    [era - 1, era, era + 1]
        .into_iter()
        .map(|e| (e * era_len + secs - UNIX_OFFSET) * 1_000_000_000 + frac)
        .min_by_key(|t| (t - near).abs())
        .expect("three candidates")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_convert_both_ways_across_the_2036_wrap() {
        let t = 1_800_000_000_250_000_000i128; // 2027
        assert!((to_unix_ns(from_unix_ns(t), t) - t).abs() <= 1);
        // A clock ten years slow still reads a 2027 timestamp as 2027.
        assert!((to_unix_ns(from_unix_ns(t), t - 315_360_000_000_000_000) - t).abs() <= 1);
        // After the wrap in February 2036.
        let after = 2_200_000_000_000_000_000i128; // 2039
        assert_eq!(from_unix_ns(after) >> 32, (2_200_000_000u64 + 2_208_988_800) & 0xffff_ffff);
        assert!((to_unix_ns(from_unix_ns(after), after) - after).abs() <= 1);
    }

    #[test]
    fn replies_read_back_and_requests_are_minimal() {
        let mut q = Vec::new();
        write_request(&mut q, 0x0102_0304_0506_0708);
        assert_eq!(q.len(), LEN);
        assert_eq!(q[0], 0x23);
        assert!(q[1..40].iter().all(|b| *b == 0));
        let mut r = q.clone();
        r[0] = 0x24; // version 4, server
        r[1] = 1;
        r[24..32].copy_from_slice(&q[40..48]);
        let p = parse(&r).unwrap();
        assert_eq!((p.stratum, p.origin), (1, 0x0102_0304_0506_0708));
        // A client's packet isn't an answer.
        assert_eq!(parse(&q), Err(Discard::Unsupported));
    }
}
