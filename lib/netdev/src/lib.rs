// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Both sides of a network card's **packet area** (docs/design/0037-network-devices.md,
//! sections 1 and 2): the memory a network driver and the network service share to move
//! frames, an Ethernet frame being one packet as it goes over the wire.
//!
//! The area holds a header saying how it is laid out (`layout.rs`), four rings (note 0008,
//! section 6, through `granite::ring`) and then the **slots**: buffers, of 2 KiB now, each
//! holding one frame. The driver chooses the area's size, and so how many slots there are. A slot always belongs to exactly one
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
//! A broken area is mended by the service opening the card again. The header itself is checked
//! the same way: the service accepts only exactly what a driver would have worked out.
//!
//! The library is `no_std` (it runs inside PrettyBigRock's programs, which have no standard
//! library) but is tested on the host against a hostile other side, and fuzzed.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod area;
mod client;
mod driver;
mod layout;
#[cfg(test)]
mod tests;

pub use client::{Client, Frame};
pub use driver::{Driver, Send};
pub use layout::{
    HEADER_BYTES, HEADER_SIZE, HEADROOM, Layout, MAX_AREA, MAX_SLOT_SIZE, MAX_SLOTS, MIN_AREA,
    Ring, SLOT_SIZE,
};

/// The size of one ring entry.
pub const ENTRY_SIZE: usize = 16;

/// The shortest frame: an Ethernet header (two addresses and a type).
pub const MIN_FRAME: usize = 14;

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
    /// A frame shorter than [`MIN_FRAME`] or longer than the area's slots hold
    /// ([`Layout::max_frame`]), or a buffer too small for one.
    BadFrame,
    /// This side named a slot it doesn't hold (a mistake in the caller, not the other side).
    NotHeld,
}
