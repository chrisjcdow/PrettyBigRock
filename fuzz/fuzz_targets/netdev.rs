// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! A network card's packet area (`lib/netdev`, note 0037): the memory a network driver and the
//! network service share, holding four rings and the slots frames travel in. Each side must
//! survive anything the other writes there, so each is fuzzed against a hostile other side
//! that the input drives: it pushes entries of its choosing into the rings, rewrites ring
//! headers and entries at random, and drains what it's given or not.
//!
//! The promises: no panic and no access outside the area, whatever happens; a side that has
//! said the area is broken is not used again (as the real programs do); and the honest side's
//! own counts stay possible (no more free slots than exist).

#![no_main]

use granite::ring::{Consumer, Producer};
use libfuzzer_sys::fuzz_target;
use pbr_netdev::{AREA_SIZE, Client, Driver, Error, MAX_FRAME, RING_SPACE, SLOT_COUNT};

/// Ring indexes in the area (`send`, `sent`, `empty`, `received`).
const SEND: usize = 0;
const SENT: usize = 1;
const EMPTY: usize = 2;
const RECEIVED: usize = 3;
/// The bytes each ring uses (its header, then 1024 entries of 16 bytes).
const RING_BYTES: usize = 256 + 1024 * 16;

/// A packet area in page-aligned memory.
struct Mem(Vec<u8>);

impl Mem {
    fn new() -> Mem {
        Mem(vec![0; AREA_SIZE + 4096])
    }
    fn base(&mut self) -> *mut u8 {
        let p = self.0.as_mut_ptr();
        // SAFETY: the vector has 4096 bytes to spare.
        unsafe { p.add(p.align_offset(4096)) }
    }
    // Every raw end below uses this test memory: page-aligned, the area's size, alive for the
    // whole run.
    fn producer(&mut self, ring: usize) -> Option<Producer> {
        // SAFETY: as above.
        unsafe { Producer::new(self.base().add(ring * RING_SPACE), RING_BYTES) }.ok()
    }
    fn consumer(&mut self, ring: usize) -> Option<Consumer> {
        // SAFETY: as above.
        unsafe { Consumer::new(self.base().add(ring * RING_SPACE), RING_BYTES) }.ok()
    }
    /// Writes a byte anywhere in the rings' part of the area, as a hostile side may.
    fn poke(&mut self, at: usize, v: u8) {
        let at = at % (4 * RING_SPACE);
        let b = self.base();
        // SAFETY: `at` is inside the area.
        unsafe { b.add(at).write_volatile(v) };
    }
}

/// Reads the input a few bytes at a time, giving zeros when it runs out.
struct Input<'a>(&'a [u8]);

impl Input<'_> {
    fn u8(&mut self) -> Option<u8> {
        let (&b, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(b)
    }
    fn u16(&mut self) -> u16 {
        u16::from(self.u8().unwrap_or(0)) | u16::from(self.u8().unwrap_or(0)) << 8
    }
    fn entry(&mut self) -> [u8; 16] {
        let mut e = [0u8; 16];
        for b in e.iter_mut() {
            *b = self.u8().unwrap_or(0);
        }
        e
    }
}

/// An entry from the input, with its slot number made mostly small.
fn hostile_entry(input: &mut Input) -> [u8; 16] {
    let mut e = input.entry();
    let s = slot(u16::from_le_bytes([e[0], e[1]]));
    e[..2].copy_from_slice(&s.to_le_bytes());
    e
}

/// Small slot numbers mostly, so the honest side's own slots are hit often.
fn slot(raw: u16) -> u16 {
    if raw & 0x8000 != 0 { raw } else { raw % (SLOT_COUNT as u16 + 8) }
}

fuzz_target!(|data: &[u8]| {
    let mut input = Input(data);
    let Some(which) = input.u8() else { return };
    if which & 1 == 0 { hostile_driver(input) } else { hostile_service(input) }
});

