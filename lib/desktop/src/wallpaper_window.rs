// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The Wallpaper window: choosing the wallpaper, from the desktop's right-click menu
//! (docs/design/0040-pictures-screenshots-wallpapers.md, section 6).
//!
//! It shows every wallpaper in [`wallpapers::ALL`]: a small picture of it, its title and, if it
//! has one, its credit (the photo's licence, CC BY-SA, asks for the photographer to be named
//! where the photo is shown: decision 7). The wallpaper in use is marked. Clicking one, or
//! moving to it with the arrow keys and pressing Enter (or Space), chooses it at once; there
//! is no OK to press. Close, Escape and the window's close button close the window.
//!
//! Like the Screens window ([`crate::screens_window`]) this is a sandstone app (note 0023) the
//! desktop runs in its own event loop. An *app* in sandstone is a type that describes its window
//! in [`App::view`] from its state, and changes that state in [`App::update`] when the user
//! does something. It has no way to reach the users service, so choosing leaves a request that
//! the desktop takes with [`WallpaperWindow::take_choice`], carries out (it sets the user's
//! `wallpaper` setting and redraws every screen), and answers with
//! [`WallpaperWindow::accepted`] or [`WallpaperWindow::refused`]. The desktop then sends the
//! window [`SETTLED`], which arrives at [`App::notified`], so that it draws what happened.
//!
//! The pictures are made once, when the window opens, at [`THUMB_WIDTH`] x [`THUMB_HEIGHT`]
//! logical pixels: [`crate::photo::cover`] for a photo, [`crate::wallpaper::draw`] for the
//! drawn one, the same code the real wallpaper uses, so what is shown is what is chosen.
//!
//! The list of wallpapers is one widget, [`Gallery`], written here: sandstone's widgets have no
//! row that holds a picture this big beside two kinds of text.

use crate::wallpapers::{self, Kind, Wallpaper};
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::any::{Any, TypeId};
use pbr_draw::{Canvas, Rect, TextStyle};
use pbr_sandstone::event::Button as MouseButton;
use pbr_sandstone::{
    App, Button, Column, Context, Describe, DrawCx, Element, Event, Identify, Image, Key, Label,
    LayoutCx, Length, Limits, Look, Node, Row, Scroll, Settings, Shell, Size, Status, Stretch,
    Theme, Tree, Widget,
};

/// What the desktop sends the window (as bit 8 of a notification, the first bit an app may use)
/// after it has answered a choice, so the window draws what happened.
pub const SETTLED: u64 = 1 << 8;

/// A wallpaper's small picture, in logical pixels: 16 to 9, the shape of most screens.
pub const THUMB_WIDTH: i32 = 160;
/// See [`THUMB_WIDTH`].
pub const THUMB_HEIGHT: i32 = 90;
/// Room around a picture inside its entry.
const PAD: i32 = 8;
/// An entry's height: its picture and the room above and below.
const ENTRY: i32 = THUMB_HEIGHT + 2 * PAD;
/// Room between a picture and the words beside it.
const GAP: i32 = 12;

/// The window's size, in logical pixels: it fits a 2x screen of 1024 x 768 (512 x 384 logical)
/// with the taskbar and the title bar. It is resizable, and scrolls if it is made too small to
/// show every wallpaper.
pub fn settings() -> Settings {
    Settings { size: (420, 296), resizable: true, min_size: (360, 200), over: None, system: false }
}

/// What the gallery and the button send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    /// Entry `n` was clicked: choose it.
    Pick(usize),
    /// An arrow key: move the keyboard's place `n` entries (up or down).
    Move(i32),
    /// Enter or Space: choose the entry the keyboard is on.
    Choose,
    /// Close the window.
    Close,
    /// The desktop has answered: draw what it said.
    Settled,
}

/// What is shown under the gallery.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Status_ {
    /// Nothing to say.
    Quiet,
    /// Something went through.
    Done(String),
    /// Something didn't, and why.
    Failed(String),
}

/// The Wallpaper window's state.
pub struct WallpaperWindow {
    /// Each wallpaper's picture: `0xFFRRGGBB`, [`THUMB_WIDTH`] x [`THUMB_HEIGHT`], made once.
    thumbs: Vec<Vec<u32>>,
    /// The wallpaper in use (an index into [`wallpapers::ALL`]).
    chosen: usize,
    /// Where the keyboard is (an index too); a click and a choice move it.
    cursor: usize,
    status: Status_,
    pending: Option<usize>,
    log: Vec<String>,
}

