// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The text shell's line reader (`lib/shell`). What a person types at the prompt is the one
//! thing the shell can't control, and a script or a paste can make it anything: `parse_line`
//! (split the line into words, then read them as a command), and what `date ZONE` and
//! `zones TEXT` do with the text typed (a zone's name or a fixed offset such as `+05:30`, read
//! by `pbr_tz::setting`; a search of the places), must give an answer or an error for every
//! text, never crash. A
//! programme's command line is text, so inputs that aren't UTF-8 are skipped, as the shell
//! itself only ever receives characters.
//!
//! The first byte picks the reader, as in `usb_descriptors.rs`.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_shell::clock::{date_line, date_text, zones_text};

fuzz_target!(|data: &[u8]| {
    let Some((&which, rest)) = data.split_first() else { return };
    let Ok(text) = core::str::from_utf8(rest) else { return };
    if which & 1 == 0 {
        let _ = pbr_shell::parse_line(text);
        let _ = pbr_shell::words::split(text);
    } else {
        let _ = zones_text(text);
        // Any moment: the first eight bytes, if there are that many, as seconds since 1970.
        let seconds =
            rest.get(..8).map_or(0, |b| i64::from_le_bytes(b.try_into().unwrap_or([0; 8])));
        let _ = date_text(Some(text), Some(text), seconds);
        if let Some(zone) = pbr_tz::setting(text) {
            // A fixed offset the shell accepts is within the real range of time zones.
            if text.starts_with(['+', '-']) {
                let off = i64::from(zone.at(seconds).0.offset_seconds);
                assert!((-12 * 3600..=14 * 3600).contains(&off), "an offset out of range: {off}");
            }
            let _ = date_line(&zone, seconds);
        }
    }
});
