// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The Internet checksum (RFC 1071): what IPv4's header, ICMP, UDP and TCP use to notice a
//! packet damaged on the way.
//!
//! The data is read as 16-bit big-endian words and added up in **ones' complement** arithmetic
//! (a carry out of the top bit is added back in at the bottom); the checksum is the complement
//! of that sum. A receiver adds up the whole packet, checksum included, and gets `0xffff` when
//! nothing changed. It catches accidents, not attackers: anyone can work out a checksum.
//!
//! UDP, TCP and ICMPv6 also add in a **pseudo-header**: the IP addresses, the protocol and the
//! length, so a packet delivered to the wrong address fails its checksum too.

use crate::{IpAddr, Ipv4Addr, Ipv6Addr};

/// A running sum. Feed it pieces with [`Sum::add_bytes`]: every piece but the last must have an even
/// length, which all of a packet's headers do.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sum(u64);

impl Sum {
    /// An empty sum.
    pub const fn new() -> Sum {
        Sum(0)
    }

    /// Adds `data`. An odd last byte counts as the high byte of a word whose low byte is zero.
    pub fn add_bytes(mut self, data: &[u8]) -> Sum {
        let mut words = data.chunks_exact(2);
        for w in &mut words {
            self.0 += u64::from(u16::from_be_bytes([w[0], w[1]]));
        }
        if let [last] = words.remainder() {
            self.0 += u64::from(*last) << 8;
        }
        self
    }

    /// Adds one 16-bit word.
    pub fn add_u16(mut self, word: u16) -> Sum {
        self.0 += u64::from(word);
        self
    }

    /// Adds a 32-bit value as two words.
    pub fn add_u32(self, value: u32) -> Sum {
        self.add_u16((value >> 16) as u16).add_u16(value as u16)
    }

    /// The ones'-complement sum folded to 16 bits (not yet complemented).
    fn folded(self) -> u16 {
        let mut s = self.0;
        while s >> 16 != 0 {
            s = (s & 0xffff) + (s >> 16);
        }
        s as u16
    }

    /// The checksum to write into a packet: the complement of the sum. (A sum of `0xffff`
    /// gives zero; UDP over IPv4 must then write `0xffff`, which [`udp`](crate::wire::udp)
    /// does, since zero there means "no checksum".)
    pub fn finish(self) -> u16 {
        !self.folded()
    }

    /// Whether data that includes its own checksum adds up correctly.
    pub fn is_valid(self) -> bool {
        self.folded() == 0xffff
    }
}

/// The IPv4 pseudo-header for UDP and TCP (RFC 768, RFC 9293 section 3.1): source, destination,
/// protocol and the length of the UDP or TCP part.
pub fn pseudo_v4(src: Ipv4Addr, dst: Ipv4Addr, protocol: u8, length: u16) -> Sum {
    Sum::new()
        .add_bytes(&src.octets())
        .add_bytes(&dst.octets())
        .add_u16(u16::from(protocol))
        .add_u16(length)
}

/// The IPv6 pseudo-header (RFC 8200, section 8.1), whose length is 32 bits.
pub fn pseudo_v6(src: Ipv6Addr, dst: Ipv6Addr, next_header: u8, length: u32) -> Sum {
    Sum::new()
        .add_bytes(&src.octets())
        .add_bytes(&dst.octets())
        .add_u32(length)
        .add_u16(u16::from(next_header))
}

/// The pseudo-header for either version. The addresses must be of the same version; a mixed
/// pair (which no caller makes) sums as IPv6 with the IPv4 address mapped.
pub fn pseudo(src: IpAddr, dst: IpAddr, protocol: u8, length: usize) -> Sum {
    match (src, dst) {
        (IpAddr::V4(s), IpAddr::V4(d)) => pseudo_v4(s, d, protocol, length as u16),
        (s, d) => pseudo_v6(as_v6(s), as_v6(d), protocol, length as u32),
    }
}

fn as_v6(a: IpAddr) -> Ipv6Addr {
    match a {
        IpAddr::V4(v4) => v4.to_ipv6_mapped(),
        IpAddr::V6(v6) => v6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_1071_example() {
        // RFC 1071, section 3: the bytes 00 01 f2 03 f4 f5 f6 f7 sum to ddf2.
        let s = Sum::new().add_bytes(&[0x00, 0x01, 0xf2, 0x03, 0xf4, 0xf5, 0xf6, 0xf7]);
        assert_eq!(s.folded(), 0xddf2);
        assert_eq!(s.finish(), !0xddf2);
    }

    #[test]
    fn a_packet_with_its_checksum_adds_up() {
        let mut data =
            [0x45, 0x00, 0x00, 0x1c, 0x12, 0x34, 0x00, 0x00, 0x40, 0x11, 0, 0, 10, 0, 0, 1];
        let c = Sum::new().add_bytes(&data).finish();
        data[10..12].copy_from_slice(&c.to_be_bytes());
        assert!(Sum::new().add_bytes(&data).is_valid());
        data[3] ^= 1;
        assert!(!Sum::new().add_bytes(&data).is_valid());
    }

    #[test]
    fn an_odd_length_pads_with_zero() {
        assert_eq!(Sum::new().add_bytes(&[0xab]).folded(), 0xab00);
        assert_eq!(Sum::new().add_bytes(&[1, 2, 3]).folded(), 0x0102 + 0x0300);
    }

    #[test]
    fn carries_wrap_around() {
        let big = [0xff; 65536];
        // 32768 words of 0xffff sum to 0xffff in ones' complement.
        assert_eq!(Sum::new().add_bytes(&big).folded(), 0xffff);
    }
}
