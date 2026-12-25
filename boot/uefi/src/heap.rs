// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The UEFI loader's heap.

use crate::SYSTEM;
use crate::efi::{LOADER_DATA, is_error};
use core::alloc::{GlobalAlloc, Layout};
use core::ptr::null_mut;
use core::sync::atomic::Ordering;

/// The heap, for `lib/release`, out of the firmware's own pool: Rust's `alloc` library takes its
/// memory from whatever is declared `#[global_allocator]`.
struct Pool;

#[global_allocator]
static POOL: Pool = Pool;

/// The firmware's pool aligns to this.
const ALIGNED: usize = 8;

// SAFETY: memory comes from the firmware's `AllocatePool`, aligned to 8 bytes; anything needing more
// is refused with a null pointer, as is everything once the firmware is gone.
unsafe impl GlobalAlloc for Pool {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let st = SYSTEM.load(Ordering::Relaxed);
        let mut p = null_mut();
        if st.is_null() || l.align() > ALIGNED {
            return p;
        }
        // SAFETY: boot services are running (SYSTEM isn't null).
        let s = unsafe { ((*(*st).boot_services).allocate_pool)(LOADER_DATA, l.size(), &mut p) };
        if is_error(s) { null_mut() } else { p }
    }

    unsafe fn dealloc(&self, p: *mut u8, _: Layout) {
        let st = SYSTEM.load(Ordering::Relaxed);
        if !st.is_null() {
            // SAFETY: `p` came from `alloc` above, and boot services are running.
            unsafe { ((*(*st).boot_services).free_pool)(p) };
        }
    }
}
