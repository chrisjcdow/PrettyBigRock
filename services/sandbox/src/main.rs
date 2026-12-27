// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! A session's sandbox manager (docs/design/0017-users-sandbox-manager-and-manifests.md,
//! sections 5 to 7, and docs/design/0024-the-session-desktop.md, sections 3, 4, 6 and 9): it
//! launches the session's apps, each with only what it is granted, and can take back what it
//! gave.
//!
//! The users service starts one for each session, with the session's file tree (note 0014,
//! section 8): the user's home at `/Home`, their rules file at `/System/rules.txt` (read only),
//! and, for an administrator, every volume under `/Volumes`. That tree, the session's display
//! (or terminal) and its `pbr.users` are everything this program holds, so whatever goes wrong
//! in it, it can't give an app anything of another user's: it never had it.
//!
//! A capability is the right to use something, held by the kernel on a program's behalf
//! (note 0006). Launching an app, in note 0017's order:
//! 1. its manifest, `apps/NAME.app` in the start-up archive, says what it asks for;
//! 2. the user's rules, read afresh at every launch, cut that down (`pbr_manifest::decide`);
//!    a file or folder the user chose is added;
//! 3. for each grant, this program asks the filesystem for a new capability derived from the
//!    session's, with just the rights granted: one for this app alone, so revoking it touches
//!    no other app;
//! 4. those capabilities make up the app's file tree, at the session's paths;
//! 5. the app's process is created *tied* to this one (it ends when this does; note 0013) and
//!    started, with whatever else it is granted at its start-up roles (note 0024, section 10):
//!    a window capability, `pbr.sandbox`, `pbr.users`, the terminal;
//! 6. this program keeps each grant's capability. The app was given a copy of it, and
//!    everything the app opens through that copy is derived from it in turn, so revoking the
//!    kept capability (note 0013) takes back the grant and everything opened through it.
//!
//! **Windows** (note 0024, section 2). In a desktop session the users service gives this
//! program the session's display capability (`pbr.display.session`). For each app granted
//! `windows` it makes a copy of it and asks the display server, through the copy, for the app's
//! window capability: the display server derives that from the capability the request came
//! through, so revoking the copy takes exactly that app's windows. If the display server goes,
//! every app with windows is stopped (their windows went with it); the users service then
//! starts the session afresh with the new display server's session.
//!
//! **Its own folder** (note 0024, section 4). An app granted `data` gets
//! `/Home/Apps/APP`, made the first time.
//!
//! **The app kept running** (note 0018, section 6; note 0024, section 6). A desktop session
//! starts the desktop, `apps/desktop`; a session with the console's terminal starts the shell,
//! `apps/shell`. Either is launched like any other app, from its manifest, and started again
//! when it ends, with the restart policy every supervisor uses (`lib/supervise`), unless what
//! it needs (the display, the terminal) has gone.
//!
//! **Who may do what** (note 0024, section 9). It serves `pbr.sandbox` through capabilities
//! badged with what their holder may do: a badge is a number a service stamps on each
//! capability it hands out (note 0008), so it knows who is calling. The badge's top byte is the
//! kind of holder ([`badge`]), the rest the app's number. Each app's badge is *watched*: the
//! kernel says when every capability carrying it has gone, and the launches that app prepared
//! go with it.
//!
//! **The file picker** (note 0025, section 1). A desktop session also keeps `apps/picker`
//! running. This program makes the picker's endpoint and gives the picker its receiving end;
//! each app granted `picker` gets a capability to it whose badge is the app's number, minted
//! *watched*, so the picker knows which app is asking and hears when it has gone. The picker's
//! own `pbr.sandbox` capability may only `grant` (and ask `details`, for the app's title): when
//! the user chooses a file, the picker opens it and hands it here, and this program keeps the
//! capability, records the grant as `Chosen`, and gives the app one derived from it. So a
//! chosen file is in `grants` and `revoke` takes it back, like a grant at launch.
//!
//! **Records per grant** (note 0026, section 4). Each capability this program keeps for a grant
//! is made with `pbr.file`'s `limit`, not `reduce`: whatever the app opens through it can hold
//! at most 4096 of the filesystem server's records (16384 for each entry of a trusted app's
//! tree), so one app can't fill a volume's records and stop every other program opening files.
//!
//! **Never held up.** This program answers one request at a time, so it must never wait for
//! something it doesn't control. The only such waits are asking a chosen capability's server
//! about it (`choose`, `grant`): that happens on a helper thread, with a 2-second limit, and the
//! request is answered when it finishes (a reply capability can be kept and answered later,
//! note 0008), while other requests are answered meanwhile.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use granite::endpoint::{Endpoint, Event};
use granite::handle::Handle;
use granite::interface::{CallError, OutCap};
use granite::lock::Lock;
use granite::memory::Memory;
use granite::notification::Notification;
use granite::process::{self, Process, Spawn, SpawnError, State, role};
use granite::sys::{self, perm, rights};
use granite::thread::{JoinHandle, Thread};
use granite::time;
use pbr_archive::Archive;
use pbr_files::{Error as FilesError, FileRights as FsRights, Files, NodeKind, READ};
use pbr_interfaces::pbr_display_session as display;
use pbr_interfaces::pbr_file as file;
use pbr_interfaces::pbr_network as network;
use pbr_interfaces::pbr_network_control as network_control;
use pbr_interfaces::pbr_sandbox::{
    self as sandbox, AppDetails, AppInfo, AppServices, Available, FileRights, Grant, GrantReason,
    Kinds, NetworkLevel, Opener, SandboxError,
};
use pbr_interfaces::pbr_terminal as terminal;
use pbr_interfaces::pbr_users::{self as users, UsersError};
use pbr_manifest::app::App;
use pbr_manifest::rules::Rules;
use pbr_manifest::{Reason, Refused, decide, is_name};
use pbr_supervise::{Decision, History};

granite::main!(main);

/// The start-up roles of what the users service gives this program besides its endpoint
/// (`role::OWN`): the session's `pbr.users`; the console's terminal, if this session owns it;
/// the session's display, in a desktop session; the `pbr.users` capability for the desktop,
/// which can do less; the one for the Welcome window, which can do other things (note 0024,
/// section 6a); and the file picker's, which can only read the user's settings (note 0041).
/// `services/users` uses the same numbers.
const USERS: u32 = 1001;
const TERMINAL: u32 = 1002;
const DISPLAY: u32 = 1003;
const DESKTOP_USERS: u32 = 1006;
/// `pbr.sysinfo` (note 0026, section 3), for the system apps that ask for it.
const SYSINFO: u32 = 1007;
const WELCOME_USERS: u32 = 1008;
const READER_USERS: u32 = 1009;
/// `pbr.network.control` (note 0038, section 5): asks the network service for each app's grant.
const NETWORK: u32 = 1010;
/// The `pbr.users` capability that may only call `network_control`: how this program finds the
/// network service again after it restarted (note 0038, Changes, 18 December).
const NETWORK_LINK: u32 = 1011;

/// The roles an app finds what it is granted at (note 0024, section 10).
const APP_SANDBOX: u32 = 1000;
const APP_USERS: u32 = 1001;
const APP_TERMINAL: u32 = 1002;
const APP_WINDOW: u32 = 1003;
const APP_PICKER: u32 = 1004;
const APP_SYSINFO: u32 = 1005;
const APP_NETWORK: u32 = 1006;
/// The `pbr.sandbox` capability, badged [`badge::NETWORK_AGAIN`], with which an app granted the
/// network asks for it again after the network service restarted.
const APP_NETWORK_AGAIN: u32 = 1007;
/// What `revoke` is given to take an app's network back: no path in a tree, since those start
/// with `/`.
const NETWORK_PATH: &str = "network";

/// The badges on `pbr.sandbox` capabilities: the kind of holder in the top byte, the app's
/// number below. The users service mints some itself for the self-test: their number is 0, or
/// has the top bit set ([`badge::TEST`]), so each is a caller of its own.
mod badge {
    /// Set in the number of the self-test's capabilities: never an app's.
    pub const TEST: u32 = 1 << 31;
    /// Trusted apps: the shell, Terminal, Files. Everything but `grant`.
    pub const TRUSTED: u64 = 1;
    /// The desktop: launching, `list`, `details`, `stop`, `apps`.
    pub const DESKTOP: u64 = 2;
    /// The permissions viewer (`sandbox view`): `list`, `details`, `grants`, `revoke`, `stop`.
    pub const VIEWER: u64 = 3;
    /// The file picker: `grant`, and `details` for the title of the app asking (note 0025).
    pub const PICKER: u64 = 4;
    /// The screenshot tool (note 0040, section 4): it may hand the picture it saved to an app
    /// that opens files, and nothing else. `openers` to find one; `prepare` of an app that opens
    /// something, whose only argument is the file's path; `choose` (derived from a file it
    /// holds, so never more than it has); `start` only once that one file is chosen; `cancel`.
    pub const OPENER: u64 = 5;
    /// An app granted the network: `network_again`, and nothing else (note 0038, Changes, 18
    /// December). Every app granted the network gets one, besides any other kind it has.
    pub const NETWORK_AGAIN: u64 = 6;

    pub const fn make(kind: u64, app: u32) -> u64 {
        (kind << 56) | app as u64
    }
    pub const fn kind(b: u64) -> u64 {
        b >> 56
    }
    pub const fn app(b: u64) -> u32 {
        (b & 0xFFFF_FFFF) as u32
    }
}

/// `pbr.sandbox`'s operation numbers, for checking who may call which.
mod op {
    pub const PREPARE: u32 = 1;
    pub const CHOOSE: u32 = 2;
    pub const START: u32 = 3;
    pub const LIST: u32 = 4;
    pub const GRANTS: u32 = 5;
    pub const REVOKE: u32 = 6;
    pub const STOP: u32 = 7;
    pub const CANCEL: u32 = 8;
    pub const DETAILS: u32 = 9;
    pub const GRANT: u32 = 10;
    pub const APPS: u32 = 11;
    pub const OPENERS: u32 = 12;
    pub const BRING_FORWARD_OPEN: u32 = 13;
    pub const KINDS: u32 = 14;
    pub const NETWORK: u32 = 15;
    pub const NETWORK_AGAIN: u32 = 16;
}

/// Whether a holder of `kind` may call operation `op` (note 0024, section 9).
fn allowed(kind: u64, op: u32) -> bool {
    use op::*;
    match kind {
        // (`network_again` is asked through the app's own capability for it, below.)
        badge::TRUSTED => !matches!(op, GRANT | NETWORK_AGAIN),
        badge::DESKTOP => {
            matches!(op, PREPARE | CHOOSE | START | CANCEL | LIST | DETAILS | STOP | APPS)
        }
        badge::VIEWER => matches!(op, LIST | DETAILS | GRANTS | NETWORK | REVOKE | STOP),
        badge::PICKER => matches!(op, GRANT | DETAILS | BRING_FORWARD_OPEN),
        badge::OPENER => matches!(op, OPENERS | KINDS | PREPARE | CHOOSE | START | CANCEL),
        badge::NETWORK_AGAIN => op == NETWORK_AGAIN,
        _ => false,
    }
}

