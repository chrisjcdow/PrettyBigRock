// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Both sides together, and each against a hostile other side that writes whatever it likes
//! into the rings (note 0037, "Testing").

use super::*;

/// The area the tests use: a network card's usual 2 MiB.
const AREA_SIZE: usize = 2 << 20;

/// The layout a driver makes of it.
fn lay() -> Layout {
    Layout::plan(AREA_SIZE, SLOT_SIZE).unwrap()
}
fn slots() -> usize {
    lay().slot_count()
}
fn receiving() -> usize {
    lay().receive_slots()
}
fn max_frame() -> usize {
    lay().max_frame()
}
use granite::ring::{Consumer, Producer};

/// A packet area in test memory, page-aligned.
struct Mem(Vec<u8>);

impl Mem {
    fn new() -> Mem {
        Mem(vec![0; AREA_SIZE + 4096])
    }
    fn base(&mut self) -> *mut u8 {
        let p = self.0.as_mut_ptr();
        // SAFETY: the vector has 4096 bytes to spare, so the aligned start is inside it.
        unsafe { p.add(p.align_offset(4096)) }
    }
    // The memory these use is test memory: page-aligned, `AREA_SIZE` bytes, alive for the test.
    fn driver(&mut self) -> Driver {
        // SAFETY: as above.
        unsafe { Driver::create(self.base(), AREA_SIZE) }.unwrap()
    }
    fn client(&mut self) -> Client {
        // SAFETY: as above.
        unsafe { Client::attach(self.base(), AREA_SIZE) }.unwrap()
    }
    /// The hostile side's raw producing end of ring `r`.
    fn raw_producer(&mut self, r: Ring) -> Producer {
        // SAFETY: as above; the ring is inside the area.
        unsafe { Producer::new(self.base().add(lay().ring_offset(r)), lay().ring_bytes()) }.unwrap()
    }
    /// The hostile side's raw consuming end of ring `r`.
    fn raw_consumer(&mut self, r: Ring) -> Consumer {
        // SAFETY: as above.
        unsafe { Consumer::new(self.base().add(lay().ring_offset(r)), lay().ring_bytes()) }.unwrap()
    }
    /// Writes a `u32` into the area at `at`, as a hostile side may.
    fn poke(&mut self, at: usize, v: u32) {
        let b = self.base();
        // SAFETY: the callers pass offsets inside the area.
        unsafe { core::ptr::write_unaligned(b.add(at).cast::<u32>(), v) };
    }
}

fn entry(slot: u16, len: u16, flags: u32) -> [u8; ENTRY_SIZE] {
    let mut e = [0u8; ENTRY_SIZE];
    e[0..2].copy_from_slice(&slot.to_le_bytes());
    e[2..4].copy_from_slice(&len.to_le_bytes());
    e[4..8].copy_from_slice(&flags.to_le_bytes());
    e
}

fn frame(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(31) ^ seed).collect()
}

fn is_broken<T: core::fmt::Debug>(r: Result<T, Error>) -> bool {
    matches!(r, Err(Error::Broken(_)))
}

#[test]
fn layouts_fit_and_say_so() {
    // 2 MiB: rings of 1024 entries, 982 slots of 2 KiB, the last ending inside the area.
    let l = lay();
    assert_eq!((l.slot_count(), l.ring_entries(), l.max_frame()), (982, 1024, 1984));
    assert!(l.slot_offset(l.slot_count() as u16 - 1) + SLOT_SIZE <= AREA_SIZE);
    assert!(l.receive_slots() < l.slot_count());
    // Every size a driver may choose lays out, with more entries than slots, the rings apart
    // and the slots after them; and its header reads back as the same layout.
    for kib in [64usize, 100, 128, 1000, 2048, 2304, 4096, 9000, 16384] {
        for size in [SLOT_SIZE, 4096, MAX_SLOT_SIZE] {
            let len = kib << 10;
            let Ok(l) = Layout::plan(len, size) else {
                assert!(len < 4 * size + (64 << 10), "{kib} KiB of {size}-byte slots");
                continue;
            };
            assert!(l.ring_entries() as usize > l.slot_count() && l.slot_count() <= MAX_SLOTS);
            assert!(l.ring_offset(Ring::Received) + l.ring_bytes() <= l.slot_offset(0));
            assert!(l.slot_offset(l.slot_count() as u16 - 1) + size <= len);
            assert_eq!(Layout::read(&l.encode(), len), Ok(l));
            // Not one slot more would have fitted.
            assert!(l.slot_count() == MAX_SLOTS || Layout::read(&more(&l, 1), len).is_err());
        }
    }
    assert_eq!(Layout::plan(MIN_AREA - 1, SLOT_SIZE), Err(Error::BadArea));
    assert_eq!(Layout::plan(MAX_AREA + 1, SLOT_SIZE), Err(Error::BadArea));
    assert_eq!(Layout::plan(AREA_SIZE, 3000), Err(Error::BadArea));
}

