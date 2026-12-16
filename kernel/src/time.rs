// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The kernel's clocks: the monotonic clock, nanoseconds since start-up
//! (docs/design/0005-kernel-core.md, section 6), from a counter the architecture layer supplies
//! that rises at a steady rate; and the wall clock, the time of day (below).

use crate::arch;
use core::sync::atomic::{AtomicU64, Ordering};

/// How often each core's timer interrupt ticks.
pub const TICK_HZ: u64 = 1000;

static FREQ: AtomicU64 = AtomicU64::new(0);
static START: AtomicU64 = AtomicU64::new(0);
/// Nanoseconds per counter tick, times 2^32.
static MULT: AtomicU64 = AtomicU64::new(0);

/// Starts the clock, once the architecture layer knows its counter's frequency.
pub fn init(freq: u64) {
    FREQ.store(freq, Ordering::Relaxed);
    MULT.store(((1_000_000_000u128 << 32) / u128::from(freq.max(1))) as u64, Ordering::Relaxed);
    START.store(arch::clock_counter(), Ordering::Relaxed);
}

/// Moves the clock to another counter without a jump: `switch` changes the counter the
/// architecture layer reads and returns its frequency, or `None` to stay as it was. Only used
/// at start-up, before any program reads the clock (note 0027, section 5). True if it moved.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))] // x86-64 core start-up uses it
pub fn change_counter(switch: impl FnOnce() -> Option<u64>) -> bool {
    let now = now_ns();
    let Some(freq) = switch() else { return false };
    FREQ.store(freq, Ordering::Relaxed);
    MULT.store(((1_000_000_000u128 << 32) / u128::from(freq.max(1))) as u64, Ordering::Relaxed);
    // The new counter's reading `now` nanoseconds ago becomes the clock's start.
    let ticks = (u128::from(now) * u128::from(freq) / 1_000_000_000) as u64;
    START.store(arch::clock_counter().wrapping_sub(ticks), Ordering::Relaxed);
    true
}

/// Nanoseconds since the clock started.
///
/// It's `(ticks × mult) >> 32` rather than a division, because programs compute exactly the
/// same thing in the system page without entering the kernel (note 0007, section 1), and a
/// multiplication and a shift are the same on every processor.
pub fn now_ns() -> u64 {
    let ticks = arch::clock_counter().wrapping_sub(START.load(Ordering::Relaxed));
    ((u128::from(ticks) * u128::from(MULT.load(Ordering::Relaxed))) >> 32) as u64
}

/// What the system page needs to compute [`now_ns`] itself: (counter at start, multiplier).
pub fn parameters() -> (u64, u64) {
    (START.load(Ordering::Relaxed), MULT.load(Ordering::Relaxed))
}

#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))] // x86-64 core start-up uses it
/// Waits, spinning, for `ns` nanoseconds. For start-up code that runs before the scheduler.
pub fn spin_ns(ns: u64) {
    let end = now_ns() + ns;
    while now_ns() < end {
        core::hint::spin_loop();
    }
}

// ---- The wall clock (kernel interface 1.7, docs/design/0038-network-stack.md, section 8)
//
// The wall clock is the time of day, in nanoseconds since 1970 UTC. It is kept as the wall time
// at some moment of the monotonic clock (`base_wall` at `base_mono`), and programs add how far
// the monotonic clock has gone since. The network service corrects it with `clock_adjust`:
// - a *step* moves it at once, and everyone watching is told (`clock_watch`);
// - a *slew* makes it run 500 microseconds a second fast or slow (NTP's own limit) until the
//   offset is made up, so it never jumps and never goes backwards.
// The same numbers are kept in the system data page (`syspage::publish_wall`), so programs
// read the wall clock without entering the kernel.

use crate::obj::Error;
use crate::obj::notification::Notification;
use crate::sync::{Level, SpinLock};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

/// How fast a slew moves the clock, in parts per million (500 µs a second).
pub const SLEW_PPM: i64 = 500;
/// The largest offset slewed rather than stepped: half a second (a slew of it takes about
/// seventeen minutes); the network service steps anything larger.
pub const MAX_SLEW_NS: i64 = 500_000_000;
/// The most programs told when the clock steps.
pub const MAX_WATCHERS: usize = 64;

