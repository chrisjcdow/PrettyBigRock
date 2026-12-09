// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The taskbar's clocks (docs/design/0024-the-session-desktop.md, section 6; note 0041): the
//! wall clock's seconds since 1970 (UTC) shown on a time zone's clock, as 1.3 showed it: "14:05"
//! and "13 Nov 2026". A zone here is a `pbr_tz::Zone`: a place such as `Europe/London`, a fixed
//! offset, UTC, or a clock on Mars.

use alloc::format;
use alloc::string::String;
use pbr_tz::{Day, Zone};

const MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// The date of day `days` after 1 January 1970: (year, month 1 to 12, day 1 to 31). Howard
/// Hinnant's `civil_from_days`, which counts in 400-year cycles of the Gregorian calendar
/// starting from 1 March (so that the leap day is the last day of a "year").
pub fn date(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11], from March
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// What a clock shows at one moment: the parts the taskbar draws and logs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    /// The time of day, "14:05".
    pub time: String,
    /// The day: "13 Nov 2026" on Earth, "Sol 54366" on Mars.
    pub date: String,
    /// The zone's abbreviation: `SAST`, `BST`, `+05:30`, `UTC`, `MTC`.
    pub abbreviation: String,
}

const WEEKDAYS: [&str; 7] =
    ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS_LONG: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// `seconds` after 1970 (UTC) as the `i64` the time zone library counts in.
fn utc_seconds(seconds: u64) -> i64 {
    i64::try_from(seconds).unwrap_or(i64::MAX / 2)
}

/// The time and day on `zone`'s clocks `seconds` after 1970 (UTC), as the taskbar shows them
/// (docs/design/0041-time-zones-and-kinds-of-file.md, section 3): the zone says how far from
/// UTC the clock is, and when that changes (summer time), so nothing here knows about either.
pub fn local(seconds: u64, zone: &Zone) -> Shown {
    let t = pbr_tz::local(zone, utc_seconds(seconds));
    let date = match t.day {
        Day::Date { year, month, day, .. } => {
            format!("{day} {} {year}", MONTHS[usize::from(month).saturating_sub(1) % 12])
        }
        Day::Sol(sol) => format!("Sol {sol}"),
        // A kind of day added later: say nothing rather than guess.
        _ => String::new(),
    };
    Shown {
        time: format!("{:02}:{:02}", t.hour, t.minute),
        date,
        abbreviation: String::from(t.local.abbreviation.as_str()),
    }
}

/// A clock's words for the hover text and the fold: where, the full day, the time and the
/// abbreviation: "London: Wednesday 9 December 2026, 08:52 GMT", "Jezero: Sol 54366, 11:39 LMST".
pub fn hover_text(seconds: u64, zone: &Zone) -> String {
    let t = pbr_tz::local(zone, utc_seconds(seconds));
    let day = match t.day {
        Day::Date { year, month, day, weekday } => format!(
            "{} {day} {} {year}",
            WEEKDAYS[usize::from(weekday) % 7],
            MONTHS_LONG[usize::from(month).saturating_sub(1) % 12]
        ),
        Day::Sol(sol) => format!("Sol {sol}"),
        _ => String::new(),
    };
    format!(
        "{}: {day}, {:02}:{:02} {}",
        label(zone),
        t.hour,
        t.minute,
        t.local.abbreviation.as_str()
    )
}

/// The short name an extra clock goes by on the taskbar: the zone's place. The last part of
/// the name with `_` as spaces (`America/New_York` is "New York"); `UTC`; a fixed offset as it
/// is written (`+05:30`); and for Mars, `MTC` for its Coordinated Time, the landing sites'
/// names (`Jezero`, `Gale`), and "Mars 150.2E" for a longitude.
pub fn label(zone: &Zone) -> String {
    let name = zone.name();
    let name = name.as_str();
    if let Some(rest) = name.strip_prefix("Mars/") {
        return match rest {
            "Coordinated" => String::from("MTC"),
            "Jezero" | "Gale" => String::from(rest),
            longitude => format!("Mars {longitude}"),
        };
    }
    let place = name.rsplit('/').next().unwrap_or(name);
    place.replace('_', " ")
}

/// The local date and time as a screenshot's name has them, "2026-12-08 08.52.36" (dots, since a
/// file name can't have colons on Windows), `seconds` after 1970 (UTC), in `zone`. A zone on
/// Mars has no Earth date to name a file by, so for one the name uses UTC: a screenshot is a
/// file in the user's Pictures, which the date sorts and Earth's other systems read.
pub fn stamp(seconds: u64, zone: &Zone) -> String {
    let mut t = pbr_tz::local(zone, utc_seconds(seconds));
    if matches!(t.day, Day::Sol(_)) {
        t = pbr_tz::local(&pbr_tz::utc(), utc_seconds(seconds));
    }
    let Day::Date { year, month, day, .. } = t.day else { return String::new() };
    format!("{year:04}-{month:02}-{day:02} {:02}.{:02}.{:02}", t.hour, t.minute, t.second)
}

