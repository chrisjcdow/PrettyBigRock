// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The tests of kernel interface 1.7, the wall clock and originals
//! (docs/design/0038-network-stack.md, section 8 and Changes), run by the root program as part
//! of the program self-test:
//! - what is refused: `clock_adjust` without the `CLOCK` right or on the wrong kind of object, a
//!   slew of more than half a second, a step before 1970, and watching with no bits;
//! - a step of an hour moves the wall clock by exactly that, tells a watcher, and leaves the
//!   monotonic clock alone;
//! - a slew makes the wall clock run exactly 500 parts per million fast: computed at two moments
//!   of the monotonic clock 200 ms apart, the wall clock differs by 200.1 ms;
//! - afterwards the clock is put back exactly where it would have been, the slew stopped;
//! - `handle_info` says which capabilities are originals (none above them to revoke them).

use crate::selftest::Outcome;
use alloc::format;
use core::mem::ManuallyDrop;
use granite::handle::Handle;
use granite::memory::Memory;
use granite::notification::Notification;
use granite::sys::{self, Error, rights};
use granite::time;

const HOUR: i64 = 3600 * 1_000_000_000;

/// Runs every kernel 1.7 test. `machine` is the root program's machine capability (its raw
/// handle, which stays the root program's).
pub fn run(machine: Option<u32>) -> Outcome {
    match sys::version() {
        (1, minor) if minor >= 7 => {}
        (a, b) => return Err(format!("the kernel says it is interface {a}.{b}, not 1.7")),
    }
    let Some(m) = machine else { return Err("no machine capability".into()) };
    let original = ManuallyDrop::new(Handle::from_raw(m));
    let clock = original
        .duplicate(rights::CLOCK)
        .map_err(|e| format!("copying the machine capability: {e}"))?;
    let power_only = original
        .duplicate(rights::POWER)
        .map_err(|e| format!("copying the machine capability: {e}"))?;

    // What is refused.
    if sys::clock_adjust(power_only.raw(), 1, true) != Err(Error::NoRight) {
        return Err("clock_adjust without CLOCK wasn't refused".into());
    }
    let log = ManuallyDrop::new(Handle::from_raw(granite::log::handle()));
    if sys::clock_adjust(log.raw(), 1, true) != Err(Error::WrongType) {
        return Err("clock_adjust on the kernel log wasn't refused".into());
    }
    if sys::clock_adjust(clock.raw(), 600_000_000, false) != Err(Error::InvalidArgument) {
        return Err("a slew of 0.6 s wasn't refused".into());
    }
    if sys::clock_adjust(clock.raw(), i64::MIN / 2, true) != Err(Error::InvalidArgument) {
        return Err("a step to before 1970 wasn't refused".into());
    }
    let raw = sys::call(sys::num::CLOCK_ADJUST, [clock.raw().into(), 1, 2, 0, 0, 0]);
    if raw != Err(Error::InvalidArgument) {
        return Err(format!("clock_adjust with step = 2: {raw:?}"));
    }
    let note = Notification::create().map_err(|e| format!("a notification: {e}"))?;
    if sys::clock_watch(note.0.raw(), 0) != Err(Error::InvalidArgument) {
        return Err("clock_watch with no bits wasn't refused".into());
    }

    // Where the clock should be throughout: the wall time now, plus the monotonic clock's gone.
    let (m0, w0) = now_both()?;
    let expected = |m: u64| w0 as i128 + (m - m0) as i128;

    // A step of an hour, which the watcher hears of.
    sys::clock_watch(note.0.raw(), 0b100).map_err(|e| format!("clock_watch: {e}"))?;
    let steps = sys::wall_clock_steps();
    sys::clock_adjust(clock.raw(), HOUR, true).map_err(|e| format!("a step: {e}"))?;
    let (m1, w1) = now_both()?;
    let off = w1 as i128 - expected(m1);
    if off != i128::from(HOUR) {
        return Err(format!("after a step of an hour, the clock is {off} ns on"));
    }
    if sys::wall_clock_steps() != steps + 1 {
        return Err("the step count didn't move".into());
    }
    match note.wait(time::NOW) {
        Ok(bits) if bits & 0b100 != 0 => {}
        other => return Err(format!("the watcher wasn't told of the step: {other:?}")),
    }
    if m1 < m0 {
        return Err("the monotonic clock went back".into());
    }

    // A slew of 100 ms forwards: 500 parts per million while it lasts (200 s).
    sys::clock_adjust(clock.raw(), 100_000_000, false).map_err(|e| format!("a slew: {e}"))?;
    let (m2, _) = now_both()?;
    let at = |m: u64| sys::wall_clock_at(m).ok_or("the wall clock went unknown");
    let a = at(m2)?;
    let b = at(m2 + 200_000_000)?;
    let gain = (b - a) as i64 - 200_000_000;
    if gain != 100_000 {
        return Err(format!("200 ms of slewing gained {gain} ns, not 100,000"));
    }
    // Long after the slew ends, it has gained the 100 ms: less only the little it had already
    // gained between the kernel starting the slew and `m2` (500 ns a millisecond).
    let far = m2 + 1_000_000_000_000;
    let gained = at(far)? as i128 - at(m2)? as i128 - 1_000_000_000_000;
    if !(99_999_000..=100_000_000).contains(&gained) {
        return Err(format!("the whole slew gained {gained} ns, not 100 ms"));
    }

    // Put it back where it would have been, which stops the slew too.
    let (m3, w3) = now_both()?;
    let back = expected(m3) - w3 as i128;
    sys::clock_adjust(clock.raw(), back as i64, true)
        .map_err(|e| format!("putting it back: {e}"))?;
    let (m4, w4) = now_both()?;
    let left = w4 as i128 - expected(m4);
    // The slew went on, at 500 millionths, from `m3` until the kernel stopped it: how long that
    // was depends on the machine (an emulated one can take milliseconds), but not more than until
    // `m4`. A few nanoseconds more for rounding.
    let slewed = i128::from(m4 - m3) / 2000 + 4;
    if left.abs() > slewed {
        return Err(format!("the clock was put back {left} ns out, when {slewed} is the most"));
    }
    let _ = note.wait(time::NOW);
    originals()
}

/// `handle_info`'s answer for an original (note 0038, Changes, 17 December): memory just made
/// is one; a copy of it isn't; and once the original is closed, the copy is re-parented to
/// nothing (note 0006) and so becomes one.
fn originals() -> Outcome {
    let made = Memory::create(4096).map_err(|e| format!("making memory: {e}"))?;
    let copy = made.0.duplicate(rights::ALL).map_err(|e| format!("copying memory: {e}"))?;
    match (made.0.is_original(), copy.is_original()) {
        (Ok(true), Ok(false)) => {}
        other => return Err(format!("original and copy said {other:?}, not (true, false)")),
    }
    drop(made);
    match copy.is_original() {
        Ok(true) => Ok(()),
        other => Err(format!("the copy whose original was closed said {other:?}")),
    }
}

/// The monotonic clock, and the wall clock at that same moment.
fn now_both() -> Result<(u64, u64), alloc::string::String> {
    let m = time::now();
    let w = sys::wall_clock_at(m).ok_or("the wall clock is unknown")?;
    Ok((m, w))
}
