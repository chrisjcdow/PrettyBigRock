// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Paint (docs/design/0026-apps-m6-tests-and-stages.md, section 1): PrettyBigRock 1.3's drawing
//! program as a sandstone app, tested on the host.
//!
//! It does everything 1.3's Paint did (`paint_*` in `classic/kernel/apps.c`): a white picture
//! 600 x 362 pixels to draw on with a round brush, 13 colours and 4 brush sizes in a toolbar,
//! **Open**, **Save** and **Clear** (now **New**, in a File menu). On top of that it has what
//! note 0026 adds: the file picker for opening and saving anywhere the user chooses, Save as,
//! copying and pasting the picture, a "•" in the title while there are unsaved changes, a file
//! to open when it is started, and the last colour chosen remembered. And note 0040 (section
//! 5): it opens PNG (`lib/png`), JPEG (`lib/jpeg`) and Windows bitmaps (`lib/bmp`), the canvas
//! is the size of the picture opened, and it saves PNG (or BMP, if the file is one or the user
//! names it so). It never writes JPEG, and what it writes carries no metadata.
//!
//! **Files and the file picker are reached only through the [`Disk`] trait**, so that this
//! library has no files in it: the program (`main.rs`) implements it over `lib/files` and the
//! picker, and the tests over a pretend disk. Everything that matters here, including what
//! the dialogs say, is therefore tested on the host.
//!
//! A word on the window. 1.3's window was 600 x 400 with a 38-pixel toolbar and could not be
//! resized, so it did not fit a small screen. This one opens at the size that shows the whole
//! picture (a menu bar, the toolbar and the picture, in *logical pixels*, the units sandstone
//! lays out in), and can be made smaller, down to [`MIN_SIZE`]; the picture is then in a
//! scrolling area (sandstone's `Scroll`) with scroll bars and the mouse wheel; the same when a
//! picture opened is bigger than the window (a screenshot, a photo). On a screen with a scale of
//! 2 each logical pixel is 2 x 2 real ones, and each pixel of the picture is shown that way too:
//! **a new picture is always 600 x 362 pixels**, and an opened one is exactly its own size, so
//! a saved file is the same at any scale. The
//! buttons Open, Save and Clear of 1.3's toolbar are now the File and Edit menus (which show
//! the keyboard shortcuts); **New** is 1.3's Clear.
//!
//! A note on Rust for the newcomer. `#![no_std]` (below, except in tests) means this crate uses
//! only Rust's `core` and `alloc` libraries, not the operating system's `std`, so that it can
//! run as a PrettyBigRock program; `alloc` holds `String`, `Vec` and `format!`, which need a
//! heap. A *trait* is a set of methods a type promises to have: [`Disk`] is the set Paint asks
//! of whatever holds its files, and `Paint<D: Disk>` is "a Paint over any `D` that has them".

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use pbr_draw::{Canvas as DrawCanvas, Colour, Rect};
use pbr_sandstone::event::Button as MouseButton;
use pbr_sandstone::{
    App, Canvas, Column, Context, Dialog, Element, Identify, Length, Menu, MenuBar, MenuItem,
    Panel, Pointer, PointerKind, Row, Scroll, Settings, Shortcut, Space, Theme,
};
use pbr_window::{Cursor, Win};

// ---------------------------------------------------------------------------------------------
// The numbers that make 1.3's Paint
// ---------------------------------------------------------------------------------------------

/// A new picture's width, in picture pixels (1.3's `PW`).
pub const PICTURE_WIDTH: usize = 600;
/// A new picture's height (1.3's `PH - PTOOL`).
pub const PICTURE_HEIGHT: usize = 362;
/// The most pixels a picture may be along either side (note 0040), as in `lib/png`.
pub const MAX_SIDE: usize = 16_384;
/// The most pixels a picture may have in all: 6 Mi, which holds a 3584 x 1600 screenshot (5.7
/// million). Each takes 4 bytes while it is drawn on, and opening one needs the decoder's
/// working memory besides (see [`DECODE_BUDGET`]); it is what fits the manifest's `budget`
/// (`paint.app`).
pub const MAX_PIXELS: usize = 6 * 1024 * 1024;
/// The memory a decoder may use for one picture, in bytes. With the picture already open (up
/// to 24 MiB), the file being read (up to [`MAX_FILE`]) and this, opening stays within
/// `paint.app`'s `budget` of 80M.
pub const DECODE_BUDGET: usize = 44 * 1024 * 1024;
/// The menu bar's height: sandstone's, the theme's control height.
const MENU_BAR_HEIGHT: i32 = Theme::STANDARD.control_height;
/// The window's height when it opens: the menu bar, the toolbar, the line under it, and a new
/// picture.
const WINDOW_HEIGHT: u32 = (MENU_BAR_HEIGHT + TOOLBAR_HEIGHT + 1) as u32 + PICTURE_HEIGHT as u32;
/// The smallest the window can be made, in logical pixels: wide enough for the whole toolbar
/// ([`TOOLS_WIDTH`], 432) and so that, with the title bar, it fits a 512 x 384 screen (a 1024 x
/// 768 one at a scale of 2). Room is left for the picture's scroll bars.
pub const MIN_SIZE: (u32, u32) = (440, 220);
/// The toolbar, without the line under it (1.3's `PTOOL` is this and the line).
const TOOLBAR_HEIGHT: i32 = 37;

