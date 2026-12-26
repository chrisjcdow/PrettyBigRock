// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// Updating the system (docs/design/0042-releases-people-can-trust.md, section 6). Served by the
/// update service, whose capability's badge says who is asking: the users service, which passes
/// copies to administrators' trusted apps (`pbr.users`, `update`), or the root program.
interface pbr.update version 1;

/// The system running, and what the next start will do.
struct Status {
    /// The version running, or empty if it can't be read.
    version: string<100>,
    /// `A` or `B`: the place on the boot partition it was started from.
    slot: string<1>,
    /// It has come to a good start, now or before, and stays. If not, it is an update having its
    /// one try, or the one fallen back on, and the good start is still to come.
    good: bool,
    /// The last update was tried and didn't come to a good start, so the one before it is running.
    update_failed: bool,
    /// The version installed and waiting to be tried at the next start, or empty.
    waiting: string<100>,
}

/// Checks the update `file` (a `.pbu`), writes it to the place not in use, reads it back, and has
/// it tried at the next start. Answers its version. Whatever goes wrong, and whenever the power
/// goes, the system running stays as it is. It takes minutes on a slow stick, and other calls
/// wait meanwhile. The users service's capability only.
@1 fn install(file: handle<pbr.file>) -> (version: string<100>) error UpdateError;

/// What is running and what is waiting.
@2 fn status() -> (status: Status) error UpdateError;

/// The system running has come to a good start: from now on it is the one that starts. Answers
/// whether that was news. The root program's capability only.
@3 fn good() -> (news: bool) error UpdateError;

/// What can go wrong.
flexible enum UpdateError {
    /// This capability may not ask that.
    NotAllowed @1,
    /// The system wasn't started from a disk that can be updated: one written by an older
    /// version, or by a loader that doesn't say which system it started.
    NotUpdatable @2,
    /// The disk isn't ready: ask again.
    NotReady @3,
    /// The file isn't an update, or is cut short.
    NotAnUpdate @4,
    /// The update isn't signed with keys this system trusts, or was changed since.
    NotTrusted @5,
    /// It is older than a security fix this system has.
    TooOld @6,
    /// It has no system for this computer's processor.
    WrongComputer @7,
    /// The system running hasn't come to a good start yet: try again in a minute.
    NotYet @8,
    /// The boot partition hasn't room for it.
    NoRoom @9,
    /// The update file couldn't be read.
    CantRead @10,
    /// The disk the machine starts from couldn't be read or written.
    DiskFailed @11,
    /// What was read back from the disk wasn't what was written: the disk may be failing.
    Damaged @12,
}
