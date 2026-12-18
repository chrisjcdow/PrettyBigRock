// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// Launching apps and managing what they hold
/// (docs/design/0017-users-sandbox-manager-and-manifests.md, section 7). Served by each
/// session's sandbox manager, through capabilities badged with what their holder may do
/// (docs/design/0024-the-session-desktop.md, section 9): trusted apps (the shell, Terminal,
/// Files) may do everything but `grant`; the desktop may launch, `cancel`, `list`, `details`,
/// `stop` and `apps`; the permissions viewer may `list`, `details`, `grants`, `revoke` and
/// `stop`; the file picker may `grant`, `details` and `bring_forward_open`. Anything else answers `NotAllowed`.
interface pbr.sandbox version 1;

/// What a capability may do (copied from `pbr.file` until interfaces can import each other;
/// note 0008).
bits FileRights: u32 {
    Read @0,
    Write @1,
}

/// Why an app holds something.
enum GrantReason {
    /// Its manifest asked, and as a system app it gets what it asks for unless a rule says no.
    Manifest @1,
    /// A rule allowed it.
    Rule @2,
    /// The user chose it.
    Chosen @3,
    /// It is trusted: it holds the session's whole tree.
    Trusted @4,
}

/// One thing an app holds: where it is in its tree, and what it may do with it.
struct Grant { path: string<1024>, rights: FileRights, reason: GrantReason }

/// One running app.
struct AppInfo { id: u32, app: string<64>, trusted: bool, running: bool }

/// What an app holds besides files, each at a start-up role (note 0024, section 10).
bits AppServices: u32 {
    /// `pbr.window`, at role 1003.
    Windows @0,
    /// `pbr.picker`, at role 1004.
    Picker @1,
    /// `pbr.sysinfo`, at role 1005.
    Sysinfo @2,
    /// The console's terminal, at role 1002.
    Terminal @3,
    /// Its own folder, `/Home/Apps/APP`.
    Data @4,
    /// `pbr.users`, at role 1001.
    Users @5,
    /// `pbr.sandbox`, at role 1000.
    Sandbox @6,
    /// `pbr.network`, at role 1006 (note 0038, section 5).
    Network @7,
}

/// More about a running app than `AppInfo`.
struct AppDetails {
    id: u32,
    app: string<64>,
    /// Its manifest's title.
    title: string<64>,
    trusted: bool,
    /// Its windows may be system windows.
    system: bool,
    services: AppServices,
    /// When it was started (nanoseconds on the monotonic clock).
    started: u64,
}

/// An app that can be launched: what the start menu and the desktop list (note 0024,
/// section 6).
struct Available {
    app: string<32>,
    /// Its manifest's title.
    title: string<64>,
    /// Its manifest's `icon`, or empty.
    icon: string<32>,
    /// Its manifest asks for `windows`.
    windows: bool,
    /// Its manifest says `hidden`.
    hidden: bool,
}

/// An app that can open files, for Files' "Open with…" (note 0025, section 3).
struct Opener {
    app: string<32>,
    /// Its manifest's title.
    title: string<64>,
    /// The kinds of file its manifest says it `opens`, as extensions without the dot (`txt`):
    /// every extension of every kind they name (`image/*` gives `png`, `jpg`, …), in the
    /// manifest's order, at most 16. Empty for an app that opens no kind in particular.
    /// `kinds` gives the kinds themselves (note 0041, decision 8).
    opens: list<string<8>, 16>,
}

/// An app that can open files, with the kinds of file it opens as media types (note 0041,
/// decision 8).
struct Kinds {
    app: string<32>,
    /// Its manifest's title.
    title: string<64>,
    /// Its manifest's `opens`, in its order: media types (`image/png`) and whole types
    /// (`image/*`). Empty for an app that opens no kind in particular.
    opens: list<string<96>, 16>,
}

/// Starts preparing a launch of `apps/APP`, with `args` after its manifest's own arguments.
/// Reads the manifest and decides what the app gets. Each caller may have 4 launches waiting
/// at once, and there are at most 16 in all (`TooMany`); they go when `start` or `cancel` is
/// called, or when the caller's capability goes.
@1 fn prepare(app: string<64>, args: string<3072>) -> (launch: u32) error SandboxError;

/// Adds a file or folder the user chose, at `path` in the app's tree. If something the app
/// already gets covers it, with the rights this capability has, nothing more is added. The
/// capability's server is asked what it is with a 2-second limit, on a helper thread: other
/// requests are answered meanwhile.
@2 fn choose(launch: u32, path: string<1024>, node: handle<pbr.file>) -> () error SandboxError;

/// Starts the app. The process capability can be watched and inspected, not stopped.
@3 fn start(launch: u32) -> (app: u32, process: handle<process>) error SandboxError;

/// The running apps.
@4 fn list() -> (apps: list<AppInfo, 32>) error SandboxError;

/// What an app holds, and why: the permissions viewer. An app can hold up to 256 things (a
/// trusted one holds every volume), more than fit in one answer: this gives them from number
/// `from`, and `next` is where to carry on (0 when that was all).
@5 fn grants(app: u32, from: u32) -> (grants: list<Grant, 32>, next: u32) error SandboxError;

