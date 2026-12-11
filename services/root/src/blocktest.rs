// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Connecting to the device manager, and the block device test (docs/design/0011-drivers.md): the
//! root program asks the device manager for the disks, finds the test disk the build attaches
//! (`xtask` writes it, with the pattern in [`pattern`]), and reads, writes and re-reads it.

use crate::supervisor::{Kind, Supervisor};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use granite::Handle;
use granite::endpoint::Endpoint;
use granite::interface::CallError;
use granite::notification::Notification;
use granite::process::Process;
use granite::sys::rights;
use granite::time;
use pbr_interfaces::pbr_block::{self as block, BlockError};
use pbr_interfaces::pbr_devices::{self as devices, DeviceClass, DeviceState};
use pbr_interfaces::pbr_devices_debug as devices_debug;

const SECTOR: usize = 512;
/// The size of the test disk, in sectors.
const TEST_SECTORS: u64 = 2048;
/// How long the disks' drivers may take to start, once the device manager is answering.
const DRIVERS_MS: u64 = 30_000;

/// What byte `i` of sector `s` of the test disk is. (`xtask` writes the same.)
pub fn pattern(s: u64, i: usize) -> u8 {
    (s.wrapping_mul(31) as u8).wrapping_add((i as u8).wrapping_mul(7)).wrapping_add(3)
}

fn sectors(first: u64, count: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(count as usize * SECTOR);
    for s in first..first + u64::from(count) {
        v.extend((0..SECTOR).map(|i| pattern(s, i)));
    }
    v
}

/// The device manager, and a way to talk to it.
pub struct Devmgr {
    pub process: Process,
    pub client: devices::Client,
    /// `pbr.devices.debug`, served in self-test runs.
    pub debug: devices_debug::Client,
    /// Signalled (bit 0) whenever the device list changes: a device added or gone, or a driver
    /// starting, restarting or running again. Tests wait on it instead of asking again and
    /// again ([`changed`](Devmgr::changed)).
    changes: Notification,
}

/// The badge of the capability the list is watched through. The device manager keeps one watch
/// per badge, so this one is the self-test's own and never replaces another test's watch (the
/// USB test watches through `client`). It is far above any device number.
const WATCH_BADGE: u64 = 1 << 48;

impl Devmgr {
    /// Waits until the device list changes, or `deadline` passes (on the kernel's clock). A
    /// change since the last wait returns at once, so none is missed between asking and
    /// waiting.
    pub fn changed(&self, deadline: u64) {
        let _ = self.changes.wait(deadline);
    }
}

/// The device manager the supervisor is running, with clients for it. (After the device manager
/// is restarted, these fail, and a new `Devmgr` is made.)
pub fn connect(sup: &Supervisor) -> Result<Devmgr, String> {
    let process = sup.process(Kind::Devmgr).ok_or("the device manager isn't running")?;
    let client = devices::Client::new(sup.client(Kind::Devmgr, 0, 30)?);
    let debug = devices_debug::Client::new(sup.client(Kind::Devmgr, 0, 30)?);
    let watcher = devices::Client::new(sup.client(Kind::Devmgr, WATCH_BADGE, 30)?);
    let changes = Notification::create().map_err(|e| format!("making a notification: {e}"))?;
    let copy =
        changes.0.duplicate(rights::SIGNAL | rights::TRANSFER).map_err(|e| format!("{e}"))?;
    watcher.watch(Notification(copy), 1).map_err(|e| format!("watching the devices: {e}"))?;
    Ok(Devmgr { process, client, debug, changes })
}

fn call<T>(what: &str, r: Result<T, CallError<BlockError>>) -> Result<T, String> {
    r.map_err(|e| format!("{what}: {e}"))
}

fn refused<T>(
    what: &str,
    r: Result<T, CallError<BlockError>>,
    want: BlockError,
) -> Result<(), String> {
    match r {
        Err(CallError::Service(e)) if e == want => Ok(()),
        Err(e) => Err(format!("{what}: expected {want:?}, got {e}")),
        Ok(_) => Err(format!("{what}: expected {want:?}, but it worked")),
    }
}

