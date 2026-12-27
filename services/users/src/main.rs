// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The users service (docs/design/0017-users-sandbox-manager-and-manifests.md, sections 1 to
//! 3): it knows the users, keeps the system volume's `System` and `Users` folders, and starts
//! a **session** for each user who is logged in: a sandbox manager (`services/sandbox`) of
//! their own, holding their capabilities and nobody else's.
//!
//! A capability is the right to use something, held by the kernel on a program's behalf
//! (note 0006). This service holds the storage service's `pbr.storage`, the power over every
//! volume, and hands each session only its part:
//! - every user: their home, `Users/NAME` on the system volume, at `/Home`, and their rules
//!   file, `System/rules/NAME.txt`, read only, at `/System/rules.txt`;
//! - an administrator also: `/Volumes`, a folder this service serves itself, with every volume
//!   that is ready in it, as volumes come and go (`volumes.rs`; note 0030, section 8).
//!
//! The **system volume** is the first RockFS volume with `System/users.txt`, looked for first
//! on the disk the machine started from, once the storage service has found it (note 0030,
//! section 7). Without one, the users are kept on a volume in memory, with one
//! administrator called `owner`, and the service says so. (A damaged `users.txt` is treated the
//! same way, so that someone can still log in, as `owner`, to repair it through `/Volumes`.)
//! If the system volume's disk is taken out (a stick pulled), nothing more can be saved: the
//! desktop is told (`system`), and asks for a restart.
//!
//! It serves, on one endpoint, told apart by badges (a badge is a number a service stamps on
//! each capability it hands out, so it knows who is calling; note 0008):
//! - [`SESSION_BASE`] + a session's number: `pbr.users`, for that session;
//! - [`DEBUG`]: `pbr.users.debug`, only in self-test runs, for the root program;
//! - [`SYSINFO`] added to a session's badge: `pbr.sysinfo`, read-only facts about the computer
//!   (note 0026, section 3), which each session's sandbox manager passes on to the system apps
//!   that ask for `sysinfo`.
//!
//! Sessions are tied to this service (note 0013): if it ends, they end. A session whose sandbox
//! manager ends is started again (note 0018, section 3).
//!
//! **The screens** (docs/design/0024-the-session-desktop.md, sections 2 and 8). The root
//! program runs either the display server (the desktop, the default) or the console (text
//! mode), never both. One session, the first administrator's (the one started at start-up), is
//! the user at the screen:
//! - with the display server (`lookup("display")`), this service asks it for a session
//!   capability for that user, shows that session (`activate`), and gives the capability to
//!   the session's sandbox manager, which starts the desktop;
//! - with the console (`lookup("console")`), it gives that session the console's terminal, and
//!   its sandbox manager starts the shell on it.
//!
//! If either goes (it ended and was restarted, or the display server was given up on and the
//! root program started the console instead), that session is started again with what there is
//! now. If there is neither yet, this service keeps asking, and starts the session again once
//! there is one.
//!
//! **Noticing what has gone.** This service holds capabilities for the storage service, the
//! system volume, each volume a session holds, the console or the display server, and the input
//! service. It asks the kernel to tell it when nobody can receive on any of them any more (a
//! *receiver watch*, note 0019), and checks which, then: a service that has gone has taken
//! everything opened through it, so whatever depended on it starts afresh (note 0018,
//! section 3). It only looks from time to time while it is waiting for something to appear.
//!
//! **Turning off and restarting** (note 0024, section 7): `power_off` and `restart` show the
//! shutting-down screen, stop every session's apps, save every volume, then ask the power
//! service (`lookup("power")`), which only this service may use.

#![no_std]
#![no_main]

extern crate alloc;

mod keeper;
mod volumes;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use granite::endpoint::{Endpoint, Event};
use granite::handle::Handle;
use granite::interface::{CallError, OutCap};
use granite::memory::Memory;
use granite::notification::Notification;
use granite::process::{self, Spawn, Spawned, State, role};
use granite::sys::{perm, rights};
use granite::time;
use pbr_archive::Archive;
use pbr_interfaces::pbr_display_sessions as sessions_if;
use pbr_interfaces::pbr_file::{self as file, FileError, FileRights, NodeKind};
use pbr_interfaces::pbr_network_control as net_control;
use pbr_interfaces::pbr_power::{self as power_if, PowerError};
use pbr_interfaces::pbr_seat::{self as seat, SeatError};
use pbr_interfaces::pbr_storage::{self as storage, BootDisk, StorageError, VolumeState};
use pbr_interfaces::pbr_supervisor::{self as supervisor, SupervisorError};
use pbr_interfaces::pbr_sysinfo::{self as sysinfo_if, SysinfoError};
use pbr_interfaces::pbr_terminal as terminal;
use pbr_interfaces::pbr_users::{self as users_if, SystemState, UserKind, UsersError};
use pbr_interfaces::pbr_users_debug::{self as debug_if, DebugError};
use pbr_manifest::settings::{self, Settings};
use pbr_manifest::users::{self as users_txt, Kind, User};
use pbr_manifest::{Place, is_name};
use pbr_partition::rules::{self as disk_rules, Answer, Candidate};
use pbr_supervise::{Decision, History};
use volumes::Volumes;

granite::main!(main);

/// The badge of the root program's `pbr.users.debug` (self-test runs only).
const DEBUG: u64 = 1;
/// Added to a session's badge on its `pbr.sysinfo`. It says nothing about who is asking, but
/// what it lists depends on whose session it is: an administrator's apps see every volume, as
/// `/Volumes` does; a standard user's only the system volume, since another volume's label can
/// say whose it is (note 0026, section 3).
const SYSINFO: u64 = 1 << 41;
/// Sessions' badges: this plus the session's number.
const SESSION_BASE: u64 = 0x100;
/// Added to a session's badge on the `pbr.users` capability for its desktop, which may only ask
/// who the user is, read and change their settings, and turn the computer off or restart it
/// (note 0024, section 6).
const LIMITED: u64 = 1 << 40;
/// Added to a session's badge on the `pbr.users` capability for the Welcome window (note 0024,
/// section 6a), which may only ask who the user is, read their settings and set `welcome`,
/// list the volumes, set one up, add the user logged in at start, and restart.
const WELCOME: u64 = 1 << 42;
/// Added to a session's badge on the `pbr.users` capability for the file picker (note 0025),
/// which may only read the user's settings and watch them, to show times in the user's time
/// zone and follow a change while it is open (note 0041).
/// The picker reads what untrusted apps send it, so it holds nothing that could change the
/// user's settings or anything else. (Bit 43 is the volumes'.)
const READER: u64 = 1 << 44;
/// Added to a session's badge on the `pbr.users` capability its sandbox manager uses to find
/// the network service again after it restarted (note 0038, Changes, 18 December): it may
/// call `network_control` and nothing else. No app ever holds it.
const NETWORK_LINK: u64 = 1 << 45;

/// What a sandbox manager is started with (see `services/sandbox`, which uses the same
/// numbers): its session's `pbr.users` at this role; the console's terminal, for the session
/// that owns it; the session's display capability, in a desktop session; the limited
/// `pbr.users` for its desktop; `pbr.sysinfo`; the `pbr.users` for the Welcome window; and the
/// read-only one for the file picker.
const SANDBOX_USERS: u32 = 1001;
const SANDBOX_TERMINAL: u32 = 1002;
const SANDBOX_DISPLAY: u32 = 1003;
const SANDBOX_DESKTOP_USERS: u32 = 1006;
const SANDBOX_SYSINFO: u32 = 1007;
const SANDBOX_WELCOME_USERS: u32 = 1008;
const SANDBOX_READER_USERS: u32 = 1009;
/// `pbr.network.control`, from the supervisor's `lookup("network")`: the sandbox manager asks it
/// for each app's grant of the network (note 0038, section 5).
const SANDBOX_NETWORK: u32 = 1010;
/// The `pbr.users` capability badged [`NETWORK_LINK`], for `network_control`.
const SANDBOX_NETWORK_LINK: u32 = 1011;
/// The badges of `pbr.sandbox` capabilities, as the sandbox manager reads them: the kind of
/// holder in the top byte (1 trusted, 2 desktop, 3 permissions viewer, 4 file picker) and an
/// app's number below, 0 for these, minted here for the self-test.
const SANDBOX_KIND_SHIFT: u32 = 56;
const SANDBOX_TRUSTED: u64 = 1 << SANDBOX_KIND_SHIFT;
/// A session's budget: the sandbox manager and every app it starts are paid from it. 224 MiB
/// holds the desktop with a photo wallpaper (40 MiB), Paint opening a full-screen screenshot
/// (80 MiB), the screenshot tool while its note is up (56 MiB; note 0040: its Open starts
/// Paint), the picker, the sandbox manager and a small app or two at once; with Paint closed, the other apps fit beside them. It is set aside from this
/// service's own budget, which holds three sessions (the self-test runs several users at once).
/// (96 MiB until M8; note 0026, Changes.)
const SESSION_BUDGET: u64 = 224 << 20;
/// Sandbox managers run at the priority of services.
const SESSION_PRIORITY: u8 = 2;
/// The volume in memory used when there is no system volume.
const RAM_VOLUME: u64 = 8 << 20;
/// The label of a volume `setup` has to format first.
const NEW_LABEL: &str = "PrettyBigRock";
/// A capability that can be passed on: what clients are given.
const CLIENT: u32 = rights::SEND | rights::TRANSFER | rights::DUPLICATE;
const READ: FileRights = FileRights::READ;
const READ_WRITE: FileRights = FileRights(FileRights::READ.0 | FileRights::WRITE.0);
/// How long to wait for the storage service and filesystem servers.
const CALL_MS: u64 = 60_000;
/// How often to check that the storage service and the volumes the sessions hold are still
/// there (note 0018, section 3), and how long such a check may wait.
const CHECK_MS: u64 = 500;
const CHECK_TIMEOUT_MS: u64 = 5_000;
/// The bits of `Service::ended` that the kernel signals when something this service holds has
/// gone (receiver watches, note 0019): the input service; the console or the display server;
/// the storage service or a volume. Sessions use the bits below them.
const INPUT_GONE: u64 = 1 << 63;
const FRONT_GONE: u64 = 1 << 62;
const VOLUME_GONE: u64 = 1 << 61;
/// The power service signals this bit when the power button is pressed (note 0028, section
/// 7): the computer is then turned off as when someone chooses Turn off.
const POWER_BUTTON: u64 = 1 << 60;
/// The storage service signals this bit when its list of volumes changes (`pbr.storage`'s
/// `watch`): `/Volumes` is brought up to date, and the system volume looked for.
const STORAGE_CHANGED: u64 = 1 << 59;
const WATCHED: u64 = INPUT_GONE | FRONT_GONE | VOLUME_GONE | POWER_BUTTON | STORAGE_CHANGED;
/// The kernel signals this bit when records are added to the log (`log_watch`, note 0034):
/// they are saved a moment later, gathered (note 0032).
const LOG_NEW: u64 = 1 << 58;
/// The label of a stick's FAT32 partition that gets a copy of the log (note 0031, Changes).
const LOG_DRIVE: &str = "PBR LOGS";
/// Sessions' bits are below every bit above: at most this many sessions at once.
const SESSION_BITS: u32 = 58;
/// How long to wait for the storage service to find the disk the machine started from. It gives
/// up itself, and knows better when to; this is only for one that never does.
const BOOT_DISK_MS: u64 = disk_rules::Search::MOST + 60_000;
/// The most sessions' `watch_system`s kept at once.
const MAX_SYSTEM_WATCHERS: usize = 16;
/// The most `watch_settings` kept at once: one for each of the four kinds of `pbr.users` in
/// every session there can be.
const MAX_SETTINGS_WATCHERS: usize = 4 * SESSION_BITS as usize;

/// Where the users are kept.
struct System {
    volume: u32,
    in_memory: bool,
    root: file::Client,
    /// The volume's identity (`pbr.storage`'s, note 0030, section 5), so that the same volume
    /// is chosen again after the storage service restarts, whatever order it lists them in.
    identity: String,
    /// Where it is, for `pbr.users`' `system`: `Normal`, `InMemory`, `TwoBootDisks`, and
    /// `SystemDiskGone` once its disk has been taken out.
    state: SystemState,
}

