// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Memory for the BIOS loader: the BIOS's map of what there is, pages taken from it, and a heap.
//!
//! Nothing is ever given back: the loader runs once, for a second or two, and the kernel takes all
//! of it when it no longer needs what the loader left.

use crate::fail;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use pbr_boot_common::{PAGE, align_up};

/// The most entries of the BIOS's map that are used.
pub const MAX_E820: usize = 120;
/// The most separate stretches of memory taken: a new one begins only at a hole in the map.
const MAX_USED: usize = 32;
/// The second stage's temporary page tables identity-map this much (the first 4 GiB);
/// everything the loader allocates or reads is below.
pub const IDENTITY_LIMIT: u64 = 4 << 30;
/// Memory is taken from here up: below are the BIOS, the loader itself and old hardware.
const FIRST: u64 = 0x10_0000;
/// The heap takes memory from the pages in pieces of at least this.
const HEAP_PIECE: u64 = 256 * 1024;

/// The BIOS's map: (base, length, kind), and how many entries there are.
struct Map([(u64, u64, u32); MAX_E820], usize);

struct State {
    next: u64,
    used: [(u64, u64); MAX_USED],
    stretches: usize,
    heap: (u64, u64),
}

/// A value for the whole program.
struct Shared<T>(UnsafeCell<T>);

// SAFETY: the loader has one thread, on one processor, with interrupts off. The map is written once,
// by `init`, before anything reads it; each function here is done with the state before it returns.
unsafe impl<T> Sync for Shared<T> {}

static MAP: Shared<Map> = Shared(UnsafeCell::new(Map([(0, 0, 0); MAX_E820], 0)));

static STATE: Shared<State> = Shared(UnsafeCell::new(State {
    next: FIRST,
    used: [(0, 0); MAX_USED],
    stretches: 0,
    heap: (0, 0),
}));

fn state() -> &'static mut State {
    // SAFETY: see `Sync` above; no caller keeps this while calling another.
    unsafe { &mut *STATE.0.get() }
}

/// Takes in the BIOS's memory map: (base, length, kind).
pub fn init(e820: &mut [(u64, u64, u32)]) {
    e820.sort_unstable_by_key(|e| e.0);
    // SAFETY: see `Sync` above: this is the one time it is written, before any reading.
    let m = unsafe { &mut *MAP.0.get() };
    m.1 = e820.len().min(MAX_E820);
    m.0[..m.1].copy_from_slice(&e820[..m.1]);
}

/// The map, in order.
pub fn map() -> &'static [(u64, u64, u32)] {
    // SAFETY: see `Sync` above: nothing writes it any more.
    let m = unsafe { &*MAP.0.get() };
    &m.0[..m.1]
}

/// Takes whole pages for `bytes`, zeroed. `None` if there is no usable stretch long enough.
pub fn alloc(bytes: u64) -> Option<u64> {
    let len = bytes.checked_add(PAGE - 1)? & !(PAGE - 1);
    let s = state();
    for &(base, size, kind) in map() {
        // (Entries may overlap on a poor BIOS: whatever anything else claims isn't used.)
        if kind != 1 {
            continue;
        }
        let start = align_up(s.next.max(base), PAGE);
        let end = base.saturating_add(size).min(IDENTITY_LIMIT);
        let Some(to) = start.checked_add(len).filter(|t| *t <= end) else { continue };
        let clash = |e: &(u64, u64, u32)| e.2 != 1 && e.0 < to && start < e.0.saturating_add(e.1);
        if map().iter().any(clash) {
            continue;
        }
        let last = s.stretches.checked_sub(1).map(|l| &mut s.used[l]);
        match last {
            Some((b, l)) if *b + *l == start => *l += len,
            _ if s.stretches == MAX_USED => return None,
            _ => {
                s.used[s.stretches] = (start, len);
                s.stretches += 1;
            }
        }
        s.next = to;
        // SAFETY: usable memory, identity-mapped, past everything already in use.
        unsafe { core::ptr::write_bytes(start as *mut u8, 0, len as usize) };
        return Some(start);
    }
    None
}

/// Every stretch taken: (base, length).
pub fn used() -> impl Iterator<Item = (u64, u64)> {
    let s = state();
    s.used[..s.stretches].iter().copied()
}

/// Pages, or a message and a stop.
pub struct Memory;

impl Memory {
    pub fn alloc(&self, bytes: u64) -> u64 {
        alloc(bytes).unwrap_or_else(|| fail("not enough memory"))
    }
}

/// The heap, for `lib/release`: Rust's `alloc` library takes its memory from whatever is declared
/// `#[global_allocator]`.
struct Heap;

#[global_allocator]
static HEAP: Heap = Heap;

// SAFETY: each allocation is a fresh, aligned piece of pages that are ours, never given out twice.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let (size, align) = (l.size() as u64, l.align() as u64);
        let fits = |(at, end): (u64, u64)| {
            let at = align_up(at, align);
            at.checked_add(size).filter(|to| *to <= end).map(|to| (at, to))
        };
        let mut heap = state().heap;
        if fits(heap).is_none() {
            let piece = HEAP_PIECE.max(size.saturating_add(align));
            let Some(at) = alloc(piece) else { return core::ptr::null_mut() };
            heap = (at, at + piece);
        }
        let Some((at, to)) = fits(heap) else { return core::ptr::null_mut() };
        state().heap = (to, heap.1);
        at as *mut u8
    }

    unsafe fn dealloc(&self, _: *mut u8, _: Layout) {}
}
