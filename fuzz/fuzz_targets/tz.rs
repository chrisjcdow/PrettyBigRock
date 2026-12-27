// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The time zone table reader (`lib/tz`): it reads a checked-in table today, but one day it
//! will read updates that came from somewhere else, so `Table::parse` must answer (an error is
//! an answer) for every byte string, and once a table is accepted every lookup in it must work
//! without panicking, overflowing or reading outside it, whatever moment is asked about.
//!
//! The input is a damaged copy of the real table when it starts with a zero byte followed by
//! edits (so the fuzzer can find small changes that keep the table valid, which random bytes
//! almost never do), and otherwise taken as a table as it is.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_tz::{FromLocal, LocalDateTime, Table};

/// Moments to ask about: the extremes, the start of 1970, the end of the table's explicit
/// changes (2037 to 2087), and some in between.
const MOMENTS: [i64; 12] = [
    i64::MIN,
    i64::MIN / 2,
    -1,
    0,
    1_000_000_000,
    2_145_916_799,
    2_145_916_800,
    4_102_444_800,
    16_725_225_600,
    1 << 45,
    i64::MAX / 2,
    i64::MAX,
];

fn exercise(table: &Table<'_>) {
    let _ = table.release();
    let _ = table.zones().count();
    for (i, name) in table.names().enumerate() {
        let Some(zone) = table.lookup(name) else { continue };
        let _ = (zone.name(), zone.info(), zone.rule_string());
        // Every name, but only some zones' moments, to keep each input fast.
        if i % 3 != 0 {
            continue;
        }
        for t in MOMENTS {
            let (_, next) = zone.at(t);
            if let Some(n) = next {
                assert!(n > t, "a next change that isn't later");
                let _ = zone.at(n);
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if let Ok(table) = Table::parse(data) {
        exercise(&table);
    }
    // The built-in table with edits: pairs of (position, byte) after a leading zero.
    if let [0, edits @ ..] = data {
        let mut copy = pbr_tz::builtin_bytes().to_vec();
        for pair in edits.as_chunks::<3>().0 {
            let at = (usize::from(pair[0]) << 8 | usize::from(pair[1])) % copy.len();
            copy[at] = pair[2];
        }
        if let Ok(table) = Table::parse(&copy) {
            exercise(&table);
        }
    }
    // Mars's clocks and `next_minute`, for any moment.
    if let Some(chunk) = data.get(..8) {
        let t = i64::from_le_bytes(chunk.try_into().unwrap_or([0; 8]));
        for name in ["Mars/Jezero", "Mars/180W", "Titan/Huygens", "Mercury", "Europe/London", "UTC"]
        {
            if let Some(zone) = pbr_tz::zone(name) {
                let _ = pbr_tz::local(&zone, t);
                assert!(pbr_tz::next_minute(&zone, t) > t || t == i64::MAX);
            }
        }
        let _ = pbr_tz::utc().at(t);
    }
    // The public functions, with moments and dates made from the input.
    if let Some(chunk) = data.get(..8) {
        let t = i64::from_le_bytes(chunk.try_into().unwrap_or([0; 8]));
        for name in ["Europe/London", "Australia/Lord_Howe", "Africa/Casablanca", "Asia/Gaza"] {
            if let Some(zone) = pbr_tz::zone(name) {
                let _ = zone.at(t);
                let _ = pbr_tz::local(&zone, t);
                let year = (t % 3000) as i32;
                let (month, day) = (1 + (t as u8 % 12), 1 + (t as u8 % 28));
                let wanted = LocalDateTime::new(year, month, day, 12, 0, 0);
                if let Some(FromLocal::Two(a, b)) = wanted.map(|d| zone.from_local(d)) {
                    assert!(a < b, "two moments in the wrong order");
                }
            }
        }
    }
});
