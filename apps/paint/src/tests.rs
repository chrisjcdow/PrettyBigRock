// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Paint on the host: strokes against a model, the toolbar, saving and opening through a pretend
//! disk and file picker (with a picture 1.3's own Paint saved), the dialogs' words, the
//! clipboard, the menus, the window's size and scrolling, the colour remembered, and the look (`tests/pictures/paint/`).

use super::*;
use pbr_sandstone::testing::Harness;
use pbr_sandstone::{Key, WindowId};
use pbr_window::Event;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

/// A picture 1.3's Paint saved (the same file `lib/bmp`'s tests use).
const ROCK: &[u8] = include_bytes!("../../../tests/data/classic-1.3-rock.bmp");

/// `pbr.input`'s number for the left button.
const LEFT: u16 = 1;
/// The menu bar's height, and the picture's top left in a window that is big enough not to
/// scroll it: below the menu bar, the toolbar (37) and its line (1).
const MENU: i32 = 24;
const TOP: i32 = MENU + 38;
/// The middle of the File title and of the Edit title in the menu bar.
const FILE: (i32, i32) = (24, 12);
const EDIT: (i32, i32) = (64, 12);
const DATA: &str = "/Home/Apps/paint";
const COLOUR_FILE: &str = "/Home/Apps/paint/colour.txt";

/// A pretend disk and file picker: files in a map, the picker's requests written down and its
/// answers given by the test.
#[derive(Default)]
struct Fake {
    files: BTreeMap<String, Vec<u8>>,
    /// Each file's version, which changes with every write (note 0035).
    versions: BTreeMap<String, u64>,
    /// What the picker was asked: the window's number, the serial, and for what.
    asked: Vec<(Option<Win>, u32, Pick)>,
    answers: VecDeque<PickAnswer>,
    /// The paths written to, in order.
    writes: Vec<String>,
    /// There is no picker.
    no_picker: bool,
    /// Every write fails.
    full: bool,
}

impl Disk for Fake {
    fn exists(&mut self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    fn read(&mut self, path: &str, max: usize) -> Result<(Vec<u8>, Vec<u8>), DiskError> {
        let data = self.files.get(path).ok_or_else(|| DiskError::Failed("not found".into()))?;
        if data.len() > max {
            return Err(DiskError::TooBig);
        }
        let version = self.versions.get(path).copied().unwrap_or(0);
        Ok((data.clone(), version.to_le_bytes().to_vec()))
    }

    fn write(
        &mut self,
        path: &str,
        data: &[u8],
        expected: Option<&[u8]>,
    ) -> Result<Vec<u8>, DiskError> {
        if self.full {
            return Err(DiskError::Failed("the disk is full".into()));
        }
        let now = self.versions.get(path).copied().unwrap_or(0);
        if expected.is_some_and(|v| v != now.to_le_bytes()) {
            return Err(DiskError::Changed);
        }
        self.writes.push(path.into());
        self.files.insert(path.into(), data.to_vec());
        self.versions.insert(path.into(), now + 1);
        Ok((now + 1).to_le_bytes().to_vec())
    }

    fn pick(&mut self, window: Option<Win>, serial: u32, pick: Pick) -> Result<(), String> {
        if self.no_picker {
            return Err("Rock Art has no file picker".into());
        }
        self.asked.push((window, serial, pick));
        Ok(())
    }

    fn answer(&mut self) -> Option<PickAnswer> {
        self.answers.pop_front()
    }
}

type Test = Harness<Paint<Fake>>;

fn paint_with(fake: Fake) -> Paint<Fake> {
    Paint::new(fake, DATA)
}

fn harness_scaled(fake: Fake, factor: u32) -> Test {
    Harness::with_scale(paint_with(fake), settings(), factor)
}

fn harness() -> Test {
    harness_scaled(Fake::default(), 1)
}

/// The picker answers: the answer is given to the app, and the notification the program would
/// send for it comes.
fn answer(h: &mut Test, a: PickAnswer) {
    h.app_mut().disk_mut().answers.push_back(a);
    h.send(Event::Notified(1 << PICKED));
}

/// Clicks a tool on the toolbar (the toolbar starts at the window's left edge, under the menu
/// bar).
fn choose(h: &mut Test, tool: Tool) {
    let (x, y) = tool_centre(tool);
    h.click(x, MENU + y);
}

/// Opens a menu with the pointer and clicks one of its rows.
fn menu(h: &mut Test, title: (i32, i32), row: &str) {
    h.click(title.0, title.1);
    assert!(h.popup().is_some(), "the menu opened");
    h.click_on(row);
}

/// Draws with the left button: down at the first point, moving through the rest, up at the last.
/// The points are in picture pixels, and the picture is at the top left of the window (not
/// scrolled).
fn stroke(h: &mut Test, points: &[(i32, i32)]) {
    stroke_from(h, (0, TOP), points);
}

/// The same, with the picture's top left corner at `origin` in the window.
fn stroke_from(h: &mut Test, origin: (i32, i32), points: &[(i32, i32)]) {
    h.move_to(origin.0 + points[0].0, origin.1 + points[0].1);
    h.press(LEFT);
    for p in &points[1..] {
        h.move_to(origin.0 + p.0, origin.1 + p.1);
    }
    h.release(LEFT);
}

/// Where the picture's top left corner is in the window now: off to the left and above while it
/// is scrolled.
fn picture_origin(h: &Test) -> (i32, i32) {
    let r = h.find("picture").unwrap().1.rect;
    (r.x, r.y)
}

/// The scroll area's rectangle and how far it is scrolled, from its description.
fn scroll_area(h: &Test) -> (pbr_sandstone::Rect, (i32, i32)) {
    let d = h
        .describe(WindowId::MAIN)
        .into_iter()
        .find(|d| d.what.role == "scroll")
        .expect("a scroll area");
    let (x, y) = d.what.value.split_once(',').unwrap();
    (d.rect, (x.parse().unwrap(), y.parse().unwrap()))
}

/// What the picture should be after a stroke through `points` (in picture pixels) in `colour`
/// with a brush of radius `r`, worked out the plain way: every pixel within `r` of a point on
/// the line between each pair is coloured. A pixel is within a disc of radius `r` when its
/// squared distance is at most `r * r`; the program works along each row with a square root
/// instead, and the two must agree. The lines in these tests are horizontal, vertical or exactly
/// diagonal, where stepping along the longer side is Bresenham's line.
fn model(base: &[u32], points: &[(i32, i32)], colour: u32, r: i32) -> Vec<u32> {
    let mut stamps = vec![points[0]];
    for pair in points.windows(2) {
        let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
        let n = (x1 - x0).abs().max((y1 - y0).abs());
        for i in 1..=n {
            stamps.push((x0 + (x1 - x0) * i / n, y0 + (y1 - y0) * i / n));
        }
    }
    let mut pixels = base.to_vec();
    for (cx, cy) in stamps {
        for y in (cy - r).max(0)..=(cy + r).min(PICTURE_HEIGHT as i32 - 1) {
            for x in (cx - r).max(0)..=(cx + r).min(PICTURE_WIDTH as i32 - 1) {
                if (x - cx) * (x - cx) + (y - cy) * (y - cy) <= r * r {
                    pixels[y as usize * PICTURE_WIDTH + x as usize] = colour;
                }
            }
        }
    }
    pixels
}

fn white() -> Vec<u32> {
    vec![WHITE; PICTURE_WIDTH * PICTURE_HEIGHT]
}

/// The text of the dialog on show, if there is one.
fn dialog_text(h: &Test) -> Option<String> {
    let id = h.dialog()?;
    // Labels that wrap give a line each; join them back into words.
    let words: Vec<String> = h
        .describe(id)
        .iter()
        .filter(|d| d.what.role == "label")
        .map(|d| d.what.label.clone())
        .collect();
    Some(words.join(" "))
}

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/pictures/paint")
}

