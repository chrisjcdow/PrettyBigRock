// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Leap seconds, made by `cargo xtask tzdata` from `data/tzdata/leap-seconds.list`.
//! Do not edit by hand: a test fails if this is not what the source compiles to.

/// Each leap second: the POSIX second count (since 1970 UTC) from which TAI - UTC is the
/// second number, in seconds.
pub(crate) static LEAPS: [(i64, i32); 28] = [
    (63072000, 10),
    (78796800, 11),
    (94694400, 12),
    (126230400, 13),
    (157766400, 14),
    (189302400, 15),
    (220924800, 16),
    (252460800, 17),
    (283996800, 18),
    (315532800, 19),
    (362793600, 20),
    (394329600, 21),
    (425865600, 22),
    (489024000, 23),
    (567993600, 24),
    (631152000, 25),
    (662688000, 26),
    (709948800, 27),
    (741484800, 28),
    (773020800, 29),
    (820454400, 30),
    (867715200, 31),
    (915148800, 32),
    (1136073600, 33),
    (1230768000, 34),
    (1341100800, 35),
    (1435708800, 36),
    (1483228800, 37),
];

/// When the list expires (a POSIX second count): after it no later leap second is known.
pub(crate) const LEAP_LIST_EXPIRES: i64 = 1814140800;
