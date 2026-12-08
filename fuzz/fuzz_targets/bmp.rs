// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Bitmap pictures (`lib/bmp`): the files a person drops into the file manager or the paint
//! program. A picture is a file someone else made, with a width and height written in it
//! that the reader must not believe without checking: a huge size with a tiny file is the
//! classic attack, and the sizes multiplied can overflow.
//!
//! `decode` must answer for every file, and a picture it accepts must have exactly
//! `width * height` pixels, not more than `MAX_PIXELS`; and written again by `encode` it must
//! read back as the same picture (a "round trip").

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_bmp::{MAX_PIXELS, decode, encode};

fuzz_target!(|data: &[u8]| {
    let Ok(picture) = decode(data) else { return };
    let (w, h) = (u64::from(picture.width()), u64::from(picture.height()));
    assert!(w > 0 && h > 0, "an empty picture");
    assert!(w * h <= MAX_PIXELS, "a picture over the limit");
    assert_eq!(picture.pixels().len() as u64, w * h, "pixels don't match the size");
    let again = decode(&encode(&picture)).expect("a picture that was written reads back");
    assert_eq!(picture, again);
});
