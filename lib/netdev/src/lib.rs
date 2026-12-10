// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Both sides of a network card's **packet area** (docs/design/0037-network-devices.md,
//! sections 1 and 2): the memory a network driver and the network service share to move
//! frames, an Ethernet frame being one packet as it goes over the wire.
//!
//! The area holds four rings (note 0008, section 6, through `granite::ring`) and then the
//! **slots**: buffers of 2 KiB, each holding one frame. A slot always belongs to exactly one
//! side. The service ([`Client`]) lends slots to the driver ([`Driver`]) through the *send*
//! ring (with a frame in) or the *empty* ring (to be filled), and gets them back through *sent*
//! and *received*. The card reads and writes the slots itself by DMA (direct memory access:
//! the device reaching into memory without the processor), so the area is DMA memory, which
//! the device manager made and which outlives both programs (note 0010).
//!
//! **Neither side trusts the other** (decision 4). The other side can change anything in the
//! area at any moment, so every slot number and length that comes out of a ring is checked
//! against what this side thinks it lent; a slot given back that wasn't lent, or given back
//! twice, or a length that doesn't fit, makes the rings [`Error::Broken`], and this side stops
//! using them. Nothing here panics or reaches outside the area whatever the other side writes.
//! A broken area is mended by the service opening the card again.
//!
//! The library is `no_std` (it runs inside PrettyBigRock's programs, which have no standard
//! library) but is tested on the host against a hostile other side, and fuzzed.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod area;
mod client;
mod driver;
#[cfg(test)]
mod tests;

pub use client::{Client, Frame};
pub use driver::{Driver, Send};

/// The packet area's size: the `buffers 1 2M` of a network driver's manifest.
pub const AREA_SIZE: usize = 2 << 20;
/// Where each ring starts in the area, 64 KiB apart (each needs about 16.25 KiB).
pub const RING_SPACE: usize = 64 << 10;
/// Entries in each ring: more than there are slots, so a ring is never full while its
/// producer holds a slot it could put in it.
pub const RING_ENTRIES: u32 = 1024;
/// The size of one ring entry.
pub const ENTRY_SIZE: usize = 16;
/// Where the slots start.
pub const SLOTS_AT: usize = 4 * RING_SPACE;
/// The size of one slot.
pub const SLOT_SIZE: usize = 2048;
/// How many slots there are: as many as fit after the rings.
pub const SLOT_COUNT: usize = (AREA_SIZE - SLOTS_AT) / SLOT_SIZE;
/// Where a frame starts in its slot: the room before it lets a driver put its card's own
/// header in front without moving the frame (virtio-net's 12 bytes).
pub const HEADROOM: usize = 64;
/// The longest frame a slot holds.
pub const MAX_FRAME: usize = SLOT_SIZE - HEADROOM;
/// The shortest frame: an Ethernet header (two addresses and a type).
pub const MIN_FRAME: usize = 14;
/// How many slots the service keeps lent to the driver for receiving; the rest are for sending.
pub const RECEIVE_SLOTS: usize = 512;

/// Doorbell bits the service rings on the driver's notification (`pbr.net`'s `RING_*`).
pub mod to_driver {
    /// Frames were put in the send ring.
    pub const SEND: u64 = 1;
    /// Slots were put in the empty ring.
    pub const EMPTY: u64 = 2;
}

/// Doorbell bits the driver rings on the service's notification.
pub mod to_service {
    /// Slots were put in the sent ring.
    pub const SENT: u64 = 1;
    /// Frames were put in the received ring.
    pub const RECEIVED: u64 = 2;
    /// The link changed: ask `link`.
    pub const LINK: u64 = 4;
}

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The other side broke the area: a slot it didn't hold, a length that doesn't fit, a ring
    /// in an impossible state. Stop using it; the service opens the card again. The text says
    /// what was wrong, for the log.
    Broken(&'static str),
    /// The memory given isn't a packet area: too small or not aligned.
    BadArea,
    /// No slot is free to send with: every one is lent. Wait for the driver's `SENT`.
    NoSlot,
    /// A frame shorter than [`MIN_FRAME`] or longer than [`MAX_FRAME`], or a buffer too small
    /// for one.
    BadFrame,
    /// This side named a slot it doesn't hold (a mistake in the caller, not the other side).
    NotHeld,
}

/// Which ring is where.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ring {
    Send = 0,
    Sent = 1,
    Empty = 2,
    Received = 3,
}

impl Ring {
    pub(crate) const ALL: [Ring; 4] = [Ring::Send, Ring::Sent, Ring::Empty, Ring::Received];

    /// Where the ring starts in the area.
    pub(crate) fn offset(self) -> usize {
        self as usize * RING_SPACE
    }
}

/// The bytes a ring of [`RING_ENTRIES`] entries uses: its header, then the entries.
pub(crate) const RING_BYTES: usize = granite::ring::ENTRIES_AT + RING_ENTRIES as usize * ENTRY_SIZE;

// The layout's promises, checked when the library is compiled: each ring fits its space, a ring
// can hold an entry for every slot, the last slot ends where the area does, and some slots are
// left for sending.
const _: () = assert!(RING_BYTES <= RING_SPACE);
const _: () = assert!(SLOT_COUNT < RING_ENTRIES as usize && SLOT_COUNT <= u16::MAX as usize);
const _: () = assert!(SLOTS_AT + SLOT_COUNT * SLOT_SIZE == AREA_SIZE);
const _: () = assert!(RECEIVE_SLOTS < SLOT_COUNT);

/// Where slot `slot`'s 2 KiB start in the area. The driver adds this to the area's bus address
/// to point the card at it.
pub fn slot_offset(slot: u16) -> usize {
    SLOTS_AT + usize::from(slot) * SLOT_SIZE
}

/// Where the frame in slot `slot` starts.
pub fn frame_offset(slot: u16) -> usize {
    slot_offset(slot) + HEADROOM
}
