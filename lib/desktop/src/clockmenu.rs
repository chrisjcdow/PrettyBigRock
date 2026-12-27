// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The two small popups of the taskbar's clock (docs/design/0024-the-session-desktop.md,
//! section 6; docs/design/0041-time-zones-and-kinds-of-file.md, section 3):
//!
//! - [`ClockMenu`], from a right click: one item, Time zone…, which opens the dialog
//!   ([`crate::timezone_window`]). It is drawn as the wallpaper's menu is ([`crate::wallmenu`]).
//! - [`ClockInfo`], from a left click: each clock's full day, time and abbreviation, one to a
//!   line, with a few words more about another world (note 0044). It is the clocks' "hover text" (decision 10: each extra clock shows its full text, and
//!   when the extras don't fit the bar they are only here). The display server has no tooltips
//!   (a window that appears when the pointer rests), and a *popup* (a window the display server
//!   closes when the user clicks elsewhere) can only be opened by a click, which gives it the
//!   *serial* it needs (the number of the key or button press that asked for it).

use crate::look;
use alloc::string::String;
use pbr_draw::{Canvas, Rect, TextStyle};

/// The menu's size, in logical pixels: the item's row and the room around it.
const WIDTH: i32 = 132;
const PAD: i32 = 4;
const ROW: i32 = 26;
/// Where the label starts, from the left edge.
const TEXT_X: i32 = 14;

/// The right-click menu on the clock: its one item.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClockMenu {
    /// The pointer is on the item: drawn highlighted.
    pub hovered: bool,
}

impl ClockMenu {
    /// The item's words.
    pub const LABEL: &'static str = "Time zone\u{2026}";

    /// Its size in logical pixels.
    pub fn size() -> (i32, i32) {
        (WIDTH, ROW + 2 * PAD)
    }

    /// Whether (`x`, `y`), in the menu's own logical pixels, is on the item.
    pub fn hits(x: i32, y: i32) -> bool {
        let (w, h) = Self::size();
        x >= 0 && x < w && y >= PAD && y < h - PAD
    }

    /// Draws it into `canvas` (sized [`ClockMenu::size`], any scale) at 0, 0.
    pub fn draw(&self, canvas: &mut Canvas<'_>) {
        let (w, h) = Self::size();
        canvas.fill_round_rect(Rect::new(0, 0, w, h), 6, look::C_MENU);
        if self.hovered {
            canvas.fill_round_rect(Rect::new(PAD, PAD, w - 2 * PAD, ROW), 4, look::C_MENU_HOVER);
        }
        crate::text(canvas, TEXT_X, PAD + 9, Self::LABEL, look::C_MENU_TEXT, TextStyle::PLAIN);
    }
}

/// The left-click popup on the clock: a line for each clock, and more under another world's.
#[derive(Clone, Copy, Debug)]
pub struct ClockInfo<'a> {
    /// The lines, as `clock::hover_card` writes them.
    pub lines: &'a [String],
}

/// A line's height and the room around the text.
const INFO_ROW: i32 = 20;
const INFO_PAD: i32 = 10;

impl ClockInfo<'_> {
    /// Its size in logical pixels: as wide as its longest line.
    pub fn size(&self) -> (i32, i32) {
        let widest = self.lines.iter().map(|l| TextStyle::PLAIN.width(l)).max().unwrap_or(0);
        let rows = i32::try_from(self.lines.len()).unwrap_or(0);
        (widest.saturating_add(2 * INFO_PAD).max(WIDTH), rows * INFO_ROW + 2 * INFO_PAD)
    }

    /// The widest a line may be, and the most lines, on a screen `width` by `height` logical
    /// pixels: what [`crate::clock::hover_card`] needs. Lines much longer than this are hard to
    /// read even where there is room.
    pub fn room(width: i32, height: i32) -> (i32, usize) {
        let wide = width.saturating_sub(2 * INFO_PAD + 8).clamp(0, 460);
        let tall = height.saturating_sub(crate::taskbar::HEIGHT + 2 * INFO_PAD + 8) / INFO_ROW;
        (wide, usize::try_from(tall).unwrap_or(0))
    }

    /// Draws it into `canvas` (sized [`ClockInfo::size`], any scale) at 0, 0.
    pub fn draw(&self, canvas: &mut Canvas<'_>) {
        let (w, h) = self.size();
        canvas.fill_round_rect(Rect::new(0, 0, w, h), 6, look::C_MENU);
        for (n, line) in self.lines.iter().enumerate() {
            let y = INFO_PAD + INFO_ROW * n as i32 + 5;
            crate::text(canvas, INFO_PAD, y, line, look::C_MENU_TEXT, TextStyle::PLAIN);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    #[test]
    fn the_menus_item_is_where_it_is_drawn() {
        let (w, h) = ClockMenu::size();
        assert!(ClockMenu::hits(w / 2, h / 2));
        assert!(!ClockMenu::hits(w / 2, 1));
        assert!(!ClockMenu::hits(-1, h / 2));
        assert!(!ClockMenu::hits(w, h / 2));
    }

    #[test]
    fn the_info_is_as_wide_as_its_longest_line() {
        let lines = vec![
            "Mars: short".to_string(),
            "Europe/London: Wednesday 9 December 2026, 08:52 GMT".to_string(),
        ];
        let (w, h) = ClockInfo { lines: &lines }.size();
        assert_eq!(h, 2 * INFO_ROW + 2 * INFO_PAD);
        assert!(w > TextStyle::PLAIN.width(&lines[1]));
        assert_eq!(ClockInfo { lines: &[] }.size().1, 2 * INFO_PAD);
    }
}
