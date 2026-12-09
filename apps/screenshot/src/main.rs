// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The screenshot tool as a program (docs/design/0040-pictures-screenshots-wallpapers.md,
//! section 4). The desktop starts it when Print Screen is pressed, with what to take (`desktop`
//! or `window`) and the local time ("2026-12-08 08.52.36"). It asks the display server for the
//! picture (which only this app may, once for each press), saves it as a PNG in Pictures, then
//! shows a small note for 5 seconds (`pbr_screenshot::Note`): "Screenshot saved to Pictures"
//! with **Open**, or why it couldn't be saved. The note appears after the picture was taken, so
//! it is never in it. **Open** hands the file to Paint through the sandbox manager, the way
//! Files opens a file in another app, and the tool ends.
//!
//! Lines for the desktop boot's runner: `screenshot: saved PATH (WxH, N bytes)`, `screenshot:
//! note TEXT` when the note opens, and `screenshot: opened PATH`, `note closed` or `note timed
//! out` when it ends.

#![cfg_attr(target_os = "prettybigrock", no_std, no_main)]

#[cfg(not(target_os = "prettybigrock"))]
fn main() {}

#[cfg(target_os = "prettybigrock")]
mod program {
    extern crate alloc;

    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;
    use granite::endpoint::Endpoint;
    use pbr_files::{Error, FileError, Files, READ, READ_WRITE};
    use pbr_interfaces::pbr_sandbox as sandbox;
    use pbr_sandstone::Runtime;
    use pbr_screenshot::{Handoff, Note, Outcome};
    use pbr_window::Connection;

    granite::main!(main);

    macro_rules! say {
        ($($arg:tt)*) => {
            granite::info!("screenshot: {}", format_args!($($arg)*))
        };
    }

    /// Where screenshots go: the user's Pictures, the only place this app may write.
    const PICTURES: &str = "/Home/Pictures";
    /// The role the sandbox manager gives a `pbr.sandbox` capability under (as Files has it).
    const ROLE_SANDBOX: u32 = 1000;
    /// How long to wait for the sandbox manager, in milliseconds.
    const SERVICE_TIMEOUT_MS: u64 = 5000;

    /// Opens the saved picture in an app, through the sandbox manager.
    struct Opener {
        files: Files,
        sandbox: Option<sandbox::Client>,
    }

    impl Handoff for Opener {
        /// Finds the app that opens PNGs (Paint if there is one), and starts it with the file
        /// as Files does (note 0025, section 3): this tool opens the file, and hands the sandbox
        /// manager that capability with `choose`, so the app gets that one file and never more
        /// than this tool holds. The sandbox manager lets this tool start only an app that
        /// opens files, with that one file chosen and its path as the only argument.
        fn open(&mut self, path: &str) -> Result<(), String> {
            let sandbox = self.sandbox.as_ref().ok_or("it wasn't given the sandbox manager")?;
            let list: Vec<(String, Vec<String>)> = sandbox
                .kinds()
                .map_err(|e| format!("{e}"))?
                .into_iter()
                .map(|o| (o.app, o.opens))
                .collect();
            let app = pbr_screenshot::pick_opener(&list).ok_or("no app opens PNG pictures")?;
            let file = match self.files.open(path, READ_WRITE) {
                Err(Error::File(FileError::NoRight | FileError::ReadOnly)) => {
                    self.files.open(path, READ)
                }
                other => other,
            }
            .map_err(pbr_files::describe)?;
            let launch = sandbox.prepare(app, path).map_err(|e| format!("{e}"))?;
            // Our copy of the capability goes with the call: `into_handle` gives it up.
            let node = Endpoint(file.into_handle());
            match sandbox.choose(launch, path, node).and_then(|()| sandbox.start(launch)) {
                Ok(_) => {
                    say!("opened {path} with {app}");
                    Ok(())
                }
                Err(e) => {
                    // A launch left prepared would hold one of this app's few places for them.
                    let _ = sandbox.cancel(launch);
                    Err(format!("{e}"))
                }
            }
        }
    }

    /// Takes the picture and saves it: the path it was saved as, or why not. Everything big
    /// (the captured pixels, then the PNG) is freed when this returns, before the note's window
    /// opens. (The budget is still held while the note is up: a program's budget is fixed.)
    fn save(
        conn: &mut Connection,
        files: &Files,
        window: bool,
        stamp: &str,
    ) -> Result<String, String> {
        let (width, height, pixels) = conn.capture(window).map_err(|e| {
            granite::warn!("screenshot: the display server refused the picture: {e:?}");
            String::from("the display server refused the picture.")
        })?;
        let Some(png) = pbr_screenshot::png(width, height, pixels) else {
            granite::error!("screenshot: a {width}x{height} picture can't be a PNG");
            return Err(String::from("the picture can't be made into a PNG."));
        };
        let taken = |name: &str| files.info(&format!("{PICTURES}/{name}")).is_ok();
        let Some(name) = pbr_screenshot::file_name(stamp, taken) else {
            granite::error!("screenshot: too many screenshots in one second");
            return Err(String::from("there are too many screenshots in one second."));
        };
        let path = format!("{PICTURES}/{name}");
        let saved = files.create(&path, false, READ_WRITE).and_then(|f| f.overwrite(&png));
        match saved {
            Ok(_) => {
                say!("saved {path} ({width}x{height}, {} bytes)", png.len());
                Ok(path)
            }
            Err(e) => {
                let why = pbr_files::describe(e);
                granite::error!("screenshot: couldn't save {path}: {why}");
                Err(format!("{why}."))
            }
        }
    }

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
        let mut sandbox = start.take(ROLE_SANDBOX).map(|h| sandbox::Client::new(Endpoint(h)));
        if let Some(c) = &mut sandbox {
            c.set_timeout_ms(SERVICE_TIMEOUT_MS);
        }
        let mut conn = match Connection::from_start(&mut start) {
            Ok(c) => c,
            Err(e) => {
                granite::error!("screenshot: can't reach the display server: {e:?}");
                return 3;
            }
        };
        let result = save(&mut conn, &files, window, stamp);
        let code = if result.is_ok() { 0 } else { 4 };
        let outcome = match result {
            Ok(path) => Outcome::Saved(path),
            Err(why) => Outcome::Failed(why),
        };
        let mut rt =
            Runtime::new(Note::new(outcome, Opener { files, sandbox }), pbr_screenshot::settings());
        if !rt.open(&mut conn) {
            say!("the display server refused the window");
            return 5;
        }
        for line in rt.app_mut().take_log() {
            say!("{line}");
        }
        conn.run(|c, event| {
            let go = rt.handle(&mut *c, event);
            for line in rt.app_mut().take_log() {
                say!("{line}");
            }
            go
        });
        code
    }
}
