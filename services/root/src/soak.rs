// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The root program's part of the soak test
//! (docs/design/0043-m8-tests-stages-and-release.md, section 4a): the system left running for
//! days, to find what grows a little at a time and never stops.
//!
//! With `soak` on the kernel's command line, beside a system running as it does for a person,
//! this:
//! - in one stretch of six hours a day, stops a service every ten minutes as a crash would, in
//!   turn, and waits for it to be back. It says so three minutes before, so that whoever drives
//!   the desktop can stop in time. The rest of the day nothing is stopped: a restart gives back
//!   everything a service held, so its own slow leak shows only if it is left running;
//! - writes to the log what the kernel can't count (its own counts are `kernel/src/census.rs`):
//!   the network service's open sockets, and the space used on each volume.
//!
//! With `soakleak` too, it leaks on purpose: one more handle kept every minute, to show that the
//! test finds a leak. That part isn't in a release build.

use crate::supervisor::{Kind, NETWORK_CONTROL, STORAGE_ADMIN, Supervisor};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use granite::time;
use pbr_interfaces::pbr_file as file;
use pbr_interfaces::pbr_network_control as control;
use pbr_interfaces::pbr_storage::{self as storage, VolumeState};

/// How often the counts are written: as often as the kernel writes its own.
const COUNT_EVERY_S: u64 = 600;
/// How often a service is stopped, in the stretch of the day when they are.
const STOP_EVERY_S: u64 = 600;
/// How long before a service is stopped it is said.
const WARNING_S: u64 = 180;
/// The stretches repeat every day since the start.
const DAY_S: u64 = 24 * 3600;
/// Between these moments of each day services are stopped: from the second hour, when the counts
/// have settled, to the end of the seventh.
const STOPS_FROM_S: u64 = 3600;
const STOPS_UNTIL_S: u64 = 7 * 3600;
/// How long a stopped service may take to be running again.
const BACK_WITHIN_S: u64 = 120;

/// The services stopped, in turn. (Stopping the users service is left out: it does what
/// stopping the storage service does to a session, which starts afresh.)
const STOPPED: [Kind; 6] =
    [Kind::Input, Kind::Network, Kind::Display, Kind::Update, Kind::Storage, Kind::Devmgr];

/// What the command line asks of this module.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Asked {
    /// How many times faster than usual everything here happens, for trying the test itself.
    faster: u64,
    /// Leak on purpose.
    leak: bool,
}

impl Asked {
    /// Reads `soak`, `soak=SECONDS` (a count every so many seconds, and the rest in proportion)
    /// and `soakleak`. `None` if there is no soak test in this start.
    pub fn read(args: &str) -> Option<Asked> {
        let mut words = args.split_whitespace();
        let every = words.find_map(|w| match w.strip_prefix("soak=") {
            Some(n) => n.parse().ok().filter(|&n: &u64| n > 0),
            None => (w == "soak").then_some(COUNT_EVERY_S),
        })?;
        let leak = !cfg!(pbr_release_build) && args.split_whitespace().any(|w| w == "soakleak");
        Some(Asked { faster: (COUNT_EVERY_S / every).max(1), leak })
    }
}

/// Runs for as long as the system does.
pub fn run(sup: &Supervisor, asked: Asked) -> ! {
    let ms = |seconds: u64| seconds * 1000 / asked.faster;
    granite::info!(
        "Soak: a count every {} s, and from {} s to {} s of every {} s a service stopped every {} s{}",
        ms(COUNT_EVERY_S) / 1000,
        ms(STOPS_FROM_S) / 1000,
        ms(STOPS_UNTIL_S) / 1000,
        ms(DAY_S) / 1000,
        ms(STOP_EVERY_S) / 1000,
        if asked.leak { ", leaking a handle every minute" } else { "" }
    );
    let start = time::now();
    // When each thing is due next, in milliseconds since `start`. Adding to the time it was due,
    // not to the time it was done, keeps a three-day run from drifting.
    let (mut count_at, mut stop_at) = (ms(COUNT_EVERY_S), next_stop(0) / asked.faster);
    let mut leak_at = 60_000;
    let mut warned = false;
    let mut turn = STOPPED.iter().cycle();
    let mut next = STOPPED[0];
    let mut kept = Vec::new();
    loop {
        let now = time::now().saturating_sub(start) / 1_000_000;
        if asked.leak && now >= leak_at {
            leak_at += 60_000;
            // Any handle will do: one more way to reach the network service, never closed.
            kept.extend(sup.client(Kind::Network, 0, 1).ok());
        }
        if now >= count_at {
            count_at += ms(COUNT_EVERY_S);
            count(sup);
        }
        if !warned && now + ms(WARNING_S) >= stop_at {
            warned = true;
            next = *turn.next().unwrap_or(&STOPPED[0]);
            granite::info!("Soak: stopping {} in {} s", next.program(), ms(WARNING_S) / 1000);
        }
        if now >= stop_at {
            stop_at = next_stop(stop_at * asked.faster) / asked.faster;
            warned = false;
            match stop(sup, next) {
                Ok(took) => {
                    granite::info!("Soak: {} was started again after {took} ms", next.program())
                }
                // The run is judged by its log, where an error is looked for; the rest of the
                // system may still be fine, so the run goes on.
                Err(e) => granite::error!("Soak: {e}"),
            }
        }
        time::sleep_ms(500);
    }
}