/// The apps kept running on the session's terminal or display.
const SHELL: &str = "shell";
const DESKTOP: &str = "desktop";
const PICKER: &str = "picker";
/// The permissions viewer (note 0025, section 4), which the desktop launches.
const VIEWER: &str = "permissions";
/// The system apps the desktop boot's runner drives, which describe their windows in test
/// boots (note 0026, section 6): the picker, the viewer, the apps of stage 9 and Welcome.
const DESCRIBED: &[&str] = &[
    PICKER,
    VIEWER,
    "calculator",
    "snake",
    "paint",
    "about",
    "notepad",
    "files",
    "terminal",
    "welcome",
];
/// The "caller" of the launches this program makes itself (the shell's, the desktop's). Badge
/// 0 is never on a capability anyone is given, so no client can use these launches.
const ITSELF: u64 = 0;
/// How long to wait for the console when checking that the terminal still works, and for the
/// display server's answers.
const TERMINAL_CHECK_MS: u64 = 5_000;
const DISPLAY_MS: u64 = 10_000;
/// How long to wait for the network service's answers, for the users service's to
/// `network_control`, and for an app's old grant to say it is still alive.
const NETWORK_MS: u64 = 5_000;
const NETWORK_LINK_MS: u64 = 5_000;
const NETWORK_ALIVE_MS: u64 = 1_000;

/// How many launches can be prepared at once by one caller and in all, how many chosen
/// capabilities can be being checked at once for one caller and in all, and how many apps can
/// run.
const MAX_LAUNCHES_EACH: usize = 4;
const MAX_LAUNCHES: usize = 16;
const MAX_CHECKING_EACH: usize = 4;
const MAX_CHECKING: usize = 16;
const MAX_APPS: usize = 32;
/// The most a program can be given as arguments (note 0009).
const MAX_ARGS: usize = 3072;
/// Where the user's rules are in the session's tree.
const RULES: &str = "/System/rules.txt";
/// Where apps' own folders are (note 0024, section 4).
const APPS_FOLDER: &str = "/Home/Apps";
/// Apps run at the priority of ordinary programs.
const APP_PRIORITY: u8 = 1;
/// How long a chosen capability's server has to say what it is (and make the app's copy). A
/// slow disk can keep its server busy for seconds while it finishes writing, and only the
/// helper thread waits, so this is generous, but shorter than the picker waits for its grant
/// (10 seconds), so that the picker hears why.
const CHOSEN_TIMEOUT_MS: u64 = 8_000;
/// An answer slower than this is worth a line in the log.
const SLOW_CHECK_MS: u64 = 500;
/// Each grant's share of its filesystem server's records (note 0026, section 4): an app's place
/// or chosen file, and each entry of a trusted app's tree.
const RECORDS: u32 = 4096;
const TRUSTED_RECORDS: u32 = 16384;
/// A capability that can be passed on: what clients are given.
const CLIENT: u32 = rights::SEND | rights::TRANSFER | rights::DUPLICATE;

/// The bits of [`Sandbox::signals`] besides the apps' (which use bits 0 to 31): a chosen
/// capability has been checked; the display server has gone.
const CHECKED: u64 = 1 << 62;
const DISPLAY_GONE: u64 = 1 << 61;
/// The network service has gone (a receiver watch on its `pbr.network.control`).
const NETWORK_GONE: u64 = 1 << 60;
/// How soon to ask the users service for the network service again after it went, the first
/// time and at most (the wait doubles in between): the supervisor can't say when a restarted
/// service is ready, so this is asked until it is.
const NETWORK_RETRY_FIRST_MS: u64 = 250;
const NETWORK_RETRY_MOST_MS: u64 = 8_000;

/// One thing an app holds (or will): where it is in its tree, and the capability it comes from.
struct Held {
    /// Its path in the app's tree (and the session's).
    path: String,
    /// Folder or file.
    folder: bool,
    /// `pbr.file` rights.
    rights: u32,
    reason: GrantReason,
    /// The capability this program keeps. Before the launch starts, a grant from the session's
    /// tree has none yet (it is made in `start`, step 3); a chosen one already has its own.
    cap: Option<Handle>,
}

/// What a launch gives besides files, decided from the manifest.
#[derive(Clone, Copy)]
struct Extras {
    trusted: bool,
    terminal: bool,
    windows: bool,
    system: bool,
    desktop: bool,
    viewer: bool,
    picker: bool,
    sysinfo: bool,
    /// `users welcome`.
    welcome: bool,
    /// `screenshot` (note 0040, section 4): the display server marks its window client with
    /// `Capture`.
    screenshot: bool,
    /// Its own folder: whether, and why.
    data: Option<GrantReason>,
    /// The network (note 0038, section 5): how much of it, and why.
    network: Option<(pbr_manifest::Network, GrantReason)>,
}

/// Something the user chose for an app (`choose`): its path in the app's tree, whether it is a
/// folder, and the rights the app reaches it with. Kept whether it became a grant of its own or
/// was already covered by one, so that opening the same file again can be recognised.
#[derive(Clone, PartialEq, Eq)]
struct Chosen {
    path: String,
    folder: bool,
    rights: u32,
}

/// A launch being prepared.
struct Launch {
    id: u32,
    /// Who prepared it (their badge): only they can add to it, start it or cancel it.
    caller: u64,
    name: String,
    title: String,
    budget: u64,
    args: String,
    extras: Extras,
    /// The ports it may listen on, with the network.
    listen: Vec<u16>,
    /// Everything it will hold, in order.
    grants: Vec<Held>,
    /// What the user chose for it.
    chosen: Vec<Chosen>,
}

/// A running app.
struct Running {
    id: u32,
    name: String,
    title: String,
    /// The arguments it was launched with (besides its manifest's).
    args: String,
    /// What the user chose for it when it was launched.
    chosen: Vec<Chosen>,
    extras: Extras,
    services: AppServices,
    /// When it was started (monotonic nanoseconds).
    started: u64,
    /// Its bit in [`Sandbox::signals`].
    bit: u32,
    process: Process,
    /// Its main thread: kept so the thread capability lives as long as the record.
    _thread: Thread,
    grants: Vec<Held>,
    /// The copy of the session's display capability its window capability was asked for
    /// through: revoking it takes the app's windows.
    windows: Option<Handle>,
    /// Its grant of the network, as the network service gave it, and the grant's number there
    /// (for its count of sockets): the app has a copy, so revoking this takes the app's network
    /// and every socket it opened (note 0038, section 5). `None` while there is no network
    /// service to grant it, or after it was taken back: `extras.network` says which (it is
    /// cleared when the network is taken back).
    network: Option<(Handle, u64)>,
    /// The ports it may listen on, with the network.
    listen: Vec<u16>,
    /// Which of the apps this program keeps running it is (the shell, the desktop, the
    /// picker), if any.
    kept: Option<&'static str>,
}

/// A capability being checked on a helper thread: `choose`'s for a launch, or `grant`'s for a
/// running app.
struct Checking {
    job: u32,
    /// Who asked (their badge), for [`MAX_CHECKING_EACH`].
    caller: u64,
    path: String,
    to: CheckFor,
    thread: Option<JoinHandle>,
}

/// Who a check is for, and how to answer.
enum CheckFor {
    Choose {
        caller: u64,
        launch: u32,
        reply: sandbox::choose::Reply,
    },
    /// `covered`: what the app already holds covers the path, so the answer is opened through
    /// that and nothing is recorded.
    Grant {
        app: u32,
        covered: bool,
        reply: sandbox::grant::Reply,
    },
}

/// What a helper thread found: whether it is a folder, its rights, and the capability made
/// from it (the one to keep, for a new grant; the app's own, when it was covered), or `None`
/// for one the main thread is to open in the session's tree ([`Sandbox::open_in_session`]).
type Checked = (u32, Option<(bool, u32, Option<Handle>)>);

/// The app this program keeps running, and when it is due to be started again.
struct Kept {
    name: &'static str,
    history: History,
    due: Option<u64>,
}

struct Sandbox {
    /// Whose session this is, for messages.
    user: String,
    /// A test boot (`describe` among its arguments): the system apps the desktop boot's runner
    /// drives ([`DESCRIBED`]) are told to describe their windows.
    describe: bool,
    /// The endpoint it serves, with every right (so it can mint badges).
    endpoint: Endpoint,
    /// The session's `pbr.users`, for trusted apps, and the one for the desktop.
    users: Option<Endpoint>,
    desktop_users: Option<Endpoint>,
    /// The `pbr.users` for apps granted `users welcome`.
    welcome_users: Option<Endpoint>,
    /// The `pbr.users` that can only read the user's settings, for the file picker.
    reader_users: Option<Endpoint>,
    /// `pbr.sysinfo`, for apps granted `sysinfo`.
    sysinfo: Option<Endpoint>,
    /// `pbr.network.control`, for apps granted the network: `None` while the network service
    /// isn't running.
    network: Option<network_control::Client>,
    /// The users service's `network_control`, to find the network service again.
    network_link: Option<users::Client>,
    /// When to ask for it next, after it went (milliseconds, monotonic), and the wait after
    /// that.
    network_due: Option<u64>,
    network_wait: u64,
    /// The console's terminal, if this session owns it.
    terminal: Option<terminal::Client>,
    /// The session's display, in a desktop session, while the display server is there.
    display: Option<Handle>,
    /// The file picker's endpoint, in a desktop session, with every right: the picker gets
    /// its receiving end, apps capabilities minted from it.
    picker: Option<Endpoint>,
    /// The apps it keeps running: the shell; or the desktop and the picker.
    kept: Vec<Kept>,
    /// The start-up archive, mapped for good.
    archive: Archive<'static>,
    /// The session's tree.
    files: Files,
    /// Signalled when an app ends (with the app's bit), when a chosen capability has been
    /// checked, and when the display server goes; bound to the endpoint, so a receive returns
    /// its bits.
    signals: Notification,
    launches: Vec<Launch>,
    apps: Vec<Running>,
    checking: Vec<Checking>,
    /// What the helper threads have found, waiting for the main thread.
    checked: Arc<Lock<Vec<Checked>>>,
    next_launch: u32,
    next_app: u32,
    next_job: u32,
}

fn main(mut start: granite::Start) -> i32 {
    match run(&mut start) {
        Ok(()) => 0,
        Err(e) => {
            granite::error!("sandbox: {e}");
            1
        }
    }
}

