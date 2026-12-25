// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The kernel's random-number generator (docs/design/0036-kernel-1.6-random-numbers.md).
//!
//! Random numbers nobody can guess are what keys, TCP's starting numbers, DNS's question IDs
//! and hash tables' secret values are made from; a weak generator is the classic way good
//! cryptography fails. This one is the design Linux and the BSDs settled on:
//!
//! - **The pool** is a SHA-256 hash state that every source of unpredictability is fed into:
//!   the loader's seed, the processor's own instructions (`RDSEED`, `RNDRRS`), the jitter of
//!   timing a busy loop, the timing of interrupts, and drivers for hardware generators.
//!   Hashing means a bad source can't make the result worse: one that lies (or repeats) adds
//!   nothing, but takes nothing away.
//! - **The base key** (32 bytes) is made from the pool at each **reseed**: at the end of
//!   start-up, then every 60 seconds if the pool had new input, and at once when a driver adds
//!   bytes after a quiet spell (a virtual machine resumed from a snapshot).
//! - **Each core** runs its own ChaCha20 generator (note 0039's cipher, used as a stream of
//!   bytes) keyed from the base key, so cores never wait for each other. With **fast key
//!   erasure**, the first 32 bytes of each run of output become the core's next key, so someone
//!   who reads the kernel's memory later can't work out anything it gave out before. The base
//!   key is replaced the same way each time a core draws a key from it.
//!
//! `xtask/tests/kernel_rng.rs` runs this file on the host, with threads switched at every point.
//!
//! Everything is ready before the first program starts ([`start`]), so `random` (call 3)
//! never waits and never fails.

use crate::sync::{Level, Once, SpinLock};
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use pbr_crypto::chacha20;
use pbr_crypto::sha2::Sha256;
use pbr_crypto::wipe::{clearing_stack, wipe};

/// Where an input came from: its first byte in the pool, so inputs from different sources
/// never run together into the same bytes.
#[derive(Clone, Copy)]
pub enum Source {
    /// The loader's `random_seed` (the UEFI random protocol, or `RDRAND`).
    LoaderSeed = 1,
    /// The processor's own instructions.
    Processor = 2,
    /// Timings of a busy loop.
    Jitter = 3,
    /// When interrupts happened.
    Interrupts = 4,
    /// A driver for a hardware generator (call 4, `random_add`).
    Driver = 5,
    /// The time, the machine and its cores: not secret, but different on every start.
    Machine = 6,
}

/// Seconds between reseeds, when the pool has had new input.
const RESEED_SECONDS: u64 = 60;
/// The most bytes drivers may add, all together, each second (note 0036, section 3).
const DRIVER_BYTES_PER_SECOND: u64 = 64 * 1024;
/// How much of the stack is cleared after working with keys: more than any of it uses (which
/// `xtask/tests/kernel_rng_stack.rs` checks), and little enough of a kernel stack's 128 KiB.
const STACK: usize = 4096;

struct Pool {
    hash: Sha256,
    /// Whether anything was added since the last reseed.
    fresh: bool,
    /// The base key, replaced at each draw from it, and how many reseeds there have been (0:
    /// none yet).
    base: [u8; 32],
    generation: u64,
    last_reseed_ns: u64,
    /// When a driver last added bytes (`None`: none ever has), and how much drivers have added this second.
    last_driver_ns: Option<u64>,
    driver_second: u64,
    driver_bytes: u64,
}

impl Pool {
    /// Adds a record: where it is from, how long it is, and its bytes, given in pieces.
    fn add(&mut self, source: Source, pieces: &[&[u8]]) {
        let len: usize = pieces.iter().map(|p| p.len()).sum();
        self.hash.update(&[source as u8]);
        self.hash.update(&(len as u64).to_le_bytes());
        for p in pieces {
            self.hash.update(p);
        }
        self.fresh = true;
    }

    /// Makes a new base key from the pool, and starts the pool again so that what was mixed in
    /// before is carried forward. The two are separate hashes of one secret, so the pool left in
    /// memory doesn't give away the base key, nor anything made from it.
    fn reseed(&mut self, now_ns: u64) {
        let generation = self.generation + 1;
        // The stack this is worked out on is cleared too (see `clearing_stack`): a thread's kernel
        // stack is memory like any other, and outlives the call by a long time.
        clearing_stack::<STACK, _>(|| {
            self.hash.update(b"PBR reseed");
            self.hash.update(&generation.to_le_bytes());
            // (`finish` leaves the pool a fresh hash.)
            let mut root = self.hash.finish();
            let mut h = Sha256::new();
            let mut derive = |label: &[u8]| {
                h.update(&root);
                h.update(label);
                h.finish()
            };
            self.base = derive(b"PBR base key");
            let mut carried = derive(b"PBR pool");
            self.hash.update(&carried);
            wipe(&mut carried);
            wipe(&mut root);
        });
        self.generation = generation;
        self.fresh = false;
        self.last_reseed_ns = now_ns;
        GENERATION.store(generation, Ordering::Release);
    }

