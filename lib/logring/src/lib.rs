// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The log's records (docs/design/0032-the-log-kept-on-disk.md): how the kernel keeps them,
//! how a program's text becomes records, each program's fair share, and how a record is
//! written to a log file. Kept out of the kernel and the users service so that every case is
//! tested on the host.
//!
//! A **record** is one entry in the log: a sequence number, the time since start, who wrote it,
//! how important it is (its [`Level`]) and one line of text. The kernel keeps the newest ones
//! in a **ring buffer**, a fixed piece of memory written round and round, where a new record
//! pushes out the oldest once it is full: keeping the log can never use more memory than that.
//!
//! `#![no_std]` (except in tests) means this uses only Rust's `core`: the kernel has no
//! operating system under it to provide more. `const N: usize` makes the ring's size part of
//! its type, so the kernel's can be a plain static array with no allocation.

#![cfg_attr(not(test), no_std)]

use core::fmt::{self, Write};

/// How important a record is (note 0032, section 2). The numbers are `log_write`'s fourth
/// argument: 0, which programs before interface 1.5 pass, is info.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Ordinary news.
    Info = 0,
    /// Detail for finding a fault, kept only with `log=debug`.
    Debug = 1,
    /// Something went wrong, and was dealt with.
    Warning = 2,
    /// Something went wrong that wasn't.
    Error = 3,
}

impl Level {
    /// The level numbered `n`, if it is one.
    pub fn from_number(n: u64) -> Option<Level> {
        match n {
            0 => Some(Level::Info),
            1 => Some(Level::Debug),
            2 => Some(Level::Warning),
            3 => Some(Level::Error),
            _ => None,
        }
    }

    /// Its name, as log files write it.
    pub fn name(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Debug => "debug",
            Level::Warning => "warning",
            Level::Error => "error",
        }
    }
}

/// The longest writer's name kept (longer ones are cut at a character boundary).
pub const MAX_NAME: usize = 32;
/// The longest line of text in one record (a program's `log_write` is at most this).
pub const MAX_TEXT: usize = 1024;
/// The size of a record's fixed header, as the kernel keeps it and `log_read` copies it out:
/// sequence number (8 bytes), nanoseconds since start (8), process number (4), level (1),
/// the name's length (1), the text's length (2), all little-endian; then the name and the
/// text.
pub const HEADER: usize = 24;

/// One record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record<'a> {
    /// Its sequence number: 0 for the first record of a start.
    pub seq: u64,
    /// Nanoseconds since start.
    pub up_ns: u64,
    /// The writer's process number (0 for the kernel).
    pub process: u32,
    /// How important it is.
    pub level: Level,
    /// The writer's name (`kernel` for the kernel).
    pub name: &'a str,
    /// One line of text.
    pub text: &'a str,
}

/// `s` cut to at most `max` bytes, at a character boundary.
fn clip(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

impl Record<'_> {
    /// How many bytes it takes, header and all.
    pub fn size(&self) -> usize {
        HEADER + clip(self.name, MAX_NAME).len() + clip(self.text, MAX_TEXT).len()
    }

    /// Writes it into `out` (which must be at least [`Record::size`] long), and answers how
    /// many bytes that was.
    fn encode(&self, out: &mut [u8]) -> usize {
        let (name, text) = (clip(self.name, MAX_NAME), clip(self.text, MAX_TEXT));
        out[0..8].copy_from_slice(&self.seq.to_le_bytes());
        out[8..16].copy_from_slice(&self.up_ns.to_le_bytes());
        out[16..20].copy_from_slice(&self.process.to_le_bytes());
        out[20] = self.level as u8;
        out[21] = name.len() as u8;
        out[22..24].copy_from_slice(&(text.len() as u16).to_le_bytes());
        out[HEADER..HEADER + name.len()].copy_from_slice(name.as_bytes());
        let t = HEADER + name.len();
        out[t..t + text.len()].copy_from_slice(text.as_bytes());
        t + text.len()
    }
}

/// The records in `buf`, as [`Ring::read`] (and `log_read`) copied them. Stops at the first
/// that isn't whole or well formed.
pub fn records(buf: &[u8]) -> impl Iterator<Item = Record<'_>> {
    let mut at = 0;
    core::iter::from_fn(move || {
        let h = buf.get(at..at + HEADER)?;
        let u64_at = |i: usize| u64::from_le_bytes(h[i..i + 8].try_into().unwrap_or([0; 8]));
        let level = Level::from_number(u64::from(h[20]))?;
        let (name_len, text_len) =
            (usize::from(h[21]), usize::from(u16::from_le_bytes([h[22], h[23]])));
        let name = buf.get(at + HEADER..at + HEADER + name_len)?;
        let t = at + HEADER + name_len;
        let text = buf.get(t..t + text_len)?;
        let r = Record {
            seq: u64_at(0),
            up_ns: u64_at(8),
            process: u32::from_le_bytes(h[16..20].try_into().unwrap_or([0; 4])),
            level,
            name: core::str::from_utf8(name).ok()?,
            text: core::str::from_utf8(text).ok()?,
        };
        at = t + text_len;
        Some(r)
    })
}

