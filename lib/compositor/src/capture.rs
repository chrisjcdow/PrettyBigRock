// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Screenshots (docs/design/0040-pictures-screenshots-wallpapers.md, section 4).
//!
//! No app may see another's windows (note 0022), and a screenshot is exactly that, so it is
//! allowed as narrowly as can be:
//! - **only a client with the `Capture` flag** may ask, which the sandbox manager sets only for a
//!   system app whose manifest says `screenshot` and that no rule denies it;
//! - **only after the user pressed Print Screen**, a key the display server keeps (no app ever
//!   sees it, so none can fake one), and **only once for each press, within 5 seconds of it**.
//!
//! So even the screenshot tool, if it were broken into, couldn't watch the screen: it gets one
//! picture each time the user asks for one. Print Screen alone takes the whole desktop; with
//! Alt, the focused window, just its frame and contents, never what overlaps it. The pointer is
//! never in the picture.

use crate::desk::{ClientId, Desk, WindowId, flags};
use crate::draw::{Frames, Target, compose};
use crate::event::{Event, kind};
use crate::scene::Scene;
use alloc::vec;
use alloc::vec::Vec;
use pbr_draw::Rect;
use pbr_interfaces::pbr_window::WindowError;

/// How long after its Print Screen press a capture may be made, in nanoseconds.
pub const WITHIN: u64 = 5_000_000_000;
/// The largest picture made, on each side and all together (as `lib/png` reads).
const MAX_SIDE: i64 = 16_384;
const MAX_PIXELS: i64 = 64 << 20;

/// What a Print Screen press asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Every screen, as arranged.
    Desktop,
    /// The window that had the focus when the key was pressed.
    Window,
}

/// A Print Screen press not yet used by a capture.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Press {
    at: u64,
    kind: Kind,
    session: u32,
    /// For [`Kind::Window`]: the window that had the focus.
    window: Option<WindowId>,
}

/// What a capture is to draw, once allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    /// Every screen.
    Desktop,
    /// One window.
    Window(WindowId),
}

/// A captured picture: `width` x `height` pixels, each 0xAARRGGBB as screens are, row by row.
pub struct Picture {
    /// The pixels, `width * height` of them.
    pub pixels: Vec<u32>,
    /// Its size in device pixels.
    pub width: u32,
    /// See `width`.
    pub height: u32,
}

impl Desk {
    /// Print Screen was pressed (with Alt: `window`): remember it, and tell the session's desktop
    /// client, which starts the screenshot tool.
    pub(crate) fn print_screen(&mut self, window: bool, now: u64) {
        let Some(session) = self.active else { return };
        let kind = if window { Kind::Window } else { Kind::Desktop };
        let focused = if window { self.focused() } else { None };
        if window && focused.is_none() {
            // Nothing has the focus: there is no window to take.
            return;
        }
        self.screenshot = Some(Press { at: now, kind, session, window: focused });
        let value = match kind {
            Kind::Desktop => 1,
            Kind::Window => 2,
        };
        let desktop = self
            .clients
            .iter()
            .find(|(_, c)| c.session == session && c.flags & flags::DESKTOP != 0)
            .map(|(id, _)| *id);
        if let Some(d) = desktop {
            self.send(d, Event::new(kind::SCREENSHOT, 0, [value, 0, 0], now));
        }
    }

    /// Whether `client` may capture `kind` now, and what: only with the `Capture` flag, in the
    /// session that is shown, for the kind the last Print Screen press asked for, within
    /// [`WITHIN`] of it. Allowing it uses the press up: a second capture for one press is
    /// refused.
    pub fn allow_capture(
        &mut self,
        client: ClientId,
        kind: Kind,
        now: u64,
    ) -> Result<What, WindowError> {
        let c = self.clients.get(&client).ok_or(WindowError::NotAllowed)?;
        if c.flags & flags::CAPTURE == 0 {
            return Err(WindowError::NotAllowed);
        }
        let press = self.screenshot.ok_or(WindowError::NotAllowed)?;
        if press.session != c.session
            || self.active != Some(c.session)
            || press.kind != kind
            || now.saturating_sub(press.at) > WITHIN
        {
            return Err(WindowError::NotAllowed);
        }
        self.screenshot = None;
        match (kind, press.window) {
            (Kind::Desktop, _) => Ok(What::Desktop),
            (Kind::Window, Some(w)) if self.windows.contains_key(&w) => Ok(What::Window(w)),
            _ => Err(WindowError::NoSuchWindow),
        }
    }
}

