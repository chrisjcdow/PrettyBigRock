// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// The test class driver's interface (docs/design/0029-usb.md, section 10), served only in
/// self-test runs, to the program self-test.
interface pbr.test.usb version 1;

/// Runs the checks of `pbr.usb` once on the driver's interface: what it may and may not ask,
/// and a report from the device. Says what was checked, or what failed. After the host driver
/// was restarted, the first call that fails finds the interface again (`reconnect`), and
/// `reconnected` says so.
@1 fn check() -> (report: string<200>, reconnected: bool) error TestUsbError;

/// What can go wrong.
flexible enum TestUsbError {
    /// A check failed; the log says which.
    Failed @1,
    /// The interface has gone.
    Gone @2,
}