// ---- The toolbar. ----

#[test]
fn every_tool_is_where_1_3_had_it() {
    // 1.3: swatch i at 8 + 23 i, 20 wide; sizes from 8 + 13 * 23 + 8 = 315, 27 apart, 26 wide.
    assert_eq!(tool_at(8, 10), Some(Tool::Colour(0)));
    assert_eq!(tool_at(27, 10), Some(Tool::Colour(0)));
    assert_eq!(tool_at(28, 10), None);
    assert_eq!(tool_at(31, 36), Some(Tool::Colour(1)));
    assert_eq!(tool_at(8 + 12 * 23 + 19, 0), Some(Tool::Colour(12)));
    assert_eq!(tool_at(314, 10), None);
    assert_eq!(tool_at(315, 10), Some(Tool::Size(0)));
    assert_eq!(tool_at(315 + 27 * 3 + 25, 10), Some(Tool::Size(3)));
    assert_eq!(tool_at(315 + 27 * 3 + 26, 10), None);
    // Below the toolbar isn't a tool, nor is above it.
    assert_eq!(tool_at(10, 37), None);
    assert_eq!(tool_at(10, -1), None);
    for i in 0..13 {
        let (x, y) = tool_centre(Tool::Colour(i));
        assert_eq!(tool_at(x, y), Some(Tool::Colour(i)));
    }
    for i in 0..4 {
        let (x, y) = tool_centre(Tool::Size(i));
        assert_eq!(tool_at(x, y), Some(Tool::Size(i)));
    }
}

#[test]
fn choosing_a_colour_and_a_size() {
    let mut h = harness();
    assert_eq!((h.app().colour(), h.app().size()), (0, 1));
    assert_eq!(h.app_mut().take_log(), ["colour 0 size 1"]);
    choose(&mut h, Tool::Colour(3));
    choose(&mut h, Tool::Size(3));
    assert_eq!((h.app().colour(), h.app().size()), (3, 3));
    assert_eq!(h.app_mut().take_log(), ["colour 3 size 1", "colour 3 size 3"]);
    // The same again changes nothing, and says nothing.
    choose(&mut h, Tool::Colour(3));
    assert!(h.app_mut().take_log().is_empty());
    // Clicking between the swatches does nothing.
    h.click(29, 20);
    assert_eq!(h.app().colour(), 3);
}

#[test]
fn the_last_colour_is_kept_and_comes_back() {
    let mut h = harness();
    // A new colour is written in the app's own folder, as its number.
    choose(&mut h, Tool::Colour(9));
    assert_eq!(h.app().disk().files[COLOUR_FILE], b"9\n");
    choose(&mut h, Tool::Size(0));
    assert_eq!(h.app().disk().writes, [COLOUR_FILE]);
    // The next time Paint starts, it is chosen.
    let fake = Fake { files: h.app().disk().files.clone(), ..Fake::default() };
    let again = harness_scaled(fake, 1);
    assert_eq!((again.app().colour(), again.app().size()), (9, 1));
    // Nonsense in the file, or a number that isn't a colour, means the first.
    for text in ["", "red", "13", "-1", "99999999999999999999", "\u{0}\u{1}"] {
        let mut fake = Fake::default();
        fake.files.insert(COLOUR_FILE.into(), text.as_bytes().to_vec());
        assert_eq!(paint_with(fake).colour(), 0, "{text:?}");
    }
    let mut fake = Fake::default();
    fake.files.insert(COLOUR_FILE.into(), b" 12 \n".to_vec());
    assert_eq!(paint_with(fake).colour(), 12);
    // A disk that can't be written to doesn't stop the colour being chosen.
    let mut h = harness_scaled(Fake { full: true, ..Fake::default() }, 1);
    choose(&mut h, Tool::Colour(4));
    assert_eq!(h.app().colour(), 4);
    assert_eq!(
        h.app_mut().take_log().last().unwrap(),
        "couldn't keep the colour: the disk is full"
    );
}

// ---- Drawing. ----

#[test]
fn a_stroke_colours_the_same_picture_pixels_at_1x_and_2x() {
    // Each of the brush sizes, after choosing a colour.
    let points = [(100, 80), (140, 80), (140, 120), (100, 160)];
    for factor in [1, 2] {
        for (size, radius) in BRUSHES.into_iter().enumerate() {
            let mut h = harness_scaled(Fake::default(), factor);
            choose(&mut h, Tool::Colour(3));
            choose(&mut h, Tool::Size(size));
            stroke(&mut h, &points);
            let want = model(&white(), &points, PALETTE[3], radius);
            assert!(h.app().pixels() == want, "scale {factor}, size {size}");
            assert!(h.app().is_dirty());
        }
    }
}

#[test]
fn the_picture_is_600_by_362_pixels_at_any_scale() {
    for factor in [1, 2] {
        let h = harness_scaled(Fake::default(), factor);
        assert_eq!(h.app().pixels().len(), 600 * 362);
        let picture = h.find("picture").unwrap().1.rect;
        assert_eq!((picture.x, picture.y, picture.width, picture.height), (0, 62, 600, 362));
        // The window opens at 600 x 424 (the menu bar, the toolbar and the whole picture),
        // whatever the scale.
        assert_eq!(h.picture(WindowId::MAIN).width, 600 * factor);
        assert_eq!(h.picture(WindowId::MAIN).height, 424 * factor);
    }
}

#[test]
fn a_dab_without_moving_and_strokes_at_the_edges() {
    let mut h = harness();
    choose(&mut h, Tool::Size(3));
    // A press and release in the same place is a dab, cut at the corner.
    stroke(&mut h, &[(0, 0)]);
    let want = model(&white(), &[(0, 0)], PALETTE[0], 18);
    assert!(h.app().pixels() == want);
    // Down the right edge and off the bottom: clipped, nothing wraps round to the other side.
    stroke(&mut h, &[(599, 300), (599, 361)]);
    let want = model(&want, &[(599, 300), (599, 361)], PALETTE[0], 18);
    assert!(h.app().pixels() == want);
    assert_eq!(h.app().pixels()[20 * PICTURE_WIDTH], WHITE, "the left edge was not touched");
}

