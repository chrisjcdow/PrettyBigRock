// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! POSIX `TZ` rule strings, such as `GMT0BST,M3.5.0/1,M10.5.0`: a way to write a zone's
//! yearly pattern of summer time in one line, which this library uses for every year after a
//! zone's explicit list of changes ends (note 0041, section 1).
//!
//! The grammar, as POSIX and the tz database's extensions give it:
//!
//! ```text
//! STD OFFSET [DST [OFFSET] , START [/TIME] , END [/TIME]]
//! ```
//!
//! - `STD` and `DST` are names: three or more letters (`BST`), or anything in angle brackets
//!   (`<+03>`, `<-0430>`).
//! - `OFFSET` is `[+-]h[:mm[:ss]]` and counts *west* of UTC, so London in summer is `BST-1`
//!   and New York in winter is `EST5`. A summer offset left out is an hour more than the
//!   standard one. (This library keeps offsets east-positive, as the table does, and flips
//!   the sign here.)
//! - `START` and `END` say when summer time begins and ends, each as `Mm.w.d` (month `m`,
//!   week `w` from 1 to 5 where 5 means the last, weekday `d` from 0 = Sunday), `Jn` (day `n`
//!   of the year from 1 to 365, never counting 29 February) or `n` (day 0 to 365, counting it).
//! - `TIME` is the time of day on the *wall clock in force just before the change*, in the
//!   same form as an offset but possibly negative or past 24 hours (`/-1`, `/26`; up to 167
//!   hours), defaulting to 02:00.
//!
//! Only the forms with both rules are accepted here: the table never writes the others.

use crate::civil::{days_from_civil, is_leap, month_length, weekday_of, year_of_days};

/// The longest abbreviation the table keeps.
pub(crate) const MAX_NAME: usize = 14;

/// When a change happens in a year, before the time of day is added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Day {
    /// `Mm.w.d`: the month, the week (5 = last) and the weekday.
    Month(u8, u8, u8),
    /// `Jn`: the day of the year, 1 to 365, never counting 29 February.
    Julian(u16),
    /// `n`: the day of the year, 0 to 365, counting 29 February.
    Zero(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Change {
    day: Day,
    /// Seconds after midnight on the wall clock just before the change.
    time: i32,
}

impl Change {
    /// The moment this change falls in `year`, as seconds since 1970 *as if the wall clock
    /// time were UTC*: the caller subtracts the offset that was in force.
    fn local_seconds(&self, year: i64) -> i64 {
        let day = match self.day {
            Day::Month(month, week, weekday) => {
                let first = days_from_civil(year, i64::from(month), 1);
                let mut d = first
                    + (i64::from(weekday) - i64::from(weekday_of(first))).rem_euclid(7)
                    + 7 * (i64::from(week) - 1);
                // Week 5 means the last such weekday, which may be the fourth.
                if d >= first + i64::from(month_length(year, month)) {
                    d -= 7;
                }
                d
            }
            Day::Julian(n) => {
                let mut d = i64::from(n) - 1;
                if is_leap(year) && n >= 60 {
                    d += 1;
                }
                days_from_civil(year, 1, 1) + d
            }
            Day::Zero(n) => days_from_civil(year, 1, 1) + i64::from(n),
        };
        day * 86_400 + i64::from(self.time)
    }
}

/// The summer-time half of a rule string.
#[derive(Clone, Copy, Debug)]
struct Summer<'a> {
    name: &'a str,
    /// East of UTC, in seconds.
    offset: i32,
    start: Change,
    end: Change,
}

/// A parsed rule string. It borrows the table's text, so nothing is allocated.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Posix<'a> {
    std_name: &'a str,
    std_offset: i32,
    summer: Option<Summer<'a>>,
}

/// What a rule string says about one moment.
#[derive(Clone, Copy, Debug)]
pub(crate) struct State<'a> {
    pub name: &'a str,
    pub offset: i32,
    pub summer: bool,
}