/// When the next service is stopped after `after`, both in milliseconds since the start (at the
/// usual speed).
fn next_stop(after: u64) -> u64 {
    let day = after / (DAY_S * 1000);
    let into = after % (DAY_S * 1000);
    let next = (into + STOP_EVERY_S * 1000).max(STOPS_FROM_S * 1000);
    if next < STOPS_UNTIL_S * 1000 {
        day * DAY_S * 1000 + next
    } else {
        ((day + 1) * DAY_S + STOPS_FROM_S) * 1000
    }
}

/// Stops `kind` as a crash would and waits for it to be running again. Returns how long that
/// took, in milliseconds.
fn stop(sup: &Supervisor, kind: Kind) -> Result<u64, String> {
    let generation = sup.generation(kind);
    let started = time::now();
    sup.crash(kind)?;
    sup.wait_started(kind, generation, BACK_WITHIN_S)?;
    Ok(time::now().saturating_sub(started) / 1_000_000)
}

/// Writes what the kernel can't count. A service that doesn't answer is a warning: it may be
/// starting again just now.
fn count(sup: &Supervisor) {
    match sockets(sup) {
        Ok((grants, open)) => granite::info!("Soak: network grants {grants}, sockets {open}"),
        Err(e) => granite::warn!("Soak: can't count the sockets: {e}"),
    }
    match volumes(sup) {
        Ok(list) => {
            for (id, used, size) in list {
                granite::info!("Soak: volume \"{id}\" used {used} of {size}");
            }
        }
        Err(e) => granite::warn!("Soak: can't ask about the volumes: {e}"),
    }
}

/// The network service's grants, and the sockets open under them.
fn sockets(sup: &Supervisor) -> Result<(u32, u32), String> {
    let mut c = control::Client::new(sup.client(Kind::Network, NETWORK_CONTROL, 10)?);
    c.set_timeout_ms(10_000);
    let counts = c.counts().map_err(|e| format!("{e}"))?;
    Ok((counts.grants, counts.sockets))
}

/// Each served volume: which it is, and its used and whole size in bytes.
///
/// A volume is told by its identity, which stays the same when the storage service starts again
/// and numbers the volumes afresh. (Not by its name, which a person chose, and this is logged.)
fn volumes(sup: &Supervisor) -> Result<Vec<(String, u64, u64)>, String> {
    let mut admin = storage::Client::new(sup.client(Kind::Storage, STORAGE_ADMIN, 10)?);
    admin.set_timeout_ms(30_000);
    let list = admin.list().map_err(|e| format!("{e}"))?;
    let mut out = Vec::new();
    for v in list.iter().filter(|v| v.state == VolumeState::Ready) {
        let root = admin.open(v.id).map_err(|e| format!("volume {}: {e}", v.id))?;
        let mut root = file::Client::new(granite::endpoint::Endpoint(root));
        root.set_timeout_ms(30_000);
        let space = root.space().map_err(|e| format!("volume {}: {e}", v.id))?;
        let id = if v.identity.is_empty() { format!("{}", v.id) } else { v.identity.clone() };
        out.push((id, space.total.saturating_sub(space.free), space.total));
    }
    Ok(out)
}