/// 1.3's 13 colours, `0xRRGGBB`.
pub const PALETTE: [u32; 13] = [
    0x1b1b1f, 0xffffff, 0x8a8f98, 0xe05252, 0xf29a3a, 0xf5d04a, 0x5cc46a, 0x2f7d43, 0x3aa6a0,
    0x4a8fe0, 0x8e5cc9, 0xe8678f, 0x8a5a35,
];
/// 1.3's four brush radii.
pub const BRUSHES: [i32; 4] = [2, 5, 10, 18];
/// The colour and brush Paint starts with when nothing is remembered (1.3's: the first colour
/// and the second size).
const FIRST_COLOUR: usize = 0;
const FIRST_BRUSH: usize = 1;

/// Where the swatches start and how far apart they are: 1.3's `8 + i * PSWATCH`.
const SWATCH_X: i32 = 8;
const SWATCH_STEP: i32 = 23;
/// A swatch's width, which is also how wide a click on it counts.
const SWATCH_WIDTH: i32 = 20;
/// Where the brush sizes start (after the last swatch and a gap) and how far apart they are.
const SIZES_X: i32 = SWATCH_X + PALETTE.len() as i32 * SWATCH_STEP + 8;
const SIZES_STEP: i32 = 27;
const SIZE_WIDTH: i32 = 26;
/// How wide the toolbar's drawn part is: up to where 1.3's first button started (436), less
/// the gap that was between it and the button.
const TOOLS_WIDTH: i32 = 436 - 4;

/// The ring round the chosen colour (1.3's `0x2f6b55`), a swatch's edge, the highlight behind
/// the chosen brush size, and the dots that show the sizes.
const RING: Colour = Colour::solid(0x2f6b55);
const SWATCH_EDGE: Colour = Colour::solid(0x6b717c);
const SIZE_HIGHLIGHT: Colour = Colour::solid(0xd5d0c6);
const SIZE_DOT: Colour = Colour::solid(0x2a2e38);

/// White, the picture's paper.
const WHITE: u32 = 0x00FF_FFFF;

/// The most a file may be to be opened (8 MiB, as in 1.3; a screenshot or photo as PNG or JPEG
/// is a few).
pub const MAX_FILE: usize = 8 * 1024 * 1024;
/// Where pictures are kept and offered, and where "Drawing N.png" is saved.
pub const PICTURES: &str = "/Home/Pictures";
/// The bit of the event loop's notification that the file picker's answers come through
/// (sandstone's `FilePicker` is given this number; bits 8 to 63 are the app's own).
pub const PICKED: u32 = 9;

/// How far outside the picture a stroke can go, in either direction: a drag that leaves the
/// window still reports where the pointer is, and a line to somewhere far off would only take
/// longer to walk. (Nothing visible changes.)
const REACH: i32 = 4096;

// ---------------------------------------------------------------------------------------------
// What Paint asks of the system
// ---------------------------------------------------------------------------------------------

/// Why a file couldn't be read or written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiskError {
    /// More than the limit given: not a picture Paint will try to open.
    TooBig,
    /// Saving with a version: the file is not at that version any more, something else changed
    /// it (note 0035).
    Changed,
    /// The file system said no, in words ("not found").
    Failed(String),
}

/// What Paint wants the file picker to ask the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    /// A `.png`, `.jpg` or `.bmp` file to open, starting in Pictures.
    Open,
    /// Where to save, starting in Pictures and offering `name`.
    Save {
        /// The file name offered first.
        name: String,
    },
}

/// What the user chose, or why not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickAnswer {
    /// The path of the file chosen. It can be opened by that path.
    Chosen(String),
    /// The user cancelled. Nothing to say about it.
    Cancelled,
    /// The picker couldn't answer, in words.
    Failed(String),
}

/// Everything Paint does with files, and the file picker. Paths are the ones the user sees
/// (`/Home/Pictures/rock.bmp`).
///
/// Paint is a *sandboxed* app (note 0017): it can reach only the folders its manifest and the
/// user gave it, and a file the user picks anywhere else is handed over by the **file picker**,
/// a separate system app (note 0025), as a capability, a right to use that one file. The
/// picker waits for the user, so asking returns at once and the answer comes later: the
/// program tells the app with notification bit [`PICKED`], and [`Disk::answer`] gives it.
pub trait Disk {
    /// Whether a file or folder is at `path`.
    fn exists(&mut self, path: &str) -> bool;
    /// The whole file, if it is at most `max` bytes, and its version (note 0035: opaque bytes
    /// that change whenever the file does; read before the data, so that a change during the
    /// read leaves the older version, and the next save asks).
    fn read(&mut self, path: &str, max: usize) -> Result<(Vec<u8>, Vec<u8>), DiskError>;
    /// Makes the file at `path` (made if it isn't there) hold exactly `data`, durably and in
    /// one step (note 0035, section 2): the old file or the new one, never half of each. With
    /// `expected`, only if the file is still at that version: otherwise nothing is written and
    /// the answer is [`DiskError::Changed`]. Without, whatever the file is now. Answers the
    /// file's new version.
    fn write(
        &mut self,
        path: &str,
        data: &[u8],
        expected: Option<&[u8]>,
    ) -> Result<Vec<u8>, DiskError>;
    /// Asks the file picker. `window` and `serial` are the app's window and the key or button
    /// press that led here (the picker opens only for a recent one). Returns at once; `Err`
    /// says in words why there is no picker to ask.
    fn pick(&mut self, window: Option<Win>, serial: u32, pick: Pick) -> Result<(), String>;
    /// The picker's answer, once it has come (`None` before).
    fn answer(&mut self) -> Option<PickAnswer>;
}

