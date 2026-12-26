// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The update service (docs/design/0042-releases-people-can-trust.md, section 6): it replaces the
//! system, safely.
//!
//! The boot partition has two places for a system, A and B. An update is written to the one not in
//! use and tried **once** at the next start. If it comes to a good start it becomes the one in
//! use, and if it doesn't the machine goes back to the one before by itself.
//!
//! - `lib/update` decides what is done and in what order, so that a power cut at any moment
//!   leaves a machine that starts. It is tested on the host.
//! - `disk.rs` gives it the real update file and the real disk.
//! - This file answers `pbr.update`, and knows who may ask what: each capability carries a
//!   **badge**, a number stamped on it by the root program, which hands them out (note 0006).
//!
//! It is the only program that may write to the disk the machine starts from: only it may look up
//! `pbr.storage.boot` (the root program's table). It keeps nothing between calls, and finds the
//! disk afresh for each, so nothing goes stale when the storage service restarts.
//!
//! It is started with which system runs, as the loader told the kernel: `system=N`, where N is the
//! boot information's `system` word (`pbr_bootinfo::SYSTEM_SLOT_A` and the rest).

#![no_std]
#![no_main]

extern crate alloc;

mod disk;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use disk::{BootDisk, CALL_MS, File};
use granite::endpoint::{Endpoint, Event};
use granite::interface::CallError;
use granite::process::role;
use granite::time;
use pbr_bootinfo::{SYSTEM_SLOT_A, SYSTEM_SLOT_B, SYSTEM_UPDATE_FAILED};
use pbr_interfaces::pbr_block as block;
use pbr_interfaces::pbr_file as file;
use pbr_interfaces::pbr_storage_boot::{self as boot, BootError};
use pbr_interfaces::pbr_supervisor::{self as supervisor, SupervisorError};
use pbr_interfaces::pbr_update::{self as update_if, Status, UpdateError};
use pbr_release::KeyList;
use pbr_slots::Slot;
use pbr_update::{Problem, Update};

granite::main!(main);
// Checking an SLH-DSA signature takes a deep stack, most of all in a debug build.
granite::stack_size!(1 << 20);

/// The badge of the users service's capability (the root program's `UPDATE_USERS`).
const USERS: u64 = 1;
/// The badge of the root program's own (its `UPDATE_ROOT`).
const ROOT: u64 = 2;

/// This processor's folder in a slot.
const ARCH: &str = if cfg!(target_arch = "x86_64") { "x86_64" } else { "aarch64" };

/// How long to wait for the disk to be found and its filesystem to be ready.
const READY_MS: u64 = 30_000;

struct Service {
    parent: supervisor::Client,
    /// The system running, if the loader said which.
    running: Option<Slot>,
    /// Whether the loader came back to it from an update that failed.
    update_failed: bool,
    keys: KeyList,
}

fn main(mut start: granite::Start) -> i32 {
    match run(&mut start) {
        Ok(()) => 0,
        Err(e) => {
            granite::error!("update: {e}");
            1
        }
    }
}

fn run(start: &mut granite::Start) -> Result<(), String> {
    let system = start
        .args()
        .split_whitespace()
        .find_map(|w| w.strip_prefix("system="))
        .and_then(|n| n.parse::<u32>().ok())
        .unwrap_or(0);
    let endpoint = Endpoint(start.take(role::OWN).ok_or("started without an endpoint to serve")?);
    let mut parent = supervisor::Client::new(Endpoint(
        start.take(role::PARENT).ok_or("started without a supervisor")?,
    ));
    parent.set_timeout_ms(10_000);
    let mut s = Service {
        parent,
        running: match system & 0xFF {
            SYSTEM_SLOT_A => Some(Slot::A),
            SYSTEM_SLOT_B => Some(Slot::B),
            _ => None,
        },
        update_failed: system & SYSTEM_UPDATE_FAILED != 0,
        keys: KeyList::parse(pbr_release::TRUSTED).map_err(|e| format!("its own keys: {e}"))?,
    };
    let mut buffer = vec![0u8; 256];
    loop {
        match endpoint.receive(&mut buffer, time::FOREVER) {
            Ok(Event::Call(msg, reply)) => {
                if let Some((_, reply)) = update_if::dispatch(&mut s, msg, &buffer, reply) {
                    granite::interface::unknown(reply);
                }
            }
            Ok(_) => {}
            Err(e) => {
                granite::warn!("update: receive failed: {e}");
                time::sleep_ms(10);
            }
        }
    }
}

/// What to answer for `p`. The log has the details.
fn answer(p: Problem) -> UpdateError {
    if let Problem::NotTrusted(e) = p {
        granite::warn!("update: refused: {e}");
    }
    match p {
        Problem::NotAnUpdate => UpdateError::NotAnUpdate,
        Problem::NotTrusted(_) => UpdateError::NotTrusted,
        Problem::TooOld => UpdateError::TooOld,
        Problem::WrongComputer => UpdateError::WrongComputer,
        Problem::NotYet => UpdateError::NotYet,
        Problem::NoRoom => UpdateError::NoRoom,
        Problem::File => UpdateError::CantRead,
        Problem::Disk => UpdateError::DiskFailed,
        Problem::Damaged => UpdateError::Damaged,
    }
}

