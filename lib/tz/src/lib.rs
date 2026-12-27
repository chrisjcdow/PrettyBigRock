// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Time zones by place (note 0041).
//!
//! A *time zone* here is a rule for turning the one steady count of seconds a computer keeps,
//! UTC (note 0013), into the time on a wall clock in some place. For `Africa/Johannesburg` that
//! is always two hours more; for `Europe/London` it is none in winter and an hour more in
//! summer, on dates that governments set and sometimes change. The IANA time zone database
//! ("tzdb") records every such rule since 1970, and `cargo xtask tzdata` compiles it into the
//! compact table in `zones.bin`, which this library reads in place (see [`table`] for the
//! format). A *fixed offset* such as `+05:30` is a zone too, so callers handle one kind of
//! thing.
//!
//! ```
//! use pbr_tz::{FromLocal, LocalDateTime, zone};
//!
//! let london = zone("Europe/London").unwrap();
//! // 25 October 2026, 00:59 UTC: still summer time, and the clocks go back in a minute.
//! let (now, next) = london.at(1_792_889_940);
//! assert_eq!((now.offset_seconds, &*now.abbreviation, now.summer), (3600, "BST", true));
//! assert_eq!(next, Some(1_792_889_940 + 60));
//! // The time 01:30 on that day happens twice.
//! let ambiguous = LocalDateTime::new(2026, 10, 25, 1, 30, 0).unwrap();
//! assert!(matches!(london.from_local(ambiguous), FromLocal::Two(_, _)));
//! ```
//!
//! # Rust notes
//!
//! `#![no_std]` means this library uses only Rust's `core` library, not the standard library
//! (which needs an operating system underneath) and not `alloc` (which needs a heap): it never
//! allocates, so the kernel, programs and the host can all use it. Where other code would
//! return a `String` it returns [`Text`], a short string kept inline. `Option<T>` is "a `T` or
//! nothing", and `Result<T, E>` is "a `T` or an error `E`"; both are checked with `match`,
//! `if let`, or `?` (which returns early with the error).
//!
//! # Time and the calendar
//!
//! A *UTC second count* (`utc_seconds` below) is the number of seconds since 00:00 on
//! 1 January 1970 UTC, leap seconds not counted, as every computer counts. A zone's *local
//! offset* is how many seconds to add to it to get the wall clock's time. All functions accept
//! any `i64` and never panic or overflow: moments beyond about a million years either way are
//! treated as that far, with no further change coming.

#![cfg_attr(not(test), no_std)]

mod civil;
mod leap;
mod posix;
pub mod table;
mod world;

/// The catalogue of worlds, for what a clock on one says besides the time.
pub use pbr_worlds;

#[cfg(test)]
mod tests;

use core::fmt;
use core::ops::Deref;

use civil::{civil_from_days, days_from_civil, month_length, weekday_of};
use pbr_worlds::{Kind, Light, Moment, Spot, World, Year};
pub use table::{Error, Table, ZoneData, ZoneInfo};
use world::{Mars, Place};

/// The built-in table, made by `cargo xtask tzdata` from `data/tzdata`.
static BUILTIN: &[u8] = include_bytes!("zones.bin");

/// The bytes of the built-in table, for tools and tests that read it themselves (the fuzzer
/// edits copies of it).
pub fn builtin_bytes() -> &'static [u8] {
    BUILTIN
}

/// The longest string a [`Text`] holds (the longest zone name is 32 bytes).
const TEXT_CAP: usize = 40;

/// The fixed offsets `fixed` accepts, in minutes: -12:00 to +14:00, the range the world's
/// clocks have used.
const FIXED_MIN: i32 = -12 * 60;
const FIXED_MAX: i32 = 14 * 60;

/// A short string kept inline, so that a zone's name or abbreviation can be given back by
/// value without a heap. It behaves as a `&str` (it *dereferences* to one: `text.len()`,
/// comparing with `==`, printing with `{}` all work).
#[derive(Clone, Copy)]
pub struct Text {
    len: u8,
    bytes: [u8; TEXT_CAP],
}

impl Text {
    /// A text holding `s`, cut at 40 bytes if longer (which no name here is).
    fn new(s: &str) -> Text {
        let mut len = s.len().min(TEXT_CAP);
        while !s.is_char_boundary(len) {
            len -= 1;
        }
        let mut bytes = [0u8; TEXT_CAP];
        bytes[..len].copy_from_slice(&s.as_bytes()[..len]);
        Text { len: len as u8, bytes }
    }

