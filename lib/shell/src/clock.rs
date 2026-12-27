// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The wall clock as the shell shows it: `date`, `zones`, `worlds`, and how long the computer has been up.
//!
//! The machine's clock counts seconds since 1 January 1970 in UTC. The user's `timezone`
//! setting (note 0041) names a place (`Europe/London`), a fixed offset (`+02:00`) or a clock on
//! another world (`Mars/Jezero`); `lib/tz` turns the two into a date and a time of day, and
//! says which abbreviation (`BST`) is in force at that moment. This module only words the
//! result, so it is plain computation that the host's tests can run.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use pbr_tz::pbr_worlds::{self, Kind, World, words};
use pbr_tz::{Day, Zone};

/// A date and time of day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    /// The year (4 digits for any date this century).
    pub year: i64,
    /// 1 to 12.
    pub month: u32,
    /// 1 to 31.
    pub day: u32,
    /// 0 to 23.
    pub hour: u32,
    /// 0 to 59.
    pub minute: u32,
    /// 0 to 59.
    pub second: u32,
}

/// The date and time `seconds` after 1 January 1970 UTC, moved `offset_minutes` east.
pub fn civil(seconds: u64, offset_minutes: i32) -> Civil {
    // Seconds are held as `i64` so that an offset can take them below zero; a time far beyond
    // anything a clock holds is cut down rather than overflow.
    let t = i64::try_from(seconds).unwrap_or(i64::MAX / 2) + i64::from(offset_minutes) * 60;
    let (days, of_day) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    // Turning a day count into a calendar date: Howard Hinnant's `civil_from_days`, which
    // works in "eras" of 400 years (146097 days) so that leap years fall out of the arithmetic.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 } as u32;
    Civil {
        year: year_of_era + era * 400 + i64::from(month <= 2),
        month,
        day,
        hour: (of_day / 3600) as u32,
        minute: (of_day % 3600 / 60) as u32,
        second: (of_day % 60) as u32,
    }
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// The line `date` prints for `utc_seconds` on `zone`: `Tue 8 Dec 2026 10:52:36 SAST`, with the
/// zone's abbreviation (`BST`, `UTC`, or `+02:00` for a fixed offset). On Mars the day is a
/// sol: `Sol 54366 11:39:57 LMST` (note 0041, section 5), and on another world the day since
/// 2000: `Day 617 since 2000, 11:26 LST`, without the seconds, which nobody could vouch for. It
/// has no line end.
pub fn date_line(zone: &Zone, utc_seconds: i64) -> String {
    let t = pbr_tz::local(zone, utc_seconds);
    // `Day` is `non_exhaustive`: other worlds' calendars may be added, so a day this code
    // doesn't know is shown by the zone's name alone rather than guessed at.
    let day = match t.day {
        Day::Date { year, month, day, weekday } => format!(
            "{} {day} {} {year}",
            WEEKDAYS[usize::from(weekday) % 7],
            MONTHS[usize::from(month.max(1) - 1) % 12]
        ),
        Day::Sol(sol) => format!("Sol {sol}"),
        Day::Since2000(day) => {
            let (hour, minute, name) = (t.hour, t.minute, t.local.abbreviation);
            return format!("Day {day} since 2000, {hour:02}:{minute:02} {name}");
        }
        Day::Unknown => return String::from("Time of day unknown"),
        _ => String::new(),
    };
    format!("{day} {:02}:{:02}:{:02} {}", t.hour, t.minute, t.second, t.local.abbreviation)
        .trim_start()
        .into()
}

/// What `date` prints: the time in the zone named by `asked` if one was typed, else in the
/// user's own (`setting`, the `timezone` setting's value; UTC if absent or unreadable). An
/// unknown name gives the message to show instead.
pub fn date_text(
    asked: Option<&str>,
    setting: Option<&str>,
    utc_seconds: i64,
) -> Result<String, String> {
    let zone = match asked {
        Some(name) => pbr_tz::clock(name).ok_or_else(|| {
            format!(
                "I don't know the zone \"{name}\". 'zones TEXT' lists the ones there are, and \
                 'worlds' the other worlds."
            )
        })?,
        None => setting.and_then(pbr_tz::setting).unwrap_or_else(pbr_tz::utc),
    };
    let mut out = date_line(&zone, utc_seconds) + "\n";
    // Someone asking about another world is told a little more than the time.
    if asked.is_some()
        && let Some(far) = pbr_tz::far(&zone, utc_seconds)
    {
        if let Some(sure) = zone.spot().filter(|_| zone.tells_time()).and(far.world.sure_minutes())
        {
            out.push_str(&format!("The time is right to within {sure} of its own minutes.\n"));
        }
        if let Some(year) = far.year {
            let part = year.thousandths / 10;
            out.push_str(&format!("{}.{part:02} of its years since 2000.\n", year.count));
        }
        let distance = format!("{}", words::distance(far.world, far.at));
        for line in [distance.as_str(), far.world.note, far.world.doubt.unwrap_or("")] {
            if !line.is_empty() {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    Ok(out)
}

/// What `worlds TEXT` prints: the other worlds whose name, place, kind or what they go round has
/// `text` in it, ignoring capitals, one to a line; all of them with no text. When only one is
/// found, everything the catalogue says of it, with where that came from.
pub fn worlds_text(text: &str) -> String {
    let text = text.trim();
    let want = text.to_lowercase();
    let has = |s: &str| s.replace('_', " ").to_lowercase().contains(&want);
    let matches = |w: &'static World| {
        has(w.name)
            || has(w.parent)
            || has(&format!("{}", words::kind(w)))
            || w.places.iter().any(|p| has(p.name))
    };
    let others = || pbr_worlds::all().iter().filter(|w| w.kind != Kind::Home);
    let found: Vec<&'static World> = others().filter(|w| matches(w)).collect();
    // A whole name means that world, unless others go round it: `worlds moon` is the Moon, not
    // every moon, and `worlds jupiter` is Jupiter with its moons.
    let named = others().find(|w| {
        words::plain(w.name).to_string().to_lowercase() == want.replace('_', " ")
            && !others().any(|o| o.parent == w.name)
    });
    match (named, found.as_slice()) {
        (Some(w), _) | (None, &[w]) => return one_world(w),
        (None, []) => {
            return format!(
                "No world has \"{text}\" in its name, places or kind. Type worlds for all.\n"
            );
        }
        _ => {}
    }
    let mut out = String::new();
    let width = found.iter().map(|w| w.name.len()).max().unwrap_or(0);
    let kinds: Vec<String> = found.iter().map(|w| format!("{}", words::kind(w))).collect();
    let kind_width = kinds.iter().map(String::len).max().unwrap_or(0);
    for (w, kind) in found.iter().zip(&kinds) {
        let places: Vec<&str> = w.places.iter().map(|p| p.name).collect();
        let line = format!("{:width$}  {kind:kind_width$}  {}", w.name, places.join(", "));
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out.push_str(
        "Type date WORLD or date WORLD/PLACE for its clock, as in date Titan/Huygens, and worlds \
         NAME for more about one. 'set clocks' puts them on the taskbar.\n",
    );
    out
}

/// Everything the catalogue says of one world.
fn one_world(w: &'static World) -> String {
    let mut out = format!("{}, {}\n{}\n", words::plain(w.name), words::kind(w), w.note);
    if let Some(doubt) = w.doubt {
        out.push_str(&format!("{doubt}\n"));
    }
    if let Some(day) = w.day_seconds() {
        let hours = day / 3600.0;
        let long = if hours < 48.0 {
            format!("{hours:.2} hours")
        } else {
            format!("{:.2} Earth days", hours / 24.0)
        };
        out.push_str(&format!("From noon to noon there is {long}.\n"));
    }
    if !w.places.is_empty() {
        out.push_str("Places:\n");
        let width = w.places.iter().map(|p| p.name.len()).max().unwrap_or(0);
        for p in w.places {
            out.push_str(&format!("  {}/{:width$}  {}\n", w.name, p.name, p.text));
        }
    }
    out.push_str("Where this comes from:\n");
    for s in w.sources {
        out.push_str(&format!("  {s}\n"));
    }
    out
}

/// What `zones` says with nothing after it: the regions to search, and how.
fn zone_regions() -> String {
    let mut regions: Vec<&str> = Vec::new();
    for info in pbr_tz::zones() {
        let region = info.name.split('/').next().unwrap_or(info.name);
        if !regions.contains(&region) {
            regions.push(region);
        }
    }
    let mut out = String::from("Regions: ");
    for r in &regions {
        out.push_str(r);
        out.push_str(", ");
    }
    out.push_str(
        "UTC.\nType zones TEXT to list the places whose name or note has TEXT in it, \
                  as in zones africa, zones london or zones mars.\n\
         Other worlds have clocks too: type worlds.\n",
    );
    out.push_str(FIXED_OFFSET_NOTE);
    out
}

/// The last line of every `zones` answer.
const FIXED_OFFSET_NOTE: &str =
    "A fixed offset such as 'set timezone +02:00' can be used instead, without summer time.\n";

/// What `zones TEXT` prints: the places (Earth's, then other worlds' that can be a time zone,
/// then UTC) whose name or comment
/// has `text` in it, ignoring capitals, one to a line with the comment, and then a line about
/// fixed offsets. With no text, the regions and how to search (see [`zone_regions`]).
pub fn zones_text(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return zone_regions();
    }
    let want = text.to_lowercase();
    let mut found: Vec<(String, &str)> = Vec::new();
    let all = pbr_tz::zones().map(|z| (String::from(z.name), z.comment));
    let worlds = pbr_tz::worlds()
        .filter(|w| w.world.keeps_time() || w.world.name == "Mars")
        .map(|w| (String::from(w.name.as_str()), w.comment));
    let utc = [(String::from("UTC"), "Coordinated Universal Time")];
    for (name, comment) in all.chain(worlds).chain(utc) {
        if name.to_lowercase().contains(&want) || comment.to_lowercase().contains(&want) {
            found.push((name, comment));
        }
    }
    let width = found.iter().map(|(n, _)| n.chars().count()).max().unwrap_or(0);
    let mut out = String::new();
    for (name, comment) in &found {
        out.push_str(name);
        if !comment.is_empty() {
            out.extend(core::iter::repeat_n(' ', width - name.chars().count() + 2));
            out.push_str(comment);
        }
        out.push('\n');
    }
    if found.is_empty() {
        out.push_str(&format!("No zone has \"{text}\" in its name or note.\n"));
    }
    out.push_str(FIXED_OFFSET_NOTE);
    out
}

/// What `tz` says now that it has gone (note 0041).
pub const TZ_GONE: &str = "tz is gone: use 'set timezone NAME' (a place such as Europe/London, \
or an offset such as +02:00) and 'zones TEXT' to find a place.\n";

/// What `uptime` prints, from the seconds since the computer started: 1.3's `Up 1 h 2 min 3 s`.
pub fn uptime_line(seconds: u64) -> String {
    format!("Up {} h {} min {} s\n", seconds / 3600, (seconds / 60) % 60, seconds % 60)
}

/// A length of time as `fetch` shows it: `12 min 5 s`, or `1 h 12 min 5 s` from an hour up.
pub fn duration_text(seconds: u64) -> String {
    if seconds >= 3600 {
        format!("{} h {} min {} s", seconds / 3600, (seconds / 60) % 60, seconds % 60)
    } else {
        format!("{} min {} s", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_times_of_day() {
        let c = civil(0, 0);
        assert_eq!((c.year, c.month, c.day, c.hour, c.minute, c.second), (1970, 1, 1, 0, 0, 0));
        // 29 February 2000, a leap day, and the 1 March after it.
        assert_eq!(civil(951_782_400, 0).day, 29);
        assert_eq!((civil(951_868_800, 0).month, civil(951_868_800, 0).day), (3, 1));
        // 8 November 2026, 14:03:21 UTC.
        let c = civil(1_794_146_601, 0);
        assert_eq!((c.year, c.month, c.day, c.hour, c.minute, c.second), (2026, 11, 8, 14, 3, 21));
        // The offset moves it, across midnight both ways, and before 1970.
        let c = civil(1_794_146_601, 10 * 60);
        assert_eq!((c.month, c.day, c.hour, c.minute), (11, 9, 0, 3));
        let c = civil(30, -60);
        assert_eq!((c.year, c.month, c.day, c.hour, c.minute), (1969, 12, 31, 23, 0));
        // Nothing panics at the ends.
        let _ = civil(u64::MAX, 14 * 60);
        let _ = civil(0, -12 * 60);
    }

    #[test]
    fn date_shows_the_zones_abbreviation() {
        // Tue 8 Dec 2026, 08:52:36 UTC.
        let t = 1_796_719_956;
        let at = |name| date_text(Some(name), None, t).unwrap();
        assert_eq!(at("Africa/Johannesburg"), "Tue 8 Dec 2026 10:52:36 SAST\n");
        assert_eq!(at("Europe/London"), "Tue 8 Dec 2026 08:52:36 GMT\n");
        assert_eq!(at("+02:00"), "Tue 8 Dec 2026 10:52:36 +02:00\n");
        assert_eq!(at("UTC"), "Tue 8 Dec 2026 08:52:36 UTC\n");
        assert_eq!(at("Asia/Calcutta"), "Tue 8 Dec 2026 14:22:36 IST\n");
        // In July, London is on summer time.
        assert_eq!(
            date_text(Some("Europe/London"), None, 1_783_000_000).unwrap(),
            "Thu 2 Jul 2026 14:46:40 BST\n"
        );
        assert!(at("Mars/Coordinated").starts_with("Sol 54366 06:30:09 MTC\n"));
        let jezero = at("Mars/Jezero");
        assert!(jezero.starts_with("Sol 54366 11:39:57 LMST\n"), "{jezero}");
        assert!(jezero.contains("\nLight from Mars takes "), "{jezero}");
        // As the user's own zone, only the time.
        assert_eq!(date_text(None, Some("Mars/Jezero"), t).unwrap(), "Sol 54366 11:39:57 LMST\n");
    }

    #[test]
    fn date_on_other_worlds() {
        // 27 December 2026, 12:00 UTC.
        let at = |name| date_text(Some(name), None, 1_798_372_800).unwrap();
        assert_eq!(
            at("Titan/Huygens"),
            "Day 617 since 2000, 11:26 LST\n\
             The time is right to within 3 of its own minutes.\n\
             0.91 of its years since 2000.\n\
             Light from Titan takes 1 hour and 18 minutes to reach us.\n\
             The only moon with a thick atmosphere, and with seas: they are methane.\n"
        );
        assert_eq!(
            at("Voyager-1"),
            "Time of day unknown\nLight from Voyager-1 takes 24 hours and 3 minutes to reach us.\n\
             The farthest thing people have made. It was launched in 1977.\n"
        );
        assert!(
            at("TRAPPIST-1/e").contains("\n1616.42 of its years since 2000.\n"),
            "{}",
            at("TRAPPIST-1/e")
        );
        assert!(at("Uranus/System-III").contains("measured in 1986"));
    }

    #[test]
    fn worlds_lists_them_or_tells_of_one() {
        let all = worlds_text("");
        assert!(
            all.contains("\nTitan") && all.contains("moon of Saturn") && all.contains("Huygens")
        );
        assert!(!all.contains("Earth\n") && !all.starts_with("Earth"), "{all}");
        // Jupiter and its four moons.
        let jupiter = worlds_text("Jupiter");
        assert_eq!(jupiter.lines().filter(|l| l.contains("Jupiter")).count(), 5, "{jupiter}");
        assert!(worlds_text("spacecraft").contains("Voyager-2"));
        // One alone, with its places and sources.
        let titan = worlds_text("titan");
        assert!(titan.starts_with("Titan, moon of Saturn\n"), "{titan}");
        assert!(titan.contains("From noon to noon there is 15.97 Earth days."), "{titan}");
        assert!(titan.contains("  Titan/Kraken_Mare  Kraken Mare, a sea of methane\n"), "{titan}");
        assert!(titan.contains("Where this comes from:\n  IAU"), "{titan}");
        assert_eq!(worlds_text("kraken mare"), titan);
        assert!(worlds_text("moon").starts_with("Moon, moon of Earth\n"));
        assert!(worlds_text("trappist-1 e").starts_with("TRAPPIST-1 e, planet of TRAPPIST-1\n"));
        assert!(worlds_text("zzz").starts_with("No world has \"zzz\""));
    }

    #[test]
    fn date_without_a_zone_uses_the_setting_or_utc() {
        let t = 1_796_719_956;
        assert_eq!(
            date_text(None, Some("Africa/Johannesburg"), t).unwrap(),
            "Tue 8 Dec 2026 10:52:36 SAST\n"
        );
        assert_eq!(date_text(None, None, t).unwrap(), "Tue 8 Dec 2026 08:52:36 UTC\n");
        assert_eq!(date_text(None, Some("nonsense"), t).unwrap(), "Tue 8 Dec 2026 08:52:36 UTC\n");
        let e = date_text(Some("Nowhere/Land"), None, t).unwrap_err();
        assert!(e.contains("don't know the zone \"Nowhere/Land\""), "{e}");
    }

    #[test]
    fn zones_lists_by_name_or_comment_and_ends_with_the_offset_line() {
        let z = zones_text("johannesburg");
        assert!(z.starts_with("Africa/Johannesburg\n"), "{z}");
        assert!(z.ends_with(FIXED_OFFSET_NOTE));
        // Case doesn't matter; the comment is searched too.
        assert!(zones_text("LONDON").contains("Europe/London"));
        assert!(zones_text("perseverance").contains("Mars/Jezero"));
        let mars = zones_text("mars");
        assert!(mars.contains("Mars/Jezero  ") && mars.contains("Mars/Gale"), "{mars}");
        assert!(zones_text("utc").lines().any(|l| l.starts_with("UTC  ")));
        assert_eq!(zones_text("zzzz").lines().count(), 2);
        assert!(zones_text("zzzz").starts_with("No zone has \"zzzz\""));
        // With no text, the regions and how to search.
        let none = zones_text("  ");
        assert!(none.starts_with("Regions: Africa, America"), "{none}");
        assert!(
            none.contains("Pacific, UTC.")
                && none.contains("type worlds")
                && none.ends_with(FIXED_OFFSET_NOTE),
            "{none}"
        );
    }

    #[test]
    fn how_long_the_computer_has_been_up() {
        assert_eq!(uptime_line(0), "Up 0 h 0 min 0 s\n");
        assert_eq!(uptime_line(3 * 3600 + 25 * 60 + 9), "Up 3 h 25 min 9 s\n");
        assert_eq!(duration_text(125), "2 min 5 s");
        assert_eq!(duration_text(3600 + 12 * 60 + 5), "1 h 12 min 5 s");
        assert_eq!(duration_text(0), "0 min 0 s");
        let _ = uptime_line(u64::MAX);
    }
}
