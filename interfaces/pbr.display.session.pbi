// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// One session (docs/design/0022-display-server.md, section 1). Served by the display server
/// to the session's sandbox manager, which asks it for a window capability for each app it
/// launches with the manifest key `windows` (note 0024).
interface pbr.display.session version 1;

/// What the sandbox manager says an app is (note 0022, section 8).
bits ClientFlags: u32 {
    /// Its windows may be `System` windows (the file picker, the permissions viewer).
    System @0,
    /// It is the session's desktop: backgrounds, panels, and the operations that arrange
    /// screens and act on any window.
    Desktop @1,
    /// It can reach all the user's files, and its title bars say so.
    Trusted @2,
    /// It may capture the screen with `pbr.window`'s `capture`, once for each Print Screen
    /// press (the screenshot tool; docs/design/0040-pictures-screenshots-wallpapers.md, section 4).
    Capture @3,
}

/// A `pbr.window` capability for one app, derived from this one: revoking this one takes it
/// too, and the display server hears when it has gone and closes the app's windows. `app` is
/// the sandbox manager's number for the app, `title` its manifest's title, and `launched` when
/// the user launched it (monotonic nanoseconds; 0 if not by the user).
@1 fn client(app: u32, title: string<64>, flags: ClientFlags, launched: u64)
        -> (client: handle<pbr.window>) error SessionError;

/// Brings app `app`'s topmost window forward and gives it the focus, as a click on it would
/// (un-minimising it): for an app asked to open a file it already has open (note 0025,
/// Changes). `NoWindow` if the app has no window that can have the focus.
@2 fn bring_forward(app: u32) -> () error SessionError;

/// Brings forward app `app`'s topmost normal window that shows the file at `path` in its tree
/// (`pbr.window.set_document`), as `bring_forward` does: for an app asked to open a file it
/// already has open (note 0025, Changes). The sandbox manager asks only after checking that
/// the app holds that file. `declared` is whether the app has ever said what its windows show:
/// if it hasn't, what it was launched with is all there is to go on. (A compatible addition
/// to version 1.)
@3 fn bring_document_forward(app: u32, path: string<1024>)
        -> (declared: bool, brought: bool) error SessionError;

/// What can go wrong.
flexible enum SessionError {
    /// Too many clients in the session at once (64).
    TooMany @1,
    BadArgument @2,
    /// The app has no window that can have the focus.
    NoWindow @3,
}
