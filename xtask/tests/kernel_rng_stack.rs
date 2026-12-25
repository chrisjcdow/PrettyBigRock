// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What the kernel's generator leaves on the stack of the thread that asked for random bytes, and
//! on the start-up stack (note 0036, decision 3: "someone who reads the kernel's memory later
//! still can't work out earlier outputs").

#![cfg(target_arch = "x86_64")]
#![allow(dead_code)]

extern crate alloc;

#[path = "kernel_rng/mock.rs"]
mod mock;
use mock::{boot_seeded, percpu, sync, time};
mod arch {
    pub mod random {
        pub use crate::mock::arch::random::cycles;
        pub fn hardware_source() -> Option<&'static str> {
            Some("RDSEED")
        }
        /// (As good as random to this test, which finds them where they are left.)
        pub fn hardware_word() -> Option<u64> {
            Some(cycles().wrapping_mul(0x9e37_79b9_7f4a_7c15))
        }
    }
}
/// The kernel's print, as the host's.
#[macro_export]
macro_rules! kprintln { ($($t:tt)*) => { std::println!($($t)*) }; }
#[path = "../../kernel/src/rng.rs"]
mod rng;

use pbr_crypto::chacha20::fast_key_erasure;
use pbr_crypto::sha2::Sha256;
use std::hint::black_box;

const DEPTH: usize = 64 * 1024;

#[inline(never)]
fn clean() {
    let mut a = [0u8; DEPTH + 8192];
    pbr_crypto::wipe::wipe(&mut a);
    black_box(&a);
}

#[inline(never)]
fn copy_below(out: &mut [u8]) {
    let here = 0u8;
    let start = (black_box(&raw const here).addr() & !7) - out.len();
    let mut i = 0;
    while i < out.len() {
        // SAFETY: this thread's own stack, which `clean` has just had mapped and written.
        out[i] = unsafe { std::ptr::with_exposed_provenance::<u8>(start + i).read_volatile() };
        i += 1;
    }
}

fn after(f: impl FnOnce()) -> Vec<u8> {
    let mut out = vec![0; DEPTH];
    clean();
    below(f);
    copy_below(&mut out);
    out
}

/// `f`, with its frame well below where `copy_below`'s own will be.
#[inline(never)]
fn below(f: impl FnOnce()) {
    let mut gap = [0u8; 2048];
    black_box(&mut gap);
    f();
    black_box(&mut gap);
}

/// The first 32 bytes a core gives out with `key` as its key.
fn gives(mut key: [u8; 32]) -> [u8; 32] {
    let mut out = [0; 32];
    fast_key_erasure(&mut key, &mut out);
    out
}
/// The core's key drawn first from a base key made from `root`.
fn from_root(root: &[u8]) -> [u8; 32] {
    let mut base = Sha256::digest(&[root, b"PBR base key"].concat());
    let mut key = [0; 32];
    fast_key_erasure(&mut base, &mut key);
    key
}

/// What the hash whose memory `w` was gives, if it can be one (a moved hash leaves its old bytes).
fn finished(w: &[u8]) -> Option<[u8; 32]> {
    // The number of bytes waiting is one of the last two words (the compiler orders the fields).
    let word = |i: usize| u64::from_le_bytes(w[i..i + 8].try_into().unwrap());
    if word(96) >= 64 || word(104) >= 1 << 32 || word(96) != word(104) % 64 {
        return None;
    }
    // SAFETY: plain numbers, all of them read; the one that must be below 64 has been checked.
    let mut h = unsafe { w.as_ptr().cast::<Sha256>().read_unaligned() };
    Some(h.finish())
}

