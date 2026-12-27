// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The kernel counting itself, for the soak test
//! (docs/design/0043-m8-tests-stages-and-release.md, section 4a).
//!
//! A **leak** is something made again and again and never given back: a page of memory, an
//! object, a *handle* (the number a program knows a capability by). One is harmless; one a
//! minute stops a computer that has been on for weeks. So a system left running for days counts
//! what it holds every ten minutes, and `cargo xtask soak-check` looks for a count that never
//! stops growing.
//!
//! With `soak` on the kernel's command line ([`start`]), a kernel thread writes the counts to
//! the log; without it nothing here runs but the counters themselves, which cost one atomic
//! addition when an object is made and one when it is freed.
//!
//! The objects are counted by a [`Counted`] inside each one, not by walking the processes: a
//! process that has ended but is still held by somebody is on no list, and is what a leak looks
//! like.

use crate::obj::caps;
use crate::obj::process::Process;
use crate::{console, kprintln, mem, sched, time};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

/// The kinds of object that are counted. `as usize` turns one into its place in [`LIVE`].
#[derive(Clone, Copy)]
pub enum Kind {
    /// Processes, from their making until nothing refers to them.
    Process,
    /// Threads, the kernel's own too.
    Thread,
    /// Memory objects.
    Memory,
    /// Endpoints.
    Endpoint,
    /// Notifications.
    Notification,
    /// Replies not yet used or closed.
    Reply,
}

/// How many of each [`Kind`] exist now.
static LIVE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Part of an object that is counted: made with it, and dropped with it.
///
/// Rust drops a struct's fields when it drops the struct, so an object holding one of these
/// can't be freed without being counted out, whichever way it goes.
pub struct Counted(Kind);

impl Counted {
    /// Counts one more `kind`.
    pub fn new(kind: Kind) -> Counted {
        // (`Relaxed`: these are only counts; nothing else is ordered by them.)
        LIVE[kind as usize].fetch_add(1, Ordering::Relaxed);
        Counted(kind)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        LIVE[self.0 as usize].fetch_sub(1, Ordering::Relaxed);
    }
}

/// How often the counts are written, unless the command line says otherwise.
const EVERY_SECONDS: u64 = 600;

/// How often the command line asks for the counts, in seconds: `soak` (every ten minutes) or
/// `soak=SECONDS`. `None` if it doesn't.
fn asked(command_line: &str) -> Option<u64> {
    command_line.split_whitespace().find_map(|w| match w.strip_prefix("soak=") {
        Some(n) => n.parse().ok().filter(|&n| n > 0),
        None => (w == "soak").then_some(EVERY_SECONDS),
    })
}

/// Starts writing the counts, if the command line asks for it.
pub fn start(command_line: &str) {
    let Some(every) = asked(command_line) else { return };
    kprintln!("Census: counting every {every} s");
    sched::spawn("census", sched::NORMAL, move || {
        let mut number = 0u64;
        loop {
            // Up to the next whole multiple, so that the time taken counting doesn't add up.
            let every_ns = every.saturating_mul(1_000_000_000);
            sched::sleep_ns(every_ns - time::now_ns() % every_ns);
            number += 1;
            write(number);
        }
    });
}

/// What the running processes with one name hold together. An app is started many times under
/// new numbers, so its name is what can be followed over days.
#[derive(Default)]
struct Held {
    processes: u64,
    threads: u64,
    handles: u64,
    used: u64,
}

/// Writes one census.
fn write(number: u64) {
    let live = |k: Kind| LIVE[k as usize].load(Ordering::Relaxed);
    let (free, total) = mem::pmm::stats();
    // The derivation tree has a node for every capability, and one for every mapping. (The lock
    // is given back at the end of this line.)
    let capabilities = caps::lock().len();
    kprintln!(
        "Census {number}: up {} s, pages free {free} of {total}, heap {}, capabilities \
         {capabilities}, processes {}, threads {}, memory objects {}, endpoints {}, \
         notifications {}, replies {}, records {}",
        time::now_ns() / 1_000_000_000,
        mem::heap::IN_USE.load(Ordering::Relaxed),
        live(Kind::Process),
        live(Kind::Thread),
        live(Kind::Memory),
        live(Kind::Endpoint),
        live(Kind::Notification),
        live(Kind::Reply),
        console::records(),
    );
    let mut names: BTreeMap<String, Held> = BTreeMap::new();
    for p in running() {
        let h = names.entry(p.name.clone()).or_default();
        h.processes += 1;
        h.threads += p.thread_count();
        h.handles += p.table.lock().used() as u64;
        h.used += p.budget.used();
    }
    for (name, h) in &names {
        kprintln!(
            "Census {number}: \"{name}\": processes {}, threads {}, handles {}, used {}",
            h.processes,
            h.threads,
            h.handles,
            h.used
        );
    }
    kprintln!("Census {number}: done");
}

/// Every process that has a thread, once each.
fn running() -> Vec<Arc<Process>> {
    let mut found: BTreeMap<u64, Arc<Process>> = BTreeMap::new();
    for t in sched::threads() {
        if let Some(u) = &t.user {
            found.entry(u.process.id).or_insert_with(|| u.process.clone());
        }
    }
    found.into_values().collect()
}
