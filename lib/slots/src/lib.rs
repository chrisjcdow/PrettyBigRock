// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Which of the two systems on the boot partition starts
//! (docs/design/0042-releases-people-can-trust.md, section 5).
//!
//! The boot partition holds two complete systems, in **slots** A and B. An update is written to
//! the one not in use and then tried **once**: if it doesn't come to a good start, the machine is
//! back on the old one at the next start, without anybody doing anything. What makes that
//! certain is the order: the loader writes down that the try is used *before* it starts the new
//! system, so whatever happens then, a crash, a hang or the power going, the next start finds
//! the try used up.
//!
//! What is written down is this [`State`], in one sector. It is kept twice, and the two copies
//! are written in turn, never both: a power cut in the middle of a write can only spoil the copy
//! being written, and the other still says how things were. Each copy has a counter, to tell which
//! is newer, and a checksum, to tell whether it is whole.
//!
//! This only decides; the loaders and the update service do the reading and writing. It needs
//! neither a heap nor an operating system, since the BIOS loader has neither.

#![cfg_attr(not(test), no_std)]

pub mod bios;

/// The size of a copy: a disk's sector, the least that is written at once.
pub const SECTOR: usize = 512;
/// How many copies there are.
pub const COPIES: usize = 2;

const MAGIC: &[u8; 8] = b"PBRSLOTS";
const FORMAT: u8 = 1;
/// Where the checksum is: the sector's last four bytes, covering all the rest.
const CRC_AT: usize = SECTOR - 4;

/// One of the two places for a system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// `PBR/A` on the EFI system partition.
    A,
    /// `PBR/B`.
    B,
}

impl Slot {
    /// The other one.
    pub fn other(self) -> Slot {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }

    /// Its letter.
    pub fn name(self) -> &'static str {
        match self {
            Slot::A => "A",
            Slot::B => "B",
        }
    }
}

/// An update waiting for its one try, or that has had it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Try {
    /// None: the last one was good, or there never was one.
    None,
    /// The slot not in use holds an update that hasn't been started yet.
    Waiting,
    /// It has been started, once. If the machine starts again and still finds this, it failed.
    Used,
}

/// What the boot partition remembers from one start to the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    /// The slot whose system is known to work.
    pub in_use: Slot,
    /// The update in the other slot.
    pub update: Try,
    /// Goes up by one with each write.
    counter: u64,
}

/// What the loader should do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    /// The slot to start. If its files aren't what its manifest says, start the other.
    pub slot: Slot,
    /// To be written **before** starting it. If that fails, start [`State::in_use`] instead: an
    /// update must never be started without its try being written down.
    pub write_first: Option<State>,
    /// An update was tried and never came to a good start.
    pub failed: bool,
}

impl State {
    /// A disk as it is first made: one system, in slot A.
    pub fn new() -> State {
        State { in_use: Slot::A, update: Try::None, counter: 0 }
    }

    /// What the two copies say: the newer one that is whole. `None` if neither is (a new or
    /// damaged disk): then the loader tries A, then B, and writes nothing.
    pub fn read(copies: &[[u8; SECTOR]; COPIES]) -> Option<State> {
        let [a, b] = copies;
        match (State::decode(a), State::decode(b)) {
            (Some(a), Some(b)) => Some(if a.counter >= b.counter { a } else { b }),
            (a, b) => a.or(b),
        }
    }

    /// What to write next, and to which copy: always the one that isn't the newest, so that the
    /// newest stays whole until the write is done.
    pub fn to_write(&self) -> (usize, [u8; SECTOR]) {
        ((self.counter % COPIES as u64) as usize, self.encode())
    }

    fn encode(&self) -> [u8; SECTOR] {
        let mut s = [0; SECTOR];
        s[..8].copy_from_slice(MAGIC);
        s[8] = FORMAT;
        s[9] = match self.in_use {
            Slot::A => 0,
            Slot::B => 1,
        };
        s[10] = match self.update {
            Try::None => 0,
            Try::Waiting => 1,
            Try::Used => 2,
        };
        s[16..24].copy_from_slice(&self.counter.to_le_bytes());
        let crc = pbr_crc::crc32(&s[..CRC_AT]);
        s[CRC_AT..].copy_from_slice(&crc.to_le_bytes());
        s
    }

    fn decode(s: &[u8; SECTOR]) -> Option<State> {
        let in_use = match s[9] {
            0 => Slot::A,
            1 => Slot::B,
            _ => return None,
        };
        let update = match s[10] {
            0 => Try::None,
            1 => Try::Waiting,
            2 => Try::Used,
            _ => return None,
        };
        let mut counter = [0; 8];
        counter.copy_from_slice(&s[16..24]);
        let state = State { in_use, update, counter: u64::from_le_bytes(counter) };
        // Written again, it must be the same sector: that checks the checksum, the format and
        // everything that should be zero in one go.
        (state.encode() == *s).then_some(state)
    }

    /// The state after this one, saying `in_use` and `update`.
    fn next(&self, in_use: Slot, update: Try) -> State {
        State { in_use, update, counter: self.counter.wrapping_add(1) }
    }

    /// For the loader: which slot to start.
    pub fn start(&self) -> Start {
        match self.update {
            Try::Waiting => Start {
                slot: self.in_use.other(),
                write_first: Some(self.next(self.in_use, Try::Used)),
                failed: false,
            },
            Try::Used => Start { slot: self.in_use, write_first: None, failed: true },
            Try::None => Start { slot: self.in_use, write_first: None, failed: false },
        }
    }

    /// For the update service: the slot an update may be written to, while the system in `running`
    /// runs. `None` if there is none now: on its one try, or when the slot in use turned out to be
    /// damaged, a system runs from the slot *not* in use, and an update would be written over it.
    /// It has to come to its good start first.
    pub fn target(&self, running: Slot) -> Option<Slot> {
        (running == self.in_use).then(|| self.in_use.other())
    }

    /// For the update service, before it writes anything to the slot not in use: whatever was
    /// there won't be tried any more. (An update half written over one that waits must not be
    /// started. `None`: there is nothing to write down.)
    pub fn clear(&self) -> Option<State> {
        (self.update != Try::None).then(|| self.next(self.in_use, Try::None))
    }

    /// For the update service, once the whole update is written and read back: try it at the next
    /// start.
    pub fn installed(&self) -> State {
        self.next(self.in_use, Try::Waiting)
    }

    /// For the update service, once the system running from `slot` has come to a good start: that
    /// slot is now the one in use. `None` if there is nothing to change.
    pub fn good(&self, slot: Slot) -> Option<State> {
        // Either it was an update on its try, or the loader found the slot in use damaged and fell
        // back on this one. (While an update waits, the slot not in use can't be running.)
        let fell_back_or_tried = slot != self.in_use && self.update != Try::Waiting;
        fell_back_or_tried.then(|| self.next(slot, Try::None))
    }
}

impl Default for State {
    fn default() -> State {
        State::new()
    }
}

#[cfg(test)]
mod tests;
