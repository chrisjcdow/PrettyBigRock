// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Planning the periodic schedule (note 0029, section 3).
//!
//! The controller's **frame list** has an entry for each millisecond, pointing at the queue
//! heads of the interrupt endpoints to poll in that millisecond, chained one after another. An
//! endpoint polled every *n* milliseconds (*n* a power of two from 1 to 32) is in every *n*th
//! entry, from an **offset** chosen to keep the busiest millisecond as quiet as can be. In each
//! entry's chain the longest intervals come first, so chains share their tails: the
//! every-millisecond queue heads are the tail of every chain. That makes each queue head's own
//! link the same in every chain it is in, which is what lets one queue head be in many chains.
//!
//! Since the longest interval is 32, entry *f* of the 1024 has the chain of `f % 32`.

use alloc::vec::Vec;

/// The longest interval, and so how many different chains there are.
pub const SPAN: usize = 32;
/// The most endpoints one millisecond polls (there is no full bandwidth accounting in M7).
pub const MAX_PER_FRAME: usize = 16;
/// The microframes an endpoint may start in (four, so that a split transaction's answer can be
/// collected in the three after the next).
pub const START_MICROFRAMES: u8 = 4;

/// Where an endpoint was put.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    /// Its interval, in milliseconds.
    pub interval: u8,
    /// The first of the 32 chains it is in.
    pub offset: u8,
    /// The microframe it starts in.
    pub microframe: u8,
}

/// Every millisecond already polls [`MAX_PER_FRAME`] endpoints where this one would go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Full;

/// The interrupt endpoints in the schedule, by the caller's numbers for them.
#[derive(Default)]
pub struct Periodic {
    entries: Vec<(u32, Placement)>,
}

impl Periodic {
    /// An empty schedule.
    pub fn new() -> Periodic {
        Periodic { entries: Vec::new() }
    }

    fn in_chain(p: &Placement, chain: usize) -> bool {
        chain % usize::from(p.interval) == usize::from(p.offset)
    }

    fn load(&self, chain: usize) -> usize {
        self.entries.iter().filter(|(_, p)| Self::in_chain(p, chain)).count()
    }

    fn microframe_load(&self, chain: usize, microframe: u8) -> usize {
        self.entries
            .iter()
            .filter(|(_, p)| Self::in_chain(p, chain) && p.microframe == microframe)
            .count()
    }

    /// Plans endpoint `id`, to be polled every `interval_ms` (rounded down to a power of two
    /// from 1 to 32).
    pub fn add(&mut self, id: u32, interval_ms: u32) -> Result<Placement, Full> {
        let ms = interval_ms.clamp(1, SPAN as u32);
        let interval = (1u32 << (31 - ms.leading_zeros())) as usize;
        let chains = |offset: usize| (offset..SPAN).step_by(interval);
        // The offset whose busiest millisecond is least busy (the first such).
        let (offset, worst) = (0..interval)
            .map(|o| (o, chains(o).map(|c| self.load(c)).max().unwrap_or(0)))
            .min_by_key(|&(o, worst)| (worst, o))
            .unwrap_or((0, 0));
        if worst >= MAX_PER_FRAME {
            return Err(Full);
        }
        let microframe = (0..START_MICROFRAMES)
            .min_by_key(|&u| {
                (chains(offset).map(|c| self.microframe_load(c, u)).max().unwrap_or(0), u)
            })
            .unwrap_or(0);
        let p = Placement { interval: interval as u8, offset: offset as u8, microframe };
        self.entries.push((id, p));
        // Longest interval first; then by offset and number, so the order is always the same.
        self.entries.sort_by_key(|(id, p)| (core::cmp::Reverse(p.interval), p.offset, *id));
        Ok(p)
    }

    /// Takes endpoint `id` out of the plan.
    pub fn remove(&mut self, id: u32) {
        self.entries.retain(|(i, _)| *i != id);
    }

