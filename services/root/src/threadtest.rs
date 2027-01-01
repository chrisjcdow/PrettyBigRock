// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Tests `granite`'s threads (docs/design/0009-programs-and-granite.md, section 6), run by the
//! root program as part of the program self-test: a thread that nobody joins gives back its
//! stack (the memory where it kept its functions' variables) once it has ended, and not before.
//!
//! The 72-hour soak run found that it didn't: the display server draws each screenshot on a
//! thread of its own, never joins it, and lost 128 KiB each time.
//!
//! The same test found that the kernel left each ended thread's message page mapped, about 12 KiB
//! with the page tables for it, whether the thread was joined or not.

use crate::selftest::Outcome;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use core::hint::black_box;
use core::sync::atomic::{AtomicBool, Ordering};
use granite::notification::Notification;
use granite::{process, thread, time};

/// How many threads are started and never joined. If each lost its stack, 8 MiB would go.
const THREADS: u64 = 64;

/// How much more may be in use afterwards: the last few threads' stacks, which go when the next
/// thread starts, and what this program's own allocator took meanwhile.
const ALLOWED: u64 = 4 * thread::STACK_SIZE;

/// How long any one thread may take, in milliseconds.
const PATIENCE: u64 = 30_000;

/// How much of this program's budget is in use, in bytes.
fn used() -> Result<u64, String> {
    process::info(process::self_handle()).map(|i| i.used).map_err(|e| format!("{e}"))
}

/// Runs `f` on a thread that is never joined, and waits until it has ended.
fn run_unjoined(f: impl FnOnce() + Send + 'static) -> Outcome {
    let ended = Notification::create().map_err(|e| format!("a notification: {e}"))?;
    let handle = thread::spawn(f).map_err(|e| format!("starting a thread: {e}"))?;
    handle.thread().watch(&ended, 1).map_err(|e| format!("watching a thread: {e}"))?;
    // What "not joined" means: the handle goes while the thread may still be running.
    drop(handle);
    ended
        .wait(time::after_ms(PATIENCE))
        .map(|_| ())
        .map_err(|e| format!("waiting for a thread to end: {e}"))
}

/// Runs the test.
pub fn run() -> Outcome {
    // A thread that goes on running all the while, with something on its stack to look after. If
    // its stack were given back too early, it would fault, which ends this whole program.
    let go = Arc::new(Notification::create().map_err(|e| format!("a notification: {e}"))?);
    let ended = Notification::create().map_err(|e| format!("a notification: {e}"))?;
    let whole = Arc::new(AtomicBool::new(false));
    let (its_go, its_whole) = (go.clone(), whole.clone());
    let handle = thread::spawn(move || {
        // (`black_box` keeps the compiler from seeing that the array never changes, and so from
        // leaving it out.)
        let kept = black_box([0xA5u8; 4096]);
        let told = its_go.wait(time::after_ms(4 * PATIENCE)).is_ok();
        its_whole.store(told && black_box(&kept).iter().all(|&b| b == 0xA5), Ordering::SeqCst);
    })
    .map_err(|e| format!("starting a thread: {e}"))?;
    handle.thread().watch(&ended, 1).map_err(|e| format!("watching a thread: {e}"))?;
    drop(handle);

    let before = used()?;
    for _ in 0..THREADS {
        run_unjoined(|| ())?;
    }
    let after = used()?;

    go.signal(1).map_err(|e| format!("telling a thread to go on: {e}"))?;
    ended
        .wait(time::after_ms(PATIENCE))
        .map_err(|e| format!("the thread that kept running never ended: {e}"))?;
    if !whole.load(Ordering::SeqCst) {
        return Err("a running thread's stack was changed under it".into());
    }
    if after > before + ALLOWED {
        return Err(format!(
            "{THREADS} threads that nobody joined kept {} KiB after they ended",
            (after - before) / 1024
        ));
    }
    let kept = after.saturating_sub(before) / 1024;
    granite::println!("Unjoined threads: {THREADS} ended, {kept} KiB more in use");
    Ok(())
}
