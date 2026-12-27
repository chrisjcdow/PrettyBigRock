// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Memory objects (docs/design/0006-objects-and-capabilities.md, section 6): a whole number of
//! pages that can be mapped into processes. In M3 every page is allocated and zeroed when the
//! object is made, and charged to its creator's budget.

use super::{PAGE, phys_ptr, pmm};
use crate::census::{Counted, Kind};
use crate::obj::Error;
use crate::obj::budget::{Budget, Charge};
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The largest memory object, in bytes.
pub const MAX_SIZE: u64 = 4 << 30;

/// The largest object of contiguous pages, in bytes (note 0010, section 6). 16 MiB since M6:
/// a display driver's buffer holds a whole screen's picture (note 0020, section 4).
pub const MAX_DMA_SIZE: u64 = 16 << 20;

/// A set of pages.
pub struct MemoryObject {
    pages: Vec<u64>,
    _charge: Option<Charge>,
    _counted: Counted,
}

impl MemoryObject {
    /// A new object of `size` bytes (rounded up to whole pages), zeroed, charged to `budget`.
    pub fn new(size: u64, budget: &Arc<Budget>) -> Result<Arc<Self>, Error> {
        if size == 0 {
            return Err(Error::InvalidArgument);
        }
        if size > MAX_SIZE {
            return Err(Error::TooBig);
        }
        let count = size.div_ceil(PAGE);
        let charge = budget.charge(count * PAGE)?;
        Self::allocate(count, Some(charge))
    }

    /// An object of `size` bytes (rounded up to whole pages) in physically contiguous pages,
    /// zeroed and charged to `budget`: for memory a device reads and writes itself. With
    /// `below_4g`, every page is below 4 GiB.
    pub fn contiguous(size: u64, below_4g: bool, budget: &Arc<Budget>) -> Result<Arc<Self>, Error> {
        if size == 0 {
            return Err(Error::InvalidArgument);
        }
        if size > MAX_DMA_SIZE {
            return Err(Error::TooBig);
        }
        let count = size.div_ceil(PAGE);
        let charge = budget.charge(count * PAGE)?;
        let below = if below_4g { 1 << 32 } else { u64::MAX };
        let base = pmm::alloc(count, 1, below).ok_or(Error::OutOfMemory)?;
        Ok(Arc::new(MemoryObject {
            pages: (0..count).map(|i| base + i * PAGE).collect(),
            _charge: Some(charge),
            _counted: Counted::new(Kind::Memory),
        }))
    }

    /// An object the kernel itself owns, charged to nobody (the system pages).
    pub fn kernel(pages: u64) -> Result<Arc<Self>, Error> {
        Self::allocate(pages, None)
    }

    fn allocate(count: u64, charge: Option<Charge>) -> Result<Arc<Self>, Error> {
        let mut pages = Vec::new();
        pages.try_reserve_exact(count as usize).map_err(|_| Error::OutOfMemory)?;
        for _ in 0..count {
            match pmm::alloc_page() {
                Some(p) => pages.push(p),
                None => {
                    for p in pages {
                        pmm::free(p, 1);
                    }
                    return Err(Error::OutOfMemory);
                }
            }
        }
        Ok(Arc::new(MemoryObject { pages, _charge: charge, _counted: Counted::new(Kind::Memory) }))
    }

    /// Its size in bytes.
    pub fn size(&self) -> u64 {
        self.pages.len() as u64 * PAGE
    }

    /// The physical address of page `i`.
    pub fn page(&self, i: u64) -> Option<u64> {
        self.pages.get(i as usize).copied()
    }

    fn check(&self, offset: u64, len: u64) -> Result<(), Error> {
        let end = offset.checked_add(len).ok_or(Error::InvalidArgument)?;
        if end > self.size() { Err(Error::InvalidArgument) } else { Ok(()) }
    }

    /// Copies `buf.len()` bytes from `offset` into `buf`.
    pub fn read(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.check(offset, buf.len() as u64)?;
        let mut done = 0usize;
        while done < buf.len() {
            let at = offset + done as u64;
            let in_page = (PAGE - at % PAGE).min((buf.len() - done) as u64) as usize;
            let src = self.pages[(at / PAGE) as usize] + at % PAGE;
            // SAFETY: the page is this object's, reached through the direct map, and the range
            // stays inside it.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    phys_ptr::<u8>(src),
                    buf[done..].as_mut_ptr(),
                    in_page,
                )
            };
            done += in_page;
        }
        Ok(())
    }

    /// The 64-bit word at `offset` (a multiple of 8) as an atomic, for memory the kernel shares
    /// with programs and must update in an order they can rely on (the system data page's
    /// wall clock, note 0038 section 8). `None` if the offset is out of range or unaligned.
    pub fn atomic_u64(&self, offset: u64) -> Option<&core::sync::atomic::AtomicU64> {
        if !offset.is_multiple_of(8) || self.check(offset, 8).is_err() {
            return None;
        }
        let at = self.pages[(offset / PAGE) as usize] + offset % PAGE;
        // SAFETY: the page is this object's, reached through the direct map; the word is
        // aligned and inside it, and the reference lives no longer than `self`, which keeps
        // the page. An `AtomicU64` has the same layout as a `u64`, and everyone else (programs
        // reading the page) only reads it.
        Some(unsafe { &*phys_ptr::<core::sync::atomic::AtomicU64>(at) })
    }

    /// Copies `data` into the object at `offset`.
    pub fn write(&self, offset: u64, data: &[u8]) -> Result<(), Error> {
        self.check(offset, data.len() as u64)?;
        let mut done = 0usize;
        while done < data.len() {
            let at = offset + done as u64;
            let in_page = (PAGE - at % PAGE).min((data.len() - done) as u64) as usize;
            let dst = self.pages[(at / PAGE) as usize] + at % PAGE;
            // SAFETY: as for `read`.
            unsafe {
                core::ptr::copy_nonoverlapping(data[done..].as_ptr(), phys_ptr::<u8>(dst), in_page)
            };
            done += in_page;
        }
        Ok(())
    }
}

impl Drop for MemoryObject {
    fn drop(&mut self) {
        for &p in &self.pages {
            pmm::free(p, 1);
        }
    }
}