/// A user's session.
struct Session {
    number: u32,
    user: User,
    /// Its bit in [`Service::ended`].
    bit: u32,
    sandbox: Spawned,
    /// In test runs, a copy of its sandbox manager's endpoint that can mint `pbr.sandbox`
    /// capabilities for the root program (and can't receive).
    test_minter: Option<Endpoint>,
    /// The capabilities its tree was made from: the sandbox manager got copies, so these are
    /// the parents of everything the session holds. They are also how a volume going is
    /// noticed (`Service::check`).
    held: Vec<file::Client>,
    /// Its sandbox manager's crashes, for the restart policy.
    history: History,
}

/// A session waiting to be started again after its sandbox manager ended.
struct Pending {
    user: User,
    history: History,
    /// When (milliseconds on the clock).
    due: u64,
}

struct Service {
    endpoint: Endpoint,
    /// The supervisor (the root program), through which the storage service is found.
    parent: supervisor::Client,
    storage: storage::Client,
    /// Self-test only: behave as if there were no system volume.
    ignore_system: bool,
    /// Sessions to start again.
    pending: Vec<Pending>,
    /// The start-up archive, for sandbox managers (who read apps from it).
    archive: Handle,
    /// The sandbox manager's program.
    sandbox: Vec<u8>,
    system: System,
    users: Vec<User>,
    sessions: Vec<Session>,
    next_session: u32,
    /// The console's terminal, while there is one that answers.
    console: Option<terminal::Client>,
    /// The display server's `pbr.display.sessions`, while there is one that answers.
    display: Option<sessions_if::Client>,
    /// Whose session gets the screen (the terminal or the display): the first administrator's.
    console_user: Option<String>,
    /// The power service, once found.
    power: Option<power_if::Client>,
    /// Signalled with a session's bit when its sandbox manager ends; bound to the endpoint.
    ended: Notification,
    /// An administrator asked for `shutdown`, or someone for `power_off` or `restart`.
    shut_down: bool,
    /// Started for a boot test (`selftest` or `desktoptest`): `pbr.users.debug` is served.
    selftest: bool,
    /// The desktop boot (`desktoptest`): sessions are told to describe the windows of the system
    /// apps the runner drives.
    describe: bool,
    /// The last number given to a self-test's `pbr.sandbox` capability (`sandbox`).
    next_test_badge: u32,
    /// The input service, through the capability that can set the keyboard layout and nothing
    /// else (note 0021, section 5), while it is known and answering.
    input: Option<seat::Client>,
    /// Whether the input service has been told the layout of the user at the keyboard. It
    /// starts with `us` every time it starts, so this is false again whenever it has gone.
    layout_set: bool,
    /// The `/Volumes` folder every administrator's session has.
    volumes: Volumes,
    /// Sessions' desktops' `watch_system`s: (session number, notification, bits).
    system_watchers: Vec<(u32, Notification, u64)>,
    /// `watch_settings` (note 0034): (session number, the kind of capability it came through,
    /// notification, bits). One for each kind in each session, so the desktop's and the file
    /// picker's don't replace each other, and the list can't grow past four per session.
    settings_watchers: Vec<(u32, Access, Notification, u64)>,
    /// Whether the root program has been told that the user at the screen can work.
    front_works: bool,
    /// This start's log, kept on the system volume (note 0032), if it can be.
    keeper: Option<keeper::Keeper>,
}

fn main(mut start: granite::Start) -> i32 {
    match run(&mut start) {
        Ok(()) => 0,
        Err(e) => {
            granite::error!("users: {e}");
            1
        }
    }
}

fn run(start: &mut granite::Start) -> Result<(), String> {
    let args: Vec<&str> = start.args().split_whitespace().collect();
    let selftest = args.contains(&"selftest") || args.contains(&"desktoptest");
    let describe = args.contains(&"desktoptest");
    // (Self-test only: behave as if there were no system volume.)
    let ignore_system = selftest && args.contains(&"nosystem");
    let endpoint = Endpoint(start.take(role::OWN).ok_or("started without an endpoint to serve")?);
    let mut parent = supervisor::Client::new(Endpoint(
        start.take(role::PARENT).ok_or("started without a supervisor")?,
    ));
    parent.set_timeout_ms(10_000);
    let storage = find_storage(&parent)?;
    let archive = start.take(role::ARCHIVE).ok_or("started without the start-up archive")?;
    // The copy of the kernel log that can be read, given to this service alone (note 0032).
    let log_read = start.take(role::LOG_READ);
    let sandbox = program(&archive, "sandbox").ok_or("no sandbox manager in the archive")?;
    let ended = Notification::create().map_err(|e| format!("a notification: {e}"))?;
    endpoint.bind(&ended).map_err(|e| format!("binding a notification: {e}"))?;

    granite::info!("users: looking for the system volume.");
    let (system, mut users) = find_system(&storage, ignore_system, "")?;
    if !system.in_memory {
        retire_replaced(&system.root, &mut users);
    }
    let console_user = users.iter().find(|u| u.kind == Kind::Admin).map(|u| u.name.clone());
    let mut s = Service {
        endpoint,
        parent,
        storage,
        ignore_system,
        pending: Vec::new(),
        archive,
        sandbox,
        system,
        users,
        sessions: Vec::new(),
        next_session: 1,
        console: None,
        display: None,
        console_user,
        power: None,
        ended,
        shut_down: false,
        selftest,
        describe,
        next_test_badge: 0,
        input: None,
        layout_set: false,
        volumes: Volumes::new(),
        system_watchers: Vec::new(),
        settings_watchers: Vec::new(),
        front_works: false,
        keeper: None,
    };
    // The log is kept from now on, if there is a disk to keep it on.
    if !s.system.in_memory
        && let Some(log) = log_read
    {
        s.keeper = keeper::Keeper::start(log, &s.system.root);
        if let Some(k) = &mut s.keeper {
            k.save();
            k.watch(&s.ended, LOG_NEW);
        }
        s.find_log_drive();
    }
    s.watch_storage();
    s.volumes.refresh(&s.storage);
    s.watch(s.storage.endpoint(), VOLUME_GONE);
    s.watch(s.system.root.endpoint(), VOLUME_GONE);
    s.watch_power_button();
    s.find_front();
    // At start, a session for the first administrator (M5 has no login yet; note 0017,
    // section 3).
    match s.users.iter().find(|u| u.kind == Kind::Admin).cloned() {
        Some(admin) => {
            if let Err(e) = s.start_session(&admin, History::new()) {
                granite::error!("users: can't start {}'s session: {e}", admin.name);
            }
        }
        None => granite::warn!("users: there is no administrator, so nobody is logged in."),
    }
    serve(&mut s);
    Ok(())
}

/// Where the machine's secret for stable IPv6 addresses is kept on the system volume (note
/// 0038, section 3), and how long it is.
const NETWORK_SECRET: &str = "System/network/secret";
const SECRET_LEN: usize = 32;

/// A copy of the program called `name` in the start-up archive.
fn program(archive: &Handle, name: &str) -> Option<Vec<u8>> {
    let mem = Memory(archive.duplicate(rights::READ | rights::MAP).ok()?);
    let mapping = mem.map(perm::READ).ok()?;
    // SAFETY: the mapping is readable for its whole length while `mapping` lives, which is
    // longer than `bytes` is used, and nothing writes to it.
    let bytes = unsafe { core::slice::from_raw_parts(mapping.as_ptr(), mapping.len() as usize) };
    Some(Archive::parse(bytes).ok()?.find(name)?.data.to_vec())
}

// ------------------------------------------------------------------------------------------
// Files on a volume, through `pbr.file`.

/// A client that won't wait for ever for a filesystem server.
fn client(ep: Endpoint) -> file::Client {
    let mut c = file::Client::new(ep);
    c.set_timeout_ms(CALL_MS);
    c
}

fn open(
    dir: &file::Client,
    path: &str,
    rights: FileRights,
) -> Result<file::Client, CallError<FileError>> {
    dir.open(path, rights).map(|r| {
        let mut c = r.node;
        c.set_timeout_ms(CALL_MS);
        c
    })
}

/// Makes the folder at `path` below `dir`, unless it is there already.
fn folder(dir: &file::Client, path: &str) -> Result<(), String> {
    match dir.create(path, NodeKind::Folder, READ) {
        Ok(_) | Err(CallError::Service(FileError::AlreadyExists)) => Ok(()),
        Err(e) => Err(format!("making {path}: {e}")),
    }
}

/// Reads the whole file at `path` below `dir`, if it is at most `max` bytes.
fn read_file(dir: &file::Client, path: &str, max: usize) -> Result<Vec<u8>, CallError<FileError>> {
    let f = open(dir, path, READ)?;
    let mut out = Vec::new();
    loop {
        let chunk = f.read(out.len() as u64, 65536)?;
        if chunk.is_empty() {
            return Ok(out);
        }
        out.extend_from_slice(&chunk);
        if out.len() > max {
            return Err(CallError::Service(FileError::TooBig));
        }
    }
}

/// Replaces (or makes) the file at `path` below `dir` with `data`, durably: on RockFS, an
/// atomic save (note 0014, section 6).
fn write_file(dir: &file::Client, path: &str, data: &[u8], replace: bool) -> Result<(), String> {
    let f = match dir.create(path, NodeKind::File, READ_WRITE) {
        Ok(r) => r.node,
        Err(CallError::Service(FileError::AlreadyExists)) if replace => {
            open(dir, path, READ_WRITE).map_err(|e| format!("opening {path}: {e}"))?
        }
        Err(CallError::Service(FileError::AlreadyExists)) => return Ok(()),
        Err(e) => return Err(format!("making {path}: {e}")),
    };
    let fail = |e: CallError<FileError>| format!("writing {path}: {e}");
    f.set_size(0).map_err(fail)?;
    for (i, chunk) in data.chunks(65536).enumerate() {
        f.write((i * 65536) as u64, chunk).map_err(fail)?;
    }
    f.sync().map_err(fail)
}

/// Makes a user's home and its places, and their rules file if they have none.
/// The administrator the ready-made system disk comes with (note 0024, section 6a).
const READY_MADE: &str = "owner";
/// Where `add_first`, asked by the ready-made administrator, notes them as replaced: at the next
/// start they are removed if nothing of theirs was saved (note 0024, Changes).
const REPLACED: &str = "System/replaced.txt";
/// Apps' own data in a home (the sandbox manager's `/Home/Apps`): it doesn't count as saved.
const APPS: &str = "Apps";
/// How deep [`saved_in`] and [`remove_tree`] go: further down counts as saved, and is kept.
const MAX_DEPTH: u32 = 16;

/// Every entry of the folder `dir`.
fn entries(dir: &file::Client) -> Result<Vec<file::Entry>, CallError<FileError>> {
    let mut out = Vec::new();
    let mut cursor = 0;
    loop {
        let r = dir.list(cursor, 56)?;
        out.extend(r.entries);
        if r.next == 0 || out.len() > 100_000 {
            return Ok(out);
        }
        cursor = r.next;
    }
}

/// Whether the folder `dir` holds a file anywhere below it, leaving out its top-level `skip`.
/// Anything that can't be looked at, or is too deep, counts as saved: the answer decides
/// whether things are deleted, so when in doubt it is yes.
fn saved_in(dir: &file::Client, skip: Option<&str>, depth: u32) -> bool {
    let Ok(list) = entries(dir) else { return true };
    list.iter().filter(|e| Some(e.name.as_str()) != skip).any(|e| {
        e.kind != NodeKind::Folder
            || depth >= MAX_DEPTH
            || open(dir, &e.name, READ).map_or(true, |sub| saved_in(&sub, None, depth + 1))
    })
}

