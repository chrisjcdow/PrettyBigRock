// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! How a packet area is laid out, and the header at its start that says so (note 0037,
//! section 1).
//!
//! The area isn't one fixed size: each driver chooses its own in its manifest (`buffers 1 SIZE`),
//! as other systems size a card's buffers to its speed, and everything else follows from that
//! size and the slot size. The driver works the layout out and writes it in the area's first
//! page; the service reads it once, when it opens the card, and accepts it only if it is exactly
//! what the driver should have worked out from those few numbers, and fits in the memory it was
//! given. So a hostile driver can describe nothing a correct one couldn't.
//!
//! | Offset | What |
//! |--------|------|
//! | 0 | the header (64 bytes used of its 4 KiB page) |
//! | 4 KiB | four rings (note 0008's layout, 16-byte entries), each in `ring_space` bytes |
//! | `slots_at` | the slots, `slot_count` of `slot_size` bytes, numbered from 0 |
//!
//! The header, little-endian: `"PBRN"`, version (u16, 1), 0 (u16), then u32s: slot size, slot
//! count, headroom, ring entries, where the rings start, each ring's space, where the slots
//! start; the rest of its 64 bytes 0.

use crate::{ENTRY_SIZE, Error, MIN_FRAME};

/// The header's size in the area (a page, so the rings after it are page-aligned).
pub const HEADER_SIZE: usize = 4096;
/// The bytes of the header that mean anything.
pub const HEADER_BYTES: usize = 64;
/// The header's magic number, `"PBRN"`.
const MAGIC: u32 = u32::from_le_bytes(*b"PBRN");
/// The layout's version.
const VERSION: u16 = 1;

/// The smallest and largest packet area: big enough for a few dozen slots, and no bigger than
/// one piece of DMA memory the kernel makes (note 0010).
pub const MIN_AREA: usize = 64 << 10;
/// See [`MIN_AREA`].
pub const MAX_AREA: usize = 16 << 20;
/// The slot size drivers use now: a whole Ethernet frame and its headroom. A larger power of two,
/// up to [`MAX_SLOT_SIZE`], is allowed for jumbo frames later (note 0037's open question).
pub const SLOT_SIZE: usize = 2048;
/// See [`SLOT_SIZE`].
pub const MAX_SLOT_SIZE: usize = 16384;
/// Where a frame starts in its slot: the room before it lets a driver put its card's own
/// header in front without moving the frame (virtio-net's 12 bytes).
pub const HEADROOM: usize = 64;
/// The most slots one area may have, so that slot numbers fit 16 bits with a ring entry to spare.
pub const MAX_SLOTS: usize = 32767;

/// Which ring is where.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ring {
    /// Frames the service asks to send.
    Send = 0,
    /// Slots the driver gives back after sending.
    Sent = 1,
    /// Empty slots the service lends for receiving.
    Empty = 2,
    /// Frames the driver received.
    Received = 3,
}

impl Ring {
    /// All four, in the area's order.
    pub const ALL: [Ring; 4] = [Ring::Send, Ring::Sent, Ring::Empty, Ring::Received];
}

/// An area's layout, worked out by the driver or read and checked by the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    slot_size: usize,
    slot_count: usize,
    headroom: usize,
    ring_entries: u32,
    ring_space: usize,
    slots_at: usize,
}

/// Entries in each ring for `slots` slots: more than there are slots, so a ring is never full
/// while its producer holds a slot it could put in it; a power of two, as rings must be.
fn entries_for(slots: usize) -> u32 {
    (slots + 1).next_power_of_two() as u32
}

/// The bytes a ring of `entries` entries takes in the area: its own header and entries, rounded
/// up to a page.
fn space_for(entries: u32) -> usize {
    (granite::ring::ENTRIES_AT + entries as usize * ENTRY_SIZE).next_multiple_of(4096)
}

/// The layout for `count` slots of `size` bytes, if it fits in `len` bytes.
fn with(count: usize, size: usize, len: usize) -> Option<Layout> {
    let ring_entries = entries_for(count);
    let ring_space = space_for(ring_entries);
    let slots_at = HEADER_SIZE + 4 * ring_space;
    let end = count.checked_mul(size)?.checked_add(slots_at)?;
    (end <= len).then_some(Layout {
        slot_size: size,
        slot_count: count,
        headroom: HEADROOM,
        ring_entries,
        ring_space,
        slots_at,
    })
}

