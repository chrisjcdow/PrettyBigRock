// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The tests of kernel interface 1.6, random numbers (docs/design/0036-kernel-1.6-random-numbers.md,
//! Testing), run by the root program as part of the program self-test:
//! - `random` from four threads at once, a megabyte in all: no 16-byte piece repeats, and every
//!   byte value turns up about as often as it should (a check that nothing is badly broken,
//!   not a proof of randomness);
//! - what is refused: more than 64 KiB, a buffer the program doesn't have, and `random_add`
//!   without the `ENTROPY` right or on the wrong kind of object.
//!
//! It also prints 8 random bytes, which differ from one start to the next.

use crate::selftest::Outcome;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::mem::ManuallyDrop;
use granite::handle::Handle;
use granite::lock::Lock;
use granite::sys::{self, Error, rights};
use granite::thread;

/// Bytes each of the four threads asks for.
const EACH: usize = 256 * 1024;

/// Runs every kernel 1.6 test. `machine` is the root program's machine capability (its raw
/// handle, which stays the root program's).
pub fn run(machine: Option<u32>) -> Outcome {
    match sys::version() {
        (1, minor) if minor >= 6 => {}
        (a, b) => return Err(format!("the kernel says it is interface {a}.{b}, not 1.6")),
    }
    // Four threads at once, in pieces of different sizes so every path is used; each leaves
    // what it got in `results` (an `Arc` is a shared pointer the threads all hold).
    let results: Arc<Lock<Vec<Vec<u8>>>> = Arc::new(Lock::new(Vec::new()));
    let mut threads = Vec::new();
    for t in 0..4 {
        let results = results.clone();
        let handle = thread::spawn(move || {
            let mut out = vec![0u8; EACH];
            let piece = [1, 31, 4064, 65536][t];
            for chunk in out.chunks_mut(piece) {
                granite::random::fill(chunk);
            }
            results.lock().push(out);
        })
        .map_err(|e| format!("starting a thread: {e}"))?;
        threads.push(handle);
    }
    for t in threads {
        t.join().map_err(|e| format!("a thread: {e}"))?;
    }
    let all: Vec<u8> = results.lock().concat();
    if all.len() != EACH * 4 {
        return Err("a thread didn't finish".into());
    }
    let mut seen = BTreeSet::new();
    for piece in all.chunks_exact(16) {
        if !seen.insert(piece) {
            return Err("a 16-byte piece came out twice".into());
        }
    }
    let mut counts = [0u32; 256];
    for &b in &all {
        counts[usize::from(b)] += 1;
    }
    // Each value is expected 4096 times; the spread of a fair count is about 64, so 640 either
    // way is ten times that: only a broken generator gets there.
    let expected = (all.len() / 256) as u32;
    if let Some((value, n)) =
        counts.iter().enumerate().find(|(_, n)| n.abs_diff(expected) > expected / 6)
    {
        return Err(format!(
            "byte {value} came {n} times in {} (expected about {expected})",
            all.len()
        ));
    }

    // What is refused.
    let mut big = vec![0u8; 64 * 1024 + 1];
    if sys::random(&mut big) != Err(Error::TooBig) {
        return Err("random gave more than 64 KiB".into());
    }
    // A buffer at an address the program hasn't mapped (just above 4 KiB, where nothing ever
    // is) must be refused, not written.
    let bad = sys::call(sys::num::RANDOM, [0x1000, 16, 0, 0, 0, 0]);
    if bad != Err(Error::BadAddress) {
        return Err(format!("random into an unmapped buffer: {bad:?}"));
    }
    if let Some(m) = machine {
        let original = ManuallyDrop::new(Handle::from_raw(m));
        let power_only = original
            .duplicate(rights::POWER | rights::DUPLICATE)
            .map_err(|e| format!("copying the machine capability: {e}"))?;
        if sys::random_add(power_only.raw(), b"some bytes") != Err(Error::NoRight) {
            return Err("random_add without ENTROPY wasn't refused".into());
        }
        let entropy = original
            .duplicate(rights::ENTROPY)
            .map_err(|e| format!("copying the machine capability: {e}"))?;
        sys::random_add(entropy.raw(), b"some bytes").map_err(|e| format!("random_add: {e}"))?;
        if sys::random_add(entropy.raw(), &[0; 4097]) != Err(Error::TooBig) {
            return Err("random_add took more than 4 KiB".into());
        }
    }
    let log = Handle::from_raw(granite::log::handle());
    let log = ManuallyDrop::new(log);
    if sys::random_add(log.raw(), b"x") != Err(Error::WrongType) {
        return Err("random_add on the kernel log wasn't refused".into());
    }
    let sample = granite::random::u64();
    granite::println!("Random sample: {sample:016x}");
    Ok(())
}