    /// What `format_args!` made, cut in the same way. (`Text` is written to a piece at a time
    /// through `fmt::Write`, as a `String` would be.)
    fn of(args: fmt::Arguments<'_>) -> Text {
        let mut text = Text::new("");
        // The only failure is having no room, and then what fitted is kept.
        let _ = fmt::write(&mut text, args);
        text
    }

    /// The text.
    pub fn as_str(&self) -> &str {
        // The bytes were copied from a `str`, cut at a character boundary, so this holds.
        core::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or("")
    }
}

impl fmt::Write for Text {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let from = usize::from(self.len);
        let room = self.bytes.get_mut(from..from + s.len()).ok_or(fmt::Error)?;
        room.copy_from_slice(s.as_bytes());
        self.len += s.len() as u8;
        Ok(())
    }
}

impl Deref for Text {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Text) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for Text {}

impl PartialEq<str> for Text {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for Text {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

/// What the clocks show for a while: a *local time type*.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Local {
    /// Seconds east of UTC (negative to the west): add it to UTC to get the wall clock.
    pub offset_seconds: i32,
    /// The abbreviation people use: `SAST`, `BST`, or for zones without one, `+03`; for a
    /// fixed offset, `+05:30`.
    pub abbreviation: Text,
    /// Whether this is summer time ("daylight saving": time added to the zone's standard
    /// time). Ireland's winter time, which the tz database counts as a negative summer
    /// time, is not summer here and Irish summer is: this follows the database's own flag.
    pub summer: bool,
}

/// The day of a [`LocalTime`]. It is an enum so that other worlds' calendars (Mars counts
/// sols, note 0041 section 5) can be added without breaking code that matches on it, which
/// must therefore have a `_` arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Day {
    /// A date in Earth's calendar.
    Date {
        /// The year (negative before year 1 of the proleptic Gregorian calendar).
        year: i32,
        /// The month, 1 to 12.
        month: u8,
        /// The day of the month, 1 to 31.
        day: u8,
        /// The weekday: 0 for Sunday to 6 for Saturday.
        weekday: u8,
    },
    /// A sol on Mars: the Mars Sol Date's whole part at the clock's longitude, so the sol
    /// changes when that clock passes midnight (note 0041, section 5).
    Sol(i64),
    /// A day on another world, counted from the one 1 January 2000, 12:00 was in, which is 0
    /// (note 0044). That count is our own convention, so what shows it says "since 2000".
    Since2000(i64),
    /// The clock is for a world whose time of day isn't known, or that has none, so the time
    /// beside this means nothing: see [`Zone::tells_time`] and [`far`].
    Unknown,
}

/// A moment as a wall clock shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    /// The day.
    pub day: Day,
    /// The hour, 0 to 23.
    pub hour: u8,
    /// The minute, 0 to 59.
    pub minute: u8,
    /// The second, 0 to 59.
    pub second: u8,
    /// The zone's local time type at that moment.
    pub local: Local,
}

/// A date and time as typed, in Earth's calendar, to be turned into UTC by
/// [`Zone::from_local`]. (It has no zone: it means the wall clock of whichever zone is asked.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LocalDateTime {
    /// The year, between -999,999 and 999,999.
    pub year: i32,
    /// The month, 1 to 12.
    pub month: u8,
    /// The day of the month, valid for the month.
    pub day: u8,
    /// The hour, 0 to 23.
    pub hour: u8,
    /// The minute, 0 to 59.
    pub minute: u8,
    /// The second, 0 to 59.
    pub second: u8,
}

impl LocalDateTime {
    /// A date and time, or `None` if any part is out of range for it (30 February, 24:00).
    pub fn new(
        year: i32,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
    ) -> Option<LocalDateTime> {
        let valid = year.unsigned_abs() < 1_000_000
            && (1..=12).contains(&month)
            && day >= 1
            && day <= month_length(i64::from(year), month)
            && hour < 24
            && minute < 60
            && second < 60;
        valid.then_some(LocalDateTime { year, month, day, hour, minute, second })
    }

    /// The wall clock reading as seconds since 1970 *as if it were UTC*.
    fn as_seconds(&self) -> i64 {
        days_from_civil(i64::from(self.year), i64::from(self.month), i64::from(self.day)) * 86_400
            + i64::from(self.hour) * 3600
            + i64::from(self.minute) * 60
            + i64::from(self.second)
    }
}

