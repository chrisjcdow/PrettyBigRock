// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The system pages (docs/design/0007-system-calls.md, section 1): a code page every program
//! calls the kernel through, and a data page after it with what the clock needs. One copy of
//! each is shared, read-only, by every process.
//!
//! The code itself is in the architecture layer (`arch::SYSPAGE`): a header, then `call` and
//! `clock_now`. Its layout in the data page: offset 0, whether programs may read the clock's
//! counter themselves (1) or must ask the kernel (0); 8, the counter when the clock started;
//! 16, nanoseconds per tick times 2^32; 24 (from interface version 1.2,
//! docs/design/0013-kernel-1.2.md, section 4), the wall-clock time when the monotonic clock
//! started, in nanoseconds since 1970 UTC, or 0 if the loader didn't know it.
//!
//! From interface 1.7 (docs/design/0038-network-stack.md, section 8) the wall clock can be
//! corrected while programs run, so offsets 32 to 79 hold it in full: a sequence number, then
//! the wall time at a moment of the monotonic clock, that moment, the slew's rate in parts per
//! million, when the slew ends, and how many times the clock has stepped. The sequence number is
//! odd while the kernel rewrites the rest; a reader takes it, the fields, and it again, and
//! tries again if it was odd or changed (a *sequence lock*, which lets the kernel write without
//! ever waiting for readers). Offset 24 is kept as a start time for programs built before 1.7.
//!
//! Offset 80 (from interface 1.8, note 0007, section 1) says which of the processor's optional
//! instructions programs may use, on processors that don't let a program ask: a bit for each,
//! set only if every core has it. On ARM64 bit 0 is AES and bit 1 PMULL; on x86-64 the word is
//! 0, since programs there ask with `CPUID`.

use crate::mem::object::MemoryObject;
use crate::sync::Once;
use crate::{arch, time};
use alloc::sync::Arc;

static PAGES: Once<(Arc<MemoryObject>, Arc<MemoryObject>)> = Once::new();

/// Builds the system pages. Called once, after the clock starts and before any process.
/// `boot_time_ns` is the wall-clock time the loader read (0 if unknown). The loader ran a
/// moment before the clock started, so it stands for the time the clock read 0, to within
/// the loader's hand-over (well under a second).
pub fn init(boot_time_ns: u64) {
    let code = MemoryObject::kernel(1).expect("out of memory for the system pages");
    let data = MemoryObject::kernel(1).expect("out of memory for the system pages");
    let bytes = arch::syspage_code();
    assert!(bytes.len() <= 4096 && &bytes[..8] == b"PBRSYSPG", "the system page's code is wrong");
    code.write(0, bytes).expect("fits in a page");
    // The header's interface version comes from the one place it's defined, so the system
    // page and the `version` call can never disagree.
    let (major, minor) = crate::syscall::VERSION;
    let mut v = [0u8; 4];
    v[0..2].copy_from_slice(&(major as u16).to_le_bytes());
    v[2..4].copy_from_slice(&(minor as u16).to_le_bytes());
    code.write(8, &v).expect("fits in a page");
    let (start, mult) = time::parameters();
    let mut d = [0u8; 32];
    d[0..8].copy_from_slice(&u64::from(arch::user_clock()).to_le_bytes());
    d[8..16].copy_from_slice(&start.to_le_bytes());
    d[16..24].copy_from_slice(&mult.to_le_bytes());
    d[24..32].copy_from_slice(&boot_time_ns.to_le_bytes());
    data.write(0, &d).expect("fits in a page");
    data.write(FEATURES, &arch::user_features().to_le_bytes()).expect("fits in a page");
    PAGES.set((code, data));
    time::wall_init(boot_time_ns);
}

/// Where the wall clock's record starts in the data page.
const WALL: u64 = 32;

/// Where the word saying which instructions programs may use is.
const FEATURES: u64 = 80;

/// Writes the wall clock into the data page (called holding the wall clock's lock, so writers
/// take turns).
pub fn publish_wall(w: &time::Wall) {
    use core::sync::atomic::{Ordering, fence};
    let Some((_, data)) = PAGES.get() else { return };
    let word = |i: u64| data.atomic_u64(WALL + 8 * i).expect("inside the data page");
    let seq = word(0);
    let s = seq.load(Ordering::Relaxed);
    seq.store(s | 1, Ordering::Relaxed);
    fence(Ordering::Release);
    word(1).store(w.base_wall as u64, Ordering::Relaxed);
    word(2).store(w.base_mono, Ordering::Relaxed);
    word(3).store(w.rate_ppm as u64, Ordering::Relaxed);
    word(4).store(w.slew_end, Ordering::Relaxed);
    word(5).store(w.steps, Ordering::Relaxed);
    // The old start time, for programs built before 1.7: what the wall clock reads less the
    // monotonic clock, now.
    let now = time::now_ns();
    let start = (w.at(now) - now as i64).max(0) as u64;
    data.atomic_u64(24).expect("inside the data page").store(start, Ordering::Relaxed);
    fence(Ordering::Release);
    seq.store((s | 1) + 1, Ordering::Release);
}

/// The (code, data) pages, for mapping into a new process.
pub fn pages() -> (Arc<MemoryObject>, Arc<MemoryObject>) {
    let (c, d) = PAGES.get().expect("the system pages aren't built yet");
    (c.clone(), d.clone())
}
