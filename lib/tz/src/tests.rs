// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! The time zone reader's tests (note 0041, Testing): the cross-check of every zone against
//! the reference compiler `zic` read by Python's `zoneinfo`, known answers, the settings, and
//! damaged tables. The cross-check says so and is skipped where `zic` or Python is missing.

use super::*;
use std::format;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::string::{String, ToString};
use std::vec::Vec;

fn repo(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(path)
}

/// 2500-01-01T00:00:00Z: where the answers written for the cross-check stop (zic's own
/// changes are compared to 2100, the rest to the rule strings Python evaluates).
const END_2500: i64 = 16_725_225_600;

/// `date -u` for a UTC second count, found without any library: the day count and the time.
fn utc(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> i64 {
    days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60
}

// ---- the cross-check against zic -----------------------------------------------------------

/// Where `zic` is, if it is installed.
fn find_zic() -> Option<PathBuf> {
    for dir in ["/usr/sbin", "/usr/bin", "/sbin", "/bin", "/usr/local/bin"] {
        let p = PathBuf::from(dir).join("zic");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// lib/tz's own answers for every name, in the form `tools/tz_cross.py` reads.
fn dump_answers() -> String {
    use core::fmt::Write;
    let table = Table::builtin();
    let mut out = String::new();
    for name in table.names() {
        let zone = zone(name).unwrap();
        writeln!(out, "Z {name} {}", zone.name()).unwrap();
        let (local, mut next) = zone.at(0);
        let flag = |l: &Local| u8::from(l.summer);
        writeln!(out, "I {} {} {}", local.offset_seconds, local.abbreviation, flag(&local))
            .unwrap();
        while let Some(t) = next.filter(|t| *t < END_2500) {
            let (local, n) = zone.at(t);
            writeln!(out, "C {t} {} {} {}", local.offset_seconds, local.abbreviation, flag(&local))
                .unwrap();
            next = n;
        }
    }
    out
}

/// Every zone and every old name, every change from 1970 to 2100: the offset, abbreviation and
/// summer-time flag, against `zic`'s own compiled files read by Python's `zoneinfo`.
#[test]
fn cross_check_against_zic() {
    let Some(zic) = find_zic() else {
        std::eprintln!("cross_check_against_zic: skipped, `zic` is not installed");
        return;
    };
    let python = Command::new("python3").args(["-I", "-c", "import zoneinfo"]).status();
    if !python.is_ok_and(|s| s.success()) {
        std::eprintln!("cross_check_against_zic: skipped, python3 with zoneinfo is not available");
        return;
    }
    let dir = std::env::temp_dir().join(format!("pbr-tz-cross-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let compiled = dir.join("zic");
    fs::create_dir_all(&compiled).unwrap();
    let source = repo("data/tzdata");
    let files = [
        "africa",
        "antarctica",
        "asia",
        "australasia",
        "europe",
        "northamerica",
        "southamerica",
        "etcetera",
        "backward",
    ];
    let status = Command::new(&zic)
        .args(["-b", "fat", "-d"])
        .arg(&compiled)
        .args(files.iter().map(|f| source.join(f)))
        .status()
        .expect("zic runs");
    assert!(status.success(), "zic refused the source");
    let dump = dir.join("answers.txt");
    fs::write(&dump, dump_answers()).unwrap();
    let out = Command::new("python3")
        .arg("-I")
        .arg(repo("tools/tz_cross.py"))
        .arg(&dump)
        .arg(&compiled)
        .output()
        .expect("python3 runs");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "tz_cross.py found differences from zic:\n{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::println!("{}", text.trim());
    if std::env::var_os("PBR_TZ_KEEP").is_none() {
        let _ = fs::remove_dir_all(&dir);
    }
}

// ---- known answers -------------------------------------------------------------------------

/// The offset, abbreviation and summer flag at a moment, as a tuple to compare.
fn state(z: &Zone, t: i64) -> (i32, String, bool) {
    let (l, _) = z.at(t);
    (l.offset_seconds, l.abbreviation.to_string(), l.summer)
}

fn the(name: &str) -> Zone {
    zone(name).unwrap_or_else(|| panic!("no zone {name}"))
}

#[test]
fn the_built_in_table_is_valid() {
    let table = Table::parse(BUILTIN).expect("the built-in table is valid");
    assert_eq!(table.release(), "2026f");
    assert_eq!(release(), "2026f");
    assert_eq!(Table::builtin().zone_count(), table.zone_count());
    assert!(table.zone_count() > 300 && table.name_count() > table.zone_count());
    // Every name finds a zone, and a zone's own name finds itself.
    for name in table.names() {
        let z = zone(name).unwrap();
        assert_eq!(zone(&z.name()).unwrap(), z);
    }
    // Names are in order, so no two are equal.
    let names: Vec<&str> = table.names().collect();
    assert!(names.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(names.len(), table.name_count());
    // The table's size is part of the design (note 0041: about 80 KiB).
    assert!(BUILTIN.len() < 120 * 1024, "the table is {} bytes", BUILTIN.len());
}

#[test]
fn the_zone_list() {
    let list: Vec<ZoneInfo<'static>> = zones().collect();
    assert!(list.len() > 300);
    assert!(list.windows(2).all(|w| w[0].name < w[1].name));
    assert!(list.iter().all(|z| !z.countries.is_empty() && zone(z.name).is_some()));
    let za = list.iter().find(|z| z.name == "Africa/Johannesburg").unwrap();
    assert_eq!(za.countries, "ZA,LS,SZ");
    let dubai = list.iter().find(|z| z.name == "Asia/Dubai").unwrap();
    assert_eq!(dubai.countries, "AE,OM,RE,SC,TF");
    assert_eq!(dubai.comment, "Crozet");
    let london = list.iter().find(|z| z.name == "Europe/London").unwrap();
    assert_eq!((london.countries, london.comment), ("GB,GG,IM,JE", ""));
    // Etc/UTC and links are not places to choose.
    assert!(list.iter().all(|z| z.name != "Etc/UTC" && z.name != "Asia/Calcutta"));
    assert!(zone("Etc/UTC").is_some());
}

#[test]
fn london_goes_forward_and_back() {
    let london = the("Europe/London");
    let forward = utc(2026, 3, 29, 1, 0);
    let back = utc(2026, 10, 25, 1, 0);
    assert_eq!(forward, 1_774_746_000);
    assert_eq!(state(&london, forward - 1), (0, "GMT".to_string(), false));
    assert_eq!(state(&london, forward), (3600, "BST".to_string(), true));
    assert_eq!(state(&london, back - 1), (3600, "BST".to_string(), true));
    assert_eq!(state(&london, back), (0, "GMT".to_string(), false));
    // The next change is told, whichever moment is asked from.
    assert_eq!(london.at(forward - 86_400 * 30).1, Some(forward));
    assert_eq!(london.at(forward - 1).1, Some(forward));
    assert_eq!(london.at(forward).1, Some(back));
    assert_eq!(london.at(back).1, Some(utc(2027, 3, 28, 1, 0)));
    // The wall clock.
    let lt = local(&london, forward);
    assert_eq!((lt.hour, lt.minute, lt.second), (2, 0, 0));
    assert_eq!(lt.day, Day::Date { year: 2026, month: 3, day: 29, weekday: 0 });
    assert_eq!(&*lt.local.abbreviation, "BST");
    assert_eq!(london.name(), "Europe/London");
}

#[test]
fn johannesburg_never_changes() {
    let z = the("Africa/Johannesburg");
    for t in [0, 1, 86_400 * 365 * 30, utc(2026, 12, 9, 10, 52), utc(2300, 6, 1, 0, 0), i64::MAX] {
        let (l, next) = z.at(t);
        assert_eq!((l.offset_seconds, &*l.abbreviation, l.summer), (7200, "SAST", false));
        assert_eq!(next, None, "at {t}");
    }
    let lt = local(&z, utc(2026, 12, 8, 8, 52));
    assert_eq!((lt.hour, lt.minute), (10, 52));
    assert_eq!(lt.day, Day::Date { year: 2026, month: 12, day: 8, weekday: 2 });
}

#[test]
fn lord_howe_has_half_an_hour_of_summer_time() {
    let z = the("Australia/Lord_Howe");
    // Winter (July): +10:30, not summer. Summer (January): +11:00.
    assert_eq!(state(&z, utc(2026, 7, 1, 0, 0)), (37_800, "+1030".to_string(), false));
    assert_eq!(state(&z, utc(2026, 1, 1, 0, 0)), (39_600, "+11".to_string(), true));
    // The change into summer is 02:00 standard time on the first Sunday of October,
    // 2026-10-04, a step of half an hour.
    let t = utc(2026, 10, 3, 15, 30);
    let (before, next) = z.at(t - 1);
    assert_eq!(next, Some(t));
    let (after, _) = z.at(t);
    assert_eq!(after.offset_seconds - before.offset_seconds, 1800);
    // And the 30 minutes that happen twice when it ends (first Sunday of April, 2026-04-05).
    let ambiguous = LocalDateTime::new(2026, 4, 5, 1, 45, 0).unwrap();
    match z.from_local(ambiguous) {
        FromLocal::Two(first, second) => assert_eq!(second - first, 1800),
        other => panic!("expected two moments, got {other:?}"),
    }
    let skipped = LocalDateTime::new(2026, 10, 4, 2, 15, 0).unwrap();
    assert_eq!(z.from_local(skipped), FromLocal::Never);
}

#[test]
fn morocco_suspends_summer_time_for_ramadan() {
    // Morocco keeps +01 all year but goes back to +00 (the tz database calls that a negative
    // amount of summer time) for Ramadan: in 2026 from 15 February to 22 March.
    let z = the("Africa/Casablanca");
    assert_eq!(state(&z, utc(2026, 1, 15, 12, 0)), (3600, "+01".to_string(), false));
    assert_eq!(state(&z, utc(2026, 2, 15, 1, 59)), (3600, "+01".to_string(), false));
    assert_eq!(state(&z, utc(2026, 2, 15, 2, 0)), (0, "+00".to_string(), true));
    assert_eq!(state(&z, utc(2026, 3, 1, 12, 0)), (0, "+00".to_string(), true));
    assert_eq!(state(&z, utc(2026, 3, 22, 2, 0)), (3600, "+01".to_string(), false));
    // And in 2025: 23 February to 6 April.
    assert_eq!(state(&z, utc(2025, 3, 1, 12, 0)), (0, "+00".to_string(), true));
    assert_eq!(state(&z, utc(2025, 4, 6, 2, 0)), (3600, "+01".to_string(), false));
}

#[test]
fn an_hour_that_happens_twice_and_one_that_never_does() {
    let london = the("Europe/London");
    let hour = |y, m, d, h, mi| LocalDateTime::new(y, m, d, h, mi, 0).unwrap();
    // Clocks go back at 02:00 BST (01:00 UTC) on 25 October 2026: 01:30 happens twice.
    let first = utc(2026, 10, 25, 0, 30);
    assert_eq!(london.from_local(hour(2026, 10, 25, 1, 30)), FromLocal::Two(first, first + 3600));
    // Clocks go forward at 01:00 GMT on 29 March 2026: 01:30 never happens.
    assert_eq!(london.from_local(hour(2026, 3, 29, 1, 30)), FromLocal::Never);
    assert_eq!(london.from_local(hour(2026, 3, 29, 1, 0)), FromLocal::Never);
    assert_eq!(
        london.from_local(hour(2026, 3, 29, 0, 59)),
        FromLocal::One(utc(2026, 3, 29, 0, 59))
    );
    assert_eq!(london.from_local(hour(2026, 3, 29, 2, 0)), FromLocal::One(utc(2026, 3, 29, 1, 0)));
    // The ordinary case, in summer and in winter.
    assert_eq!(london.from_local(hour(2026, 7, 1, 12, 0)), FromLocal::One(utc(2026, 7, 1, 11, 0)));
    assert_eq!(
        london.from_local(hour(2026, 12, 1, 12, 0)),
        FromLocal::One(utc(2026, 12, 1, 12, 0))
    );
    // A fixed offset has only one answer.
    let plus2 = fixed(120).unwrap();
    assert_eq!(plus2.from_local(hour(2026, 7, 1, 12, 0)), FromLocal::One(utc(2026, 7, 1, 10, 0)));
    // The first and last second a zone's local time can show.
    assert_eq!(
        london.from_local(LocalDateTime::new(2026, 10, 25, 0, 59, 59).unwrap()),
        FromLocal::One(utc(2026, 10, 24, 23, 59) + 59)
    );
}

#[test]
fn rules_work_for_any_later_year() {
    let london = the("Europe/London");
    // The last Sunday of March and of October, at 01:00 UTC, in every year to 2500.
    let last_sunday = |year: i64, month: i64| {
        let mut d = days_from_civil(year, month + 1, 1) - 1;
        while weekday_of(d) != 0 {
            d -= 1;
        }
        d * 86_400 + 3600
    };
    for year in 2038..=2500 {
        let (spring, autumn) = (last_sunday(year, 3), last_sunday(year, 10));
        assert_eq!(state(&london, spring - 1), (0, "GMT".to_string(), false), "{year}");
        assert_eq!(state(&london, spring), (3600, "BST".to_string(), true), "{year}");
        assert_eq!(state(&london, autumn - 1), (3600, "BST".to_string(), true), "{year}");
        assert_eq!(state(&london, autumn), (0, "GMT".to_string(), false), "{year}");
        assert_eq!(london.at(spring).1, Some(autumn));
        assert_eq!(london.at(autumn).1, Some(last_sunday(year + 1, 3)));
    }
    // A date in 2200: BST is still computed (July), and winter is GMT.
    let (july, next) = london.at(utc(2200, 7, 1, 12, 0));
    assert_eq!((july.offset_seconds, &*july.abbreviation, july.summer), (3600, "BST", true));
    assert_eq!(next, Some(last_sunday(2200, 10)));
    assert_eq!(state(&london, utc(2200, 1, 1, 12, 0)), (0, "GMT".to_string(), false));
    // The last change of 2037 and the first of 2038 join without a gap.
    assert_eq!(london.at(last_sunday(2037, 10)).1, Some(last_sunday(2038, 3)));
    // Before 1970 the first type applies; and extreme moments don't panic.
    for t in [i64::MIN, i64::MIN + 1, -1, 0, i64::MAX - 1, i64::MAX, 1 << 45, -(1 << 45)] {
        let _ = london.at(t);
        let _ = local(&london, t);
    }
    assert_eq!(london.at(i64::MIN).0, london.at(-86_400 * 365 * 40).0);
    assert_eq!(london.at(i64::MAX).1, None);
}

#[test]
fn negative_and_overflowing_rule_times() {
    // Nuuk's rules are at -01:00 and Jerusalem's at 26:00 on the wall clock before the change.
    let nuuk = the("America/Nuuk");
    let jerusalem = the("Asia/Jerusalem");
    assert_eq!(nuuk.name(), "America/Nuuk");
    assert!(zone("America/Godthab").unwrap() == nuuk);
    assert_eq!(table_rule("America/Nuuk"), "<-02>2<-01>,M3.5.0/-1,M10.5.0/0");
    assert_eq!(table_rule("Asia/Jerusalem"), "IST-2IDT,M3.4.4/26,M10.5.0");
    // Nuuk, 2040: summer time starts when the clocks show -01:00 on the last Sunday of March
    // (-01:00 on the standard clock of -02:00 is 01:00 UTC) and ends at 00:00 on the clock of
    // -01:00 on the last Sunday of October (01:00 UTC).
    let sunday_march = utc(2040, 3, 25, 1, 0);
    assert_eq!(state(&nuuk, sunday_march - 1), (-7200, "-02".to_string(), false));
    assert_eq!(state(&nuuk, sunday_march), (-3600, "-01".to_string(), true));
    let sunday_oct = utc(2040, 10, 28, 1, 0);
    assert_eq!(state(&nuuk, sunday_oct - 1), (-3600, "-01".to_string(), true));
    assert_eq!(state(&nuuk, sunday_oct), (-7200, "-02".to_string(), false));
    // Jerusalem, 2040: the rule is "the Thursday of week 4 (22 to 28 March) at 26:00", which is
    // 02:00 on Friday 23 March on the clock of +02:00, so 00:00 UTC on the 23rd.
    let spring = utc(2040, 3, 23, 0, 0);
    assert_eq!(state(&jerusalem, spring - 1), (7200, "IST".to_string(), false));
    assert_eq!(state(&jerusalem, spring), (10_800, "IDT".to_string(), true));
}

/// A zone's rule string from the built-in table.
fn table_rule(name: &str) -> &'static str {
    Table::builtin().lookup(name).unwrap().rule_string()
}

#[test]
fn dublins_summer_time_is_in_winter() {
    // The tz database's flag: Irish winter time (GMT) is a negative amount of summer time.
    let dublin = the("Europe/Dublin");
    assert_eq!(state(&dublin, utc(2026, 7, 1, 12, 0)), (3600, "IST".to_string(), false));
    assert_eq!(state(&dublin, utc(2026, 1, 1, 12, 0)), (0, "GMT".to_string(), true));
    assert_eq!(state(&dublin, utc(2100, 1, 1, 12, 0)), (0, "GMT".to_string(), true));
    assert_eq!(state(&dublin, utc(2100, 7, 1, 12, 0)), (3600, "IST".to_string(), false));
}

#[test]
fn old_names_are_understood() {
    assert_eq!(the("Asia/Calcutta").name(), "Asia/Kolkata");
    assert_eq!(the("Europe/Belfast").name(), "Europe/London");
    assert_eq!(the("Europe/Belfast"), the("Europe/London"));
    assert_eq!(the("US/Eastern").name(), "America/New_York");
    assert_eq!(the("UTC").name(), "Etc/UTC");
    assert!(zone("europe/london").is_none(), "names are matched exactly");
    for bad in [
        "",
        "Europe",
        "Europe/",
        "Europe/London ",
        " Europe/London",
        "Nowhere/Nothing",
        "Europe/London\0",
        "Etc/GMT+15",
    ] {
        assert!(zone(bad).is_none(), "{bad:?}");
    }
    assert_eq!(state(&the("Asia/Calcutta"), 0), (19_800, "IST".to_string(), false));
    assert_eq!(&*the("Etc/GMT-14").at(0).0.abbreviation, "+14");
    assert_eq!(the("Etc/GMT-14").at(0).0.offset_seconds, 14 * 3600);
}

#[test]
fn fixed_offsets_and_settings() {
    let z = fixed(5 * 60 + 30).unwrap();
    assert_eq!(z.name(), "+05:30");
    let (l, next) = z.at(1_000_000_000_000);
    assert_eq!(
        (l.offset_seconds, &*l.abbreviation, l.summer, next),
        (19_800, "+05:30", false, None)
    );
    assert_eq!(fixed(0).unwrap().name(), "+00:00");
    assert_eq!(fixed(-1).unwrap().name(), "-00:01");
    assert_eq!(fixed(-720).unwrap().name(), "-12:00");
    assert_eq!(fixed(840).unwrap().name(), "+14:00");
    assert!(fixed(841).is_none() && fixed(-721).is_none() && fixed(i32::MAX).is_none());
    assert!(fixed(i32::MIN).is_none());
    let lt = local(&fixed(345).unwrap(), 0);
    assert_eq!((lt.hour, lt.minute), (5, 45));
    assert_eq!(lt.day, Day::Date { year: 1970, month: 1, day: 1, weekday: 4 });

    let by = |s: &str| setting(s).map(|z| (z.name().to_string(), z.at(0).0.offset_seconds));
    assert_eq!(by("+05:30"), Some(("+05:30".to_string(), 19_800)));
    assert_eq!(by("+05:45"), Some(("+05:45".to_string(), 20_700)));
    assert_eq!(by("-12:00"), Some(("-12:00".to_string(), -43_200)));
    assert_eq!(by("+14:00"), Some(("+14:00".to_string(), 50_400)));
    assert_eq!(by("+00:00"), Some(("+00:00".to_string(), 0)));
    assert_eq!(by("Europe/London"), Some(("Europe/London".to_string(), 3600)));
    assert_eq!(by("Asia/Calcutta"), Some(("Asia/Kolkata".to_string(), 19_800)));
    for bad in [
        "+14:01", "-12:01", "+15:00", "2:00", "+2:00", "+02:0", "+02:60", "+0200", "02:00", "",
        "+", "-", "+02:00 ", " +02:00", "+0a:00", "+02;00", "++2:00", "Nowhere",
    ] {
        assert!(setting(bad).is_none(), "{bad:?}");
    }
}

#[test]
fn local_dates() {
    let utc_zone = the("Etc/UTC");
    let lt = local(&utc_zone, 0);
    assert_eq!(lt.day, Day::Date { year: 1970, month: 1, day: 1, weekday: 4 });
    assert_eq!((lt.hour, lt.minute, lt.second), (0, 0, 0));
    let lt = local(&utc_zone, utc(2024, 2, 29, 23, 59) + 59);
    assert_eq!(lt.day, Day::Date { year: 2024, month: 2, day: 29, weekday: 4 });
    assert_eq!((lt.hour, lt.minute, lt.second), (23, 59, 59));
    let lt = local(&utc_zone, -1);
    assert_eq!(lt.day, Day::Date { year: 1969, month: 12, day: 31, weekday: 3 });
    assert_eq!((lt.hour, lt.minute, lt.second), (23, 59, 59));
    // A zone ahead of UTC is on the next day.
    let auckland = the("Pacific/Auckland");
    let lt = local(&auckland, utc(2026, 12, 8, 20, 0));
    assert_eq!(lt.day, Day::Date { year: 2026, month: 12, day: 9, weekday: 3 });
    assert_eq!((lt.hour, lt.minute), (9, 0));
    for t in [i64::MIN, i64::MAX] {
        let _ = local(&auckland, t);
    }
    assert!(LocalDateTime::new(2026, 2, 29, 0, 0, 0).is_none());
    assert!(LocalDateTime::new(2024, 2, 29, 0, 0, 0).is_some());
    assert!(LocalDateTime::new(2026, 4, 31, 0, 0, 0).is_none());
    assert!(LocalDateTime::new(2026, 1, 1, 24, 0, 0).is_none());
    assert!(LocalDateTime::new(2026, 13, 1, 0, 0, 0).is_none());
    assert!(LocalDateTime::new(2026, 0, 1, 0, 0, 0).is_none());
    assert!(LocalDateTime::new(i32::MAX, 1, 1, 0, 0, 0).is_none());
}

#[test]
fn the_calendar() {
    for days in (-1_000_000..1_000_000).step_by(7) {
        let (y, m, d) = civil_from_days(days);
        assert_eq!(days_from_civil(y, i64::from(m), i64::from(d)), days);
        assert!((1..=12).contains(&m) && d >= 1 && d <= month_length(y, m));
    }
    assert_eq!(days_from_civil(1970, 1, 1), 0);
    assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    assert_eq!(weekday_of(0), 4);
    assert_eq!(weekday_of(-1), 3);
    assert_eq!(civil_from_days(-719_468), (0, 3, 1));
}

// ---- rule strings --------------------------------------------------------------------------

#[test]
fn rule_strings_parse_and_are_refused() {
    use crate::posix::Posix;
    for good in [
        "GMT0BST,M3.5.0/1,M10.5.0",
        "EST5EDT,M3.2.0,M11.1.0",
        "<+03>-3<+04>,M3.5.0,M10.5.0/3",
        "<-0430>4:30<-0330>,J60,J300/-1",
        "IST-2IDT,M3.4.4/26,M10.5.0",
        "AAA0BBB1,0,364/167",
        "<-02>2<-01>,M3.5.0/-1,M10.5.0/0",
        "AEST-10AEDT,M10.1.0,M4.1.0/3",
        "<+1030>-10:30<+11>-11,M10.1.0,M4.1.0",
        "AAA1:02:03BBB,M1.1.1/1:02:03,M12.5.6/-5:30",
    ] {
        assert!(Posix::parse(good).is_some(), "{good}");
    }
    for bad in [
        "",
        "GMT0",
        "GMT0BST",
        "GMT0BST,M3.5.0/1",
        "GMT0BST,M3.5.0/1,",
        "GMT0BST,M3.5.0/1,M10.5.0,",
        "GM0BST,M3.5.0,M10.5.0",
        "GMT0BS,M3.5.0,M10.5.0",
        "GMT0BST,M13.5.0,M10.5.0",
        "GMT0BST,M0.5.0,M10.5.0",
        "GMT0BST,M3.6.0,M10.5.0",
        "GMT0BST,M3.0.0,M10.5.0",
        "GMT0BST,M3.5.7,M10.5.0",
        "GMT0BST,J0,J10",
        "GMT0BST,J366,J10",
        "GMT0BST,366,10",
        "GMT0BST,M3.5.0/168,M10.5.0",
        "GMT0BST,M3.5.0/,M10.5.0",
        "GMT0BST,M3.5.0/1:60,M10.5.0",
        "GMT25BST,M3.5.0,M10.5.0",
        "GMT0BST,M3.5.0,M10.5.0 ",
        "<>0<+01>,M3.5.0,M10.5.0",
        "<+0 1>0<+01>,M3.5.0,M10.5.0",
        "<+01 0<+02>,M3.5.0,M10.5.0",
        "GMT0BST,M3.5.0,M10.5.0\0",
        "<ABCDEFGHIJKLMNO>0BST,M3.5.0,M10.5.0",
    ] {
        assert!(Posix::parse(bad).is_none(), "{bad:?}");
    }
}

#[test]
fn rule_strings_give_the_right_moments() {
    use crate::posix::Posix;
    let p = Posix::parse("AEST-10AEDT,M10.1.0,M4.1.0/3").unwrap();
    // Sydney, 2050: summer starts at 02:00 on the first Sunday of October (2 Oct 2050) and ends
    // at 03:00 summer time on the first Sunday of April (3 April 2050).
    let ends = utc(2050, 4, 2, 16, 0);
    let starts = utc(2050, 10, 1, 16, 0);
    let (before, next) = p.at(ends - 1);
    assert_eq!((before.name, before.offset, before.summer), ("AEDT", 39_600, true));
    assert_eq!(next, Some(ends));
    let (after, next) = p.at(ends);
    assert_eq!((after.name, after.offset, after.summer), ("AEST", 36_000, false));
    assert_eq!(next, Some(starts));
    // Day-of-year forms: J60 is 1 March in every year, 59 (counting from 0 and counting 29 February) is 29 February in a
    // leap year and 1 March in other years.
    let p = Posix::parse("AAA0BBB,J60,J61").unwrap();
    for year in [2023, 2024] {
        let march_first = days_from_civil(year, 3, 1) * 86_400 + 7200;
        assert!(!p.at(march_first - 1).0.summer);
        assert!(p.at(march_first).0.summer);
    }
    let p = Posix::parse("AAA0BBB,59,60").unwrap();
    let leap_day = days_from_civil(2024, 2, 29) * 86_400 + 7200;
    assert!(p.at(leap_day).0.summer);
    assert!(!p.at(leap_day - 1).0.summer);
    let not_leap = days_from_civil(2023, 3, 1) * 86_400 + 7200;
    assert!(p.at(not_leap).0.summer);
    // A time past 24 hours and a negative one move the change into the next or previous day.
    let p = Posix::parse("AAA0BBB,M3.5.0/26,M10.5.0/-1").unwrap();
    let sunday = days_from_civil(2030, 3, 31) * 86_400;
    assert!(p.at(sunday + 26 * 3600).0.summer);
    assert!(!p.at(sunday + 26 * 3600 - 1).0.summer);
    let oct_sunday = days_from_civil(2030, 10, 27) * 86_400;
    // The end is at -1:00 on the summer clock (an hour ahead of UTC): 22:00 UTC the evening
    // before, since 00:00 on that clock is 23:00 UTC and one hour earlier is 22:00.
    assert!(!p.at(oct_sunday - 2 * 3600).0.summer);
    assert!(p.at(oct_sunday - 2 * 3600 - 1).0.summer);
}

// ---- consistency over the whole table --------------------------------------------------------

#[test]
fn every_zone_is_consistent() {
    let table = Table::builtin();
    for name in table.names() {
        let z = the(name);
        if z.name() != name {
            continue;
        }
        // Following "the next change" from 1970 visits every change, each later than the last,
        // each really a change, and the answer just before and at it agree with that.
        let (mut previous, mut next) = z.at(0);
        let mut count = 0;
        while let Some(t) = next.filter(|t| *t < END_2500) {
            let (before, _) = z.at(t - 1);
            assert_eq!(before, previous, "{name} at {t}");
            let (now, n) = z.at(t);
            assert_ne!(now, previous, "{name} at {t}");
            assert!(n.is_none_or(|n| n > t), "{name} at {t}");
            // The wall clock time at the change leads back to the change: one of the moments
            // that show it (two, if the clocks went back).
            if count % 7 == 0 {
                let lt = local(&z, t);
                let Day::Date { year, month, day, .. } = lt.day else { panic!("not a date") };
                let wanted =
                    LocalDateTime::new(year, month, day, lt.hour, lt.minute, lt.second).unwrap();
                match z.from_local(wanted) {
                    FromLocal::One(m) => assert_eq!(m, t, "{name} at {t}"),
                    FromLocal::Two(a, b) => assert!(a == t || b == t, "{name} at {t}"),
                    FromLocal::Never => panic!("{name}: {t} shows a time that never happens"),
                }
            }
            previous = now;
            next = n;
            count += 1;
        }
    }
}

// ---- damaged tables --------------------------------------------------------------------------

/// A small, fixed-seed generator for test inputs (not for anything secret).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Uses whatever a table parses to, as far as it goes: all that must not panic.
fn use_everything(table: &Table<'_>) {
    let names: Vec<&str> = table.names().collect();
    for (i, name) in names.iter().enumerate() {
        let Some(z) = table.lookup(name) else { continue };
        let _ = z.info();
        let _ = z.rule_string();
        if i % 5 == 0 {
            for t in [
                i64::MIN,
                -1,
                0,
                1_000_000_000,
                utc(2037, 12, 31, 0, 0),
                utc(2100, 1, 1, 0, 0),
                i64::MAX,
            ] {
                let (_, next) = z.at(t);
                if let Some(n) = next {
                    let _ = z.at(n);
                }
            }
        }
    }
    let _ = table.zones().count();
    let _ = table.release();
}

#[test]
fn hostile_tables_never_panic() {
    let good = BUILTIN;
    let mut rng = Rng(0x5eed_1234_9abc_def1);
    let mut accepted = 0;
    for round in 0..6000 {
        let mut bytes = good.to_vec();
        match round % 4 {
            // Cut short.
            0 => bytes.truncate(rng.below(bytes.len() + 1)),
            // A few bytes changed anywhere.
            1 => {
                for _ in 0..1 + rng.below(8) {
                    let at = rng.below(bytes.len());
                    bytes[at] = rng.next() as u8;
                }
            }
            // A few bytes changed in the header and the start of the index and directory.
            2 => {
                for _ in 0..1 + rng.below(4) {
                    let at = rng.below(200);
                    bytes[at] = rng.next() as u8;
                }
            }
            // A stretch overwritten with zeros or ones, and then cut.
            _ => {
                let start = rng.below(bytes.len());
                let len = rng.below(64).min(bytes.len() - start);
                let fill = if rng.next() & 1 == 0 { 0 } else { 0xFF };
                bytes[start..start + len].fill(fill);
                bytes.truncate(bytes.len() - rng.below(3));
            }
        }
        if let Ok(table) = Table::parse(&bytes) {
            accepted += 1;
            use_everything(&table);
        }
    }
    // Some changes (an unused comment's letter, say) are harmless and the table is still valid.
    std::println!("hostile tables: {accepted} of 6000 damaged copies were still valid");
    // Every header field at its extremes, and every single header byte at 0 and 255.
    for field in [8usize, 10, 12, 20, 24, 28, 32] {
        for value in [0u32, 1, 0xFFFF, 0x1_0000, 0x7FFF_FFFF, 0xFFFF_FFFF] {
            let mut bytes = good.to_vec();
            bytes[field..field + 4].copy_from_slice(&value.to_le_bytes());
            let _ = Table::parse(&bytes).map(|t| use_everything(&t));
        }
    }
    for at in 0..36 {
        for value in [0u8, 0xFF] {
            let mut bytes = good.to_vec();
            bytes[at] = value;
            let _ = Table::parse(&bytes).map(|t| use_everything(&t));
        }
    }
    // Every length of table, short ones in full and long ones in steps.
    for len in (0..400).chain((400..good.len()).step_by(997)) {
        assert!(Table::parse(&good[..len]).is_err(), "{len}");
    }
    assert!(Table::parse(&[]).is_err());
    // Garbage, and the table with something added at the end.
    let mut longer = good.to_vec();
    longer.push(0);
    assert!(Table::parse(&longer).is_err());
    let garbage: Vec<u8> = (0..5000).map(|_| rng.next() as u8).collect();
    assert!(Table::parse(&garbage).is_err());
}

#[test]
fn every_byte_changed_in_the_directory_and_one_zone() {
    // The first zone's data and the directory and index entries around it: every byte set
    // to each of a few values, which finds the places the checks must cover.
    let table = Table::parse(BUILTIN).unwrap();
    let start = 36;
    let dir_and_index = start..start + 6 * 40;
    let zone_start = BUILTIN.len() - 600;
    for at in dir_and_index.chain(zone_start..BUILTIN.len()) {
        for value in [0u8, 1, 0x7F, 0x80, 0xFF] {
            if BUILTIN[at] == value {
                continue;
            }
            let mut bytes = BUILTIN.to_vec();
            bytes[at] = value;
            if let Ok(t) = Table::parse(&bytes) {
                use_everything(&t);
            }
        }
    }
    assert_eq!(table.release(), "2026f");
}

#[test]
fn a_rebuilt_table_with_a_bad_zone_is_refused() {
    // The same table with one zone's rule string replaced by something that isn't one: the
    // string is the same length so every offset still fits, and the zone must be refused.
    let table = Table::builtin();
    let rule = table.lookup("Europe/London").unwrap().rule_string();
    assert_eq!(rule, "GMT0BST,M3.5.0/1,M10.5.0");
    let at = find(BUILTIN, rule.as_bytes()).expect("the rule is in the table");
    // The same length, so that every offset still fits.
    for bad in [
        "GMT0BST,M3.5.0/1,M10.5.X",
        "GMT0BST,M3.5.0/1,M10.5.",
        "GMT0BST,m3.5.0/1,M10.5.0",
        "GMT0BST,M3.5.0/1,M10.5\0\0",
        "GMT0BST,M3.5.0/1,M13.5.0",
        "GMT0BST,M3.5.0/1,M10.5.9",
        "GMT0BST,M3.5.0/1,M10.5.0",
    ] {
        let mut bytes = BUILTIN.to_vec();
        let bad = bad.as_bytes();
        let mut padded = [b' '; 24];
        padded[..bad.len().min(24)].copy_from_slice(&bad[..bad.len().min(24)]);
        bytes[at..at + 24].copy_from_slice(&padded);
        let outcome = Table::parse(&bytes);
        if bad == b"GMT0BST,M3.5.0/1,M10.5.0" {
            assert!(outcome.is_ok(), "the original is valid");
        } else {
            assert!(outcome.is_err(), "{}", core::str::from_utf8(bad).unwrap());
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

// ---- UTC -------------------------------------------------------------------------------------

#[test]
fn utc_needs_no_table() {
    let z = crate::utc();
    assert_eq!(z.name(), "UTC");
    let (l, next) = z.at(1_000_000_000);
    assert_eq!((l.offset_seconds, &*l.abbreviation, l.summer, next), (0, "UTC", false, None));
    assert_eq!(local(&z, 0).day, Day::Date { year: 1970, month: 1, day: 1, weekday: 4 });
    // `fixed(0)` is another zone, that shows the same time.
    assert_eq!(fixed(0).unwrap().name(), "+00:00");
    assert_ne!(z, fixed(0).unwrap());
}

// ---- Mars ------------------------------------------------------------------------------------

/// The clock's reading as (sol, hour, minute, second).
fn mars(name: &str, t: i64) -> (i64, u8, u8, u8) {
    let lt = local(&the(name), t);
    let Day::Sol(sol) = lt.day else { panic!("not a sol") };
    (sol, lt.hour, lt.minute, lt.second)
}

fn utc_s(year: i64, month: i64, day: i64, h: i64, m: i64, s: i64) -> i64 {
    utc(year, month, day, h, m) + s
}

#[test]
fn mars_known_answers() {
    // GISS's Mars24 worked example, 2000-01-06 00:00:00 UTC: MSD 44795.9998, MTC 23:59:39.
    // (Checked against `tools/mars_cross.py`, which derives it from the paper with exact
    // fractions; 23:59:39 is 0.9998 of a sol and the published time.)
    assert_eq!(mars("Mars/Coordinated", utc_s(2000, 1, 6, 0, 0, 0)), (44795, 23, 59, 39));
    // Note 0041's figure: 2026-12-08 08:52 UTC, sol 54366, about 06:30 MTC, 11:39 at Jezero.
    assert_eq!(mars("Mars/Coordinated", utc_s(2026, 12, 8, 8, 52, 0)), (54366, 6, 29, 34));
    assert_eq!(mars("Mars/Jezero", utc_s(2026, 12, 8, 8, 52, 0)), (54366, 11, 39, 22));
    // The leap second of 2016 shows in TT: TAI - UTC was 37 from 2017-01-01.
    assert_eq!(tai_minus_utc_for_test(utc_s(2016, 12, 31, 23, 59, 59)), 36);
    assert_eq!(tai_minus_utc_for_test(utc_s(2017, 1, 1, 0, 0, 0)), 37);
    assert_eq!(tai_minus_utc_for_test(i64::MAX), 37);
    assert!(leap_list_expiry() > utc_s(2026, 12, 8, 0, 0, 0));
    // The zones' own display.
    let (l, next) = the("Mars/Jezero").at(0);
    assert_eq!((&*l.abbreviation, l.summer, next), ("LMST", false, None));
    assert_eq!(&*the("Mars/Coordinated").at(0).0.abbreviation, "MTC");
    assert_eq!(&*the("Mars/150.2E").at(0).0.abbreviation, "LMST");
    // Converting back is not offered.
    let d = LocalDateTime::new(2026, 12, 8, 8, 52, 0).unwrap();
    assert_eq!(the("Mars/Gale").from_local(d), FromLocal::Never);
}

fn tai_minus_utc_for_test(t: i64) -> i64 {
    crate::world::tai_minus_utc_pub(t)
}

#[test]
fn mars_longitudes_shift_the_clock() {
    let mut rng = Rng(0x4d41_5253);
    for _ in 0..2000 {
        let t = (rng.next() % 4_000_000_000) as i64 - 100_000_000;
        // 0 degrees is MTC to the second.
        assert_eq!(mars("Mars/0E", t), mars("Mars/Coordinated", t));
        assert_eq!(mars("Mars/0W", t), mars("Mars/Coordinated", t));
        // 15 degrees east is one Mars hour ahead: the sol's seconds are 3600 more, modulo a
        // sol, and the sol is one more when that passes midnight.
        let (sol, h, m, s) = mars("Mars/Coordinated", t);
        let (sol15, h15, m15, s15) = mars("Mars/15E", t);
        assert_eq!((m, s), (m15, s15));
        assert_eq!(h15, (h + 1) % 24);
        assert_eq!(sol15, sol + i64::from(h == 23));
        // 15 degrees west: one hour behind.
        let (solw, hw, ..) = mars("Mars/15W", t);
        assert_eq!(hw, (h + 23) % 24);
        assert_eq!(solw, sol - i64::from(h == 0));
    }
}

/// The first UTC second at which the clock shows sol `n` or later.
fn first_second_of_sol(name: &str, n: i64) -> i64 {
    let z = the(name);
    let sol = |t: i64| match local(&z, t).day {
        Day::Sol(s) => s,
        _ => panic!(),
    };
    let (mut low, mut high) = (-1_000_000_000_000i64, 1_000_000_000_000i64);
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if sol(mid) >= n {
            high = mid;
        } else {
            low = mid;
        }
    }
    high
}

#[test]
fn sols_come_every_88775_point_244_seconds() {
    let first = 54_000i64;
    // Sols never skip or go back, and a thousand sols last 88,775,244.147 seconds, found from
    // the moments a sol begins (whole seconds, so either neighbour).
    for name in ["Mars/Coordinated", "Mars/Jezero", "Mars/24.6W"] {
        let b0 = first_second_of_sol(name, first);
        let b1 = first_second_of_sol(name, first + 1);
        assert!(b1 - b0 == 88_775 || b1 - b0 == 88_776, "{name}");
        let b1000 = first_second_of_sol(name, first + 1000);
        assert!(b1000 - b0 == 88_775_244 || b1000 - b0 == 88_775_245, "{name}: {}", b1000 - b0);
        let mut last = mars(name, b0 - 200_000).0;
        for t in (b0 - 200_000..b0 + 400_000).step_by(997) {
            let sol = mars(name, t).0;
            assert!(sol == last || sol == last + 1, "{name} {t}");
            last = sol;
        }
    }
}

#[test]
fn next_minute_is_soon_and_is_a_new_minute() {
    let mut rng = Rng(0x6d69_6e75);
    let names =
        ["Mars/Coordinated", "Mars/Jezero", "Mars/24.6W", "Europe/London", "Asia/Kolkata", "UTC"];
    for name in names {
        let z = the(name);
        let is_mars = name.starts_with("Mars");
        for _ in 0..1500 {
            let t = (rng.next() % 4_000_000_000) as i64 - 100_000_000;
            let n = next_minute(&z, t);
            assert!(n > t, "{name} {t}");
            assert!(n - t <= if is_mars { 62 } else { 60 }, "{name} {t}: {}", n - t);
            let shown = |t: i64| {
                let lt = local(&z, t);
                (lt.day, lt.hour, lt.minute)
            };
            if is_mars {
                assert_ne!(shown(n), shown(t), "{name} {t}");
                assert_eq!(shown(n - 1), shown(t), "{name} {t}");
            } else {
                // The next whole local minute: second 0 (or a change of the zone before it).
                let lt = local(&z, n);
                assert!(lt.second == 0 || z.at(n - 1).0 != z.at(n).0, "{name} {t}");
            }
        }
    }
    // Earth: the clocks going back at 01:00 UTC are a change before the next whole minute
    // only if closer; a change never overshoots.
    let london = the("Europe/London");
    let change = 1_792_889_940 + 60;
    assert_eq!(next_minute(&london, change - 30), change);
    assert_eq!(next_minute(&london, i64::MAX), i64::MAX);
    assert!(next_minute(&london, i64::MIN) > i64::MIN);
}

#[test]
fn mars_names() {
    let good = [
        ("Mars/Coordinated", "Mars/Coordinated"),
        ("Mars/Jezero", "Mars/Jezero"),
        ("Mars/Gale", "Mars/Gale"),
        ("Mars/150.2E", "Mars/150.2E"),
        ("Mars/150.20E", "Mars/150.2E"),
        ("Mars/24.6W", "Mars/24.6W"),
        ("Mars/0E", "Mars/0E"),
        ("Mars/0W", "Mars/0E"),
        ("Mars/180E", "Mars/180E"),
        ("Mars/180W", "Mars/180W"),
        ("Mars/180.00W", "Mars/180W"),
        ("Mars/5.05E", "Mars/5.05E"),
        ("Mars/007E", "Mars/7E"),
        ("Mars/77.45E", "Mars/77.45E"),
    ];
    for (typed, canonical) in good {
        for z in [zone(typed), setting(typed)] {
            assert_eq!(z.map(|z| z.name()), Some(Text::new(canonical)), "{typed}");
        }
    }
    for bad in [
        "Mars/181E",
        "Mars/-5E",
        "Mars/12.345E",
        "Mars/E",
        "Mars/12",
        "Mars/",
        "Mars/180.01E",
        "Mars/12.E",
        "Mars/.5E",
        "Mars/1000E",
        "Mars/12e",
        "Mars/jezero",
        "Mars/Jezero ",
        "Mars/+5E",
        "Mars/1 2E",
        "Mars/12.5.5E",
        "Mars/12EE",
        "Mars/EW",
        "mars/12E",
    ] {
        assert!(zone(bad).is_none(), "{bad:?}");
        assert!(setting(bad).is_none(), "{bad:?}");
    }
    // Every name a zone gives for itself leads back to it.
    for w in worlds() {
        assert_eq!(clock(&w.name).unwrap().name(), w.name);
    }
    let mars: Vec<String> =
        worlds().map(|w| w.name.to_string()).filter(|n| n.starts_with("Mars/")).collect();
    let places = ["Coordinated", "Jezero", "Gale", "Meridiani", "Gusev", "Olympus_Mons"];
    assert_eq!(mars, places.map(|p| format!("Mars/{p}")));
    assert_eq!(zone("Mars"), zone("Mars/Coordinated"));
    assert!(zones().all(|z| !z.name.starts_with("Mars/")));
}

#[test]
fn mars_never_panics() {
    let mut rng = Rng(0x7061_6e69);
    let mut moments =
        std::vec![i64::MIN, i64::MIN + 1, -1, 0, 1, 1 << 45, -(1 << 45), i64::MAX - 1, i64::MAX];
    moments.extend((0..2000).map(|_| rng.next() as i64));
    for name in ["Mars/Coordinated", "Mars/180E", "Mars/180W", "Mars/Jezero"] {
        let z = the(name);
        for &t in &moments {
            let lt = local(&z, t);
            assert!(lt.hour < 24 && lt.minute < 60 && lt.second < 60);
            let n = next_minute(&z, t);
            assert!(n > t || t == i64::MAX);
            let _ = (z.at(t), z.name());
        }
    }
}

/// A second Mars clock, written from the paper with exact fractions (`tools/mars_cross.py`),
/// compared at a thousand moments from 1970 to 2100 for MTC and two longitudes.
#[test]
fn cross_check_mars_clocks() {
    let python = Command::new("python3").args(["-I", "-c", "import fractions"]).status();
    if !python.is_ok_and(|s| s.success()) {
        std::eprintln!("cross_check_mars_clocks: skipped, python3 is not available");
        return;
    }
    let mut rng = Rng(0x0004_d415_2026);
    let mut dump = String::new();
    for _ in 0..1000 {
        let t = (rng.next() % 4_102_444_800) as i64;
        for (name, lon) in [("Mars/Coordinated", 0), ("Mars/Jezero", 7745), ("Mars/24.6W", -2460)] {
            let (sol, h, m, s) = mars(name, t);
            dump.push_str(&format!("{lon} {t} {sol} {h} {m} {s}\n"));
        }
    }
    let path = std::env::temp_dir().join(format!("pbr-mars-cross-{}.txt", std::process::id()));
    fs::write(&path, dump).unwrap();
    let out = Command::new("python3")
        .arg("-I")
        .arg(repo("tools/mars_cross.py"))
        .arg(repo("data/tzdata/leap-seconds.list"))
        .arg(&path)
        .output()
        .expect("python3 runs");
    let _ = fs::remove_file(&path);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "mars_cross.py found differences:\n{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::println!("{}", text.trim());
}

// ---- Other worlds (note 0044) -----------------------------------------------------------------

#[test]
fn every_world_to_choose_is_a_clock() {
    for w in worlds() {
        let c = clock(&w.name).unwrap_or_else(|| panic!("{}", w.name));
        assert_eq!(c.name(), w.name);
        assert_eq!(c.world().unwrap().name, w.world.name);
        // Those that tell the time may be the user's own zone, and no others.
        assert_eq!(setting(&w.name).is_some(), c.tells_time(), "{}", w.name);
        // No name means both a place on Earth and another world.
        assert!(builtin().lookup(&w.name).is_none(), "{}", w.name);
        assert!(w.name.len() < TEXT_CAP && !w.name.contains(' '), "{}", w.name);
    }
    assert!(worlds().count() > 60);
    assert_eq!(worlds().filter(|w| w.beyond()).count(), 19);
    for name in ["Earth", "Earth/10E", "Sun", "Titan/Paris", "Voyager-1/3E"] {
        assert_eq!(clock(name), None, "{name}");
    }
}

#[test]
fn a_world_with_a_time_of_day_is_a_zone() {
    let t = utc_s(2026, 12, 27, 12, 0, 0);
    let titan = the("Titan/Huygens");
    let shown = local(&titan, t);
    let Day::Since2000(day) = shown.day else { panic!("{shown:?}") };
    // 26.98 years of 365.25 days, in days of 15.97.
    assert_eq!(day, 617);
    assert_eq!((&*shown.local.abbreviation, titan.tells_time()), ("LST", true));
    assert_eq!(
        titan.from_local(LocalDateTime::new(2026, 12, 8, 0, 0, 0).unwrap()),
        FromLocal::Never
    );
    // Titan's minute lasts a sixtieth of a twenty-fourth of its day: 16 of ours.
    let next = next_minute(&titan, t);
    assert!(next > t && next - t <= 17 * 60, "{}", next - t);
    assert_eq!(local(&titan, next - 1).minute, shown.minute);
    assert_ne!(local(&titan, next).minute, shown.minute);
    let far = far(&titan, t).unwrap();
    assert!(matches!(far.light, Some(Light::Seconds(s)) if (4000.0..5600.0).contains(&s)));
    assert_eq!(far.year.unwrap().count, 0);
    assert!(super::far(&the("Europe/London"), t).is_none());
}

#[test]
fn a_world_without_one_is_only_an_extra_clock() {
    let t = utc_s(2026, 12, 27, 12, 0, 0);
    for name in ["Voyager-1", "67P", "TRAPPIST-1/e", "Andromeda"] {
        assert_eq!((zone(name), setting(name)), (None, None), "{name}");
        let c = clock(name).unwrap();
        assert!(!c.tells_time());
        assert_eq!(local(&c, t).day, Day::Unknown);
        assert!(far(&c, t).unwrap().light.is_some());
        let next = next_minute(&c, t);
        assert!(next > t && next - t <= 600, "{name}");
        for t in [i64::MIN, -1, i64::MAX] {
            let _ = (local(&c, t), next_minute(&c, t), far(&c, t));
        }
    }
}
