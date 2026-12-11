// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The packet area as memory: its header, where the rings are, and copying frames in and out of
//! slots. Everything that touches the shared memory directly is here, so the rest of the library
//! only handles numbers it has already copied out.

use crate::{ENTRY_SIZE, Error, HEADER_BYTES, Layout, MAX_AREA, MIN_AREA, Ring};
use granite::ring::{self, Consumer, Kind, Producer, RingError};

/// The area: a pointer, its length and its layout. It holds no references into the memory
/// (which the other side may change at any moment); every access is a copy.
pub(crate) struct Area {
    base: *mut u8,
    layout: Layout,
}

// SAFETY: the memory is only reached through copies and `granite::ring`'s atomics, which are
// fine from any thread; the pointer itself is just an address. (`Send` is the Rust marker for
// "may be moved to another thread"; raw pointers don't have it unless we say so.)
unsafe impl core::marker::Send for Area {}

/// Checks that `len` bytes at `base` could be a packet area at all.
fn check(base: *mut u8, len: usize) -> Result<(), Error> {
    // Rings need 64-byte alignment; a mapping is page-aligned anyway.
    if !(MIN_AREA..=MAX_AREA).contains(&len) || !(base as usize).is_multiple_of(4096) {
        return Err(Error::BadArea);
    }
    Ok(())
}

impl Area {
    /// The driver's side: lays out an area of `len` bytes at `base` with slots of `slot_size`
    /// and writes its header.
    ///
    /// # Safety
    /// `base` must point at `len` bytes, mapped readable and writable for as long as the result
    /// and everything made from it lives. (`unsafe fn` means the compiler can't check this
    /// promise, so the caller makes it.)
    pub(crate) unsafe fn lay_out(
        base: *mut u8,
        len: usize,
        slot_size: usize,
    ) -> Result<Area, Error> {
        check(base, len)?;
        let layout = Layout::plan(len, slot_size)?;
        let header = layout.encode();
        // SAFETY: the header's 64 bytes are at the start of the area, which is at least
        // `MIN_AREA` long; `header` is our own memory.
        unsafe { core::ptr::copy_nonoverlapping(header.as_ptr(), base, HEADER_BYTES) };
        Ok(Area { base, layout })
    }

    /// The service's side: reads the header the driver wrote, once, and checks it.
    ///
    /// # Safety
    /// As for [`lay_out`](Area::lay_out); what the bytes hold may be anything.
    pub(crate) unsafe fn read(base: *mut u8, len: usize) -> Result<Area, Error> {
        check(base, len)?;
        let mut header = [0u8; HEADER_BYTES];
        // SAFETY: as for `lay_out`. The driver could be changing the header as we copy; we look
        // only at our copy.
        unsafe { core::ptr::copy_nonoverlapping(base, header.as_mut_ptr(), HEADER_BYTES) };
        Ok(Area { base, layout: Layout::read(&header, len)? })
    }

    /// The layout.
    pub(crate) fn layout(&self) -> &Layout {
        &self.layout
    }

    fn ring_at(&self, r: Ring) -> *mut u8 {
        // SAFETY: every ring's offset is inside the area, as its checked layout says.
        unsafe { self.base.add(self.layout.ring_offset(r)) }
    }

    /// Sets up all four rings afresh, empty. The driver does this at each `open`.
    pub(crate) fn init_rings(&self) -> Result<(), Error> {
        for r in Ring::ALL {
            // SAFETY: the ring's bytes lie inside the area, in a space of their own, aligned to a
            // page, and only rings use them.
            let n = unsafe {
                ring::init(self.ring_at(r), self.layout.ring_bytes(), Kind::Entries, ENTRY_SIZE)
            };
            if n != Ok(self.layout.ring_entries()) {
                return Err(Error::BadArea);
            }
        }
        Ok(())
    }

    /// This side's producing end of ring `r`, checked to be the size the layout says.
    pub(crate) fn producer(&self, r: Ring) -> Result<Producer, Error> {
        // SAFETY: as for `init_rings`; the contents may be anything, which `new` copes with.
        let p =
            unsafe { Producer::new(self.ring_at(r), self.layout.ring_bytes()) }.map_err(broken)?;
        if p.capacity() != self.layout.ring_entries() {
            return Err(Error::Broken("a ring has the wrong size"));
        }
        Ok(p)
    }

    /// This side's consuming end of ring `r`.
    pub(crate) fn consumer(&self, r: Ring) -> Result<Consumer, Error> {
        // SAFETY: as for `producer`.
        let c =
            unsafe { Consumer::new(self.ring_at(r), self.layout.ring_bytes()) }.map_err(broken)?;
        // A consumer can't see the capacity, but popping a ring whose entries aren't 16 bytes
        // fails as `Invalid`, which `pop` reports as broken.
        Ok(c)
    }

    /// Copies `frame` into slot `slot`, where a frame starts.
    pub(crate) fn write_frame(&self, slot: u16, frame: &[u8]) {
        assert!(
            usize::from(slot) < self.layout.slot_count() && frame.len() <= self.layout.max_frame()
        );
        // SAFETY: the slot and length were just checked against the layout, so the bytes are
        // inside the area; `frame` is our own memory, never the area.
        unsafe {
            core::ptr::copy_nonoverlapping(
                frame.as_ptr(),
                self.base.add(self.layout.frame_offset(slot)),
                frame.len(),
            )
        }
    }

    /// Copies the first `out.len()` bytes of the frame in slot `slot` into `out`. The other
    /// side may be changing them while we copy; the copy is then nonsense, which is all a
    /// hostile side can achieve, and it's our own memory we look at afterwards.
    pub(crate) fn read_frame(&self, slot: u16, out: &mut [u8]) {
        assert!(
            usize::from(slot) < self.layout.slot_count() && out.len() <= self.layout.max_frame()
        );
        // SAFETY: as for `write_frame`.
        unsafe {
            core::ptr::copy_nonoverlapping(
                self.base.add(self.layout.frame_offset(slot)),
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