/// Removes `path` below `dir` and everything in it.
fn remove_tree(dir: &file::Client, path: &str, depth: u32) -> Result<(), String> {
    let fail = |e: CallError<FileError>| format!("removing {path}: {e}");
    if depth < MAX_DEPTH
        && let Ok(sub) = open(dir, path, READ_WRITE)
        && sub.info().is_ok_and(|i| i.kind == NodeKind::Folder)
    {
        for e in entries(&sub).map_err(fail)? {
            remove_tree(dir, &format!("{path}/{}", e.name), depth + 1)?;
        }
    }
    match dir.remove(path) {
        Ok(()) | Err(CallError::Service(FileError::NotFound)) => Ok(()),
        Err(e) => Err(fail(e)),
    }
}

/// At start, before any session: the ready-made administrator, if Welcome made someone else
/// the first user at the last start (`REPLACED`), goes now unless something of theirs was saved
/// outside their apps' own data (note 0024, Changes). Their line in `users.txt` goes first, so a
/// failure later leaves at worst an unlisted folder. The note goes either way: this is asked
/// once.
fn retire_replaced(root: &file::Client, users: &mut Vec<User>) {
    let Ok(text) = read_file(root, REPLACED, 256) else { return };
    let name = core::str::from_utf8(&text).unwrap_or("").trim();
    let listed = users.iter().position(|u| u.name == name);
    let outcome = match listed {
        _ if name != READY_MADE => Err(alloc::format!("{name} isn't the ready-made user")),
        None | Some(0) => Err(alloc::format!("{name} isn't a replaced user")),
        Some(_) => match open(root, &format!("Users/{name}"), READ) {
            Ok(home) if saved_in(&home, Some(APPS), 0) => {
                Err(alloc::format!("{name} saved files, so they stay"))
            }
            Err(e) if !matches!(e, CallError::Service(FileError::NotFound)) => {
                Err(alloc::format!("{name}'s folder can't be read ({e}), so they stay"))
            }
            _ => Ok(()),
        },
    };
    match outcome.and_then(|()| {
        let all: Vec<User> = users.iter().filter(|u| u.name != name).cloned().collect();
        let text = users_txt::format(&all).ok_or("the users file")?;
        write_file(root, "System/users.txt", text.as_bytes(), true)?;
        *users = all;
        for path in [
            format!("Users/{name}"),
            format!("System/rules/{name}.txt"),
            format!("System/settings/{name}.txt"),
        ] {
            remove_tree(root, &path, 0)?;
        }
        Ok(())
    }) {
        Ok(()) => granite::info!("users: {name}, replaced and unused, has been removed."),
        Err(why) => granite::warn!("users: {why}."),
    }
    if let Err(e) = root.remove(REPLACED) {
        granite::warn!("users: removing {REPLACED}: {e}");
    }
}

fn make_home(root: &file::Client, name: &str) -> Result<(), String> {
    folder(root, "Users")?;
    folder(root, &format!("Users/{name}"))?;
    for p in Place::ALL {
        folder(root, &format!("Users/{name}/{}", p.folder()))?;
    }
    folder(root, "System/rules")?;
    let rules = format!("# Rules for {name} (docs/design/0017, section 5)\n");
    write_file(root, &format!("System/rules/{name}.txt"), rules.as_bytes(), false)
}

/// Writes `name`'s settings on the volume at `root` with the Welcome window answered (note 0024,
/// section 6a): someone who made a user, through the Welcome window or `setup`, needn't be
/// welcomed again as that user. A failure is only logged: the window then opens once more.
fn already_welcomed(root: &file::Client, name: &str) {
    let mut set = Settings::default();
    let saved = set
        .set(settings::WELCOME, settings::WELCOME_DONE)
        .map_err(|e| format!("{e}"))
        .and_then(|()| folder(root, "System/settings"))
        .and_then(|()| {
            let path = format!("System/settings/{name}.txt");
            write_file(root, &path, set.to_text().as_bytes(), false)
        });
    if let Err(e) = saved {
        granite::warn!("users: saving {name}'s first settings: {e}");
    }
}

/// Makes the volume at `root` a system volume with one administrator, `name`: adds `System/`
/// and `Users/NAME/`, and touches nothing else.
fn set_up(root: &file::Client, name: &str, display: &str) -> Result<Vec<User>, String> {
    folder(root, "System")?;
    make_home(root, name)?;
    let users = vec![User { name: name.into(), kind: Kind::Admin, display: display.into() }];
    let text = users_txt::format(&users).ok_or("a bad name")?;
    // The users go last: until they are there, this isn't a system volume.
    write_file(root, "System/users.txt", text.as_bytes(), true)?;
    Ok(users)
}

// ------------------------------------------------------------------------------------------
// Volumes.

/// The storage service, found through the supervisor (note 0018, section 2), waiting up to a
/// minute for it to be running.
fn find_storage(parent: &supervisor::Client) -> Result<storage::Client, String> {
    let end = time::after_ms(60_000);
    loop {
        match parent.lookup("storage") {
            Ok(h) => {
                let mut c = storage::Client::new(Endpoint(h));
                c.set_timeout_ms(CALL_MS);
                return Ok(c);
            }
            Err(CallError::Service(SupervisorError::NotReady)) if time::now() < end => {
                time::sleep_ms(50)
            }
            Err(e) => return Err(format!("finding the storage service: {e}")),
        }
    }
}

/// Looks up `name` through the supervisor, once, without waiting: `None` if it isn't running
/// now (starting, being restarted, or not running in this boot at all).
fn look_up(parent: &supervisor::Client, name: &str) -> Option<Endpoint> {
    match parent.lookup(name) {
        Ok(h) => Some(Endpoint(h)),
        Err(CallError::Service(SupervisorError::NotReady | SupervisorError::Stopped)) => None,
        Err(e) => {
            granite::warn!("users: finding the {name}: {e}");
            None
        }
    }
}

/// Whether a call failed because what it called has gone (it can be found again).
fn lost<E>(e: &CallError<E>) -> bool {
    matches!(
        e,
        CallError::Call(
            granite::Error::PeerGone | granite::Error::Revoked | granite::Error::BadHandle
        )
    )
}

/// The storage service's volumes, once none is still starting (at most a minute after start).
fn settled(storage: &storage::Client) -> Result<Vec<storage::VolumeInfo>, String> {
    let end = time::after_ms(60_000);
    loop {
        let list = storage.list().map_err(|e| format!("listing volumes: {e}"))?;
        if !list.iter().any(|v| v.state == VolumeState::Starting) || time::now() > end {
            return Ok(list);
        }
        time::sleep_ms(50);
    }
}

/// Waits until volume `id` is served, and opens its root folder.
fn open_ready(storage: &storage::Client, id: u32) -> Result<file::Client, String> {
    let end = time::after_ms(30_000);
    loop {
        match storage.open(id) {
            Ok(h) => return Ok(client(Endpoint(h))),
            Err(CallError::Service(StorageError::NotReady)) if time::now() < end => {
                time::sleep_ms(50)
            }
            Err(e) => return Err(format!("opening volume {id}: {e}")),
        }
    }
}

/// Finds the system volume and its users, or sets up a volume in memory. The volume with
/// identity `again` (the one used before the storage service restarted) is looked at first.
fn find_system(
    storage: &storage::Client,
    ignore: bool,
    again: &str,
) -> Result<(System, Vec<User>), String> {
    let boot = boot_disk(storage);
    let list = settled(storage)?;
    let facts: Vec<Candidate<'_>> = list
        .iter()
        .map(|v| Candidate {
            id: v.id,
            usable: !ignore
                && v.filesystem == storage::Filesystem::RockFs
                && v.state == VolumeState::Ready,
            boot_disk: v.boot_disk,
            identity: &v.identity,
        })
        .collect();
    let order = disk_rules::system_candidates(&facts, boot, again);
    for v in order.iter().filter_map(|id| list.iter().find(|v| v.id == *id)) {
        let Ok(root) = open_ready(storage, v.id) else { continue };
        match read_file(&root, "System/users.txt", users_txt::MAX_SIZE) {
            Ok(text) => match users_txt::parse(&text) {
                Ok(users) => {
                    granite::info!(
                        "users: the system volume is \"{}\", with {} users{}.",
                        v.label,
                        users.len(),
                        if v.boot_disk { ", on the disk the machine started from" } else { "" }
                    );
                    // The storage service is told, so that its disk may be written even if it
                    // is inside the machine (note 0030, sections 6 and 7). A volume it was
                    // serving read-only is started again writable, and opened afresh. If
                    // another disk is already the system's (this service has restarted, and
                    // the storage service hasn't), this isn't the system volume: on to the next.
                    match storage.system_volume(v.id) {
                        Ok(()) => {}
                        Err(CallError::Service(StorageError::Unsupported)) => {
                            granite::warn!(
                                "users: \"{}\" has users, but the system volume is on another \
                                 disk.",
                                v.label
                            );
                            continue;
                        }
                        Err(e) => {
                            return Err(format!("making \"{}\" the system volume: {e}", v.label));
                        }
                    }
                    let root = if v.access == storage::Access::OtherDisk {
                        drop(root);
                        open_ready(storage, v.id)?
                    } else {
                        root
                    };
                    let identity = v.identity.clone();
                    let state = SystemState::Normal;
                    let system = System { volume: v.id, in_memory: false, root, identity, state };
                    return Ok((system, users));
                }
                Err((e, line)) => {
                    granite::error!(
                        "users: System/users.txt on \"{}\" is damaged (line {line}: {e:?}); \
                         log in as owner and repair it under /Volumes.",
                        v.label
                    );
                    break;
                }
            },
            Err(CallError::Service(FileError::NotFound | FileError::NotAFolder)) => {}
            Err(e) => granite::warn!("users: reading volume {}: {e}", v.id),
        }
    }
    let id = storage
        .create_ram_volume(RAM_VOLUME, "Memory")
        .map_err(|e| format!("making a volume in memory: {e}"))?;
    let root = open_ready(storage, id)?;
    let users = set_up(&root, "owner", "Owner")?;
    let state = if boot == Answer::TwoFound {
        granite::warn!(
            "Two disks look like the one PrettyBigRock started from, so neither is being used \
             for your files. Take out the one you didn't start from, then restart."
        );
        SystemState::TwoBootDisks
    } else {
        granite::warn!(
            "There's no system disk, so your files are kept in memory and are gone after a \
             restart."
        );
        SystemState::InMemory
    };
    Ok((System { volume: id, in_memory: true, root, identity: String::new(), state }, users))
}

/// Whether the storage service has found the disk the machine started from, waiting (up to
/// [`BOOT_DISK_MS`]) while it says it is still looking: a USB stick appears only once the USB
/// host driver, the hubs and its own driver have started (note 0030, section 7).
fn boot_disk(storage: &storage::Client) -> Answer {
    let end = time::after_ms(BOOT_DISK_MS);
    let mut said = false;
    loop {
        match storage.boot_disk() {
            Ok(BootDisk::Waiting) if time::now() < end => {
                if !said {
                    granite::info!("users: waiting for the disk the machine started from.");
                    said = true;
                }
                time::sleep_ms(100);
            }
            // (The answer says which disk only through the volumes' `boot_disk`.)
            Ok(BootDisk::Found) => return Answer::Found(0),
            Ok(BootDisk::TwoFound) => return Answer::TwoFound,
            Ok(BootDisk::NotFound | BootDisk::Waiting) => return Answer::NotFound,
            Ok(_) => return Answer::NotExpected,
            // Too busy to answer isn't an answer: going on without one could take another
            // disk's users for this machine's.
            Err(CallError::Call(granite::Error::TimedOut)) if time::now() < end => {
                granite::warn!("users: the storage service is slow to answer; asking again.");
            }
            Err(e) => {
                granite::warn!("users: asking for the boot disk: {e}");
                return Answer::NotExpected;
            }
        }
    }
}

// ------------------------------------------------------------------------------------------
// Sessions.

impl Service {
    fn session(&self, badge: u64) -> Option<usize> {
        let n = badge.checked_sub(SESSION_BASE)?;
        self.sessions.iter().position(|s| u64::from(s.number) == n)
    }

