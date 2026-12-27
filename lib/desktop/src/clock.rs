// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The taskbar's clocks (docs/design/0024-the-session-desktop.md, section 6; note 0041): the
//! wall clock's seconds since 1970 (UTC) shown on a time zone's clock, as 1.3 showed it: "14:05"
//! and "13 Nov 2026". A zone here is a `pbr_tz::Zone`: a place such as `Europe/London`, a fixed
//! offset, UTC, or a clock on another world (note 0044), some of which can't tell the time and
//! show how far away they are instead.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use pbr_draw::TextStyle;
use pbr_tz::pbr_worlds::{Kind, Whereabouts, words};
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
    /// The time of day, "14:05"; for a world with none that is known, how far away it is
    /// ("23h 52m" of light) or which of its years it is ("yr 1616").
    pub time: String,
    /// The day: "13 Nov 2026" on Earth, "Sol 54366" on Mars, "Day 617" on another world.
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
        Day::Since2000(day) => format!("Day {day}"),
        // The time of day isn't known, or a kind of day added later: say nothing, not a guess.
        _ => String::new(),
    };
    let time = match t.day {
        Day::Unknown => without_time(seconds, zone),
        _ => format!("{:02}:{:02}", t.hour, t.minute),
    };
    Shown { time, date, abbreviation: String::from(t.local.abbreviation.as_str()) }
}

/// What a clock shows for a world with no time of day we know: a planet of another star's year,
/// counted from 2000, or how long light takes from anything else.
fn without_time(seconds: u64, zone: &Zone) -> String {
    let Some(far) = pbr_tz::far(zone, utc_seconds(seconds)) else { return String::from("?") };
    match (far.year, far.light) {
        (Some(year), _) if far.world.kind == Kind::Exoplanet => format!("yr {}", year.count),
        (_, Some(light)) => format!("{light}"),
        _ => String::from("?"),
    }
}

/// What there is to say of a clock on another world beside its time, a sentence or two each:
/// how many of its years have passed since 2000, how far away it is, one line about it, and what
/// isn't certain. Nothing for a clock on Earth.
pub fn about_world(seconds: u64, zone: &Zone) -> Vec<String> {
    let mut said = Vec::new();
    let Some(far) = pbr_tz::far(zone, utc_seconds(seconds)) else { return said };
    // A moon's years are its planet's, and an asteroid's or planet's are its own.
    if let Some(year) = far.year {
        let (whole, part) = (year.count, year.thousandths / 10);
        said.push(format!("{whole}.{part:02} of its years have passed since 2000."));
    }
    let distance = format!("{}", words::distance(far.world, far.at));
    if !distance.is_empty() {
        said.push(distance);
    }
    said.push(String::from(far.world.note));
    said.extend(far.world.doubt.map(String::from));
    said
}

/// The lines of the popup over the clocks: each clock's [`hover_text`], and under a clock on
/// another world what [`about_world`] says, indented, in lines no wider than `room` logical
/// pixels. If that makes more than `most` lines, only the clocks themselves are listed.
pub fn hover_card(seconds: u64, zones: &[Zone], room: i32, most: usize) -> Vec<String> {
    const INDENT: &str = "  ";
    let style = TextStyle::PLAIN;
    let inside = room.saturating_sub(style.width(INDENT));
    let mut full = Vec::new();
    for zone in zones {
        full.push(hover_text(seconds, zone));
        let about = about_world(seconds, zone).join(" ");
        full.extend(crate::wrap(&about, style, inside).iter().map(|l| format!("{INDENT}{l}")));
    }
    if full.len() > most {
        return zones.iter().map(|z| hover_text(seconds, z)).collect();
    }
    full
}

/// A clock's words for the hover text and the fold: where, the full day, the time and the
/// abbreviation: "London: Wednesday 9 December 2026, 08:52 GMT", "Jezero: Sol 54366, 11:39 LMST",
/// "Titan, Huygens: day 617 since 2000, 14:02 LST, give or take 2 minutes".
pub fn hover_text(seconds: u64, zone: &Zone) -> String {
    let t = pbr_tz::local(zone, utc_seconds(seconds));
    let day = match t.day {
        Day::Date { year, month, day, weekday } => format!(
            "{} {day} {} {year}",
            WEEKDAYS[usize::from(weekday) % 7],
            MONTHS_LONG[usize::from(month).saturating_sub(1) % 12]
        ),
        Day::Sol(sol) => format!("Sol {sol}"),
        Day::Since2000(day) => format!("day {day} since 2000"),
        _ => String::new(),
    };
    let name = zone.spot().map_or_else(|| label(zone), |s| format!("{}", s.plain()));
    if t.day == Day::Unknown {
        // A star has no day at all; a planet has one, but nobody knows it.
        let world = zone.world();
        let day = !world.is_some_and(|w| matches!(w.kind, Kind::Star | Kind::Galaxy | Kind::Craft));
        let unknown = if day { "time of day unknown" } else { "no time of day" };
        return format!("{name}: {unknown}");
    }
    let time = format!("{:02}:{:02} {}", t.hour, t.minute, t.local.abbreviation.as_str());
    match zone.spot().and_then(|s| s.world.sure_minutes()) {
        Some(sure) => format!("{name}: {day}, {time}, give or take {sure} minutes"),
        None => format!("{name}: {day}, {time}"),
    }
}