/// The newest records that fit in `N` bytes.
pub struct Ring<const N: usize> {
    bytes: [u8; N],
    /// Byte positions (counted from 0 at start, like sequence numbers never reused) of the
    /// oldest record held and of the end: the ring holds `head..tail`.
    head: u64,
    tail: u64,
    /// The sequence numbers of the oldest record held and of the next to be written.
    first: u64,
    next: u64,
}

/// What [`Ring::read`] copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Read {
    /// How many bytes were copied (whole records only).
    pub copied: usize,
    /// The sequence number to read from next time.
    pub next: u64,
    /// How many of the records asked for had already been pushed out (0 if none).
    pub lost: u64,
}

impl<const N: usize> Ring<N> {
    /// An empty ring.
    pub const fn new() -> Ring<N> {
        Ring { bytes: [0; N], head: 0, tail: 0, first: 0, next: 0 }
    }

    /// The sequence number of the oldest record held.
    pub fn first(&self) -> u64 {
        self.first
    }

    /// The sequence number the next record will have.
    pub fn next(&self) -> u64 {
        self.next
    }

    fn byte(&self, at: u64) -> u8 {
        self.bytes[(at % N as u64) as usize]
    }

    /// The size of the record starting at byte position `at`.
    fn size_at(&self, at: u64) -> u64 {
        let name = u64::from(self.byte(at + 21));
        let text = u64::from(u16::from_le_bytes([self.byte(at + 22), self.byte(at + 23)]));
        HEADER as u64 + name + text
    }

    /// Adds a record with the next sequence number, pushing out the oldest as needed, and
    /// answers that number. (`seq` in `r` is ignored.)
    pub fn push(&mut self, r: Record<'_>) -> u64 {
        let seq = self.next;
        let mut buf = [0u8; HEADER + MAX_NAME + MAX_TEXT];
        let len = Record { seq, ..r }.encode(&mut buf) as u64;
        if len > N as u64 {
            return seq; // can't happen with the kernel's size; counted as written and lost
        }
        while self.tail + len - self.head > N as u64 {
            self.head += self.size_at(self.head);
            self.first += 1;
        }
        for (i, &b) in buf[..len as usize].iter().enumerate() {
            self.bytes[((self.tail + i as u64) % N as u64) as usize] = b;
        }
        self.tail += len;
        self.next += 1;
        seq
    }

    /// Copies whole records, oldest first, from sequence number `from` into `out`, as many as
    /// fit. If `from` has already been pushed out, it starts at the oldest held and says how
    /// many were lost; a number not yet written copies nothing.
    pub fn read(&self, from: u64, out: &mut [u8]) -> Read {
        let start = from.max(self.first).min(self.next);
        let lost = start - from.min(start);
        // Find the record numbered `start` by walking from the oldest.
        let mut at = self.head;
        for _ in self.first..start {
            at += self.size_at(at);
        }
        let (mut seq, mut copied) = (start, 0usize);
        while seq < self.next {
            let size = self.size_at(at) as usize;
            if copied + size > out.len() {
                break;
            }
            for (i, o) in out[copied..copied + size].iter_mut().enumerate() {
                *o = self.byte(at + i as u64);
            }
            copied += size;
            at += size as u64;
            seq += 1;
        }
        Read { copied, next: seq, lost }
    }
}

impl<const N: usize> Default for Ring<N> {
    fn default() -> Ring<N> {
        Ring::new()
    }
}

/// The lines a program's text makes (note 0032, section 4): split at each newline (a final
/// newline doesn't make an empty line after it), with every other control character but a tab
/// replaced by `?`, so that no line can pretend to come from another program and no escape
/// sequence reaches a terminal reading the serial port. Each line is passed to `line`.
pub fn lines(text: &str, mut line: impl FnMut(&str)) {
    let text = text.strip_suffix('\n').unwrap_or(text);
    for piece in text.split('\n') {
        if piece.chars().any(|c| c.is_control() && c != '\t') {
            let mut clean = [0u8; MAX_TEXT];
            let mut len = 0;
            for c in piece.chars() {
                let c = if c.is_control() && c != '\t' { '?' } else { c };
                let mut buf = [0u8; 4];
                let s = c.encode_utf8(&mut buf);
                if len + s.len() > clean.len() {
                    break;
                }
                clean[len..len + s.len()].copy_from_slice(s.as_bytes());
                len += s.len();
            }
            // Only whole characters were copied, so this is always UTF-8.
            line(core::str::from_utf8(&clean[..len]).unwrap_or(""));
        } else {
            line(piece);
        }
    }
}

/// How many records a process may have kept at once, and how many more it earns a second
/// (note 0032, section 3).
pub const BUDGET_BURST: u64 = 2000;
/// See [`BUDGET_BURST`].
pub const BUDGET_PER_SECOND: u64 = 200;

/// One process's fair share of the ring: a "token bucket", which holds up to
/// [`BUDGET_BURST`] records' worth and refills at [`BUDGET_PER_SECOND`]; each record kept
/// takes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// Records' worth left, in thousandths (so that refilling by the millisecond is exact).
    left: u64,
    /// When it was last refilled (nanoseconds since start).
    at: u64,
    /// Records not kept since the last that was.
    dropped: u64,
}