    /// Starts `user`'s session: makes their tree and starts their sandbox manager with it.
    /// `history` is its sandbox manager's crash history so far.
    fn start_session(&mut self, user: &User, mut history: History) -> Result<usize, String> {
        let root = &self.system.root;
        let home_path = format!("Users/{}", user.name);
        let home = match open(root, &home_path, READ_WRITE) {
            Ok(h) => h,
            Err(CallError::Service(FileError::NotFound)) => {
                make_home(root, &user.name)?;
                open(root, &home_path, READ_WRITE)
                    .map_err(|e| format!("opening {home_path}: {e}"))?
            }
            Err(e) => return Err(format!("opening {home_path}: {e}")),
        };
        let rules = match open(root, &format!("System/rules/{}.txt", user.name), READ) {
            Ok(r) => Some(r),
            Err(CallError::Service(FileError::NotFound)) => None,
            Err(e) => return Err(format!("opening {}'s rules: {e}", user.name)),
        };
        // The tree: (path, capability, folder).
        let mut tree: Vec<(String, Handle, bool)> =
            vec![("/Home".into(), home.into_endpoint().0, true)];
        if let Some(r) = rules {
            tree.push(("/System/rules.txt".into(), r.into_endpoint().0, false));
        }
        // What the session holds on the system volume: its parents, and how a volume going
        // is noticed. (`/Volumes`, below, is served here, so it isn't watched.)
        let system_entries = tree.len();
        let number = self.next_session;
        if user.kind == Kind::Admin {
            let volumes = self.volumes.session_root(&self.endpoint, number)?;
            tree.push(("/Volumes".into(), volumes.0, true));
        }

        // Its sandbox manager: its own endpoint, this session's `pbr.users`, the archive, the
        // kernel log (without the right to take over the screen) and the tree.
        // (The bits above are this service's own: `LOG_NEW` and up.)
        let bit = (0..SESSION_BITS)
            .find(|b| !self.sessions.iter().any(|s| s.bit == *b))
            .ok_or("too many sessions")?;
        let ep = Endpoint::create().map_err(|e| format!("an endpoint: {e}"))?;
        // (A copy that can send and mint, not receive: the sandbox manager must be the only
        // receiver, or its clients wouldn't hear when it has gone.)
        let test_minter = if self.selftest {
            Some(Endpoint(ep.0.duplicate(CLIENT).map_err(|e| format!("copying: {e}"))?))
        } else {
            None
        };
        let badge = SESSION_BASE + u64::from(number);
        let users_cap = self.endpoint.mint(badge, CLIENT).map_err(|e| format!("minting: {e}"))?;
        let desktop_users =
            self.endpoint.mint(badge | LIMITED, CLIENT).map_err(|e| format!("minting: {e}"))?;
        let sysinfo =
            self.endpoint.mint(badge | SYSINFO, CLIENT).map_err(|e| format!("minting: {e}"))?;
        let welcome_users =
            self.endpoint.mint(badge | WELCOME, CLIENT).map_err(|e| format!("minting: {e}"))?;
        let reader_users =
            self.endpoint.mint(badge | READER, CLIENT).map_err(|e| format!("minting: {e}"))?;
        let network_link = self
            .endpoint
            .mint(badge | NETWORK_LINK, CLIENT)
            .map_err(|e| format!("minting: {e}"))?;
        let mut caps = vec![
            (role::OWN, ep.0.raw(), rights::ALL, false),
            (SANDBOX_USERS, users_cap.0.raw(), rights::ALL, false),
            (SANDBOX_DESKTOP_USERS, desktop_users.0.raw(), rights::ALL, false),
            (SANDBOX_SYSINFO, sysinfo.0.raw(), rights::ALL, false),
            (SANDBOX_WELCOME_USERS, welcome_users.0.raw(), rights::ALL, false),
            (SANDBOX_READER_USERS, reader_users.0.raw(), rights::ALL, false),
            (SANDBOX_NETWORK_LINK, network_link.0.raw(), rights::ALL, false),
            (role::ARCHIVE, self.archive.raw(), rights::READ | rights::MAP, false),
        ];
        if granite::log::handle() != 0 {
            caps.push((role::LOG, granite::log::handle(), granite::log::WRITE_ONLY, false));
        }
        // The screen, for the session that owns it: the display server's session for it,
        // shown at once, or the console's terminal. Its sandbox manager starts the desktop or
        // the shell, and gives the terminal to nothing but apps granted `terminal` (note 0017,
        // section 5), and windows to nothing but apps granted `windows`.
        let at_screen = self.console_user.as_deref() == Some(user.name.as_str());
        if at_screen {
            // Until the new session's desktop, or its shell, says otherwise.
            self.front(false);
        }
        let mut display_session = None;
        if at_screen && let Some(d) = &self.display {
            match d.start(&user.name) {
                Ok(started) => {
                    if let Err(e) = d.activate(started.number) {
                        granite::warn!("users: showing {}'s session: {e}", user.name);
                    }
                    display_session = Some(started.session);
                }
                Err(e) => granite::warn!("users: a display session for {}: {e}", user.name),
            }
        }
        if let Some(d) = &display_session {
            caps.push((SANDBOX_DISPLAY, d.0.raw(), rights::ALL, false));
        }
        // The network service, if it is running: looked up afresh for each session, so a
        // session started after it restarted gets the new one. It is given the machine's secret
        // for its stable addresses each time, so a restarted one has it too.
        let network = look_up(&self.parent, "network");
        if let Some(n) = &network {
            caps.push((SANDBOX_NETWORK, n.0.raw(), rights::ALL, false));
            self.give_network_secret(n);
        }
        let terminal = match &self.console {
            Some(c) if at_screen && display_session.is_none() => {
                caps.push((SANDBOX_TERMINAL, c.endpoint().0.raw(), CLIENT, false));
                true
            }
            _ => false,
        };
        let file_tree: Vec<(&str, u32, bool)> =
            tree.iter().map(|(p, h, folder)| (p.as_str(), h.raw(), *folder)).collect();
        // In the desktop boot the sandbox manager has the system apps the runner drives describe
        // their windows in the log.
        let args =
            if self.describe { format!("{} describe", user.name) } else { user.name.clone() };
        let sandbox = process::spawn(&Spawn {
            name: "sandbox",
            program: &self.sandbox,
            budget: SESSION_BUDGET,
            priority: SESSION_PRIORITY,
            caps: &caps,
            log: false,
            args: &args,
            tied: true,
            file_tree: &file_tree,
        })
        .map_err(|e| {
            self.volumes.end_session(number);
            format!("starting a sandbox manager: {e}")
        })?;
        if let Err(e) = sandbox.process.watch(&self.ended, 1 << bit) {
            let _ = sandbox.process.stop(0);
            return Err(format!("watching the sandbox manager: {e}"));
        }
        self.next_session += 1;
        granite::info!(
            "users: {} ({}) is logged in, with {} entries{}.",
            user.name,
            if user.kind == Kind::Admin { "administrator" } else { "standard" },
            tree.len(),
            if terminal {
                " and the terminal"
            } else if display_session.is_some() {
                " and the display"
            } else {
                ""
            }
        );
        history.started(now_ms());
        // (The sandbox manager has its own copy of `/Volumes`; this one goes.)
        tree.truncate(system_entries);
        let held: Vec<file::Client> = tree
            .into_iter()
            .map(|(_, h, _)| {
                let mut c = file::Client::new(Endpoint(h));
                c.set_timeout_ms(CHECK_TIMEOUT_MS);
                c
            })
            .collect();
        for c in &held {
            self.watch(c.endpoint(), VOLUME_GONE);
        }
        self.sessions.push(Session {
            number,
            user: user.clone(),
            bit,
            sandbox,
            test_minter,
            held,
            history,
        });
        Ok(self.sessions.len() - 1)
    }

    /// Some sandbox managers have ended: their sessions are started again, with the restart
    /// policy every supervisor uses (note 0018, section 3). (A sandbox manager stopped here, to
    /// start its session afresh, is no longer in `sessions` when its end is noticed.)
    fn ended(&mut self, bits: u64) {
        let mut i = 0;
        while i < self.sessions.len() {
            let s = &self.sessions[i];
            let state = s.sandbox.process.info().map(|i| i.state);
            if bits & (1 << s.bit) == 0 || matches!(state, Ok(State::Running | State::Ending)) {
                i += 1;
                continue;
            }
            let mut s = self.sessions.remove(i);
            if self.console_user.as_ref() == Some(&s.user.name) {
                self.front(false);
            }
            self.volumes.end_session(s.number);
            self.system_watchers.retain(|w| w.0 != s.number);
            self.settings_watchers.retain(|w| w.0 != s.number);
            match s.history.crashed(now_ms()) {
                Decision::Restart { delay_ms } => {
                    granite::warn!(
                        "users: {}'s session has ended ({state:?}); starting it again.",
                        s.user.name
                    );
                    self.pending.push(Pending {
                        user: s.user,
                        history: s.history,
                        due: now_ms() + delay_ms,
                    });
                }
                Decision::GiveUp => granite::error!(
                    "users: {}'s session has ended ({state:?}) too often; it is left logged out.",
                    s.user.name
                ),
            }
        }
    }

    /// Tells the root program whether the user at the screen can work, if that is news: it
    /// judges by it whether an update came to a good start (note 0042, Changes).
    fn front(&mut self, works: bool) {
        // (Being told again that they can begins the minute again, as for a desktop that keeps
        // ending and coming back.)
        if !works && !self.front_works {
            return;
        }
        match self.parent.front(works) {
            Ok(()) => self.front_works = works,
            Err(e) => granite::warn!("users: telling the root program about the screen: {e}"),
        }
    }

    /// Starts the sessions whose restart is due.
    fn restart_due(&mut self) {
        let now = now_ms();
        let mut i = 0;
        while i < self.pending.len() {
            if self.pending[i].due > now {
                i += 1;
                continue;
            }
            let p = self.pending.remove(i);
            if let Err(e) = self.start_session(&p.user, p.history) {
                granite::warn!("users: can't start {}'s session again: {e}", p.user.name);
            }
        }
    }

    /// Checks that the storage service, the system volume and every volume a session holds are
    /// still there. A service or volume that went (its server was restarted) took everything
    /// opened through it, so the sessions that depended on it start afresh with new
    /// capabilities (note 0018, section 3): all of them if it was the storage service or the
    /// system volume, otherwise just the ones that held the volume.
    fn check(&mut self) {
        // After `shutdown` the volumes are closed on purpose: nothing is found again or
        // started again, so that nothing writes to them before the computer is turned off.
        if self.shut_down {
            return;
        }
        let storage_gone = self.storage.list().is_err_and(|e| lost(&e));
        // Once the system disk has been taken out, nothing more is saved until a restart
        // (note 0030, section 8): the system volume isn't looked for again.
        let disk_gone = self.system.state == SystemState::SystemDiskGone;
        let system_gone = !disk_gone && self.system.root.info().is_err_and(|e| lost(&e));
        if !storage_gone && system_gone && self.system_disk_gone() {
            return;
        }
        if storage_gone || system_gone {
            self.recover(storage_gone);
            return;
        }
        // Every session's home was on the disk that has gone: starting them again would only
        // fail, and take away the desktop saying so.
        let mut i = if disk_gone { self.sessions.len() } else { 0 };
        while i < self.sessions.len() {
            if !self.sessions[i].held.iter().any(|c| c.info().is_err_and(|e| lost(&e))) {
                i += 1;
                continue;
            }
            let s = self.sessions.remove(i);
            granite::warn!(
                "users: a volume {}'s session held has gone; starting it again.",
                s.user.name
            );
            self.restart_session(s);
        }
        self.check_front();
        self.keep_layout();
    }

    /// Whether the system volume's disk has been taken out: the storage service no longer
    /// lists the volume, or lists it as `Gone`. If so, says so, once, to the log and to the
    /// desktops watching (`system`), and answers true.
    fn system_disk_gone(&mut self) -> bool {
        if self.system.in_memory {
            return false;
        }
        if self.system.state == SystemState::SystemDiskGone {
            return true;
        }
        let Ok(list) = self.storage.list() else { return false };
        let gone = list
            .iter()
            .find(|v| v.id == self.system.volume)
            .is_none_or(|v| v.state == VolumeState::Gone);
        if gone {
            granite::info!(
                "The disk PrettyBigRock started from was removed, so nothing more can be saved. \
                 Put it back, then restart."
            );
            self.system.state = SystemState::SystemDiskGone;
            if let Some(k) = &mut self.keeper {
                k.stop("the system disk was taken out");
            }
            self.tell_system_watchers();
        }
        gone
    }

