// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The text grid: the characters on the screen, a cursor, and a record of what changed.
//!
//! The console service draws this grid on the framebuffer. Keeping the grid separate from the
//! drawing has two uses: all the rules about wrapping, scrolling and tabs can be tested on the
//! host, and the console can redraw only the rows that changed instead of the whole screen.
//!
//! Nothing here panics, whatever text it is given. A [`Vec`] is Rust's growable array; every
//! position is checked against the grid's size before it is used.

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

/// The most cells a grid may have (about 4 million, a screen far bigger than any we have), so
/// that a corrupt screen size cannot ask for all of memory.
pub const MAX_CELLS: usize = 1 << 22;

/// Tab stops are every this many columns.
pub const TAB_STOP: usize = 8;

/// The character that is drawn for `c`: itself if the system font has a drawing for it
/// (ASCII, the accented Latin letters and some punctuation: `lib/font`), `?` for anything
/// else, control characters included. (Until M6 only ASCII was kept; keyboard layouts type
/// `£` and `ê`, and the font has had them since note 0023.)
pub fn printable(c: char) -> char {
    if !c.is_control() && pbr_font::lookup(c).is_some() { c } else { '?' }
}

/// What changed in a [`Grid`] since the last [`Grid::take_changes`].
///
/// A console that keeps the previous picture on the screen can bring it up to date by first
/// moving its pixels up by [`Changes::scrolled`] rows, if that is not 0, and then redrawing
/// the rows in [`Changes::dirty_rows`]. (The dirty rows are counted after the scroll, as the
/// grid now is.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changes {
    /// How many rows the grid scrolled up by (never more than the grid's rows). The rows it
    /// scrolled in at the bottom are among the dirty ones.
    pub scrolled: usize,
    dirty: Vec<bool>,
}

impl Changes {
    /// The numbers of the rows to redraw, from the top. (`impl Iterator` means "something that
    /// can be looped over", without saying exactly what.)
    pub fn dirty_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.dirty.iter().enumerate().filter(|(_, d)| **d).map(|(row, _)| row)
    }

    /// Whether nothing changed.
    pub fn is_empty(&self) -> bool {
        self.scrolled == 0 && !self.dirty.contains(&true)
    }
}

/// A row kept above the screen: its characters, and whether it ran on into the next row.
#[derive(Clone, Debug)]
struct Kept {
    /// Without trailing spaces, unless it runs on (then its spaces are part of the line).
    cells: Vec<char>,
    runs_on: bool,
}

/// A screen of text: `columns` by `rows` characters, and where the next character goes.
#[derive(Clone, Debug)]
pub struct Grid {
    columns: usize,
    rows: usize,
    cells: Vec<char>,
    /// For each row, whether it *runs on* into the next: its text reached the right edge and
    /// carried on below, with no newline between. Together those rows are one line of text,
    /// so a screen of another size can join them up and wrap them again at its own width
    /// ([`Grid::carry_from`]), the way most terminals do it ("reflow"). A row ended by a
    /// newline, or never written past its edge, doesn't run on.
    runs_on: Vec<bool>,
    /// Where the next character goes. `col` can be `columns`: the row is full, and the next
    /// character starts a new row. (Waiting to wrap until a character arrives, instead of
    /// wrapping at once, means a line of exactly `columns` characters followed by a newline
    /// does not leave a blank row.)
    col: usize,
    row: usize,
    dirty: Vec<bool>,
    scrolled: usize,
    /// Rows that scrolled off the top, oldest first, when scrollback is on (see
    /// [`Grid::set_scrollback`]). Each is kept without its trailing spaces (unless it runs
    /// on), so a mostly empty screen costs little; a column past a row's end is a space.
    history: VecDeque<Kept>,
    /// How many rows `history` may hold: 0 keeps none (the console's way).
    history_limit: usize,
    /// A number that changes whenever rows move or are wiped: every row that scrolls off the
    /// top adds one, and so does clearing. A window that shows the grid compares it with the
    /// last one it saw, to know that what it remembers of the screen (a selection) no longer
    /// matches. It wraps round, which is harmless: only a change matters.
    moves: u64,
}

impl Grid {
    /// A blank grid, with the cursor at the top left. `None` if it would have no cells (a
    /// screen with no room for text) or too many ([`MAX_CELLS`]).
    pub fn new(columns: usize, rows: usize) -> Option<Grid> {
        let cells = columns.checked_mul(rows)?;
        if cells == 0 || cells > MAX_CELLS {
            return None;
        }
        Some(Grid {
            columns,
            rows,
            cells: vec![' '; cells],
            runs_on: vec![false; rows],
            col: 0,
            row: 0,
            // Everything is new to a console that has not drawn it yet.
            dirty: vec![true; rows],
            scrolled: 0,
            history: VecDeque::new(),
            history_limit: 0,
            moves: 0,
        })
    }

    /// Keeps up to `limit` rows that scroll off the top, to look back at (0 keeps none, which
    /// is how a grid starts, and drops what was kept). A [`VecDeque`] is a list that is cheap
    /// to add to at one end and take from the other: the oldest row goes when it is full.
    pub fn set_scrollback(&mut self, limit: usize) {
        self.history_limit = limit;
        self.trim_history();
    }