/// The short name an extra clock goes by on the taskbar: the zone's place. The last part of
/// the name with `_` as spaces (`America/New_York` is "New York"); `UTC`; a fixed offset as it
/// is written (`+05:30`); and for Mars, `MTC` for its Coordinated Time, the landing sites'
/// names (`Jezero`, `Gale`), and "Mars 150.2E" for a longitude. Another world goes by its own
/// name ("Titan"), which more people know than its places', or "Ceres 120E" (note 0044).
pub fn label(zone: &Zone) -> String {
    let name = zone.name();
    let name = name.as_str();
    if let Some(rest) = name.strip_prefix("Mars/") {
        return match rest {
            "Coordinated" => String::from("MTC"),
            longitude if longitude.starts_with(|c: char| c.is_ascii_digit()) => {
                format!("Mars {longitude}")
            }
            place => place.replace('_', " "),
        };
    }
    if let Some(spot) = zone.spot() {
        let world = words::plain(spot.world.name);
        return match spot.whereabouts {
            Whereabouts::Longitude(_) => {
                format!("{world} {}", name.rsplit('/').next().unwrap_or(""))
            }
            _ => format!("{world}"),
        };
    }
    let place = name.rsplit('/').next().unwrap_or(name);
    place.replace('_', " ")
}

/// The local date and time as a screenshot's name has them, "2026-12-08 08.52.36" (dots, since a
/// file name can't have colons on Windows), `seconds` after 1970 (UTC), in `zone`. A zone on
/// another world has no Earth date to name a file by, so for one the name uses UTC: a screenshot is a
/// file in the user's Pictures, which the date sorts and Earth's other systems read.
pub fn stamp(seconds: u64, zone: &Zone) -> String {
    let mut t = pbr_tz::local(zone, utc_seconds(seconds));
    if !matches!(t.day, Day::Date { .. }) {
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
        pbr_tz::clock(name).unwrap()
    }

    /// 27 December 2026, 12:00 UTC.
    const NOW: u64 = 1_798_372_800;

    #[test]
    fn other_worlds_show_a_time_a_distance_or_a_year() {
        let time = |name| local(NOW, &zone(name)).time;
        let titan = local(NOW, &zone("Titan/Huygens"));
        assert_eq!((titan.date.as_str(), titan.abbreviation.as_str()), ("Day 617", "LST"));
        assert_eq!(titan.time.len(), 5);
        assert_eq!(time("Voyager-1"), "24h 03m");
        assert_eq!(time("TRAPPIST-1/e"), "yr 1616");
        assert_eq!(time("Sirius"), "8.6 ly");
        assert_eq!(time("67P").as_bytes().last(), Some(&b'm'));
        // A screenshot is still named by an Earth date.
        assert_eq!(stamp(NOW, &zone("Titan/Huygens")), "2026-12-27 12.00.00");
    }

    #[test]
    fn the_card_says_more_of_other_worlds() {
        let zones = [zone("Europe/London"), zone("Titan/Huygens"), zone("Voyager-1")];
        let card = hover_card(NOW, &zones, 400, 40);
        assert_eq!(card[0], "London: Sunday 27 December 2026, 12:00 GMT");
        assert!(card[1].starts_with("Titan, Huygens: day 617 since 2000, "), "{}", card[1]);
        assert!(card[1].ends_with(" LST, give or take 3 minutes"), "{}", card[1]);
        let all = card.join("\n").replace("\n  ", " ");
        assert!(
            all.contains("0.91 of its years have passed since 2000. Light from Titan takes 1 hour")
        );
        assert!(
            all.contains("Voyager-1: no time of day Light from Voyager-1 takes 24 hours and 3")
        );
        assert!(
            card.iter().all(|l| !l.starts_with("  ") || TextStyle::PLAIN.width(l) <= 400),
            "{card:#?}"
        );
        // With no room for that, only the clocks.
        assert_eq!(hover_card(NOW, &zones, 400, 5).len(), 3);
        assert_eq!(hover_text(NOW, &zone("Ryugu")), "Ryugu: time of day unknown");
        assert!(about_world(NOW, &zone("Europe/London")).is_empty());
        assert!(!about_world(NOW, &zone("Mars/Jezero")).is_empty());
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
            ("Mars/Olympus_Mons", "Olympus Mons"),
            ("Titan/Kraken_Mare", "Titan"),
            ("Ceres/120E", "Ceres 120E"),
            ("TRAPPIST-1/e", "TRAPPIST-1 e"),
            ("Proxima_Centauri/b", "Proxima Centauri b"),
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
        for name in [
            "UTC",
            "-12:00",
            "+14:00",
            "Pacific/Kiritimati",
            "Mars/Gale",
            "Mercury",
            "67P",
            "Io/Pele",
        ] {
            let z = zone(name);
            let _ = local(u64::MAX, &z);
            let _ = local(0, &z);
            let _ = hover_text(u64::MAX, &z);
            let _ = stamp(u64::MAX, &z);
            let _ = hover_card(u64::MAX, &[z], 0, 100);
        }
    }
}