#[test]
fn moving_without_the_button_draws_nothing_and_a_drag_may_leave_the_window() {
    let mut h = harness();
    h.move_to(100, 100);
    h.move_to(200, 200);
    assert!(h.app().pixels() == white());
    assert!(!h.app().is_dirty());
    // Press in the picture and drag far out of the window, then back.
    h.move_to(300, TOP + 100);
    h.press(LEFT);
    h.move_to(900, TOP + 700);
    h.move_to(300, TOP + 100);
    h.release(LEFT);
    assert!(h.app().pixels() != white());
    // And moving after the release draws nothing more.
    let drawn = h.app().pixels().to_vec();
    h.move_to(50, TOP + 50);
    assert!(h.app().pixels() == drawn);
    // Only the left button draws.
    h.move_to(10, TOP + 10);
    h.press(2);
    h.move_to(20, TOP + 20);
    h.release(2);
    assert!(h.app().pixels() == drawn);
}

#[test]
fn strokes_far_outside_are_safe() {
    let mut paint = paint_with(Fake::default());
    paint.stroke(Stroke::Down(i32::MIN, i32::MAX));
    paint.stroke(Stroke::To(i32::MAX, i32::MIN));
    paint.stroke(Stroke::To(0, 0));
    paint.stroke(Stroke::Up);
    // No stroke is under way: a move does nothing.
    let before = paint.pixels().to_vec();
    paint.stroke(Stroke::To(5, 5));
    assert!(paint.pixels() == before);
    assert_eq!(paint.pixels().len(), PICTURE_WIDTH * PICTURE_HEIGHT);
}

#[test]
fn a_stroke_logs_its_picture_when_it_ends() {
    let mut h = harness();
    assert!(!h.app_mut().take_picture_changed());
    let before = h.app().picture_line();
    // A white picture's checksum: the CRC-32 of 600 * 362 white pixels, 4 bytes each.
    let bytes: Vec<u8> =
        std::iter::repeat_n([0xFF, 0xFF, 0xFF, 0x00], 600 * 362).flatten().collect();
    assert_eq!(before, format!("picture 600x362 crc {:08x}", pbr_crc::crc32(&bytes)));
    h.move_to(100, TOP + 100);
    h.press(LEFT);
    h.move_to(150, TOP + 100);
    assert!(!h.app_mut().take_picture_changed(), "only when the stroke ends");
    h.release(LEFT);
    assert!(h.app_mut().take_picture_changed());
    assert!(!h.app_mut().take_picture_changed());
    assert_ne!(h.app().picture_line(), before);
}

#[test]
fn new_makes_a_white_picture_from_no_file() {
    let mut fake = Fake::default();
    fake.files.insert("/Home/Pictures/rock.bmp".into(), ROCK.to_vec());
    let mut h = harness_scaled(fake, 1);
    menu(&mut h, FILE, "Open…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/rock.bmp".into()));
    assert_eq!(h.app().path(), Some("/Home/Pictures/rock.bmp"));
    stroke(&mut h, &[(10, 10), (20, 20)]);
    assert!(h.app().is_dirty());
    h.app_mut().take_picture_changed();
    h.app_mut().take_log();
    menu(&mut h, FILE, "New");
    assert!(h.app().pixels() == white());
    assert_eq!(h.app().path(), None);
    assert!(!h.app().is_dirty());
    assert!(h.app_mut().take_picture_changed());
    assert_eq!(h.app_mut().take_log(), ["new"]);
    // Ctrl+N does the same.
    stroke(&mut h, &[(10, 10), (20, 20)]);
    assert!(h.app().is_dirty());
    h.shortcut(Shortcut::ctrl('n'));
    assert!(h.app().pixels() == white());
    assert!(!h.app().is_dirty());
    assert_eq!(h.app_mut().take_log(), ["new"]);
}

// ---- The title. ----

#[test]
fn the_title_says_untitled_or_the_file_and_the_bullet_for_unsaved_changes() {
    let mut h = harness();
    assert_eq!(h.app().title(), "Untitled");
    stroke(&mut h, &[(10, 10), (30, 30)]);
    assert_eq!(h.app().title(), "• Untitled");
    menu(&mut h, FILE, "Save");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/Drawing 1.bmp".into()));
    assert_eq!(h.app().title(), "Drawing 1.bmp");
    stroke(&mut h, &[(10, 10), (30, 30)]);
    assert_eq!(h.app().title(), "• Drawing 1.bmp");
}

// ---- Saving. ----

/// What saving the picture as it is should write, as a BMP.
fn bytes_of(h: &Test) -> Vec<u8> {
    pbr_bmp::encode(&pbr_bmp::Picture::new(600, 362, h.app().pixels().to_vec()).unwrap())
}

/// The same as a PNG.
fn png_of(h: &Test) -> Vec<u8> {
    let (w, hh) = h.app().size_of_picture();
    pbr_png::encode_rgb(
        &pbr_png::Picture::new(w as u32, hh as u32, h.app().pixels().to_vec()).unwrap(),
    )
}

#[test]
fn save_asks_for_drawing_n_and_writes_lib_pngs_bytes() {
    let mut h = harness();
    stroke(&mut h, &[(10, 10), (60, 40)]);
    menu(&mut h, FILE, "Save");
    // The picker is asked with the first free name, from the window and the press that asked.
    let asked = &h.app().disk().asked;
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].2, Pick::Save { name: "Drawing 1.png".into() });
    assert!(asked[0].0.is_some() && asked[0].1 != 0);
    assert!(h.app().disk().writes.is_empty(), "nothing is written before the user chooses");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/Drawing 1.png".into()));
    let want = png_of(&h);
    assert_eq!(h.app().disk().files["/Home/Pictures/Drawing 1.png"], want);
    assert_eq!(h.app().path(), Some("/Home/Pictures/Drawing 1.png"));
    assert!(!h.app().is_dirty());
    let log = h.app_mut().take_log();
    assert_eq!(
        log.last().unwrap(),
        &format!("saved /Home/Pictures/Drawing 1.png ({} bytes)", want.len())
    );
    // What was saved reads back as the same pixels, and holds nothing but the needed chunks:
    // no EXIF, no text.
    let back = pbr_png::decode(&want, 1 << 28).unwrap();
    assert_eq!((back.width(), back.height()), (600, 362));
    assert!(back.is_opaque());
    let back: Vec<u32> = back.pixels().iter().map(|p| p & 0xFF_FFFF).collect();
    assert!(back == h.app().pixels());
    let mut at = 8;
    let mut kinds = Vec::new();
    while at < want.len() {
        let len = u32::from_be_bytes(want[at..at + 4].try_into().unwrap()) as usize;
        kinds.push(String::from_utf8_lossy(&want[at + 4..at + 8]).into_owned());
        at += 12 + len;
    }
    assert!(kinds.iter().all(|k| ["IHDR", "IDAT", "IEND"].contains(&k.as_str())), "{kinds:?}");
}