    /// How many rows may be kept above the screen (see [`Grid::set_scrollback`]).
    pub fn history_limit(&self) -> usize {
        self.history_limit
    }

    /// How many rows are kept above the screen.
    pub fn scrollback_len(&self) -> usize {
        self.history.len()
    }

    /// The character `back` rows above where the screen is now, at (`col`, `row`): with
    /// `back` 0 it is [`Grid::cell`]; with `back` 3 the screen is looked at as it was 3 rows
    /// earlier, so its first row is the kept row 3 from the end. A space where there is
    /// nothing (before the first kept row, or past the end of a row).
    pub fn cell_back(&self, back: usize, col: usize, row: usize) -> char {
        // The rows above the screen, then the screen, as one list: `at` counts along it.
        let at = (self.history.len() + row).checked_sub(back);
        match at {
            Some(at) if at < self.history.len() => {
                self.history[at].cells.get(col).copied().unwrap_or(' ')
            }
            Some(at) => self.cell(col, at - self.history.len()),
            None => ' ',
        }
    }

    /// A number that changes whenever rows scroll off the top or the grid is cleared (see
    /// the field's note).
    pub fn moves(&self) -> u64 {
        self.moves
    }

    /// Drops the oldest kept rows beyond the limit.
    fn trim_history(&mut self) {
        while self.history.len() > self.history_limit {
            self.history.pop_front();
        }
    }

    /// Keeps `row` (a row of this grid) as the newest row above the screen, if rows are kept.
    fn keep_row(&mut self, row: usize) {
        if self.history_limit == 0 {
            return;
        }
        let cells = &self.cells[row * self.columns..(row + 1) * self.columns];
        let runs_on = self.runs_on[row];
        let used = if runs_on { cells.len() } else { trimmed_len(cells) };
        self.history.push_back(Kept { cells: cells[..used].to_vec(), runs_on });
        self.trim_history();
    }

    /// Carries over what `old`, the screen this one replaces, showed and kept, so a window
    /// that changes size keeps showing what it showed. Rows that ran on into the next are
    /// joined up into the lines they were, and every line is wrapped again at this screen's
    /// width: a line split over two rows on a narrow screen is one row again on a wide one.
    /// That goes for the rows kept above the screen too. The text goes onto this screen from
    /// the top, down to the row the cursor is on, and the cursor goes where it was in that
    /// text; what doesn't fit goes into the rows kept above the screen (without scrollback it
    /// is dropped). Blank rows below both the text and the cursor are not carried.
    pub fn carry_from(&mut self, old: Grid) {
        self.carry_from_looking_back(old, 0);
    }

    /// [`Grid::carry_from`], for a window that was looking `back` rows above the screen (see
    /// [`Grid::cell_back`]): answers how far back this grid must be looked at for the same text
    /// to be at the top of the view, so that a resize doesn't take the reader away from what
    /// they scrolled back to. The row at the top follows its line through the rewrapping. 0
    /// (the live screen) if `back` was 0, or that text is no longer kept.
    pub fn carry_from_looking_back(&mut self, mut old: Grid, back: usize) -> usize {
        let width = self.columns;
        let (old_col, old_row) = (old.col, old.row);
        // `rchunks` counts rows from the bottom, so the last used row is `rows - position`.
        let used = old.cells.rchunks(old.columns).position(|row| row.iter().any(|c| *c != ' '));
        let used = used.map_or(0, |p| old.rows - p);
        // The cursor's own row comes too when something is on it before the cursor, or the
        // row above runs on into it (the cursor is then still on that line).
        let joined_above = old_row > 0 && old.runs_on[old_row - 1];
        let carried = used.max(old_row + usize::from(old_col > 0 || joined_above));

        // 1. The lines, as they were written: kept rows, then the screen's, each joined to
        // the row before when that one ran on into it.
        let mut lines = Lines::default();
        // The row at the top of the view, counted along the kept rows and then the screen's,
        // and where it starts in its line: (which line, how far along).
        let top = (back > 0).then(|| old.history.len().saturating_sub(back));
        let mut anchor = None;
        let kept_rows = old.history.len();
        for (i, kept) in core::mem::take(&mut old.history).into_iter().enumerate() {
            if Some(i) == top {
                anchor = Some(lines.place(0));
            }
            lines.add(kept.cells, kept.runs_on);
        }
        // Where the cursor is: (which line, how far along it).
        let mut cursor = None;
        for row in 0..carried {
            if Some(kept_rows + row) == top {
                anchor = Some(lines.place(0));
            }
            let cells = old.row(row);
            let runs_on = old.runs_on[row];
            let mut text =
                if runs_on { cells.to_vec() } else { cells[..trimmed_len(cells)].to_vec() };
            if row == old_row {
                // The cursor may be past the text (after spaces written): keep those spaces.
                if text.len() < old_col {
                    text.resize(old_col, ' ');
                }
                cursor = Some(lines.place(old_col));
            }
            lines.add(text, runs_on);
        }

        // 2. Each line wrapped at this screen's width: every piece but its last runs on.
        let mut rows: Vec<(&[char], bool)> = Vec::new();
        let mut cursor_at = None;
        // Where the top of the view went, as a row of `rows`.
        let mut anchor_row = None;
        for (i, line) in lines.lines.iter().enumerate() {
            let first = rows.len();
            if let Some((_, along)) = anchor.filter(|(at, _)| *at == i) {
                anchor_row = Some(first + along / width);
            }
            if line.is_empty() {
                rows.push((&[], false));
            } else {
                let pieces = line.len().div_ceil(width);
                rows.extend(line.chunks(width).enumerate().map(|(n, p)| (p, n + 1 < pieces)));
            }
            if let Some((_, along)) = cursor.filter(|(at, _)| *at == i) {
                // A cursor at the end of a full piece waits there to wrap, as on any row.
                let (piece, col) = match (along / width, along % width) {
                    (piece, 0) if piece > 0 => (piece - 1, width),
                    at => at,
                };
                cursor_at = Some((col, first + piece));
            }
        }
        // Otherwise the cursor starts the row after the carried text.
        let (cursor_col, cursor_row) = cursor_at.unwrap_or((0, rows.len()));

        // 3. Rows that don't fit go above the screen, from the top, so that the cursor's row
        // is on it.
        let over = (cursor_row + 1).saturating_sub(self.rows);
        self.history.clear();
        // Only the newest `history_limit` of them are kept.
        let from = over.saturating_sub(self.history_limit);
        if self.history_limit > 0 {
            for (cells, runs_on) in &rows[from..over] {
                let used = if *runs_on { cells.len() } else { trimmed_len(cells) };
                self.history.push_back(Kept { cells: cells[..used].to_vec(), runs_on: *runs_on });
            }
        }
        for (row, (cells, runs_on)) in rows[over..].iter().take(self.rows).enumerate() {
            for (col, c) in cells.iter().enumerate() {
                self.put_at(col, row, *c);
            }
            self.runs_on[row] = *runs_on;
        }
        self.set_cursor(cursor_col, cursor_row - over);
        self.moves = self.moves.wrapping_add(1);
        // Rows back from the screen's first row (`over`) to the anchor's; nothing if the
        // anchor is on the screen, or went with the oldest rows.
        match anchor_row {
            Some(r) if r >= from && r < over => over - r,
            Some(r) if r < from => self.history.len(),
            _ => 0,
        }
    }