/// The answer to "what UTC moment is this wall clock time?", which for a real zone can be
/// one moment, two, or none. Nothing here picks silently: the caller decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FromLocal {
    /// Exactly one moment (a UTC second count).
    One(i64),
    /// The clocks went back and the time happened twice: the earlier moment (before the
    /// change) and the later one (after it). If a zone somehow shows a time three times,
    /// these are the first and the last.
    Two(i64, i64),
    /// The clocks jumped forward over this time, so it never happened.
    Never,
}

/// A time zone: a place's rule, or a fixed offset. The way it is represented is private, so
/// that other kinds (Mars's clocks) can be added later.
#[derive(Clone, Copy, Debug)]
pub struct Zone(Repr);

#[derive(Clone, Copy, Debug)]
enum Repr {
    /// A zone from the built-in table.
    Earth(ZoneData<'static>),
    /// A fixed offset, in minutes east of UTC.
    Fixed(i16),
    /// UTC itself, named `UTC`; needs no table.
    Utc,
    /// A clock on Mars, see the `world` module.
    Mars(Mars),
    /// A clock for another world, see `lib/worlds`.
    World(Spot),
}

impl PartialEq for Zone {
    /// Two zones are equal when they are the same zone (an old name equals its new one).
    fn eq(&self, other: &Zone) -> bool {
        self.name() == other.name()
    }
}

impl Eq for Zone {}

/// The built-in table.
fn builtin() -> Table<'static> {
    Table::builtin()
}

impl Table<'static> {
    /// The table built into this library. It was checked when the library was tested (and
    /// is checked again the first time it is used); if that ever failed, which would be a bug
    /// in the compiler, this table has no zones rather than wrong ones.
    pub fn builtin() -> Table<'static> {
        use core::sync::atomic::{AtomicBool, Ordering};
        // An atomic is a number that several threads may read and write safely; here it only
        // remembers that the table has been through `parse` once, which is the slow part.
        static CHECKED: AtomicBool = AtomicBool::new(false);
        if CHECKED.load(Ordering::Relaxed) {
            return Table::parse_trusted(BUILTIN);
        }
        match Table::parse(BUILTIN) {
            Ok(table) => {
                CHECKED.store(true, Ordering::Relaxed);
                table
            }
            Err(_) => Table::empty(),
        }
    }
}

/// The tz database release the built-in table is from, such as `2026f`.
pub fn release() -> &'static str {
    builtin().release()
}

/// A zone by name (`Europe/London`) or by an old name for one (`Europe/Belfast`,
/// `Asia/Calcutta`). Names are matched exactly.
///
/// Other worlds' zones are found here too, where the time of day is known for good (notes 0041
/// and 0044): `Mars/Coordinated`, `Titan/Huygens`, and any longitude such as `Mars/150.2E` or
/// `Ceres/24.6W` (0 to 180 degrees, up to two decimals). See [`clock`] for the rest.
pub fn zone(name: &str) -> Option<Zone> {
    if name == "Mars" {
        return zone("Mars/Coordinated");
    }
    if let Some(rest) = name.strip_prefix("Mars/") {
        return world::parse_mars(rest).map(|m| Zone(Repr::Mars(m)));
    }
    if let Some(z) = builtin().lookup(name) {
        return Some(Zone(Repr::Earth(z)));
    }
    Spot::parse(name).filter(|s| s.world.keeps_time()).map(|s| Zone(Repr::World(s)))
}

/// What the `clocks` setting may name (note 0044): everything [`setting`] takes, and also the
/// worlds that have no time of day we know, whose clocks show how far away they are or which
/// year it is there: `Voyager-1`, `TRAPPIST-1/e`, `Sirius`.
pub fn clock(value: &str) -> Option<Zone> {
    setting(value).or_else(|| {
        let spot = Spot::parse(value).filter(|s| !matches!(s.world.kind, Kind::Home))?;
        Some(Zone(Repr::World(spot)))
    })
}

/// A fixed offset, in minutes east of UTC: -720 (`-12:00`) to 840 (`+14:00`). Its name and
/// abbreviation are written `+02:00`.
pub fn fixed(offset_minutes: i32) -> Option<Zone> {
    if !(FIXED_MIN..=FIXED_MAX).contains(&offset_minutes) {
        return None;
    }
    Some(Zone(Repr::Fixed(offset_minutes as i16)))
}

