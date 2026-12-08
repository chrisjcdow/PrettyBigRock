// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Random numbers from the kernel (docs/design/0036-kernel-1.6-random-numbers.md): unpredictable,
//! suitable for keys, and ready from the moment a program starts.
//!
//! There is deliberately no second generator inside each program: one that is copied (a
//! process forked, a virtual machine cloned) would hand out the same numbers twice, a famous
//! source of repeated keys. Every program asks the kernel, which is cheap enough.

use crate::handle::Handle;
use crate::sys;

/// Fills `buf` with random bytes. It can't fail in a running program (a program's own buffer
/// is always somewhere it may write); if the kernel can't be asked at all (a host test, with
/// no kernel underneath), it stops the program rather than give out bytes that aren't random.
pub fn fill(buf: &mut [u8]) {
    for chunk in buf.chunks_mut(64 * 1024) {
        if let Err(e) = sys::random(chunk) {
            panic!("no random numbers from the kernel: {e}");
        }
    }
}

/// A random `u64`, for things like a hash table's secret starting value.
pub fn u64() -> u64 {
    let mut b = [0u8; 8];
    fill(&mut b);
    u64::from_le_bytes(b)
}

/// Adds `bytes` from a hardware generator to the kernel's pool, through `machine`: the machine
/// capability with the `ENTROPY` right, which only drivers of such generators are given
/// (start-up role `ENTROPY`). At most 4 KiB a call; the kernel takes at most 64 KiB a second from
/// all drivers together and mixes it in, never counting on it.
pub fn add(machine: &Handle, bytes: &[u8]) -> crate::Result<()> {
    for chunk in bytes.chunks(4096) {
        sys::random_add(machine.raw(), chunk)?;
    }
    Ok(())
}
