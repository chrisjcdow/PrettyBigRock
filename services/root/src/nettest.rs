// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The network card test (docs/design/0037-network-devices.md, "Testing"), before the network
//! stack exists: the self-test plays the network service itself, opening `pbr.net` and moving
//! raw Ethernet frames through the packet area with `pbr-netdev`.
//!
//! It asks for the network's router and checks that it answers. The network is one of three
//! (note 0043, section 3): QEMU's built-in router (slirp, at 10.0.2.2), the test network
//! (`tools/testnet.py`, at 192.168.77.1), or the test network with IPv6 alone. So each time it
//! asks all three ways: "who has 10.0.2.2?" and "who has 192.168.77.1?" with **ARP** requests
//! (Ethernet's way of finding the hardware address that goes with an IPv4 address: a broadcast
//! question, and an answer from the machine that has it), and an IPv6 **router solicitation**
//! (neighbour discovery's "is there a router here?", RFC 4861), which a router answers with an
//! advertisement. Any one answer will do. Then it behaves as a hostile
//! service would, lending slots that don't exist and frames too long, which the driver must
//! refuse while carrying on; opens the card again, as a restarted service would; and crashes
//! the driver four ways, opening it again after each, and asks again each time.
//!
//! A machine with no network card (ARM64 at EL2, on purpose: note 0043) passes by saying so.

use crate::blocktest::Devmgr;
use crate::crashtest::{RESTART_LIMIT_MS, crash_driver, reconnect};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use granite::endpoint::Endpoint;
use granite::interface::CallError;
use granite::memory::Mapping;
use granite::notification::Notification;
use granite::ring::Producer;
use granite::sys::{Error, perm, rights};
use granite::time;
use pbr_interfaces::pbr_devices::{DeviceClass, DeviceInfo};
use pbr_interfaces::pbr_driver_debug::CrashKind;
use pbr_interfaces::pbr_net::{self as net, NetInfo};
use pbr_netdev::{Client, HEADROOM, MAX_AREA, MAX_SLOT_SIZE, MIN_AREA, Ring};

/// QEMU's user-mode network (slirp): the router's address and the one it gives the guest (and
/// which the questions come from).
const ROUTER: [u8; 4] = [10, 0, 2, 2];
const GUEST: [u8; 4] = [10, 0, 2, 15];
/// The test network's router (`tools/testnet.py`).
const TEST_ROUTER: [u8; 4] = [192, 168, 77, 1];
/// All routers on the link, IPv6's multicast address for them (RFC 4291, 2.7.1), and its
/// Ethernet address (RFC 2464, 7: 33:33 and the address's last four bytes).
const ALL_ROUTERS: [u8; 16] = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
const ALL_ROUTERS_MAC: [u8; 6] = [0x33, 0x33, 0, 0, 0, 2];
/// How long to wait for an answer, and how often to ask again meanwhile.
const ANSWER_MS: u64 = 5000;
const ASK_EVERY_MS: u64 = 500;

/// One opening of the card: the packet area mapped, our side of it, and the doorbells.
struct Open {
    /// Kept so the area stays mapped while `client` uses it.
    mapping: Mapping,
    client: Client,
    to_service: Notification,
    to_driver: Notification,
}

impl Open {
    /// Rings the driver's doorbell if our side asked to.
    fn ring(&mut self) -> Result<(), String> {
        let bits = self.client.take_doorbell();
        if bits != 0 {
            self.to_driver.signal(bits).map_err(|e| format!("ringing the driver: {e}"))?;
        }
        Ok(())
    }
}

/// A client for the card's driver, on a copy of `ep` (calls on it give up after 10 seconds).
fn card(ep: &Endpoint) -> Result<net::Client, String> {
    let copy = ep.0.duplicate(rights::SEND | rights::TRANSFER).map_err(|e| format!("{e}"))?;
    let mut c = net::Client::new(Endpoint(copy));
    c.set_deadline(time::after_ms(10_000));
    Ok(c)
}

