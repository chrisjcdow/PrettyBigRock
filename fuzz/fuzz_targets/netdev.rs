// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! A network card's packet area (`lib/netdev`, note 0037): the memory a network driver and the
//! network service share, holding a header saying how it is laid out, four rings and the slots
//! frames travel in. The input chooses the area's size, so every layout is reached. Each side must
//! survive anything the other writes there, so each is fuzzed against a hostile other side
//! that the input drives: it pushes entries of its choosing into the rings, rewrites the area's
//! header, ring headers and entries at random, and drains what it's given or not.
//!
//! The promises: no panic and no access outside the area, whatever happens; a side that has
//! said the area is broken is not used again (as the real programs do); and the honest side's
//! own counts stay possible (no more free slots than exist).

#![no_main]

use granite::ring::{Consumer, Producer};
use libfuzzer_sys::fuzz_target;
use pbr_netdev::{Client, Driver, Error, Layout, MAX_SLOT_SIZE, MIN_AREA, Ring, SLOT_SIZE};

/// The largest area tried: big enough for a few thousand slots, small enough to be quick.
const MAX_TRIED: usize = 4 << 20;
/// The longest frame any layout's slots hold, for buffers.
const MAX_FRAME: usize = MAX_SLOT_SIZE;

/// A packet area in page-aligned memory, its size, and how a driver lays it out.
struct Mem {
    bytes: Vec<u8>,
    len: usize,
    layout: Layout,
}

impl Mem {
    /// An area of `len` bytes (made a whole number of pages, and at least the smallest).
    fn new(len: usize) -> Option<Mem> {
        let len = len.clamp(MIN_AREA, MAX_TRIED) & !4095;
        let layout = Layout::plan(len, SLOT_SIZE).ok()?;
        Some(Mem { bytes: vec![0; len + 4096], len, layout })
    }
    fn base(&mut self) -> *mut u8 {
        let p = self.bytes.as_mut_ptr();
        // SAFETY: the vector has 4096 bytes to spare.
        unsafe { p.add(p.align_offset(4096)) }
    }
    // Every raw end below uses this test memory: page-aligned, the area's size, alive for the
    // whole run.
    fn producer(&mut self, ring: Ring) -> Option<Producer> {
        let (at, n) = (self.layout.ring_offset(ring), self.layout.ring_bytes());
        // SAFETY: as above; the ring is inside the area, where the layout puts it.
        unsafe { Producer::new(self.base().add(at), n) }.ok()
    }
    fn consumer(&mut self, ring: Ring) -> Option<Consumer> {
        let (at, n) = (self.layout.ring_offset(ring), self.layout.ring_bytes());
        // SAFETY: as above.
        unsafe { Consumer::new(self.base().add(at), n) }.ok()
    }
    /// Writes a byte anywhere in the header's and rings' part of the area, as a hostile side may.
    fn poke(&mut self, at: usize, v: u8) {
        let at = at % self.layout.slot_offset(0);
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
fn hostile_entry(input: &mut Input, count: usize) -> [u8; 16] {
    let mut e = input.entry();
    let s = slot(u16::from_le_bytes([e[0], e[1]]), count);
    e[..2].copy_from_slice(&s.to_le_bytes());
    e
}

/// Small slot numbers mostly, so the honest side's own slots are hit often.
fn slot(raw: u16, count: usize) -> u16 {
    if raw & 0x8000 != 0 { raw } else { raw % (count as u16 + 8) }
}

fuzz_target!(|data: &[u8]| {
    let mut input = Input(data);
    let Some(which) = input.u8() else { return };
    let Some(m) = Mem::new(usize::from(input.u16()) << 6) else { return };
    if which & 1 == 0 { hostile_driver(m, input) } else { hostile_service(m, input) }
});

/// The service's side against a driver that writes what it likes.
fn hostile_driver(mut m: Mem, mut input: Input) {
    let (base, len, count) = (m.base(), m.len, m.layout.slot_count());
    // The rings are set up honestly to start with; a hostile driver could set them up wrongly
    // too, which the pokes below reach.
    // SAFETY: test memory, as in `Mem`.
    let Ok(_honest) = (unsafe { Driver::create(base, len) }) else { return };
    let (Some(mut sent), Some(mut received)) = (m.producer(Ring::Sent), m.producer(Ring::Received))
    else {
        return;
    };
    let (Some(mut send), Some(mut empty)) = (m.consumer(Ring::Send), m.consumer(Ring::Empty))
    else {
        return;
    };
    // A hostile driver may also write a header of its own before the service reads it.
    let header_pokes = input.u8().unwrap_or(0) % 4;
    for _ in 0..header_pokes {
        let at = usize::from(input.u8().unwrap_or(0)) % 64;
        m.poke(at, input.u8().unwrap_or(0));
    }
    // SAFETY: as above.
    let Ok(mut c) = (unsafe { Client::attach(base, len) }) else { return };
    // Whatever the header said, the service accepted only what fits.
    assert!(
        c.layout().slot_offset(c.layout().slot_count() as u16 - 1) + c.layout().slot_size() <= len
    );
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
                let e = hostile_entry(&mut input, count);
                let _ = sent.push(&e);
                Ok(())
            }
            5 => {
                let e = hostile_entry(&mut input, count);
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
        assert!(c.free_slots() <= c.layout().slot_count());
        if r.is_err() {
            // Broken: the service stops using the area (and would open the card again).
            break;
        }
    }
}

/// The driver's side against a service that writes what it likes.
fn hostile_service(mut m: Mem, mut input: Input) {
    let (base, len, count) = (m.base(), m.len, m.layout.slot_count());
    // SAFETY: test memory, as in `Mem`.
    let Ok(mut d) = (unsafe { Driver::create(base, len) }) else { return };
    assert_eq!(*d.layout(), m.layout);
    let (Some(mut send), Some(mut empty)) = (m.producer(Ring::Send), m.producer(Ring::Empty))
    else {
        return;
    };
    let (Some(mut sent), Some(mut received)) = (m.consumer(Ring::Sent), m.consumer(Ring::Received))
    else {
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
                let e = hostile_entry(&mut input, count);
                let _ = send.push(&e);
                Ok(())
            }
            1 => {
                let e = hostile_entry(&mut input, count);
                let _ = empty.push(&e);
                Ok(())
            }
            2 => d.next_send().map(|s| {
                if let Some(s) = s {
                    assert!((usize::from(s.slot)) < count);
                    assert!(usize::from(s.len) <= MAX_FRAME);
                    d.read_frame(&s, &mut frame[..usize::from(s.len)]).unwrap();
                    sending.push(s.slot);
                }
            }),
            3 => d.next_empty().map(|s| {
                if let Some(s) = s {
                    assert!(usize::from(s) < count);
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