#[test]
fn nothing_on_the_stack_gives_away_what_was_given_out() {
    let mut found = Vec::new();
    let mut h = Sha256::new();
    h.update(&[5; 100]);
    // SAFETY: plain numbers with no padding.
    let raw: [u8; 112] = unsafe { std::mem::transmute_copy(&h) };
    assert_eq!(finished(&raw), Some(h.finish()), "the control: a `Sha256` isn't laid out so");

    // Start-up: the pool's inputs, still there when `start` has returned.
    let left = after(|| {
        black_box(rng::start(1));
    });
    let mut first = Box::new([0u8; 32]);
    let stack = after(|| rng::fill(&mut *first));
    drop(stack);
    let record = |h: &mut Sha256, source: u8, b: &[u8]| {
        h.update(&[source]);
        h.update(&(b.len() as u64).to_le_bytes());
        h.update(b);
    };
    let now = time::now_ns().to_le_bytes();
    let machines: Vec<&[u8]> =
        left.windows(24).filter(|w| w[..8] == now && w[16..] == 1u64.to_le_bytes()).collect();
    let live = |w: &&[u8]| w.iter().filter(|b| **b == 0).count() < 8;
    let words: Vec<&[u8]> = left.windows(64).step_by(8).filter(live).collect();
    let jitters: Vec<&[u8]> = left.windows(32).step_by(8).filter(live).collect();
    println!(
        "start: {} machine, {} words, {} jitter candidates",
        machines.len(),
        words.len(),
        jitters.len()
    );
    'all: for m in &machines {
        for w in &words {
            let mut h = Sha256::new();
            record(&mut h, 2, w);
            for j in &jitters {
                let mut h = h.clone();
                record(&mut h, 3, j);
                record(&mut h, 6, m);
                h.update(b"PBR reseed");
                h.update(&1u64.to_le_bytes());
                if gives(from_root(&h.finish())) == *first {
                    found.push("start leaves all the pool's inputs");
                    break 'all;
                }
            }
        }
    }

    for what in ["with a reseed", "with a new key only"] {
        rng::add(rng::Source::Machine, b"something new");
        time::pass(61);
        if what == "with a new key only" {
            // A driver's bytes after a quiet spell have the base key remade, off this stack.
            std::thread::spawn(|| rng::add_from_driver(7, &[1; 64])).join().unwrap();
        }
        let mut mine = Box::new([0u8; 32]);
        let stack = after(|| rng::fill(&mut *mine));
        assert_eq!(size_of::<Sha256>(), 112);
        for (at, w) in stack.windows(112).enumerate().step_by(8) {
            if finished(w).is_some_and(|root| gives(from_root(&root)) == *mine) {
                println!("{what}: the whole pool, {} bytes down", DEPTH - at);
                found.push("fill leaves the pool's hash");
            }
        }
        for (at, w) in stack.windows(32).enumerate() {
            let k: [u8; 32] = w.try_into().unwrap();
            if gives(k) == *mine {
                println!("{what}: the core's key, {} bytes down", DEPTH - at);
                found.push("fill leaves the core's key");
            }
            if gives(from_root(w)) == *mine {
                println!("{what}: the reseed's root, {} bytes down", DEPTH - at);
                found.push("fill leaves the reseed's root");
            }
            let mut base = k;
            let mut key = [0; 32];
            fast_key_erasure(&mut base, &mut key);
            if gives(key) == *mine {
                println!("{what}: the base key, {} bytes down", DEPTH - at);
                found.push("fill leaves the base key");
            }
        }
    }
    // The driver whose bytes had the base key remade: its thread's stack, and what is given out next.
    time::pass(61);
    let stack = after(|| rng::add_from_driver(7, &[1; 64]));
    let mut next = Box::new([0u8; 32]);
    rng::fill(&mut *next);
    for (at, w) in stack.windows(112).enumerate().step_by(8) {
        if finished(w).is_some_and(|root| gives(from_root(&root)) == *next) {
            println!("after a driver: the whole pool, {} bytes down", DEPTH - at);
            found.push("a reseed leaves the pool's hash");
        }
        if gives(from_root(&w[..32])) == *next {
            found.push("a reseed leaves the root");
        }
    }
    assert!(found.is_empty(), "{found:?}");
}