/// Draws what `what` names from `desk`, without the pointer or any open menu. `None` if there
/// is nothing to draw or it would be too big.
pub fn capture(desk: &Desk, frames: &dyn Frames, what: What) -> Option<Picture> {
    let mut scene: Scene = desk.scene();
    scene.pointer = None;
    scene.menu = None;
    match what {
        What::Desktop => desktop(desk, frames, &scene),
        What::Window(w) => {
            scene.windows.retain(|s| s.id == w);
            let shown = scene.windows.first()?;
            let bounds = crate::decor::bounds(shown.content, shown.decorated);
            window(desk, frames, &scene, bounds)
        }
    }
}

/// One screen drawn whole into a buffer of its own device size.
fn draw_screen(
    desk: &Desk,
    frames: &dyn Frames,
    scene: &Scene,
    number: u32,
) -> Option<(Vec<u32>, u32, u32)> {
    let s = desk.space().screen(number)?;
    let (w, h) = s.device_size();
    if w <= 0 || h <= 0 || i64::from(w) * i64::from(h) > MAX_PIXELS {
        return None;
    }
    let (w, h) = (w as u32, h as u32);
    let mut pixels = vec![0u32; (w * h) as usize];
    let mut scratch = Vec::new();
    let target = Target { pixels: &mut pixels, width: w, height: h, stride: w * 4 };
    compose(scene, desk.space(), number, target, None, frames, &mut scratch);
    Some((pixels, w, h))
}

/// Every screen that shows a part of the space of its own (not mirroring another), placed as
/// arranged, at the largest scale among them; anything between screens black.
fn desktop(desk: &Desk, frames: &dyn Frames, scene: &Scene) -> Option<Picture> {
    let screens: Vec<_> = desk.space().screens().iter().filter(|s| s.place.mirrors == 0).collect();
    let first = screens.first()?;
    let mut area = first.rect();
    for s in &screens {
        area = area.union(&s.rect());
    }
    let factor = screens.iter().map(|s| s.factor()).max().unwrap_or(1);
    let (w, h) =
        (i64::from(area.width) * i64::from(factor), i64::from(area.height) * i64::from(factor));
    if w <= 0 || h <= 0 || w > MAX_SIDE || h > MAX_SIDE || w * h > MAX_PIXELS {
        return None;
    }
    let (w, h) = (w as usize, h as usize);
    // Opaque black where no screen is.
    let mut out = vec![0xFF00_0000u32; w * h];
    for s in &screens {
        let Some((pixels, sw, sh)) = draw_screen(desk, frames, scene, s.number) else { continue };
        let x0 = ((s.place.x - area.x) * factor) as usize;
        let y0 = ((s.place.y - area.y) * factor) as usize;
        for row in 0..sh as usize {
            let y = y0 + row;
            if y >= h {
                break;
            }
            let take = (sw as usize).min(w.saturating_sub(x0));
            let src = &pixels[row * sw as usize..row * sw as usize + take];
            out[y * w + x0..y * w + x0 + take].copy_from_slice(src);
        }
    }
    Some(Picture { pixels: out, width: w as u32, height: h as u32 })
}

/// One window: drawn alone on the screen holding most of it, and cut out at that screen's scale.
/// On a turned screen the device buffer is turned too, so the window's place in it isn't its
/// place in the space: there the whole screen is given instead (an open question in note 0040).
fn window(desk: &Desk, frames: &dyn Frames, scene: &Scene, bounds: Rect) -> Option<Picture> {
    let screen =
        desk.space().screens().iter().filter(|s| s.place.mirrors == 0).max_by_key(|s| {
            let i = s.rect().intersect(&bounds);
            i64::from(i.width.max(0)) * i64::from(i.height.max(0))
        })?;
    let (pixels, sw, sh) = draw_screen(desk, frames, scene, screen.number)?;
    if screen.sideways() || screen.place.rotation != 0 {
        return Some(Picture { pixels, width: sw, height: sh });
    }
    let f = screen.factor();
    let part = bounds.intersect(&screen.rect());
    let (x0, y0) = ((part.x - screen.place.x) * f, (part.y - screen.place.y) * f);
    let (w, h) = (part.width * f, part.height * f);
    if w <= 0 || h <= 0 {
        return None;
    }
    let (x0, y0, w, h) = (x0 as usize, y0 as usize, w as usize, h as usize);
    let mut out = Vec::with_capacity(w * h);
    for row in y0..(y0 + h).min(sh as usize) {
        let start = row * sw as usize + x0;
        out.extend_from_slice(&pixels[start..start + w.min(sw as usize - x0)]);
    }
    let h = out.len() / w;
    Some(Picture { pixels: out, width: w as u32, height: h as u32 })
}
