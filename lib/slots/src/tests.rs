// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

use super::*;

/// What is in a slot, as far as starting goes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Holds {
    Works(u32),
    /// Its files are right, but it never comes to a good start.
    Hangs(u32),
    /// Half written: its files aren't what its manifest says.
    Torn,
}

/// A disk whose power can go at any write: after `power` of them, the next is torn.
#[derive(Clone, Debug)]
struct Disk {
    copies: [[u8; SECTOR]; COPIES],
    slots: [Holds; 2],
    power: usize,
    /// The slot whose system runs.
    running: Slot,
}

#[derive(Debug, PartialEq)]
struct PowerCut;

impl Disk {
    fn new() -> Disk {
        let mut d = Disk {
            copies: [[0; SECTOR]; COPIES],
            slots: [Holds::Works(1), Holds::Torn],
            power: usize::MAX,
            running: Slot::A,
        };
        assert!(d.write(&State::new()).is_ok());
        d
    }

    fn spend(&mut self) -> bool {
        let on = self.power > 0;
        self.power = self.power.saturating_sub(1);
        on
    }

    fn write(&mut self, s: &State) -> Result<(), PowerCut> {
        let (copy, bytes) = s.to_write();
        if self.spend() {
            self.copies[copy] = bytes;
            return Ok(());
        }
        // (A sector is written whole or not on a good disk; this one does worse.)
        self.copies[copy][..100].copy_from_slice(&bytes[..100]);
        self.copies[copy][100..].fill(0xAA);
        Err(PowerCut)
    }

    fn fill(&mut self, slot: Slot, with: Holds) -> Result<(), PowerCut> {
        let on = self.spend();
        self.slots[slot as usize] = if on { with } else { Holds::Torn };
        if on { Ok(()) } else { Err(PowerCut) }
    }

    fn state(&self) -> State {
        State::read(&self.copies).expect("one copy is always whole")
    }

    /// The update service's `install`.
    fn install(&mut self, with: Holds) -> Result<(), PowerCut> {
        let mut s = self.state();
        if let Some(c) = s.clear() {
            self.write(&c)?;
            s = c;
        }
        self.fill(s.target(self.running).expect("a good system runs"), with)?;
        self.write(&s.installed())
    }

    /// A start: the loader, then the system until its good start is written down. Answers the
    /// version that runs, `None` if it hangs.
    fn start(&mut self) -> Result<Option<u32>, PowerCut> {
        let s = self.state();
        let go = s.start();
        if let Some(w) = go.write_first {
            self.write(&w)?;
        }
        let slot = match self.slots[go.slot as usize] {
            Holds::Torn => go.slot.other(),
            _ => go.slot,
        };
        self.running = slot;
        match self.slots[slot as usize] {
            Holds::Torn => panic!("nothing to start: {self:?}"),
            Holds::Hangs(_) => Ok(None),
            Holds::Works(v) => {
                if let Some(g) = self.state().good(slot) {
                    self.write(&g)?;
                }
                Ok(Some(v))
            }
        }
    }
}

#[test]
fn a_good_update_is_tried_and_kept() {
    let mut d = Disk::new();
    assert!(matches!(d.start(), Ok(Some(1))));
    assert!(d.install(Holds::Works(2)).is_ok());
    assert_eq!(d.state().start().slot, Slot::B);
    assert!(matches!(d.start(), Ok(Some(2))));
    assert_eq!((d.state().in_use, d.state().update), (Slot::B, Try::None));
    // And the next goes to the other slot.
    assert!(d.install(Holds::Works(3)).is_ok());
    assert!(matches!(d.start(), Ok(Some(3))));
    assert_eq!(d.state().in_use, Slot::A);
}

#[test]
fn an_update_that_hangs_is_tried_once() {
    let mut d = Disk::new();
    assert!(d.install(Holds::Hangs(2)).is_ok());
    assert!(matches!(d.start(), Ok(None)));
    assert!(d.state().start().failed, "and the next start can say so");
    for _ in 0..3 {
        assert!(matches!(d.start(), Ok(Some(1))));
    }
    // The old system coming to a good start doesn't make the update good.
    assert_eq!(d.state().in_use, Slot::A);
    // A better one can still come.
    assert!(d.install(Holds::Works(3)).is_ok());
    assert!(!d.state().start().failed);
    assert!(matches!(d.start(), Ok(Some(3))));
}