    /// Puts a key for a core's generator in `key`; answers the generation it belongs to. Every draw replaces the
    /// base key, so no two are ever the same, whoever asks and however they are interrupted,
    /// and no earlier one can be worked out from what is left.
    fn draw(&mut self, key: &mut [u8; 32]) -> u64 {
        chacha20::fast_key_erasure(&mut self.base, key);
        self.generation
    }
}

static POOL: SpinLock<Pool> = SpinLock::new(
    Level::Random,
    "the random pool",
    Pool {
        hash: Sha256::new(),
        fresh: false,
        base: [0; 32],
        generation: 0,
        last_reseed_ns: 0,
        last_driver_ns: None,
        driver_second: 0,
        driver_bytes: 0,
    },
);

/// The base key's generation, readable without the lock (0 before [`start`]).
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// A core's generator: its key, and the base key's generation it was made from.
struct CoreGen {
    key: [u8; 32],
    generation: u64,
}

/// One generator per core, by the core's number; made by [`start`].
static CORES: Once<Vec<SpinLock<CoreGen>>> = Once::new();

/// What [`start`] found, for the kernel's report.
static SOURCES: Once<String> = Once::new();

/// Interrupt timings not yet fed to the pool, one word per core (by core number, wrapping):
/// changed only with atomic operations, so an interrupt handler never takes a lock here.
static IRQ_MIX: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];

/// Feeds `bytes` into the pool, recorded as coming from `source`.
pub fn add(source: Source, bytes: &[u8]) {
    POOL.lock().add(source, &[bytes]);
}

/// Notes that interrupt `id` happened now: called from the interrupt path, so it only mixes
/// the time and the number into this core's word, with no lock.
pub fn interrupt(id: u32) {
    let core = crate::percpu::try_this().map_or(0, |c| c.index as usize) % IRQ_MIX.len();
    let t = crate::arch::random::cycles();
    let word = &IRQ_MIX[core];
    let mixed = word.load(Ordering::Relaxed).rotate_left(7) ^ t ^ u64::from(id) << 48;
    word.store(mixed, Ordering::Relaxed);
}

/// Gathers everything the machine offers, makes the first base key and the cores'
/// generators, and says which sources there were ("firmware seed, RDSEED, jitter"). Called once,
/// after the cores are known and before the first program starts.
pub fn start(cores: usize) -> &'static str {
    clearing_stack::<{ 16 * 1024 }, _>(|| gather(cores));
    CORES.set(
        (0..cores)
            .map(|_| {
                SpinLock::new(
                    Level::Random,
                    "a core's generator",
                    CoreGen { key: [0; 32], generation: 0 },
                )
            })
            .collect(),
    );
    sources()
}

/// [`start`]'s first part: the pool is filled and the first base key made.
fn gather(cores: usize) {
    let mut names: Vec<&str> = Vec::new();
    if crate::boot_seeded() {
        // Already in the pool (added as soon as the boot information was read).
        names.push("firmware seed");
    }
    if let Some(name) = crate::arch::random::hardware_source() {
        if let Some(mut words) = processor_words() {
            add(Source::Processor, &words);
            wipe(&mut words);
            names.push(name);
        } else {
            crate::kprintln!(
                "Random: the processor's {name} repeats itself or fails; it is ignored"
            );
        }
    }
    let mut timings = jitter();
    add(Source::Jitter, &timings);
    wipe(&mut timings);
    names.push("jitter");
    let mut machine = [0u8; 24];
    machine[..8].copy_from_slice(&crate::time::now_ns().to_le_bytes());
    machine[8..16].copy_from_slice(&crate::arch::random::cycles().to_le_bytes());
    machine[16..24].copy_from_slice(&(cores as u64).to_le_bytes());
    add(Source::Machine, &machine);
    POOL.lock().reseed(crate::time::now_ns());
    SOURCES.set(names.join(", "));
}

/// The sources [`start`] found.
pub fn sources() -> &'static str {
    SOURCES.get().map_or("not started", String::as_str)
}

/// 64 bytes from the processor's instruction, or `None` if it fails or keeps giving the same
/// value (as AMD's `RDRAND` did after a resume, in 2019: all ones).
fn processor_words() -> Option<[u8; 64]> {
    let mut out = [0u8; 64];
    let mut last = None;
    let mut repeats = 0;
    for chunk in out.chunks_exact_mut(8) {
        let w = crate::arch::random::hardware_word()?;
        if last == Some(w) {
            repeats += 1;
        }
        last = Some(w);
        chunk.copy_from_slice(&w.to_le_bytes());
    }
    // Two equal words in eight from a working 64-bit source would be a once-in-the-universe
    // event; any repeat means the source is broken.
    (repeats == 0).then_some(out)
}