// ---------------------------------------------------------------------------------------------
// The toolbar's geometry, which the tests and the desktop boot's runner use too
// ---------------------------------------------------------------------------------------------

/// What a click on the toolbar's drawn part chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// A colour, by its number in [`PALETTE`].
    Colour(usize),
    /// A brush size, by its number in [`BRUSHES`].
    Size(usize),
}

/// What a click at (`x`, `y`), counted from the toolbar's top left corner, chooses (1.3's
/// `paint_mouse`): any height within the toolbar counts, as in 1.3.
pub fn tool_at(x: i32, y: i32) -> Option<Tool> {
    if !(0..TOOLBAR_HEIGHT).contains(&y) {
        return None;
    }
    let swatch = (0..PALETTE.len() as i32).find(|i| {
        let left = SWATCH_X + i * SWATCH_STEP;
        (left..left + SWATCH_WIDTH).contains(&x)
    });
    if let Some(i) = swatch {
        return Some(Tool::Colour(i as usize));
    }
    (0..BRUSHES.len() as i32)
        .find(|i| {
            let left = SIZES_X + i * SIZES_STEP;
            (left..left + SIZE_WIDTH).contains(&x)
        })
        .map(|i| Tool::Size(i as usize))
}

/// The middle of a tool, counted from the toolbar's top left corner: where to click.
pub fn tool_centre(tool: Tool) -> (i32, i32) {
    match tool {
        Tool::Colour(i) => (SWATCH_X + i as i32 * SWATCH_STEP + SWATCH_WIDTH / 2, 19),
        Tool::Size(i) => (SIZES_X + i as i32 * SIZES_STEP + SIZE_WIDTH / 2, 19),
    }
}

/// The toolbar's drawn part: the colours, the ring round the chosen one, the sizes as dots,
/// the chosen one highlighted. `area` is its rectangle in the window.
fn draw_tools(c: &mut DrawCanvas<'_>, area: Rect, colour: usize, size: usize) {
    for (i, rgb) in PALETTE.iter().enumerate() {
        let x = area.x + SWATCH_X + i as i32 * SWATCH_STEP;
        if i == colour {
            c.fill_round_rect(Rect::new(x - 3, area.y + 6, 26, 26), 5, RING);
        }
        c.fill_round_rect(Rect::new(x, area.y + 9, 20, 20), 4, SWATCH_EDGE);
        c.fill_round_rect(Rect::new(x + 1, area.y + 10, 18, 18), 3, Colour::solid(*rgb));
    }
    for i in 0..BRUSHES.len() {
        let x = area.x + SIZES_X + i as i32 * SIZES_STEP;
        if i == size {
            c.fill_round_rect(Rect::new(x, area.y + 6, 26, 26), 5, SIZE_HIGHLIGHT);
        }
        // The dots are 1.3's: radius 1, 3, 5, 7, whatever the brush's own radius is.
        let r = 1 + 2 * i as i32;
        c.fill_ellipse(Rect::new(x + 13 - r, area.y + 19 - r, 2 * r + 1, 2 * r + 1), SIZE_DOT);
    }
}

/// A file's name: what is after the last `/`.
fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The kinds of picture file Paint knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// `.png`: what Paint saves by default.
    Png,
    /// `.bmp`: Windows bitmaps, 1.3's format.
    Bmp,
    /// `.jpg` or `.jpeg`: opened, never saved.
    Jpeg,
}

impl Format {
    /// The format a file's name says it is (by its extension, in either case), if Paint knows
    /// it.
    pub fn of(path: &str) -> Option<Format> {
        let (_, extension) = base_name(path).rsplit_once('.')?;
        match extension.to_ascii_lowercase().as_str() {
            "png" => Some(Format::Png),
            "bmp" => Some(Format::Bmp),
            "jpg" | "jpeg" => Some(Format::Jpeg),
            _ => None,
        }
    }
}

/// `path` with its extension (if any) changed to `.png`.
fn with_png_extension(path: &str) -> String {
    let name_start = path.len() - base_name(path).len();
    match base_name(path).rfind('.') {
        Some(dot) if dot > 0 => format!("{}.png", &path[..name_start + dot]),
        _ => format!("{path}.png"),
    }
}

/// A picture's pixels (`0xAARRGGBB`, straight alpha) laid on white, as `0x00RRGGBB`: Paint has
/// no transparency, so see-through pixels show the paper. Works in place.
fn over_white(pixels: &mut [u32]) {
    for p in pixels {
        let a = *p >> 24;
        if a == 0xFF {
            *p &= 0x00FF_FFFF;
            continue;
        }
        // Each channel: c * a + 255 * (255 - a), over 255, rounded.
        let mix = |c: u32| (c * a + 255 * (255 - a) + 127) / 255;
        *p = (mix((*p >> 16) & 0xFF) << 16) | (mix((*p >> 8) & 0xFF) << 8) | mix(*p & 0xFF);
    }
}

/// An error from the disk in words (for logs and dialogs).
fn why_text(e: &DiskError) -> String {
    match e {
        DiskError::TooBig => String::from("it is too big"),
        DiskError::Changed => String::from("something else changed it meanwhile"),
        DiskError::Failed(why) => why.clone(),
    }
}