    /// Says whether `row` runs on into the next (see the field's note), for text put on the
    /// grid with [`Grid::put_at`]: the line editor's view paints a long line that way.
    pub fn set_runs_on(&mut self, row: usize, runs_on: bool) {
        if let Some(r) = self.runs_on.get_mut(row) {
            *r = runs_on;
        }
    }

    /// Whether `row` runs on into the next (`false` outside the grid).
    pub fn runs_on(&self, row: usize) -> bool {
        self.runs_on.get(row).copied().unwrap_or(false)
    }

    /// Characters across.
    pub fn columns(&self) -> usize {
        self.columns
    }

    /// Rows down.
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Where the next character goes: (column, row), counted from 0 at the top left. The
    /// column is `columns()` when the row is full (see the field's note).
    pub fn cursor(&self) -> (usize, usize) {
        (self.col, self.row)
    }

    /// Moves the cursor. The row is held to the last row, and the column to `columns()`.
    pub fn set_cursor(&mut self, col: usize, row: usize) {
        self.col = col.min(self.columns);
        self.row = row.min(self.rows - 1);
    }

    /// The character at (`col`, `row`), or a space outside the grid.
    pub fn cell(&self, col: usize, row: usize) -> char {
        if col < self.columns && row < self.rows {
            self.cells[row * self.columns + col]
        } else {
            ' '
        }
    }

    /// The characters of one row (empty for a row outside the grid).
    pub fn row(&self, row: usize) -> &[char] {
        if row >= self.rows {
            return &[];
        }
        &self.cells[row * self.columns..(row + 1) * self.columns]
    }

    /// Puts `c` (drawn as [`printable`] says) at (`col`, `row`) without moving the cursor.
    /// Does nothing outside the grid. The row is only marked changed if the cell was.
    pub fn put_at(&mut self, col: usize, row: usize, c: char) {
        if col >= self.columns || row >= self.rows {
            return;
        }
        let c = printable(c);
        let cell = &mut self.cells[row * self.columns + col];
        if *cell != c {
            *cell = c;
            self.dirty[row] = true;
        }
    }

    /// If the cursor is at the end of a full row, moves it to the start of the next one
    /// (scrolling if that is past the bottom), as writing another character would.
    pub fn wrap_pending(&mut self) {
        if self.col >= self.columns {
            // The text goes on below without a newline: this row runs on.
            self.runs_on[self.row] = true;
            self.newline();
        }
    }

    /// Moves the cursor to the start of the next row, scrolling up one row if it was on the
    /// last.
    fn newline(&mut self) {
        self.col = 0;
        if self.row + 1 < self.rows {
            self.row += 1;
        } else {
            self.scroll_up(1);
        }
    }