fn run(start: &mut granite::Start) -> Result<(), String> {
    let user = String::from(start.args().split_whitespace().next().unwrap_or("?"));
    let describe = start.args().split_whitespace().skip(1).any(|a| a == "describe");
    let endpoint = Endpoint(start.take(role::OWN).ok_or("started without an endpoint to serve")?);
    let users = start.take(USERS).map(Endpoint);
    let desktop_users = start.take(DESKTOP_USERS).map(Endpoint);
    let welcome_users = start.take(WELCOME_USERS).map(Endpoint);
    let reader_users = start.take(READER_USERS).map(Endpoint);
    let sysinfo = start.take(SYSINFO).map(Endpoint);
    let network = start.take(NETWORK);
    let network_link = start.take(NETWORK_LINK).map(|h| {
        let mut c = users::Client::new(Endpoint(h));
        c.set_timeout_ms(NETWORK_LINK_MS);
        c
    });
    let terminal = start.take(TERMINAL).map(|h| {
        let mut c = terminal::Client::new(Endpoint(h));
        c.set_timeout_ms(TERMINAL_CHECK_MS);
        c
    });
    let display = start.take(DISPLAY);
    let archive = start.take(role::ARCHIVE).ok_or("started without the start-up archive")?;
    let mapping =
        Memory(archive).map(perm::READ).map_err(|e| format!("can't map the archive: {e}"))?;
    let len = mapping.len() as usize;
    let at = mapping.leak();
    // SAFETY: the mapping is readable for `len` bytes, nothing writes to it, and `leak` keeps it
    // mapped for the rest of this process's life, so a `'static` slice of it stays valid.
    let bytes: &'static [u8] = unsafe { core::slice::from_raw_parts(at as *const u8, len) };
    let archive = Archive::parse(bytes).map_err(|e| format!("the archive is damaged: {e}"))?;
    let files = Files::from_start(start);
    let signals = Notification::create().map_err(|e| format!("a notification: {e}"))?;
    endpoint.bind(&signals).map_err(|e| format!("binding a notification: {e}"))?;
    // Told when the display server goes (a receiver watch, note 0019): its windows have gone.
    if let Some(d) = &display {
        let ep = Endpoint(d.duplicate(rights::ALL).map_err(|e| format!("copying: {e}"))?);
        ep.watch_receiver(&signals, DISPLAY_GONE)
            .map_err(|e| format!("watching the display server: {e}"))?;
        // The watch belongs to this copy, which is kept for as long as the process runs.
        core::mem::forget(ep);
    }
    let network = network.and_then(|h| network_client(h, &signals));
    // In a desktop session the desktop and the picker are kept running; with the terminal, the
    // shell.
    let names: &[&'static str] = if display.is_some() {
        &[DESKTOP, PICKER]
    } else if terminal.is_some() {
        &[SHELL]
    } else {
        &[]
    };
    let kept = names
        .iter()
        .map(|&name| Kept { name, history: History::new(), due: Some(now_ms()) })
        .collect();
    let picker = match display {
        Some(_) => Some(Endpoint::create().map_err(|e| format!("the picker's endpoint: {e}"))?),
        None => None,
    };
    let mut s = Sandbox {
        user,
        describe,
        endpoint,
        users,
        desktop_users,
        welcome_users,
        reader_users,
        sysinfo,
        network,
        network_link,
        network_due: None,
        network_wait: NETWORK_RETRY_FIRST_MS,
        terminal,
        display,
        picker,
        kept,
        archive,
        files,
        signals,
        launches: Vec::new(),
        apps: Vec::new(),
        checking: Vec::new(),
        checked: Arc::new(Lock::new(Vec::new())),
        next_launch: 1,
        next_app: 1,
        next_job: 1,
    };
    granite::info!(
        "sandbox ({}): the session holds {} entries{}.",
        s.user,
        s.files.entries().len(),
        if s.display.is_some() { " and the display" } else { "" }
    );
    serve(&mut s);
    Ok(())
}

/// Answers requests for ever.
fn serve(s: &mut Sandbox) {
    let ep = match s.endpoint.0.duplicate(rights::ALL) {
        Ok(h) => Endpoint(h),
        Err(e) => {
            granite::error!("sandbox ({}): can't copy its endpoint: {e}", s.user);
            return;
        }
    };
    let mut buffer = vec![0u8; 8192];
    loop {
        s.start_kept_if_due();
        if s.network_due.is_some_and(|t| t <= now_ms()) {
            s.find_network();
        }
        let wake = s
            .kept
            .iter()
            .filter_map(|k| k.due)
            .chain(s.network_due)
            .min()
            .map_or(time::FOREVER, |t| time::after_ms(t.saturating_sub(now_ms())));
        match ep.receive(&mut buffer, wake) {
            Ok(Event::Call(msg, reply)) => {
                // Who is calling, and may they call this operation? A badge of a kind this
                // program doesn't hand out, or of an app that has ended, isn't served at all.
                let b = msg.badge;
                let app = badge::app(b);
                let known =
                    app == 0 || app & badge::TEST != 0 || s.apps.iter().any(|a| a.id == app);
                let unknown = if known && badge::kind(b) != 0 {
                    sandbox::dispatch(s, msg, &buffer, reply)
                } else {
                    Some((msg, reply))
                };
                if let Some((_, reply)) = unknown {
                    granite::interface::unknown(reply);
                }
            }
            Ok(Event::Signal(bits)) => {
                if bits & CHECKED != 0 {
                    s.finish_checks();
                }
                if bits & DISPLAY_GONE != 0 {
                    s.display_gone();
                }
                if bits & NETWORK_GONE != 0 {
                    s.network_gone();
                }
                s.ended(bits & !(CHECKED | DISPLAY_GONE | NETWORK_GONE));
            }
            // Every capability carrying a badge this program watches has gone: that app (or
            // test) can't start what it prepared.
            Ok(Event::Gone(b)) => s.launches.retain(|l| l.caller != b),
            Err(granite::Error::TimedOut) => {}
            Err(e) => {
                granite::warn!("sandbox ({}): receive failed: {e}", s.user);
                time::sleep_ms(10);
            }
        }
    }
}

fn now_ms() -> u64 {
    time::now() / 1_000_000
}

/// `pbr.network.control` from its capability `h`, watched: [`NETWORK_GONE`] is signalled on
/// `signals` when the network service goes (a receiver watch, note 0019). `None` if it can't be
/// watched, which would leave it stale after a restart.
fn network_client(h: Handle, signals: &Notification) -> Option<network_control::Client> {
    let mut c = network_control::Client::new(Endpoint(h));
    // The watch belongs to the client's own capability, so both go when the client is dropped.
    // Nothing of a network service that has ended may be held longer than that: it would keep
    // the service's whole budget from being given back (note 0006, section 9).
    if let Err(e) = c.endpoint().watch_receiver(signals, NETWORK_GONE) {
        granite::warn!("sandbox: watching the network service: {e}");
        return None;
    }
    c.set_timeout_ms(NETWORK_MS);
    Some(c)
}

/// Whether a call failed because the service it went to has gone.
fn gone<E>(e: &CallError<E>) -> bool {
    matches!(
        e,
        CallError::Call(
            granite::Error::PeerGone | granite::Error::Revoked | granite::Error::BadHandle
        )
    )
}

/// Reports a failed answer (a caller that has gone is no fault of ours).
fn answered(r: granite::Result<()>) {
    if let Err(e) = r
        && e != granite::Error::PeerGone
    {
        granite::warn!("sandbox: answer failed: {e}");
    }
}

/// Whether `inner` is inside the folder at `outer` (both tidy absolute paths).
/// Whether an app holding `grants` reaches the chosen file at its path with at least its
/// rights: through a grant of that file, or of a folder it is in.
fn holds(grants: &[Held], file: &Chosen) -> bool {
    grants.iter().any(|g| {
        (g.path == file.path || (g.folder && inside(&g.path, &file.path)))
            && g.rights & file.rights == file.rights
    })
}

fn inside(outer: &str, inner: &str) -> bool {
    if outer == "/" {
        return inner != "/";
    }
    inner.len() > outer.len() && inner.starts_with(outer) && inner.as_bytes()[outer.len()] == b'/'
}

fn reason(r: Reason) -> GrantReason {
    match r {
        Reason::Manifest => GrantReason::Manifest,
        Reason::Rule => GrantReason::Rule,
    }
}

/// `pbr.file` rights for what a manifest or rule says.
fn fs_rights(r: pbr_manifest::Rights) -> u32 {
    match r {
        pbr_manifest::Rights::Read => FsRights::READ.0,
        pbr_manifest::Rights::ReadWrite => FsRights::READ.0 | FsRights::WRITE.0,
    }
}

/// Runs on a helper thread: asks a chosen capability's server what it is, and, if `derive`,
/// for a capability of this program's own with `want` rights (or all it has, for `None`) and
/// its share of records, both within [`CHOSEN_TIMEOUT_MS`]. A server that doesn't answer as a
/// filesystem does, or a capability without the rights wanted, gives `None`.
///
/// Without `derive` the capability is only checked: the caller (a trusted app, or the picker)
/// reaches the session's whole tree, so what it chose is opened there by path instead
/// ([`Sandbox::open_in_session`]). The app's capability then depends on the session's, not the
/// caller's: taking back what the picker or Files holds doesn't take back what was chosen
/// through them, and what an app opens counts only against its own share (note 0025,
/// section 1).
fn check_chosen(
    node: Endpoint,
    want: Option<u32>,
    derive: bool,
) -> Option<(bool, u32, Option<Handle>)> {
    let started = now_ms();
    let end = started + CHOSEN_TIMEOUT_MS;
    let mut node = file::Client::new(node);
    node.set_timeout_ms(CHOSEN_TIMEOUT_MS);
    // (Said in the log: the caller is told only `BadCapability`, whatever the reason.)
    let info = node.info();
    let took = now_ms() - started;
    if let Err(e) = &info {
        granite::warn!("sandbox: a chosen capability didn't say what it is after {took} ms: {e}");
    } else if took > SLOW_CHECK_MS {
        granite::warn!("sandbox: a chosen capability took {took} ms to say what it is.");
    }
    let info = info.ok()?;
    let folder = info.kind == NodeKind::Folder;
    let has = info.rights.0 & (FsRights::READ.0 | FsRights::WRITE.0);
    let rights = want.unwrap_or(has);
    if has & rights != rights {
        return None;
    }
    if !derive {
        return Some((folder, rights, None));
    }
    // Step 3 for a chosen file: a capability of its own, derived from the one the caller
    // passed, so revoking it later takes back only this app's, with the app's share of the
    // filesystem server's records (note 0026, section 4).
    node.set_timeout_ms(end.saturating_sub(now_ms()).max(1));
    let own = node.limit(file::FileRights(rights), RECORDS).ok()?;
    Some((folder, rights, Some(own.into_endpoint().0)))
}