/// A reader over the string's bytes.
struct Cursor<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn eat(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// A name: three or more letters, or text in `<>`.
    fn name(&mut self) -> Option<&'a str> {
        let start = self.pos;
        let name = if self.eat(b'<') {
            let from = self.pos;
            while let Some(b) = self.peek() {
                if b == b'>' {
                    break;
                }
                if !(b.is_ascii_alphanumeric() || b == b'+' || b == b'-') {
                    return None;
                }
                self.pos += 1;
            }
            let name = self.text.get(from..self.pos)?;
            if !self.eat(b'>') {
                return None;
            }
            name
        } else {
            while self.peek().is_some_and(|b| b.is_ascii_alphabetic()) {
                self.pos += 1;
            }
            let name = self.text.get(start..self.pos)?;
            if name.len() < 3 {
                return None;
            }
            name
        };
        (!name.is_empty() && name.len() <= MAX_NAME).then_some(name)
    }

    fn number(&mut self, max_digits: usize) -> Option<u32> {
        let start = self.pos;
        let mut v: u32 = 0;
        while let Some(b) = self.peek().filter(u8::is_ascii_digit) {
            if self.pos - start == max_digits {
                return None;
            }
            v = v * 10 + u32::from(b - b'0');
            self.pos += 1;
        }
        (self.pos > start).then_some(v)
    }

    /// `[+-]h[:mm[:ss]]` as seconds, at most `max_hours` hours.
    fn hms(&mut self, max_hours: u32) -> Option<i32> {
        let negative = if self.eat(b'-') {
            true
        } else {
            self.eat(b'+');
            false
        };
        let h = self.number(3)?;
        if h > max_hours {
            return None;
        }
        let mut secs = h * 3600;
        if self.eat(b':') {
            let m = self.number(2)?;
            if m > 59 {
                return None;
            }
            secs += m * 60;
            if self.eat(b':') {
                let s = self.number(2)?;
                if s > 59 {
                    return None;
                }
                secs += s;
            }
        }
        let secs = secs as i32;
        Some(if negative { -secs } else { secs })
    }

    fn change(&mut self) -> Option<Change> {
        let day = if self.eat(b'M') {
            let month = self.number(2)?;
            let week = {
                if !self.eat(b'.') {
                    return None;
                }
                self.number(1)?
            };
            if !self.eat(b'.') {
                return None;
            }
            let weekday = self.number(1)?;
            if !(1..=12).contains(&month) || !(1..=5).contains(&week) || weekday > 6 {
                return None;
            }
            Day::Month(month as u8, week as u8, weekday as u8)
        } else if self.eat(b'J') {
            let n = self.number(3)?;
            if !(1..=365).contains(&n) {
                return None;
            }
            Day::Julian(n as u16)
        } else {
            let n = self.number(3)?;
            if n > 365 {
                return None;
            }
            Day::Zero(n as u16)
        };
        let time = if self.eat(b'/') { self.hms(167)? } else { 7200 };
        Some(Change { day, time })
    }
}

impl<'a> Posix<'a> {
    /// Parses a rule string with summer time: `None` if it is anything else, or malformed.
    pub(crate) fn parse(text: &'a str) -> Option<Posix<'a>> {
        let mut c = Cursor { text, pos: 0 };
        let std_name = c.name()?;
        // POSIX offsets count west of UTC; ours count east.
        let std_offset = -c.hms(24)?;
        let name = c.name()?;
        let offset = match c.peek() {
            Some(b',') => std_offset.checked_add(3600)?,
            _ => -c.hms(24)?,
        };
        if !c.eat(b',') {
            return None;
        }
        let start = c.change()?;
        if !c.eat(b',') {
            return None;
        }
        let end = c.change()?;
        if c.pos != text.len() {
            return None;
        }
        Some(Posix { std_name, std_offset, summer: Some(Summer { name, offset, start, end }) })
    }

    /// The state in force at `utc` and when it next changes, if it does. `utc` must be
    /// within a few million years of 1970 (the caller clamps it).
    pub(crate) fn at(&self, utc: i64) -> (State<'a>, Option<i64>) {
        let standard = State { name: self.std_name, offset: self.std_offset, summer: false };
        let Some(s) = &self.summer else {
            return (standard, None);
        };
        let summer = State { name: s.name, offset: s.offset, summer: true };
        let year = year_of_days(utc.div_euclid(86_400));
        // The changes of the year before, this year and the year after, in time order: the
        // times can reach a few days over a year's edge, but never a whole year.
        let mut changes = [(0i64, false); 6];
        for (i, y) in [year - 1, year, year + 1].into_iter().enumerate() {
            changes[2 * i] = (s.start.local_seconds(y) - i64::from(self.std_offset), true);
            changes[2 * i + 1] = (s.end.local_seconds(y) - i64::from(s.offset), false);
        }
        changes.sort_unstable_by_key(|c| c.0);
        let mut state = standard;
        let mut next = None;
        for (t, to_summer) in changes {
            if t <= utc {
                state = if to_summer { summer } else { standard };
            } else {
                next = Some(t);
                break;
            }
        }
        (state, next)
    }
}
