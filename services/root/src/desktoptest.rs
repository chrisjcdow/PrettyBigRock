// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The desktop boot (`desktoptest` on the kernel's command line;
//! docs/design/0026-apps-m6-tests-and-stages.md, section 6): the system started as it is for a
//! person, with the users service, the sandbox manager and the desktop app, while the test
//! runner outside the machine moves the pointer, clicks, types and takes screenshots, and reads
//! what the display server writes about its screens to the serial port (note 0022, section 13).
//!
//! This thread is the rest of the test, inside: through `pbr.users.debug` it gets the user's
//! session's `pbr.sandbox`, as a trusted app has it, and launches the test programs as apps
//! (`tests/programs/wintest` and the hostile `windowprobe`), as the shell's `run` would; and it
//! checks what the desktop holds. The root program and the runner keep in step through the
//! programs: the runner closes a window when it is done with it, the program ends, and this
//! thread starts the next step. Each step it starts is announced with a `Desktop test: ...`
//! line, which is what the runner waits for.
//!
//! The boot is run three times on the same disks (note 0024, section 11; note 0026, Changes).
//! The first time, the Welcome window opens and the runner answers it; after the windows, this
//! thread saves a note in an app's own folder, and the display server is crashed past its
//! restart policy so that the console takes its place and the shell appears (falling back); the
//! runner restarts the machine from the shell. The second time, the note is found, and the
//! runner makes the user `dana` through the Welcome window, which restarts the machine. The
//! third time `dana` is logged in, and the runner shuts the machine down from the start menu.
//! With `text` too, the console is started instead of the display server, and the runner turns
//! the machine off from the shell.

use crate::sandboxtest::DEBUG;
use crate::supervisor::{Kind, Supervisor};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use granite::endpoint::Endpoint;
use granite::interface::CallError;
use granite::notification::Notification;
use granite::process::{Process, State};
use granite::time;
use pbr_interfaces::pbr_sandbox::{self as sandbox, AppServices, FileRights, GrantReason};
use pbr_interfaces::pbr_users::{self as users};
use pbr_interfaces::pbr_users_debug::{self as users_debug, DebugError};
use pbr_supervise::GOOD_AFTER_MS;

/// How long a step driven by the runner may take: the runner types, clicks and takes
/// screenshots on an emulated machine that may be slow.
const STEP_SECS: u64 = 900;
/// The status `wintest load` ends with when it found what the first boot saved.
const FOUND: u64 = 10;

/// Runs the desktop test beside the system; returns only if it fails (the runner ends the boot
/// by restarting or turning off the machine).
pub fn run(sup: &Supervisor, text: bool) -> i32 {
    let result = if text { text_mode() } else { all(sup) };
    match result {
        Ok(summary) => {
            granite::println!("Desktop test passed: {summary}");
            // The system carries on as it would for a person, until the runner ends it.
            if let Ok(n) = Notification::create() {
                loop {
                    let _ = n.wait(time::FOREVER);
                }
            }
            1
        }
        Err(e) => {
            granite::println!("Desktop test FAILED: {e}");
            1
        }
    }
}

/// In text mode there is no display server: the session gets the console's terminal, and its
/// sandbox manager starts the shell, which the runner types into.
fn text_mode() -> Result<String, String> {
    granite::println!("Desktop test: text mode");
    Ok(String::from("text mode"))
}

/// The session as a trusted app sees it.
struct Session {
    debug: users_debug::Client,
    sandbox: sandbox::Client,
    /// The session's own `pbr.users`.
    users: users::Client,
    /// Whose it is: `chris`, or `dana` once the second boot has made her.
    name: &'static str,
}

impl Session {
    /// The test user's session's `pbr.sandbox`, waiting up to `secs` seconds for the session
    /// to be running with its desktop (after a restart, its sandbox manager is new).
    fn find(sup: &Supervisor, secs: u64) -> Result<Session, String> {
        let mut debug = users_debug::Client::new(sup.client(Kind::Users, DEBUG, 60)?);
        debug.set_timeout_ms(30_000);
        let end = time::after_ms(secs * 1000);
        loop {
            // `dana` exists only after the second boot made her, and is then the one logged
            // in. (Asking for chris's session then would start one: it is asked for only when
            // there is no dana.)
            let name = match debug.session("dana") {
                Err(CallError::Service(DebugError::NoSuchUser)) => "chris",
                _ => "dana",
            };
            if let Ok(caps) = debug.session(name) {
                let mut sandbox = sandbox::Client::new(Endpoint(caps.sandbox));
                sandbox.set_timeout_ms(30_000);
                let mut users = users::Client::new(Endpoint(caps.users));
                users.set_timeout_ms(30_000);
                let s = Session { debug, sandbox, users, name };
                if s.app("desktop").is_some() {
                    return Ok(s);
                }
                debug = s.debug;
            }
            if time::now() > end {
                return Err(format!("the desktop wasn't running after {secs} seconds"));
            }
            time::sleep_ms(200);
        }
    }