    /// Signals every desktop watching `system`.
    fn tell_system_watchers(&self) {
        for (_, note, bits) in &self.system_watchers {
            let _ = note.signal(*bits);
        }
    }

    /// Asks the storage service to signal [`STORAGE_CHANGED`] whenever its volumes change.
    fn watch_storage(&self) {
        let r = self
            .ended
            .0
            .duplicate(rights::SIGNAL | rights::TRANSFER)
            .map_err(CallError::Call)
            .and_then(|h| self.storage.watch(Notification(h), STORAGE_CHANGED));
        if let Err(e) = r {
            granite::warn!("users: can't watch the storage service's volumes: {e}");
        }
    }

    /// The storage service's volumes have changed: `/Volumes` is brought up to date, and the
    /// system volume's disk checked for.
    fn storage_changed(&mut self) {
        if self.shut_down {
            return;
        }
        self.volumes.refresh(&self.storage);
        self.system_disk_gone();
        self.find_log_drive();
    }

    /// On a stick, the FAT32 partition `PBR LOGS` gets a copy of the log, for Windows (note
    /// 0031, Changes): looked for when the log starts being kept and whenever the volumes
    /// change, since its server may be ready a moment after the system volume's.
    fn find_log_drive(&mut self) {
        let Some(k) = &mut self.keeper else { return };
        if k.copying() {
            return;
        }
        let Ok(list) = self.storage.list() else { return };
        let found = list.iter().find(|v| {
            v.boot_disk
                && v.filesystem == storage::Filesystem::Fat32
                && v.label == LOG_DRIVE
                && v.state == VolumeState::Ready
                && v.access == storage::Access::Writable
        });
        let Some(v) = found else { return };
        match self.storage.open(v.id) {
            Ok(h) => {
                let mut root = file::Client::new(Endpoint(h));
                root.set_timeout_ms(CALL_MS);
                k.copy_to(&root);
            }
            Err(e) => granite::warn!("users: {LOG_DRIVE} can't be opened: {e}"),
        }
    }

    /// Asks the kernel to signal `bit` once nobody can receive on `ep` any more. The watch
    /// belongs to that capability, so it lasts as long as this service keeps it.
    fn watch(&self, ep: &Endpoint, bit: u64) {
        if let Err(e) = ep.watch_receiver(&self.ended, bit) {
            granite::warn!("users: can't watch a service: {e}");
        }
    }

    /// Whether something this service needs isn't there yet, so that it must look again from
    /// time to time (nothing will signal it when it appears).
    fn waiting(&self) -> bool {
        !self.shut_down && ((self.console.is_none() && self.display.is_none()) || !self.layout_set)
    }

    /// Looks for the display server, and for the console if there is no display server: the
    /// root program runs one or the other (note 0024, section 1). Answers whether one was found.
    fn find_front(&mut self) -> bool {
        if let Some(ep) = look_up(&self.parent, "display") {
            self.watch(&ep, FRONT_GONE);
            let mut c = sessions_if::Client::new(ep);
            c.set_timeout_ms(CHECK_TIMEOUT_MS);
            self.display = Some(c);
            return true;
        }
        if let Some(ep) = look_up(&self.parent, "console") {
            self.watch(&ep, FRONT_GONE);
            let mut c = terminal::Client::new(ep);
            c.set_timeout_ms(CHECK_TIMEOUT_MS);
            self.console = Some(c);
            return true;
        }
        false
    }

    // --------------------------------------------------------------------------------------
    // Settings and the keyboard layout (note 0024, section 5; note 0021, section 5).

    /// `name`'s settings, from `System/settings/<name>.txt`. A user who has never set
    /// anything has no file: every default. A file that can't be read is treated as empty,
    /// and the log says which line was wrong.
    fn read_settings(&self, name: &str) -> Settings {
        let path = format!("System/settings/{name}.txt");
        match read_file(&self.system.root, &path, settings::MAX_SIZE) {
            Ok(text) => Settings::parse(&text).unwrap_or_else(|e| {
                granite::warn!("users: {name}'s settings are ignored: {e}.");
                Settings::new()
            }),
            Err(CallError::Service(FileError::NotFound)) => Settings::new(),
            Err(e) => {
                granite::warn!("users: reading {name}'s settings: {e}");
                Settings::new()
            }
        }
    }

    /// The input service, looked up through the supervisor if it isn't known. `None` while it
    /// is starting or being started again. The capability this gets can set the layout and
    /// ask which there are; it can't take the seat (the root program's lookup table and the
    /// input service's check of the badge see to that).
    fn input(&mut self) -> Option<&seat::Client> {
        if self.input.is_none() {
            let endpoint = match self.parent.lookup("input") {
                Ok(h) => Endpoint(h),
                Err(CallError::Service(SupervisorError::NotReady)) => return None,
                Err(e) => {
                    granite::warn!("users: finding the input service: {e}");
                    return None;
                }
            };
            // Ask to be told when it goes, so that its replacement is told the layout
            // again. (The watch belongs to this capability, which the client keeps.)
            if let Err(e) = endpoint.watch_receiver(&self.ended, INPUT_GONE) {
                granite::warn!("users: can't watch the input service: {e}");
            }
            let mut client = seat::Client::new(endpoint);
            client.set_timeout_ms(CHECK_TIMEOUT_MS);
            self.input = Some(client);
        }
        self.input.as_ref()
    }

    /// The input service has gone (the kernel says so). The one that replaces it starts with
    /// the default layout, so it will need telling.
    fn input_gone(&mut self) {
        self.input = None;
        self.layout_set = false;
    }

    /// Tells the input service the layout of the user at the keyboard, if it hasn't been
    /// told. Called at every check, so it happens as soon as there is an input service to
    /// tell and a user to tell it about.
    ///
    /// There is one seat, so one user's layout applies: the user who has the terminal. (When
    /// the desktop has a login screen, in M6's stage 6, it will be whoever logged in there.)
    fn keep_layout(&mut self) {
        if self.layout_set {
            return;
        }
        let Some(owner) = self.console_user.clone() else { return };
        let wanted = String::from(self.read_settings(&owner).layout());
        let Some(input) = self.input() else { return };
        match input.set_layout(&wanted) {
            Ok(()) => self.layout_set = true,
            Err(CallError::Service(SeatError::NoSuchLayout)) => {
                // Note 0021, section 5: the default, and a line in the log.
                granite::warn!(
                    "users: {owner}'s keyboard layout, {wanted}, isn't one there is; using {}.",
                    settings::DEFAULT_LAYOUT
                );
                let _ = input.set_layout(settings::DEFAULT_LAYOUT);
                self.layout_set = true;
            }
            Err(e) if lost(&e) => self.input_gone(),
            Err(e) => {
                // Not something trying again would mend (the root program gave this service
                // a capability that may not set layouts, say).
                granite::warn!("users: can't set the keyboard layout: {e}");
                self.layout_set = true;
            }
        }
    }

    /// Checks the screen's service (the display server or the console): if it has gone, or one
    /// has come (again, or the console in the display server's place), the session at the
    /// screen is started again with what there is now (note 0024, sections 2 and 8).
    fn check_front(&mut self) {
        let display_gone =
            self.display.as_ref().is_some_and(|d| d.screens().is_err_and(|e| lost(&e)));
        let console_gone = self.console.as_ref().is_some_and(|c| c.size().is_err_and(|e| lost(&e)));
        let changed = if display_gone || console_gone {
            granite::warn!(
                "users: the {} has gone.",
                if display_gone { "display server" } else { "console" }
            );
            self.display = None;
            self.console = None;
            self.find_front();
            true
        } else if self.display.is_none() && self.console.is_none() {
            self.find_front()
        } else {
            false
        };
        let Some(owner) = self.console_user.clone() else { return };
        if !changed {
            return;
        }
        // (If the owner isn't logged in now, they get the screen when they next are.)
        if let Some(i) = self.sessions.iter().position(|s| s.user.name == owner) {
            let s = self.sessions.remove(i);
            granite::info!("users: starting {owner}'s session again, for the screen.");
            self.restart_session(s);
        }
    }

    /// Stops a session's sandbox manager and starts the session afresh, keeping its history.
    fn restart_session(&mut self, s: Session) {
        let _ = s.sandbox.process.stop(0);
        self.volumes.end_session(s.number);
        self.system_watchers.retain(|w| w.0 != s.number);
        self.settings_watchers.retain(|w| w.0 != s.number);
        // Its memory comes back to this service's budget only once it has ended, which takes
        // a moment (its apps end with it): wait for that, up to two seconds, so that the new
        // session's budget fits.
        let end = time::after_ms(2_000);
        while matches!(
            s.sandbox.process.info().map(|i| i.state),
            Ok(State::Running | State::Ending)
        ) && time::now() < end
        {
            time::sleep_ms(20);
        }
        let (user, history) = (s.user.clone(), s.history);
        drop(s);
        if let Err(e) = self.start_session(&user, history) {
            // Not the session's fault, so its restart policy isn't charged: it is tried again in
            // a moment.
            granite::warn!("users: can't start {}'s session again yet: {e}", user.name);
            self.pending.push(Pending { user, history, due: now_ms() + 500 });
        }
    }

    /// The storage service (if `storage_gone`) or the system volume's server has gone: finds
    /// them again, reads the users again, and starts every session that was running again.
    fn recover(&mut self, storage_gone: bool) {
        granite::warn!(
            "users: the {} has gone; starting the sessions again.",
            if storage_gone { "storage service" } else { "system volume" }
        );
        self.front(false);
        if let Some(k) = &mut self.keeper {
            k.let_go();
        }
        let mut logged: Vec<(User, History)> = Vec::new();
        for s in self.sessions.drain(..) {
            let _ = s.sandbox.process.stop(0);
            self.volumes.end_session(s.number);
            logged.push((s.user, s.history));
        }
        self.system_watchers.clear();
        self.settings_watchers.clear();
        logged.extend(self.pending.drain(..).map(|p| (p.user, p.history)));
        let end = time::after_ms(60_000);
        let mut find_storage_again = storage_gone;
        let again = self.system.identity.clone();
        loop {
            let found = (|| {
                if find_storage_again {
                    self.storage = find_storage(&self.parent)?;
                }
                find_system(&self.storage, self.ignore_system, &again)
            })();
            match found {
                Ok((system, users)) => {
                    self.system = system;
                    self.watch_storage();
                    self.volumes.refresh(&self.storage);
                    self.watch(self.storage.endpoint(), VOLUME_GONE);
                    self.watch(self.system.root.endpoint(), VOLUME_GONE);
                    if let Some(k) = &mut self.keeper {
                        k.resume(&self.system.root);
                    }
                    self.find_log_drive();
                    // The terminal belongs to the first administrator in the users read now.
                    self.console_user =
                        users.iter().find(|u| u.kind == Kind::Admin).map(|u| u.name.clone());
                    self.users = users;
                    break;
                }
                Err(e) if time::now() < end => {
                    granite::warn!("users: {e}; trying again.");
                    find_storage_again = true;
                    time::sleep_ms(200);
                }
                Err(e) => {
                    granite::error!("users: {e}; nobody can log in.");
                    return;
                }
            }
        }
        for (user, history) in logged {
            // (Someone may have been removed from `users.txt` meanwhile.)
            if let Some(u) = self.users.iter().find(|u| u.name == user.name).cloned()
                && let Err(e) = self.start_session(&u, history)
            {
                granite::warn!("users: can't start {}'s session again: {e}", u.name);
            }
        }
    }
}

fn now_ms() -> u64 {
    time::now() / 1_000_000
}