/// Runs on a helper thread, for a `grant` that something the app holds already covers: opens
/// `rest` (empty for the same file or folder) through `held` with `rights`, within
/// [`CHOSEN_TIMEOUT_MS`]. What it gives is derived from the app's own grant, so it goes when
/// that does, and it counts against that grant's share of records.
fn open_through(held: Endpoint, rest: &str, rights: u32) -> Option<(bool, u32, Option<Handle>)> {
    let mut node = file::Client::new(held);
    node.set_timeout_ms(CHOSEN_TIMEOUT_MS);
    let (node, folder) = if rest.is_empty() {
        let folder = node.info().ok()?.kind == NodeKind::Folder;
        (node.reduce(file::FileRights(rights)).ok()?, folder)
    } else {
        let opened = node.open(rest, file::FileRights(rights)).ok()?;
        (opened.node, opened.info.kind == NodeKind::Folder)
    };
    Some((folder, rights, Some(node.into_endpoint().0)))
}

impl CheckFor {
    /// Answers with an error.
    fn fail(self, e: SandboxError) {
        answered(match self {
            CheckFor::Choose { reply, .. } => reply.err(e),
            CheckFor::Grant { reply, .. } => reply.err(e),
        })
    }
}

impl Sandbox {
    /// The user's rules, read afresh. No rules file means no rules; one that can't be read or
    /// is malformed is an error (and the launch is refused: see `lib/manifest`'s rules).
    fn rules(&self) -> Result<Rules, String> {
        let f = match self.files.open(RULES, READ) {
            Ok(f) => f,
            Err(FilesError::NotFound | FilesError::File(file::FileError::NotFound)) => {
                return Ok(Rules::none());
            }
            Err(e) => return Err(format!("can't be opened: {e}")),
        };
        let size = f.info().map_err(|e| format!("can't be read: {e}"))?.size;
        if size > pbr_manifest::rules::MAX_SIZE as u64 {
            return Err(format!("is {size} bytes, more than a rules file may be"));
        }
        let text = f.read_all().map_err(|e| format!("can't be read: {e}"))?;
        Rules::parse_at(&text).map_err(|(e, line)| match line {
            0 => format!("is malformed: {e:?}"),
            n => format!("is malformed on line {n}: {e:?}"),
        })
    }

    /// App `name`'s manifest, parsed, if it is in the start-up archive with its program.
    fn manifest(&self, name: &str) -> Result<App, SandboxError> {
        if !is_name(name) {
            return Err(SandboxError::NoSuchApp);
        }
        // (A manifest without its program can still be found to be broken.)
        let program = self.archive.find(&format!("apps/{name}"));
        let Some(text) = self.archive.find(&format!("apps/{name}.app")) else {
            if program.is_some() {
                granite::warn!("sandbox ({}): {name} has no manifest.", self.user);
                return Err(SandboxError::BadManifest);
            }
            return Err(SandboxError::NoSuchApp);
        };
        let app = App::parse(text.data).map_err(|e| {
            granite::warn!("sandbox ({}): {name}'s manifest is malformed: {e:?}", self.user);
            SandboxError::BadManifest
        })?;
        if program.is_none() {
            return Err(SandboxError::NoSuchApp);
        }
        Ok(app)
    }

    fn prepare(&mut self, caller: u64, name: &str, args: &str) -> Result<u32, SandboxError> {
        // The limits (note 0024, section 9): a few for each caller, and not many in all, so
        // that no caller can keep the others (or this program's own launches) from launching.
        let theirs = self.launches.iter().filter(|l| l.caller == caller).count();
        if theirs >= MAX_LAUNCHES_EACH || self.launches.len() >= MAX_LAUNCHES {
            return Err(SandboxError::TooMany);
        }
        // The desktop and the picker are this program's to start, kept running for the
        // session: nobody else may start another (a second desktop, or a picker no app asks).
        if caller != ITSELF && (name == DESKTOP || name == PICKER) {
            return Err(SandboxError::NotAllowed);
        }
        // 1. The manifest.
        let app = self.manifest(name)?;
        // An opener may only start an app that opens files, as a window, with nothing but the
        // file it chooses (its path, the argument such an app is given; checked at `start`):
        // never a background or hidden program.
        if badge::kind(caller) == badge::OPENER
            && (args.is_empty() || app.opens.is_empty() || !app.windows || app.hidden)
        {
            return Err(SandboxError::NotAllowed);
        }
        // 2. What it gets. Every app in the start-up archive is a system app.
        let rules = self.rules().map_err(|e| {
            granite::error!(
                "sandbox ({}): the rules file {e}, so nothing is launched until it is fixed.",
                self.user
            );
            SandboxError::BadRules
        })?;
        let d = decide(name, &app, &rules, true).map_err(|Refused::SystemOnly| {
            granite::warn!("sandbox ({}): {name} asks for what only system apps may.", self.user);
            SandboxError::BadManifest
        })?;
        let mut grants = Vec::new();
        if d.trusted {
            // The session's whole tree, each entry with the rights the session has for it.
            for (path, folder) in self.files.entries() {
                let rights = self
                    .files
                    .info(&path)
                    .map_err(|e| {
                        granite::error!("sandbox ({}): {path}: {e}", self.user);
                        SandboxError::Failed
                    })?
                    .rights;
                let reason = GrantReason::Trusted;
                grants.push(Held { path, folder, rights: rights.0, reason, cap: None });
            }
        } else {
            for g in &d.places {
                grants.push(Held {
                    path: g.place.path(),
                    folder: true,
                    rights: fs_rights(g.rights),
                    reason: reason(g.reason),
                    cap: None,
                });
            }
        }
        // Its own folder (a trusted app reaches it through `/Home` anyway: it is made, but
        // not added).
        if let Some((rights, why)) = d.data
            && !d.trusted
        {
            grants.push(Held {
                path: format!("{APPS_FOLDER}/{name}"),
                folder: true,
                rights: fs_rights(rights),
                reason: reason(why),
                cap: None,
            });
        }
        let mut args = match (app.args.is_empty(), args.is_empty()) {
            (_, true) => app.args.clone(),
            (true, false) => String::from(args),
            (false, false) => format!("{} {args}", app.args),
        };
        if self.describe && DESCRIBED.contains(&name) {
            args =
                if args.is_empty() { String::from("describe") } else { format!("{args} describe") };
        }
        if args.len() > MAX_ARGS {
            return Err(SandboxError::TooMany);
        }
        let id = self.next_launch;
        self.next_launch += 1;
        self.launches.push(Launch {
            id,
            caller,
            name: String::from(name),
            title: app.title.clone(),
            budget: app.budget,
            args,
            extras: Extras {
                trusted: d.trusted,
                terminal: d.terminal,
                windows: d.windows,
                system: d.system,
                desktop: d.desktop,
                viewer: d.sandbox_view,
                picker: d.picker,
                sysinfo: d.sysinfo,
                welcome: d.users_welcome,
                screenshot: d.screenshot,
                data: d.data.map(|(_, why)| reason(why)),
                network: d.network.map(|(level, why)| (level, reason(why))),
            },
            listen: d.listen.clone(),
            grants,
            chosen: Vec::new(),
        });
        Ok(id)
    }

    fn launch(&mut self, caller: u64, id: u32) -> Result<&mut Launch, SandboxError> {
        self.launches
            .iter_mut()
            .find(|l| l.id == id && l.caller == caller)
            .ok_or(SandboxError::NotFound)
    }

    /// Adds what the user chose (note 0017, section 6): checks what can be checked at once, and
    /// hands the capability to a helper thread to ask its server what it is. The answer is
    /// given when that finishes ([`Sandbox::finish_checks`]).
    fn choose(
        &mut self,
        caller: u64,
        id: u32,
        path: String,
        node: Endpoint,
        reply: sandbox::choose::Reply,
    ) {
        let early = (|| {
            self.launch(caller, id)?;
            // A tidy absolute path, as everywhere in a tree: what normalising leaves unchanged.
            if pbr_filetree::normalize("/", &path).as_deref() != Ok(path.as_str()) || path == "/" {
                return Err(SandboxError::BadPath);
            }
            if !self.room_to_check(caller) {
                return Err(SandboxError::TooMany);
            }
            Ok(())
        })();
        if let Err(e) = early {
            return answered(reply.err(e));
        }
        // (The desktop holds no files: what it passes is the only thing to derive from.)
        let derive = badge::kind(caller) != badge::TRUSTED;
        self.check(caller, path, CheckFor::Choose { caller, launch: id, reply }, move || {
            check_chosen(node, None, derive)
        });
    }

    /// Whether `caller` may have one more capability checked: a few for each caller, and not
    /// many in all, as for launches, so that one caller passing capabilities whose servers
    /// never answer can't keep the others (the picker's grants among them) waiting.
    fn room_to_check(&self, caller: u64) -> bool {
        let theirs = self.checking.iter().filter(|c| c.caller == caller).count();
        theirs < MAX_CHECKING_EACH && self.checking.len() < MAX_CHECKING
    }

    /// Runs `work` on a helper thread for `caller`; when it signals, [`Sandbox::finish_checks`]
    /// answers.
    fn check(
        &mut self,
        caller: u64,
        path: String,
        to: CheckFor,
        work: impl FnOnce() -> Option<(bool, u32, Option<Handle>)> + Send + 'static,
    ) {
        let job = self.next_job;
        self.next_job += 1;
        let found = self.checked.clone();
        let signals = match self.signals.0.duplicate(rights::ALL) {
            Ok(h) => Notification(h),
            Err(_) => return to.fail(SandboxError::Failed),
        };
        // A *closure* (`move || …`) is a function made on the spot that takes what it uses
        // with it: here the capability and the shared list, owned by the new thread.
        let thread = granite::thread::spawn(move || {
            let result = work();
            found.lock().push((job, result));
            let _ = signals.signal(CHECKED);
        });
        match thread {
            Ok(t) => self.checking.push(Checking { job, caller, path, to, thread: Some(t) }),
            Err(e) => {
                granite::error!("sandbox ({}): a helper thread: {e}", self.user);
                to.fail(SandboxError::NoMemory);
            }
        }
    }

    /// Answers the `choose` and `grant` requests whose capabilities have been checked.
    fn finish_checks(&mut self) {
        let done: Vec<Checked> = core::mem::take(&mut *self.checked.lock());
        for (job, result) in done {
            let Some(at) = self.checking.iter().position(|c| c.job == job) else { continue };
            let mut c = self.checking.remove(at);
            // The thread has finished (it signalled after its last step): this only collects it.
            if let Some(t) = c.thread.take() {
                let _ = t.join();
            }
            let result = result.and_then(|(folder, rights, own)| match own {
                Some(own) => Some((folder, rights, own)),
                None => self.open_in_session(&c.path, folder, rights),
            });
            match c.to {
                CheckFor::Choose { caller, launch, reply } => {
                    let answer = match result {
                        Some((folder, rights, own)) => {
                            self.add_chosen(caller, launch, &c.path, folder, rights, own)
                        }
                        None => Err(SandboxError::BadCapability),
                    };
                    answered(match answer {
                        Ok(()) => reply.ok(),
                        Err(e) => reply.err(e),
                    });
                }
                CheckFor::Grant { app, covered, reply } => {
                    let answer = match result {
                        // (Only to an app still running: once it has ended, what was opened
                        // through its grant isn't anyone's to pass on.)
                        Some((_, _, given)) if covered => self.app(app).map(|_| given),
                        Some((folder, rights, own)) => {
                            self.add_granted(app, &c.path, folder, rights, own)
                        }
                        None => Err(SandboxError::BadCapability),
                    };
                    answered(match answer {
                        Ok(cap) => reply.ok(OutCap::Cap(Endpoint(cap))),
                        Err(e) => reply.err(e),
                    });
                }
            }
        }
    }

