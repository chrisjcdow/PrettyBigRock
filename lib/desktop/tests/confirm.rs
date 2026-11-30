// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Asking before Shut down and Restart (`pbr_desktop::confirm`): only its button goes on;
//! Escape, Cancel and closing the window don't; and its look
//! (`tests/pictures/desktop/confirm-*.png`). The notices about the start-up disk (note 0030,
//! section 8; note 0031, section 2) are the same window with Restart.

use pbr_desktop::confirm::{Confirm, Notice, Power, settings};
use pbr_sandstone::testing::Harness;
use pbr_sandstone::{App, Key, WindowId};
use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/pictures/desktop")
}

#[test]
fn enter_goes_on_and_says_so() {
    let mut h = Harness::new(Confirm::new(Power::ShutDown), settings());
    assert_eq!(h.app().title(), "Shut down");
    assert_eq!(h.app().answer(), None);
    h.key(Key::Enter);
    assert_eq!(h.app().answer(), Some(true));
    assert!(h.finished());
}

#[test]
fn the_button_goes_on() {
    let mut h = Harness::new(Confirm::new(Power::Restart), settings());
    h.click_on("Restart");
    assert_eq!(h.app().answer(), Some(true));
    assert!(h.finished());
}

#[test]
fn escape_cancel_and_closing_do_not() {
    let mut h = Harness::new(Confirm::new(Power::ShutDown), settings());
    h.key(Key::Escape);
    assert_eq!(h.app().answer(), Some(false));
    assert!(h.finished());

    let mut h = Harness::new(Confirm::new(Power::ShutDown), settings());
    h.click_on("Cancel");
    assert_eq!(h.app().answer(), Some(false));
    assert!(h.finished());

    let mut h = Harness::new(Confirm::new(Power::Restart), settings());
    h.close(WindowId::MAIN);
    assert_eq!(h.app().answer(), None);
    assert!(h.finished());
}

#[test]
fn how_it_looks() {
    for (power, factor, name) in [
        (Power::ShutDown, 1, "confirm-shut-down-1x"),
        (Power::ShutDown, 2, "confirm-shut-down-2x"),
        (Power::Restart, 1, "confirm-restart-1x"),
    ] {
        let h = Harness::with_scale(Confirm::new(power), settings(), factor);
        h.check_window_picture_in(WindowId::MAIN, &dir(), name);
    }
}

#[test]
fn a_removed_start_up_disk_offers_only_restart() {
    let mut h = Harness::new(Confirm::notice(Notice::DiskRemoved), settings());
    assert_eq!(h.app().title(), "The start-up disk was removed");
    assert_eq!(h.app().power(), Power::Restart);
    assert!(h.find("Cancel").is_none() && h.find("Not now").is_none());
    h.click_on("Restart");
    assert_eq!(h.app().answer(), Some(true));
    assert!(h.finished());
}

#[test]
fn two_start_up_disks_can_wait() {
    let mut h = Harness::new(Confirm::notice(Notice::TwoBootDisks), settings());
    assert_eq!(h.app().notice_of(), Some(Notice::TwoBootDisks));
    h.click_on("Not now");
    assert_eq!(h.app().answer(), Some(false));
    assert!(h.finished());
}

#[test]
fn how_the_notices_look() {
    for (notice, name) in [
        (Notice::DiskRemoved, "notice-disk-removed-1x"),
        (Notice::TwoBootDisks, "notice-two-disks-1x"),
    ] {
        let h = Harness::new(Confirm::notice(notice), settings());
        h.check_window_picture_in(WindowId::MAIN, &dir(), name);
    }
}
