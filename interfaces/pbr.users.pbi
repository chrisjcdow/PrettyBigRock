// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// Users and sessions (docs/design/0017-users-sandbox-manager-and-manifests.md, section 3).
/// Served by the users service, with a badge for each session, so it knows who is asking. A
/// session's sandbox manager holds it, and gives copies to the session's trusted apps. Narrower
/// ones, with other badges, go to the desktop, the Welcome window and the file picker, which
/// may only call `settings` and `watch_settings` (note 0041).
interface pbr.users version 1;

/// What kind of user.
enum UserKind {
    /// Also holds every volume, and can add users and set up disks.
    Admin @1,
    Standard @2,
}

/// One user.
struct User {
    /// 1 to 32 lowercase letters, digits, `-` and `_`: it names their home folder.
    name: string<32>,
    kind: UserKind,
    /// The name people see (UTF-8, without `"`).
    display: string<128>,
}

/// What a volume's contents look like (copied from `pbr.storage` until interfaces can import
/// each other; note 0008).
enum Filesystem { RockFs @1, Fat32 @2, Empty @3, Unknown @4 }

/// How a volume is (copied from `pbr.storage`).
enum VolumeState { Ready @1, Starting @2, Unsupported @3, Damaged @4, Failed @5 }

/// One volume (copied from `pbr.storage`).
struct VolumeInfo {
    id: u32,
    disk: u32,
    partition: u32,
    filesystem: Filesystem,
    state: VolumeState,
    label: string<64>,
    size: u64,
    read_only: bool,
    in_memory: bool,
}

/// Who this session is.
@1 fn whoami() -> (user: User) error UsersError;

/// Every user (administrators only).
@2 fn list() -> (users: list<User, 64>) error UsersError;

/// Makes a RockFS volume the system volume from the next start, with `name` as its first
/// administrator (administrators only): adds `System/` and `Users/NAME/` to it and touches
/// nothing else. An empty volume is formatted first.
@3 fn setup(volume: u32, name: string<32>) -> () error UsersError;

/// Adds a user, with a home and an empty rules file (administrators only). Their session
/// starts at the next start.
@4 fn add(user: User) -> () error UsersError;

/// The storage service's volumes (administrators only).
@5 fn volumes() -> (volumes: list<VolumeInfo, 32>) error UsersError;

/// Puts RockFS on an empty volume (administrators only).
@6 fn format(volume: u32, label: string<64>) -> () error UsersError;

/// Has the storage service save every volume and flush every disk, so that it is safe to turn
/// the computer off (administrators only; the shell's `shutdown`, note 0018 section 6).
/// Afterwards the volumes can't be used until the next start.
@7 fn shutdown() -> () error UsersError;

/// One of the user's settings (docs/design/0024-the-session-desktop.md, section 5).
struct Setting {
    /// `layout` (the keyboard layout, a name `pbr.seat.layouts` gives), `timezone` (a place,
    /// `Europe/London`, or a fixed offset, `+02:00`; note 0041), `clocks` (up to four more
    /// zones), `welcome`, `wallpaper`, or one this version doesn't know.
    key: string<32>,
    value: string<128>,
}

/// The caller's own settings: every one this version knows, with its default if the user has
/// never set it, then any others their settings file holds.
@8 fn settings() -> (settings: list<Setting, 32>) error UsersError;

/// Changes one of the caller's own settings. The value is checked (a layout the input service
/// has, a time zone `pbr_tz` knows), saved, and applied at once: a layout is applied if the
/// caller is the user at the keyboard. An empty value takes `timezone`, `clocks` or `wallpaper`
/// away, back to its default (UTC, no extra clocks, the default wallpaper).
@9 fn set(key: string<32>, value: string<128>) -> () error UsersError;

/// Turns the computer off (note 0024, section 7), for any user in M6: the screens show that it is
/// shutting down, every session's apps are stopped, every volume is saved, then the power
/// service turns it off. Answers only if that can't be done (`NotSupported`: the screen then
/// says the computer can be turned off by hand, and nothing works until the next start).
@10 fn power_off() -> () error UsersError;

/// Restarts the computer, in the same order as `power_off`.
@11 fn restart() -> () error UsersError;

