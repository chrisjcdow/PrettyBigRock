// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! The calendar: dates from day numbers and back. Earth's calendar is the Gregorian one, which
//! has leap years (every fourth year, except centuries not divisible by 400), so the length of
//! a year and month depends on the year. A *day number* here is the count of days since
//! 1970-01-01 (the day `0`), the same count `utc_seconds` divided by 86,400 gives.
//!
//! All the arithmetic is on `i64` and the callers keep their inputs within a few million
//! years, so none of it can overflow.

/// Days from 1970-01-01 to the given date (Howard Hinnant's algorithm). `month` is 1 to 12.
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day number: year, month (1 to 12) and day of the month (1 to 31).
pub(crate) fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u8, d as u8)
}

pub(crate) fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// The number of days in a month (1 to 12) of a year.
pub(crate) fn month_length(year: i64, month: u8) -> u8 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The weekday of a day number, 0 = Sunday to 6 = Saturday (1970-01-01 was a Thursday).
pub(crate) fn weekday_of(days: i64) -> u8 {
    (days + 4).rem_euclid(7) as u8
}

/// The year that contains a day number.
pub(crate) fn year_of_days(days: i64) -> i64 {
    civil_from_days(days).0
}