/// Reads a picture file's bytes: its width, height and pixels (`0xAARRGGBB`, straight alpha),
/// or why not in words. Refuses a picture of more than [`MAX_PIXELS`] before decoding it, and
/// the decoders keep to [`DECODE_BUDGET`]. `Result` is Rust's "this or an error" type.
fn decode(format: Format, bytes: &[u8]) -> Result<(usize, usize, Vec<u32>), String> {
    let too_big = |w: u32, h: u32| {
        if w as usize > MAX_SIDE || h as usize > MAX_SIDE || w as usize * h as usize > MAX_PIXELS {
            Err(format!(
                "it is {w} x {h} pixels, more than Rock Art holds ({} million)",
                MAX_PIXELS >> 20
            ))
        } else {
            Ok(())
        }
    };
    match format {
        Format::Png => {
            let (w, h) = pbr_png::info(bytes).map_err(|e| format!("{e}"))?;
            too_big(w, h)?;
            let picture = pbr_png::decode(bytes, DECODE_BUDGET).map_err(|e| format!("{e}"))?;
            Ok((w as usize, h as usize, picture.into_pixels()))
        }
        Format::Jpeg => {
            let info = pbr_jpeg::info(bytes).map_err(|e| format!("{e}"))?;
            too_big(info.width, info.height)?;
            let options = pbr_jpeg::Options::new(pbr_jpeg::Scale::Full, DECODE_BUDGET as u64);
            let picture = pbr_jpeg::decode(bytes, options).map_err(|e| format!("{e}"))?;
            let (w, h) = (picture.width() as usize, picture.height() as usize);
            // The decoder gives bytes R, G, B, A; the picture is a number for each pixel.
            let pixels = picture
                .rgba()
                .chunks_exact(4)
                .map(|p| u32::from_be_bytes([p[3], p[0], p[1], p[2]]))
                .collect();
            Ok((w, h, pixels))
        }
        Format::Bmp => {
            let picture = pbr_bmp::decode(bytes).map_err(|e| format!("{e}"))?;
            let (w, h) = (picture.width(), picture.height());
            too_big(w, h)?;
            // A bitmap has no transparency: its pixels are `0x00RRGGBB`, which would read as
            // fully see-through, so they are made opaque.
            let pixels = picture.pixels().iter().map(|p| p | 0xFF00_0000).collect();
            Ok((w as usize, h as usize, pixels))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The app
// ---------------------------------------------------------------------------------------------

/// What the window's widgets send.
#[derive(Clone, Debug)]
pub enum Message {
    /// A colour or a brush size was clicked.
    Tool(Tool),
    /// The pointer drew on the picture.
    Stroke(Stroke),
    /// File > Open (Ctrl+O): the file picker.
    Open,
    /// File > Save (Ctrl+S): to the file the picture came from, or the picker if none.
    Save,
    /// File > Save as (Ctrl+Shift+S): the picker.
    SaveAs,
    /// File > New (Ctrl+N), 1.3's Clear: a white picture, from no file.
    New,
    /// Edit > Copy (Ctrl+C): the picture to the clipboard.
    Copy,
    /// Edit > Paste (Ctrl+V): the clipboard's picture onto the picture's top left.
    Paste,
    /// A save met a file that something else changed (note 0035): the user chose Overwrite.
    Overwrite,
    /// ...chose Reload: the file as it is now, and the changes here let go.
    Reload,
    /// ...chose "Save a copy…": the picker, for another name.
    SaveCopy,
    /// The file picker has answered ([`Disk::answer`]).
    Picked,
}

/// What the pointer did on the picture, in picture pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stroke {
    /// The left button went down here: a dab of the brush.
    Down(i32, i32),
    /// The pointer moved here with the button down: a line from where it was.
    To(i32, i32),
    /// The button came up.
    Up,
}

/// What a file picker that is open is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Open,
    Save,
}

/// Paint, over a [`Disk`].
pub struct Paint<D: Disk> {
    disk: D,
    /// The picture, `0x00RRGGBB`, row after row, `width` by `height` pixels.
    pixels: Vec<u32>,
    width: usize,
    height: usize,
    /// Changes whenever the pixels do, so that sandstone draws the picture's canvas again
    /// (it can't see what the drawing function would draw).
    version: u64,
    /// The colour's and brush size's numbers.
    colour: usize,
    size: usize,
    /// The left button is down on the picture, and where the brush was last.
    drawing: bool,
    last: (i32, i32),
    /// The file the picture came from or was saved to, and whether it has changed since.
    path: Option<String>,
    /// That file's version when it was read or last saved (note 0035): saving over it is only
    /// done if it is still that version.
    file_version: Option<Vec<u8>>,
    dirty: bool,
    /// The file a save found changed by something else, while the user is asked what to do.
    conflict: Option<String>,
    /// The file to open when the window opens (the program's argument).
    initial: Option<String>,
    /// What the file picker, if one is open, is for.
    asked: Option<Asked>,
    /// Where the last colour is kept.
    colour_path: String,
    /// Lines for the program's log, and whether the picture changed (a stroke ended, a file
    /// opened, a paste, New) since the program last looked.
    log: Vec<String>,
    picture_changed: bool,
}

impl<D: Disk> Paint<D> {
    /// Paint with a white picture. `data_folder` is the app's own folder (`/Home/Apps/paint`),
    /// where the last colour is kept in `colour.txt`; if it holds a colour's number, that
    /// colour is the one chosen to start with.
    pub fn new(mut disk: D, data_folder: &str) -> Paint<D> {
        let colour_path = format!("{data_folder}/colour.txt");
        // `.ok()` turns a `Result` into an `Option` (an error becomes `None`); `and_then`
        // carries on only while there is a value: no file, or text that isn't a colour's
        // number, simply means the first colour.
        let remembered = disk
            .read(&colour_path, 64)
            .ok()
            .map(|(bytes, _version)| bytes)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|text| text.trim().parse::<usize>().ok())
            .filter(|n| *n < PALETTE.len());
        let mut paint = Paint {
            disk,
            pixels: vec![WHITE; PICTURE_WIDTH * PICTURE_HEIGHT],
            width: PICTURE_WIDTH,
            height: PICTURE_HEIGHT,
            version: 1,
            colour: remembered.unwrap_or(FIRST_COLOUR),
            size: FIRST_BRUSH,
            drawing: false,
            last: (0, 0),
            path: None,
            file_version: None,
            dirty: false,
            conflict: None,
            initial: None,
            asked: None,
            colour_path,
            log: Vec::new(),
            picture_changed: false,
        };
        paint.log_tools();
        paint
    }

    /// Opens `path` when the window opens (the file the program was started with).
    pub fn with_file(mut self, path: &str) -> Paint<D> {
        self.initial = Some(String::from(path));
        self
    }

    // ---- What the program and the tests look at. ----

    /// The picture's pixels, `0x00RRGGBB`, row after row.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// The picture's size, in pixels: width, height.
    pub fn size_of_picture(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// The chosen colour's number in [`PALETTE`].
    pub fn colour(&self) -> usize {
        self.colour
    }

    /// The chosen brush's number in [`BRUSHES`].
    pub fn size(&self) -> usize {
        self.size
    }

    /// The file the picture came from or was last saved to.
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// Whether the picture has changed since it was opened or saved.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// The disk (the tests' pretend one is looked at through this).
    pub fn disk(&self) -> &D {
        &self.disk
    }

    /// The disk, to change (the program mounts what the picker chose through this).
    pub fn disk_mut(&mut self) -> &mut D {
        &mut self.disk
    }

    /// The lines for the log since the last call, without the program's prefix: what was
    /// chosen (`colour 3 size 1`), saved (`saved /Home/Pictures/Drawing 1.png (4096 bytes)`),
    /// opened, `new`, and what went wrong (`couldn't ...`).
    pub fn take_log(&mut self) -> Vec<String> {
        core::mem::take(&mut self.log)
    }

    /// Whether the picture changed (a stroke ended, a file was opened, a picture pasted, New)
    /// since the last call. The program then writes [`Paint::picture_line`], in test boots.
    pub fn take_picture_changed(&mut self) -> bool {
        core::mem::take(&mut self.picture_changed)
    }

    /// `picture 600x362 crc 1a2b3c4d`: the CRC-32 (`lib/crc`) of the picture's pixels, each as
    /// its four bytes `BB GG RR 00` (the number's least significant byte first), row after
    /// row. It is what the desktop boot's runner compares with what the picture should be.
    pub fn picture_line(&self) -> String {
        let crc = self.pixels.iter().fold(0, |crc, p| pbr_crc::update(crc, &p.to_le_bytes()));
        format!("picture {}x{} crc {crc:08x}", self.width, self.height)
    }

    // ---- Drawing. ----

    /// Stamps the brush at (`x`, `y`): 1.3's `p_stamp`, a filled circle of the chosen radius
    /// in the chosen colour, cut off at the picture's edges.
    fn stamp(&mut self, x: i32, y: i32) {
        let r = BRUSHES[self.size];
        let colour = PALETTE[self.colour];
        for dy in -r..=r {
            let row = y + dy;
            if !(0..self.height as i32).contains(&row) {
                continue;
            }
            // How far the circle reaches along this row: the whole number at or under the
            // square root, as 1.3's `isqrt` gave.
            let dx = ((r * r - dy * dy) as u32).isqrt() as i32;
            let from = (x - dx).max(0);
            let to = (x + dx).min(self.width as i32 - 1);
            if from <= to {
                let start = row as usize * self.width;
                self.pixels[start + from as usize..=start + to as usize].fill(colour);
            }
        }
    }

    /// Stamps the brush all along the line from `from` to (`x1`, `y1`): Bresenham's line,
    /// step for step as 1.3's `p_line` took it, so a stroke has exactly 1.3's shape.
    fn line(&mut self, (mut x0, mut y0): (i32, i32), (x1, y1): (i32, i32)) {
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            self.stamp(x0, y0);
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
        }
    }

    /// The pointer on the picture.
    fn stroke(&mut self, stroke: Stroke) {
        let (w, h) = (self.width as i32, self.height as i32);
        let near = |x: i32, y: i32| (x.clamp(-REACH, w + REACH), y.clamp(-REACH, h + REACH));
        match stroke {
            Stroke::Down(x, y) => {
                let at = near(x, y);
                self.drawing = true;
                self.last = at;
                self.stamp(at.0, at.1);
                self.changed();
            }
            Stroke::To(x, y) if self.drawing => {
                let at = near(x, y);
                self.line(self.last, at);
                self.last = at;
                self.changed();
            }
            Stroke::To(..) => {}
            Stroke::Up => {
                if self.drawing {
                    self.drawing = false;
                    self.picture_changed = true;
                }
            }
        }
    }

    /// The picture's pixels changed by the user's doing: draw it again, and it needs saving.
    fn changed(&mut self) {
        self.version += 1;
        self.dirty = true;
    }

    /// Chooses a colour or a brush size, and keeps the colour for next time.
    fn choose(&mut self, tool: Tool) {
        match tool {
            Tool::Colour(i) if i < PALETTE.len() && i != self.colour => {
                self.colour = i;
                self.log_tools();
                let text = format!("{i}\n");
                if let Err(why) = self.disk.write(&self.colour_path, text.as_bytes(), None) {
                    self.log.push(format!("couldn't keep the colour: {}", why_text(&why)));
                }
            }
            Tool::Size(i) if i < BRUSHES.len() && i != self.size => {
                self.size = i;
                self.log_tools();
            }
            _ => {}
        }
    }

    fn log_tools(&mut self) {
        self.log.push(format!("colour {} size {}", self.colour, self.size));
    }

    // ---- Files. ----

    /// The name the picker offers for saving: the file the picture came from (a JPEG's name
    /// with `.png`, since Paint never writes JPEG), or the first "Drawing N.png" there is no
    /// file called yet in Pictures (1.3's, with PNG now the default).
    fn suggested_name(&mut self) -> String {
        if let Some(path) = &self.path {
            let name = base_name(path);
            return match Format::of(path) {
                Some(Format::Png | Format::Bmp) => String::from(name),
                _ => String::from(base_name(&with_png_extension(path))),
            };
        }
        for n in 1..1000 {
            let name = format!("Drawing {n}.png");
            if !self.disk.exists(&format!("{PICTURES}/{name}")) {
                return name;
            }
        }
        String::from("Drawing.png")
    }

    /// Asks the file picker, unless one is open already. The picker opens only for a press
    /// that is recent, which is why this is called from `update` with the context that has the
    /// press's serial.
    fn ask(&mut self, what: Asked, pick: Pick, cx: &mut Context<'_, Message>) {
        if self.asked.is_some() {
            return;
        }
        match self.disk.pick(cx.display_window(), cx.serial(), pick) {
            Ok(()) => self.asked = Some(what),
            Err(why) => self.picker_failed(what, &why, cx),
        }
    }

    /// There is no picker, or it couldn't answer: say so.
    fn picker_failed(&mut self, what: Asked, why: &str, cx: &mut Context<'_, Message>) {
        self.log.push(format!("couldn't use the picker: {why}"));
        let message = match what {
            Asked::Open => format!("Couldn't open the file picker. {why}."),
            Asked::Save => format!("Couldn't save the picture. {why}."),
        };
        cx.show(Dialog::message("Rock Art", &message));
    }

    /// Save (`ask_always` false) or Save as.
    fn save(&mut self, ask_always: bool, cx: &mut Context<'_, Message>) {
        let Some(path) = self.path.clone().filter(|_| !ask_always) else {
            let name = self.suggested_name();
            return self.ask(Asked::Save, Pick::Save { name }, cx);
        };
        if Format::of(&path) != Some(Format::Jpeg) {
            return self.write_to(&path, cx);
        }
        // A JPEG is saved as a PNG beside it. If there is one already, which isn't Paint's to
        // replace unasked, the picker is asked (it checks before replacing a file).
        let beside = with_png_extension(&path);
        if self.disk.exists(&beside) {
            let name = self.suggested_name();
            self.ask(Asked::Save, Pick::Save { name }, cx);
        } else {
            self.write_to(&beside, cx);
        }
    }

    /// The picture as the bytes of a PNG or BMP file: nothing but the pixels, no metadata.
    /// `None` for any other format.
    fn encode(&mut self, format: Format) -> Option<Vec<u8>> {
        let (width, height) = (self.width as u32, self.height as u32);
        // The picture's pixels are lent to the encoder's `Picture` and taken back, rather than
        // copied: a big picture is tens of megabytes. (`mem::take` leaves an empty `Vec`
        // behind, which is put back below; `Picture::new` can't refuse, for the size was
        // checked when the picture was made.)
        let pixels = core::mem::take(&mut self.pixels);
        match format {
            Format::Png => {
                let picture = pbr_png::Picture::new(width, height, pixels)?;
                let bytes = pbr_png::encode_rgb(&picture);
                self.pixels = picture.into_pixels();
                Some(bytes)
            }
            Format::Bmp => {
                let picture = pbr_bmp::Picture::new(width, height, pixels)?;
                let bytes = pbr_bmp::encode(&picture);
                self.pixels = picture.into_pixels();
                Some(bytes)
            }
            Format::Jpeg => {
                self.pixels = pixels;
                None
            }
        }
    }

    /// Writes the picture to `path`, in the format its name says, and remembers it as the
    /// file. Over the file the picture came from, only if nothing else changed it since
    /// (note 0035); a file chosen with Save as…, or not made yet, is written whatever it holds
    /// (the picker asked about replacing it).
    fn write_to(&mut self, path: &str, cx: &mut Context<'_, Message>) {
        let same = self.path.as_deref() == Some(path);
        let expected = if same { self.file_version.clone() } else { None };
        self.write_checked(path, expected.as_deref(), cx);
    }

    /// Writes the picture to `path`, only if it is at version `expected` when there is one.
    fn write_checked(
        &mut self,
        path: &str,
        expected: Option<&[u8]>,
        cx: &mut Context<'_, Message>,
    ) {
        let name = base_name(path);
        let Some(bytes) = Format::of(path).and_then(|f| self.encode(f)) else {
            self.log.push(format!("couldn't save {path}: not .png or .bmp"));
            let words = format!(
                "Rock Art saves .png or .bmp pictures, and {name} is neither. Choose a name \
                 ending in .png or .bmp."
            );
            cx.show(Dialog::message("Rock Art", &words));
            return;
        };
        match self.disk.write(path, &bytes, expected) {
            Ok(version) => {
                self.path = Some(String::from(path));
                self.file_version = Some(version);
                self.dirty = false;
                self.log.push(format!("saved {path} ({} bytes)", bytes.len()));
            }
            Err(DiskError::Changed) => {
                self.log.push(format!("{path} was changed by something else; asking"));
                self.conflict = Some(String::from(path));
                cx.show(Dialog::changed(
                    "Rock Art",
                    name,
                    Message::Overwrite,
                    Message::Reload,
                    Message::SaveCopy,
                ));
            }
            Err(why) => {
                let why = why_text(&why);
                self.log.push(format!("couldn't save {path}: {why}"));
                cx.show(Dialog::message("Rock Art", &format!("Couldn't save the picture. {why}.")));
            }
        }
    }

    /// Opens the picture at `path`: `.png`, `.jpg`, `.jpeg` or `.bmp` (by its name). The
    /// canvas becomes the picture's size.
    fn open_file(&mut self, path: &str, cx: &mut Context<'_, Message>) {
        let name = base_name(path);
        let Some(format) = Format::of(path) else {
            self.log.push(format!("couldn't open {path}: not a picture file"));
            let words = format!(
                "{name} isn't a picture Rock Art can open. It opens .png, .jpg and .bmp files."
            );
            cx.show(Dialog::message("Rock Art", &words));
            return;
        };
        let (bytes, version) = match self.disk.read(path, MAX_FILE) {
            Ok(read) => read,
            Err(DiskError::TooBig) => {
                self.log.push(format!("couldn't open {path}: it is too big"));
                let words = format!(
                    "{name} is too big for Rock Art, which opens files up to {} MiB.",
                    MAX_FILE >> 20
                );
                cx.show(Dialog::message("Rock Art", &words));
                return;
            }
            Err(e) => {
                let why = why_text(&e);
                self.log.push(format!("couldn't open {path}: {why}"));
                cx.show(Dialog::message("Rock Art", &format!("Couldn't open {name}. {why}.")));
                return;
            }
        };
        let (width, height, mut pixels) = match decode(format, &bytes) {
            Ok(picture) => picture,
            Err(why) => {
                self.log.push(format!("couldn't open {path}: {why}"));
                let words = format!("{name} isn't a picture Rock Art can open: {why}.");
                cx.show(Dialog::message("Rock Art", &words));
                return;
            }
        };
        // The file's bytes aren't needed any more; free them before anything else is made.
        drop(bytes);
        over_white(&mut pixels);
        self.pixels = pixels;
        self.width = width;
        self.height = height;
        self.drawing = false;
        self.path = Some(String::from(path));
        self.file_version = Some(version);
        self.dirty = false;
        self.version += 1;
        self.picture_changed = true;
        self.log.push(format!("opened {path}"));
    }

    /// Puts a picture of `width` by `height` pixels on the top left corner, cut to what fits.
    /// `pixels` must be exactly that many.
    fn paste_pixels(&mut self, width: u32, height: u32, pixels: &[u32]) {
        let width = (width as usize).max(1);
        let across = width.min(self.width);
        let rows = (height as usize).min(self.height);
        for (y, row) in pixels.chunks_exact(width).take(rows).enumerate() {
            let start = y * self.width;
            for (dest, &p) in self.pixels[start..start + across].iter_mut().zip(row) {
                *dest = p & 0x00FF_FFFF;
            }
        }
    }

    /// The file picker's answer: open or save what was chosen.
    fn picked(&mut self, cx: &mut Context<'_, Message>) {
        let Some(answer) = self.disk.answer() else { return };
        let what = self.asked.take();
        match (answer, what) {
            (PickAnswer::Chosen(path), Some(Asked::Open)) => self.open_file(&path, cx),
            (PickAnswer::Chosen(path), Some(Asked::Save)) => self.write_to(&path, cx),
            (PickAnswer::Cancelled, _) | (PickAnswer::Chosen(_), None) => {}
            (PickAnswer::Failed(why), what) => {
                self.picker_failed(what.unwrap_or(Asked::Open), &why, cx);
            }
        }
    }

    // ---- The parts of the view. ----

    /// The menu bar: File and Edit. The rows' shortcuts work while the menus are shut, so
    /// they are given here and nowhere else.
    fn menu_bar(&self) -> Element<'_, Message> {
        let file = Menu::new(
            "File",
            vec![
                MenuItem::new("New", Message::New).shortcut(Shortcut::ctrl('n')),
                MenuItem::new("Open…", Message::Open).shortcut(Shortcut::ctrl('o')),
                MenuItem::new("Save", Message::Save).shortcut(Shortcut::ctrl('s')),
                MenuItem::new("Save as…", Message::SaveAs).shortcut(Shortcut::ctrl_shift('s')),
            ],
        );
        let edit = Menu::new(
            "Edit",
            vec![
                MenuItem::new("Copy", Message::Copy).shortcut(Shortcut::ctrl('c')),
                MenuItem::new("Paste", Message::Paste).shortcut(Shortcut::ctrl('v')),
            ],
        );
        MenuBar::new(vec![file, edit]).into()
    }

    /// The toolbar: the colours and sizes, on the bar's paper.
    fn toolbar(&self) -> Element<'_, Message> {
        let (colour, size) = (self.colour, self.size);
        // `move` gives the drawing function its own copy of the two numbers, so that it
        // doesn't borrow from `self`.
        let tools =
            Canvas::new(TOOLS_WIDTH, TOOLBAR_HEIGHT, move |c: &mut DrawCanvas<'_>, area: Rect| {
                draw_tools(c, area, colour, size)
            })
            // Everything the drawing depends on, as one number.
            .version(((colour as u64) << 8 | size as u64) + 1)
            .on_pointer(|p: Pointer| {
                p.pressed(MouseButton::Left)
                    .and_then(|_| tool_at(p.at.x, p.at.y))
                    .map(Message::Tool)
            })
            .id("tools");
        Panel::new(Row::new().push(tools))
            .width(Length::Fill)
            .height(Length::Fixed(TOOLBAR_HEIGHT))
            .background(Theme::STANDARD.bar)
            .into()
    }

    /// The picture, as a canvas of its own size.
    fn picture(&self) -> Element<'_, Message> {
        let pixels = &self.pixels;
        let drawing = self.drawing;
        let (width, height) = (self.width, self.height);
        Canvas::new(width as i32, height as i32, move |c: &mut DrawCanvas<'_>, area: Rect| {
            // Each pixel of the picture is one logical pixel, so at a scale of 2 it is
            // shown 2 x 2: `picture_fit` draws whole-number sizes crisp.
            let all = pbr_draw::Picture::new(pixels, width as u32, height as u32, width as u32);
            if let Some(all) = all {
                c.picture_fit(&all, area);
            }
        })
        .version(self.version)
        .cursor(Cursor::Crosshair)
        // Moves and the release matter only to a stroke begun on the picture, so that moving
        // the pointer over it makes Paint do nothing.
        .on_pointer(move |p: Pointer| match p.kind {
            PointerKind::Pressed { button: MouseButton::Left, .. } => {
                Some(Message::Stroke(Stroke::Down(p.at.x, p.at.y)))
            }
            PointerKind::Moved if drawing => Some(Message::Stroke(Stroke::To(p.at.x, p.at.y))),
            PointerKind::Released { button: MouseButton::Left } if drawing => {
                Some(Message::Stroke(Stroke::Up))
            }
            _ => None,
        })
        .id("picture")
    }
}

