// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The small menu on a right click on the wallpaper, with two items, Screens… and Wallpaper…
//! (docs/design/0024-the-session-desktop.md, section 6).
//!
//! It is drawn in the same way as the start menu (`menu.rs`): a popup window that is exactly
//! the menu, in the start menu's paper, text and highlight, so the two look alike. A *popup* is
//! a window the display server closes by itself when the user clicks elsewhere; the desktop
//! opens one over the wallpaper with the serial of the click (`apps/desktop`).

use crate::look;
use pbr_draw::{Canvas, Rect, TextStyle};

/// The menu's items, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WallItem {
    /// Arrange the screens.
    Screens,
    /// Choose the wallpaper.
    Wallpaper,
}

impl WallItem {
    /// Every item, in order.
    pub const ALL: [WallItem; 2] = [WallItem::Screens, WallItem::Wallpaper];

    /// The item's words.
    pub fn label(self) -> &'static str {
        match self {
            WallItem::Screens => "Screens\u{2026}",
            WallItem::Wallpaper => "Wallpaper\u{2026}",
        }
    }
}
/// The menu's size, in logical pixels: the item's row and the room around it.
const WIDTH: i32 = 132;
const PAD: i32 = 4;
const ROW: i32 = 26;
/// Where the label starts, from the left edge.
const TEXT_X: i32 = 14;

/// The menu: which item is under the pointer decides how it is drawn.
#[derive(Clone, Copy, Debug, Default)]
pub struct WallMenu {
    /// The item under the pointer, drawn highlighted.
    pub hovered: Option<WallItem>,
}

impl WallMenu {
    /// Its size in logical pixels.
    pub fn size() -> (i32, i32) {
        (WIDTH, ROW * WallItem::ALL.len() as i32 + 2 * PAD)
    }

    /// The item (`x`, `y`), in the menu's own logical pixels, is on, if any.
    pub fn hits(x: i32, y: i32) -> Option<WallItem> {
        let (w, h) = Self::size();
        if x < 0 || x >= w || y < PAD || y >= h - PAD {
            return None;
        }
        WallItem::ALL.get(((y - PAD) / ROW) as usize).copied()
    }

    /// Draws it into `canvas` (sized [`WallMenu::size`], any scale) at 0, 0. The four corners
    /// outside the rounded shape are left as they were.
    pub fn draw(&self, canvas: &mut Canvas<'_>) {
        let (w, h) = Self::size();
        canvas.fill_round_rect(Rect::new(0, 0, w, h), 6, look::C_MENU);
        for (n, item) in WallItem::ALL.into_iter().enumerate() {
            let top = PAD + ROW * n as i32;
            if self.hovered == Some(item) {
                canvas.fill_round_rect(
                    Rect::new(PAD, top, w - 2 * PAD, ROW),
                    4,
                    look::C_MENU_HOVER,
                );
            }
            crate::text(canvas, TEXT_X, top + 9, item.label(), look::C_MENU_TEXT, TextStyle::PLAIN);
        }
    }
}
