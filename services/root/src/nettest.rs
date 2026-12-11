// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The network card test (docs/design/0037-network-devices.md, "Testing"), before the network
//! stack exists: the self-test plays the network service itself, opening `pbr.net` and moving
//! raw Ethernet frames through the packet area with `pbr-netdev`.
//!
//! It asks QEMU's built-in router "who has 10.0.2.2?" with an **ARP** request (Ethernet's way of
//! finding the hardware address that goes with an IPv4 address: a broadcast question, and an
//! answer from the machine that has it) and checks the answer. Then it behaves as a hostile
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

/// QEMU's user-mode network (slirp): the router's address and the one it gives the guest.
const ROUTER: [u8; 4] = [10, 0, 2, 2];
const GUEST: [u8; 4] = [10, 0, 2, 15];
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
    arp(&mut o, &about)?;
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
    Ok(format!("{model}, an ARP question answered, refusals, and four crashes"))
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

/// An ARP request from us (10.0.2.15) for the router, padded to Ethernet's shortest frame.
fn arp_request(me: [u8; 6]) -> [u8; 60] {
    let mut f = [0u8; 60];
    f[0..6].copy_from_slice(&[0xff; 6]); // to everyone
    f[6..12].copy_from_slice(&me);
    f[12..14].copy_from_slice(&0x0806u16.to_be_bytes()); // ARP
    // Ethernet hardware addresses (1), IPv4 (0x0800), their sizes, and "request" (1).
    f[14..22].copy_from_slice(&[0, 1, 8, 0, 6, 4, 0, 1]);
    f[22..28].copy_from_slice(&me);
    f[28..32].copy_from_slice(&GUEST);
    f[38..42].copy_from_slice(&ROUTER);
    f
}

/// Whether `f` is the router's answer to us: to our address, ARP, a reply, from 10.0.2.2 to
/// 10.0.2.15.
fn is_answer(f: &[u8], me: [u8; 6]) -> bool {
    f.len() >= 42
        && f[0..6] == me
        && f[12..14] == [0x08, 0x06]
        && f[14..22] == [0, 1, 8, 0, 6, 4, 0, 2]
        && f[28..32] == ROUTER
        && f[32..38] == me
        && f[38..42] == GUEST
}

/// Asks who has 10.0.2.2 until the answer comes, at most [`ANSWER_MS`].
fn arp(o: &mut Open, about: &NetInfo) -> Result<(), String> {
    let me = about.address;
    let question = arp_request(me);
    let mut buf = alloc::vec![0u8; o.client.layout().max_frame()];
    let end = time::after_ms(ANSWER_MS);
    let mut next_ask = 0;
    let mut seen = 0;
    loop {
        if time::now() >= next_ask {
            o.client.collect_sent().map_err(|e| format!("slots sent: {e:?}"))?;
            o.client.send(&question).map_err(|e| format!("sending: {e:?}"))?;
            o.ring()?;
            next_ask = time::after_ms(ASK_EVERY_MS);
        }
        while let Some(f) = o.client.receive(&mut buf).map_err(|e| format!("receiving: {e:?}"))? {
            seen += 1;
            if is_answer(&buf[..f.len], me) {
                o.ring()?;
                return Ok(());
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
