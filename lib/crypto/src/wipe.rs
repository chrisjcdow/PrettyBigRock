// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Wiping secrets from memory.
//!
//! When a key is no longer needed its bytes should not linger in memory, where a later bug, a
//! crash dump or a stolen machine could give them away. Simply writing zeros isn't enough: the
//! compiler sees the memory is never read again and is allowed to leave the writes out. A
//! *volatile* write is one the compiler must keep, so that is what is used here.

use alloc::boxed::Box;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{Ordering, compiler_fence};

/// Secret bytes, wiped when dropped. It can't be copied by accident, printing it says only how
/// long it is, and comparing two takes the same time wherever they differ.
///
/// They are on the heap (`Box`) because of what "moving" a value means in Rust: its bytes are
/// copied to the new place and the old ones are forgotten, not wiped. Moving a `Secret` moves
/// only the pointer to it, so there is ever only one copy of the bytes to wipe.
pub struct Secret(Box<[u8]>);

impl Secret {
    /// `len` zeros, to be filled in where they are.
    pub fn zeros(len: usize) -> Secret {
        Secret(alloc::vec![0; len].into_boxed_slice())
    }

    /// A copy of `bytes` (which the caller must wipe, if they are its own).
    pub fn copy_of(bytes: &[u8]) -> Secret {
        Secret(bytes.into())
    }
}

/// `Deref` lets a `&Secret` be used wherever a `&[u8]` is wanted.
impl Deref for Secret {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl core::fmt::Debug for Secret {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Secret({} bytes)", self.0.len())
    }
}

impl PartialEq for Secret {
    fn eq(&self, other: &Secret) -> bool {
        crate::poly1305::equal(&self.0, &other.0)
    }
}

impl DerefMut for Secret {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// Runs `f`, then overwrites the stack it used, down to `DEPTH` bytes.
///
/// Wiping a variable isn't enough by itself. The compiler keeps copies of what it is working on
/// in places no line of code names: a register it had to save, a value on its way from one
/// function to the next. They are all on the **stack**, the memory functions keep their variables
/// in, just below where the caller's own begins, and stay there until other calls happen to
/// write over them. So the outermost function of each piece of secret work (making a key,
/// signing, agreeing on a secret) does it inside this. `f`'s answer must be nothing secret, or a
/// [`Secret`], whose bytes are elsewhere.
///
/// `DEPTH` should be a little more than `f` uses: the tests that search the stack
/// (`tests/residue.rs` and the others there) say whether it is enough.
pub fn clearing_stack<const DEPTH: usize, R>(f: impl FnOnce() -> R) -> R {
    // `inline(never)`: each of these has its variables in a frame of its own, below this one's,
    // and `clear`'s starts where `run`'s did.
    #[inline(never)]
    fn run<R>(f: impl FnOnce() -> R) -> R {
        f()
    }
    #[inline(never)]
    fn clear<const DEPTH: usize>() {
        let mut dead = [const { core::mem::MaybeUninit::<u8>::uninit() }; DEPTH];
        // Eight bytes at a time, as this is done often. (The few bytes at the ends that don't
        // make a whole aligned word are left; `DEPTH` has room to spare.)
        // SAFETY: any bytes, even none written yet, may be seen as `MaybeUninit<u64>`s.
        let (_, words, _) = unsafe { dead.align_to_mut::<core::mem::MaybeUninit<u64>>() };
        for w in words {
            // SAFETY: a valid, aligned, exclusive reference; volatile keeps the write.
            unsafe { core::ptr::write_volatile(w, core::mem::MaybeUninit::new(0)) };
        }
        compiler_fence(Ordering::SeqCst);
    }
    let answer = run(f);
    clear::<DEPTH>();
    answer
}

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