/// The window: opens at the size that shows the whole picture (600 wide, 424 high in logical
/// pixels), and can be resized down to [`MIN_SIZE`].
pub fn settings() -> Settings {
    Settings {
        size: (PICTURE_WIDTH as u32, WINDOW_HEIGHT),
        resizable: true,
        min_size: MIN_SIZE,
        over: None,
        system: false,
    }
}

impl<D: Disk> App for Paint<D> {
    type Message = Message;

    fn view(&self) -> Element<'_, Message> {
        Column::new()
            .width(Length::Fill)
            .height(Length::Fill)
            .push(self.menu_bar())
            .push(self.toolbar())
            // The line under the toolbar, one pixel.
            .push(
                Panel::new(Space::new(0, 0))
                    .width(Length::Fill)
                    .height(Length::Fixed(1))
                    .background(Theme::STANDARD.bar_edge),
            )
            // The picture keeps its own size: bigger than the room, it scrolls; smaller, it is
            // at the top left of the window's paper.
            .push(Scroll::new(self.picture()).both())
            .into()
    }

    /// "NAME" or "Untitled", with "• " before it while there are unsaved changes. Sandstone
    /// puts the manifest's title, "Rock Art", before it.
    fn title(&self) -> String {
        let name = self.path.as_deref().map_or("Untitled", base_name);
        format!("{}{name}", if self.dirty { "• " } else { "" })
    }

    fn start(&mut self, cx: &mut Context<'_, Message>) {
        if let Some(path) = self.initial.take() {
            self.open_file(&path, cx);
        }
    }

    fn update(&mut self, message: Message, cx: &mut Context<'_, Message>) {
        match message {
            Message::Tool(tool) => self.choose(tool),
            Message::Stroke(stroke) => self.stroke(stroke),
            Message::Open => self.ask(Asked::Open, Pick::Open, cx),
            Message::Save => self.save(false, cx),
            Message::SaveAs => self.save(true, cx),
            Message::New => {
                // A new picture is the usual size, whatever was open.
                self.pixels.clear();
                self.pixels.resize(PICTURE_WIDTH * PICTURE_HEIGHT, WHITE);
                self.width = PICTURE_WIDTH;
                self.height = PICTURE_HEIGHT;
                self.drawing = false;
                self.path = None;
                self.file_version = None;
                self.dirty = false;
                self.version += 1;
                self.picture_changed = true;
                self.log.push(String::from("new"));
            }
            Message::Copy => {
                cx.copy_picture(self.width as u32, self.height as u32, &self.pixels);
            }
            Message::Paste => {
                // The clipboard is another app's doing, so it is checked: the picture's size
                // must agree with its pixels (`checked_mul` gives `None` instead of
                // overflowing).
                if let Some((width, height, pixels)) = cx.paste_picture()
                    && (width as usize).checked_mul(height as usize) == Some(pixels.len())
                    && !pixels.is_empty()
                {
                    self.paste_pixels(width, height, &pixels);
                    self.changed();
                    self.picture_changed = true;
                }
            }
            Message::Picked => self.picked(cx),
            Message::Overwrite => {
                if let Some(path) = self.conflict.take() {
                    self.write_checked(&path, None, cx);
                }
            }
            Message::Reload => {
                if let Some(path) = self.conflict.take() {
                    self.open_file(&path, cx);
                }
            }
            Message::SaveCopy => {
                self.conflict = None;
                self.save(true, cx);
            }
        }
    }

    fn notified(&self, bits: u64) -> Option<Message> {
        (bits & (1 << PICKED) != 0).then_some(Message::Picked)
    }
}

#[cfg(test)]
mod tests;
