// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Writing to the kernel log, with [`println!`](crate::println) and the levelled
//! [`error!`](crate::error), [`warn!`](crate::warn), [`info!`](crate::info) and
//! [`debug!`](crate::debug). A program can only do this if it was given the kernel log
//! capability (start-up role 3).
//!
//! Every line is a **record** in the log (docs/design/0032-the-log-kept-on-disk.md): the kernel
//! stamps it with the program's name, the time and its **level**, and keeps the newest records
//! for the users service to save to disk. `println!` is `info!`. Debug records are kept only
//! when the machine was started with `log=debug`, so they cost nothing otherwise.

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicU32, Ordering};

pub use pbr_logring::Level;

/// The rights a program's log capability is given: writing, but neither taking the screen
/// (`CONTROL`, the display driver's) nor reading what everyone writes (`READ`, the users
/// service's alone; note 0032, section 1).
pub const WRITE_ONLY: u32 =
    crate::sys::rights::ALL & !(crate::sys::rights::CONTROL | crate::sys::rights::READ);

static LOG: AtomicU32 = AtomicU32::new(0);

/// Uses `handle` for the kernel log from now on.
pub fn set(handle: u32) {
    LOG.store(handle, Ordering::Relaxed);
}

/// The kernel log handle, or 0 if there isn't one.
pub fn handle() -> u32 {
    LOG.load(Ordering::Relaxed)
}

/// Writes one line at info (at most 1024 bytes are kept).
pub fn write_line(args: fmt::Arguments<'_>) {
    write_at(Level::Info, args);
}

/// Writes one line at `level` (at most 1024 bytes are kept).
pub fn write_at(level: Level, args: fmt::Arguments<'_>) {
    let h = LOG.load(Ordering::Relaxed);
    if h == 0 {
        return;
    }
    let mut line = Line { buf: [0; 1024], len: 0 };
    let _ = line.write_fmt(args);
    let text = core::str::from_utf8(&line.buf[..line.len]).unwrap_or("(unprintable)");
    let _ = crate::sys::log_write(h, level as u64, text);
}

struct Line {
    buf: [u8; 1024],
    len: usize,
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            let mut b = [0; 4];
            let e = c.encode_utf8(&mut b);
            if self.len + e.len() > self.buf.len() {
                return Ok(());
            }
            self.buf[self.len..self.len + e.len()].copy_from_slice(e.as_bytes());
            self.len += e.len();
        }
        Ok(())
    }
}

/// Writes a line to the kernel log, like `std::println!`: an info record.
#[macro_export]
macro_rules! println {
    ($($arg:tt)*) => { $crate::log::write_line(format_args!($($arg)*)) };
}

/// Writes an error record: something went wrong that wasn't dealt with.
#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => { $crate::log::write_at($crate::log::Level::Error, format_args!($($arg)*)) };
}

/// Writes a warning record: something went wrong, and was dealt with.
#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => {
        $crate::log::write_at($crate::log::Level::Warning, format_args!($($arg)*))
    };
}

/// Writes an info record: ordinary news (the same as `println!`).
#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => { $crate::log::write_at($crate::log::Level::Info, format_args!($($arg)*)) };
}

/// Writes a debug record: detail for finding a fault, kept only with `log=debug`.
#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => { $crate::log::write_at($crate::log::Level::Debug, format_args!($($arg)*)) };
}