/// Checks a RockFS volume, and with `repair` repairs what it can (administrators only;
/// docs/design/0026-apps-m6-tests-and-stages.md, section 2). Volume 0 is the system volume.
/// The volume's filesystem server is stopped while it is checked, so whatever was opened
/// through it fails, as when a server restarts: sessions that hold the volume (every session,
/// for the system volume) are started again afterwards. Answers with the report and how many
/// problems were found. FAT32: `NotSupported`.
@12 fn check(volume: u32, repair: bool) -> (report: string<4000>, problems: u32) error UsersError;

/// Adds an administrator, as `add` does, who is the one logged in at start from then on
/// (administrators only; docs/design/0024-the-session-desktop.md, section 6a): their line goes
/// first in `users.txt`, and everyone else stays as they were. Their session starts at the
/// next start. It is how someone using the alpha's ready-made disk as `owner` gets a user of
/// their own.
@13 fn add_first(user: User) -> () error UsersError;

/// Where the users and their files are kept (docs/design/0030-usb-devices-and-disks.md,
/// section 8; docs/design/0031-stick-tests-and-stages.md, section 2).
flexible enum SystemState {
    /// On a disk, which is there.
    Normal @1,
    /// In memory: there is no system disk, so files are gone after a restart.
    InMemory @2,
    /// The disk PrettyBigRock started from was taken out: nothing more can be saved.
    SystemDiskGone @3,
    /// Two disks look like the one PrettyBigRock started from, so neither is used: files are
    /// in memory until one is taken out and the computer restarted.
    TwoBootDisks @4,
}

/// Signals `bits` on `note` whenever `system` would answer differently. Replaces this
/// session's earlier watch.
@14 fn watch_system(note: handle<notification>, bits: u64) -> () error UsersError;

/// Where the users and their files are kept.
@15 fn system() -> (state: SystemState) error UsersError;

/// Signals `bits` on `note` whenever this session's user's settings change (`set`, from any of
/// the user's sessions or apps; docs/design/0034-being-told.md, section 2). Replaces the
/// earlier watch made in this session through the same kind of capability (the desktop's,
/// the file picker's, ...), so each kind keeps one.
@16 fn watch_settings(note: handle<notification>, bits: u64) -> () error UsersError;

/// The network service's `pbr.network.control`, looked up afresh, after the network service
/// restarted (note 0038, Changes, 18 December). Only through the capability a session's sandbox
/// manager finds at its start-up role 1011, which may make no other call. The service is given
/// the machine's secret for its stable addresses first. `NotReady` while it isn't running.
/// (A compatible addition to version 1.)
@17 fn network_control() -> (control: handle<pbr.network.control>) error UsersError;

/// The update service's `pbr.update` (docs/design/0042-releases-people-can-trust.md, section 6), to
/// install a new version of the system. Administrators only, through the session's own
/// capability. `NotReady` while the service isn't running. (A compatible addition to version 1.)
@18 fn update() -> (update: handle<pbr.update>) error UsersError;

/// The user at the screen can work: the desktop says so once its first picture is on the screen,
/// and the shell on the console's terminal once it has shown its first words. An update that
/// never gets here is taken back at the next start (note 0042, Changes). `NotAllowed` from any
/// other session or app. (A compatible addition to version 1.)
@19 fn ready() -> () error UsersError;

/// What can go wrong.
flexible enum UsersError {
    /// Only administrators may.
    NotAllowed @1,
    /// A name or display name that breaks the rules.
    BadName @2,
    /// There is already a user with that name, or the volume is set up already.
    AlreadyExists @3,
    NoSuchVolume @4,
    /// The volume isn't empty (`format`), or isn't RockFS (`setup`).
    Unsuitable @5,
    /// What it needs is starting (the volume's filesystem server, or for `network_control`
    /// the network service): ask again.
    NotReady @6,
    /// The storage service or a filesystem failed.
    Failed @7,
    /// No more users fit.
    TooMany @8,
    /// No setting has that name, or it can't have that value.
    BadSetting @9,
    /// This computer can't be turned off by software (yet).
    NotSupported @10,
}