    /// Gives a running app a file or folder the user chose in the picker (note 0025, section
    /// 1): checked here as far as it can be at once, then on a helper thread (the server must
    /// be asked), and answered by [`Sandbox::finish_checks`].
    fn grant(
        &mut self,
        caller: u64,
        id: u32,
        path: String,
        node: Endpoint,
        rights: u32,
        reply: sandbox::grant::Reply,
    ) {
        let user = self.user.clone();
        let early = (|| {
            if pbr_filetree::normalize("/", &path).as_deref() != Ok(path.as_str()) || path == "/" {
                return Err(SandboxError::BadPath);
            }
            let rw = FsRights::READ.0 | FsRights::WRITE.0;
            if rights & !rw != 0 || rights & FsRights::READ.0 == 0 {
                return Err(SandboxError::BadCapability);
            }
            if !self.room_to_check(caller) {
                return Err(SandboxError::TooMany);
            }
            let app = self.app(id)?;
            // Only an app granted the picker can be given what was chosen in it. (Its manifest's
            // grant, not the service itself: the self-test, with no display, has no picker to
            // hand out, and stands in for it.)
            if !app.extras.picker {
                return Err(SandboxError::NotAllowed);
            }
            // Something it holds already covers the path: the answer comes through that.
            for g in &app.grants {
                let rest = if g.path == path {
                    Some("")
                } else if g.folder && inside(&g.path, &path) {
                    Some(if g.path == "/" { &path[1..] } else { &path[g.path.len() + 1..] })
                } else {
                    None
                };
                if let Some(rest) = rest {
                    if g.rights & rights != rights {
                        return Err(SandboxError::Overlaps);
                    }
                    let held = g.cap.as_ref().ok_or(SandboxError::Failed)?;
                    // (What is opened through a capability is derived from it, with at most its
                    // rights: the copy must be able to pass the answer on.)
                    let held = held.duplicate(CLIENT).map_err(|_| SandboxError::Failed)?;
                    return Ok(Some((Endpoint(held), String::from(rest))));
                }
                // A chosen folder may not contain something the app gets: its tree can't hold
                // one entry inside another (note 0017, Changes).
                if inside(&path, &g.path) || (!g.folder && inside(&g.path, &path)) {
                    return Err(SandboxError::Overlaps);
                }
            }
            if app.grants.len() >= pbr_filetree::MAX_ENTRIES {
                return Err(SandboxError::TooMany);
            }
            Ok(None)
        })();
        match early {
            Err(e) => {
                granite::warn!("sandbox ({user}): not granting {path} to app {id}: {e:?}");
                answered(reply.err(e))
            }
            Ok(Some((held, rest))) => {
                let to = CheckFor::Grant { app: id, covered: true, reply };
                self.check(caller, path, to, move || open_through(held, &rest, rights));
            }
            Ok(None) => {
                // (Only the picker may grant, and it reaches the session's whole tree.)
                let to = CheckFor::Grant { app: id, covered: false, reply };
                self.check(caller, path, to, move || check_chosen(node, Some(rights), false));
            }
        }
    }

    /// A capability of this program's own for `path` in the session's tree, with `rights` and
    /// a chosen file's share of records, for what a trusted app or the picker chose; `None` if
    /// it can't be opened so, or isn't what the caller's capability said it was (a folder, or
    /// not). It is opened on this thread, as the rules file is: the session's servers are the
    /// system's own, not ones a caller chose.
    fn open_in_session(
        &self,
        path: &str,
        folder: bool,
        rights: u32,
    ) -> Option<(bool, u32, Handle)> {
        let open = || {
            let own = self.files.open(path, FsRights(rights))?.limit(FsRights(rights), RECORDS)?;
            let is_folder = own.info()?.kind == NodeKind::Folder;
            Ok::<_, FilesError>((own, is_folder))
        };
        match open() {
            Ok((own, is_folder)) => {
                (is_folder == folder).then(|| (folder, rights, own.into_handle()))
            }
            Err(e) => {
                let why = pbr_files::describe(e);
                granite::warn!(
                    "sandbox ({}): can't open {path}, which was chosen: {why}",
                    self.user
                );
                None
            }
        }
    }

    /// The rest of `grant`, once the chosen capability is known to be a file or folder and
    /// `own` is this program's capability for it: the grant is recorded, and the app is given
    /// a copy, derived from `own`, so that revoking `own` takes it back.
    fn add_granted(
        &mut self,
        id: u32,
        path: &str,
        folder: bool,
        rights: u32,
        own: Handle,
    ) -> Result<Handle, SandboxError> {
        let user = self.user.clone();
        // (The app may have ended, or been given something covering it, meanwhile.)
        let app = self.app(id)?;
        if app
            .grants
            .iter()
            .any(|g| g.path == path || inside(&g.path, path) || inside(path, &g.path))
        {
            return Err(SandboxError::Overlaps);
        }
        if app.grants.len() >= pbr_filetree::MAX_ENTRIES {
            return Err(SandboxError::TooMany);
        }
        let theirs = own.duplicate(CLIENT).map_err(|_| SandboxError::Failed)?;
        granite::info!(
            "sandbox ({user}): {} was given {path} ({}), chosen in the picker.",
            app.name,
            if rights & FsRights::WRITE.0 != 0 { "read and write" } else { "read" }
        );
        app.grants.push(Held {
            path: String::from(path),
            folder,
            rights,
            reason: GrantReason::Chosen,
            cap: Some(own),
        });
        Ok(theirs)
    }

    /// The rest of `choose`, once the chosen capability is known to be a file or folder with
    /// `rights`, and `own` is the app's copy of it.
    fn add_chosen(
        &mut self,
        caller: u64,
        id: u32,
        path: &str,
        folder: bool,
        rights: u32,
        own: Handle,
    ) -> Result<(), SandboxError> {
        // (The launch may have been started or cancelled meanwhile.)
        let launch = self.launch(caller, id)?;
        let noted = Chosen { path: String::from(path), folder, rights };
        for g in &launch.grants {
            if g.path == path || (g.folder && inside(&g.path, path)) {
                // Already reached through something it gets: fine if that gives these rights.
                return if g.rights & rights == rights {
                    launch.chosen.push(noted);
                    Ok(())
                } else {
                    Err(SandboxError::Overlaps)
                };
            }
            if inside(path, &g.path) || (!g.folder && inside(&g.path, path)) {
                return Err(SandboxError::Overlaps);
            }
        }
        if launch.grants.len() >= pbr_filetree::MAX_ENTRIES {
            return Err(SandboxError::TooMany);
        }
        launch.grants.push(Held {
            path: String::from(path),
            folder,
            rights,
            reason: GrantReason::Chosen,
            cap: Some(own),
        });
        launch.chosen.push(noted);
        Ok(())
    }

    fn cancel(&mut self, caller: u64, id: u32) -> Result<(), SandboxError> {
        let at = self
            .launches
            .iter()
            .position(|l| l.id == id && l.caller == caller)
            .ok_or(SandboxError::NotFound)?;
        self.launches.remove(at);
        Ok(())
    }

    /// Makes sure `/Home/Apps/NAME` is there (note 0024, section 4).
    fn make_data_folder(&self, name: &str) -> Result<(), SandboxError> {
        for path in [String::from(APPS_FOLDER), format!("{APPS_FOLDER}/{name}")] {
            let rw = FsRights(FsRights::READ.0 | FsRights::WRITE.0);
            match self.files.create(&path, true, rw) {
                Ok(_) | Err(FilesError::File(file::FileError::AlreadyExists)) => {}
                Err(e) => {
                    granite::warn!("sandbox ({}): making {path}: {e}", self.user);
                    return Err(SandboxError::Failed);
                }
            }
        }
        Ok(())
    }

    /// A window capability for an app, through a copy of the session's display capability
    /// made for it alone: (the app's capability, the copy, to keep).
    fn window_capability(
        &self,
        app: u32,
        title: &str,
        extras: Extras,
        by_user: bool,
    ) -> Option<(Endpoint, Handle)> {
        let session = self.display.as_ref()?;
        let copy = session
            .duplicate(rights::SEND | rights::TRANSFER | rights::DUPLICATE | rights::REVOKE)
            .ok()?;
        let mut client =
            display::Client::new(Endpoint(copy.duplicate(rights::SEND | rights::TRANSFER).ok()?));
        client.set_timeout_ms(DISPLAY_MS);
        let mut flags = 0;
        if extras.system {
            flags |= display::ClientFlags::SYSTEM.0;
        }
        if extras.desktop {
            flags |= display::ClientFlags::DESKTOP.0;
        }
        if extras.trusted {
            flags |= display::ClientFlags::TRUSTED.0;
        }
        if extras.screenshot {
            flags |= display::ClientFlags::CAPTURE.0;
        }
        // Launched by the user just now, so that its first window may take the focus (note
        // 0022, section 4); the apps this program starts itself weren't.
        let launched = if by_user { time::now() } else { 0 };
        match client.client(app, title, display::ClientFlags(flags), launched) {
            Ok(ep) => Some((ep, copy)),
            Err(e) => {
                granite::warn!("sandbox ({}): no window capability for {title}: {e}", self.user);
                None
            }
        }
    }

    /// The user asked again for a file an app already has open (note 0025, Changes): launch
    /// `at` is of an app choosing one file, and a running copy of the same app shows it. Then
    /// that window is brought forward instead of starting a second copy, the launch goes (its
    /// capabilities closed), and the caller is answered with the running app, as if just
    /// started. `None`, and nothing changed, if no running copy shows it.
    ///
    /// What a copy shows is what its windows say (`pbr.window.set_document`), believed only
    /// for a file it holds with at least the rights asked for: an app can't claim a file it
    /// can't open, to catch the user's opens. However it was started (Notepad from the start
    /// menu, then Save as…). A copy that has never said what it shows is judged by what it was
    /// launched with, as before: the same arguments, and the same file chosen.
    fn open_already(&mut self, at: usize) -> Option<(u32, Process)> {
        let launch = &self.launches[at];
        let [file] = launch.chosen.as_slice() else { return None };
        if file.folder {
            return None;
        }
        let file = file.clone();
        let (name, args) = (launch.name.clone(), launch.args.clone());
        let id = self.bring_forward_showing(&name, &file, None, Some(&args))?;
        let app = self.apps.iter().find(|a| a.id == id)?;
        let theirs = app
            .process
            .0
            .duplicate(rights::INSPECT | rights::WATCH | rights::TRANSFER | rights::DUPLICATE)
            .ok()?;
        granite::info!(
            "sandbox ({}): {name} has {} open already (app {id}): brought forward.",
            self.user,
            file.path
        );
        self.launches.remove(at);
        Some((id, Process(theirs)))
    }