/// `l`'s header with its slot count changed by `by`.
fn more(l: &Layout, by: i32) -> [u8; HEADER_BYTES] {
    let mut h = l.encode();
    let n = (l.slot_count() as i32 + by) as u32;
    h[12..16].copy_from_slice(&n.to_le_bytes());
    h
}

/// A hostile driver's header: anything but exactly what a driver works out is refused.
#[test]
fn the_service_refuses_a_wrong_header() {
    let l = lay();
    let good = l.encode();
    let mut cases: Vec<(&str, [u8; HEADER_BYTES])> = Vec::new();
    let mut set = |what, at: usize, v: u32| {
        let mut h = good;
        h[at..at + 4].copy_from_slice(&v.to_le_bytes());
        cases.push((what, h));
    };
    set("magic", 0, 0);
    set("version", 4, 2);
    set("a slot size not a power of two", 8, 3000);
    set("slots too small", 8, 1024);
    set("slots too big", 8, 32768);
    set("more slots than fit", 12, 2000);
    set("one slot", 12, 1);
    set("headroom", 16, 32);
    set("ring entries", 20, 512);
    set("ring entries not more than slots", 20, 982);
    set("rings elsewhere", 24, 8192);
    set("ring space", 28, 4096);
    set("slots elsewhere", 32, 0);
    set("reserved bytes", 40, 1);
    for (what, h) in cases {
        assert!(Layout::read(&h, AREA_SIZE).is_err(), "{what}");
    }
    // A header that fits a bigger area than the memory given.
    let big = Layout::plan(4 << 20, SLOT_SIZE).unwrap();
    assert!(Layout::read(&big.encode(), AREA_SIZE).is_err());
    assert!(Layout::read(&good, MAX_AREA + 4096).is_err());
    // Fewer slots with the rings left as they were for more: every field must be what the
    // slot count gives.
    assert!(Layout::read(&more(&l, -500), AREA_SIZE).is_err());
}

#[test]
fn frames_go_both_ways_and_slots_come_back() {
    let mut m = Mem::new();
    let mut d = m.driver();
    let mut c = m.client();
    c.fill().unwrap();
    assert_eq!(c.free_slots(), slots() - receiving());

    // Sending: the driver sees each frame as it was written, in order.
    for i in 0..300usize {
        c.send(&frame(MIN_FRAME + i, i as u8)).unwrap();
    }
    let mut out = vec![0u8; max_frame()];
    for i in 0..300usize {
        let s = d.next_send().unwrap().unwrap();
        assert_eq!(usize::from(s.len), MIN_FRAME + i);
        d.read_frame(&s, &mut out[..usize::from(s.len)]).unwrap();
        assert_eq!(out[..usize::from(s.len)], frame(MIN_FRAME + i, i as u8));
        d.sent(s.slot, i % 7 != 0).unwrap();
    }
    assert_eq!(d.next_send(), Ok(None));
    let (sent, refused) = c.collect_sent().unwrap();
    assert_eq!((sent, refused), (300 - 43, 43));
    assert_eq!(c.free_slots(), slots() - receiving());

    // Receiving: the driver fills every slot it was lent, and the service gets the frames and
    // lends the slots again, many times round.
    for round in 0..5u8 {
        let mut slots = Vec::new();
        while let Some(slot) = d.next_empty().unwrap() {
            slots.push(slot);
        }
        assert_eq!(slots.len(), receiving());
        for (i, slot) in slots.iter().enumerate() {
            let f = frame(60 + i % 1900, round);
            d.write_frame(*slot, &f).unwrap();
            d.received(*slot, f.len(), 0, u64::from(round) << 40 | i as u64).unwrap();
        }
        for i in 0..receiving() {
            let got = c.receive(&mut out).unwrap().unwrap();
            assert_eq!(out[..got.len], frame(60 + i % 1900, round));
            assert_eq!(got.time, u64::from(round) << 40 | i as u64);
        }
        assert_eq!(c.receive(&mut out), Ok(None));
    }
    // The slots were lent again: they wait in the empty ring until the driver takes them.
    assert_eq!(d.held(), (0, 0));
    while d.next_empty().unwrap().is_some() {}
    assert_eq!(d.held(), (0, receiving()));
}