/// Answers requests for ever.
fn serve(s: &mut Service) {
    let ep = match s.endpoint.0.duplicate(rights::ALL) {
        Ok(h) => Endpoint(h),
        Err(e) => {
            granite::error!("users: can't copy its endpoint: {e}");
            return;
        }
    };
    let mut buffer = vec![0u8; 4096];
    // When to look at what this service holds next. Nothing is looked at on a timer unless
    // something is awaited: what it holds signals it when it goes.
    let mut check_at: Option<u64> = None;
    // When the log is next saved: a moment after the kernel said records were added (notes
    // 0032 and 0034), so that a burst of them is one write.
    let mut save_at: Option<u64> = None;
    loop {
        if s.waiting() && check_at.is_none() {
            check_at = Some(time::after_ms(CHECK_MS));
        }
        let mut wake = check_at.unwrap_or(time::FOREVER);
        if let Some(t) = save_at {
            wake = wake.min(t);
        }
        if let Some(due) = s.pending.iter().map(|p| p.due).min() {
            wake = wake.min(due * 1_000_000);
        }
        match ep.receive(&mut buffer, wake) {
            Ok(Event::Call(msg, reply)) => {
                let badge = msg.badge;
                let unknown = if badge == DEBUG && s.selftest {
                    debug_if::dispatch(s, msg, &buffer, reply)
                } else if Volumes::is_ours(badge) {
                    s.volumes.dispatch(msg, &buffer, reply)
                } else if badge & SYSINFO != 0 {
                    // (Only while the session is there: what it may see is the user's.)
                    match s.session(badge & !SYSINFO) {
                        Some(i) => {
                            let all = s.sessions[i].user.kind == Kind::Admin;
                            sysinfo_if::dispatch(&mut Facts { s, all }, msg, &buffer, reply)
                        }
                        None => Some((msg, reply)),
                    }
                } else if badge & READER != 0 {
                    // The picker's: `settings` and `watch_settings` and nothing else, refused
                    // here before any call's own checks, so that no call can forget to.
                    match s.session(badge & !READER) {
                        Some(i)
                            if msg.label == users_if::settings::LABEL
                                || msg.label == users_if::watch_settings::LABEL =>
                        {
                            users_if::dispatch(
                                &mut Calls { s, session: i, access: Access::Reader },
                                msg,
                                &buffer,
                                reply,
                            )
                        }
                        _ => Some((msg, reply)),
                    }
                } else if badge & NETWORK_LINK != 0 {
                    // The sandbox manager's, for finding the network service again:
                    // `network_control` alone, refused here like the picker's.
                    match s.session(badge & !NETWORK_LINK) {
                        Some(i) if msg.label == users_if::network_control::LABEL => {
                            users_if::dispatch(
                                &mut Calls { s, session: i, access: Access::NetworkLink },
                                msg,
                                &buffer,
                                reply,
                            )
                        }
                        _ => Some((msg, reply)),
                    }
                } else if let Some(i) = s.session(badge & !(LIMITED | WELCOME)) {
                    // (A badge with both bits is never minted; it would get the desktop's.)
                    let access = if badge & LIMITED != 0 {
                        Access::Desktop
                    } else if badge & WELCOME != 0 {
                        Access::Welcome
                    } else {
                        Access::Full
                    };
                    users_if::dispatch(&mut Calls { s, session: i, access }, msg, &buffer, reply)
                } else {
                    Some((msg, reply))
                };
                if let Some((_, reply)) = unknown {
                    granite::interface::unknown(reply);
                }
            }
            Ok(Event::Signal(bits)) => {
                if bits & LOG_NEW != 0 && save_at.is_none() {
                    save_at = Some(time::after_ms(keeper::GATHER_MS));
                }
                if bits & POWER_BUTTON != 0 && !s.shut_down {
                    // As if Turn off were chosen; it returns only if the computer can't be.
                    let _ = s.power("the power button", false);
                }
                if bits & INPUT_GONE != 0 {
                    s.input_gone();
                    check_at = Some(time::now());
                }
                // Something this service holds has gone: find out what, now.
                if bits & (FRONT_GONE | VOLUME_GONE) != 0 {
                    check_at = Some(time::now());
                }
                if bits & STORAGE_CHANGED != 0 {
                    s.storage_changed();
                }
                s.ended(bits & !(WATCHED | LOG_NEW))
            }
            // The last copy of a `/Volumes` capability has gone.
            Ok(Event::Gone(badge)) => s.volumes.gone(badge),
            Err(granite::Error::TimedOut) => {}
            Err(e) => {
                granite::warn!("users: receive failed: {e}");
                time::sleep_ms(10);
            }
        }
        if check_at.is_some_and(|t| time::now() >= t) {
            check_at = None;
            s.check();
        }
        if save_at.is_some_and(|t| time::now() >= t) {
            save_at = None;
            if let Some(k) = &mut s.keeper {
                k.save();
            }
        }
        // After `shutdown`, `power_off` or `restart` nothing is started again.
        if !s.shut_down {
            s.restart_due();
        }
    }
}

impl Service {
    /// The power service, found through the supervisor the first time it is needed.
    fn power_client(&mut self) -> Option<&power_if::Client> {
        if self.power.is_none() {
            let mut c = power_if::Client::new(look_up(&self.parent, "power")?);
            c.set_timeout_ms(CALL_MS);
            self.power = Some(c);
        }
        self.power.as_ref()
    }

    /// Asks the power service to signal [`POWER_BUTTON`] when the power button is pressed.
    /// Where it can't be seen (ARM64; a PC whose button the firmware's methods handle), the
    /// menu's Turn off is the only way.
    fn watch_power_button(&mut self) {
        let note = match self.ended.0.duplicate(rights::SIGNAL | rights::TRANSFER) {
            Ok(h) => Notification(h),
            Err(e) => {
                granite::warn!("users: can't copy its notification: {e}");
                return;
            }
        };
        let Some(power) = self.power_client() else {
            granite::warn!("users: no power service to watch the power button through.");
            return;
        };
        match power.watch_button(note, POWER_BUTTON) {
            Ok(()) => granite::info!("users: the power button turns the computer off."),
            Err(CallError::Service(PowerError::NotSupported)) => {}
            Err(e) => granite::warn!("users: watching the power button: {e}"),
        }
    }

    /// Turns the computer off or restarts it (note 0024, section 7), for `who`: the
    /// shutting-down screen, every session's apps stopped, every volume saved, then the power
    /// service. Returns only if that last step can't be done.
    fn power(&mut self, who: &str, restart: bool) -> Result<(), UsersError> {
        let what = if restart { "restart" } else { "turn the computer off" };
        if self.power_client().is_none() {
            granite::warn!("users: {who} asked to {what}, but the power service isn't there.");
            return Err(UsersError::NotReady);
        }
        granite::info!("users: {who} asked to {what}; saving every volume.");
        if let Some(d) = &self.display
            && let Err(e) = d.farewell(restart)
        {
            granite::warn!("users: the shutting-down screen: {e}");
        }
        // Nothing is started or looked for again from here on.
        self.shut_down = true;
        self.pending.clear();
        for s in self.sessions.drain(..) {
            let _ = s.sandbox.process.stop(0);
        }
        // Saving can take a while on a slow disk: the storage service answers only once every
        // filesystem server has finished. If it fails, the computer is still turned off as
        // asked (as 1.3 did); RockFS's saving survives a power cut, and the log says so.
        // The log's last records, while the system volume is still there.
        if let Some(k) = &mut self.keeper {
            k.save();
        }
        if let Err(e) = self.storage.shutdown() {
            granite::error!("users: saving the volumes failed: {e}");
        }
        let power = self.power.as_ref().ok_or(UsersError::Failed)?;
        let r = if restart { power.restart() } else { power.off() };
        // (Success never answers: the machine has gone.)
        match r {
            Err(CallError::Service(PowerError::NotSupported)) => {
                granite::info!("PrettyBigRock has shut down. You can turn the computer off now.");
                if !restart && let Some(d) = &self.display {
                    let _ = d.halted();
                }
                Err(UsersError::NotSupported)
            }
            Err(e) => {
                granite::error!("users: the power service: {e}");
                Err(UsersError::Failed)
            }
            Ok(()) => Ok(()),
        }
    }
}

/// Reports a failed answer (a caller that has gone is no fault of ours).
fn answered(r: granite::Result<()>) {
    if let Err(e) = r
        && e != granite::Error::PeerGone
    {
        granite::warn!("users: answer failed: {e}");
    }
}

// ------------------------------------------------------------------------------------------
// `pbr.users`, for one session.

struct Calls<'a> {
    s: &'a mut Service,
    session: usize,
    /// Which of the session's capabilities was called.
    access: Access,
}

/// Which of a session's `pbr.users` capabilities a call came through. The desktop's and the
/// Welcome window's can each do less than the session's own, and not the same things. What each
/// may do is checked at the start of every operation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    /// The session's own, which trusted apps hold: everything (administrators' operations
    /// still need an administrator).
    Full,
    /// The desktop's (note 0024, section 6): `whoami`, `settings`, `set`, `power_off`,
    /// `restart` and `ready`.
    Desktop,
    /// The Welcome window's (note 0024, section 6a): `whoami`, `settings`, `set` of `welcome`
    /// only, `volumes`, `setup`, `add_first` and `restart`.
    Welcome,
    /// The file picker's (note 0041): `settings` and `watch_settings` only, which the dispatch
    /// enforces.
    Reader,
    /// The sandbox manager's link to the network service (note 0038, Changes, 18 December):
    /// `network_control` only, which the dispatch enforces.
    NetworkLink,
}

fn to_interface(u: &User) -> users_if::User {
    users_if::User {
        name: u.name.clone(),
        kind: match u.kind {
            Kind::Admin => UserKind::Admin,
            Kind::Standard => UserKind::Standard,
        },
        display: u.display.clone(),
    }
}

fn storage_error(e: CallError<StorageError>) -> UsersError {
    match e {
        CallError::Service(StorageError::NoSuchVolume) => UsersError::NoSuchVolume,
        CallError::Service(StorageError::NotReady) => UsersError::NotReady,
        CallError::Service(StorageError::NotEmpty | StorageError::Unsupported) => {
            UsersError::Unsuitable
        }
        CallError::Service(StorageError::BadArgument) => UsersError::BadName,
        _ => UsersError::Failed,
    }
}