    /// The first queue head of each of the 32 chains.
    pub fn heads(&self) -> [Option<u32>; SPAN] {
        core::array::from_fn(|c| {
            self.entries.iter().find(|(_, p)| Self::in_chain(p, c)).map(|(id, _)| *id)
        })
    }

    /// The queue head after `id` in every chain `id` is in.
    pub fn next(&self, id: u32) -> Option<u32> {
        let at = self.entries.iter().position(|(i, _)| *i == id)?;
        let mine = self.entries[at].1;
        self.entries[at + 1..]
            .iter()
            .find(|(_, p)| Self::in_chain(p, usize::from(mine.offset)))
            .map(|(id, _)| *id)
    }

    /// Every endpoint planned, with where it is.
    pub fn entries(&self) -> impl Iterator<Item = (u32, Placement)> + '_ {
        self.entries.iter().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Follows chain `c` from its head, as the controller would.
    fn walk(p: &Periodic, c: usize) -> Vec<u32> {
        let mut out = Vec::new();
        let mut at = p.heads()[c];
        while let Some(id) = at {
            out.push(id);
            assert!(out.len() <= 64, "a loop in chain {c}");
            at = p.next(id);
        }
        out
    }

    #[test]
    fn every_chain_holds_exactly_the_endpoints_due_then() {
        let mut p = Periodic::new();
        let intervals = [8, 1, 32, 4, 8, 2, 16, 10, 1, 32, 255, 3];
        for (id, &ms) in intervals.iter().enumerate() {
            p.add(id as u32, ms).unwrap();
        }
        for c in 0..SPAN {
            let chain = walk(&p, c);
            let due: Vec<u32> = p
                .entries()
                .filter(|(_, pl)| c % usize::from(pl.interval) == usize::from(pl.offset))
                .map(|(id, _)| id)
                .collect();
            let mut sorted = chain.clone();
            sorted.sort();
            let mut due_sorted = due.clone();
            due_sorted.sort();
            assert_eq!(sorted, due_sorted, "chain {c}");
            // Longest intervals first.
            let ints: Vec<u8> = chain
                .iter()
                .map(|id| p.entries().find(|(i, _)| i == id).unwrap().1.interval)
                .collect();
            assert!(ints.windows(2).all(|w| w[0] >= w[1]), "chain {c}: {ints:?}");
        }
    }

    #[test]
    fn intervals_are_rounded_down_and_spread_out() {
        let mut p = Periodic::new();
        // 10 ms becomes 8; 255 becomes 32; 0 becomes 1.
        assert_eq!(p.add(1, 10).unwrap().interval, 8);
        assert_eq!(p.add(2, 255).unwrap().interval, 32);
        assert_eq!(p.add(3, 0).unwrap().interval, 1);
        // Four endpoints every 4 ms go in four different milliseconds.
        let mut q = Periodic::new();
        let offsets: Vec<u8> = (0..4).map(|i| q.add(i, 4).unwrap().offset).collect();
        assert_eq!(offsets, [0, 1, 2, 3]);
        // Then the microframes spread: a fifth shares a millisecond but not a microframe.
        let fifth = q.add(9, 4).unwrap();
        assert_eq!((fifth.offset, fifth.microframe), (0, 1));
    }

    #[test]
    fn a_full_millisecond_refuses_another() {
        let mut p = Periodic::new();
        for id in 0..MAX_PER_FRAME as u32 {
            p.add(id, 1).unwrap();
        }
        assert_eq!(p.add(99, 32), Err(Full));
        p.remove(3);
        assert!(p.add(99, 32).is_ok());
        assert_eq!(p.add(100, 1), Err(Full));
    }

    #[test]
    fn taking_one_out_leaves_the_chains_whole() {
        let mut p = Periodic::new();
        for (id, ms) in [(1, 1), (2, 8), (3, 2), (4, 32)] {
            p.add(id, ms).unwrap();
        }
        p.remove(3);
        for c in 0..SPAN {
            assert!(!walk(&p, c).contains(&3));
            assert_eq!(walk(&p, c).last(), Some(&1), "the 1 ms endpoint is every chain's tail");
        }
    }
}
