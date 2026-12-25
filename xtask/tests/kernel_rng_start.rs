// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The kernel's generator in its first minute (see `kernel_rng.rs`; a program of its own, since
//! the generator starts once).

#![cfg(target_arch = "x86_64")]
#![allow(dead_code)]

extern crate alloc;

#[path = "kernel_rng/mock.rs"]
mod mock;
use mock::{arch, boot_seeded, percpu, sync, time};
/// The kernel's print, as the host's.
#[macro_export]
macro_rules! kprintln { ($($t:tt)*) => { std::println!($($t)*) }; }
#[path = "../../kernel/src/rng.rs"]
mod rng;

use pbr_crypto::chacha20;

#[test]
fn a_hardware_generators_first_bytes_count_at_once() {
    rng::add(rng::Source::LoaderSeed, &[0; 32]);
    let _ = rng::start(1);
    let mut b = [0u8; 32];
    rng::fill(&mut b);
    // Everything the generator is, as someone who guessed the start-up jitter would know it.
    let core = sync::memory("a core's generator").remove(0);
    // Five seconds after the start, virtio-rng's first 64 bytes come: a quiet spell has ended.
    time::pass(5);
    rng::add_from_driver(7, &[0x5a; 64]);
    rng::fill(&mut b);
    let predicted = core.windows(32).any(|w| {
        let mut key: [u8; 32] = w.try_into().unwrap();
        let mut out = [0; 32];
        chacha20::fast_key_erasure(&mut key, &mut out);
        out == b
    });
    assert!(!predicted, "the bytes given out after the driver spoke don't depend on what it said");
}
