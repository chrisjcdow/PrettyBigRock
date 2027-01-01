// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The root program (docs/design/0009-programs-and-granite.md, sections 3 and 4): the first
//! program, which the kernel starts with every capability there is. It starts the system
//! services and supervises them (`supervisor`, note 0018). With `selftest` on the kernel's
//! command line it runs the program self-test and exits; with `desktoptest` it starts the
//! system as for a person and runs the desktop boot's test beside it (`desktoptest`, note
//! 0026, section 6).
//!
//! The desktop is the default: the display server is started, unless `text` is on the command
//! line, which starts the console instead (docs/design/0024-the-session-desktop.md, section 1:
//! for recovery, or a machine whose screen the display server can't use yet).
//!
//! `logscreen` leaves the screen to the kernel's log: no display server, console, framebuffer
//! driver or users service is started, so every program's log stays in sight. It is for a real
//! machine with no serial port to read the log from (Roxy before its COM2 cable, note 0031).

#![no_std]
#![no_main]

extern crate alloc;

mod acpicaps;
mod acpitest;
mod blocktest;
mod classictest;
mod crashtest;
mod desktopparts;
mod desktoptest;
mod devtest;
mod displaytest;
mod drivertest;
mod fattest;
mod filestest;
mod kernel12;
mod kernel13;
mod kernel16;
mod kernel17;
mod kernel18;
mod netservicetest;
mod nettest;
#[cfg(target_arch = "x86_64")]
mod phys;
mod pickerparts;
mod power;
mod sandboxtest;
mod seattest;
mod selftest;
mod shelltest;
mod soak;
mod storagetest;
mod supervisetest;
mod supervisor;
mod threadtest;
mod usbtest;

use granite::memory::Memory;
use granite::notification::Notification;
use granite::process::role;
use granite::sys::perm;
use granite::time;
use pbr_archive::Archive;

granite::main!(main);

fn main(mut start: granite::Start) -> i32 {
    let Some(h) = start.take(role::ARCHIVE) else {
        granite::error!("The root program was started without the start-up archive.");
        return 1;
    };
    let archive_mem = Memory(h);
    let mapping = match archive_mem.map(perm::READ) {
        Ok(m) => m,
        Err(e) => {
            granite::error!("The root program can't map the start-up archive: {e}");
            return 1;
        }
    };
    let len = mapping.len() as usize;
    let at = mapping.leak();
    // SAFETY: the mapping is readable for `len` bytes, nothing writes to it, and `leak` keeps
    // it mapped for the rest of the root program's life (which is the system's), so a
    // `'static` slice of it stays valid. The supervisor's thread needs it for as long.
    let bytes: &'static [u8] = unsafe { core::slice::from_raw_parts(at as *const u8, len) };
    let archive = match Archive::parse(bytes) {
        Ok(a) => a,
        Err(e) => {
            granite::error!("The start-up archive is damaged: {e}");
            return 1;
        }
    };
    if start.args().split_whitespace().any(|w| w == "selftest") {
        return selftest::run(&archive, archive_mem.0.raw(), &mut start);
    }
    let text = start.args().split_whitespace().any(|w| w == "text");
    let log_screen = start.args().split_whitespace().any(|w| w == "logscreen");
    granite::info!(
        "The root program is running, with {} files in the start-up archive{}.",
        archive.count(),
        if log_screen {
            ", leaving the screen to the log"
        } else if text {
            ", in text mode"
        } else {
            ""
        }
    );
    let test = start.args().split_whitespace().any(|w| w == "desktoptest");
    let screen = if log_screen {
        Screen::Log
    } else if text {
        Screen::Text
    } else {
        Screen::Desktop
    };
    let sup = match start_system(&archive, archive_mem.0.raw(), &start, screen, test) {
        Ok(s) => s,
        Err(e) => {
            granite::error!("The root program can't supervise: {e}");
            return 1;
        }
    };
    if let Some(asked) = soak::Asked::read(start.args()) {
        // (With `desktoptest` too, the desktop describes itself for the runner outside, and the
        // soak test takes the place of that test's own steps.)
        soak::run(&sup, asked);
    }
    if test {
        return desktoptest::run(&sup, screen == Screen::Text);
    }
    drop(sup);
    // Wait for ever.
    if let Ok(n) = Notification::create() {
        loop {
            let _ = n.wait(time::FOREVER);
        }
    }
    0
}

/// What the screen shows: the desktop (the display server), the console (`text`), or the
/// kernel's log alone (`logscreen`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// The display server and the desktop (the default).
    Desktop,
    /// The text console (`text`).
    Text,
    /// Nothing but the kernel's log (`logscreen`).
    Log,
}

/// Starts the system services, in the order they need each other (note 0018, section 1; note
/// 0024, section 1): the display server, or the console in text mode. Each finds the ones it
/// uses through the supervisor, which starts them again if they end. In the desktop boot
/// (`test`), the display server describes its screens to the serial port and the users service
/// serves `pbr.users.debug` to the root program (note 0026, section 6).
pub fn start_system(
    archive: &Archive<'static>,
    archive_mem: u32,
    start: &granite::Start,
    screen: Screen,
    test: bool,
) -> Result<supervisor::Supervisor, alloc::string::String> {
    use supervisor::Kind;
    let sup = supervisor::Supervisor::new(*archive, archive_mem, start, false)?;
    let (caps, args) = power::caps(start);
    sup.set_power(caps, args);
    let (caps, args) = acpicaps::caps(start);
    sup.set_acpi(caps, args);
    if test {
        sup.set_fallback_args("selftest");
    }
    let text = screen == Screen::Text;
    let log = screen == Screen::Log;
    let screen = if text { Kind::Console } else { Kind::Display };
    let (describe, users) = if test { ("describe", "desktoptest") } else { ("", "") };
    for (kind, args) in [
        // The ACPI service first: the device manager asks it which legacy devices there are
        // and how PCI interrupt pins are wired (note 0028, section 7).
        (Kind::Acpi, ""),
        // (`logscreen` keeps the framebuffer driver from taking the screen from the log.)
        (Kind::Devmgr, if log { "logscreen" } else { "" }),
        (Kind::Storage, ""),
        // The network service finds its cards through the device manager (note 0038).
        (Kind::Network, ""),
        (Kind::Input, ""),
        // (The console mirrors the screen to the serial port in the test, for the runner.)
        (
            screen,
            if !test {
                ""
            } else if text {
                "selftest"
            } else {
                describe
            },
        ),
        (Kind::Power, ""),
        (Kind::Update, ""),
        (Kind::Users, users),
    ] {
        if log && matches!(kind, Kind::Display | Kind::Console | Kind::Users) {
            continue;
        }
        if let Err(e) = sup.start(kind, args) {
            granite::error!("The root program can't start {}: {e}", kind.program());
        }
    }
    Ok(sup)
}