/// What [`Budget::take`] decided for a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Take {
    /// Keep it.
    Keep,
    /// Keep it, after a record saying that this many weren't kept.
    KeepAfterDropping(u64),
    /// Don't keep it.
    Drop,
}

impl Budget {
    /// A full budget, at `now` (nanoseconds since start).
    pub const fn new(now: u64) -> Budget {
        Budget { left: BUDGET_BURST * 1000, at: now, dropped: 0 }
    }

    /// Whether a record written at `now` is kept.
    pub fn take(&mut self, now: u64) -> Take {
        let ms = now.saturating_sub(self.at) / 1_000_000;
        self.left = (self.left + ms * BUDGET_PER_SECOND).min(BUDGET_BURST * 1000);
        self.at += ms * 1_000_000;
        if self.left < 1000 {
            self.dropped += 1;
            return Take::Drop;
        }
        self.left -= 1000;
        match core::mem::take(&mut self.dropped) {
            0 => Take::Keep,
            n => Take::KeepAfterDropping(n),
        }
    }
}

/// A JSON string, with JSON's escapes.
struct Json<'a>(&'a str);

impl fmt::Display for Json<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_char('"')?;
        for c in self.0.chars() {
            match c {
                '"' => f.write_str("\\\"")?,
                '\\' => f.write_str("\\\\")?,
                '\n' => f.write_str("\\n")?,
                '\r' => f.write_str("\\r")?,
                '\t' => f.write_str("\\t")?,
                c if (c as u32) < 0x20 || c == '\u{7f}' => write!(f, "\\u{:04x}", c as u32)?,
                c => f.write_char(c)?,
            }
        }
        f.write_char('"')
    }
}

/// A wall-clock time, nanoseconds since 1970 (UTC), as ISO 8601 with milliseconds:
/// `2026-12-04T09:41:03.456Z`.
pub struct Utc(pub u64);

impl fmt::Display for Utc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let secs = self.0 / 1_000_000_000;
        let ms = (self.0 / 1_000_000) % 1000;
        let (days, rest) = (secs / 86_400, secs % 86_400);
        // Days since 1970 to a date: Howard Hinnant's `civil_from_days`, which counts in
        // 400-year eras starting in March so leap days come last.
        let z = days as i64 + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + i64::from(m <= 2);
        write!(
            f,
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z",
            rest / 3600,
            rest / 60 % 60,
            rest % 60
        )
    }
}

/// The first line of a log file (note 0032, section 6), without its newline.
pub fn json_header(out: &mut impl Write, start: u32, kernel: &str, wall_ns: u64) -> fmt::Result {
    write!(
        out,
        "{{\"format\":\"pbr-log\",\"version\":1,\"start\":{start},\"kernel\":{},\"time\":\"{}\"}}",
        Json(kernel),
        Utc(wall_ns)
    )
}

/// A record as a line of a log file, without its newline. `start_wall_ns` is the wall-clock
/// time the start began (nanoseconds since 1970, UTC), or 0 if not known (then no `time`).
pub fn json_record(out: &mut impl Write, r: &Record<'_>, start_wall_ns: u64) -> fmt::Result {
    write!(
        out,
        "{{\"seq\":{},\"up\":{}.{:06}",
        r.seq,
        r.up_ns / 1_000_000_000,
        r.up_ns / 1000 % 1_000_000
    )?;
    if start_wall_ns != 0 {
        write!(out, ",\"time\":\"{}\"", Utc(start_wall_ns + r.up_ns))?;
    }
    write!(
        out,
        ",\"level\":\"{}\",\"from\":{},\"process\":{},\"text\":{}}}",
        r.level.name(),
        Json(r.name),
        r.process,
        Json(r.text)
    )
}

/// The line for records missed (`{"lost":N}`), without its newline.
pub fn json_lost(out: &mut impl Write, n: u64) -> fmt::Result {
    write!(out, "{{\"lost\":{n}}}")
}

/// Where a log file can be carried on from after whoever wrote it was cut short: `tail` is the end
/// of the file, and the answer is how many of its bytes to keep (up to the end of the last whole
/// record) and that record's sequence number. `None` if there is no whole record in it.
///
/// A line cut off in the middle, and a line about lost records with none after it, aren't kept: the
/// records after the one named are written again, and what is lost is worked out again.
pub fn last_record(tail: &[u8]) -> Option<(usize, u64)> {
    let mut end = tail.iter().rposition(|&b| b == b'\n')?;
    loop {
        let start = tail[..end].iter().rposition(|&b| b == b'\n').map_or(0, |at| at + 1);
        let seq = (|| {
            let line = core::str::from_utf8(&tail[start..end]).ok()?;
            let rest = line.strip_suffix('}')?.strip_prefix("{\"seq\":")?;
            rest.split_once(',')?.0.parse().ok()
        })();
        if let Some(seq) = seq {
            return Some((end + 1, seq));
        }
        end = start.checked_sub(1)?;
    }
}

#[cfg(test)]
mod tests;
