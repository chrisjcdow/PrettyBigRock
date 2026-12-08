// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Keyboard layout files (`lib/keymap`): text that says which character each key types. A
//! person can add their own layout file, so the parser must give a layout or an error for
//! any bytes, and a layout it accepts must answer for every key under every combination of
//! modifiers (Shift, AltGr, Caps Lock, Num Lock), and for dead keys (an accent typed first,
//! which joins the next letter), without crashing.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_keymap::{Composer, Layout, Mods, Typed, parse};

fuzz_target!(|data: &[u8]| {
    let Ok(layout) = parse(data) else { return };
    exercise(&layout);
});

/// Types every key code under every modifier combination, through one composer so dead keys
/// are joined to the characters that follow.
fn exercise(layout: &Layout) {
    let _ = layout.title();
    let _ = layout.has_altgr();
    let mut composer = Composer::new();
    for code in 0..=300u16 {
        for bits in 0..16u8 {
            let mods = Mods {
                shift: bits & 1 != 0,
                altgr: bits & 2 != 0,
                caps_lock: bits & 4 != 0,
                num_lock: bits & 8 != 0,
            };
            let typed = layout.key(code, mods);
            if let Typed::Dead(d) = typed {
                let _ = layout.accent(d);
                let _ = layout.combine(d, 'a');
            }
            let _ = composer.feed(layout, typed);
        }
        composer.reset();
    }
}