/// A wallpaper's picture at the window's size, as opaque pixels. A photo that can't be read
/// (it is built in, so only if it is damaged) is shown as the drawn wallpaper.
fn thumbnail(w: &Wallpaper) -> Vec<u32> {
    let (tw, th) = (THUMB_WIDTH as u32, THUMB_HEIGHT as u32);
    let made = match w.kind {
        Kind::Photo(p) => crate::photo::cover(&p, tw, th).ok(),
        Kind::Drawn => None,
    };
    let mut pixels = made.unwrap_or_else(|| {
        let mut px = vec![0u32; (tw * th) as usize];
        crate::wallpaper::draw(&mut px, tw, th, tw, 1);
        px
    });
    // Pictures given to sandstone carry an alpha: 255 is solid.
    for p in &mut pixels {
        *p |= 0xff00_0000;
    }
    pixels
}

impl WallpaperWindow {
    /// The window, with `current` (the `wallpaper` setting; none is the default) marked.
    /// Makes every wallpaper's picture, which takes a moment for a photo.
    pub fn new(current: Option<&str>) -> Self {
        let name = wallpapers::named(current).name;
        let chosen = wallpapers::ALL.iter().position(|w| w.name == name).unwrap_or(0);
        WallpaperWindow {
            thumbs: wallpapers::ALL.iter().map(thumbnail).collect(),
            chosen,
            cursor: chosen,
            status: Status_::Quiet,
            pending: None,
            log: Vec::new(),
        }
    }

    /// The name of the wallpaper in use.
    pub fn chosen(&self) -> &'static str {
        wallpapers::ALL[self.chosen].name
    }

    /// Where the keyboard is, as a wallpaper's name.
    pub fn cursor(&self) -> &'static str {
        wallpapers::ALL[self.cursor].name
    }

    /// The name of the wallpaper chosen since this was last called, for the desktop to set.
    pub fn take_choice(&mut self) -> Option<&'static str> {
        self.pending.take().map(|i| wallpapers::ALL[i].name)
    }

    /// The desktop set the wallpaper (`name`, as `take_choice` gave it) and redrew the
    /// screens; `saved` is why the setting couldn't be kept for next time, if so.
    pub fn accepted(&mut self, name: &str, saved: Result<(), String>) {
        if let Some(i) = wallpapers::ALL.iter().position(|w| w.name == name) {
            self.chosen = i;
            self.cursor = i;
            let title = wallpapers::ALL[i].title;
            self.status = match saved {
                Ok(()) => Status_::Done(alloc::format!("The wallpaper is now {title}.")),
                Err(why) => Status_::Failed(alloc::format!(
                    "Changed, but it couldn't be kept for next time: {why}"
                )),
            };
        }
    }

    /// The desktop couldn't set the wallpaper, with `why`: nothing changed.
    pub fn refused(&mut self, why: &str) {
        self.status = Status_::Failed(alloc::format!("It couldn't be changed: {why}"));
    }

    /// What happened since last asked, for the desktop's log.
    pub fn take_log(&mut self) -> Vec<String> {
        core::mem::take(&mut self.log)
    }

    /// One line each for the wallpapers and which is in use (`NAME chosen cursor`), for the
    /// desktop's log (the test runner reads it).
    pub fn lines(&self) -> Vec<String> {
        wallpapers::ALL
            .iter()
            .enumerate()
            .map(|(i, w)| {
                alloc::format!(
                    "{}{}{}",
                    w.name,
                    if i == self.chosen { " chosen" } else { "" },
                    if i == self.cursor { " cursor" } else { "" }
                )
            })
            .collect()
    }

    /// Asks the desktop for entry `i`, unless it is the one in use.
    fn choose(&mut self, i: usize) {
        self.cursor = i;
        if i != self.chosen {
            self.pending = Some(i);
        }
    }
}

impl App for WallpaperWindow {
    type Message = Message;