    /// Brings forward the window of a running copy of app `name` that shows `file`, other than
    /// app `except`; its number, or `None` if there is none (see [`Sandbox::open_already`] for
    /// what counts). A copy that has never said what it shows counts if it was launched with
    /// the file, and, when `launch_args` is given, with those arguments.
    fn bring_forward_showing(
        &self,
        name: &str,
        file: &Chosen,
        except: Option<u32>,
        launch_args: Option<&str>,
    ) -> Option<u32> {
        let session = self.display.as_ref()?.duplicate(rights::SEND).ok()?;
        let mut client = display::Client::new(Endpoint(session));
        client.set_timeout_ms(DISPLAY_MS);
        for app in &self.apps {
            if app.name != name
                || Some(app.id) == except
                || app.windows.is_none()
                || !holds(&app.grants, file)
            {
                continue;
            }
            // (`Results` is the generated type of a call's several answers, by name.)
            let asked = client.bring_document_forward(app.id, &file.path);
            match asked.map(|r| (r.declared, r.brought)) {
                Ok((true, true)) => return Some(app.id),
                // It says what it shows, and it isn't this.
                Ok((true, false)) => {}
                // It has never said: what it was launched with is all there is to go on.
                Ok((false, _)) => {
                    let launched_with = launch_args.is_none_or(|a| app.args == a)
                        && app.chosen.iter().any(|c| {
                            !c.folder
                                && c.path == file.path
                                && c.rights & file.rights == file.rights
                        });
                    if !launched_with {
                        continue;
                    }
                    match client.bring_forward(app.id) {
                        Ok(()) => return Some(app.id),
                        Err(e) => granite::warn!(
                            "sandbox ({}): {} has {} open but can't be brought forward ({e}).",
                            self.user,
                            app.name,
                            file.path
                        ),
                    }
                }
                // The display server didn't answer in time: asking the other copies would
                // only hold this program up longer.
                Err(e) => {
                    granite::warn!(
                        "sandbox ({}): asking the display server about {}: {e}",
                        self.user,
                        file.path
                    );
                    return None;
                }
            }
        }
        None
    }

    /// `bring_forward_open` (the picker): the user chose `path` to open in app `app`.
    fn bring_forward_open(&self, app: u32, path: &str, rights: u32) -> Result<bool, SandboxError> {
        let asking = self.apps.iter().find(|a| a.id == app).ok_or(SandboxError::NotFound)?;
        let file = Chosen { path: String::from(path), folder: false, rights };
        let Some(id) = self.bring_forward_showing(&asking.name, &file, Some(app), None) else {
            return Ok(false);
        };
        granite::info!(
            "sandbox ({}): {} chose {path} to open in app {app}, but app {id} has it open: \
             brought forward.",
            self.user,
            asking.name
        );
        Ok(true)
    }

    /// Starts a prepared launch: steps 3 to 6.
    fn start(&mut self, caller: u64, id: u32) -> Result<(u32, Process), SandboxError> {
        let at = self
            .launches
            .iter()
            .position(|l| l.id == id && l.caller == caller)
            .ok_or(SandboxError::NotFound)?;
        if badge::kind(caller) == badge::OPENER {
            let l = &self.launches[at];
            // What the opener gave, without the ` describe` a test boot adds (`prepare`). (A
            // path that itself ended so would only be refused: the safe way to be wrong.)
            let given = match self.describe {
                true => l.args.strip_suffix(" describe").unwrap_or(&l.args),
                false => &l.args,
            };
            if l.chosen.len() != 1 || l.chosen[0].path != given {
                return Err(SandboxError::NotAllowed);
            }
        }
        if let Some(open) = self.open_already(at) {
            return Ok(open);
        }
        // Its bit in `signals`, chosen before anything is started: with fewer than
        // `MAX_APPS` running, one is free.
        let bit = (0..MAX_APPS as u32)
            .find(|b| !self.apps.iter().any(|a| a.bit == *b))
            .ok_or(SandboxError::TooMany)?;
        let mut launch = self.launches.remove(at);
        let program = self
            .archive
            .find(&format!("apps/{}", launch.name))
            .ok_or(SandboxError::NoSuchApp)?
            .data;
        let extras = launch.extras;
        if extras.data.is_some() {
            self.make_data_folder(&launch.name)?;
        }

        // 3. A capability for each grant, derived from the session's with the rights granted
        // and the grant's share of records (note 0026, section 4).
        let mut grants = Vec::new();
        for mut g in launch.grants.drain(..) {
            if g.cap.is_none() {
                let share =
                    if g.reason == GrantReason::Trusted { TRUSTED_RECORDS } else { RECORDS };
                let made = self
                    .files
                    .open(&g.path, FsRights(g.rights))
                    .and_then(|f| f.limit(FsRights(g.rights), share));
                match made {
                    Ok(f) => g.cap = Some(f.into_handle()),
                    Err(FilesError::File(file::FileError::NotFound)) => {
                        // A place this user's home doesn't have: nothing to give.
                        granite::warn!(
                            "sandbox ({}): {} asked for {}, which isn't there.",
                            self.user,
                            launch.name,
                            g.path
                        );
                        continue;
                    }
                    Err(e) => {
                        granite::error!("sandbox ({}): {}: {e}", self.user, g.path);
                        return Err(SandboxError::Failed);
                    }
                }
            }
            grants.push(g);
        }

        // 4. Its file tree: each grant at its path.
        let tree: Vec<(&str, u32, bool)> = grants
            .iter()
            .filter_map(|g| g.cap.as_ref().map(|c| (g.path.as_str(), c.raw(), g.folder)))
            .collect();

        // 5. The process, tied to this one (`spawn` also starts it). Besides its tree it gets
        // the kernel log, without the right to take over the screen, and what it is granted
        // at its roles (note 0024, section 10).
        let app_id = self.next_app;
        let mut services = AppServices(0);
        if extras.data.is_some() {
            services.0 |= AppServices::DATA.0;
        }
        let mut keep: Vec<Handle> = Vec::new();
        let mut caps: Vec<process::Grant> = Vec::new();
        if granite::log::handle() != 0 {
            caps.push((role::LOG, granite::log::handle(), granite::log::WRITE_ONLY, false));
        }
        // The picker this program keeps running is told so by its badges and roles: its
        // `pbr.sandbox` may only grant, and it serves the picker's endpoint.
        let is_picker = caller == ITSELF && launch.name == PICKER;
        // `pbr.sandbox`, badged with what this app may do, and watched, so that its launches
        // go when it does.
        let kind = if is_picker {
            Some(badge::PICKER)
        } else if extras.trusted {
            Some(badge::TRUSTED)
        } else if extras.desktop {
            Some(badge::DESKTOP)
        } else if extras.viewer {
            Some(badge::VIEWER)
        } else if extras.screenshot {
            Some(badge::OPENER)
        } else {
            None
        };
        if let Some(kind) = kind {
            let own = self
                .endpoint
                .mint_watched(badge::make(kind, app_id), CLIENT)
                .map_err(|_| SandboxError::Failed)?;
            caps.push((APP_SANDBOX, own.0.raw(), rights::ALL, false));
            keep.push(own.0);
            services.0 |= AppServices::SANDBOX.0;
        }
        // `pbr.users`: all of the session's for a trusted app; the desktop's can only ask who
        // the user is, the settings and the power operations (note 0024, section 6); the
        // Welcome window's what section 6a lists; the picker's only read the settings, for the
        // time zone its times are shown in (note 0041). One app gets at most one of them. (The
        // picker's manifest says `trusted`, but it reads what untrusted apps send, so it never
        // gets the session's own.)
        let users = if is_picker {
            self.reader_users.as_ref()
        } else if extras.trusted {
            self.users.as_ref()
        } else if extras.desktop {
            self.desktop_users.as_ref()
        } else if extras.welcome {
            self.welcome_users.as_ref()
        } else {
            None
        };
        if let Some(u) = users {
            caps.push((APP_USERS, u.0.raw(), CLIENT, false));
            services.0 |= AppServices::USERS.0;
        }
        // The picker: its endpoint's receiving end for the picker itself; for an app granted
        // `picker`, a capability whose badge is the app's number, watched, so that the picker
        // hears when the app has gone (note 0025, section 1).
        if let Some(ep) = &self.picker {
            // Both are given as copies without the right to be copied again, and this program's
            // own go with `keep`, as for `pbr.sandbox` above. (Moving them instead would leave
            // them in this program's table if starting the app failed: the app's badge would
            // then never be seen to have gone.)
            let copyable = rights::TRANSFER | rights::DUPLICATE;
            if is_picker {
                let serve =
                    ep.0.duplicate(rights::RECEIVE | copyable).map_err(|_| SandboxError::Failed)?;
                caps.push((APP_PICKER, serve.raw(), rights::RECEIVE, false));
                keep.push(serve);
            } else if extras.picker {
                let theirs = ep
                    .mint_watched(u64::from(app_id), rights::SEND | copyable)
                    .map_err(|_| SandboxError::Failed)?;
                caps.push((APP_PICKER, theirs.0.raw(), rights::SEND | rights::TRANSFER, false));
                keep.push(theirs.0);
                services.0 |= AppServices::PICKER.0;
            }
        }
        // System information, if it is granted.
        if extras.sysinfo
            && let Some(i) = &self.sysinfo
        {
            caps.push((APP_SYSINFO, i.0.raw(), CLIENT, false));
            services.0 |= AppServices::SYSINFO.0;
        }
        // The terminal, if it is granted and this session has it.
        if extras.terminal
            && let Some(t) = &self.terminal
        {
            caps.push((APP_TERMINAL, t.endpoint().0.raw(), CLIENT, false));
            services.0 |= AppServices::TERMINAL.0;
        }
        // A window capability, if it is granted and this session has the display. It is moved
        // to the app and can't be copied: the display server hears when the app is done with
        // it (note 0022, Changes).
        let mut windows = None;
        if extras.windows
            && let Some((client, copy)) =
                self.window_capability(app_id, &launch.title, extras, caller != ITSELF)
        {
            caps.push((APP_WINDOW, client.0.into_raw(), rights::SEND | rights::TRANSFER, true));
            windows = Some(copy);
            services.0 |= AppServices::WINDOWS.0;
        }
        // The network, if it is granted: the capability to ask for it again (after the network
        // service restarted, or if it wasn't running yet), and, if the service is there, a grant
        // made for this app, kept here, and a copy given to it.
        if extras.network.is_some() {
            let again = self
                .endpoint
                .mint(badge::make(badge::NETWORK_AGAIN, app_id), CLIENT)
                .map_err(|_| SandboxError::Failed)?;
            caps.push((APP_NETWORK_AGAIN, again.0.raw(), rights::ALL, false));
            keep.push(again.0);
        }
        let mut network = None;
        if let Some((level, _)) = extras.network
            && let Some(ctl) = &self.network
        {
            let level = match level {
                pbr_manifest::Network::Local => network_control::Level::Local,
                pbr_manifest::Network::Internet => network_control::Level::Internet,
            };
            match ctl.grant(level, &launch.listen) {
                Ok(g) => {
                    let copy = rights::SEND | rights::TRANSFER | rights::DUPLICATE;
                    caps.push((APP_NETWORK, g.network.0.raw(), copy, false));
                    network = Some((g.network.0, g.grant));
                    services.0 |= AppServices::NETWORK.0;
                }
                Err(e) => granite::warn!(
                    "sandbox ({}): no network for {}: the network service said {e}",
                    self.user,
                    launch.name
                ),
            }
        }
        let spawned = process::spawn(&Spawn {
            name: &launch.name,
            program,
            budget: launch.budget,
            priority: APP_PRIORITY,
            caps: &caps,
            log: false,
            args: &launch.args,
            tied: true,
            file_tree: &tree,
        })
        .map_err(|e| {
            granite::error!("sandbox ({}): can't start {}: {e}", self.user, launch.name);
            if let Some(w) = &windows {
                let _ = w.revoke();
            }
            match e {
                SpawnError::System(sys::Error::OutOfMemory) => SandboxError::NoMemory,
                _ => SandboxError::Failed,
            }
        })?;
        // (The copies given to it are its own now; ours of its badge must go, or the badge
        // would never be seen to have gone.)
        drop(keep);

        // 6. The record, and a watch for when it ends. Past this point an app that can't be
        // recorded is stopped: one running without a record could be neither stopped nor
        // have anything taken back, and its grants' capabilities, closed with the launch,
        // would leave its copies working.
        let unrecorded = |why: &str| {
            granite::error!("sandbox ({}): {} {why}; it is stopped.", self.user, launch.name);
            if let Some(w) = &windows {
                let _ = w.revoke();
            }
            let _ = spawned.process.stop(0);
            SandboxError::Failed
        };
        if spawned.process.watch(&self.signals, 1 << bit).is_err() {
            return Err(unrecorded("can't be watched"));
        }
        // What the caller gets: the process, which it can watch and ask about, not stop.
        let theirs = spawned
            .process
            .0
            .duplicate(rights::INSPECT | rights::WATCH | rights::TRANSFER | rights::DUPLICATE)
            .map_err(|_| unrecorded("can't be passed to its caller"))?;
        self.next_app += 1;
        granite::info!(
            "sandbox ({}): started {} as app {app_id}{}, holding {} entries{}.",
            self.user,
            launch.name,
            if extras.trusted { " (trusted)" } else { "" },
            grants.len(),
            if windows.is_some() { " and windows" } else { "" }
        );
        let kept = match caller {
            ITSELF => self.kept.iter().find(|k| k.name == launch.name).map(|k| k.name),
            _ => None,
        };
        self.apps.push(Running {
            id: app_id,
            name: launch.name,
            title: launch.title,
            args: launch.args,
            chosen: launch.chosen,
            extras,
            services,
            started: time::now(),
            bit,
            process: spawned.process,
            _thread: spawned.thread,
            grants,
            windows,
            network,
            listen: launch.listen,
            kept,
        });
        Ok((app_id, Process(theirs)))
    }