/// When the timer for the clocks should next go off: the earliest moment (a UTC second count)
/// any of `zones` shows a new minute, so that a London clock changes exactly when summer time
/// starts and a Mars clock on its own minute, without anything polling (note 0034). `None`
/// when there are no zones.
pub fn next_change(seconds: u64, zones: &[Zone]) -> Option<i64> {
    zones.iter().map(|z| pbr_tz::next_minute(z, utc_seconds(seconds))).min()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(name: &str) -> Zone {
        pbr_tz::setting(name).unwrap()
    }

    /// 29 March 2026, 01:00 UTC: London's clocks go from 01:00 GMT to 02:00 BST.
    const SPRING: u64 = 1_774_746_000;
    /// 25 October 2026, 01:00 UTC: they go back from 02:00 BST to 01:00 GMT.
    const AUTUMN: u64 = 1_792_890_000;

    fn shown(t: u64, z: &str) -> (String, String, String) {
        let s = local(t, &zone(z));
        (s.time, s.date, s.abbreviation)
    }

    #[test]
    fn london_across_both_changes() {
        let at = |t, time: &str, day: &str, abbr: &str| {
            assert_eq!(shown(t, "Europe/London"), (time.into(), day.into(), abbr.into()), "{t}");
        };
        at(SPRING - 1, "00:59", "29 Mar 2026", "GMT");
        at(SPRING, "02:00", "29 Mar 2026", "BST");
        at(AUTUMN - 1, "01:59", "25 Oct 2026", "BST");
        at(AUTUMN, "01:00", "25 Oct 2026", "GMT");
    }

    #[test]
    fn other_zones() {
        // 9 December 2026, 06:52:36 UTC.
        let t = 1_796_799_156;
        assert_eq!(
            shown(t, "Africa/Johannesburg"),
            ("08:52".into(), "9 Dec 2026".into(), "SAST".into())
        );
        assert_eq!(shown(t, "+05:30"), ("12:22".into(), "9 Dec 2026".into(), "+05:30".into()));
        assert_eq!(shown(t, "UTC"), ("06:52".into(), "9 Dec 2026".into(), "UTC".into()));
        // Across midnight, and the date moves with it.
        assert_eq!(shown(t + 17 * 3600, "+05:30").1, "10 Dec 2026");
        // Mars: Jezero's sol and mean solar time. (Its numbers are checked in lib/tz; this
        // is only that they are shown as a sol, not a date.)
        let mars = local(t, &zone("Mars/Jezero"));
        assert!(mars.date.starts_with("Sol 5"), "{}", mars.date);
        assert_eq!(mars.time.len(), 5);
        assert_eq!(mars.abbreviation, "LMST");
        assert_eq!(local(t, &zone("Mars/Coordinated")).abbreviation, "MTC");
    }

    #[test]
    fn hover_says_the_whole_day() {
        let t = 1_796_799_156;
        assert_eq!(
            hover_text(t, &zone("Europe/London")),
            "London: Wednesday 9 December 2026, 06:52 GMT"
        );
        assert_eq!(
            hover_text(SPRING, &zone("Europe/London")),
            "London: Sunday 29 March 2026, 02:00 BST"
        );
        assert!(hover_text(t, &zone("Mars/Jezero")).starts_with("Jezero: Sol 5"));
    }

    #[test]
    fn labels_are_places() {
        for (name, label_) in [
            ("America/New_York", "New York"),
            ("America/Argentina/Buenos_Aires", "Buenos Aires"),
            ("Europe/London", "London"),
            ("UTC", "UTC"),
            ("+05:30", "+05:30"),
            ("-03:30", "-03:30"),
            ("Mars/Jezero", "Jezero"),
            ("Mars/Gale", "Gale"),
            ("Mars/Coordinated", "MTC"),
            ("Mars/150.2E", "Mars 150.2E"),
        ] {
            assert_eq!(label(&zone(name)), label_, "{name}");
        }
    }

    #[test]
    fn a_screenshots_stamp() {
        // 8 December 2026, 06:52:36 UTC, in South Africa (UTC+2).
        assert_eq!(stamp(1_796_712_756, &zone("Africa/Johannesburg")), "2026-12-08 08.52.36");
        assert_eq!(stamp(1_796_712_756, &zone("+02:00")), "2026-12-08 08.52.36");
        // On Mars the file is named by UTC's date.
        assert_eq!(stamp(1_796_712_756, &zone("Mars/Jezero")), "2026-12-08 06.52.36");
        assert_eq!(stamp(SPRING, &zone("Europe/London")), "2026-03-29 02.00.00");
    }

    #[test]
    fn the_timer_goes_off_for_the_earliest_clock() {
        let (london, joburg, mars) =
            (zone("Europe/London"), zone("Africa/Johannesburg"), zone("Mars/Jezero"));
        assert_eq!(next_change(100, &[]), None);
        // Every minute is whole in these zones (none is offset by seconds): at 30 s in, 30 s on.
        assert_eq!(next_change(1_796_799_150, &[joburg, london]), Some(1_796_799_180));
        // London's clocks change at 01:00 UTC, on a minute boundary: the timer is not later.
        assert!(next_change(SPRING - 10, &[london]).unwrap() <= SPRING as i64);
        // A Mars minute is longer than an Earth one, but never by more than two seconds.
        let m = next_change(1_796_799_150, &[mars]).unwrap();
        assert!((1..=62).contains(&(m - 1_796_799_150)), "{m}");
        // With both, the earlier of the two.
        let both = next_change(1_796_799_150, &[mars, joburg]).unwrap();
        assert!(both <= m && both <= 1_796_799_180);
    }

    #[test]
    fn dates() {
        assert_eq!(date(0), (1970, 1, 1));
        assert_eq!(date(-1), (1969, 12, 31));
        assert_eq!(date(11_016), (2000, 2, 29));
        assert_eq!(date(11_017), (2000, 3, 1));
        // 13 November 2026.
        assert_eq!(date(20_770), (2026, 11, 13));
    }

    #[test]
    fn nothing_panics_at_the_ends() {
        for name in ["UTC", "-12:00", "+14:00", "Pacific/Kiritimati", "Mars/Gale"] {
            let z = zone(name);
            let _ = local(u64::MAX, &z);
            let _ = local(0, &z);
            let _ = hover_text(u64::MAX, &z);
            let _ = stamp(u64::MAX, &z);
        }
    }
}