fn u32_at(b: &[u8; HEADER_BYTES], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

impl Layout {
    /// The layout a driver uses for an area of `len` bytes with slots of `slot_size`: as many
    /// slots as fit beside the rings they need.
    pub fn plan(len: usize, slot_size: usize) -> Result<Layout, Error> {
        if !(MIN_AREA..=MAX_AREA).contains(&len) || !Self::slot_size_ok(slot_size) {
            return Err(Error::BadArea);
        }
        // Start from every byte after the header being slots, and take away what the rings
        // need until it fits (twice at most: the rings shrink as the slots do).
        let mut count = ((len - HEADER_SIZE) / slot_size).min(MAX_SLOTS);
        loop {
            if count < 2 {
                return Err(Error::BadArea);
            }
            if let Some(l) = with(count, slot_size, len) {
                return Ok(l);
            }
            let rings = 4 * space_for(entries_for(count));
            count = len.saturating_sub(HEADER_SIZE + rings) / slot_size;
        }
    }

    fn slot_size_ok(size: usize) -> bool {
        size.is_power_of_two() && (SLOT_SIZE..=MAX_SLOT_SIZE).contains(&size)
    }

    /// The header that describes this layout.
    pub fn encode(&self) -> [u8; HEADER_BYTES] {
        let mut b = [0u8; HEADER_BYTES];
        b[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        b[4..6].copy_from_slice(&VERSION.to_le_bytes());
        let fields = [
            self.slot_size as u32,
            self.slot_count as u32,
            self.headroom as u32,
            self.ring_entries,
            HEADER_SIZE as u32,
            self.ring_space as u32,
            self.slots_at as u32,
        ];
        for (i, v) in fields.iter().enumerate() {
            b[8 + 4 * i..12 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
        b
    }

    /// Reads and checks a header copied out of an area of `len` bytes. Every field must be
    /// exactly what a driver works out from the slot size, slot count and headroom, and the
    /// whole must fit in `len`; anything else is [`Error::Broken`].
    pub fn read(b: &[u8; HEADER_BYTES], len: usize) -> Result<Layout, Error> {
        let bad = Err(Error::Broken("the packet area's header is wrong"));
        if u32_at(b, 0) != MAGIC || u32_at(b, 4) != u32::from(VERSION) {
            return bad;
        }
        let [size, count, headroom, entries, rings_at, space, slots_at] =
            core::array::from_fn(|i| u32_at(b, 8 + 4 * i) as usize);
        if !Self::slot_size_ok(size)
            || !(2..=MAX_SLOTS).contains(&count)
            || headroom != HEADROOM
            || b[36..].iter().any(|x| *x != 0)
            || len > MAX_AREA
        {
            return bad;
        }
        match with(count, size, len) {
            Some(l)
                if l.ring_entries as usize == entries
                    && rings_at == HEADER_SIZE
                    && l.ring_space == space
                    && l.slots_at == slots_at =>
            {
                Ok(l)
            }
            _ => bad,
        }
    }

    /// How many slots there are.
    pub fn slot_count(&self) -> usize {
        self.slot_count
    }

    /// The size of each slot.
    pub fn slot_size(&self) -> usize {
        self.slot_size
    }

    /// The longest frame a slot holds, after its headroom.
    pub fn max_frame(&self) -> usize {
        self.slot_size - self.headroom
    }

    /// Entries in each ring.
    pub fn ring_entries(&self) -> u32 {
        self.ring_entries
    }

    /// How many slots the service keeps lent for receiving: five in eight, since frames arrive
    /// unasked and in bursts, while sending goes at the service's own pace; the rest are for
    /// sending.
    pub fn receive_slots(&self) -> usize {
        self.slot_count * 5 / 8
    }

    /// Where ring `r` starts in the area.
    pub fn ring_offset(&self, r: Ring) -> usize {
        HEADER_SIZE + r as usize * self.ring_space
    }

    /// The bytes ring `r` may use from [`ring_offset`](Layout::ring_offset).
    pub fn ring_bytes(&self) -> usize {
        granite::ring::ENTRIES_AT + self.ring_entries as usize * ENTRY_SIZE
    }

    /// Where slot `slot` starts in the area. The driver adds this to the area's bus address to
    /// point the card at it. `slot` must be below [`slot_count`](Layout::slot_count).
    pub fn slot_offset(&self, slot: u16) -> usize {
        self.slots_at + usize::from(slot) * self.slot_size
    }

    /// Where the frame in slot `slot` starts.
    pub fn frame_offset(&self, slot: u16) -> usize {
        self.slot_offset(slot) + self.headroom
    }

    /// Whether `len` is a length a frame can have here.
    pub fn frame_fits(&self, len: usize) -> bool {
        (MIN_FRAME..=self.max_frame()).contains(&len)
    }
}
