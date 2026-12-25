// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Wiping secrets from memory.
//!
//! When a key is no longer needed its bytes should not linger in memory, where a later bug, a
//! crash dump or a stolen machine could give them away. Simply writing zeros isn't enough: the
//! compiler sees the memory is never read again and is allowed to leave the writes out. A
//! *volatile* write is one the compiler must keep, so that is what is used here.

use core::sync::atomic::{Ordering, compiler_fence};

/// Overwrites `bytes` with zeros, in a way the compiler can't leave out.
pub fn wipe(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference to one byte, so writing through
        // it is sound; `write_volatile` only stops the compiler removing the write.
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    // Keeps the compiler from moving later code (which might reuse the memory) before the
    // writes.
    compiler_fence(Ordering::SeqCst);
}

/// The same for 64-bit words.
pub fn wipe_u64(words: &mut [u64]) {
    for w in words.iter_mut() {
        // SAFETY: as in `wipe`, for one aligned `u64`.
        unsafe { core::ptr::write_volatile(w, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// The same for 32-bit words.
pub fn wipe_u32(words: &mut [u32]) {
    for w in words.iter_mut() {
        // SAFETY: as in `wipe`, for one aligned `u32`.
        unsafe { core::ptr::write_volatile(w, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}