    /// The running app called `name`, if there is one: its number.
    fn app(&self, name: &str) -> Option<u32> {
        let list = self.sandbox.list().ok()?;
        list.iter().find(|a| a.app == name && a.running).map(|a| a.id)
    }

    /// Launches `app` with `args`.
    fn launch(&self, app: &str, args: &str) -> Result<(u32, Process), String> {
        let launch =
            self.sandbox.prepare(app, args).map_err(|e| format!("preparing {app}: {e}"))?;
        let started = self.sandbox.start(launch).map_err(|e| format!("starting {app}: {e}"))?;
        Ok((started.app, started.process))
    }
}

/// Whether the session's user has answered the Welcome window.
fn welcomed(s: &Session) -> Result<bool, String> {
    let list = s.users.settings().map_err(|e| format!("{}'s settings: {e}", s.name))?;
    Ok(list.iter().any(|x| x.key == "welcome" && x.value == "done"))
}

/// Waits for the desktop to open the Welcome window, then for it to end.
fn wait_for_welcome(s: &Session) -> Result<(), String> {
    let opened = time::after_ms(60_000);
    while s.app("welcome").is_none() {
        if time::now() > opened {
            return Err("the desktop didn't open the Welcome window".into());
        }
        time::sleep_ms(200);
    }
    let end = time::after_ms(STEP_SECS * 1000);
    while s.app("welcome").is_some() {
        if time::now() > end {
            return Err(format!("the Welcome window was still open after {STEP_SECS} seconds"));
        }
        time::sleep_ms(200);
    }
    Ok(())
}

/// Waits for `p` to end, by itself, with `status` (`None`: however it ends). Takes the
/// capability and lets it go: while anyone holds a process's capability, the process object
/// stays, and with it its whole budget, reserved in the session (note 0006, section 9). Held to
/// the end of the test, the gallery's and the test windows' budgets left too little of the
/// session's for the apps after them.
fn ended(p: Process, title: &str, status: Option<u64>, secs: u64) -> Result<State, String> {
    let n = Notification::create().map_err(|e| format!("{e}"))?;
    p.watch(&n, 1).map_err(|e| format!("watching {title}: {e}"))?;
    if matches!(p.info().map(|i| i.state), Ok(State::Running | State::Ending)) {
        n.wait(time::after_ms(secs * 1000))
            .map_err(|e| format!("{title} didn't end in {secs} seconds: {e}"))?;
    }
    let state = p.info().map(|i| i.state).map_err(|e| format!("{title}: {e}"))?;
    match (state, status) {
        (State::Exited(n), Some(s)) if n == s => Ok(state),
        (_, None) => Ok(state),
        (other, Some(s)) => Err(format!("{title} ended {other:?}, not with status {s}")),
    }
}

/// What the desktop holds is what note 0024, section 6 says: its windows, its own folder, a
/// `pbr.sandbox` and a `pbr.users`, and none of the user's files.
fn check_desktop(s: &Session) -> Result<(), String> {
    let id = s.app("desktop").ok_or("no desktop")?;
    let d = s.sandbox.details(id).map_err(|e| format!("the desktop's details: {e}"))?;
    let wanted = AppServices::WINDOWS.0
        | AppServices::DATA.0
        | AppServices::SANDBOX.0
        | AppServices::USERS.0;
    if d.services.0 != wanted || d.trusted || d.system || d.title != "Desktop" {
        return Err(format!("the desktop holds {d:?}"));
    }
    let grants = s.sandbox.grants(id, 0).map_err(|e| format!("the desktop's grants: {e}"))?;
    let rw = FileRights::READ.0 | FileRights::WRITE.0;
    match grants.grants.as_slice() {
        [g] if g.path == "/Home/Apps/desktop"
            && g.rights.0 == rw
            && g.reason == GrantReason::Manifest => {}
        other => return Err(format!("the desktop's files are {other:?}")),
    }
    Ok(())
}

