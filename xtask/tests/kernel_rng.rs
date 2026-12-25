// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The kernel's generator (`kernel/src/rng.rs`, the file itself) on the host: what a thread
//! preempted, or moved to another core, in the middle of `fill` does to it, and what a copy of
//! the kernel's memory gives away (note 0036, decision 3).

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
use pbr_crypto::sha2::Sha256;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, Once};

fn started() -> MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    static START: Once = Once::new();
    let g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    START.call_once(|| _ = rng::start(1));
    g
}

fn random() -> [u8; 32] {
    let mut b = [0; 32];
    rng::fill(&mut b);
    b
}

/// Has a new base key made at the next `fill`, as happens every minute.
fn due_a_reseed() {
    rng::add(rng::Source::Machine, b"something new");
    time::pass(61);
}

#[test]
fn a_thread_preempted_inside_fill_never_shares_its_bytes() {
    let _g = started();
    let mut shared = Vec::new();
    for at in 1..=8 {
        due_a_reseed();
        // Another program's thread runs, and asks for random bytes, as the `at`th lock is let go.
        let other = Rc::new(RefCell::new(None));
        let (theirs, mut n) = (other.clone(), 0);
        sync::on_unlock(Some(Box::new(move |_| {
            n += 1;
            if n == at {
                *theirs.borrow_mut() = Some(random());
            }
        })));
        let mine = random();
        sync::on_unlock(None);
        if other.borrow().is_some_and(|t| t == mine) {
            shared.push(at);
        }
    }
    assert!(shared.is_empty(), "two threads got the same 32 bytes when switched at {shared:?}");
}

#[test]
fn threads_on_one_generator_never_share_bytes() {
    let _g = started();
    let (mut same, rounds) = (0, 20_000);
    let gate = std::sync::Barrier::new(2);
    let one = || {
        let mut all = Vec::new();
        for _ in 0..rounds {
            if gate.wait().is_leader() {
                due_a_reseed();
            }
            gate.wait();
            all.push(random());
        }
        all
    };
    let (a, b) = std::thread::scope(|s| {
        let h = s.spawn(one);
        (one(), h.join().unwrap())
    });
    for (x, y) in a.iter().zip(&b) {
        same += usize::from(x == y);
    }
    assert_eq!(same, 0, "of {rounds} pairs of calls after a reseed, this many were identical");
}

/// Everywhere in `memory` (the pool's) that `secret`, the first 32 bytes core 0 gave out after a
/// reseed, can be worked out from: as a base key, or as the secret base keys are made from.
fn give_away(memory: &[Vec<u8>], secret: &[u8; 32]) -> Vec<usize> {
    let mut found = Vec::new();
    for (at, w) in memory.iter().flat_map(|m| m.windows(32).enumerate()) {
        let as_it_is: [u8; 32] = w.try_into().unwrap();
        let as_root = Sha256::digest(&[w, b"PBR base key"].concat());
        for mut base in [as_it_is, as_root] {
            let (mut key, mut out) = ([0; 32], [0; 32]);
            chacha20::fast_key_erasure(&mut base, &mut key);
            chacha20::fast_key_erasure(&mut key, &mut out);
            if out == *secret {
                found.push(at);
            }
        }
    }
    found
}

#[test]
fn the_kernels_memory_doesnt_give_away_what_was_given_out() {
    let _g = started();
    due_a_reseed();
    // The memory just after the reseed, before anything is drawn from it: a control, to show
    // that the attack below works on a key that is still there.
    let before = Rc::new(RefCell::new(None));
    let keep = before.clone();
    sync::on_unlock(Some(Box::new(move |_| {
        keep.borrow_mut().get_or_insert_with(|| sync::memory("the random pool"));
    })));
    let secret = random();
    sync::on_unlock(None);
    let before = before.borrow_mut().take().unwrap();
    assert!(!give_away(&before, &secret).is_empty(), "the control: this test no longer attacks");
    // Later, someone reads the kernel's memory.
    time::pass(30);
    let found = give_away(&sync::memory("the random pool"), &secret);
    assert!(found.is_empty(), "worked out from the pool's memory, at offsets {found:?}");
}