pub fn run(d: &Devmgr) -> Result<String, String> {
    let list = d.client.list_all().map_err(|e| format!("listing devices: {e}"))?;
    let cards: Vec<&DeviceInfo> = list.iter().filter(|x| x.kind == DeviceClass::Network).collect();
    let info = match cards.as_slice() {
        [] => return Ok(String::from("no network card")),
        [one] => *one,
        _ => return Err(format!("{} network cards, expected at most 1: {list:?}", cards.len())),
    };
    let ep = Endpoint(reconnect(d, info.id, RESTART_LIMIT_MS)?);
    let r = card(&ep)?.info().map_err(|e| format!("info: {e}"))?;
    let (about, model) = (r.info, r.model);
    check_info(&about)?;
    let link = card(&ep)?.link().map_err(|e| format!("link: {e}"))?;
    if !link.up {
        return Err(String::from("the link is down"));
    }

    let mut o = open(&ep)?;
    // The card's largest frame fits in the slots the driver laid out.
    if about.max_frame as usize > o.client.layout().max_frame() {
        return Err(format!(
            "the card sends frames of {} bytes, but its slots hold {}",
            about.max_frame,
            o.client.layout().max_frame()
        ));
    }
    let slots = o.client.layout().slot_count() as u16;
    let how = arp(&mut o, &about)?;
    let counts = card(&ep)?.counters().map_err(|e| format!("counters: {e}"))?;
    if counts.sent == 0 || counts.received == 0 {
        return Err(format!("the counters say {counts:?} after a question and its answer"));
    }

    // A hostile service: each bad entry breaks the area for the driver, which must carry on
    // answering and serve whoever opens it next.
    for (what, slot, len) in [
        ("a slot that doesn't exist", slots, 60u16),
        ("a slot far out of range", u16::MAX, 60),
        ("a frame longer than a slot", 0, u16::MAX),
        ("a frame too short", 0, 2),
    ] {
        drop(o);
        o = open(&ep)?;
        hostile_send(&o, slot, len)?;
        o.to_driver.signal(pbr_netdev::to_driver::SEND).map_err(|e| format!("ringing: {e}"))?;
        // The driver must still answer, and a fresh opening must work.
        card(&ep)?.info().map_err(|e| format!("after {what}, the driver didn't answer: {e}"))?;
        drop(o);
        o = open(&ep)?;
        arp(&mut o, &about).map_err(|e| format!("after {what}: {e}"))?;
    }
    drop(o);

    // The driver crashed four ways, as in the crash test: each time it is started again, and a
    // service opening it afresh gets its answers again.
    let mut ep = ep;
    for kind in [
        CrashKind::Exit,
        CrashKind::NullWrite,
        CrashKind::IllegalInstruction,
        CrashKind::DivideByZero,
    ] {
        d.debug.forgive(info.id).map_err(|e| format!("forgiving: {e}"))?;
        crash_driver(d, info.id, &ep, kind)?;
        ep = reopen(d, info.id)?;
        let mut o = open(&ep)?;
        arp(&mut o, &about).map_err(|e| format!("after a crash ({kind:?}): {e}"))?;
    }
    Ok(format!("{model}, a router answered ({how}), refusals, and four crashes"))
}

/// Opens the driver again after a crash, waiting while it starts (a caller handed the old
/// endpoint just before the device manager noticed is told `PEER_GONE` and asks again).
fn reopen(d: &Devmgr, id: u32) -> Result<Endpoint, String> {
    let t0 = time::now();
    loop {
        let ep = Endpoint(reconnect(d, id, RESTART_LIMIT_MS * 2)?);
        match card(&ep)?.info() {
            Ok(_) => return Ok(ep),
            // The device manager hasn't noticed the crash yet; when it does, the list changes.
            Err(CallError::Call(Error::PeerGone))
                if time::now() - t0 < RESTART_LIMIT_MS * 2 * 1_000_000 =>
            {
                d.changed(t0 + RESTART_LIMIT_MS * 2 * 1_000_000);
            }
            Err(e) => return Err(format!("asking the restarted driver: {e}")),
        }
    }
}