/// UTC, always: it has no table to read, so it cannot fail. It is named `UTC` and its
/// abbreviation is `UTC`, which suits a default for when nothing is set. ([`fixed`]`(0)` is a
/// different zone, `+00:00`, that shows the same time.)
pub fn utc() -> Zone {
    Zone(Repr::Utc)
}

/// The value of the `timezone` setting (note 0041, section 3): a zone's name, or a fixed
/// offset written `±HH:MM` with two digits each (`+05:30`, `-12:00`).
pub fn setting(value: &str) -> Option<Zone> {
    let b = value.as_bytes();
    if matches!(b.first(), Some(b'+' | b'-')) {
        let digit = |i: usize| b.get(i).filter(|c| c.is_ascii_digit()).map(|c| i32::from(c - b'0'));
        if b.len() != 6 || b[3] != b':' {
            return None;
        }
        let hours = digit(1)? * 10 + digit(2)?;
        let minutes = digit(4)? * 10 + digit(5)?;
        if minutes > 59 {
            return None;
        }
        let total = hours * 60 + minutes;
        return fixed(if b[0] == b'-' { -total } else { total });
    }
    zone(value)
}

/// A clock for another world, for choosing (see [`worlds`]).
#[derive(Clone, Copy, Debug)]
pub struct WorldInfo {
    /// The clock's name, such as `Mars/Jezero` or `Voyager-1`.
    pub name: Text,
    /// What it is: `Jezero crater, where Perseverance landed`.
    pub comment: &'static str,
    /// The world it is on.
    pub world: &'static World,
}

impl WorldInfo {
    /// Whether it is beyond the Sun's own worlds.
    pub fn beyond(&self) -> bool {
        matches!(self.world.kind, Kind::Exoplanet | Kind::Star | Kind::Galaxy)
    }
}

/// The clocks for other worlds to choose from, in the catalogue's order (from the Sun outwards):
/// each world's named places, or the world itself if it has none. [`zone`] and [`clock`] also
/// take any longitude on them. It is separate from [`zones`], whose entries are Earth's.
pub fn worlds() -> impl Iterator<Item = WorldInfo> {
    // `flat_map` gives several entries for each world, one after the other; `chain` joins two
    // iterators, and an `Option` is an iterator of one thing or none.
    pbr_worlds::all().iter().filter(|w| w.kind != Kind::Home).flat_map(|world| {
        let mars = (world.name == "Mars").then_some(WorldInfo {
            name: Text::new("Mars/Coordinated"),
            comment: "Mars Coordinated Time, at the prime meridian",
            world,
        });
        let alone = world.places.is_empty().then_some(WorldInfo {
            name: Text::new(world.name),
            comment: world.note,
            world,
        });
        let places = world.places.iter().map(move |p| WorldInfo {
            name: Text::of(format_args!("{}/{}", world.name, p.name)),
            comment: p.text,
            world,
        });
        mars.into_iter().chain(alone).chain(places)
    })
}

/// What a clock for another world can say besides the time of day: see [`far`].
#[derive(Clone, Copy, Debug)]
pub struct Far {
    /// The world.
    pub world: &'static World,
    /// The moment asked about, for `lib/worlds`'s own functions.
    pub at: Moment,
    /// How long light takes to come from it, if the catalogue covers the moment.
    pub light: Option<Light>,
    /// Its years since 2000, if it goes round something.
    pub year: Option<Year>,
}

/// How far away the world of `zone`'s clock is, and which year it is there; `None` for a clock
/// on Earth.
pub fn far(zone: &Zone, utc_seconds: i64) -> Option<Far> {
    let world = zone.world()?;
    let at = Moment::from_seconds(world::terrestrial(utc_seconds));
    Some(Far { world, at, light: world.light(at), year: world.year(at) })
}

/// The leap second list's expiry: the UTC second count after which Mars's clocks keep the
/// last known count of leap seconds (no later one is known). Mid-2027 for the built-in list.
pub fn leap_list_expiry() -> i64 {
    world::list_expiry()
}

/// Every zone to choose from: the ones in the database's `zone1970.tab`, in order of name,
/// each with its countries and comment. (Old names, and zones such as `Etc/GMT+5` that have
/// no place, are not listed; they can still be found with [`zone`].)
pub fn zones() -> impl Iterator<Item = ZoneInfo<'static>> {
    builtin().zones()
}