#[test]
fn save_again_writes_without_asking_and_save_as_always_asks() {
    let path = "/Home/Pictures/Drawing 1.bmp";
    let mut h = harness();
    menu(&mut h, FILE, "Save");
    answer(&mut h, PickAnswer::Chosen(path.into()));
    assert_eq!(h.app().disk().asked.len(), 1);
    stroke(&mut h, &[(10, 10), (60, 40)]);
    // The menu row and Ctrl+S both write again.
    menu(&mut h, FILE, "Save");
    h.shortcut(Shortcut::ctrl('s'));
    assert_eq!(h.app().disk().asked.len(), 1, "the picker wasn't asked again");
    assert_eq!(h.app().disk().writes.iter().filter(|p| *p == path).count(), 3);
    let want = bytes_of(&h);
    assert_eq!(h.app().disk().files[path], want);
    assert!(!h.app().is_dirty());
    // Save as asks, offering the file's own name, and the answer is where it goes.
    h.shortcut(Shortcut::ctrl_shift('s'));
    let asked = &h.app().disk().asked;
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[1].2, Pick::Save { name: "Drawing 1.bmp".into() });
    answer(&mut h, PickAnswer::Chosen("/Volumes/USB/copy.bmp".into()));
    assert_eq!(h.app().path(), Some("/Volumes/USB/copy.bmp"));
    assert_eq!(h.app().disk().files["/Volumes/USB/copy.bmp"], want);
    assert_eq!(h.app().title(), "copy.bmp");
}

#[test]
fn the_suggested_name_skips_the_drawings_that_exist() {
    let mut fake = Fake::default();
    for n in [1, 2, 4] {
        fake.files.insert(format!("/Home/Pictures/Drawing {n}.png"), vec![0]);
    }
    let mut h = harness_scaled(fake, 1);
    h.shortcut(Shortcut::ctrl('s'));
    assert_eq!(h.app().disk().asked[0].2, Pick::Save { name: "Drawing 3.png".into() });
}

#[test]
fn cancelling_the_picker_does_nothing_and_it_can_be_asked_again() {
    let mut h = harness();
    stroke(&mut h, &[(10, 10), (60, 40)]);
    menu(&mut h, FILE, "Save");
    // One picker at a time: pressing again while it is open doesn't ask a second.
    menu(&mut h, FILE, "Save");
    menu(&mut h, FILE, "Open…");
    assert_eq!(h.app().disk().asked.len(), 1);
    answer(&mut h, PickAnswer::Cancelled);
    assert!(h.app().disk().writes.is_empty());
    assert!(h.dialog().is_none());
    assert!(h.app().is_dirty());
    menu(&mut h, FILE, "Open…");
    assert_eq!(h.app().disk().asked.len(), 2);
    assert_eq!(h.app().disk().asked[1].2, Pick::Open);
}

#[test]
fn a_disk_that_cant_be_written_says_so() {
    let mut h = harness();
    menu(&mut h, FILE, "Save");
    h.app_mut().disk_mut().full = true;
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/Drawing 1.bmp".into()));
    assert_eq!(dialog_text(&h).as_deref(), Some("Couldn't save the picture. the disk is full."));
    assert_eq!(h.app().path(), None);
    assert_eq!(
        h.app_mut().take_log().last().unwrap(),
        "couldn't save /Home/Pictures/Drawing 1.bmp: the disk is full"
    );
}

#[test]
fn no_picker_or_one_that_fails_says_so() {
    let mut h = harness_scaled(Fake { no_picker: true, ..Fake::default() }, 1);
    menu(&mut h, FILE, "Open…");
    assert_eq!(
        dialog_text(&h).as_deref(),
        Some("Couldn't open the file picker. Rock Art has no file picker.")
    );
    let mut h = harness_scaled(Fake { no_picker: true, ..Fake::default() }, 1);
    menu(&mut h, FILE, "Save");
    assert_eq!(
        dialog_text(&h).as_deref(),
        Some("Couldn't save the picture. Rock Art has no file picker.")
    );
    // A picker that was asked and then failed.
    let mut h = harness();
    menu(&mut h, FILE, "Save");
    answer(&mut h, PickAnswer::Failed("BadPath".into()));
    assert_eq!(dialog_text(&h).as_deref(), Some("Couldn't save the picture. BadPath."));
    // An answer nobody asked for is ignored.
    let mut h = harness();
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/x.bmp".into()));
    assert!(h.dialog().is_none());
    assert!(h.app().disk().writes.is_empty());
}

// ---- Opening. ----

#[test]
fn opening_a_picture_1_3_saved_shows_it() {
    let mut fake = Fake::default();
    fake.files.insert("/Home/Pictures/rock.bmp".into(), ROCK.to_vec());
    let mut h = harness_scaled(fake, 1);
    h.shortcut(Shortcut::ctrl('o'));
    assert_eq!(h.app().disk().asked[0].2, Pick::Open);
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/rock.bmp".into()));
    let rock = pbr_bmp::decode(ROCK).unwrap();
    assert_eq!((rock.width(), rock.height()), (600, 362));
    assert!(h.app().pixels() == rock.pixels());
    assert_eq!(h.app().path(), Some("/Home/Pictures/rock.bmp"));
    assert_eq!(h.app().title(), "rock.bmp");
    assert!(!h.app().is_dirty());
    assert!(h.app_mut().take_picture_changed());
    assert_eq!(h.app_mut().take_log().last().unwrap(), "opened /Home/Pictures/rock.bmp");
    // Saving it again gives the bytes 1.3 wrote.
    menu(&mut h, FILE, "Save");
    assert_eq!(h.app().disk().files["/Home/Pictures/rock.bmp"], ROCK);
}

#[test]
fn the_canvas_is_the_size_of_the_picture_opened() {
    let mut fake = Fake::default();
    let small = pbr_bmp::Picture::new(3, 2, vec![0xff0000, 0x00ff00, 0x0000ff, 1, 2, 3]).unwrap();
    fake.files.insert("/Home/Pictures/small.bmp".into(), pbr_bmp::encode(&small));
    let mut h = harness_scaled(fake, 1);
    menu(&mut h, FILE, "Open…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/small.bmp".into()));
    assert_eq!(h.app().size_of_picture(), (3, 2));
    assert!(h.app().pixels() == [0xff0000, 0x00ff00, 0x0000ff, 1, 2, 3]);
    let r = h.find("picture").unwrap().1.rect;
    assert_eq!((r.width, r.height), (3, 2));
    assert!(h.app().picture_line().starts_with("picture 3x2 crc "));
    // Strokes are cut at its edges, not at the old picture's.
    stroke(&mut h, &[(1, 1)]);
    assert_eq!(h.app().pixels().len(), 6);
    // New is the usual size again.
    menu(&mut h, FILE, "New");
    assert_eq!(h.app().size_of_picture(), (600, 362));
    assert!(h.app().pixels() == white());
}

/// A PNG of `w` x `h` with a pattern, and its pixels (`0x00RRGGBB`).
fn pattern_png(w: u32, h: u32) -> (Vec<u8>, Vec<u32>) {
    let pixels: Vec<u32> = (0..w * h)
        .map(|i| ((((i % w) * 7) & 0xFF) << 16) | ((((i / w) * 5) & 0xFF) << 8) | (i % 251))
        .collect();
    let picture = pbr_png::Picture::new(w, h, pixels.clone()).unwrap();
    (pbr_png::encode_rgb(&picture), pixels)
}