/// The service's side against a driver that writes what it likes.
fn hostile_driver(mut input: Input) {
    let mut m = Mem::new();
    let base = m.base();
    // The rings are set up honestly to start with; a hostile driver could set them up wrongly
    // too, which the pokes below reach.
    // SAFETY: test memory, as in `Mem`.
    let Ok(_honest) = (unsafe { Driver::create(base, AREA_SIZE) }) else { return };
    let (Some(mut sent), Some(mut received)) = (m.producer(SENT), m.producer(RECEIVED)) else {
        return;
    };
    let (Some(mut send), Some(mut empty)) = (m.consumer(SEND), m.consumer(EMPTY)) else {
        return;
    };
    // SAFETY: as above.
    let Ok(mut c) = (unsafe { Client::attach(base, AREA_SIZE) }) else { return };
    let mut out = vec![0u8; MAX_FRAME];
    let mut scratch = [0u8; 16];
    for _ in 0..512 {
        let Some(op) = input.u8() else { break };
        let r = match op % 8 {
            0 => {
                let len = usize::from(input.u16()) % (MAX_FRAME + 20);
                match c.send(&vec![0xab; len]) {
                    Err(Error::NoSlot | Error::BadFrame) => Ok(()),
                    r => r,
                }
            }
            1 => c.collect_sent().map(|_| ()),
            2 => c.receive(&mut out).map(|f| {
                if let Some(f) = f {
                    assert!(f.len <= MAX_FRAME);
                }
            }),
            3 => c.fill(),
            4 => {
                let e = hostile_entry(&mut input);
                let _ = sent.push(&e);
                Ok(())
            }
            5 => {
                let e = hostile_entry(&mut input);
                let _ = received.push(&e);
                Ok(())
            }
            6 => {
                let at = usize::from(input.u16()) << 2 | usize::from(op >> 6);
                m.poke(at, input.u8().unwrap_or(0));
                Ok(())
            }
            _ => {
                // Drain what the service lent, as a driver taking it would.
                while send.pop(&mut scratch).is_ok() {}
                while empty.pop(&mut scratch).is_ok() {}
                Ok(())
            }
        };
        assert!(c.free_slots() <= SLOT_COUNT);
        if r.is_err() {
            // Broken: the service stops using the area (and would open the card again).
            break;
        }
    }
}

/// The driver's side against a service that writes what it likes.
fn hostile_service(mut input: Input) {
    let mut m = Mem::new();
    let base = m.base();
    // SAFETY: test memory, as in `Mem`.
    let Ok(mut d) = (unsafe { Driver::create(base, AREA_SIZE) }) else { return };
    let (Some(mut send), Some(mut empty)) = (m.producer(SEND), m.producer(EMPTY)) else {
        return;
    };
    let (Some(mut sent), Some(mut received)) = (m.consumer(SENT), m.consumer(RECEIVED)) else {
        return;
    };
    // What the driver holds, so the honest driver gives back only its own.
    let (mut sending, mut filling) = (Vec::new(), Vec::new());
    let mut scratch = [0u8; 16];
    let mut frame = vec![0u8; MAX_FRAME];
    for _ in 0..512 {
        let Some(op) = input.u8() else { break };
        let r = match op % 8 {
            0 => {
                let e = hostile_entry(&mut input);
                let _ = send.push(&e);
                Ok(())
            }
            1 => {
                let e = hostile_entry(&mut input);
                let _ = empty.push(&e);
                Ok(())
            }
            2 => d.next_send().map(|s| {
                if let Some(s) = s {
                    assert!((usize::from(s.slot)) < SLOT_COUNT);
                    assert!(usize::from(s.len) <= MAX_FRAME);
                    d.read_frame(&s, &mut frame[..usize::from(s.len)]).unwrap();
                    sending.push(s.slot);
                }
            }),
            3 => d.next_empty().map(|s| {
                if let Some(s) = s {
                    assert!(usize::from(s) < SLOT_COUNT);
                    filling.push(s);
                }
            }),
            4 => match sending.pop() {
                Some(s) => d.sent(s, op & 0x80 != 0),
                None => Ok(()),
            },
            5 => match filling.pop() {
                Some(s) => {
                    let len = usize::from(input.u16()) % (MAX_FRAME + 20);
                    // A length the driver should have checked is refused, and the slot stays
                    // its own.
                    match d.received(s, len, 0, 7) {
                        Err(Error::BadFrame) => {
                            filling.push(s);
                            Ok(())
                        }
                        r => r,
                    }
                }
                None => Ok(()),
            },
            6 => {
                let at = usize::from(input.u16()) << 2 | usize::from(op >> 6);
                m.poke(at, input.u8().unwrap_or(0));
                Ok(())
            }
            _ => {
                while sent.pop(&mut scratch).is_ok() {}
                while received.pop(&mut scratch).is_ok() {}
                Ok(())
            }
        };
        if r.is_err() {
            break;
        }
        let (s, f) = d.held();
        assert_eq!((s, f), (sending.len(), filling.len()), "the driver lost count of its slots");
    }
}