    /// Writes `text` at the cursor.
    /// - `\n` starts a new row; `\r` goes back to the start of the row.
    /// - `\t` moves to the next multiple of [`TAB_STOP`] (or the end of the row), filling the
    ///   cells it passes with spaces. In a full row it does nothing.
    /// - A character that would go past the right edge starts a new row first; at the bottom
    ///   the top row goes (the grid scrolls up).
    /// - A character the font can't draw is written as `?` ([`printable`]).
    pub fn write_str(&mut self, text: &str) {
        for c in text.chars() {
            match c {
                '\n' => {
                    // The line ends here, whatever this row held before.
                    self.runs_on[self.row] = false;
                    self.newline();
                }
                '\r' => self.col = 0,
                '\t' => {
                    let stop = ((self.col / TAB_STOP + 1) * TAB_STOP).min(self.columns);
                    while self.col < stop {
                        self.put_at(self.col, self.row, ' ');
                        self.col += 1;
                    }
                }
                c => {
                    self.wrap_pending();
                    self.put_at(self.col, self.row, c);
                    self.col += 1;
                }
            }
        }
    }

    /// Moves every row up by `n` (at most all of them), dropping the top ones and adding blank
    /// rows at the bottom. The cursor does not move. A console that keeps the screen's pixels
    /// can move them too, instead of redrawing (see [`Changes`]).
    pub fn scroll_up(&mut self, n: usize) {
        let n = n.min(self.rows);
        if n == 0 {
            return;
        }
        for row in 0..n {
            self.keep_row(row);
        }
        self.moves = self.moves.wrapping_add(n as u64);
        let keep = (self.rows - n) * self.columns;
        self.cells.copy_within(n * self.columns.., 0);
        self.cells[keep..].fill(' ');
        self.runs_on.copy_within(n.., 0);
        self.runs_on[self.rows - n..].fill(false);
        // A row that was waiting to be redrawn still is, in its new place.
        self.dirty.copy_within(n.., 0);
        self.dirty[self.rows - n..].fill(true);
        self.scrolled = (self.scrolled + n).min(self.rows);
    }

    /// Empties the grid, and forgets the rows kept above it, and puts the cursor at the top
    /// left.
    pub fn clear(&mut self) {
        self.cells.fill(' ');
        self.runs_on.fill(false);
        // Clearing is asked for, so what had scrolled away goes too.
        self.history.clear();
        self.moves = self.moves.wrapping_add(1);
        self.col = 0;
        self.row = 0;
        self.dirty.fill(true);
        // Whatever was scrolled is gone anyway: everything is dirty.
        self.scrolled = 0;
    }

    /// Marks every row as changed, for a console that has to draw it all (on a new screen).
    pub fn mark_all_dirty(&mut self) {
        self.dirty.fill(true);
        self.scrolled = 0;
    }

    /// What changed since the last call (or since the grid was made), and forgets it.
    pub fn take_changes(&mut self) -> Changes {
        let dirty = core::mem::replace(&mut self.dirty, vec![false; self.rows]);
        Changes { scrolled: core::mem::take(&mut self.scrolled), dirty }
    }
}

/// How many of `cells` there are up to the last that isn't a space.
fn trimmed_len(cells: &[char]) -> usize {
    cells.iter().rposition(|c| *c != ' ').map_or(0, |last| last + 1)
}

/// Lines of text being put back together from rows, for [`Grid::carry_from`]. (`Default`
/// makes an empty one: `#[derive]` asks the compiler to write that for us.)
#[derive(Default)]
struct Lines {
    lines: Vec<Vec<char>>,
    /// Whether the last row added runs on, so that the next one belongs to the same line.
    open: bool,
}

impl Lines {
    /// Adds a row's text: to the last line if the row before ran on into it, or as a new line.
    fn add(&mut self, text: Vec<char>, runs_on: bool) {
        match self.lines.last_mut() {
            Some(last) if self.open => last.extend(text),
            _ => self.lines.push(text),
        }
        self.open = runs_on;
    }