impl Zone {
    /// The zone's own name: `Asia/Kolkata` for `Asia/Calcutta`; `+02:00` for a fixed offset.
    pub fn name(&self) -> Text {
        match &self.0 {
            Repr::Earth(z) => Text::new(z.name()),
            Repr::Fixed(minutes) => fixed_text(*minutes),
            Repr::Utc => Text::new("UTC"),
            Repr::Mars(m) => Text::of(format_args!("{m}")),
            Repr::World(spot) => Text::of(format_args!("{spot}")),
        }
    }

    /// The world the clock is on, if it isn't Earth.
    pub fn world(&self) -> Option<&'static World> {
        match &self.0 {
            Repr::Mars(_) => pbr_worlds::find("Mars"),
            Repr::World(spot) => Some(spot.world),
            Repr::Earth(_) | Repr::Fixed(_) | Repr::Utc => None,
        }
    }

    /// Where on another world the clock is kept, for a world other than Mars (whose clocks this
    /// library keeps itself).
    pub fn spot(&self) -> Option<Spot> {
        match &self.0 {
            Repr::World(spot) => Some(*spot),
            _ => None,
        }
    }

    /// Whether it always has a time of day. Every zone [`zone`] and [`setting`] give does; one
    /// from [`clock`] may not.
    pub fn tells_time(&self) -> bool {
        match &self.0 {
            Repr::World(spot) => spot.world.keeps_time(),
            _ => true,
        }
    }

    /// What the clocks show at `utc_seconds`, and the moment (a UTC second count) of the next
    /// change of that, if there is one. A zone with no summer time and no future changes,
    /// such as `Africa/Johannesburg` or any fixed offset, has none.
    ///
    /// A zone's changes before 1970 aren't kept: for earlier moments this is the time type
    /// in force at the start of 1970.
    pub fn at(&self, utc_seconds: i64) -> (Local, Option<i64>) {
        match &self.0 {
            Repr::Earth(z) => z.at(utc_seconds),
            Repr::Fixed(minutes) => (
                Local {
                    offset_seconds: i32::from(*minutes) * 60,
                    abbreviation: fixed_text(*minutes),
                    summer: false,
                },
                None,
            ),
            Repr::Utc => {
                (Local { offset_seconds: 0, abbreviation: Text::new("UTC"), summer: false }, None)
            }
            // Another world's clock has no offset from UTC that stays the same (a sol is not a
            // whole number of Earth seconds), so `offset_seconds` is 0 and means nothing: use
            // [`local`] for the time. It has no summer time and no changes.
            Repr::Mars(m) => {
                let coordinated = m.place == Place::Coordinated;
                (far_local(if coordinated { "MTC" } else { "LMST" }), None)
            }
            // Local solar time, as a sundial shows it (Mars's LMST is the *mean* one).
            Repr::World(_) => (far_local(if self.tells_time() { "LST" } else { "" }), None),
        }
    }

    /// The UTC moment or moments at which this zone's wall clock showed `local`.
    ///
    /// For a clock on another world this is always [`FromLocal::Never`]: an Earth date
    /// is not a time there, and turning a sol and time back into UTC is not offered yet.
    pub fn from_local(&self, local: LocalDateTime) -> FromLocal {
        if self.world().is_some() {
            return FromLocal::Never;
        }
        let seconds = local.as_seconds();
        // Walk the stretches of time (between changes) from two days before the wanted time
        // until two days after, and in each ask whether the wall clock there could show it.
        // Offsets never exceed a day, so any moment that shows it is in that window.
        const WINDOW: i64 = 2 * 86_400;
        let mut found = [0i64; 8];
        let mut count = 0usize;
        let mut start = seconds - WINDOW;
        // A zone has a few changes a year; this bound only stops a faulty table looping.
        for _ in 0..256 {
            let (zone_local, next) = self.at(start);
            let moment = seconds - i64::from(zone_local.offset_seconds);
            if moment >= start && next.is_none_or(|n| moment < n) && count < found.len() {
                found[count] = moment;
                count += 1;
            }
            match next {
                Some(n) if n <= seconds + WINDOW => start = n,
                _ => break,
            }
        }
        match count {
            0 => FromLocal::Never,
            1 => FromLocal::One(found[0]),
            _ => FromLocal::Two(found[0], found[count - 1]),
        }
    }
}