/// While `app` runs, follows what the sandbox manager says it holds: each time that changes it
/// is written to the log (`Desktop test: app N grants: PATH rw Chosen; …`), for the runner to
/// compare with what the permissions viewer shows. Answers whether `path` was given to it, read
/// and write and chosen, and whether it was then taken back while the app still ran.
fn watch_grants(s: &Session, app: u32, p: &Process, path: &str) -> Result<(bool, bool), String> {
    let end = time::after_ms(STEP_SECS * 1000);
    let (mut given, mut taken) = (false, false);
    let mut last = String::new();
    while matches!(p.info().map(|i| i.state), Ok(State::Running)) {
        if time::now() > end {
            return Err(format!("app {app} was still running after {STEP_SECS} seconds"));
        }
        if let Ok(page) = s.sandbox.grants(app, 0) {
            let line: Vec<String> = page
                .grants
                .iter()
                .map(|g| {
                    let rw = if g.rights.0 & FileRights::WRITE.0 != 0 { "rw" } else { "r" };
                    format!("{} {rw} {:?}", g.path, g.reason)
                })
                .collect();
            let line = line.join("; ");
            if line != last {
                granite::println!("Desktop test: app {app} grants: {line}");
                last = line;
            }
            let has = page.grants.iter().any(|g| {
                g.path == path
                    && g.reason == GrantReason::Chosen
                    && g.rights.0 == FileRights::READ.0 | FileRights::WRITE.0
            });
            if has {
                given = true;
            } else if given {
                taken = true;
            }
        }
        time::sleep_ms(200);
    }
    Ok((given, taken))
}

/// Stage 9's apps in the order the runner launches them: their name, the services their
/// manifests ask for, and the folders they are given by it (their own, Paint's Pictures and
/// Notepad's Documents).
const APPS: &[(&str, u32, &[&str])] = &[
    ("calculator", AppServices::WINDOWS.0, &[]),
    ("snake", AppServices::WINDOWS.0 | AppServices::DATA.0, &["/Home/Apps/snake"]),
    (
        "paint",
        AppServices::WINDOWS.0 | AppServices::PICKER.0 | AppServices::DATA.0,
        &["/Home/Apps/paint", "/Home/Pictures"],
    ),
    ("about", AppServices::WINDOWS.0 | AppServices::SYSINFO.0, &[]),
    ("notepad", AppServices::WINDOWS.0 | AppServices::PICKER.0, &["/Home/Documents"]),
    ("files", AppServices::WINDOWS.0 | AppServices::SANDBOX.0 | AppServices::USERS.0, &[]),
    (
        "terminal",
        AppServices::WINDOWS.0
            | AppServices::SYSINFO.0
            | AppServices::NETWORK.0
            | AppServices::DATA.0
            | AppServices::SANDBOX.0
            | AppServices::USERS.0,
        &[],
    ),
];

/// The apps among [`APPS`] that are trusted (note 0026, section 8): they hold the session's
/// whole tree, each entry for the reason `Trusted`, with the rights the session has.
const TRUSTED: &[&str] = &["files", "terminal"];