/// Waits for the test disk to be served, and opens it.
///
/// Two waits, each with its own limit. The first `list` doesn't return until the device manager
/// has finished starting (it serves nobody before that), which under emulation takes about as
/// long as the 30 seconds this function used to allow for everything: a Stress boot on
/// 12 November 2026 failed here with every driver about to report in. So the time allowed for
/// the drivers to start is counted from the device manager's first answer, not from before it.
pub(crate) fn find_disk(d: &Devmgr) -> Result<(u32, block::Client), String> {
    let asked = time::now();
    let mut end = None;
    loop {
        let list = d.client.list_all().map_err(|e| format!("listing devices: {e}"))?;
        let answered = time::now();
        // `get_or_insert` keeps the deadline made after the first answer.
        let end = *end.get_or_insert(answered.saturating_add(DRIVERS_MS * 1_000_000));
        let mut waiting = false;
        for dev in list.iter().filter(|x| x.kind == DeviceClass::Block) {
            match dev.state {
                DeviceState::Running => {}
                DeviceState::Starting | DeviceState::Restarting => {
                    waiting = true;
                    continue;
                }
                _ => continue,
            }
            let h: Handle = match d.client.open(dev.id) {
                Ok(h) => h,
                Err(CallError::Service(devices::DevicesError::NotReady)) => {
                    waiting = true;
                    continue;
                }
                Err(e) => return Err(format!("opening {}: {e}", dev.name)),
            };
            let c = block::Client::new(Endpoint(h));
            let info = call("info", c.info())?;
            if info.sector_count == TEST_SECTORS {
                return Ok((dev.id, c));
            }
        }
        if !waiting {
            return Err(format!(
                "the test disk isn't among the {} devices, and no disk is still starting",
                list.len()
            ));
        }
        if time::now() > end {
            return Err(format!(
                "the test disk wasn't found among {} devices: some disks were still starting \
                 {} ms after this test first asked",
                list.len(),
                (time::now() - asked) / 1_000_000
            ));
        }
        time::sleep_ms(50);
    }
}

/// The block device test. Returns a short summary.
pub fn run(d: &Devmgr) -> Result<String, String> {
    let (_, mut c) = find_disk(d)?;
    c.set_timeout_ms(60_000);
    let info = call("info", c.info())?;
    if info.sector_size != SECTOR as u32 || info.read_only {
        return Err(format!(
            "odd disk: {} byte sectors, read only {}",
            info.sector_size, info.read_only
        ));
    }

    for (first, count) in [(0u64, 1u32), (0, 8), (100, 128), (TEST_SECTORS - 1, 1), (777, 3)] {
        let got = call("read", c.read(first, count))?;
        if got != sectors(first, count) {
            return Err(format!("reading {count} sectors at {first} gave the wrong data"));
        }
    }

    refused("reading past the end", c.read(TEST_SECTORS - 1, 2), BlockError::OutOfRange)?;
    refused("reading far past the end", c.read(u64::MAX - 1, 1), BlockError::OutOfRange)?;
    refused("reading nothing", c.read(0, 0), BlockError::BadArgument)?;
    refused("reading too much", c.read(0, 129), BlockError::BadArgument)?;

    // Write three sectors, read them back and check their neighbours didn't change.
    let new: Vec<u8> =
        (0..3 * SECTOR).map(|i| !pattern(10 + (i / SECTOR) as u64, i % SECTOR)).collect();
    call("write", c.write(10, &new))?;
    call("flush", c.flush())?;
    if call("read back", c.read(10, 3))? != new {
        return Err("the sectors written read back differently".into());
    }
    if call("read before", c.read(9, 1))? != sectors(9, 1)
        || call("read after", c.read(13, 1))? != sectors(13, 1)
    {
        return Err("a write changed the sectors next to it".into());
    }
    // The largest request, and the last sector.
    let big: Vec<u8> = (0..128 * SECTOR).map(|i| (i % 251) as u8).collect();
    call("big write", c.write(200, &big))?;
    if call("big read", c.read(200, 128))? != big {
        return Err("the biggest write read back differently".into());
    }
    let last = vec![0xA5u8; SECTOR];
    call("last write", c.write(TEST_SECTORS - 1, &last))?;
    if call("last read", c.read(TEST_SECTORS - 1, 1))? != last {
        return Err("the last sector read back differently".into());
    }

    refused(
        "writing past the end",
        c.write(TEST_SECTORS - 1, &vec![0; 2 * SECTOR]),
        BlockError::OutOfRange,
    )?;
    refused("writing part of a sector", c.write(0, &[0; 100]), BlockError::BadArgument)?;
    refused("writing nothing", c.write(0, &[]), BlockError::BadArgument)?;
    // A failed request left the disk as it was.
    if call("read after refusals", c.read(0, 1))? != sectors(0, 1) {
        return Err("a refused write changed the disk".into());
    }
    Ok(format!("{} sectors", info.sector_count))
}
