// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The screenshot tool's own work (docs/design/0040-pictures-screenshots-wallpapers.md,
//! section 4), on the host where it can be tested: what the file is called, the PNG, and the
//! small note that says what happened ([`Note`]).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use pbr_sandstone::{
    App, Button, Column, Context, Element, Identify, Label, Length, Row, Settings, Stretch, Theme,
};

/// How long the note stays, unless the user closes it first, in milliseconds.
pub const NOTE_MS: u64 = 5000;
/// The kind of file the screenshot is, as an app's manifest names what it opens (`opens png`).
pub const KIND: &str = "image/png";
/// The app preferred for opening the screenshot, when more than one opens [`KIND`].
pub const PREFERRED: &str = "paint";

/// The file's name for a screenshot taken at `stamp` ("2026-12-08 08.52.36", local time, as the
/// desktop gives it): `Screenshot 2026-12-08 08.52.36.png`, or with ` (2)`, ` (3)`… if `taken`
/// says that name is in use (two in one second). `None` after 99 tries.
pub fn file_name(stamp: &str, taken: impl Fn(&str) -> bool) -> Option<String> {
    (1..=99)
        .map(|n| match n {
            1 => format!("Screenshot {stamp}.png"),
            n => format!("Screenshot {stamp} ({n}).png"),
        })
        .find(|name| !taken(name))
}

/// Whether `stamp` is what the desktop sends: digits, `-`, `.` and one space, 19 characters.
pub fn good_stamp(stamp: &str) -> bool {
    stamp.len() == 19
        && stamp.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b' ',
            13 | 16 => b == b'.',
            _ => b.is_ascii_digit(),
        })
}

/// The PNG of a captured picture: `width` x `height` pixels as the display server gives them
/// (0x00RRGGBB, the top byte unused), saved as RGB (a screen has no transparency). The pixels
/// are taken, and marked opaque in place, so no second copy of a large desktop is made.
pub fn png(width: u32, height: u32, mut pixels: Vec<u32>) -> Option<Vec<u8>> {
    for p in pixels.iter_mut() {
        *p |= 0xFF00_0000;
    }
    let picture = pbr_png::Picture::new(width, height, pixels)?;
    Some(pbr_png::encode_rgb(&picture))
}

/// The app to open a screenshot with: `list` is each app that opens files, by name, with the
/// media types it opens (the sandbox manager's `kinds`: `image/png`, or `image/*` for any
/// picture). Paint if it opens [`KIND`], else the first that names it exactly, else the first
/// that names it by `image/*`; `None` if none does.
pub fn pick_opener(list: &[(String, Vec<String>)]) -> Option<&str> {
    // An exact name is what an app that really reads PNGs says, so it beats a wildcard.
    let rank = |kinds: &[String]| -> Option<u8> {
        kinds
            .iter()
            .filter(|k| pbr_mime::matches(k, KIND))
            .map(|k| if k.ends_with("/*") { 1 } else { 0 })
            .min()
    };
    let preferred = list.iter().find(|(app, kinds)| app == PREFERRED && rank(kinds).is_some());
    let best = list
        .iter()
        .filter_map(|(app, kinds)| Some((rank(kinds)?, app)))
        // `min_by_key` keeps the first of equal ranks, so the sandbox manager's order decides.
        .min_by_key(|(rank, _)| *rank);
    preferred.map(|(app, _)| app.as_str()).or_else(|| best.map(|(_, app)| app.as_str()))
}

/// What the note does when **Open** is pressed: hands the saved file to the app that shows it.
/// A *trait* is a list of functions a type promises to have; the program implements this one
/// over the sandbox manager, and the host tests with a pretend one.
pub trait Handoff {
    /// Opens the file at `path` in an app, or says why it couldn't.
    fn open(&mut self, path: &str) -> Result<(), String>;
}

/// What happened to the screenshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Saved as the file at this path.
    Saved(String),
    /// Not saved, and why.
    Failed(String),
}

/// What the note's buttons and timer send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    /// **Open** was pressed.
    Open,
    /// Close, Escape or the window's own close button.
    Close,
    /// [`NOTE_MS`] have passed.
    Timeout,
}

/// The window's size, in logical pixels. The window protocol has no way for an app to choose
/// where an ordinary window opens, so the note opens where the display server puts windows,
/// not at the screen's bottom right as note 0040 hoped.
pub fn settings() -> Settings {
    Settings { size: (300, 100), resizable: false, min_size: (300, 100), over: None, system: false }
}

/// The note the tool shows when it has finished: what happened, and for a saved picture an
/// **Open** button. In sandstone (note 0023) an *app* is a type that describes its window from
/// its state in [`App::view`] and changes that state in [`App::update`] when something
/// happens; `cx.after` asks for a message later, which is how the note closes itself.
pub struct Note<H: Handoff> {
    outcome: Outcome,
    handoff: H,
    /// Words under the main line, if opening went wrong.
    problem: Option<String>,
    /// What happened, for the program's log (the test runner reads it).
    log: Vec<String>,
}

impl<H: Handoff> Note<H> {
    /// The note for `outcome`; `handoff` opens the picture.
    pub fn new(outcome: Outcome, handoff: H) -> Note<H> {
        let mut note = Note { outcome, handoff, problem: None, log: Vec::new() };
        note.log.push(format!("note {}", note.text()));
        note
    }

    /// The main line: what happened.
    pub fn text(&self) -> String {
        match &self.outcome {
            Outcome::Saved(_) => String::from("Screenshot saved to Pictures"),
            Outcome::Failed(why) => format!("The screenshot couldn't be saved: {why}"),
        }
    }

    /// The words about opening that went wrong, if any.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// What happened since last asked, for the program's log.
    pub fn take_log(&mut self) -> Vec<String> {
        core::mem::take(&mut self.log)
    }
}

impl<H: Handoff> App for Note<H> {
    type Message = Message;

    fn view(&self) -> Element<'_, Message> {
        let t = Theme::STANDARD;
        let mut buttons = Row::new().spacing(8).width(Length::Fill).push(Stretch::new());
        if matches!(self.outcome, Outcome::Saved(_)) {
            buttons = buttons.push(
                Button::new("Open")
                    .on_press(Message::Open)
                    .default()
                    .width(Length::Fixed(80))
                    .id("open"),
            );
        }
        buttons = buttons.push(
            Button::new("Close")
                .on_press(Message::Close)
                .cancel()
                .width(Length::Fixed(80))
                .id("close"),
        );
        let mut column =
            Column::new().padding(12).spacing(8).push(Label::new(&self.text()).wrap().id("note"));
        if let Some(problem) = &self.problem {
            column = column.push(Label::new(problem).colour(t.error).wrap().id("problem"));
        }
        column.push(Stretch::new()).push(buttons).into()
    }

    fn start(&mut self, cx: &mut Context<'_, Message>) {
        cx.after(NOTE_MS, Message::Timeout);
    }

    fn update(&mut self, message: Message, cx: &mut Context<'_, Message>) {
        match message {
            Message::Open => {
                let Outcome::Saved(path) = &self.outcome else { return };
                match self.handoff.open(path) {
                    Ok(()) => {
                        self.log.push(format!("opened {path}"));
                        cx.quit();
                    }
                    Err(why) => {
                        self.log.push(format!("couldn't open {path}: {why}"));
                        self.problem = Some(format!("It couldn't be opened: {why}"));
                    }
                }
            }
            Message::Close => {
                self.log.push(String::from("note closed"));
                cx.quit();
            }
            Message::Timeout => {
                self.log.push(String::from("note timed out"));
                cx.quit();
            }
        }
    }
}

#[cfg(test)]
mod tests;
