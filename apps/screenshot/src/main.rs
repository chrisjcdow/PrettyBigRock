// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The screenshot tool as a program (docs/design/0040-pictures-screenshots-wallpapers.md,
//! section 4). The desktop starts it when Print Screen is pressed, with what to take (`desktop`
//! or `window`) and the local time ("2026-12-08 08.52.36"). It asks the display server for the
//! picture (which only this app may, once for each press), saves it as a PNG in Pictures, and
//! ends.

#![cfg_attr(target_os = "prettybigrock", no_std, no_main)]

#[cfg(not(target_os = "prettybigrock"))]
fn main() {}

#[cfg(target_os = "prettybigrock")]
mod program {
    extern crate alloc;

    use alloc::format;
    use alloc::string::String;
    use pbr_files::{Files, READ_WRITE};
    use pbr_window::Connection;

    granite::main!(main);

    macro_rules! say {
        ($($arg:tt)*) => {
            granite::info!("screenshot: {}", format_args!($($arg)*))
        };
    }

    /// Where screenshots go: the user's Pictures, the only place this app may write.
    const PICTURES: &str = "/Home/Pictures";

    fn main(mut start: granite::Start) -> i32 {
        let args = String::from(start.args());
        let (kind, stamp) = args.trim().split_once(' ').unwrap_or(("", ""));
        let window = match kind {
            "desktop" => false,
            "window" => true,
            _ => {
                granite::error!(
                    "screenshot: started with {args:?}, not `desktop` or `window` and a time"
                );
                return 2;
            }
        };
        if !pbr_screenshot::good_stamp(stamp) {
            granite::error!("screenshot: the time {stamp:?} isn't one the desktop sends");
            return 2;
        }
        let files = Files::from_start(&mut start);
        let conn = match Connection::from_start(&mut start) {
            Ok(c) => c,
            Err(e) => {
                granite::error!("screenshot: can't reach the display server: {e:?}");
                return 3;
            }
        };
        let (width, height, pixels) = match conn.capture(window) {
            Ok(p) => p,
            Err(e) => {
                granite::warn!("screenshot: the display server refused the picture: {e:?}");
                return 4;
            }
        };
        let Some(png) = pbr_screenshot::png(width, height, pixels) else {
            granite::error!("screenshot: a {width}x{height} picture can't be a PNG");
            return 5;
        };
        let taken = |name: &str| files.info(&format!("{PICTURES}/{name}")).is_ok();
        let Some(name) = pbr_screenshot::file_name(stamp, taken) else {
            granite::error!("screenshot: too many screenshots in one second");
            return 6;
        };
        let path = format!("{PICTURES}/{name}");
        let saved = files.create(&path, false, READ_WRITE).and_then(|f| f.overwrite(&png));
        match saved {
            Ok(_) => {
                say!("saved {path} ({width}x{height}, {} bytes)", png.len());
                0
            }
            Err(e) => {
                granite::error!("screenshot: couldn't save {path}: {}", pbr_files::describe(e));
                7
            }
        }
    }
}