    fn view(&self) -> Element<'_, Message> {
        let t = Theme::STANDARD;
        let (text, colour) = match &self.status {
            Status_::Quiet => (String::new(), t.text_dim),
            Status_::Done(text) => (text.clone(), t.text_dim),
            Status_::Failed(text) => (text.clone(), t.error),
        };
        let entries: Vec<Entry<'_>> = wallpapers::ALL
            .iter()
            .zip(&self.thumbs)
            .filter_map(|(w, px)| {
                Some(Entry {
                    title: w.title,
                    credit: w.credit,
                    thumb: Image::new(px, THUMB_WIDTH as u32, THUMB_HEIGHT as u32)?,
                })
            })
            .collect();
        let gallery = Gallery { entries, chosen: self.chosen, cursor: self.cursor }.id("gallery");
        Column::new()
            .padding(12)
            .spacing(8)
            .push(Scroll::new(gallery).vertical().width(Length::Fill).height(Length::Fill))
            .push(Label::new(&text).colour(colour).wrap().id("status"))
            .push(
                Row::new().width(Length::Fill).push(Stretch::new()).push(
                    Button::new("Close")
                        .on_press(Message::Close)
                        .cancel()
                        .width(Length::Fixed(80))
                        .id("close"),
                ),
            )
            .into()
    }

    fn title(&self) -> String {
        String::from("Wallpaper")
    }

    fn start(&mut self, cx: &mut Context<'_, Message>) {
        // The gallery has the keyboard, so the arrow keys work at once.
        cx.focus("gallery");
    }

    fn notified(&self, bits: u64) -> Option<Message> {
        (bits & SETTLED != 0).then_some(Message::Settled)
    }

    fn update(&mut self, message: Message, cx: &mut Context<'_, Message>) {
        match message {
            Message::Pick(i) if i < self.thumbs.len() => self.choose(i),
            Message::Pick(_) => {}
            Message::Move(by) => {
                let last = self.thumbs.len().saturating_sub(1) as i32;
                self.cursor = (self.cursor as i32 + by).clamp(0, last) as usize;
            }
            Message::Choose => self.choose(self.cursor),
            Message::Close => {
                self.log.push(String::from("closed"));
                cx.quit();
            }
            Message::Settled => {}
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The gallery
// ---------------------------------------------------------------------------------------------

/// What the gallery shows for one wallpaper.
struct Entry<'a> {
    title: &'a str,
    credit: Option<&'a str>,
    thumb: Image<'a>,
}

/// The list of wallpapers, one entry under another. A *widget* in sandstone is a type that
/// says how big it is (`layout`), draws itself (`draw`) and reacts to input (`on_event`); it
/// holds only what the app gave it for this view, and what it must remember between views (the
/// pointer's place) goes in a small state value that sandstone keeps for it.
struct Gallery<'a> {
    entries: Vec<Entry<'a>>,
    /// The wallpaper in use: its entry has the selection's colour behind it and says so.
    chosen: usize,
    /// Where the keyboard is: its entry has a frame while the gallery has the keyboard.
    cursor: usize,
}

/// What the gallery remembers between views.
#[derive(Default)]
struct Hold {
    /// The entry the pointer is over.
    hovered: Option<usize>,
    /// The entry the left button went down on and hasn't come up.
    pressed: Option<usize>,
}

impl Gallery<'_> {
    /// The entry under (`x`, `y`) in a gallery at `r`.
    fn entry_at(&self, r: Rect, x: i32, y: i32) -> Option<usize> {
        if !r.contains(x, y) {
            return None;
        }
        let i = ((y - r.y) / ENTRY) as usize;
        (i < self.entries.len()).then_some(i)
    }

    /// The width the words beside a picture have, in a gallery `width` wide.
    fn words_width(width: i32) -> i32 {
        (width - PAD - THUMB_WIDTH - GAP - PAD).max(0)
    }
}