#[test]
fn doorbells_only_when_asked() {
    let mut m = Mem::new();
    let mut d = m.driver();
    let mut c = m.client();
    // A fresh driver asks to be told of the first slots and frames...
    c.fill().unwrap();
    c.send(&frame(60, 1)).unwrap();
    assert_eq!(c.take_doorbell(), to_driver::EMPTY | to_driver::SEND);
    // ...but once it has taken a frame (and so isn't waiting), not of more, until it has found
    // a ring empty again.
    while d.next_empty().unwrap().is_some() {}
    let first = d.next_send().unwrap().unwrap();
    assert_eq!(first.len, 60);
    c.send(&frame(60, 9)).unwrap();
    assert_eq!(c.take_doorbell(), 0);
    let extra = d.next_send().unwrap().unwrap();
    d.sent(extra.slot, true).unwrap();
    assert_eq!(d.next_send(), Ok(None));
    c.send(&frame(60, 2)).unwrap();
    assert_eq!(c.take_doorbell(), to_driver::SEND);
    // ...and the service's receive finding nothing asks the driver to ring.
    let mut out = vec![0u8; max_frame()];
    assert_eq!(c.receive(&mut out), Ok(None));
    let slot = d.next_empty().unwrap();
    assert_eq!(slot, None, "all lent slots were taken already");
    d.sent(first.slot, true).unwrap();
    assert_eq!(d.take_doorbell(), 0, "the service never waited for sent slots");
    // Once it has, the driver rings.
    assert_eq!(c.collect_sent(), Ok((2, 0)));
    let second = d.next_send().unwrap().unwrap();
    d.sent(second.slot, true).unwrap();
    assert_eq!(d.take_doorbell(), to_service::SENT);
}

#[test]
fn the_service_runs_out_of_slots_and_gets_them_back() {
    let mut m = Mem::new();
    let mut d = m.driver();
    let mut c = m.client();
    for _ in 0..slots() {
        c.send(&frame(100, 0)).unwrap();
    }
    assert_eq!(c.send(&frame(100, 0)), Err(Error::NoSlot));
    let s = d.next_send().unwrap().unwrap();
    d.sent(s.slot, true).unwrap();
    assert_eq!(c.collect_sent(), Ok((1, 0)));
    c.send(&frame(100, 0)).unwrap();
}

#[test]
fn bad_frames_and_areas_are_refused() {
    let mut m = Mem::new();
    let mut d = m.driver();
    let mut c = m.client();
    assert_eq!(c.send(&[0; MIN_FRAME - 1]), Err(Error::BadFrame));
    assert_eq!(c.send(&vec![0; max_frame() + 1]), Err(Error::BadFrame));
    assert_eq!(c.receive(&mut [0; 100]), Err(Error::BadFrame));
    // The driver's own mistakes: a slot it doesn't hold; a length it should have checked.
    assert_eq!(d.sent(3, true), Err(Error::NotHeld));
    c.fill().unwrap();
    let slot = d.next_empty().unwrap().unwrap();
    assert_eq!(d.sent(slot, true), Err(Error::NotHeld));
    assert_eq!(d.received(slot, 4, 0, 0), Err(Error::BadFrame));
    assert_eq!(d.received(slot, max_frame() + 1, 0, 0), Err(Error::BadFrame));
    d.received(slot, MIN_FRAME, 0, 0).unwrap(); // still the driver's, so it can give it back
    assert_eq!(d.write_frame(slot, &[0; 20]), Err(Error::NotHeld));

    let base = m.base();
    // SAFETY: test memory, as in `Mem`.
    unsafe {
        assert!(matches!(Driver::create(base, MIN_AREA - 1), Err(Error::BadArea)));
        assert!(matches!(Client::attach(base.add(64), AREA_SIZE), Err(Error::BadArea)));
    }
}