/// The wall clock's state.
#[derive(Clone, Copy, Debug)]
pub struct Wall {
    /// The wall time at `base_mono`, in nanoseconds since 1970; 0 while unknown.
    pub base_wall: i64,
    /// The monotonic time it was taken at.
    pub base_mono: u64,
    /// How fast it runs beyond the monotonic clock until `slew_end`, in parts per million.
    pub rate_ppm: i64,
    /// When the slew ends (the monotonic time).
    pub slew_end: u64,
    /// How many times it has been stepped.
    pub steps: u64,
}

impl Wall {
    /// The wall time when the monotonic clock reads `mono` (not before `base_mono`).
    pub fn at(&self, mono: u64) -> i64 {
        let gone = mono.saturating_sub(self.base_mono);
        let slewing = mono.min(self.slew_end).saturating_sub(self.base_mono);
        self.base_wall
            .saturating_add(gone as i64)
            .saturating_add(self.rate_ppm * (slewing / 1_000) as i64 / 1_000)
    }
}

static WALL: SpinLock<Wall> = SpinLock::new(
    Level::WallClock,
    "the wall clock",
    Wall { base_wall: 0, base_mono: 0, rate_ppm: 0, slew_end: 0, steps: 0 },
);

/// Who is told when the clock steps: notifications (held weakly, so a program that has gone
/// is simply dropped) and their bits.
static WATCHERS: SpinLock<Vec<(Weak<Notification>, u64)>> =
    SpinLock::new(Level::ClockWatch, "who is told when the clock steps", Vec::new());

/// Sets the wall clock from the loader's reading (`boot_ns`, 0 if unknown) as the time the
/// monotonic clock read 0, and publishes it.
pub fn wall_init(boot_ns: u64) {
    let mut w = WALL.lock();
    w.base_wall = boot_ns.min(i64::MAX as u64) as i64;
    crate::syspage::publish_wall(&w);
}

/// Moves the wall clock by `offset_ns`: at once (`step`) or by slewing. A slew larger than
/// [`MAX_SLEW_NS`], or a step before 1970, is refused.
pub fn clock_adjust(offset_ns: i64, step: bool) -> Result<(), Error> {
    if !step && offset_ns.unsigned_abs() > MAX_SLEW_NS as u64 {
        return Err(Error::InvalidArgument);
    }
    let now = now_ns();
    {
        let mut w = WALL.lock();
        let current = w.at(now);
        let new_wall = if step { current.checked_add(offset_ns) } else { Some(current) };
        let Some(new_wall) = new_wall.filter(|t| *t >= 0) else {
            return Err(Error::InvalidArgument);
        };
        w.base_wall = new_wall;
        w.base_mono = now;
        if step {
            w.rate_ppm = 0;
            w.slew_end = now;
            w.steps += 1;
        } else {
            w.rate_ppm = offset_ns.signum() * SLEW_PPM;
            // |offset| / 500e-6 seconds of slewing, in nanoseconds.
            w.slew_end = now + offset_ns.unsigned_abs() * 1_000_000 / SLEW_PPM as u64;
        }
        crate::syspage::publish_wall(&w);
    }
    if step {
        tell_clock_watchers();
    }
    Ok(())
}

/// From now on, `bits` are signalled on `note` whenever the clock steps (note 0038, section 8).
/// Watching again with the same notification changes its bits.
pub fn clock_watch(note: &Arc<Notification>, bits: u64) -> Result<(), Error> {
    let mut list = WATCHERS.lock();
    list.retain(|(w, _)| w.strong_count() > 0);
    if let Some(entry) = list.iter_mut().find(|(w, _)| w.as_ptr() == Arc::as_ptr(note)) {
        entry.1 = bits;
        return Ok(());
    }
    if list.len() >= MAX_WATCHERS {
        return Err(Error::TableFull);
    }
    list.push((Arc::downgrade(note), bits));
    Ok(())
}

/// Signals everyone watching the clock. Called holding no lock.
fn tell_clock_watchers() {
    let live: Vec<(Arc<Notification>, u64)> =
        WATCHERS.lock().iter().filter_map(|(w, b)| w.upgrade().map(|n| (n, *b))).collect();
    for (n, bits) in live {
        n.signal(bits);
    }
}