    /// Where column `col` of the row to be added next will be: (which line, how far along).
    fn place(&self, col: usize) -> (usize, usize) {
        match self.lines.last() {
            Some(last) if self.open => (self.lines.len() - 1, last.len() + col),
            _ => (self.lines.len(), col),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;

    /// The grid as text: one string per row, trailing spaces left as they are.
    fn rows(g: &Grid) -> Vec<String> {
        (0..g.rows()).map(|r| g.row(r).iter().collect()).collect()
    }

    fn grid(columns: usize, rows: usize) -> Grid {
        Grid::new(columns, rows).unwrap()
    }

    /// A small deterministic random number generator (xorshift64*).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
    }

    #[test]
    fn an_empty_grid_is_refused() {
        assert!(Grid::new(0, 0).is_none());
        assert!(Grid::new(0, 5).is_none());
        assert!(Grid::new(5, 0).is_none());
        assert!(Grid::new(usize::MAX, 2).is_none());
        assert!(Grid::new(MAX_CELLS + 1, 1).is_none());
        assert!(Grid::new(MAX_CELLS, 1).is_some());
        assert!(Grid::new(1, 1).is_some());
    }

    #[test]
    fn text_goes_where_the_cursor_is() {
        let mut g = grid(6, 3);
        g.write_str("ab\ncd");
        assert_eq!(rows(&g), ["ab    ", "cd    ", "      "]);
        assert_eq!(g.cursor(), (2, 1));
        g.write_str("\r!");
        assert_eq!(g.row(1).iter().collect::<String>(), "!d    ");
        assert_eq!(g.cell(0, 1), '!');
        assert_eq!(g.cell(99, 99), ' ');
    }

    #[test]
    fn long_lines_wrap_and_a_full_row_waits_for_the_next_character() {
        let mut g = grid(4, 3);
        g.write_str("abcd");
        assert_eq!(g.cursor(), (4, 0), "the row is full but the cursor waits");
        g.write_str("\n");
        assert_eq!(g.cursor(), (0, 1), "so a newline right after does not leave a blank row");
        g.write_str("efghi");
        assert_eq!(rows(&g), ["abcd", "efgh", "i   "]);
        assert_eq!(g.cursor(), (1, 2));
    }

    #[test]
    fn the_top_row_goes_at_the_bottom() {
        let mut g = grid(3, 2);
        g.write_str("aaa\nbbb\nccc");
        assert_eq!(rows(&g), ["bbb", "ccc"]);
        assert_eq!(g.cursor(), (3, 1));
        g.write_str("d");
        assert_eq!(rows(&g), ["ccc", "d  "]);
        assert_eq!(g.cursor(), (1, 1));
    }

    #[test]
    fn tabs_go_to_the_next_multiple_of_eight() {
        let mut g = grid(20, 2);
        g.write_str("a\tb\tc");
        assert_eq!(g.row(0).iter().collect::<String>(), "a       b       c   ");
        // At a tab stop, a tab goes to the next one.
        g.write_str("\n12345678\tx");
        assert_eq!(g.row(1).iter().collect::<String>(), "12345678        x   ");
        // Near the edge a tab stops at the edge, and in a full row it does nothing.
        let mut g = grid(10, 2);
        g.write_str("123456789\t");
        assert_eq!(g.cursor(), (10, 0));
        g.write_str("\t");
        assert_eq!(g.cursor(), (10, 0));
        g.write_str("z");
        assert_eq!(g.cell(0, 1), 'z');
        // It overwrites with spaces, not leaving old text behind.
        let mut g = grid(10, 1);
        g.write_str("abcdefghij\r\t");
        assert_eq!(g.row(0).iter().collect::<String>(), "        ij");
    }

    #[test]
    fn carriage_returns_overwrite() {
        let mut g = grid(5, 2);
        g.write_str("hello\rjy");
        assert_eq!(rows(&g), ["jyllo", "     "]);
        g.write_str("\r\r\r");
        assert_eq!(g.cursor(), (0, 0));
    }

    #[test]
    fn anything_else_is_a_question_mark() {
        let mut g = grid(12, 1);
        g.write_str("caf\u{4e2d} \u{1F600}\x08\x7f\0~");
        assert_eq!(g.row(0).iter().collect::<String>(), "caf? ????~  ");
        assert_eq!(printable('a'), 'a');
        assert_eq!(printable('\u{e9}'), '\u{e9}', "é is in the font");
        assert_eq!(printable('£'), '£');
        assert_eq!(printable('\u{4e2d}'), '?', "a character the font lacks");
        assert_eq!(printable('\u{7f}'), '?');
        assert_eq!(printable('\n'), '?');
    }

    #[test]
    fn a_one_by_one_grid_works() {
        let mut g = grid(1, 1);
        g.write_str("abc\n\n\nd");
        assert_eq!(g.row(0), ['d']);
        g.write_str("\te\r\t");
        assert_eq!(g.row(0), [' ']);
        g.write_str("\u{e9}");
        assert_eq!(g.cursor(), (1, 0));
        g.scroll_up(5);
        g.clear();
        assert_eq!(g.cursor(), (0, 0));
        g.set_cursor(9, 9);
        assert_eq!(g.cursor(), (1, 0));
    }

    #[test]
    fn only_newlines() {
        let mut g = grid(3, 4);
        g.write_str(&"\n".repeat(1000));
        assert_eq!(rows(&g), ["   "; 4]);
        assert_eq!(g.cursor(), (0, 3));
        let mut g = grid(80, 25);
        g.write_str("x");
        g.write_str(&"\n".repeat(25));
        assert_eq!(g.cell(0, 0), ' ');
    }

    #[test]
    fn scrolling_by_hand() {
        let mut g = grid(2, 4);
        g.write_str("aabbccdd");
        g.scroll_up(1);
        assert_eq!(rows(&g), ["bb", "cc", "dd", "  "]);
        g.scroll_up(0);
        assert_eq!(rows(&g), ["bb", "cc", "dd", "  "]);
        g.scroll_up(3);
        assert_eq!(rows(&g), ["  "; 4]);
        g.write_str("zz");
        g.scroll_up(usize::MAX);
        assert_eq!(rows(&g), ["  "; 4]);
    }

    #[test]
    fn it_remembers_which_rows_changed() {
        let mut g = grid(4, 4);
        // A new grid is all new.
        let c = g.take_changes();
        assert_eq!(c.dirty_rows().collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert!(g.take_changes().is_empty());
        g.write_str("ab\n\ncd");
        let c = g.take_changes();
        assert_eq!(c.scrolled, 0);
        assert_eq!(c.dirty_rows().collect::<Vec<_>>(), [0, 2]);
        // Writing what is there already changes nothing.
        g.set_cursor(0, 0);
        g.write_str("ab");
        g.put_at(0, 2, 'c');
        assert!(g.take_changes().is_empty());
        // Moving the cursor and writing nothing changes nothing either.
        g.set_cursor(3, 3);
        g.write_str("");
        assert!(g.take_changes().is_empty());
        g.mark_all_dirty();
        assert_eq!(g.take_changes().dirty_rows().count(), 4);
        g.clear();
        let c = g.take_changes();
        assert_eq!((c.scrolled, c.dirty_rows().count()), (0, 4));
    }

    #[test]
    fn scrolling_is_recorded_and_moves_pending_changes_up() {
        let mut g = grid(2, 4);
        g.write_str("aabbcc");
        g.take_changes();
        g.set_cursor(0, 1);
        g.write_str("B"); // row 1 changes...
        g.scroll_up(1); // ...then moves to row 0
        let c = g.take_changes();
        assert_eq!(c.scrolled, 1);
        assert_eq!(c.dirty_rows().collect::<Vec<_>>(), [0, 3]);
        g.scroll_up(2);
        g.scroll_up(3);
        let c = g.take_changes();
        assert_eq!(c.scrolled, 4, "never more than the grid has");
        assert_eq!(c.dirty_rows().count(), 4);
    }

    #[test]
    fn rows_that_scroll_off_the_top_are_kept_when_asked() {
        let mut g = grid(4, 2);
        g.write_str("aaaa\nbbbb\ncc\ndd");
        assert_eq!(g.scrollback_len(), 0, "nothing is kept unless asked for");
        let mut g = grid(4, 2);
        g.set_scrollback(10);
        g.write_str("aaaa\nbbbb\ncc\ndd");
        assert_eq!(rows(&g), ["cc  ", "dd  "]);
        assert_eq!(g.scrollback_len(), 2);
        // Looking back: the screen as it was 1 row and 2 rows earlier.
        let seen = |g: &Grid, back: usize| -> Vec<String> {
            (0..2).map(|r| (0..4).map(|c| g.cell_back(back, c, r)).collect()).collect()
        };
        assert_eq!(seen(&g, 0), ["cc  ", "dd  "]);
        assert_eq!(seen(&g, 1), ["bbbb", "cc  "]);
        assert_eq!(seen(&g, 2), ["aaaa", "bbbb"]);
        // Further back than anything kept is blank.
        assert_eq!(seen(&g, 3), ["    ", "aaaa"]);
        assert_eq!(seen(&g, 99), ["    ", "    "]);
    }

    #[test]
    fn scrollback_is_limited_and_drops_the_oldest() {
        let mut g = grid(3, 1);
        g.set_scrollback(2);
        g.write_str("a\nb\nc\nd\ne");
        assert_eq!(g.scrollback_len(), 2);
        assert_eq!(g.cell_back(2, 0, 0), 'c');
        assert_eq!(g.cell_back(1, 0, 0), 'd');
        assert_eq!(g.cell_back(0, 0, 0), 'e');
        // A smaller limit trims at once; none drops it all.
        g.set_scrollback(1);
        assert_eq!(g.scrollback_len(), 1);
        g.set_scrollback(0);
        assert_eq!(g.scrollback_len(), 0);
        g.write_str("\nf\ng");
        assert_eq!(g.scrollback_len(), 0);
    }

    #[test]
    fn clearing_forgets_the_kept_rows_and_every_move_is_counted() {
        let mut g = grid(3, 2);
        g.set_scrollback(5);
        let start = g.moves();
        g.write_str("a\nb\nc");
        assert_ne!(g.moves(), start, "scrolling is a move");
        let after = g.moves();
        g.write_str("x");
        assert_eq!(g.moves(), after, "writing without scrolling is not");
        g.clear();
        assert_eq!(g.scrollback_len(), 0);
        assert_ne!(g.moves(), after);
        assert_eq!(g.cell_back(1, 0, 0), ' ');
    }

    /// The rows kept above `g`'s screen, oldest first, `width` characters of each.
    fn kept(g: &Grid, width: usize) -> Vec<String> {
        let n = g.scrollback_len();
        (0..n).map(|i| (0..width).map(|c| g.cell_back(n - i, c, 0)).collect()).collect()
    }

    fn shown(g: &Grid) -> Vec<String> {
        (0..g.rows()).map(|r| g.row(r).iter().collect()).collect()
    }

    #[test]
    fn a_replaced_screen_hands_its_text_to_the_new_one() {
        let mut old = grid(4, 3);
        old.set_scrollback(10);
        old.write_str("one\ntwo\nsix\nfour\nfi");
        let mut new = grid(6, 2);
        new.set_scrollback(10);
        new.carry_from(old);
        // What fits stays on the screen, ending with the cursor's row; the rest is kept
        // above, after the rows that had scrolled off earlier.
        assert_eq!(shown(&new), ["four  ", "fi    "]);
        assert_eq!(new.cursor(), (2, 1));
        assert_eq!(kept(&new, 4), ["one ", "two ", "six "]);
        // A bigger screen takes all of it, and the cursor goes on where it was.
        let mut old = grid(6, 3);
        old.write_str("ab\ncd\n");
        let mut big = grid(6, 4);
        big.carry_from(old);
        assert_eq!(shown(&big), ["ab    ", "cd    ", "      ", "      "]);
        assert_eq!(big.cursor(), (0, 2));
        // Without scrollback on the new grid, what doesn't fit is dropped.
        let mut old = grid(4, 3);
        old.write_str("a\nb\nc");
        let mut plain = grid(4, 2);
        plain.carry_from(old);
        assert_eq!(shown(&plain), ["b   ", "c   "]);
        assert_eq!(plain.scrollback_len(), 0);
        // A blank screen stays blank.
        let mut blank = grid(3, 3);
        blank.carry_from(grid(5, 2));
        assert_eq!(shown(&blank), ["   ", "   ", "   "]);
        assert_eq!(blank.cursor(), (0, 0));
    }

    #[test]
    fn a_row_wider_than_the_new_screen_is_split_and_the_cursor_follows() {
        let mut old = grid(6, 3);
        old.write_str("abcdefgh\nxy");
        let mut new = grid(4, 5);
        new.carry_from(old);
        // "abcdefgh" was one line, wrapped at 6: at 4 it is wrapped at 4.
        assert_eq!(shown(&new), ["abcd", "efgh", "xy  ", "    ", "    "]);
        assert_eq!(new.cursor(), (2, 2));
        // A cursor waiting at the end of a full row still waits there on the new one.
        let mut old = grid(4, 2);
        old.write_str("abcd");
        assert_eq!(old.cursor(), (4, 0));
        let mut new = grid(2, 3);
        new.carry_from(old);
        assert_eq!(shown(&new), ["ab", "cd", "  "]);
        assert_eq!(new.cursor(), (2, 1));
        new.write_str("e");
        assert_eq!(shown(&new), ["ab", "cd", "e "]);
        // Spaces written before the cursor are kept, so the cursor is where it was.
        let mut old = grid(8, 2);
        old.write_str("ab  ");
        let mut new = grid(8, 2);
        new.carry_from(old);
        assert_eq!(new.cursor(), (4, 0));
    }

    #[test]
    fn a_wrapped_line_is_one_row_again_on_a_wider_screen() {
        let mut old = grid(10, 4);
        old.set_scrollback(10);
        old.write_str("hello wide world\nnext\n> ");
        assert!(old.runs_on(0) && !old.runs_on(1) && !old.runs_on(2));
        let mut narrow = grid(5, 4);
        narrow.set_scrollback(10);
        narrow.carry_from(old);
        // Six rows now, and the cursor's (the last) must be on the screen: two go above.
        assert_eq!(kept(&narrow, 5), ["hello", " wide"]);
        assert_eq!(shown(&narrow), [" worl", "d    ", "next ", ">    "]);
        assert_eq!(narrow.cursor(), (2, 3));
        let mut wide = grid(20, 4);
        wide.set_scrollback(10);
        wide.carry_from(narrow);
        assert_eq!(wide.scrollback_len(), 0);
        assert_eq!(
            shown(&wide),
            [
                "hello wide world    ",
                "next                ",
                ">                   ",
                "                    "
            ]
        );
        assert_eq!(wide.cursor(), (2, 2));
        // Spaces at the edge of a row that runs on are part of the line.
        let mut old = grid(4, 3);
        old.write_str("ab  cd");
        let mut wide = grid(8, 2);
        wide.carry_from(old);
        assert_eq!(shown(&wide), ["ab  cd  ", "        "]);
    }

    /// A window scrolled back keeps showing the same text at its top through a resize, the
    /// line followed through its rewrapping (Roxy, visit 4: it went back to the prompt).
    #[test]
    fn the_text_scrolled_back_to_stays_at_the_top() {
        let mut g = grid(10, 3);
        g.set_scrollback(100);
        for n in 0..20 {
            g.write_str(&format!("line {n:02} and more\n"));
        }
        // Each line takes two rows at 10 wide: looking back 20 rows shows line 09 at the top
        // (the screen's last row is the empty one the cursor is on).
        let top = |g: &Grid, back: usize| -> String {
            (0..g.columns()).map(|c| g.cell_back(back, c, 0)).collect::<String>()
        };
        assert_eq!(top(&g, 20), "line 09 an");
        // Wider: each line fits a row, and line 09 is still the first row shown.
        let mut wide = grid(20, 3);
        wide.set_scrollback(100);
        let back = wide.carry_from_looking_back(g.clone(), 20);
        assert_eq!(top(&wide, back).trim_end(), "line 09 and more");
        // Narrower again: the same.
        let mut narrow = grid(10, 3);
        narrow.set_scrollback(100);
        let back = narrow.carry_from_looking_back(wide, back);
        assert_eq!(top(&narrow, back), "line 09 an");
        // Looking at the live screen stays there; and text that is no longer kept goes to the
        // oldest row there is.
        let mut live = grid(20, 3);
        live.set_scrollback(100);
        assert_eq!(live.carry_from_looking_back(g.clone(), 0), 0);
        let mut small = grid(10, 3);
        small.set_scrollback(4);
        let back = small.carry_from_looking_back(g, 30);
        assert_eq!(back, small.scrollback_len());
    }

    #[test]
    fn newlines_are_never_joined_and_a_waiting_cursor_stays_on_its_line() {
        // A row exactly full, then a newline: two lines, not one.
        let mut old = grid(4, 3);
        old.write_str("abcd\nef");
        assert!(!old.runs_on(0));
        let mut wide = grid(8, 3);
        wide.carry_from(old);
        assert_eq!(shown(&wide), ["abcd    ", "ef      ", "        "]);
        // Text that filled a row and then had the line editor start at the next row's first
        // column (`wrap_pending`): the editor's prompt is on the same line, so a wider screen
        // puts the cursor straight after the text.
        let mut old = grid(4, 3);
        old.write_str("abcd");
        old.wrap_pending();
        assert_eq!(old.cursor(), (0, 1));
        let mut wide = grid(8, 3);
        wide.carry_from(old);
        assert_eq!(wide.cursor(), (4, 0));
        // And narrower again: it waits at the end of the full row.
        let mut narrow = grid(2, 3);
        narrow.carry_from(wide);
        assert_eq!(shown(&narrow), ["ab", "cd", "  "]);
        assert_eq!(narrow.cursor(), (2, 1));
    }

    /// Narrower and back again gives back exactly what there was, scrollback included: the
    /// joining loses nothing and adds nothing. (Except spaces at the end of a line, before a
    /// newline, which aren't kept even without a resize: a row that held nothing else would
    /// go. So the text here has none.)
    #[test]
    fn narrower_and_back_again_is_where_it_started() {
        let mut rng = Rng(7);
        let alphabet: Vec<char> = "ab cd\n\t".chars().collect();
        for round in 0..300 {
            let (columns, rows) = (2 + (rng.next() % 12) as usize, 1 + (rng.next() % 6) as usize);
            let mut g = grid(columns, rows);
            g.set_scrollback(1000);
            let n = rng.next() % 80;
            let text: String =
                (0..n).map(|_| alphabet[(rng.next() % alphabet.len() as u64) as usize]).collect();
            let text = text.split('\n').map(|l| l.trim_end()).collect::<Vec<_>>().join("\n");
            g.write_str(&text);
            let before = (all_text(&g), g.cursor());
            let mut narrow = grid(1 + (rng.next() % columns as u64) as usize, rows);
            narrow.set_scrollback(1000);
            narrow.carry_from(g.clone());
            let mut back = grid(columns, rows);
            back.set_scrollback(1000);
            back.carry_from(narrow);
            assert_eq!((all_text(&back), back.cursor()), before, "round {round}: {text:?}");
        }
    }

    /// Every row kept and shown, trailing spaces taken off, and the blank rows at the end.
    fn all_text(g: &Grid) -> Vec<String> {
        let kept = g.scrollback_len();
        let mut all: Vec<String> = (0..kept + g.rows())
            .map(|i| {
                let s: String = (0..g.columns()).map(|c| g.cell_back(kept, c, i)).collect();
                String::from(s.trim_end())
            })
            .collect();
        while all.last().is_some_and(String::is_empty) {
            all.pop();
        }
        all
    }

    /// The console's way of keeping the screen up to date, run against a random mess of text
    /// and tabs and scrolling: the picture it keeps is always the grid.
    #[test]
    fn moving_the_old_picture_and_redrawing_the_dirty_rows_is_enough() {
        let mut rng = Rng(0x1234_5678_9ABC_DEF1);
        let mut g = grid(7, 5);
        let mut screen: Vec<Vec<char>> = (0..5).map(|_| vec![' '; 7]).collect();
        let alphabet: Vec<char> = "abc \n\t\r\u{e9}".chars().collect();
        for _ in 0..2000 {
            let n = rng.next() % 12;
            let text: String =
                (0..n).map(|_| alphabet[(rng.next() % alphabet.len() as u64) as usize]).collect();
            g.write_str(&text);
            match rng.next() % 9 {
                0 => g.scroll_up((rng.next() % 7) as usize),
                1 => g.clear(),
                2 => g.put_at((rng.next() % 9) as usize, (rng.next() % 7) as usize, 'Q'),
                _ => {}
            }
            if rng.next().is_multiple_of(3) {
                let changes = g.take_changes();
                screen.rotate_left(changes.scrolled);
                for row in changes.dirty_rows() {
                    screen[row] = g.row(row).to_vec();
                }
                for (r, drawn) in screen.iter().enumerate() {
                    assert_eq!(drawn.as_slice(), g.row(r), "row {r}");
                }
            }
        }
    }

    /// Whatever it is given, nothing panics and the cursor stays in the grid.
    #[test]
    fn random_text_and_moves_never_panic() {
        let mut rng = Rng(42);
        for (columns, rows) in [(1, 1), (1, 9), (9, 1), (3, 3), (80, 25)] {
            let mut g = grid(columns, rows);
            for _ in 0..3000 {
                match rng.next() % 6 {
                    0 => g.set_cursor(rng.next() as usize, rng.next() as usize),
                    1 => g.scroll_up(rng.next() as usize % 40),
                    2 => g.put_at(rng.next() as usize % 100, rng.next() as usize % 100, '\n'),
                    3 => {
                        g.take_changes();
                    }
                    _ => {
                        let text: String = (0..rng.next() % 20)
                            .map(|_| char::from_u32((rng.next() % 0x300) as u32).unwrap_or('x'))
                            .collect();
                        g.write_str(&text);
                    }
                }
                let (col, row) = g.cursor();
                assert!(col <= columns && row < rows);
            }
        }
    }
}
