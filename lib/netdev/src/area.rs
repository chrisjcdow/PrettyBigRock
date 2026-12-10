// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The packet area as memory: where the rings are, and copying frames in and out of slots.
//! Everything that touches the shared memory directly is here, so the rest of the library only
//! handles numbers it has already copied out.

use crate::{
    AREA_SIZE, ENTRY_SIZE, Error, MAX_FRAME, RING_BYTES, RING_ENTRIES, Ring, SLOT_COUNT,
    frame_offset,
};
use granite::ring::{self, Consumer, Kind, Producer, RingError};

/// The area: a pointer and a length. It holds no references into the memory (which the other
/// side may change at any moment); every access is a copy.
pub(crate) struct Area {
    base: *mut u8,
}

// SAFETY: the memory is only reached through copies and `granite::ring`'s atomics, which are
// fine from any thread; the pointer itself is just an address. (`Send` is the Rust marker for
// "may be moved to another thread"; raw pointers don't have it unless we say so.)
unsafe impl core::marker::Send for Area {}

impl Area {
    /// The area at `base`.
    ///
    /// # Safety
    /// `base` must point at `len` bytes, mapped readable and writable for as long as the result
    /// and everything made from it lives. (`unsafe fn` means the compiler can't check this
    /// promise, so the caller makes it.)
    pub(crate) unsafe fn new(base: *mut u8, len: usize) -> Result<Area, Error> {
        // Rings need 64-byte alignment; a mapping is page-aligned anyway.
        if len < AREA_SIZE || !(base as usize).is_multiple_of(4096) {
            return Err(Error::BadArea);
        }
        Ok(Area { base })
    }

    fn ring_at(&self, r: Ring) -> *mut u8 {
        // SAFETY: every ring offset is inside the area, whose size `new` checked.
        unsafe { self.base.add(r.offset()) }
    }

    /// Sets up all four rings afresh, empty. The driver does this at each `open`.
    pub(crate) fn init_rings(&self) -> Result<(), Error> {
        for r in Ring::ALL {
            // SAFETY: the ring's `RING_BYTES` lie inside the area (64 KiB each), aligned to 64,
            // and only rings use them.
            let n = unsafe { ring::init(self.ring_at(r), RING_BYTES, Kind::Entries, ENTRY_SIZE) };
            if n != Ok(RING_ENTRIES) {
                return Err(Error::BadArea);
            }
        }
        Ok(())
    }

    /// This side's producing end of ring `r`, checked to be the size it should be.
    pub(crate) fn producer(&self, r: Ring) -> Result<Producer, Error> {
        // SAFETY: as for `init_rings`; the contents may be anything, which `new` copes with.
        let p = unsafe { Producer::new(self.ring_at(r), RING_BYTES) }.map_err(broken)?;
        if p.capacity() != RING_ENTRIES {
            return Err(Error::Broken("a ring has the wrong size"));
        }
        Ok(p)
    }

    /// This side's consuming end of ring `r`.
    pub(crate) fn consumer(&self, r: Ring) -> Result<Consumer, Error> {
        // SAFETY: as for `producer`.
        let c = unsafe { Consumer::new(self.ring_at(r), RING_BYTES) }.map_err(broken)?;
        // A consumer can't see the capacity, but popping a ring whose entries aren't 16 bytes
        // fails as `Invalid`, which `pop` reports as broken.
        Ok(c)
    }

    /// Copies `frame` into slot `slot`, where a frame starts.
    pub(crate) fn write_frame(&self, slot: u16, frame: &[u8]) {
        assert!(usize::from(slot) < SLOT_COUNT && frame.len() <= MAX_FRAME);
        // SAFETY: the slot and length were just checked, so the bytes are inside the area;
        // `frame` is our own memory, never the area.
        unsafe {
            core::ptr::copy_nonoverlapping(
                frame.as_ptr(),
                self.base.add(frame_offset(slot)),
                frame.len(),
            )
        }
    }

    /// Copies the first `out.len()` bytes of the frame in slot `slot` into `out`. The other
    /// side may be changing them while we copy; the copy is then nonsense, which is all a
    /// hostile side can achieve, and it's our own memory we look at afterwards.
    pub(crate) fn read_frame(&self, slot: u16, out: &mut [u8]) {
        assert!(usize::from(slot) < SLOT_COUNT && out.len() <= MAX_FRAME);
        // SAFETY: as for `write_frame`.
        unsafe {
            core::ptr::copy_nonoverlapping(
                self.base.add(frame_offset(slot)),
                out.as_mut_ptr(),
                out.len(),
            )
        }
    }
}

/// A ring that can't be used: the other side set it up wrongly or broke it.
pub(crate) fn broken(e: RingError) -> Error {
    match e {
        RingError::Broken => Error::Broken("a ring is in an impossible state"),
        RingError::Invalid => Error::Broken("a ring's entries aren't the right size"),
        RingError::WouldBlock => Error::Broken("a ring is full, which it can never honestly be"),
    }
}

/// Takes one entry from `c`: `None` if it's empty.
pub(crate) fn pop(c: &mut Consumer) -> Result<Option<[u8; ENTRY_SIZE]>, Error> {
    let mut e = [0u8; ENTRY_SIZE];
    match c.pop(&mut e) {
        Ok(_) => Ok(Some(e)),
        Err(RingError::WouldBlock) => Ok(None),
        Err(err) => Err(broken(err)),
    }
}

/// Adds one entry to `p`. Returns whether the consumer asked for the doorbell. A full ring is
/// broken: every entry stands for a slot lent, and there are fewer slots than entries.
pub(crate) fn push(p: &mut Producer, e: &[u8; ENTRY_SIZE]) -> Result<bool, Error> {
    p.push(e).map_err(broken)
}

/// Reads a little-endian `u16` at `at` of an entry.
pub(crate) fn u16_at(e: &[u8; ENTRY_SIZE], at: usize) -> u16 {
    u16::from_le_bytes([e[at], e[at + 1]])
}

/// Reads a little-endian `u32` at `at` of an entry.
pub(crate) fn u32_at(e: &[u8; ENTRY_SIZE], at: usize) -> u32 {
    u32::from_le_bytes([e[at], e[at + 1], e[at + 2], e[at + 3]])
}