impl ZoneData<'_> {
    /// What the clocks show at `utc_seconds`, and the moment of the next change (see
    /// [`Zone::at`]).
    pub fn at(&self, utc_seconds: i64) -> (Local, Option<i64>) {
        let (ty, next) = self.raw_at(utc_seconds);
        (
            Local {
                offset_seconds: ty.offset,
                abbreviation: Text::new(ty.abbreviation),
                summer: ty.summer,
            },
            next,
        )
    }
}

/// The local time type of a clock on another world.
fn far_local(abbreviation: &str) -> Local {
    Local { offset_seconds: 0, abbreviation: Text::new(abbreviation), summer: false }
}

/// `+02:00` as a [`Text`].
fn fixed_text(minutes: i16) -> Text {
    let m = i32::from(minutes);
    let a = m.abs();
    let mut buf = [b'0'; 6];
    buf[0] = if m < 0 { b'-' } else { b'+' };
    buf[1] = b'0' + (a / 600) as u8;
    buf[2] = b'0' + (a / 60 % 10) as u8;
    buf[3] = b':';
    buf[4] = b'0' + (a % 60 / 10) as u8;
    buf[5] = b'0' + (a % 10) as u8;
    // Every byte is ASCII, so this can't fail.
    Text::new(core::str::from_utf8(&buf).unwrap_or("+00:00"))
}

/// The date and time of day on `zone`'s clocks at `utc_seconds`.
pub fn local(zone: &Zone, utc_seconds: i64) -> LocalTime {
    let (local, _) = zone.at(utc_seconds);
    let elsewhere = match &zone.0 {
        Repr::Mars(m) => {
            let (sol, in_day) = m.day_and_second(utc_seconds);
            Some((Day::Sol(sol), in_day))
        }
        Repr::World(spot) => {
            let at = Moment::from_seconds(world::terrestrial(utc_seconds));
            Some(spot.time(at).map_or((Day::Unknown, 0), |t| (Day::Since2000(t.day), t.second)))
        }
        Repr::Earth(_) | Repr::Fixed(_) | Repr::Utc => None,
    };
    if let Some((day, in_day)) = elsewhere {
        return LocalTime {
            day,
            hour: (in_day / 3600) as u8,
            minute: (in_day % 3600 / 60) as u8,
            second: (in_day % 60) as u8,
            local,
        };
    }
    // Far beyond a million years either way the calendar is meaningless; keep the arithmetic
    // in range (the zone applies the same bound to its own lookups).
    const FAR: i64 = 1 << 45;
    let seconds = utc_seconds.clamp(-FAR, FAR) + i64::from(local.offset_seconds);
    let days = seconds.div_euclid(86_400);
    let in_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    LocalTime {
        day: Day::Date { year: year as i32, month, day, weekday: weekday_of(days) },
        hour: (in_day / 3600) as u8,
        minute: (in_day % 3600 / 60) as u8,
        second: (in_day % 60) as u8,
        local,
    }
}

/// The UTC moment (a second count) at which the zone's clock next shows a new minute, so a
/// clock on screen can set one timer for it instead of polling. It is always later than
/// `utc_seconds`. For an Earth zone it is the next whole minute of local time, or the next
/// change of the zone if that comes first (the clock may jump); at most 60 seconds ahead. For
/// Mars it is the next Mars minute, 61.6 seconds on, so at most 62 seconds ahead; for another
/// world, its own next minute, which on Venus is about two hours on, or, where the clock shows
/// a distance, some minutes on. (At `i64::MAX` there is no later second, and that is returned.)
pub fn next_minute(zone: &Zone, utc_seconds: i64) -> i64 {
    match &zone.0 {
        Repr::Mars(m) => return m.next_minute(utc_seconds),
        Repr::World(spot) => {
            let next = world::utc_of(spot.next_change(world::terrestrial(utc_seconds)));
            return next.max(utc_seconds.saturating_add(1));
        }
        Repr::Earth(_) | Repr::Fixed(_) | Repr::Utc => {}
    }
    const FAR: i64 = 1 << 45;
    let (local, next) = zone.at(utc_seconds);
    let t = utc_seconds.clamp(-FAR, FAR);
    let into_minute = (t + i64::from(local.offset_seconds)).rem_euclid(60);
    let whole = t + 60 - into_minute;
    let at = next.map_or(whole, |n| n.min(whole));
    at.max(utc_seconds.saturating_add(1))
}