impl Calls<'_> {
    /// Refuses what only the session's own capability may do.
    fn full(&self) -> Result<(), UsersError> {
        if self.access == Access::Full { Ok(()) } else { Err(UsersError::NotAllowed) }
    }

    /// Refuses what only the session's own capability and the Welcome window's may do.
    fn full_or_welcome(&self) -> Result<(), UsersError> {
        match self.access {
            Access::Full | Access::Welcome => Ok(()),
            Access::Desktop | Access::Reader | Access::NetworkLink => Err(UsersError::NotAllowed),
        }
    }

    /// Refuses anyone but an administrator, through the session's own capability.
    fn admin(&self) -> Result<(), UsersError> {
        self.full()?;
        self.is_admin()
    }

    /// Refuses anyone but an administrator, through the session's own capability or the
    /// Welcome window's.
    fn welcome_admin(&self) -> Result<(), UsersError> {
        self.full_or_welcome()?;
        self.is_admin()
    }

    fn is_admin(&self) -> Result<(), UsersError> {
        match self.s.sessions[self.session].user.kind {
            Kind::Admin => Ok(()),
            Kind::Standard => Err(UsersError::NotAllowed),
        }
    }

    /// `add`, or with `first`, `add_first`: the new user's line goes first in `users.txt`.
    fn add(&mut self, user: users_if::User, first: bool) -> Result<(), UsersError> {
        if first {
            self.welcome_admin()?
        } else {
            self.admin()?
        }
        let kind = match user.kind {
            UserKind::Admin => Kind::Admin,
            UserKind::Standard => Kind::Standard,
        };
        let user = User { name: user.name, kind, display: user.display };
        if !user.is_valid() {
            return Err(UsersError::BadName);
        }
        let s = &mut *self.s;
        if s.users.iter().any(|u| u.name == user.name) {
            return Err(UsersError::AlreadyExists);
        }
        if s.users.len() >= users_txt::MAX_USERS {
            return Err(UsersError::TooMany);
        }
        let fail = |e: String| {
            granite::error!("users: adding {}: {e}", user.name);
            UsersError::Failed
        };
        make_home(&s.system.root, &user.name).map_err(fail)?;
        let mut all = s.users.clone();
        if first {
            all.insert(0, user.clone());
        } else {
            all.push(user.clone());
        }
        let text = users_txt::format(&all).ok_or(UsersError::BadName)?;
        // The users file is written last, so a failure part-way leaves no half-made user.
        write_file(&s.system.root, "System/users.txt", text.as_bytes(), true).map_err(fail)?;
        if first {
            already_welcomed(&s.system.root, &user.name);
            granite::info!("users: added {}, who is logged in from the next start.", user.name);
            // The ready-made administrator, asking: they go at the next start if unused.
            let asking = &s.sessions[self.session].user.name;
            if asking == READY_MADE
                && let Err(e) = write_file(&s.system.root, REPLACED, asking.as_bytes(), true)
            {
                granite::warn!("users: noting {asking} as replaced: {e}");
            }
        } else {
            granite::info!("users: added {}.", user.name);
        }
        s.users = all;
        Ok(())
    }

    fn setup(&mut self, volume: u32, name: &str) -> Result<(), UsersError> {
        self.welcome_admin()?;
        if !is_name(name) {
            return Err(UsersError::BadName);
        }
        let s = &mut *self.s;
        if volume == s.system.volume {
            return Err(UsersError::AlreadyExists);
        }
        let list = s.storage.list().map_err(storage_error)?;
        let v = list.iter().find(|v| v.id == volume).ok_or(UsersError::NoSuchVolume)?;
        let id = match v.filesystem {
            storage::Filesystem::RockFs => volume,
            storage::Filesystem::Empty => {
                s.storage.format(volume, NEW_LABEL).map_err(storage_error)?;
                // Formatting a whole disk makes a partition: a new volume on the same disk.
                let (disk, whole) = (v.disk, v.partition == 0);
                let end = time::after_ms(30_000);
                loop {
                    let list = s.storage.list().map_err(storage_error)?;
                    let found = list.iter().find(|n| {
                        n.disk == disk && n.label == NEW_LABEL && (!whole || n.id != volume)
                    });
                    if let Some(n) = found {
                        break n.id;
                    }
                    if time::now() > end {
                        return Err(UsersError::NotReady);
                    }
                    time::sleep_ms(50);
                }
            }
            _ => return Err(UsersError::Unsuitable),
        };
        let root = open_ready(&s.storage, id).map_err(|e| {
            granite::error!("users: setting up volume {id}: {e}");
            UsersError::NotReady
        })?;
        match read_file(&root, "System/users.txt", users_txt::MAX_SIZE) {
            Err(CallError::Service(FileError::NotFound)) => {}
            _ => return Err(UsersError::AlreadyExists),
        }
        set_up(&root, name, name).map_err(|e| {
            granite::error!("users: setting up volume {id}: {e}");
            UsersError::Failed
        })?;
        already_welcomed(&root, name);
        granite::info!(
            "users: volume {id} is set up; it is the system volume from the next start."
        );
        Ok(())
    }
}

impl Calls<'_> {
    /// `pbr.users.settings`: the caller's settings. The ones this version knows come first,
    /// with their defaults if never set, then whatever else the file holds.
    fn own_settings(&self) -> Vec<users_if::Setting> {
        let name = &self.s.sessions[self.session].user.name;
        let set = self.s.read_settings(name);
        let mut list = vec![
            users_if::Setting { key: settings::LAYOUT.into(), value: set.layout().into() },
            users_if::Setting {
                key: settings::TIMEZONE.into(),
                value: set.timezone_value().into(),
            },
        ];
        for (key, value) in set.pairs() {
            if key != settings::LAYOUT && key != settings::TIMEZONE && list.len() < 32 {
                list.push(users_if::Setting { key: key.into(), value: value.into() });
            }
        }
        list
    }

    /// `pbr.users.set`: checks, saves and applies one of the caller's settings.
    fn change_setting(&mut self, key: &str, value: &str) -> Result<(), UsersError> {
        if self.s.shut_down {
            return Err(UsersError::Failed);
        }
        // Only the settings this version knows can be set through here. (Others in the file
        // are kept: a later version may have put them there.)
        // `wallpaper` (note 0040) is checked for its shape only: the desktop knows which
        // wallpapers there are, and shows the default for a name it doesn't know.
        let known = [
            settings::LAYOUT,
            settings::TIMEZONE,
            settings::CLOCKS,
            settings::WELCOME,
            settings::WALLPAPER,
        ];
        if !known.contains(&key) {
            return Err(UsersError::BadSetting);
        }
        // The Welcome window may only say it has been answered.
        if self.access == Access::Welcome && key != settings::WELCOME {
            return Err(UsersError::NotAllowed);
        }
        let name = self.s.sessions[self.session].user.name.clone();
        let mut set = self.s.read_settings(&name);
        // An empty value takes the setting away, back to its default: no extra clocks, UTC,
        // the default wallpaper. Not the layout (the keyboard always has one, chosen from the
        // input service's) nor `welcome` (once answered, it stays answered).
        let removable = [settings::TIMEZONE, settings::CLOCKS, settings::WALLPAPER];
        if value.is_empty() && removable.contains(&key) {
            set.remove(key);
        } else {
            set.set(key, value).map_err(|_| UsersError::BadSetting)?;
        }
        if key == settings::LAYOUT {
            // It must be a layout the input service has, which only it knows.
            let input = self.s.input().ok_or(UsersError::NotReady)?;
            let known = match input.layouts() {
                Ok(l) => l.available.iter().any(|l| l.name == value),
                Err(e) if lost(&e) => {
                    self.s.input_gone();
                    return Err(UsersError::NotReady);
                }
                Err(e) => {
                    granite::warn!("users: asking for the keyboard layouts: {e}");
                    return Err(UsersError::Failed);
                }
            };
            if !known {
                return Err(UsersError::BadSetting);
            }
        }
        // Saved first, applied second: if saving fails nothing has changed.
        let saved = folder(&self.s.system.root, "System/settings").and_then(|()| {
            let path = format!("System/settings/{name}.txt");
            write_file(&self.s.system.root, &path, set.to_text().as_bytes(), true)
        });
        if let Err(e) = saved {
            granite::error!("users: saving {name}'s settings: {e}");
            return Err(UsersError::Failed);
        }
        // A layout applies at once if this is the user at the keyboard; otherwise it waits
        // in the file until they are.
        if key == settings::LAYOUT && self.s.console_user.as_deref() == Some(name.as_str()) {
            self.s.layout_set = false;
            self.s.keep_layout();
        }
        // Every session of this user that watches its settings is told (note 0034).
        let sessions = &self.s.sessions;
        for (number, _, note, bits) in &self.s.settings_watchers {
            if sessions.iter().any(|s| s.number == *number && s.user.name == name) {
                let _ = note.signal(*bits);
            }
        }
        Ok(())
    }
}

