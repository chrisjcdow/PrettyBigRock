// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The catalogue of worlds (`lib/worlds-compiler`) and the names of clocks (`lib/worlds`).
//!
//! The catalogue is our own checked-in text, but its reader is a parser like any other: every
//! text must get an answer, an error being one. What it accepts must compile to the same bytes
//! twice. The same input is also taken as a clock's name, which people do type: a name that is
//! understood must be written back as one that means the same.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_worlds::{Moment, Spot};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    if let Ok(worlds) = pbr_worlds_compiler::parse(text)
        && let Ok(table) = pbr_worlds_compiler::compile(&worlds)
    {
        assert_eq!(pbr_worlds_compiler::compile(&worlds).as_ref(), Ok(&table));
    }
    let (name, seconds) = text.split_once(' ').unwrap_or((text, "0"));
    if let Some(spot) = Spot::parse(name) {
        assert_eq!(Spot::parse(&spot.to_string()), Some(spot));
        let seconds = seconds.parse().unwrap_or(0);
        let _ = (spot.time(Moment::from_seconds(seconds)), spot.next_change(seconds));
        let _ = spot.world.light(Moment::from_seconds(seconds));
    }
});