fn check_info(i: &NetInfo) -> Result<(), String> {
    // A hardware address for one card (not a group), and an Ethernet-sized largest frame.
    if i.address[0] & 1 != 0 || i.address == [0; 6] {
        return Err(format!("the card's address {:02x?} isn't one card's", i.address));
    }
    if !(1514..=(MAX_SLOT_SIZE - HEADROOM) as u32).contains(&i.max_frame) || i.help != 0 {
        return Err(format!("the card says {i:?}"));
    }
    Ok(())
}

fn open(ep: &Endpoint) -> Result<Open, String> {
    let r = card(ep)?.open().map_err(|e| format!("opening: {e}"))?;
    let (area, to_service, to_driver) = (r.area, r.to_service, r.to_driver);
    let size = area.size().map_err(|e| format!("the area's size: {e}"))?;
    if !(MIN_AREA as u64..=MAX_AREA as u64).contains(&size) {
        return Err(format!("the packet area is {size} bytes"));
    }
    let mapping = area.map(perm::READ_WRITE).map_err(|e| format!("mapping the area: {e}"))?;
    // SAFETY: the mapping is the area, readable and writable, and lives in `Open` beside the
    // client for as long as it does.
    let mut client = unsafe { Client::attach(mapping.as_mut_ptr(), mapping.len() as usize) }
        .map_err(|e| format!("the driver's rings: {e:?}"))?;
    client.fill().map_err(|e| format!("lending slots: {e:?}"))?;
    let mut o = Open { mapping, client, to_service, to_driver };
    o.ring()?;
    Ok(o)
}

/// Puts one entry in the send ring as a hostile service would, past `pbr-netdev`'s checks.
fn hostile_send(o: &Open, slot: u16, len: u16) -> Result<(), String> {
    // The send ring is where the area's header says (note 0037, section 1); its entries are 16
    // bytes.
    let l = o.client.layout();
    // SAFETY: the ring lies inside the mapped area, as the checked layout says.
    let mut p = unsafe {
        Producer::new(o.mapping.as_mut_ptr().add(l.ring_offset(Ring::Send)), l.ring_bytes())
    }
    .map_err(|e| format!("the send ring: {e:?}"))?;
    let mut e = [0u8; 16];
    e[0..2].copy_from_slice(&slot.to_le_bytes());
    e[2..4].copy_from_slice(&len.to_le_bytes());
    p.push(&e).map_err(|e| format!("pushing: {e:?}"))?;
    Ok(())
}

/// An ARP request from us (10.0.2.15) for `router`, padded to Ethernet's shortest frame.
fn arp_request(me: [u8; 6], router: [u8; 4]) -> [u8; 60] {
    let mut f = [0u8; 60];
    f[0..6].copy_from_slice(&[0xff; 6]); // to everyone
    f[6..12].copy_from_slice(&me);
    f[12..14].copy_from_slice(&0x0806u16.to_be_bytes()); // ARP
    // Ethernet hardware addresses (1), IPv4 (0x0800), their sizes, and "request" (1).
    f[14..22].copy_from_slice(&[0, 1, 8, 0, 6, 4, 0, 1]);
    f[22..28].copy_from_slice(&me);
    f[28..32].copy_from_slice(&GUEST);
    f[38..42].copy_from_slice(&router);
    f
}

/// Our IPv6 link-local address, made from the card's hardware address (RFC 4291, appendix A):
/// fe80::, then the address with ff:fe in its middle and the "universal" bit flipped.
fn link_local(me: [u8; 6]) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[0] = 0xfe;
    a[1] = 0x80;
    a[8..16].copy_from_slice(&[me[0] ^ 2, me[1], me[2], 0xff, 0xfe, me[3], me[4], me[5]]);
    a
}