impl Service {
    /// The slot running, and the disk it was started from, found afresh. Waits a while for a disk or
    /// a filesystem server that is starting.
    fn disk(&self) -> Result<(Slot, BootDisk), UpdateError> {
        let running = self.running.ok_or(UpdateError::NotUpdatable)?;
        let end = time::after_ms(READY_MS);
        loop {
            let e = match self.parent.lookup("storage.boot") {
                Ok(h) => {
                    let mut c = boot::Client::new(Endpoint(h));
                    c.set_timeout_ms(CALL_MS);
                    match c.open() {
                        Ok(o) => {
                            return Ok((
                                running,
                                BootDisk::new(
                                    c,
                                    file::Client::new(o.system),
                                    block::Client::new(o.state),
                                ),
                            ));
                        }
                        Err(CallError::Service(BootError::NoPartitions)) => {
                            return Err(UpdateError::NotUpdatable);
                        }
                        Err(CallError::Service(BootError::Damaged)) => {
                            return Err(UpdateError::DiskFailed);
                        }
                        // (`NoBootDisk` too: it may not have been found yet.)
                        Err(e) => format!("{e:?}"),
                    }
                }
                Err(CallError::Service(SupervisorError::NotAllowed | SupervisorError::Stopped)) => {
                    return Err(UpdateError::DiskFailed);
                }
                Err(e) => format!("{e:?}"),
            };
            if time::now() > end {
                granite::warn!("update: the disk isn't ready: {e}");
                return Err(UpdateError::NotReady);
            }
            time::sleep_ms(100);
        }
    }

    fn install(&self, file: file::Client) -> Result<String, UpdateError> {
        let mut source = File::new(file).ok_or(UpdateError::CantRead)?;
        let update = Update::open(&mut source, &self.keys).map_err(answer)?;
        let (running, mut disk) = self.disk()?;
        // The security number of the system running, from its own manifest. The loader checked it
        // when it started this system, so if it isn't right now the disk is failing.
        let own =
            pbr_update::installed(&mut disk, running, &self.keys).ok_or(UpdateError::DiskFailed)?;
        let version = update.manifest.version.clone();
        granite::info!("update: installing {version} ({} running).", own.version);
        pbr_update::install(&update, &mut source, &mut disk, running, own.security, ARCH)
            .map_err(answer)?;
        granite::info!("update: {version} is installed, to be tried at the next start.");
        Ok(version)
    }

    fn status(&self) -> Result<Status, UpdateError> {
        let (running, mut disk) = self.disk()?;
        let s = pbr_update::status(&mut disk, running, &self.keys).map_err(answer)?;
        Ok(Status {
            version: s.running.map(|m| m.version).unwrap_or_default(),
            slot: running.name().into(),
            good: s.good,
            update_failed: self.update_failed,
            waiting: s.waiting.map(|m| m.version).unwrap_or_default(),
        })
    }

    fn good(&self) -> Result<bool, UpdateError> {
        let (running, mut disk) = self.disk()?;
        let news = pbr_update::good(&mut disk, running).map_err(answer)?;
        if news {
            granite::info!(
                "update: a good start: the system in slot {} is now the one in use.",
                running.name()
            );
        }
        // Its loaders, now that it is known to work. The start is good whatever comes of this: a
        // loader that couldn't be replaced is the old one, and is tried again at the next.
        match pbr_update::replace_loaders(&mut disk, running, &self.keys) {
            Ok(done) => {
                for name in done {
                    granite::info!("update: {name} has been replaced.");
                }
            }
            Err(p) => granite::error!("update: the loaders couldn't be replaced: {p:?}"),
        }
        Ok(news)
    }
}

fn answered(r: granite::Result<()>) {
    if let Err(e) = r
        && e != granite::Error::PeerGone
    {
        granite::warn!("update: answer failed: {e}");
    }
}

/// `Ok` if a call with `badge` may ask what only `who` may.
fn only(who: u64, badge: u64) -> Result<(), UpdateError> {
    if badge == who { Ok(()) } else { Err(UpdateError::NotAllowed) }
}

impl update_if::Server for Service {
    fn install(&mut self, file: Endpoint, reply: update_if::install::Reply) {
        let r = only(USERS, reply.badge())
            .and_then(|()| Service::install(self, file::Client::new(file)));
        answered(match r {
            Ok(version) => reply.ok(&version),
            Err(e) => {
                granite::warn!("update: not installed: {e:?}");
                reply.err(e)
            }
        });
    }

    fn status(&mut self, reply: update_if::status::Reply) {
        let known = matches!(reply.badge(), USERS | ROOT);
        let r = if known { Service::status(self) } else { Err(UpdateError::NotAllowed) };
        answered(match r {
            Ok(s) => reply.ok(&s),
            Err(e) => reply.err(e),
        });
    }

    fn good(&mut self, reply: update_if::good::Reply) {
        let r = only(ROOT, reply.badge()).and_then(|()| Service::good(self));
        answered(match r {
            Ok(news) => reply.ok(news),
            Err(e) => reply.err(e),
        });
    }
}
