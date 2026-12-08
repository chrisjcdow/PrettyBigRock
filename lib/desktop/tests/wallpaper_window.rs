// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The Wallpaper window (`pbr_desktop::wallpaper_window`) with sandstone's harness: what
//! choosing asks the desktop for, the keyboard, Close and Escape, and its look
//! (`tests/pictures/desktop/wallpaper-dialog-*.png`).

use pbr_desktop::wallpaper_window::{self, SETTLED, WallpaperWindow, settings};
use pbr_desktop::wallpapers::{DRAWN, PHOTO};
use pbr_sandstone::testing::Harness;
use pbr_sandstone::{App, Key, WindowId};
use pbr_window::Event;
use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/pictures/desktop")
}

fn open(current: Option<&str>) -> Harness<WallpaperWindow> {
    Harness::new(WallpaperWindow::new(current), settings())
}

/// A click on entry `n` of the gallery (each entry is 106 high).
fn click_entry(h: &mut Harness<WallpaperWindow>, n: i32) {
    let (id, g) = h.find("gallery").expect("the gallery");
    h.click_in(id, g.rect.x + 40, g.rect.y + 106 * n + 50);
}

#[test]
fn opens_with_the_one_in_use_marked() {
    let h = open(None);
    assert_eq!(h.app().title(), "Wallpaper");
    assert_eq!(h.app().chosen(), PHOTO);
    assert_eq!(
        h.app().lines(),
        ["table-mountain-from-bloubergstrand chosen cursor", "table-mountain-at-dusk"]
    );
    let h = open(Some(DRAWN));
    assert_eq!(h.app().chosen(), DRAWN);
    // A name not known is the default.
    assert_eq!(open(Some("nonsense")).app().chosen(), PHOTO);
    // The gallery has the keyboard.
    assert!(h.focused().is_some_and(|f| f.key.as_deref() == Some("gallery")));
}

#[test]
fn a_click_chooses_at_once() {
    let mut h = open(None);
    click_entry(&mut h, 1);
    assert_eq!(h.app_mut().take_choice(), Some(DRAWN));
    h.app_mut().accepted(DRAWN, Ok(()));
    h.refresh();
    assert_eq!(h.app().chosen(), DRAWN);
    // Choosing what is in use asks for nothing.
    click_entry(&mut h, 1);
    assert_eq!(h.app_mut().take_choice(), None);
    click_entry(&mut h, 0);
    assert_eq!(h.app_mut().take_choice(), Some(PHOTO));
}

#[test]
fn arrows_move_and_enter_chooses() {
    let mut h = open(None);
    h.key(Key::Down);
    assert_eq!(h.app().cursor(), DRAWN);
    // Moving chooses nothing.
    assert_eq!(h.app_mut().take_choice(), None);
    // Past the end stays.
    h.key(Key::Down);
    assert_eq!(h.app().cursor(), DRAWN);
    h.key(Key::Enter);
    assert_eq!(h.app_mut().take_choice(), Some(DRAWN));
    h.key(Key::Up);
    assert_eq!(h.app().cursor(), PHOTO);
    h.key(Key::Up);
    assert_eq!(h.app().cursor(), PHOTO);
    // Space chooses too.
    h.key(Key::Down);
    h.key(Key::Space);
    assert_eq!(h.app_mut().take_choice(), Some(DRAWN));
}

#[test]
fn a_refusal_is_said_and_changes_nothing() {
    let mut h = open(None);
    click_entry(&mut h, 1);
    assert!(h.app_mut().take_choice().is_some());
    h.app_mut().refused("not allowed");
    h.send(Event::Notified(SETTLED));
    assert_eq!(h.app().chosen(), PHOTO);
    assert!(h.find("status").unwrap().1.what.label.contains("not allowed"));
}

#[test]
fn it_is_changed_but_cannot_be_kept() {
    let mut h = open(None);
    h.app_mut().accepted(DRAWN, Err("disk full".into()));
    h.refresh();
    assert_eq!(h.app().chosen(), DRAWN);
    assert!(h.find("status").unwrap().1.what.label.contains("disk full"));
}

#[test]
fn close_escape_and_the_close_button_end_it() {
    let mut h = open(None);
    h.click_on("Close");
    assert!(h.finished());
    let mut h = open(None);
    h.key(Key::Escape);
    assert!(h.finished() && h.app_mut().take_choice().is_none());
    let mut h = open(None);
    h.close(WindowId::MAIN);
    assert!(h.finished());
}

#[test]
fn it_fits_a_2x_screen_of_1024_x_768() {
    let (w, h) = settings().size;
    assert!(w <= 512 && h + 38 + 28 <= 384);
    let _ = wallpaper_window::THUMB_WIDTH;
}

#[test]
fn how_it_looks() {
    for (factor, name) in [(1, "wallpaper-dialog-1x"), (2, "wallpaper-dialog-2x")] {
        let h = Harness::with_scale(WallpaperWindow::new(None), settings(), factor);
        h.check_window_picture_in(WindowId::MAIN, &dir(), name);
    }
    let h = Harness::new(WallpaperWindow::new(Some(DRAWN)), settings());
    h.check_window_picture_in(WindowId::MAIN, &dir(), "wallpaper-dialog-dusk-1x");
}