#[test]
fn opening_a_png_a_bmp_and_a_jpeg() {
    let mut fake = Fake::default();
    let (png, pixels) = pattern_png(40, 30);
    fake.files.insert("/Home/Pictures/a.png".into(), png);
    let bmp = pbr_bmp::Picture::new(40, 30, pixels.clone()).unwrap();
    fake.files.insert("/Home/Pictures/B.BMP".into(), pbr_bmp::encode(&bmp));
    let jpg =
        std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/data/jpeg/q95-444.jpg"))
            .unwrap();
    let want =
        pbr_jpeg::decode(&jpg, pbr_jpeg::Options::new(pbr_jpeg::Scale::Full, 1 << 28)).unwrap();
    fake.files.insert("/Home/Pictures/c.jpeg".into(), jpg);
    let mut h = harness_scaled(fake, 1);
    for name in ["a.png", "B.BMP"] {
        menu(&mut h, FILE, "Open…");
        answer(&mut h, PickAnswer::Chosen(format!("/Home/Pictures/{name}")));
        assert_eq!(h.app().size_of_picture(), (40, 30), "{name}");
        assert!(h.app().pixels() == pixels, "{name}");
        assert_eq!(h.app().title(), name);
        assert!(!h.app().is_dirty());
    }
    menu(&mut h, FILE, "Open…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/c.jpeg".into()));
    let (w, hh) = (want.width() as usize, want.height() as usize);
    assert_eq!(h.app().size_of_picture(), (w, hh));
    let rgba = want.rgba();
    for i in [0, w * hh / 2, w * hh - 1] {
        let p = &rgba[i * 4..i * 4 + 3];
        assert_eq!(
            h.app().pixels()[i],
            u32::from(p[0]) << 16 | u32::from(p[1]) << 8 | u32::from(p[2])
        );
    }
}

#[test]
fn transparent_pixels_are_drawn_over_white() {
    let mut fake = Fake::default();
    let picture = pbr_png::Picture::new(3, 1, vec![0x00FF_0000, 0xFF00_FF00, 0x8000_0000]).unwrap();
    fake.files.insert("/Home/Pictures/t.png".into(), pbr_png::encode_rgba(&picture));
    let mut h = harness_scaled(fake, 1);
    menu(&mut h, FILE, "Open…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/t.png".into()));
    // Fully see-through: white. Opaque: itself. Half black: mid grey.
    assert_eq!(h.app().pixels()[0], WHITE);
    assert_eq!(h.app().pixels()[1], 0x00FF00);
    assert_eq!(h.app().pixels()[2], 0x7F7F7F);
}

#[test]
fn a_picture_bigger_than_the_window_scrolls_and_can_be_drawn_on() {
    let mut fake = Fake::default();
    let (png, _) = pattern_png(1500, 900);
    fake.files.insert("/Home/Pictures/big.png".into(), png);
    let mut h = harness_scaled(fake, 1);
    menu(&mut h, FILE, "Open…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/big.png".into()));
    assert_eq!(h.app().size_of_picture(), (1500, 900));
    let (_, off) = scroll_area(&h);
    assert_eq!(off, (0, 0));
    assert_eq!(picture_origin(&h), (0, 62));
    // Page to the bottom right with the bars and the wheel.
    for _ in 0..4 {
        let (area, _) = scroll_area(&h);
        h.click(area.x + area.width - 20, area.y + area.height - 6);
    }
    let (area, _) = scroll_area(&h);
    h.scroll(area.x + 100, area.y + 100, 400);
    let (_, off) = scroll_area(&h);
    assert!(off.0 > 0 && off.1 > 0, "scrolled: {off:?}");
    let origin = picture_origin(&h);
    assert_eq!(origin, (-off.0, 62 - off.1));
    // Draw on a part that was far off screen: the pixels are the picture's, not the window's.
    let before = h.app().pixels().to_vec();
    let x = (area.width - 100 - origin.0).min(1499);
    let y = (area.height - 80 + off.1).min(899);
    stroke_from(&mut h, origin, &[(x, y), (x - 20, y - 20)]);
    let w = 1500usize;
    assert_eq!(h.app().pixels()[y as usize * w + x as usize], PALETTE[0]);
    assert_ne!(before[y as usize * w + x as usize], PALETTE[0]);
    assert_eq!(h.app().pixels()[0], before[0], "the top left is as it was");
    assert!(h.app().is_dirty());
}

#[test]
fn a_full_screen_screenshot_opens_whole() {
    for (w, hh) in [(1024u32, 768u32), (3584, 1600)] {
        let mut fake = Fake::default();
        let pixels = vec![0x336699; (w * hh) as usize];
        let picture = pbr_png::Picture::new(w, hh, pixels).unwrap();
        fake.files.insert("/Home/Pictures/shot.png".into(), pbr_png::encode_rgb(&picture));
        let mut h = harness_scaled(fake, 1);
        menu(&mut h, FILE, "Open…");
        answer(&mut h, PickAnswer::Chosen("/Home/Pictures/shot.png".into()));
        assert_eq!(h.app().size_of_picture(), (w as usize, hh as usize));
        assert!(h.app().pixels().iter().all(|&p| p == 0x336699));
        let r = h.find("picture").unwrap().1.rect;
        assert_eq!((r.width, r.height), (w as i32, hh as i32));
    }
}

#[test]
fn a_picture_with_too_many_pixels_is_refused_before_it_is_decoded() {
    let mut fake = Fake::default();
    // 16,384 x 1,000 is within a side's limit but over the pixel limit, and cheap to make.
    let picture = pbr_png::Picture::new(16_384, 1_000, vec![0xFFFFFF; 16_384_000]).unwrap();
    fake.files.insert("/Home/Pictures/long.png".into(), pbr_png::encode_rgb(&picture));
    let mut h = harness_scaled(fake, 1);
    menu(&mut h, FILE, "Open…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/long.png".into()));
    let text = dialog_text(&h).unwrap();
    assert!(
        text.starts_with("long.png isn't a picture Rock Art can open: it is 16384 x 1000"),
        "{text}"
    );
    assert_eq!(h.app().size_of_picture(), (600, 362));
}