    fn app(&mut self, id: u32) -> Result<&mut Running, SandboxError> {
        self.apps.iter_mut().find(|a| a.id == id).ok_or(SandboxError::NotFound)
    }

    /// Takes back one grant: revoking the kept capability takes the app's copy and everything
    /// it opened through it (note 0013); then the kept one is closed too.
    fn revoke(&mut self, id: u32, path: &str) -> Result<(), SandboxError> {
        let user = self.user.clone();
        let app = self.app(id)?;
        // `network` is the app's grant of the network (no path in a tree is: they start with
        // `/`). Revoking it closes every socket the app has open (note 0038, section 5).
        if path == NETWORK_PATH {
            // Taken back for good: `network_again` refuses from now on. (With no grant kept,
            // because the network service isn't running, there is nothing more to revoke.)
            app.extras.network.take().ok_or(SandboxError::NotFound)?;
            app.services.0 &= !AppServices::NETWORK.0;
            let Some((cap, _)) = app.network.take() else {
                granite::info!("sandbox ({user}): took the network back from {}.", app.name);
                return Ok(());
            };
            if let Err(e) = cap.revoke() {
                granite::warn!("sandbox ({user}): revoking {}'s network: {e}", app.name);
                return Err(SandboxError::Failed);
            }
            app.services.0 &= !AppServices::NETWORK.0;
            granite::info!("sandbox ({user}): took the network back from {}.", app.name);
            return Ok(());
        }
        let at = app.grants.iter().position(|g| g.path == path).ok_or(SandboxError::NotFound)?;
        let g = app.grants.remove(at);
        if let Some(cap) = g.cap
            && let Err(e) = cap.revoke()
        {
            granite::warn!("sandbox ({user}): revoking {path}: {e}");
            return Err(SandboxError::Failed);
        }
        granite::info!("sandbox ({user}): took {path} back from {}.", app.name);
        Ok(())
    }

    fn stop(&mut self, id: u32) -> Result<(), SandboxError> {
        let at = self.apps.iter().position(|a| a.id == id).ok_or(SandboxError::NotFound)?;
        let app = self.apps.remove(at);
        // Its windows go at once, even before its threads have stopped, and so do its
        // connections.
        if let Some(w) = &app.windows {
            let _ = w.revoke();
        }
        if let Some((n, _)) = &app.network {
            let _ = n.revoke();
        }
        let _ = app.process.stop(0);
        granite::info!("sandbox ({}): stopped {}.", self.user, app.name);
        if let Some(name) = app.kept {
            self.kept_ended(name);
        }
        Ok(())
    }

    /// An app this program keeps running has ended: it is started again, with the restart
    /// policy, while what it needs is still there.
    fn kept_ended(&mut self, name: &str) {
        let user = &self.user;
        let Some(k) = self.kept.iter_mut().find(|k| k.name == name) else { return };
        match k.history.crashed(now_ms()) {
            Decision::Restart { delay_ms } => k.due = Some(now_ms() + delay_ms),
            Decision::GiveUp => {
                k.due = None;
                granite::error!(
                    "sandbox ({user}): the {} ended too often; it is left stopped.",
                    k.name
                );
            }
        }
    }

    /// Starts the shell, the desktop or the picker, if that is due.
    fn start_kept_if_due(&mut self) {
        let now = now_ms();
        let Some(k) = self.kept.iter_mut().find(|k| k.due.is_some_and(|t| t <= now)) else {
            return;
        };
        k.due = None;
        let name = k.name;
        if name == SHELL {
            let Some(t) = &self.terminal else { return };
            // A terminal that has gone stays gone: the users service starts this session again
            // with the new console's.
            if let Err(e) = t.size()
                && matches!(
                    e,
                    CallError::Call(
                        granite::Error::PeerGone
                            | granite::Error::Revoked
                            | granite::Error::BadHandle
                    )
                )
            {
                granite::warn!("sandbox ({}): the terminal has gone.", self.user);
                self.terminal = None;
                return;
            }
        } else if self.display.is_none() {
            return;
        }
        if let Some(k) = self.kept.iter_mut().find(|k| k.name == name) {
            k.history.started(now_ms());
        }
        let started = self.prepare(ITSELF, name, "").and_then(|id| self.start(ITSELF, id));
        if let Err(e) = started {
            granite::error!("sandbox ({}): can't start the {name}: {e:?}", self.user);
            self.kept_ended(name);
        }
    }

    /// The display server has gone, and every window with it: the apps that had windows are
    /// stopped, and the desktop isn't started again (the users service starts this session
    /// afresh with the new display server's session; note 0022, section 11).
    fn display_gone(&mut self) {
        if self.display.take().is_none() {
            return;
        }
        granite::warn!("sandbox ({}): the display server has gone.", self.user);
        let windowed: Vec<u32> = self
            .apps
            .iter()
            .filter(|a| a.services.0 & AppServices::WINDOWS.0 != 0)
            .map(|a| a.id)
            .collect();
        for id in windowed {
            let _ = self.stop(id);
        }
    }

    /// The network service has gone. Every grant it made went with it, so they are dropped:
    /// the new service numbers its grants afresh, and an old number would name someone else's.
    /// The apps keep running (their connections are lost, as when a cable is pulled) and ask
    /// for the network again with `network_again`. Meanwhile the new service is looked for.
    fn network_gone(&mut self) {
        if self.network.take().is_none() {
            return;
        }
        granite::warn!("sandbox ({}): the network service has gone.", self.user);
        for a in &mut self.apps {
            // Revoked, not only dropped: the app's own copy goes too. An app that isn't using the
            // network just now would otherwise hold on to it, and with it the dead service's
            // whole budget. To the app both look the same: the service has gone, ask again.
            if let Some((cap, _)) = a.network.take()
                && let Err(e) = cap.revoke()
            {
                granite::warn!("sandbox ({}): revoking {}'s old network: {e}", self.user, a.name);
            }
        }
        self.network_wait = NETWORK_RETRY_FIRST_MS;
        self.network_due = Some(now_ms());
    }

    /// Asks the users service for the network service, once. Answers whether it is found.
    fn ask_network(&mut self) -> bool {
        if self.network.is_some() {
            return true;
        }
        let Some(link) = &self.network_link else { return false };
        match link.network_control() {
            Ok(h) => {
                self.network = network_client(h.0, &self.signals);
                if self.network.is_some() {
                    granite::info!("sandbox ({}): found the network service again.", self.user);
                }
                self.network.is_some()
            }
            Err(CallError::Service(UsersError::NotReady)) => false,
            Err(e) => {
                granite::warn!("sandbox ({}): asking for the network service: {e}", self.user);
                false
            }
        }
    }

    /// It is time to look for the network service again: found, or asked again later, waiting
    /// twice as long each time up to [`NETWORK_RETRY_MOST_MS`].
    fn find_network(&mut self) {
        if self.ask_network() {
            self.network_due = None;
            return;
        }
        self.network_due = Some(now_ms() + self.network_wait);
        self.network_wait = (self.network_wait * 2).min(NETWORK_RETRY_MOST_MS);
    }

