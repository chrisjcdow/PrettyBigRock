// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The text shell's line reader (`lib/shell`). What a person types at the prompt is the one
//! thing the shell can't control, and a script or a paste can make it anything: `parse_line`
//! (split the line into words, then read them as a command) and `parse_offset` (a time-zone
//! offset like `+5:30`) must give an answer or an error for every text, never crash. A
//! programme's command line is text, so inputs that aren't UTF-8 are skipped, as the shell
//! itself only ever receives characters.
//!
//! The first byte picks the reader, as in `usb_descriptors.rs`.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_shell::clock::parse_offset;

fuzz_target!(|data: &[u8]| {
    let Some((&which, rest)) = data.split_first() else { return };
    let Ok(text) = core::str::from_utf8(rest) else { return };
    if which & 1 == 0 {
        let _ = pbr_shell::parse_line(text);
        let _ = pbr_shell::words::split(text);
    } else if let Ok(minutes) = parse_offset(text) {
        // The shell promises offsets from -12 hours to +14, the real range of time zones.
        assert!((-12 * 60..=14 * 60).contains(&minutes), "an offset out of range: {minutes}");
    }
});