#[test]
fn a_file_paint_cant_open_says_so_and_changes_nothing() {
    let mut fake = Fake::default();
    fake.files.insert("/Home/Pictures/bad.bmp".into(), b"This is not a bitmap.".to_vec());
    fake.files.insert("/Home/Pictures/bad.png".into(), b"This is not a PNG at all.".to_vec());
    fake.files.insert("/Home/Pictures/bad.jpg".into(), b"This is not a JPEG at all.".to_vec());
    let (mut cut, _) = pattern_png(50, 50);
    cut.truncate(cut.len() / 2);
    fake.files.insert("/Volumes/USB/cut.png".into(), cut);
    fake.files.insert("/Home/Pictures/notes.txt".into(), b"words".to_vec());
    fake.files.insert("/Home/Pictures/huge.png".into(), vec![0; MAX_FILE + 1]);
    let mut h = harness_scaled(fake, 1);
    stroke(&mut h, &[(10, 10), (30, 30)]);
    let drawn = h.app().pixels().to_vec();
    for path in [
        "/Home/Pictures/bad.bmp",
        "/Home/Pictures/bad.png",
        "/Home/Pictures/bad.jpg",
        "/Volumes/USB/cut.png",
    ] {
        menu(&mut h, FILE, "Open…");
        answer(&mut h, PickAnswer::Chosen(path.into()));
        let name = base_name(path);
        let text = dialog_text(&h).unwrap_or_default();
        assert!(text.starts_with(&format!("{name} isn't a picture Rock Art can open: ")), "{text}");
        // OK closes it; the picture and what it came from are as they were.
        h.click_on("OK");
        assert!(h.dialog().is_none());
        assert!(h.app().pixels() == drawn);
        assert_eq!(h.app().path(), None);
    }
    // Not a kind of picture by its name: refused, naming the kinds.
    menu(&mut h, FILE, "Open…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/notes.txt".into()));
    assert_eq!(
        dialog_text(&h).as_deref(),
        Some("notes.txt isn't a picture Rock Art can open. It opens .png, .jpg and .bmp files.")
    );
    h.click_on("OK");
    // Bigger than the most it reads: refused without reading.
    menu(&mut h, FILE, "Open…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/huge.png".into()));
    assert_eq!(
        dialog_text(&h).as_deref(),
        Some("huge.png is too big for Rock Art, which opens files up to 8 MiB.")
    );
    h.click_on("OK");
    // A file that can't be read at all.
    menu(&mut h, FILE, "Open…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/gone.png".into()));
    assert_eq!(dialog_text(&h).as_deref(), Some("Couldn't open gone.png. not found."));
    let log = h.app_mut().take_log();
    assert!(log.iter().any(|l| l.starts_with("couldn't open /Home/Pictures/gone.png")));
    assert!(h.app().pixels() == drawn);
}

#[test]
fn save_as_bmp_and_png_by_the_name_typed() {
    let mut h = harness();
    stroke(&mut h, &[(10, 10), (60, 40)]);
    menu(&mut h, FILE, "Save as…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/pic.bmp".into()));
    assert_eq!(h.app().disk().files["/Home/Pictures/pic.bmp"], bytes_of(&h));
    // Save keeps the format of the file now open.
    stroke(&mut h, &[(70, 70), (90, 90)]);
    menu(&mut h, FILE, "Save");
    assert_eq!(h.app().disk().files["/Home/Pictures/pic.bmp"], bytes_of(&h));
    assert_eq!(h.app().disk().asked.len(), 1);
    // Another name, as PNG (upper case is fine).
    menu(&mut h, FILE, "Save as…");
    assert_eq!(h.app().disk().asked[1].2, Pick::Save { name: "pic.bmp".into() });
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/pic2.PNG".into()));
    assert_eq!(h.app().disk().files["/Home/Pictures/pic2.PNG"], png_of(&h));
    // JPEG isn't written: a name that says so is refused, and nothing is created.
    menu(&mut h, FILE, "Save as…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/pic.jpg".into()));
    assert!(dialog_text(&h).unwrap().starts_with("Rock Art saves .png or .bmp pictures"));
    assert!(!h.app().disk().files.contains_key("/Home/Pictures/pic.jpg"));
    assert_eq!(h.app().path(), Some("/Home/Pictures/pic2.PNG"));
    assert!(h.app().pixels().len() == 600 * 362, "the picture is still there");
}

#[test]
fn a_jpeg_is_saved_as_a_png_beside_it() {
    let jpg =
        std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/data/jpeg/q95-444.jpg"))
            .unwrap();
    let mut fake = Fake::default();
    fake.files.insert("/Home/Pictures/photo.jpg".into(), jpg.clone());
    let mut h = harness_scaled(fake, 1);
    menu(&mut h, FILE, "Open…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/photo.jpg".into()));
    stroke(&mut h, &[(2, 2), (5, 5)]);
    menu(&mut h, FILE, "Save");
    assert_eq!(h.app().disk().asked.len(), 1, "only the Open");
    assert_eq!(h.app().disk().files["/Home/Pictures/photo.jpg"], jpg, "the JPEG is untouched");
    assert_eq!(h.app().disk().files["/Home/Pictures/photo.png"], png_of(&h));
    assert_eq!(h.app().path(), Some("/Home/Pictures/photo.png"));
    assert_eq!(h.app().title(), "photo.png");
    // With a photo.png there already, Paint asks (with the name) rather than replacing it.
    let mut fake = Fake::default();
    fake.files.insert("/Home/Pictures/photo.jpg".into(), jpg);
    fake.files.insert("/Home/Pictures/photo.png".into(), vec![1, 2, 3]);
    let mut h = harness_scaled(fake, 1);
    menu(&mut h, FILE, "Open…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/photo.jpg".into()));
    menu(&mut h, FILE, "Save");
    assert_eq!(h.app().disk().asked[1].2, Pick::Save { name: "photo.png".into() });
    assert_eq!(h.app().disk().files["/Home/Pictures/photo.png"], [1, 2, 3]);
}

#[test]
fn saving_over_a_file_someone_changed_asks_what_to_do() {
    let path = "/Home/Pictures/pic.png";
    let mut h = harness();
    menu(&mut h, FILE, "Save");
    answer(&mut h, PickAnswer::Chosen(path.into()));
    stroke(&mut h, &[(10, 10), (60, 40)]);
    // Something else changes the file.
    h.app_mut().disk_mut().versions.insert(path.into(), 99);
    h.app_mut().disk_mut().files.insert(path.into(), vec![9]);
    menu(&mut h, FILE, "Save");
    assert!(dialog_text(&h).unwrap().contains("pic.png was changed by something else"));
    assert_eq!(h.app().disk().files[path], [9], "nothing was written");
    // Overwrite writes ours.
    h.click_on("Overwrite");
    assert_eq!(h.app().disk().files[path], png_of(&h));
    assert!(!h.app().is_dirty());
    // Again, then Reload: the file as it is, our changes let go.
    stroke(&mut h, &[(100, 100), (160, 140)]);
    let mine = h.app().pixels().to_vec();
    h.app_mut().disk_mut().versions.insert(path.into(), 500);
    let (png, theirs) = pattern_png(20, 10);
    h.app_mut().disk_mut().files.insert(path.into(), png);
    menu(&mut h, FILE, "Save");
    h.click_on("Reload");
    assert!(h.app().pixels() == theirs);
    assert_ne!(h.app().pixels(), &mine[..]);
    assert!(!h.app().is_dirty());
    // And "Save a copy…" goes to the picker.
    stroke(&mut h, &[(5, 5), (8, 8)]);
    h.app_mut().disk_mut().versions.insert(path.into(), 600);
    menu(&mut h, FILE, "Save");
    h.click_on("Save a copy…");
    assert_eq!(h.app().disk().asked.last().unwrap().2, Pick::Save { name: "pic.png".into() });
}

