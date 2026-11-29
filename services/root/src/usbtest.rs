// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The USB self-test (docs/design/0029-usb.md, section 10), on the configurations with a USB
//! controller: devices coming and going, a class driver's `pbr.usb` calls, and the host driver
//! crashing under a class driver that is using its device.
//!
//! The test runner plugs QEMU's `usb-mouse` in and pulls it out (`device_add` and
//! `device_del`) when this test asks on the serial log. The test class driver (`usbtest`,
//! started only in self-test runs) claims it, and does the `pbr.usb` checks when asked.

use crate::blocktest::Devmgr;
use alloc::format;
use alloc::string::String;
use granite::endpoint::Endpoint;
use granite::notification::Notification;
use granite::sys::rights;
use granite::time;
use pbr_interfaces::pbr_devices::{DeviceClass, DeviceInfo, DeviceState};
use pbr_interfaces::pbr_test_usb as test_usb;

/// How long a plugged-in device may take to get its class driver.
const PLUG_MS: u64 = 20_000;
/// How long an unplugged device may take to go. Pulled out while its host driver restarts, it
/// is gone once the restarted driver hasn't found it for 10 seconds (note 0029, section 6).
const UNPLUG_MS: u64 = 25_000;

fn list(d: &Devmgr) -> Result<alloc::vec::Vec<DeviceInfo>, String> {
    d.client.list_all().map_err(|e| format!("listing devices: {e}"))
}

/// Waits until `want` holds of the list, for at most `limit_ms`.
fn wait_for(
    d: &Devmgr,
    limit_ms: u64,
    what: &str,
    want: impl Fn(&[DeviceInfo]) -> bool,
) -> Result<(), String> {
    let end = time::after_ms(limit_ms);
    loop {
        let l = list(d)?;
        if want(&l) {
            return Ok(());
        }
        if time::now() > end {
            return Err(format!("{what} after {limit_ms} ms; the list is {l:?}"));
        }
        time::sleep_ms(50);
    }
}

fn the_mouse(l: &[DeviceInfo]) -> Option<&DeviceInfo> {
    l.iter().find(|x| x.name == "usbtest")
}

/// True if the watch was signalled since the last look.
fn signalled(n: &Notification) -> bool {
    n.wait(time::after_ms(0)).is_ok_and(|bits| bits != 0)
}

/// Plugs the mouse in (the runner does) and waits for its class driver to be running.
fn plug(d: &Devmgr, n: &Notification, round: u32) -> Result<DeviceInfo, String> {
    let _ = signalled(n);
    granite::println!("USB self-test: plug mouse {round}");
    wait_for(d, PLUG_MS, "the mouse has no running class driver", |l| {
        the_mouse(l).is_some_and(|m| m.state == DeviceState::Running)
    })?;
    if !signalled(n) {
        return Err(String::from("the device manager's watch wasn't signalled for the mouse"));
    }
    let l = list(d)?;
    let m = the_mouse(&l).ok_or("the mouse went")?.clone();
    if m.kind != DeviceClass::Test || !m.path.starts_with("usb ") || !m.path.ends_with("-3:0") {
        return Err(format!("the mouse is listed as {m:?}"));
    }
    Ok(m)
}

/// Asks the class driver for its checks.
fn check(d: &Devmgr, m: &DeviceInfo) -> Result<(String, bool), String> {
    // Retried while the device manager says "not ready", as the crash test does.
    let ep = crate::crashtest::reconnect(d, m.id, 5000)
        .map_err(|e| format!("opening the test class driver: {e}"))?;
    let mut c = test_usb::Client::new(Endpoint(ep));
    c.set_timeout_ms(40_000);
    let r = c.check().map_err(|e| format!("the class driver's checks: {e}"))?;
    Ok((r.report, r.reconnected))
}

/// Crashes the host driver the mouse is on.
fn crash_host(d: &Devmgr, m: &DeviceInfo) -> Result<(), String> {
    d.debug.forgive(m.parent).map_err(|e| format!("forgiving the host driver: {e}"))?;
    d.debug.stop(m.parent).map_err(|e| format!("stopping the host driver: {e}"))
}

pub fn run(d: &Devmgr) -> Result<String, String> {
    let hosts = list(d)?.iter().filter(|x| x.kind == DeviceClass::UsbHost).count();
    if hosts == 0 {
        return Ok(String::from("no USB controller here"));
    }
    let n = Notification::create().map_err(|e| format!("making a notification: {e}"))?;
    let copy = n.0.duplicate(rights::SIGNAL | rights::TRANSFER).map_err(|e| format!("{e}"))?;
    d.client.watch(Notification(copy), 1).map_err(|e| format!("watching the list: {e}"))?;

    // Plugged in: a class driver, its checks, the host driver crashed under it.
    let m = plug(d, &n, 1)?;
    let (report, reconnected) = check(d, &m)?;
    if reconnected {
        return Err(String::from("the class driver reconnected before anything crashed"));
    }
    let t0 = time::now();
    crash_host(d, &m)?;
    let (_, reconnected) = check(d, &m)?;
    if !reconnected {
        return Err(String::from("the class driver's checks passed without reconnecting"));
    }
    let back_ms = (time::now() - t0) / 1_000_000;
    let l = list(d)?;
    let after = the_mouse(&l).ok_or("the mouse's class driver went with its host driver")?;
    if after.id != m.id || after.restarts != m.restarts {
        return Err(format!("the mouse was {m:?} and is now {after:?}"));
    }

    // Pulled out: gone, and the watch told.
    let _ = signalled(&n);
    granite::println!("USB self-test: unplug mouse 1");
    wait_for(d, UNPLUG_MS, "the mouse is still listed", |l| the_mouse(l).is_none())?;
    if !signalled(&n) {
        return Err(String::from("the device manager's watch wasn't signalled for the unplugging"));
    }

    // Plugged in again, and pulled out while its host driver restarts.
    let m = plug(d, &n, 2)?;
    crash_host(d, &m)?;
    granite::println!("USB self-test: unplug mouse 2");
    let t1 = time::now();
    wait_for(d, UNPLUG_MS, "the mouse pulled out during a restart is still listed", |l| {
        the_mouse(l).is_none()
    })?;
    let gone_ms = (time::now() - t1) / 1_000_000;
    // Its host drivers are running again, with what they had.
    wait_for(d, PLUG_MS, "the USB host drivers aren't all running again", |l| {
        l.iter()
            .filter(|x| x.kind == DeviceClass::UsbHost && x.state == DeviceState::Running)
            .count()
            == hosts
    })?;
    Ok(format!(
        "{hosts} controllers; {report}; the host driver crashed and the class driver reconnected \
         ({back_ms} ms); unplugged; unplugged during a restart and gone in {gone_ms} ms"
    ))
}
