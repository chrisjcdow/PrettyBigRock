// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The whole network stack (`lib/net`, note 0038's Testing: "one that feeds whole sequences of
//! frames to a Stack, checking invariants"). A stack with an IPv4 and an IPv6 address, DHCP and
//! SLAAC running, a TCP listener whose connections are accepted at once, an open connection out,
//! and a UDP socket, is fed a script made by the fuzzer: raw frames, IPv4 or IPv6 packets from
//! the router (checksums put right, so they get past them), and time passing.
//!
//! The promises: no panic whatever arrives; the stack's queues and tables stay within their
//! limits; and no timer is left in the past (the stack never asks to be called again for a
//! moment already gone).

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_net::checksum::pseudo;
use pbr_net::stack::{
    AddressState, CardId, Event, Ipv4Config, Ipv6Address, MAX_TCP_CONNECTIONS, SharedBuffers, Stack,
};
use pbr_net::time::{Duration, Time};
use pbr_net::wire::{ethernet, ipv4, ipv6, protocol};
use pbr_net::{IpAddr, Ipv4Addr, Ipv6Addr, Mac};

const MAC_US: Mac = Mac([0x52, 0x54, 0, 0x12, 0x34, 0x56]);
const MAC_ROUTER: Mac = Mac([0x02, 0x50, 0x42, 0x52, 0, 1]);
const US4: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 100);
const ROUTER4: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 1);
const US6: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x100);
const ROUTER6: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0x50, 0x42ff, 0xfe52, 1);

/// Writes the checksum of the transport packet `p` (of protocol `proto`) between `src` and `dst`.
fn fix_checksum(p: &mut [u8], src: IpAddr, dst: IpAddr, proto: u8) {
    let at = match proto {
        protocol::TCP => 16,
        protocol::UDP => 6,
        protocol::ICMP | protocol::ICMPV6 => 2,
        _ => return,
    };
    if p.len() < at + 2 {
        return;
    }
    p[at] = 0;
    p[at + 1] = 0;
    let sum = if proto == protocol::ICMP {
        pbr_net::checksum::Sum::new()
    } else {
        pseudo(src, dst, proto, p.len())
    };
    let c = sum.add_bytes(p).finish();
    p[at..at + 2].copy_from_slice(&c.to_be_bytes());
}

struct Script<'a>(&'a [u8]);

impl Script<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (b, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(*b)
    }
    fn bytes(&mut self, n: usize) -> &[u8] {
        let n = n.min(self.0.len());
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        a
    }
}

fn drain(s: &mut Stack, card: CardId, now: Time, held: &mut Vec<SharedBuffers>) {
    while let Some((_, f)) = s.transmit() {
        assert!(f.len() >= ethernet::MIN_FRAME);
        s.recycle(f);
    }
    while let Some(e) = s.event() {
        match e {
            Event::TcpIncoming(l) => {
                while let Some(id) = s.tcp_accept(l) {
                    let b = SharedBuffers::new(4096, 4096);
                    b.0.borrow_mut().write(b"hello from the fuzzer's server");
                    let _ = s.tcp_attach(0, id, b.boxed(), now);
                    if held.len() < 64 {
                        held.push(b);
                    }
                }
            }
            Event::TcpConnected(id) => s.tcp_ready(id, now),
            Event::TcpReadable(id) => {
                for b in held.iter() {
                    b.0.borrow_mut().read_all();
                }
                s.tcp_ready(id, now);
            }
            Event::UdpReadable(u) => while s.udp_receive(u).is_some() {},
            _ => {}
        }
    }
    let _ = card;
}

fuzz_target!(|data: &[u8]| {
    let mut s = Stack::new([7; 32]);
    let card = s.add_card(MAC_US, 1500);
    let mut now = Time(1_000_000_000);
    s.set_link(card, true, now);
    s.set_ipv4(card, Some(Ipv4Config { addr: US4, prefix_len: 24, router: Some(ROUTER4) }));
    s.add_ipv6(
        card,
        Ipv6Address { addr: US6, prefix_len: 64, state: AddressState::Preferred, temporary: false },
    );
    let _listener = s.tcp_listen(80).unwrap();
    let _udp = s.udp_open(53).unwrap();
    let out = SharedBuffers::new(4096, 4096);
    out.0.borrow_mut().write(b"GET / HTTP/1.0\r\n\r\n");
    let _ = s.tcp_connect(IpAddr::V4(ROUTER4), 8080, None, out.boxed(), now);
    let mut held = vec![out];
    drain(&mut s, card, now, &mut held);

    let mut script = Script(data);
    while let Some(op) = script.byte() {
        let len = usize::from(script.byte().unwrap_or(0)) * 6;
        match op % 5 {
            0 => {
                // A raw frame.
                let f = script.bytes(len).to_vec();
                s.receive(card, &f, now);
            }
            1 | 2 => {
                // An IPv4 packet from the router, its protocol chosen, checksums right.
                let proto = [protocol::TCP, protocol::UDP, protocol::ICMP][usize::from(op) % 3];
                let mut p = script.bytes(len).to_vec();
                fix_checksum(&mut p, ROUTER4.into(), US4.into(), proto);
                let mut f = Vec::new();
                ethernet::write_header(&mut f, MAC_US, MAC_ROUTER, ethernet::ethertype::IPV4);
                let h = ipv4::Header {
                    src: ROUTER4,
                    dst: US4,
                    protocol: proto,
                    ttl: 64,
                    ident: 1,
                    dont_fragment: op & 8 != 0,
                    payload_len: p.len(),
                };
                ipv4::write(&mut f, &h);
                f.extend_from_slice(&p);
                s.receive(card, &f, now);
            }
            3 => {
                // An IPv6 packet from the router.
                let proto =
                    [protocol::TCP, protocol::UDP, protocol::ICMPV6][usize::from(op / 5) % 3];
                let mut p = script.bytes(len).to_vec();
                fix_checksum(&mut p, ROUTER6.into(), US6.into(), proto);
                let mut f = Vec::new();
                ethernet::write_header(&mut f, MAC_US, MAC_ROUTER, ethernet::ethertype::IPV6);
                let hop = if op & 0x80 != 0 { 255 } else { 64 };
                let h = ipv6::Header {
                    src: ROUTER6,
                    dst: US6,
                    next_header: proto,
                    hop_limit: hop,
                    payload_len: p.len(),
                    router_alert: false,
                };
                ipv6::write(&mut f, &h);
                f.extend_from_slice(&p);
                s.receive(card, &f, now);
            }
            _ => {
                // Time passes: up to about four minutes.
                now = now + Duration::ms((len as u64) * 1000 + u64::from(op));
            }
        }
        let next = s.poll(now);
        assert!(next.is_none_or(|t| t >= now), "a timer left in the past");
        drain(&mut s, card, now, &mut held);
        assert!(s.tcp_count() <= MAX_TCP_CONNECTIONS);
        assert!(!s.has_frames(), "everything sent was taken");
    }
});
