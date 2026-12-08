// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The screenshot tool's own work (docs/design/0040-pictures-screenshots-wallpapers.md,
//! section 4), on the host where it can be tested: what the file is called, and the PNG.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// The file's name for a screenshot taken at `stamp` ("2026-12-08 08.52.36", local time, as the
/// desktop gives it): `Screenshot 2026-12-08 08.52.36.png`, or with ` (2)`, ` (3)`… if `taken`
/// says that name is in use (two in one second). `None` after 99 tries.
pub fn file_name(stamp: &str, taken: impl Fn(&str) -> bool) -> Option<String> {
    (1..=99)
        .map(|n| match n {
            1 => format!("Screenshot {stamp}.png"),
            n => format!("Screenshot {stamp} ({n}).png"),
        })
        .find(|name| !taken(name))
}

/// Whether `stamp` is what the desktop sends: digits, `-`, `.` and one space, 19 characters.
pub fn good_stamp(stamp: &str) -> bool {
    stamp.len() == 19
        && stamp.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b' ',
            13 | 16 => b == b'.',
            _ => b.is_ascii_digit(),
        })
}

/// The PNG of a captured picture: `width` x `height` pixels as the display server gives them
/// (0x00RRGGBB, the top byte unused), saved as RGB (a screen has no transparency). The pixels
/// are taken, and marked opaque in place, so no second copy of a large desktop is made.
pub fn png(width: u32, height: u32, mut pixels: Vec<u32>) -> Option<Vec<u8>> {
    for p in pixels.iter_mut() {
        *p |= 0xFF00_0000;
    }
    let picture = pbr_png::Picture::new(width, height, pixels)?;
    Some(pbr_png::encode_rgb(&picture))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_by_time_and_never_over_another() {
        let stamp = "2026-12-08 08.52.36";
        assert!(good_stamp(stamp));
        assert_eq!(file_name(stamp, |_| false).unwrap(), "Screenshot 2026-12-08 08.52.36.png");
        let taken = |n: &str| n == "Screenshot 2026-12-08 08.52.36.png";
        assert_eq!(file_name(stamp, taken).unwrap(), "Screenshot 2026-12-08 08.52.36 (2).png");
        assert_eq!(file_name(stamp, |_| true), None);
        for bad in ["", "2026-12-08 08:52:36", "../../etc/passwd x", "2026-12-08 08.52.3x"] {
            assert!(!good_stamp(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_png_reads_back_as_the_screen() {
        let pixels: Vec<u32> =
            (0..64 * 48u32).map(|i| i.wrapping_mul(2_654_435_761) & 0x00FF_FFFF).collect();
        let file = png(64, 48, pixels.clone()).unwrap();
        let back = pbr_png::decode(&file, 1 << 20).unwrap();
        let got: Vec<u32> = back.pixels().iter().map(|p| p & 0x00FF_FFFF).collect();
        assert_eq!(got, pixels);
        assert!(png(0, 0, Vec::new()).is_none());
    }
}
