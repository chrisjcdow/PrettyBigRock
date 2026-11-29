// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The host driver's two allocators over its DMA memory (note 0029, section 3): a pool of
//! 64-byte **slots** for queue heads and transfer descriptors, and a pool of 4 KiB **pages** for
//! data. Both are the same [`Pool`] of numbered units.
//!
//! The rule most likely to be broken by a change: the controller may still be reading a queue
//! head (and what hangs from it) for a while after it is taken out of a schedule, so that memory
//! mustn't be used again until the controller has certainly moved on. For the asynchronous
//! schedule, that is when it answers the **doorbell**; for the periodic schedule, when two
//! milliseconds have passed on its frame counter. So a unit taken out of a schedule can't be
//! freed directly: it is [`retire`](Pool::retire)d with the event to wait for, and only
//! [`doorbell_answered`](Pool::doorbell_answered) or [`frame`](Pool::frame) frees it.

use alloc::vec::Vec;

/// What a retired unit waits for before it may be used again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// The next doorbell the controller answers that was rung after the unit was retired.
    Doorbell,
    /// Two frames after the frame given (the controller's frame number, 0 to 2047).
    AfterFrame(u16),
}

/// How the controller's frame number wraps: `FRINDEX` counts microframes in 14 bits, so frames
/// in 11.
pub const FRAMES: u16 = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    /// Retired before doorbell number `n` was rung.
    Doorbell(u32),
    Frame(u16),
}

/// A pool of `count` numbered units.
pub struct Pool {
    free: Vec<u16>,
    waiting: Vec<(u16, Wait)>,
    /// The doorbell retirements are waiting for: the one that will be rung next.
    next_ring: u32,
    /// The doorbell rung and not yet answered.
    ringing: Option<u32>,
    count: usize,
}

impl Pool {
    /// A pool of units 0 to `count - 1`, all free.
    pub fn new(count: u16) -> Pool {
        // Handed out lowest first, so that the free list is a stack with 0 on top.
        Pool {
            free: (0..count).rev().collect(),
            waiting: Vec::new(),
            next_ring: 0,
            ringing: None,
            count: usize::from(count),
        }
    }

    /// A free unit.
    pub fn take(&mut self) -> Option<u16> {
        self.free.pop()
    }

    /// `n` free units, or none if there aren't that many.
    pub fn take_many(&mut self, n: usize) -> Option<Vec<u16>> {
        if self.free.len() < n {
            return None;
        }
        Some((0..n).filter_map(|_| self.free.pop()).collect())
    }

    /// How many units are free now.
    pub fn free_count(&self) -> usize {
        self.free.len()
    }

    /// Frees a unit the controller has never been given, or has certainly finished with (a
    /// transfer it marked done, in a queue head still in its schedule).
    pub fn free(&mut self, unit: u16) {
        debug_assert!(usize::from(unit) < self.count);
        debug_assert!(!self.free.contains(&unit) && !self.waiting.iter().any(|w| w.0 == unit));
        self.free.push(unit);
    }

    /// Retires a unit the controller may still be reading.
    pub fn retire(&mut self, unit: u16, release: Release) {
        debug_assert!(usize::from(unit) < self.count);
        let wait = match release {
            Release::Doorbell => Wait::Doorbell(self.next_ring),
            Release::AfterFrame(f) => Wait::Frame(f % FRAMES),
        };
        self.waiting.push((unit, wait));
    }

    /// True if the doorbell should be rung now: something waits for it and it isn't already
    /// ringing. The caller rings it, and calls [`doorbell_answered`](Pool::doorbell_answered)
    /// when the controller answers.
    pub fn ring(&mut self) -> bool {
        if self.ringing.is_some() {
            return false;
        }
        let n = self.next_ring;
        if !self.waiting.iter().any(|w| w.1 == Wait::Doorbell(n)) {
            return false;
        }
        self.ringing = Some(n);
        self.next_ring = n.wrapping_add(1);
        true
    }

    /// True if a doorbell is ringing and not yet answered.
    pub fn ringing(&self) -> bool {
        self.ringing.is_some()
    }