    /// The app `id`'s network again (`network_again`): another copy of its grant if that is
    /// alive, or a new grant from the network service as it is now.
    fn network_again(&mut self, id: u32) -> Result<Handle, SandboxError> {
        let copy = rights::SEND | rights::TRANSFER | rights::DUPLICATE;
        let a = self.apps.iter().find(|a| a.id == id).ok_or(SandboxError::NotFound)?;
        // Not granted, or taken back: `revoke` clears it.
        let (level, _) = a.extras.network.ok_or(SandboxError::NotAllowed)?;
        let listen = a.listen.clone();
        // A grant still kept is asked whether it is alive, through itself: its number alone
        // can't say, as a restarted service may have given the same number to another.
        if let Some((h, _)) = &a.network {
            let mut probe = network::Client::new(Endpoint(
                h.duplicate(rights::SEND).map_err(|_| SandboxError::Failed)?,
            ));
            probe.set_timeout_ms(NETWORK_ALIVE_MS);
            match probe.grant() {
                Ok(_) => return h.duplicate(copy).map_err(|_| SandboxError::Failed),
                // The service went, and this program hasn't been told yet.
                Err(e) if gone(&e) => self.network_gone(),
                Err(_) => return Err(SandboxError::Failed),
            }
        }
        if !self.ask_network() {
            return Err(SandboxError::NotRunning);
        }
        let ctl = self.network.as_ref().ok_or(SandboxError::NotRunning)?;
        let level = match level {
            pbr_manifest::Network::Local => network_control::Level::Local,
            pbr_manifest::Network::Internet => network_control::Level::Internet,
        };
        match ctl.grant(level, &listen) {
            Ok(g) => {
                let theirs = g.network.0.duplicate(copy).map_err(|_| SandboxError::Failed)?;
                let user = self.user.clone();
                let a = self.app(id)?;
                a.network = Some((g.network.0, g.grant));
                granite::info!("sandbox ({user}): gave {} the network again.", a.name);
                Ok(theirs)
            }
            Err(e) if gone(&e) => {
                self.network_gone();
                Err(SandboxError::NotRunning)
            }
            Err(e) => {
                granite::warn!("sandbox ({}): the network service said {e}", self.user);
                Err(SandboxError::Failed)
            }
        }
    }

    /// Some apps have ended: their records go (their capabilities went with their processes;
    /// the ones kept here are closed as the records are dropped).
    fn ended(&mut self, bits: u64) {
        if bits == 0 {
            return;
        }
        let user = &self.user;
        let mut kept_ended: Vec<&'static str> = Vec::new();
        self.apps.retain(|a| {
            if bits & (1 << a.bit) == 0 {
                return true;
            }
            // A signal for a bit can arrive after its app was stopped and the bit reused, so
            // only an app that really has ended goes.
            match a.process.info().map(|i| i.state) {
                Ok(State::Running | State::Ending) => true,
                state => {
                    granite::info!("sandbox ({user}): {} ended: {state:?}.", a.name);
                    kept_ended.extend(a.kept);
                    false
                }
            }
        });
        for name in kept_ended {
            self.kept_ended(name);
        }
    }

    /// The apps a file can be opened with: those with windows that aren't hidden, in name
    /// order, at most 32, with the kinds of file each opens as media types (note 0041).
    fn kinds(&self) -> Vec<Kinds> {
        let mut out: Vec<Kinds> = Vec::new();
        for e in self.archive.entries() {
            let Some(name) = e.name.strip_prefix("apps/").and_then(|n| n.strip_suffix(".app"))
            else {
                continue;
            };
            let Ok(app) = self.manifest(name) else { continue };
            if !app.windows || app.hidden {
                continue;
            }
            out.push(Kinds { app: String::from(name), title: app.title, opens: app.opens });
        }
        out.sort_by(|a, b| a.app.cmp(&b.app));
        out.truncate(32);
        out
    }

    /// The same apps, for callers from before media types: each kind turned into its file
    /// extensions (`image/*` into every picture's), in order, without repeats, at most 16 (the
    /// most `Opener` holds; `kinds` gives the whole answer).
    fn openers(&self) -> Vec<Opener> {
        let extensions = |opens: &[String]| {
            let mut out: Vec<String> = Vec::new();
            for pattern in opens {
                let kinds =
                    pbr_mime::all().iter().filter(|k| pbr_mime::matches(pattern, k.media_type));
                for ext in kinds.flat_map(|k| k.extensions.iter()) {
                    if out.len() < 16 && ext.len() <= 8 && !out.iter().any(|e| e == ext) {
                        out.push(String::from(*ext));
                    }
                }
            }
            out
        };
        let kinds = self.kinds().into_iter();
        kinds.map(|k| Opener { opens: extensions(&k.opens), app: k.app, title: k.title }).collect()
    }

    /// The apps in the start-up archive, for the start menu.
    fn available(&self) -> Vec<Available> {
        let mut out: Vec<Available> = Vec::new();
        for e in self.archive.entries() {
            let Some(name) = e.name.strip_prefix("apps/").and_then(|n| n.strip_suffix(".app"))
            else {
                continue;
            };
            // Only apps whose manifest reads and whose program is there.
            let Ok(app) = self.manifest(name) else { continue };
            out.push(Available {
                app: String::from(name),
                title: app.title,
                icon: app.icon.unwrap_or_default(),
                windows: app.windows,
                hidden: app.hidden,
            });
        }
        out.sort_by(|a, b| a.app.cmp(&b.app));
        out.truncate(32);
        out
    }
}

/// Whether the caller (by its reply's badge) may call operation `op`.
fn may(badge: u64, op: u32) -> bool {
    allowed(badge::kind(badge), op)
}

// The generated `Server` trait: one method per operation, each answering through its `reply`.
impl sandbox::Server for Sandbox {
    fn prepare(&mut self, app: String, args: String, reply: sandbox::prepare::Reply) {
        if !may(reply.badge(), op::PREPARE) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        answered(match Sandbox::prepare(self, reply.badge(), &app, &args) {
            Ok(id) => reply.ok(id),
            Err(e) => reply.err(e),
        });
    }

    fn choose(&mut self, launch: u32, path: String, node: Endpoint, reply: sandbox::choose::Reply) {
        if !may(reply.badge(), op::CHOOSE) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        Sandbox::choose(self, reply.badge(), launch, path, node, reply);
    }

    fn start(&mut self, launch: u32, reply: sandbox::start::Reply) {
        if !may(reply.badge(), op::START) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        answered(match Sandbox::start(self, reply.badge(), launch) {
            Ok((id, p)) => reply.ok(id, OutCap::Cap(p)),
            Err(e) => reply.err(e),
        });
    }

    fn list(&mut self, reply: sandbox::list::Reply) {
        if !may(reply.badge(), op::LIST) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        let apps: Vec<AppInfo> = self
            .apps
            .iter()
            .map(|a| AppInfo {
                id: a.id,
                app: a.name.clone(),
                trusted: a.extras.trusted,
                running: matches!(a.process.info().map(|i| i.state), Ok(State::Running)),
            })
            .collect();
        answered(reply.ok(&apps));
    }

    fn grants(&mut self, app: u32, from: u32, reply: sandbox::grants::Reply) {
        const PAGE: usize = 32;
        if !may(reply.badge(), op::GRANTS) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        let Some(a) = self.apps.iter().find(|a| a.id == app) else {
            return answered(reply.err(SandboxError::NotFound));
        };
        let from = from as usize;
        let page: Vec<Grant> = a
            .grants
            .iter()
            .skip(from)
            .take(PAGE)
            .map(|g| Grant { path: g.path.clone(), rights: FileRights(g.rights), reason: g.reason })
            .collect();
        let next = if from + PAGE < a.grants.len() { (from + PAGE) as u32 } else { 0 };
        answered(reply.ok(&page, next));
    }

    fn revoke(&mut self, app: u32, path: String, reply: sandbox::revoke::Reply) {
        if !may(reply.badge(), op::REVOKE) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        answered(match Sandbox::revoke(self, app, &path) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn stop(&mut self, app: u32, reply: sandbox::stop::Reply) {
        if !may(reply.badge(), op::STOP) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        answered(match Sandbox::stop(self, app) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn cancel(&mut self, launch: u32, reply: sandbox::cancel::Reply) {
        if !may(reply.badge(), op::CANCEL) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        answered(match Sandbox::cancel(self, reply.badge(), launch) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn network(&mut self, app: u32, reply: sandbox::network::Reply) {
        if !may(reply.badge(), op::NETWORK) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        let Some(a) = self.apps.iter().find(|a| a.id == app) else {
            return answered(reply.err(SandboxError::NotFound));
        };
        let Some((level, why)) = a.extras.network else {
            return answered(reply.ok(NetworkLevel::None, GrantReason::Manifest, &[], 0));
        };
        let level = match level {
            pbr_manifest::Network::Local => NetworkLevel::Local,
            pbr_manifest::Network::Internet => NetworkLevel::Internet,
        };
        // The network service counts its sockets. (If it doesn't answer, or has restarted and
        // the app hasn't asked for the network again yet, the count is 0: the grant is shown
        // all the same.)
        let sockets = match (&a.network, &self.network) {
            (Some((_, number)), Some(ctl)) => ctl.sockets(*number).unwrap_or(0),
            _ => 0,
        };
        answered(reply.ok(level, why, &a.listen, sockets));
    }

    fn network_again(&mut self, reply: sandbox::network_again::Reply) {
        if !may(reply.badge(), op::NETWORK_AGAIN) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        answered(match Sandbox::network_again(self, badge::app(reply.badge())) {
            Ok(h) => reply.ok(Endpoint(h)),
            Err(e) => reply.err(e),
        });
    }

    fn details(&mut self, app: u32, reply: sandbox::details::Reply) {
        if !may(reply.badge(), op::DETAILS) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        let Some(a) = self.apps.iter().find(|a| a.id == app) else {
            return answered(reply.err(SandboxError::NotFound));
        };
        answered(reply.ok(&AppDetails {
            id: a.id,
            app: a.name.clone(),
            title: a.title.clone(),
            trusted: a.extras.trusted,
            system: a.extras.system,
            services: a.services,
            started: a.started,
        }));
    }

    fn grant(
        &mut self,
        app: u32,
        path: String,
        node: Endpoint,
        rights: FileRights,
        reply: sandbox::grant::Reply,
    ) {
        if !may(reply.badge(), op::GRANT) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        Sandbox::grant(self, reply.badge(), app, path, node, rights.0, reply);
    }

    fn apps(&mut self, reply: sandbox::apps::Reply) {
        if !may(reply.badge(), op::APPS) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        answered(reply.ok(&self.available()));
    }

    fn openers(&mut self, reply: sandbox::openers::Reply) {
        if !may(reply.badge(), op::OPENERS) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        answered(reply.ok(&Sandbox::openers(self)));
    }

    fn kinds(&mut self, reply: sandbox::kinds::Reply) {
        if !may(reply.badge(), op::KINDS) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        answered(reply.ok(&Sandbox::kinds(self)));
    }

    fn bring_forward_open(
        &mut self,
        app: u32,
        path: String,
        rights: FileRights,
        reply: sandbox::bring_forward_open::Reply,
    ) {
        if !may(reply.badge(), op::BRING_FORWARD_OPEN) {
            return answered(reply.err(SandboxError::NotAllowed));
        }
        answered(match Sandbox::bring_forward_open(self, app, &path, rights.0) {
            Ok(brought) => reply.ok(brought),
            Err(e) => reply.err(e),
        });
    }
}