/// A hostile service: the driver must refuse every slot and length it shouldn't use.
#[test]
fn the_driver_refuses_a_hostile_service() {
    let cases: [(&str, Ring, [u8; ENTRY_SIZE]); 6] = [
        ("slot out of range", Ring::Send, entry(slots() as u16, 60, 0)),
        ("slot far out of range", Ring::Empty, entry(u16::MAX, 0, 0)),
        ("frame too short", Ring::Send, entry(1, MIN_FRAME as u16 - 1, 0)),
        ("frame too long", Ring::Send, entry(1, max_frame() as u16 + 1, 0)),
        ("frame longer than a slot", Ring::Send, entry(1, u16::MAX, 0)),
        ("help that isn't on", Ring::Send, entry(1, 60, 1)),
    ];
    for (what, ring, e) in cases {
        let mut m = Mem::new();
        let mut d = m.driver();
        m.raw_producer(ring).push(&e).unwrap();
        let r =
            if ring == Ring::Send { d.next_send().map(|_| ()) } else { d.next_empty().map(|_| ()) };
        assert!(is_broken(r), "{what}: {r:?}");
    }

    // The same slot lent twice, through the same ring or both.
    for (first, second) in
        [(Ring::Send, Ring::Send), (Ring::Empty, Ring::Send), (Ring::Send, Ring::Empty)]
    {
        let mut m = Mem::new();
        let mut d = m.driver();
        m.raw_producer(first).push(&entry(5, 60, 0)).unwrap();
        m.raw_producer(second).push(&entry(5, 60, 0)).unwrap();
        let take = |d: &mut Driver, r: Ring| {
            if r == Ring::Send { d.next_send().map(|_| ()) } else { d.next_empty().map(|_| ()) }
        };
        take(&mut d, first).unwrap();
        assert!(is_broken(take(&mut d, second)), "{first:?} then {second:?}");
    }

    // A slot given back, then lent again: fine.
    let mut m = Mem::new();
    let mut d = m.driver();
    let mut p = m.raw_producer(Ring::Send);
    p.push(&entry(5, 60, 0)).unwrap();
    let s = d.next_send().unwrap().unwrap();
    d.sent(s.slot, true).unwrap();
    p.push(&entry(5, 60, 0)).unwrap();
    assert_eq!(d.next_send().unwrap().map(|s| s.slot), Some(5));

    // A card that sends no more than Ethernet's 1514 bytes refuses a longer frame.
    let mut m2 = Mem::new();
    let mut d2 = m2.driver();
    d2.limit_send(1514);
    let mut p2 = m2.raw_producer(Ring::Send);
    p2.push(&entry(1, 1514, 0)).unwrap();
    assert_eq!(d2.next_send().unwrap().map(|s| s.len), Some(1514));
    p2.push(&entry(2, 1515, 0)).unwrap();
    assert!(is_broken(d2.next_send()));

    // Help, once it's on, is allowed.
    d.allow_flags(4);
    p.push(&entry(6, 60, 4)).unwrap();
    assert_eq!(d.next_send().unwrap().map(|s| s.flags), Some(4));
}

