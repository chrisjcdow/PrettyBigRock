// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The text files `lib/manifest` reads: apps' manifests, rules, users and settings. They come
//! from the start-up archive or from a disk someone else may have written, so none may crash
//! the reader. The first byte chooses which reader gets the rest.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_manifest::{app, rules, settings, users};

fuzz_target!(|data: &[u8]| {
    let Some((&which, text)) = data.split_first() else { return };
    match which % 4 {
        0 => {
            let _ = app::App::parse(text);
        }
        1 => {
            let _ = rules::Rules::parse(text);
        }
        2 => {
            let _ = users::parse(text);
        }
        _ => {
            // Settings are also written back: what was read, written and read again must be
            // the same settings.
            if let Ok(s) = settings::Settings::parse(text) {
                let written = s.to_text();
                let again = settings::Settings::parse(written.as_bytes())
                    .expect("written settings read back");
                assert_eq!(s.pairs().collect::<Vec<_>>(), again.pairs().collect::<Vec<_>>());
            }
        }
    }
});