/// Waits for the runner to launch `name`, checks that it holds what its manifest says (the
/// `services`, and the folders `own` read and write, given for the manifest), then logs what it
/// holds each time that changes (as [`watch_grants`] does) until it ends. Files the user chose
/// for it in the picker come and go; anything else it holds is an error.
fn follow_app(s: &Session, name: &str, services: u32, own: &[&str]) -> Result<(), String> {
    let end = time::after_ms(STEP_SECS * 1000);
    let id = loop {
        if let Some(id) = s.app(name) {
            break id;
        }
        if time::now() > end {
            return Err(format!("{name} wasn't launched from the start menu"));
        }
        time::sleep_ms(200);
    };
    let trusted = TRUSTED.contains(&name);
    let d = s.sandbox.details(id).map_err(|e| format!("{name}'s details: {e}"))?;
    if d.services.0 != services || d.trusted != trusted || d.system {
        return Err(format!("{name} holds {d:?}"));
    }
    let rw = FileRights::READ.0 | FileRights::WRITE.0;
    // `None` until the first line is written: an app holding nothing has an empty line, which
    // must be written too.
    let mut last: Option<String> = None;
    while s.sandbox.list().is_ok_and(|l| l.iter().any(|a| a.id == id && a.running)) {
        if time::now() > end {
            return Err(format!("{name} was still running after {STEP_SECS} seconds"));
        }
        if let Ok(page) = s.sandbox.grants(id, 0) {
            for g in &page.grants {
                let manifest = own.contains(&g.path.as_str())
                    && g.rights.0 == rw
                    && g.reason == GrantReason::Manifest;
                let whole_tree = trusted && g.reason == GrantReason::Trusted;
                if !manifest && !whole_tree && g.reason != GrantReason::Chosen {
                    return Err(format!("{name} holds {g:?}"));
                }
            }
            for path in own {
                if !page.grants.iter().any(|g| g.path == *path) {
                    return Err(format!("{name} wasn't given {path}"));
                }
            }
            let line: Vec<String> = page
                .grants
                .iter()
                .map(|g| {
                    let rw = if g.rights.0 & FileRights::WRITE.0 != 0 { "rw" } else { "r" };
                    format!("{} {rw} {:?}", g.path, g.reason)
                })
                .collect();
            let line = line.join("; ");
            if last.as_ref() != Some(&line) {
                granite::println!("Desktop test: app {id} ({name}) grants: {line}");
                last = Some(line);
            }
        }
        time::sleep_ms(200);
    }
    Ok(())
}