/// `text` broken into lines no wider than `room` at `style`, between words; a word longer than
/// a line stays whole (it is cut off at the edge when drawn).
fn wrap(text: &str, style: TextStyle, room: i32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if style.width(line) + style.advance() + style.width(word) <= room => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

impl<'a> From<Gallery<'a>> for Element<'a, Message> {
    fn from(g: Gallery<'a>) -> Element<'a, Message> {
        Element::new(g)
    }
}

impl<'a> Widget<'a, Message> for Gallery<'a> {
    fn size(&self) -> (Length, Length) {
        (Length::Fill, Length::Shrink)
    }

    fn tag(&self) -> TypeId {
        TypeId::of::<Hold>()
    }

    fn state(&self) -> Box<dyn Any> {
        Box::new(Hold::default())
    }

    fn layout(&self, _tree: &mut Tree, limits: Limits, _cx: &LayoutCx<'_>) -> Node {
        let limits = limits.width(Length::Fill);
        Node::new(limits.resolve(Size::new(0, ENTRY * self.entries.len() as i32)))
    }

    fn draw(&self, tree: &Tree, node: &Node, canvas: &mut Canvas<'_>, cx: &DrawCx<'_>) {
        let t = cx.theme;
        let s = tree.state::<Hold>();
        let keyboard = cx.has_keyboard(tree);
        let r = node.rect;
        let words = Self::words_width(r.width);
        for (i, e) in self.entries.iter().enumerate() {
            let top = r.y + ENTRY * i as i32;
            let band = Rect::new(r.x, top, r.width, ENTRY);
            if i == self.chosen {
                canvas.fill_rect(band, if keyboard { t.selection } else { t.selection_inactive });
            } else if s.hovered == Some(i) {
                canvas.fill_rect(band, t.gutter);
            }
            if keyboard && i == self.cursor {
                canvas.stroke_rect(Rect::new(band.x, band.y, band.width, band.height), 1, t.accent);
            }
            let thumb = Rect::new(r.x + PAD, top + PAD, THUMB_WIDTH, THUMB_HEIGHT);
            e.thumb.draw(canvas, thumb);
            canvas.stroke_rect(thumb, 1, t.field_edge);

            let x = thumb.x + THUMB_WIDTH + GAP;
            let mut y = top + PAD;
            for line in wrap(e.title, t.bold, words) {
                canvas.text(x, y, &line, t.strong, t.bold);
                y += t.bold.line_height();
            }
            y += 4;
            if let Some(credit) = e.credit {
                for line in wrap(credit, t.font, words) {
                    canvas.text(x, y, &line, t.text_dim, t.font);
                    y += t.font.line_height();
                }
            }
            if i == self.chosen {
                let bottom = top + ENTRY - PAD - t.font.line_height();
                canvas.text(x, bottom, "In use", t.accent, t.bold);
            }
        }
    }

    fn look(&self, tree: &Tree, node: &Node, cx: &DrawCx<'_>) -> Option<u64> {
        let s = tree.state::<Hold>();
        let mut look = Look::new()
            .bool(cx.has_keyboard(tree))
            .bool(cx.window_focused)
            .u64(self.chosen as u64)
            .u64(self.cursor as u64)
            .u64(s.hovered.map_or(0, |h| h as u64 + 1))
            .i32(node.rect.width);
        for e in &self.entries {
            look = e.thumb.look(look).str(e.title).str(e.credit.unwrap_or(""));
        }
        Some(look.finish())
    }

    fn on_event(
        &self,
        tree: &mut Tree,
        node: &Node,
        event: &Event,
        shell: &mut Shell<'_, Message>,
    ) -> Status {
        let id = tree.id;
        match event {
            Event::Pointer(p) => {
                let over = self.entry_at(node.rect, p.at.x, p.at.y);
                let s = tree.state_mut::<Hold>();
                if s.hovered != over {
                    s.hovered = over;
                    shell.redraw();
                }
                if over.is_some() && p.pressed(MouseButton::Left).is_some() {
                    s.pressed = over;
                    shell.focus(id);
                    return Status::Captured;
                }
                if s.pressed.is_some() && p.released(MouseButton::Left) {
                    // A click is a press and a release on the same entry.
                    let clicked = s.pressed.take().filter(|n| Some(*n) == over);
                    if let Some(n) = clicked {
                        shell.publish(Message::Pick(n));
                    }
                    return Status::Captured;
                }
                Status::Ignored
            }
            Event::Key(k) if shell.is_focused(id) => {
                let m = k.modifiers;
                if m.ctrl() || m.alt() || m.meta() {
                    return Status::Ignored;
                }
                match k.key {
                    Key::Up => shell.publish(Message::Move(-1)),
                    Key::Down => shell.publish(Message::Move(1)),
                    // A held Enter chooses once, not over and over.
                    Key::Enter | Key::Space if !k.repeat => shell.publish(Message::Choose),
                    Key::Enter | Key::Space => {}
                    _ => return Status::Ignored,
                }
                Status::Captured
            }
            _ => Status::Ignored,
        }
    }

    fn focusable(&self, _tree: &Tree) -> bool {
        true
    }

    fn describe(&self, _tree: &Tree, _node: &Node) -> Option<Describe> {
        Some(Describe {
            role: "gallery",
            label: String::from("Wallpapers"),
            value: self.entries.get(self.chosen).map(|e| e.title.to_string()).unwrap_or_default(),
            enabled: true,
            checked: None,
        })
    }
}