#[test]
fn a_file_the_program_was_started_with_opens_at_the_start() {
    let mut fake = Fake::default();
    fake.files.insert("/Home/Pictures/rock.bmp".into(), ROCK.to_vec());
    let paint = paint_with(fake).with_file("/Home/Pictures/rock.bmp");
    let h = Harness::new(paint, settings());
    assert!(h.app().pixels() == pbr_bmp::decode(ROCK).unwrap().pixels());
    assert_eq!(h.app().title(), "rock.bmp");
    // One that can't be opened says so, and Paint starts with a white picture.
    let paint = paint_with(Fake::default()).with_file("/Home/Pictures/nothing.bmp");
    let h = Harness::new(paint, settings());
    assert!(h.app().pixels() == white());
    assert_eq!(dialog_text(&h).as_deref(), Some("Couldn't open nothing.bmp. not found."));
}

// ---- The clipboard. ----

#[test]
fn copy_and_paste() {
    let mut h = harness();
    // Nothing on the clipboard: Ctrl+V does nothing.
    h.shortcut(Shortcut::ctrl('v'));
    assert!(h.app().pixels() == white());
    assert!(!h.app().is_dirty());
    choose(&mut h, Tool::Colour(6));
    stroke(&mut h, &[(100, 100), (200, 100)]);
    let drawn = h.app().pixels().to_vec();
    h.shortcut(Shortcut::ctrl('c'));
    let (w, hh, pixels) = h.clipboard_picture().expect("the picture was copied");
    assert_eq!((w, hh), (600, 362));
    assert_eq!(pixels, drawn);
    // Clear, then paste: the picture is back, and it needs saving.
    menu(&mut h, FILE, "New");
    assert!(!h.app().is_dirty());
    h.app_mut().take_picture_changed();
    h.shortcut(Shortcut::ctrl('v'));
    assert!(h.app().pixels() == drawn);
    assert!(h.app().is_dirty());
    assert!(h.app_mut().take_picture_changed());
}

#[test]
fn a_pasted_picture_goes_on_the_top_left_cut_to_fit() {
    let mut paint = paint_with(Fake::default());
    // 2 x 2 on a white picture: only that corner changes.
    paint.paste_pixels(2, 2, &[1, 2, 3, 4]);
    assert_eq!(&paint.pixels()[..3], [1, 2, WHITE]);
    assert_eq!(&paint.pixels()[PICTURE_WIDTH..PICTURE_WIDTH + 3], [3, 4, WHITE]);
    assert!(paint.pixels()[2 * PICTURE_WIDTH..].iter().all(|&p| p == WHITE));
    // Wider and taller than the picture: cut, and nothing runs into the next row.
    let (w, h) = (PICTURE_WIDTH as u32 + 5, PICTURE_HEIGHT as u32 + 5);
    let big: Vec<u32> = (0..w * h).map(|i| 0xFF00_0000 | i).collect();
    paint.paste_pixels(w, h, &big);
    assert_eq!(paint.pixels()[0], 0);
    assert_eq!(paint.pixels()[PICTURE_WIDTH - 1], PICTURE_WIDTH as u32 - 1, "alpha is dropped");
    assert_eq!(paint.pixels()[PICTURE_WIDTH], w);
    assert_eq!(paint.pixels().len(), PICTURE_WIDTH * PICTURE_HEIGHT);
    let last = (PICTURE_HEIGHT as u32 - 1) * w + PICTURE_WIDTH as u32 - 1;
    assert_eq!(*paint.pixels().last().unwrap(), last);
}

// ---- The look. ----

#[test]
fn the_menu_bar_and_toolbar_are_where_they_should_be() {
    let h = harness();
    let lines = h.describe_lines(WindowId::MAIN);
    assert!(
        lines.iter().any(|l| l.starts_with("menu bar \"File|Edit\" at 0,0 size 600x24")),
        "{lines:?}"
    );
    // The toolbar is 1.3's, under the menu bar; it has no buttons any more.
    let tools = h.find("tools").unwrap().1.rect;
    assert_eq!((tools.x, tools.y, tools.width, tools.height), (0, 24, 432, 37));
    for label in ["Open", "Save", "Clear"] {
        assert!(h.find(label).is_none(), "{label}");
    }
}

#[test]
fn the_menus_show_their_shortcuts_and_each_row_works() {
    let mut h = harness();
    h.click(FILE.0, FILE.1);
    let rows: Vec<(String, String)> =
        h.describe(h.popup().unwrap()).into_iter().map(|d| (d.what.label, d.what.value)).collect();
    let want =
        [("New", "Ctrl+N"), ("Open…", "Ctrl+O"), ("Save", "Ctrl+S"), ("Save as…", "Ctrl+Shift+S")];
    assert_eq!(rows, want.map(|(a, b)| (a.to_string(), b.to_string())));
    h.key(Key::Escape);
    h.click(EDIT.0, EDIT.1);
    let rows: Vec<(String, String)> =
        h.describe(h.popup().unwrap()).into_iter().map(|d| (d.what.label, d.what.value)).collect();
    assert_eq!(
        rows,
        [("Copy".to_string(), "Ctrl+C".to_string()), ("Paste".to_string(), "Ctrl+V".to_string())]
    );
    h.key(Key::Escape);
    // (A press on a title just after its menu closed is taken as the press that closed it.)
    h.advance(200);
    // Edit > Copy and Paste with the pointer.
    stroke(&mut h, &[(100, 100), (200, 100)]);
    let drawn = h.app().pixels().to_vec();
    menu(&mut h, EDIT, "Copy");
    assert_eq!(h.clipboard_picture().unwrap().2, drawn);
    menu(&mut h, FILE, "New");
    menu(&mut h, EDIT, "Paste");
    assert!(h.app().pixels() == drawn);
}

#[test]
fn save_as_through_the_menu_asks_even_when_there_is_a_file() {
    let path = "/Home/Pictures/Drawing 1.bmp";
    let mut h = harness();
    menu(&mut h, FILE, "Save");
    answer(&mut h, PickAnswer::Chosen(path.into()));
    assert_eq!(h.app().disk().asked.len(), 1);
    stroke(&mut h, &[(10, 10), (60, 40)]);
    menu(&mut h, FILE, "Save as…");
    let asked = &h.app().disk().asked;
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[1].2, Pick::Save { name: "Drawing 1.bmp".into() });
    assert!(asked[1].0.is_some() && asked[1].1 != 0);
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/copy.bmp".into()));
    assert_eq!(h.app().path(), Some("/Home/Pictures/copy.bmp"));
    assert_eq!(h.app().disk().files["/Home/Pictures/copy.bmp"], bytes_of(&h));
}

// ---- The window's size, and scrolling. ----

/// Scrolls the picture to its bottom right corner: a click in the horizontal bar's track beyond
/// the thumb pages right, and the wheel goes down.
fn scroll_to_the_end(h: &mut Test) {
    for _ in 0..4 {
        let (area, _) = scroll_area(h);
        h.click(area.x + area.width - 20, area.y + area.height - 6);
    }
    let (area, _) = scroll_area(h);
    h.scroll(area.x + 100, area.y + 100, 50);
}