/// Times a short loop of memory accesses 4096 times with the cycle counter, and hashes every
/// timing: the differences between runs come from caches, the memory bus and interrupts, which
/// nobody can predict from outside (note 0036, section 2).
fn jitter() -> [u8; 32] {
    let mut h = Sha256::new();
    let mut scratch = [0u8; 4096];
    let mut x: u64 = 0;
    for i in 0..4096usize {
        let t0 = crate::arch::random::cycles();
        for j in (0..scratch.len()).step_by(64) {
            let k = (j + i * 67) % scratch.len();
            scratch[k] = scratch[k].wrapping_add(x as u8 | 1);
            x = x.rotate_left(5) ^ u64::from(scratch[(k * 13) % scratch.len()]);
        }
        let t1 = crate::arch::random::cycles();
        h.update(&t1.wrapping_sub(t0).to_le_bytes());
    }
    // `x` depends on every access, so the compiler can't leave the loop out.
    h.update(&x.to_le_bytes());
    h.finish()
}

/// Reseeds if it is time: the pool has had new input and the last reseed was long enough ago.
fn maybe_reseed() {
    let now = crate::time::now_ns();
    let mut p = POOL.lock();
    // Interrupt timings gathered since the last look go in first.
    let mut words = [0u8; 8 * 64];
    let mut any = false;
    for (i, w) in IRQ_MIX.iter().enumerate() {
        let v = w.swap(0, Ordering::Relaxed);
        any |= v != 0;
        words[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    if any {
        p.add(Source::Interrupts, &[&words]);
    }
    if p.fresh && now.saturating_sub(p.last_reseed_ns) >= RESEED_SECONDS * 1_000_000_000 {
        p.reseed(now);
    }
}

/// Fills `out` with random bytes. Never fails, never waits for more randomness.
pub fn fill(out: &mut [u8]) {
    maybe_reseed();
    let Some(cores) = CORES.get() else {
        // Before `start` (nothing uses it then): a generator keyed straight from the pool, which
        // is changed so that the next call's key is another.
        clearing_stack::<STACK, _>(|| {
            let mut p = POOL.lock();
            let mut key = p.hash.clone().finish();
            p.add(Source::Machine, &[b"drawn from before the start"]);
            drop(p);
            chacha20::fast_key_erasure(&mut key, out);
            wipe(&mut key);
        });
        return;
    };
    let index = crate::percpu::try_this().map_or(0, |c| c.index as usize);
    let core = &cores[index % cores.len()];
    // A reseed since this core last took a key: draw a new one first. The two locks are never
    // held together, so between them this thread may be interrupted, and others may use this
    // core's generator or renew it themselves. So whether the key drawn is still news is decided
    // under the core's lock, which is then kept until the output is made.
    clearing_stack::<STACK, _>(|| {
        let stale = core.lock().generation != GENERATION.load(Ordering::Acquire);
        let mut key = [0; 32];
        let drawn = stale.then(|| POOL.lock().draw(&mut key));
        let mut g = core.lock();
        if let Some(generation) = drawn
            && g.generation < generation
        {
            g.key.copy_from_slice(&key);
            g.generation = generation;
        }
        wipe(&mut key);
        chacha20::fast_key_erasure(&mut g.key, out);
    });
}

/// A random `u64`, for the kernel's own uses (where programs are placed in their address
/// spaces).
pub fn next() -> u64 {
    let mut b = [0u8; 8];
    fill(&mut b);
    u64::from_le_bytes(b)
}

/// Bytes from a driver (call 4): mixed in, at most [`DRIVER_BYTES_PER_SECOND`] from all drivers
/// together (the rest is dropped quietly), and a reseed at once after a quiet spell.
pub fn add_from_driver(process: u64, bytes: &[u8]) {
    let now = crate::time::now_ns();
    let mut p = POOL.lock();
    let second = now / 1_000_000_000;
    if p.driver_second != second {
        p.driver_second = second;
        p.driver_bytes = 0;
    }
    let room = DRIVER_BYTES_PER_SECOND.saturating_sub(p.driver_bytes) as usize;
    let take = &bytes[..bytes.len().min(room)];
    if take.is_empty() {
        return;
    }
    p.driver_bytes += take.len() as u64;
    p.add(Source::Driver, &[&process.to_le_bytes(), take]);
    // The first bytes ever end a quiet spell too: they may be the only good ones there are.
    let quiet = p
        .last_driver_ns
        .is_none_or(|last| now.saturating_sub(last) >= RESEED_SECONDS * 1_000_000_000);
    p.last_driver_ns = Some(now);
    if quiet && p.generation > 0 {
        p.reseed(now);
    }
}