    /// The controller answered the doorbell: everything retired before it was rung is free.
    pub fn doorbell_answered(&mut self) {
        let Some(n) = self.ringing.take() else { return };
        let free = &mut self.free;
        self.waiting.retain(|&(unit, wait)| match wait {
            Wait::Doorbell(m) if m == n => {
                free.push(unit);
                false
            }
            _ => true,
        });
    }

    /// The controller's frame number is now `now`: everything retired at least two frames ago
    /// is free.
    pub fn frame(&mut self, now: u16) {
        let now = now % FRAMES;
        let free = &mut self.free;
        self.waiting.retain(|&(unit, wait)| match wait {
            Wait::Frame(f) if (now + FRAMES - f) % FRAMES >= 2 => {
                free.push(unit);
                false
            }
            _ => true,
        });
    }

    /// True if `unit` was retired and is still waiting to be freed.
    pub fn is_waiting(&self, unit: u16) -> bool {
        self.waiting.iter().any(|w| w.0 == unit)
    }

    /// True if any unit waits for the frame counter.
    pub fn waiting_for_frames(&self) -> bool {
        self.waiting.iter().any(|w| matches!(w.1, Wait::Frame(_)))
    }

    /// The controller has stopped (or was reset): nothing it read is in use any more.
    pub fn controller_stopped(&mut self) {
        let free = &mut self.free;
        for (unit, _) in self.waiting.drain(..) {
            free.push(unit);
        }
        self.ringing = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_are_handed_out_lowest_first_and_freed() {
        let mut p = Pool::new(4);
        assert_eq!(p.take(), Some(0));
        assert_eq!(p.take_many(2), Some(alloc::vec![1, 2]));
        assert_eq!(p.take_many(2), None);
        assert_eq!(p.take(), Some(3));
        assert_eq!(p.take(), None);
        p.free(2);
        assert_eq!(p.take(), Some(2));
    }

    #[test]
    fn a_unit_retired_for_the_doorbell_waits_for_the_next_answer() {
        let mut p = Pool::new(3);
        let a = p.take().unwrap();
        // Nothing to ring for yet.
        assert!(!p.ring());
        p.retire(a, Release::Doorbell);
        assert_eq!(p.free_count(), 2);
        // An answer to a doorbell nobody rang frees nothing.
        p.doorbell_answered();
        assert_eq!(p.free_count(), 2);
        assert!(p.ring());
        assert!(!p.ring(), "rung once only");
        // Retired after the bell was rung: the controller may have read it after it started
        // answering, so it waits for the next one.
        let b = p.take().unwrap();
        p.retire(b, Release::Doorbell);
        p.doorbell_answered();
        assert_eq!(p.free_count(), 2, "only a is free");
        assert!(p.ring());
        p.doorbell_answered();
        assert_eq!(p.free_count(), 3);
    }

    #[test]
    fn a_unit_retired_for_frames_waits_two_and_survives_the_wrap() {
        let mut p = Pool::new(2);
        let a = p.take().unwrap();
        p.retire(a, Release::AfterFrame(2047));
        p.frame(2047);
        p.frame(0);
        assert_eq!(p.free_count(), 1);
        assert!(p.waiting_for_frames());
        p.frame(1);
        assert_eq!(p.free_count(), 2);
        assert!(!p.waiting_for_frames());
        // A doorbell frees nothing that waits for frames.
        let b = p.take().unwrap();
        p.retire(b, Release::AfterFrame(10));
        assert!(!p.ring());
        p.doorbell_answered();
        assert_eq!(p.free_count(), 1);
    }

    #[test]
    fn a_stopped_controller_frees_everything() {
        let mut p = Pool::new(2);
        let a = p.take().unwrap();
        let b = p.take().unwrap();
        p.retire(a, Release::Doorbell);
        assert!(p.ring());
        p.retire(b, Release::AfterFrame(5));
        p.controller_stopped();
        assert_eq!(p.free_count(), 2);
        assert!(!p.ringing());
    }
}