/// Takes back what an app holds at `path` (and everything it opened through it). The path
/// `network` (which no path in a tree can be, since they start with `/`) takes back its grant of
/// the network, and closes every socket it has open.
@6 fn revoke(app: u32, path: string<1024>) -> () error SandboxError;

/// Stops an app.
@7 fn stop(app: u32) -> () error SandboxError;

/// Gives up a prepared launch.
@8 fn cancel(launch: u32) -> () error SandboxError;

/// More about a running app than `list` says.
@9 fn details(app: u32) -> (details: AppDetails) error SandboxError;

/// Gives a running app a file or folder the user chose in the file picker (the picker only;
/// note 0025): records it as `Chosen` at `path` in the app's tree, makes the sandbox manager's
/// own capability from `node` with exactly `rights` (and a share of 4096 records), and answers
/// with the app's capability, derived from it, so that `revoke` takes it back with everything
/// the app opened through it. If something the app already holds covers `path` with `rights`,
/// nothing is recorded: the answer is opened through that, and goes when it does. The app must
/// hold the picker (`AppServices.Picker`).
@10 fn grant(app: u32, path: string<1024>, node: handle<pbr.file>, rights: FileRights)
        -> (granted: handle<pbr.file>) error SandboxError;

/// The apps in the start-up archive, in name order, with what the desktop shows of them.
@11 fn apps() -> (apps: list<Available, 32>) error SandboxError;

/// The apps a file can be opened with, in name order: every app in the start-up archive that
/// has windows and isn't hidden, with the kinds of file it says it opens. (A compatible
/// addition to version 1; `Available` couldn't grow without a new version.)
@12 fn openers() -> (apps: list<Opener, 32>) error SandboxError;

/// The user chose, in the picker, a file to open in app `app` (the picker only; note 0025,
/// Changes): if another running copy of the same app shows that file (`pbr.window.set_document`)
/// and holds it with at least `rights`, that copy's window is brought forward and `brought` is
/// true; the picker then grants nothing, and tells the app the file is open elsewhere, so the
/// same file isn't open twice. A copy that has never said what it shows counts if it was
/// launched with that file. (A compatible addition to version 1.)
@13 fn bring_forward_open(app: u32, path: string<1024>, rights: FileRights)
        -> (brought: bool) error SandboxError;

/// The apps a file can be opened with, as `openers` gives them, but with the kinds of file each
/// opens as media types (note 0041, decision 8). (A compatible addition to version 1;
/// `Opener` couldn't grow.)
@14 fn kinds() -> (apps: list<Kinds, 32>) error SandboxError;

/// How much of the network an app has (note 0038, section 5).
enum NetworkLevel {
    /// None: it wasn't granted the network, or it was taken back.
    None @1,
    /// This machine's own networks only.
    Local @2,
    /// Anywhere.
    Internet @3,
}

/// An app's grant of the network, for the permissions viewer (note 0038, section 5): how much,
/// why (`Manifest` or `Rule`; meaningless when `level` is `None`), the ports it may listen on,
/// and how many sockets it has open. `revoke(app, "network")` takes it back. (A compatible
/// addition to version 1.)
@15 fn network(app: u32) -> (level: NetworkLevel, reason: GrantReason, listen: list<u16, 16>,
    sockets: u32) error SandboxError;

/// The app's network again, after the network service restarted and the `pbr.network`
/// capability it was given died with the old one (note 0038, Changes, 18 December). Asked
/// through the capability an app granted the network finds at start-up role 1007, which may make
/// no other call; its badge says which app is asking. Answers another copy of the app's grant
/// if that is still alive, or else a new grant at the same level and ports. `NotAllowed` if the
/// app's network was taken back (or never granted); `NotRunning` if there is no network service
/// to ask. (A compatible addition to version 1.)
@16 fn network_again() -> (network: handle<pbr.network>) error SandboxError;

/// What can go wrong.
flexible enum SandboxError {
    /// There's no app by that name.
    NoSuchApp @1,
    /// Its manifest is malformed (the log says why).
    BadManifest @2,
    /// The user's rules file is malformed (the log says why): nothing is launched until it's
    /// fixed.
    BadRules @3,
    /// No launch, app or grant with that number or path.
    NotFound @4,
    /// A path that breaks the rules, or isn't absolute.
    BadPath @5,
    /// The chosen file or folder would contain something the app already gets, or sit inside
    /// it with more rights.
    Overlaps @6,
    /// Too many launches, apps or grants at once.
    TooMany @7,
    /// Not enough memory for it.
    NoMemory @8,
    /// The chosen capability doesn't answer as a file or folder.
    BadCapability @9,
    /// The program couldn't be started (the log says why).
    Failed @10,
    /// The caller's capability doesn't allow this operation.
    NotAllowed @11,
    /// The service it needs isn't running (for `network_again`: the network service, which
    /// may be restarting; ask again later).
    NotRunning @12,
}