/// The Internet checksum (RFC 1071): the ones' complement of the ones' complement sum of the
/// data as 16-bit words.
fn checksum(parts: &[&[u8]]) -> u16 {
    let mut sum: u32 = 0;
    for p in parts {
        for w in p.chunks(2) {
            sum += u32::from(u16::from_be_bytes([w[0], *w.get(1).unwrap_or(&0)]));
        }
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// A router solicitation from our link-local address, with our hardware address in it (the
/// "source link-layer address" option), so the router answers us directly rather than to every
/// machine on the link (RFC 4861, 6.3.7 and 4.1). Neighbour discovery's messages are sent with
/// a hop limit of 255, which is how the other end knows they came from the link itself.
fn router_solicitation(me: [u8; 6]) -> [u8; 70] {
    let src = link_local(me);
    let mut icmp = [0u8; 16];
    icmp[0] = 133; // router solicitation; code, checksum and 4 reserved bytes are 0
    icmp[8] = 1; // the source link-layer address option, 1 unit of 8 bytes
    icmp[9] = 1;
    icmp[10..16].copy_from_slice(&me);
    // The checksum covers a "pseudo-header" too: the addresses, the length and the protocol.
    let pseudo_len = (icmp.len() as u32).to_be_bytes();
    let c = checksum(&[&src, &ALL_ROUTERS, &pseudo_len, &[0, 0, 0, 58], &icmp]);
    icmp[2..4].copy_from_slice(&c.to_be_bytes());
    let mut f = [0u8; 70];
    f[0..6].copy_from_slice(&ALL_ROUTERS_MAC);
    f[6..12].copy_from_slice(&me);
    f[12..14].copy_from_slice(&0x86ddu16.to_be_bytes()); // IPv6
    f[14] = 0x60; // version 6
    f[18..20].copy_from_slice(&(icmp.len() as u16).to_be_bytes());
    f[20] = 58; // ICMPv6
    f[21] = 255;
    f[22..38].copy_from_slice(&src);
    f[38..54].copy_from_slice(&ALL_ROUTERS);
    f[54..70].copy_from_slice(&icmp);
    f
}

/// Whether `f` is a router's answer to us, and which kind: to our address, an ARP reply from
/// either router to 10.0.2.15, or an IPv6 router advertisement.
fn answer(f: &[u8], me: [u8; 6]) -> Option<&'static str> {
    if f.len() < 42 || f[0..6] != me {
        return None;
    }
    let arp = f[12..14] == [0x08, 0x06]
        && f[14..22] == [0, 1, 8, 0, 6, 4, 0, 2]
        && (f[28..32] == ROUTER || f[28..32] == TEST_ROUTER)
        && f[32..38] == me
        && f[38..42] == GUEST;
    // IPv6, ICMPv6 (next header 58), hop limit 255, type 134: a router advertisement.
    let advert =
        f.len() >= 58 && f[12..14] == [0x86, 0xdd] && f[20] == 58 && f[21] == 255 && f[54] == 134;
    if arp {
        Some("ARP")
    } else if advert {
        Some("a router solicitation")
    } else {
        None
    }
}

/// Asks for the router, all three ways, until one answers, at most [`ANSWER_MS`]. Answers how
/// it was found.
fn arp(o: &mut Open, about: &NetInfo) -> Result<&'static str, String> {
    let me = about.address;
    let slirp = arp_request(me, ROUTER);
    let test = arp_request(me, TEST_ROUTER);
    let solicit = router_solicitation(me);
    let mut buf = alloc::vec![0u8; o.client.layout().max_frame()];
    let end = time::after_ms(ANSWER_MS);
    let mut next_ask = 0;
    let mut seen = 0;
    loop {
        if time::now() >= next_ask {
            o.client.collect_sent().map_err(|e| format!("slots sent: {e:?}"))?;
            for question in [&slirp[..], &test[..], &solicit[..]] {
                o.client.send(question).map_err(|e| format!("sending: {e:?}"))?;
            }
            o.ring()?;
            next_ask = time::after_ms(ASK_EVERY_MS);
        }
        while let Some(f) = o.client.receive(&mut buf).map_err(|e| format!("receiving: {e:?}"))? {
            seen += 1;
            if let Some(how) = answer(&buf[..f.len], me) {
                o.ring()?;
                return Ok(how);
            }
        }
        o.ring()?;
        if time::now() >= end {
            return Err(format!(
                "no answer from the router in {ANSWER_MS} ms ({seen} other frames)"
            ));
        }
        let _ = o.to_service.wait(next_ask.min(end));
    }
}