#[test]
fn the_smallest_window_fits_a_small_screen_and_scrolls_the_picture() {
    // A 1024 x 768 screen at a scale of 2 is 512 x 384 logical pixels; the title bar is about
    // 24 of them.
    assert!(MIN_SIZE.0 <= 512 && MIN_SIZE.1 + 24 <= 384);
    assert!(MIN_SIZE.0 as i32 >= TOOLS_WIDTH, "the whole toolbar shows");
    assert!(settings().resizable);
    assert_eq!(settings().min_size, MIN_SIZE);
    for factor in [1, 2] {
        let mut h = harness_scaled(Fake::default(), factor);
        // Whole picture: no bars.
        let (area, off) = scroll_area(&h);
        assert_eq!((off, area.width, area.height), ((0, 0), 600, 362));
        h.resize(MIN_SIZE.0, MIN_SIZE.1);
        let (area, off) = scroll_area(&h);
        assert_eq!(off, (0, 0));
        assert_eq!((area.x, area.y, area.width, area.height), (0, 62, 440, 220 - 62));
        // The toolbar still works at the smallest size: the last size is in reach.
        choose(&mut h, Tool::Size(3));
        assert_eq!(h.app().size(), 3);
        choose(&mut h, Tool::Size(1));
        // Scrolled right and down to the end: the picture's corner is at the viewport's.
        scroll_to_the_end(&mut h);
        let (area, off) = scroll_area(&h);
        assert_eq!(off, (600 + 12 - 440, 362 + 12 - 158), "scrolled to the end");
        let origin = picture_origin(&h);
        assert_eq!(origin, (-off.0, 62 - off.1));
        // A stroke near the picture's bottom right colours those picture pixels.
        let points = [(520, 300), (580, 300), (580, 340)];
        stroke_from(&mut h, origin, &points);
        let want = model(&white(), &points, PALETTE[0], BRUSHES[1]);
        assert!(h.app().pixels() == want, "scale {factor}");
        assert!(h.app().pixels()[340 * 600 + 580] != WHITE);
        assert!(area.contains(origin.0 + 580, origin.1 + 340));
    }
}

#[test]
fn a_drag_in_a_scrolled_picture_clips_to_the_picture() {
    let mut h = harness();
    h.resize(MIN_SIZE.0, MIN_SIZE.1);
    scroll_to_the_end(&mut h);
    let origin = picture_origin(&h);
    choose(&mut h, Tool::Size(3));
    // Down in the picture, then out past the right and bottom of the window and back.
    h.move_to(origin.0 + 590, origin.1 + 350);
    h.press(LEFT);
    h.move_to(origin.0 + 690, origin.1 + 450);
    h.move_to(origin.0 + 590, origin.1 + 350);
    h.release(LEFT);
    let want = model(&white(), &[(590, 350), (690, 450), (590, 350)], PALETTE[0], 18);
    assert!(h.app().pixels() == want);
    assert_eq!(h.app().pixels().len(), 600 * 362);
}

#[test]
fn a_window_bigger_than_the_picture_has_it_at_the_top_left_with_no_bars() {
    let mut h = harness();
    h.resize(900, 700);
    let (area, off) = scroll_area(&h);
    assert_eq!((off, area.width, area.height), ((0, 0), 900, 700 - 62));
    assert_eq!(picture_origin(&h), (0, 62));
    let r = h.find("picture").unwrap().1.rect;
    assert_eq!((r.width, r.height), (600, 362));
    // Strokes land where they are pointed at.
    let points = [(100, 100), (300, 100), (300, 200)];
    stroke_from(&mut h, (0, 62), &points);
    assert!(h.app().pixels() == model(&white(), &points, PALETTE[0], BRUSHES[1]));
    // On the paper beside the picture, a press does nothing.
    let drawn = h.app().pixels().to_vec();
    stroke_from(&mut h, (0, 62), &[(700, 100), (750, 150)]);
    assert!(h.app().pixels() == drawn);
}

#[test]
fn plain_keys_do_nothing_and_shift_makes_save_as() {
    let mut h = harness();
    h.key(Key::Enter);
    h.type_text("s");
    assert!(h.app().disk().asked.is_empty());
    h.shortcut(Shortcut::ctrl_shift('s'));
    assert_eq!(h.app().disk().asked.len(), 1);
}

#[test]
fn how_it_looks() {
    for (factor, name) in [(1, "paint-1x"), (2, "paint-2x")] {
        let h = harness_scaled(Fake::default(), factor);
        h.check_window_picture_in(WindowId::MAIN, &dir(), name);
    }
    // After strokes in chosen colours and sizes, with the colour's ring and the size's
    // highlight moved to match.
    let mut h = harness();
    choose(&mut h, Tool::Colour(9));
    choose(&mut h, Tool::Size(3));
    stroke(&mut h, &[(120, 100), (220, 140), (330, 90), (450, 200)]);
    choose(&mut h, Tool::Colour(3));
    choose(&mut h, Tool::Size(2));
    stroke(&mut h, &[(80, 250), (300, 300), (520, 250)]);
    h.check_window_picture_in(WindowId::MAIN, &dir(), "paint-drawn-1x");
    // The smallest window, scrolled part way: down a little and right a page, with a stroke on
    // the part that shows.
    let mut h = harness();
    h.resize(MIN_SIZE.0, MIN_SIZE.1);
    choose(&mut h, Tool::Colour(9));
    choose(&mut h, Tool::Size(2));
    let (area, _) = scroll_area(&h);
    h.click(area.x + area.width - 20, area.y + area.height - 6);
    h.scroll(area.x + 100, area.y + 100, 3);
    let origin = picture_origin(&h);
    stroke_from(&mut h, origin, &[(350, 150), (450, 200), (520, 130)]);
    h.check_window_picture_in(WindowId::MAIN, &dir(), "paint-small-1x");
}

#[test]
fn how_a_bigger_picture_looks() {
    // A 1024 x 768 screenshot-sized picture in the usual window: both scroll bars, the top
    // left showing.
    let mut fake = Fake::default();
    let (w, hh) = (1024u32, 768u32);
    let pixels: Vec<u32> = (0..w * hh)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let grid = if x % 64 == 0 || y % 64 == 0 { 0x20 } else { 0 };
            ((x * 255 / w) << 16) | ((y * 255 / hh) << 8) | (0x80 + grid)
        })
        .collect();
    let picture = pbr_png::Picture::new(w, hh, pixels).unwrap();
    fake.files.insert("/Home/Pictures/shot.png".into(), pbr_png::encode_rgb(&picture));
    let mut h = harness_scaled(fake, 1);
    menu(&mut h, FILE, "Open…");
    answer(&mut h, PickAnswer::Chosen("/Home/Pictures/shot.png".into()));
    h.check_window_picture_in(WindowId::MAIN, &dir(), "paint-bigger-1x");
}