/// The power goes at every possible write, twice, in a life of good and bad updates: the machine
/// always starts a system that works, at the latest at the second start.
#[test]
fn whenever_the_power_goes_a_working_system_starts() {
    let updates =
        [Holds::Works(2), Holds::Hangs(3), Holds::Works(4), Holds::Hangs(5), Holds::Works(6)];
    for first in 0..40 {
        for second in 0..20 {
            let mut d = Disk::new();
            let mut newest_good = 1;
            d.power = first;
            let mut cuts = [second, usize::MAX].into_iter();
            for u in updates {
                if d.install(u).is_err() {
                    d.power = cuts.next().unwrap();
                }
                let mut ran = None;
                let mut hung = 0;
                while ran.is_none() {
                    match d.start() {
                        Ok(v) => {
                            ran = v;
                            hung += usize::from(v.is_none());
                        }
                        Err(PowerCut) => d.power = cuts.next().unwrap(),
                    }
                    assert!(hung <= 1, "cuts at {first} and {second}: a bad update tried twice");
                }
                let ran = ran.unwrap();
                assert!(ran >= newest_good, "cuts at {first} and {second}: back to {ran}");
                assert!([1, 2, 4, 6].contains(&ran));
                newest_good = ran;
            }
        }
    }
}

#[test]
fn a_new_update_over_one_that_waits_is_not_tried_half_written() {
    let mut d = Disk::new();
    assert!(d.install(Holds::Works(2)).is_ok());
    // The second install: its first write says "nothing to try", its second is the slot.
    d.power = 1;
    assert!(d.install(Holds::Works(3)).is_err());
    d.power = usize::MAX;
    assert_eq!(d.state().start(), Start { slot: Slot::A, write_first: None, failed: false });
}

/// The running system is never written over: not on its try, and not after falling back.
#[test]
fn an_update_never_goes_where_the_running_system_is() {
    let s = State::new().installed();
    let s = s.start().write_first.unwrap();
    // B runs on its one try; A is still the slot in use.
    assert_eq!(s.target(Slot::B), None);
    let s = s.good(Slot::B).unwrap();
    assert_eq!(s.target(Slot::B), Some(Slot::A));
    assert_eq!(s.good(Slot::B), None, "nothing more to write down");
}

/// The files of the slot in use are damaged (a failing stick, say): the other's system starts, and
/// once it is seen to work it is the one in use, so that it can be updated again.
#[test]
fn falling_back_from_a_damaged_slot_lasts() {
    let mut d = Disk::new();
    assert_eq!(d.install(Holds::Works(2)), Ok(()));
    assert_eq!(d.start(), Ok(Some(2)));
    d.slots[Slot::B as usize] = Holds::Torn;
    assert_eq!(d.start(), Ok(Some(1)));
    assert_eq!(d.state().in_use, Slot::A);
    assert_eq!(d.install(Holds::Works(3)), Ok(()));
    assert_eq!(d.start(), Ok(Some(3)));
}

#[test]
fn damaged_copies_are_not_believed() {
    let s = State::new().installed();
    let (copy, bytes) = s.to_write();
    assert_eq!(copy, 1);
    assert_eq!(State::decode(&bytes), Some(s));
    for i in 0..SECTOR {
        for bit in 0..8 {
            let mut b = bytes;
            b[i] ^= 1 << bit;
            assert_eq!(State::decode(&b), None, "byte {i}");
        }
    }
    let old = State::new().to_write().1;
    assert_eq!(State::read(&[old, bytes]), Some(s));
    assert_eq!(State::read(&[old, [0; SECTOR]]), Some(State::new()));
    assert_eq!(State::read(&[[0; SECTOR], bytes]), Some(s));
    assert_eq!(State::read(&[[0; SECTOR]; 2]), None);
}