impl users_if::Server for Calls<'_> {
    fn update(&mut self, reply: users_if::update::Reply) {
        // Whoever holds this can replace the whole system (with one signed by the keys it
        // trusts), so a standard user, the desktop and the small windows never get it.
        answered(match self.admin().map(|()| look_up(&self.s.parent, "update")) {
            Ok(Some(ep)) => reply.ok(ep),
            Ok(None) => reply.err(UsersError::NotReady),
            Err(e) => reply.err(e),
        });
    }

    fn ready(&mut self, reply: users_if::ready::Reply) {
        let s = &self.s.sessions[self.session];
        let at_screen = self.s.console_user.as_ref() == Some(&s.user.name);
        // The desktop when there is one, else the shell on the console's terminal.
        let theirs = match self.access {
            Access::Desktop => self.s.display.is_some(),
            Access::Full => self.s.console.is_some(),
            Access::Welcome | Access::Reader | Access::NetworkLink => false,
        };
        if !at_screen || !theirs {
            return answered(reply.err(UsersError::NotAllowed));
        }
        answered(reply.ok());
        self.s.front(true);
    }

    fn network_control(&mut self, reply: users_if::network_control::Reply) {
        // Only the sandbox manager's link: `pbr.network.control` makes grants of the network,
        // so a trusted app holding the session's own capability must not get it.
        if self.access != Access::NetworkLink {
            answered(reply.err(UsersError::NotAllowed));
            return;
        }
        answered(match look_up(&self.s.parent, "network") {
            Some(ep) => {
                self.s.give_network_secret(&ep);
                reply.ok(ep)
            }
            None => reply.err(UsersError::NotReady),
        });
    }

    fn settings(&mut self, reply: users_if::settings::Reply) {
        answered(reply.ok(&self.own_settings()));
    }

    fn set(&mut self, key: String, value: String, reply: users_if::set::Reply) {
        answered(match self.change_setting(&key, &value) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn whoami(&mut self, reply: users_if::whoami::Reply) {
        answered(reply.ok(&to_interface(&self.s.sessions[self.session].user)));
    }

    fn list(&mut self, reply: users_if::list::Reply) {
        answered(match self.admin() {
            Ok(()) => {
                let all: Vec<users_if::User> = self.s.users.iter().map(to_interface).collect();
                reply.ok(&all)
            }
            Err(e) => reply.err(e),
        });
    }

    fn setup(&mut self, volume: u32, name: String, reply: users_if::setup::Reply) {
        answered(match Calls::setup(self, volume, &name) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn add(&mut self, user: users_if::User, reply: users_if::add::Reply) {
        answered(match Calls::add(self, user, false) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn add_first(&mut self, user: users_if::User, reply: users_if::add_first::Reply) {
        answered(match Calls::add(self, user, true) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn watch_system(
        &mut self,
        note: Notification,
        bits: u64,
        reply: users_if::watch_system::Reply,
    ) {
        let number = self.s.sessions[self.session].number;
        let w = &mut self.s.system_watchers;
        w.retain(|w| w.0 != number);
        if w.len() >= MAX_SYSTEM_WATCHERS {
            w.remove(0);
        }
        w.push((number, note, bits));
        answered(reply.ok())
    }

    fn watch_settings(
        &mut self,
        note: Notification,
        bits: u64,
        reply: users_if::watch_settings::Reply,
    ) {
        // The session's own capability, the desktop's and the picker's, as `settings`; not
        // Welcome's.
        if self.access == Access::Welcome {
            return answered(reply.err(UsersError::NotAllowed));
        }
        // It replaces the watch made through the same kind of capability in this session: an
        // app that has ended can't be told apart from one still running, so a newer watch of
        // its kind is the only way an old one goes before the session does.
        let (number, access) = (self.s.sessions[self.session].number, self.access);
        let w = &mut self.s.settings_watchers;
        w.retain(|w| !(w.0 == number && w.1 == access));
        if w.len() >= MAX_SETTINGS_WATCHERS {
            w.remove(0);
        }
        w.push((number, access, note, bits));
        answered(reply.ok())
    }

    fn system(&mut self, reply: users_if::system::Reply) {
        answered(reply.ok(self.s.system.state))
    }

    fn volumes(&mut self, reply: users_if::volumes::Reply) {
        let r = self.welcome_admin().and_then(|()| self.s.storage.list().map_err(storage_error));
        answered(match r {
            Ok(list) => {
                let out: Vec<users_if::VolumeInfo> = list.iter().map(volume_info).collect();
                reply.ok(&out)
            }
            Err(e) => reply.err(e),
        });
    }

    fn format(&mut self, volume: u32, label: String, reply: users_if::format::Reply) {
        let r = self
            .admin()
            .and_then(|()| self.s.storage.format(volume, &label).map_err(storage_error));
        answered(match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn check(&mut self, volume: u32, repair: bool, reply: users_if::check::Reply) {
        let id = if volume == 0 { self.s.system.volume } else { volume };
        let r = self.admin().and_then(|()| {
            // A volume in memory without a system volume (`owner`'s) is RockFS too, and can be
            // checked like any other.
            self.s.storage.check(id, repair).map_err(|e| match e {
                CallError::Service(StorageError::Unsupported) => UsersError::NotSupported,
                e => storage_error(e),
            })
        });
        answered(match r {
            Ok(c) => reply.ok(&c.report, c.problems),
            Err(e) => reply.err(e),
        });
    }

    fn power_off(&mut self, reply: users_if::power_off::Reply) {
        let who = self.s.sessions[self.session].user.name.clone();
        let r = match self.access {
            Access::Welcome | Access::Reader | Access::NetworkLink => Err(UsersError::NotAllowed),
            Access::Full | Access::Desktop => self.s.power(&who, false),
        };
        answered(match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn restart(&mut self, reply: users_if::restart::Reply) {
        let who = self.s.sessions[self.session].user.name.clone();
        answered(match self.s.power(&who, true) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn shutdown(&mut self, reply: users_if::shutdown::Reply) {
        // Saving every volume can take a while on a slow disk: the storage service answers
        // only once every filesystem server has finished.
        let r = self.admin().and_then(|()| {
            granite::info!(
                "users: {} asked to shut down; saving every volume.",
                self.s.sessions[self.session].user.name
            );
            self.s.shut_down = true;
            self.s.storage.shutdown().map_err(storage_error)
        });
        answered(match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }
}

/// A volume, in `pbr.users`'s copy of `pbr.storage`'s types.
fn volume_info(v: &storage::VolumeInfo) -> users_if::VolumeInfo {
    use users_if::{Filesystem as F, VolumeState as S};
    users_if::VolumeInfo {
        id: v.id,
        disk: v.disk,
        partition: v.partition,
        filesystem: match v.filesystem {
            storage::Filesystem::RockFs => F::RockFs,
            storage::Filesystem::Fat32 => F::Fat32,
            storage::Filesystem::Empty => F::Empty,
            _ => F::Unknown,
        },
        state: match v.state {
            VolumeState::Ready => S::Ready,
            VolumeState::Starting => S::Starting,
            VolumeState::Unsupported => S::Unsupported,
            VolumeState::Damaged => S::Damaged,
            // Gone, and anything newer than this program: it can't be used.
            _ => S::Failed,
        },
        label: v.label.clone(),
        size: v.size,
        read_only: v.access != storage::Access::Writable,
        in_memory: v.in_memory,
    }
}

impl Service {
    /// Gives the network service (`pbr.network.control`, through `ep`) the machine's secret for
    /// its stable IPv6 addresses (RFC 7217; note 0038, section 3), so that they are the same
    /// from one start to the next: the one in `System/network/secret`, or, the first time, a
    /// new one from the kernel's random numbers (note 0036), saved there. Without a system
    /// volume there is nowhere to keep it, and the service keeps the random one it started with.
    fn give_network_secret(&self, ep: &Endpoint) {
        if self.system.in_memory {
            return;
        }
        let root = &self.system.root;
        let secret = match read_file(root, NETWORK_SECRET, SECRET_LEN) {
            Ok(bytes) if bytes.len() == SECRET_LEN => bytes,
            other => {
                // Missing (the first start) or damaged: a new one. (Addresses made from the old
                // one change once; nothing else depends on it.)
                if !matches!(other, Err(CallError::Service(FileError::NotFound))) {
                    granite::warn!("users: the network secret was unreadable; making a new one.");
                }
                let mut fresh = alloc::vec![0u8; SECRET_LEN];
                granite::random::fill(&mut fresh);
                let saved = folder(root, "System/network")
                    .and_then(|()| write_file(root, NETWORK_SECRET, &fresh, true));
                if let Err(e) = saved {
                    granite::warn!("users: saving the network secret: {e}");
                    return;
                }
                fresh
            }
        };
        let mut array = [0u8; SECRET_LEN];
        array.copy_from_slice(&secret);
        let Ok(dup) = ep.0.duplicate(rights::SEND) else { return };
        let mut control = net_control::Client::new(Endpoint(dup));
        control.set_timeout_ms(CHECK_TIMEOUT_MS);
        if let Err(e) = control.set_secret(&array) {
            granite::warn!("users: giving the network service its secret: {e}");
        }
    }
}

// ------------------------------------------------------------------------------------------
// `pbr.sysinfo`: facts about the computer, for About and Terminal (note 0026, section 3).

/// `pbr.sysinfo`, answering one call for a session: `all`, an administrator's, which sees
/// every volume.
struct Facts<'a> {
    s: &'a mut Service,
    all: bool,
}

impl sysinfo_if::Server for Facts<'_> {
    fn version(&mut self, reply: sysinfo_if::version::Reply) {
        let (name, version) = (pbr_manifest::SYSTEM_NAME, pbr_manifest::VERSION);
        answered(reply.ok(name, version, pbr_manifest::DEVELOPMENT))
    }

    fn memory(&mut self, reply: sysinfo_if::memory::Reply) {
        // The root program knows: every service's budget is taken from its own.
        answered(match self.s.parent.memory() {
            Ok(m) => reply.ok(m.total, m.available),
            Err(_) => reply.err(SysinfoError::NotReady),
        })
    }

    fn screens(&mut self, reply: sysinfo_if::screens::Reply) {
        let Some(d) = &self.s.display else {
            // Text mode: no display server, so no screens to describe.
            return answered(reply.ok(&[]));
        };
        answered(match d.screens() {
            Ok(list) => {
                let screens: Vec<sysinfo_if::ScreenSummary> = list
                    .into_iter()
                    .map(|s| sysinfo_if::ScreenSummary {
                        connector: s.connector,
                        width: s.width,
                        height: s.height,
                        scale: s.scale,
                    })
                    .collect();
                reply.ok(&screens)
            }
            Err(_) => reply.err(SysinfoError::NotReady),
        })
    }

    fn volumes(&mut self, reply: sysinfo_if::volumes::Reply) {
        let s = &mut *self.s;
        let Ok(list) = s.storage.list() else {
            return answered(reply.err(SysinfoError::NotReady));
        };
        let mut out = Vec::new();
        let (all, system) = (self.all, s.system.volume);
        for v in list.iter().filter(|v| all || v.id == system) {
            // How full it is, from its filesystem server, if it is being served. (A server
            // that doesn't answer in time leaves it at 0 rather than holding everyone up.)
            let mut free = 0;
            if v.state == VolumeState::Ready
                && let Ok(root) = s.storage.open(v.id)
            {
                let mut root = file::Client::new(Endpoint(root));
                root.set_timeout_ms(CHECK_TIMEOUT_MS);
                if let Ok(space) = root.space() {
                    free = space.free;
                }
            }
            out.push(sysinfo_if::VolumeInfo {
                label: v.label.clone(),
                filesystem: String::from(match v.filesystem {
                    storage::Filesystem::RockFs => "RockFS",
                    storage::Filesystem::Fat32 => "FAT32",
                    storage::Filesystem::Empty => "empty",
                    _ => "unknown",
                }),
                size: v.size,
                free,
                read_only: v.access != storage::Access::Writable,
                in_memory: v.in_memory,
                system: v.id == s.system.volume,
            });
        }
        answered(reply.ok(&out))
    }

    fn network(&mut self, reply: sysinfo_if::network::Reply) {
        // Looked up afresh each time (it is asked for rarely), so a network service that has
        // restarted is found again.
        let Some(ep) = look_up(&self.s.parent, "network") else {
            return answered(reply.err(SysinfoError::NotReady));
        };
        let mut control = net_control::Client::new(ep);
        control.set_timeout_ms(CHECK_TIMEOUT_MS);
        let Ok(st) = control.status() else {
            return answered(reply.err(SysinfoError::NotReady));
        };
        let address = |a: net_control::Address| sysinfo_if::Address {
            v6: a.v6,
            bytes: a.bytes,
            scope: a.scope,
        };
        let cards: Vec<sysinfo_if::NetworkCard> = st
            .cards
            .into_iter()
            .map(|c| sysinfo_if::NetworkCard {
                model: c.model,
                mac: c.mac,
                up: c.up,
                megabits: c.megabits,
            })
            .collect();
        let addresses: Vec<sysinfo_if::NetworkAddress> = st
            .addresses
            .into_iter()
            .map(|a| sysinfo_if::NetworkAddress {
                card: a.card,
                address: address(a.address),
                prefix_len: a.prefix_len,
                tentative: a.tentative,
                deprecated: a.deprecated,
                temporary: a.temporary,
            })
            .collect();
        let routes: Vec<sysinfo_if::Route> = st
            .routes
            .into_iter()
            .map(|r| sysinfo_if::Route {
                card: r.card,
                destination: address(r.destination),
                prefix_len: r.prefix_len,
                direct: r.direct,
                router: address(r.router),
            })
            .collect();
        let dns: Vec<sysinfo_if::Address> = st.dns.into_iter().map(address).collect();
        answered(reply.ok(&cards, &addresses, &routes, &dns))
    }
}

// ------------------------------------------------------------------------------------------
// `pbr.users.debug`, for the self-test.

impl debug_if::Server for Service {
    fn session(&mut self, name: String, reply: debug_if::session::Reply) {
        let Some(user) = self.users.iter().find(|u| u.name == name).cloned() else {
            return answered(reply.err(DebugError::NoSuchUser));
        };
        let i = match self.sessions.iter().position(|s| s.user.name == name) {
            Some(i) => i,
            None => match self.start_session(&user, History::new()) {
                Ok(i) => i,
                Err(e) => {
                    granite::error!("users: can't start {name}'s session: {e}");
                    return answered(reply.err(DebugError::Failed));
                }
            },
        };
        let s = &self.sessions[i];
        let users = self.endpoint.mint(SESSION_BASE + u64::from(s.number), CLIENT);
        let sandbox = s.test_minter.as_ref().map(|m| m.mint(SANDBOX_TRUSTED, CLIENT));
        answered(match (users, sandbox) {
            (Ok(u), Some(Ok(b))) => reply.ok(OutCap::Cap(u.0), OutCap::Cap(b.0)),
            _ => reply.err(DebugError::Failed),
        });
    }

    fn sandbox(
        &mut self,
        name: String,
        kind: debug_if::SandboxKind,
        reply: debug_if::sandbox::Reply,
    ) {
        let Some(s) = self.sessions.iter().find(|s| s.user.name == name) else {
            return answered(reply.err(DebugError::NoSuchUser));
        };
        let kind = match kind {
            debug_if::SandboxKind::Trusted => 1,
            debug_if::SandboxKind::Desktop => 2,
            debug_if::SandboxKind::Viewer => 3,
            debug_if::SandboxKind::Picker => 4,
        };
        // Each with a badge of its own (the top bit of its number says it is a test's), so the
        // sandbox manager counts each as a separate caller.
        self.next_test_badge += 1;
        let badge = (kind << SANDBOX_KIND_SHIFT) | (1 << 31) | u64::from(self.next_test_badge);
        let cap = s.test_minter.as_ref().map(|m| m.mint(badge, CLIENT));
        answered(match cap {
            Some(Ok(c)) => reply.ok(OutCap::Cap(c.0)),
            _ => reply.err(DebugError::Failed),
        });
    }

    fn system(&mut self, reply: debug_if::system::Reply) {
        answered(reply.ok(self.system.volume, self.system.in_memory));
    }

    fn sysinfo(&mut self, name: String, reply: debug_if::sysinfo::Reply) {
        let Some(s) = self.sessions.iter().find(|s| s.user.name == name) else {
            return answered(reply.err(DebugError::NoSuchUser));
        };
        let badge = SESSION_BASE + u64::from(s.number);
        answered(match self.endpoint.mint(badge | SYSINFO, CLIENT) {
            Ok(c) => reply.ok(OutCap::Cap(c.0)),
            Err(_) => reply.err(DebugError::Failed),
        })
    }

    fn welcome(&mut self, name: String, reply: debug_if::welcome::Reply) {
        let Some(s) = self.sessions.iter().find(|s| s.user.name == name) else {
            return answered(reply.err(DebugError::NoSuchUser));
        };
        let badge = SESSION_BASE + u64::from(s.number);
        answered(match self.endpoint.mint(badge | WELCOME, CLIENT) {
            Ok(c) => reply.ok(OutCap::Cap(c.0)),
            Err(_) => reply.err(DebugError::Failed),
        })
    }
}
