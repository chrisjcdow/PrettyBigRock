// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The screenshot tool on the host: the file's name, the PNG, the note and its look
//! (`tests/pictures/screenshot/`).

use super::*;

#[test]
fn names_by_time_and_never_over_another() {
    let stamp = "2026-12-08 08.52.36";
    assert!(good_stamp(stamp));
    assert_eq!(file_name(stamp, |_| false).unwrap(), "Screenshot 2026-12-08 08.52.36.png");
    let taken = |n: &str| n == "Screenshot 2026-12-08 08.52.36.png";
    assert_eq!(file_name(stamp, taken).unwrap(), "Screenshot 2026-12-08 08.52.36 (2).png");
    assert_eq!(file_name(stamp, |_| true), None);
    for bad in ["", "2026-12-08 08:52:36", "../../etc/passwd x", "2026-12-08 08.52.3x"] {
        assert!(!good_stamp(bad), "{bad:?}");
    }
}

#[test]
fn the_png_reads_back_as_the_screen() {
    let pixels: Vec<u32> =
        (0..64 * 48u32).map(|i| i.wrapping_mul(2_654_435_761) & 0x00FF_FFFF).collect();
    let file = png(64, 48, pixels.clone()).unwrap();
    let back = pbr_png::decode(&file, 1 << 20).unwrap();
    let got: Vec<u32> = back.pixels().iter().map(|p| p & 0x00FF_FFFF).collect();
    assert_eq!(got, pixels);
    assert!(png(0, 0, Vec::new()).is_none());
}

// ---------------------------------------------------------------------------------------------
// The note
// ---------------------------------------------------------------------------------------------

use pbr_sandstone::WindowId;
use pbr_sandstone::testing::Harness;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

/// A pretend sandbox manager: remembers what it was asked to open, and may refuse.
#[derive(Clone, Default)]
struct Fake {
    opened: Rc<RefCell<Vec<String>>>,
    refuse: Option<&'static str>,
}

impl Handoff for Fake {
    fn open(&mut self, path: &str) -> Result<(), String> {
        match self.refuse {
            Some(why) => Err(String::from(why)),
            None => {
                self.opened.borrow_mut().push(path.to_string());
                Ok(())
            }
        }
    }
}

const SAVED: &str = "/Home/Pictures/Screenshot 2026-12-08 08.52.36.png";

fn saved(fake: &Fake) -> Harness<Note<Fake>> {
    Harness::new(Note::new(Outcome::Saved(SAVED.into()), fake.clone()), settings())
}

fn failed() -> Harness<Note<Fake>> {
    let outcome = Outcome::Failed("there is no room left.".into());
    Harness::new(Note::new(outcome, Fake::default()), settings())
}

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/pictures/screenshot")
}

#[test]
fn the_note_says_it_is_saved_and_offers_open() {
    let fake = Fake::default();
    let h = saved(&fake);
    assert_eq!(h.app().text(), "Screenshot saved to Pictures");
    assert!(h.find("Open").is_some());
    assert!(!h.finished());
}

#[test]
fn it_closes_by_itself_after_five_seconds() {
    let fake = Fake::default();
    let mut h = saved(&fake);
    h.advance(NOTE_MS - 1000);
    assert!(!h.finished());
    h.advance(1500);
    assert!(h.finished());
    assert!(fake.opened.borrow().is_empty());
}

#[test]
fn escape_and_the_close_button_close_it() {
    let fake = Fake::default();
    let mut h = saved(&fake);
    h.key(pbr_sandstone::Key::Escape);
    assert!(h.finished());
    let mut h = saved(&fake);
    h.click_on("Close");
    assert!(h.finished());
    assert!(fake.opened.borrow().is_empty());
}

#[test]
fn open_hands_over_the_file_and_ends() {
    let fake = Fake::default();
    let mut h = saved(&fake);
    h.click_on("Open");
    assert_eq!(*fake.opened.borrow(), [SAVED]);
    assert!(h.finished());
}

#[test]
fn open_that_fails_says_why_and_stays() {
    let fake = Fake { refuse: Some("no app opens it"), ..Fake::default() };
    let mut h = saved(&fake);
    h.click_on("Open");
    assert!(!h.finished());
    assert_eq!(h.app().problem(), Some("It couldn't be opened: no app opens it"));
    assert!(h.find("problem").is_some());
    h.advance(NOTE_MS + 100);
    assert!(h.finished());
}

#[test]
fn a_failed_save_says_so_and_has_no_open() {
    let mut h = failed();
    assert_eq!(h.app().text(), "The screenshot couldn't be saved: there is no room left.");
    assert!(h.find("Open").is_none());
    assert!(h.find("Close").is_some());
    h.advance(NOTE_MS + 100);
    assert!(h.finished());
}

#[test]
fn the_log_says_what_happened() {
    let fake = Fake::default();
    let mut h = saved(&fake);
    h.click_on("Open");
    let lines = h.app_mut().take_log();
    assert_eq!(lines, ["note Screenshot saved to Pictures", &format!("opened {SAVED}")]);
}

fn app_with(kinds: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    kinds.iter().map(|(a, k)| (a.to_string(), k.iter().map(|s| s.to_string()).collect())).collect()
}

#[test]
fn paint_is_preferred_and_an_app_must_open_png() {
    let list = app_with(&[
        ("notepad", &["text/plain"]),
        ("viewer", &["image/png"]),
        ("paint", &["image/png", "image/bmp"]),
    ]);
    assert_eq!(pick_opener(&list), Some("paint"));
    // Paint by `image/*` still counts; so does a different case.
    let list = app_with(&[("viewer", &["image/png"]), ("paint", &["image/*"])]);
    assert_eq!(pick_opener(&list), Some("paint"));
    let list = app_with(&[("notepad", &["text/plain"]), ("viewer", &["Image/PNG"])]);
    assert_eq!(pick_opener(&list), Some("viewer"));
    // Without Paint, one that names image/png beats one that says image/*, whatever the order.
    let list = app_with(&[("gallery", &["image/*"]), ("viewer", &["image/png"])]);
    assert_eq!(pick_opener(&list), Some("viewer"));
    let list = app_with(&[("notepad", &["text/*"]), ("gallery", &["image/*"])]);
    assert_eq!(pick_opener(&list), Some("gallery"));
    // Other pictures, other types and `*/*` don't open a PNG.
    let list = app_with(&[("paint", &["image/bmp", "image/jpeg"]), ("x", &["application/*"])]);
    assert_eq!(pick_opener(&list), None);
    let list = app_with(&[("viewer", &["*/*", "text/png"])]);
    assert_eq!(pick_opener(&list), None);
    assert_eq!(pick_opener(&[]), None);
}

#[test]
fn how_it_looks() {
    let fake = Fake::default();
    saved(&fake).check_window_picture_in(WindowId::MAIN, &dir(), "note-1x");
    failed().check_window_picture_in(WindowId::MAIN, &dir(), "note-failed-1x");
}