fn all(sup: &Supervisor) -> Result<String, String> {
    let mut done: Vec<&str> = Vec::new();
    let s = Session::find(sup, 300)?;
    check_desktop(&s)?;
    done.push("the desktop started by the sandbox manager, holding only what it should");

    // The third boot: dana, made through the Welcome window, is logged in.
    if s.name == "dana" {
        granite::println!("Desktop test: as dana");
        done.push("dana, made through the Welcome window, logged in at start");
        return Ok(done.join(", "));
    }

    // Until it is answered, the desktop opens the Welcome window at start (note 0024, section
    // 6a), and the runner answers it before anything else opens.
    if !welcomed(&s)? {
        wait_for_welcome(&s)?;
        if !welcomed(&s)? {
            return Err("the Welcome window ended without being answered".into());
        }
        granite::println!("Desktop test: Welcome answered");
        done.push("the Welcome window opened at start, and answered");
    }

    // Which boot this is: a note saved by the first is found by the second.
    let (_, p) = s.launch("wintest", "name=Saved load")?;
    if ended(p, "wintest load", None, 120)? == State::Exited(FOUND) {
        granite::println!("Desktop test: after restarting");
        done.push("what was saved before restarting is still there");
        return Ok(done.join(", "));
    }

    // Step 1: two windows, which the runner drives (note 0022, section 13).
    let (_, alpha) = s.launch("wintest", "name=Alpha colour=c04040 size=300x200")?;
    // Beta is launched a little later, so the two windows open in a known order.
    time::sleep_ms(500);
    let (_, beta) = s.launch("wintest", "name=Beta colour=4060c0 size=300x200 resizable")?;
    granite::println!("Desktop test: drive the windows");
    // The runner's last step closes Alpha with its close button.
    ended(alpha, "Alpha", Some(0), STEP_SECS)?;
    done.push("windows drawn where they open, focus, keys, the pointer, the clipboard");

    // Step 2: a program that stops answering, and a hostile one.
    let (_, hung) = s.launch("wintest", "name=Hung colour=808080 size=200x120 hang")?;
    let (_, probe) = s.launch("windowprobe", "")?;
    granite::println!("Desktop test: the hung window");
    ended(probe, "windowprobe", Some(0), STEP_SECS)?;
    done.push("a hostile app refused");
    // The runner sees the hung window marked, types into Beta, and closes it with Ctrl+W, then
    // stops the hung app from its window menu, which the desktop passes to the sandbox manager.
    ended(beta, "Beta", Some(0), STEP_SECS)?;
    done.push("a hung app marked not responding while the rest carry on");
    ended(hung, "Hung", None, STEP_SECS)?;
    done.push("an app stopped from its window menu");

    // Step 3: the display server crashes. The sandbox manager stops the apps with windows (the
    // desktop among them), the users service starts the session again with the new display
    // server, and its sandbox manager starts the desktop again.
    let generation = sup.generation(Kind::Display);
    sup.crash(Kind::Display)?;
    sup.wait_started(Kind::Display, generation, 60)?;
    let s = Session::find(sup, 300)?;
    check_desktop(&s)?;
    let (_, again) = s.launch("wintest", "name=Again colour=40a040 size=200x120")?;
    granite::println!("Desktop test: after the restart");
    ended(again, "Again", Some(0), STEP_SECS)?;
    done.push("the display server crashed and came back, with the desktop");

    // Step 4: the start menu. The runner opens it with the Windows key and launches the test
    // window from it; it appears focused, and the runner closes it once this program has said
    // it saw it running. (Without that line, a fast machine could launch and close it between
    // two looks, and this loop would never see it: an app that has ended leaves the list at
    // once. That was the "hang" seen under KVM.)
    granite::println!("Desktop test: the start menu");
    let end = time::after_ms(STEP_SECS * 1000);
    let launched = loop {
        if let Some(id) = s.app("wintest") {
            granite::println!("Desktop test: app {id} launched from the start menu");
            break id;
        }
        if time::now() > end {
            return Err("nothing was launched from the start menu".into());
        }
        time::sleep_ms(200);
    };
    while s.sandbox.list().is_ok_and(|l| l.iter().any(|a| a.id == launched)) {
        if time::now() > end {
            return Err("the window launched from the start menu wasn't closed".into());
        }
        time::sleep_ms(200);
    }
    done.push("an app launched from the start menu");

    // Step 4b: the widget gallery (note 0023, section 6), with a test window beside it for the
    // clipboard. The runner clicks, types, tabs, opens a menu and a dialog, copies to and from
    // the other window, scrolls, and moves the gallery to the 2x screen. Then (note 0025) it
    // saves the gallery's text through the file picker, saves again over it, opens it and a
    // file on 1.3's disk, looks at what the gallery holds in the permissions viewer, takes the
    // saved file back, and stops the gallery from there; then closes the other window.
    let (gallery_id, gallery) = s.launch("gallery", "")?;
    time::sleep_ms(500);
    let (_, other) = s.launch("wintest", "name=Other colour=a0a0a0 size=200x120")?;
    granite::println!("Desktop test: the gallery");
    let (given, taken) = watch_grants(&s, gallery_id, &gallery, "/Home/Documents/saved.txt")?;
    if !given || !taken {
        return Err(format!(
            "the gallery was {}given the file it saved, and it was {}taken back",
            if given { "" } else { "never " },
            if taken { "" } else { "never " }
        ));
    }
    ended(gallery, "gallery", None, STEP_SECS)?;
    ended(other, "Other", Some(0), STEP_SECS)?;
    done.push("the widget gallery driven by the pointer and the keyboard, at 1x and 2x");
    done.push(
        "the file picker saving, replacing and opening for an app, the permissions viewer \
         showing what it holds, taking a file back and stopping it",
    );

    // Step 4c: stage 9's apps (note 0026, sections 1 and 7), launched by the runner from the
    // start menu one after another and driven by it. Each holds what its manifest gives it
    // and nothing else; while it runs, what it holds is written to the log, where the runner
    // compares it with the app's own `[tree]` lines.
    granite::println!("Desktop test: the apps");
    for (name, services, own) in APPS {
        follow_app(&s, name, *services, own)?;
    }
    done.push(
        "Calculator, Boomslang, Rock Art and About, each holding only what its manifest gives",
    );

    // A note in an app's own folder, for the second boot to find.
    let (_, saver) = s.launch("wintest", "name=Saver save")?;
    ended(saver, "wintest save", Some(0), 120)?;

    // The desktop has been up, with nothing restarting, for long enough: a good start (note 0042,
    // Changes), which keeps an update. What follows would spoil it.
    let end = time::after_ms(GOOD_AFTER_MS + 60_000);
    while !sup.good_start_recorded() {
        if time::now() > end {
            return Err("the desktop's start was never found good".into());
        }
        time::sleep_ms(200);
    }
    done.push("a good start recorded");

    // Step 5: the display server ends again and again, until it is given up on: the console
    // takes its place, the users service starts the session again on its terminal, and the
    // shell appears, which the runner types into (note 0024, section 8).
    granite::println!("Desktop test: falling back");
    for _ in 0..8 {
        let generation = sup.generation(Kind::Display);
        if sup.crash(Kind::Display).is_err() {
            break;
        }
        if sup.wait_started(Kind::Display, generation, 10).is_err() {
            break;
        }
    }
    sup.wait_started(Kind::Console, 0, 60)?;
    done.push("the console in the display server's place");
    Ok(done.join(", "))
}