/// A hostile driver: the service must refuse every slot and length it didn't lend.
#[test]
fn the_service_refuses_a_hostile_driver() {
    let mut out = vec![0u8; max_frame()];
    // Each case: a slot to send first (or not), the entry the hostile driver writes, and into
    // which ring.
    let cases: [(&str, Ring, [u8; ENTRY_SIZE]); 6] = [
        ("sent: a slot never lent", Ring::Sent, entry(700, 0, 0)),
        ("sent: a slot lent to fill", Ring::Sent, entry(0, 0, 0)),
        ("sent: out of range", Ring::Sent, entry(slots() as u16, 0, 0)),
        ("received: a slot lent to send", Ring::Received, entry(receiving() as u16, 60, 0)),
        ("received: too long", Ring::Received, entry(0, max_frame() as u16 + 1, 0)),
        ("received: too short", Ring::Received, entry(0, 3, 0)),
    ];
    for (what, ring, e) in cases {
        let mut m = Mem::new();
        let _d = m.driver();
        let mut c = m.client();
        // Slots are used from 0 up: 0 to 511 are lent to fill, 512 to 521 to send, and the
        // rest are the service's.
        c.fill().unwrap();
        for _ in 0..10 {
            c.send(&frame(60, 0)).unwrap();
        }
        m.raw_producer(ring).push(&e).unwrap();
        let r = if ring == Ring::Sent {
            c.collect_sent().map(|_| ())
        } else {
            c.receive(&mut out).map(|_| ())
        };
        assert!(is_broken(r), "{what}: {r:?}");
    }

    // A slot given back twice.
    let mut m = Mem::new();
    let _d = m.driver();
    let mut c = m.client();
    c.send(&frame(60, 0)).unwrap();
    let mut p = m.raw_producer(Ring::Sent);
    p.push(&entry(0, 0, 0)).unwrap();
    p.push(&entry(0, 0, 0)).unwrap();
    assert!(is_broken(c.collect_sent()));
}

/// Ring headers rewritten under each side: it notices, and never reaches outside the area.
#[test]
fn broken_rings_are_noticed() {
    // Fields of a ring's header (note 0008, section 6).
    const HEAD: usize = 64;
    const TAIL: usize = 128;
    let mut out = vec![0u8; max_frame()];

    // A driver that claims far more received entries than the ring holds.
    let mut m = Mem::new();
    let _d = m.driver();
    let mut c = m.client();
    m.poke(lay().ring_offset(Ring::Received) + HEAD, 5000);
    assert!(is_broken(c.receive(&mut out)));

    // A service that consumed entries it was never given (its tail ahead of the head).
    let mut m = Mem::new();
    let mut d = m.driver();
    let mut c = m.client();
    c.fill().unwrap();
    let slot = d.next_empty().unwrap().unwrap();
    m.poke(lay().ring_offset(Ring::Received) + TAIL, 3000);
    assert!(is_broken(d.received(slot, 60, 0, 0)));

    // A service that rewrote a ring's size after it was set up: the driver read the geometry
    // once, so it carries on with the true one; a service attaching to it is refused.
    let mut m = Mem::new();
    let mut d = m.driver();
    m.poke(lay().ring_offset(Ring::Send) + 12, 1 << 20);
    assert_eq!(d.next_send(), Ok(None));
    let base = m.base();
    // SAFETY: test memory, as in `Mem`.
    assert!(is_broken(unsafe { Client::attach(base, AREA_SIZE) }.map(|_| ())));

    // A driver that never set the area up at all.
    let mut m = Mem::new();
    let base = m.base();
    // SAFETY: as above.
    assert!(is_broken(unsafe { Client::attach(base, AREA_SIZE) }.map(|_| ())));

    // A driver whose received entries are 8 bytes, not 16.
    let mut m = Mem::new();
    let _d = m.driver();
    m.poke(lay().ring_offset(Ring::Received) + 8, 8);
    let mut c = m.client();
    m.poke(lay().ring_offset(Ring::Received) + HEAD, 1);
    assert!(is_broken(c.receive(&mut out)));
}

/// Opening again starts afresh: the driver's new rings are empty and every slot is the
/// service's.
#[test]
fn opening_again_starts_afresh() {
    let mut m = Mem::new();
    let mut d = m.driver();
    let mut c = m.client();
    c.fill().unwrap();
    c.send(&frame(60, 0)).unwrap();
    let _ = d.next_empty().unwrap();
    let mut d = m.driver();
    let mut c = m.client();
    assert_eq!(d.held(), (0, 0));
    assert_eq!(d.next_send(), Ok(None));
    assert_eq!(c.free_slots(), slots());
    c.fill().unwrap();
    assert_eq!(d.next_empty().unwrap(), Some(0));
    // The raw consumer helper is there for completeness: a hostile service could read the
    // driver's rings too, which changes nothing for the driver.
    let _ = m.raw_consumer(Ring::Sent);
}
