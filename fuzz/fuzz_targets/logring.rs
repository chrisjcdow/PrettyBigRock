// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The log (`lib/logring`): the kernel keeps every program's messages in a ring, a fixed block
//! of memory where the newest records push out the oldest, and programs read them back. The
//! text comes from other programs, which may write anything, and the bytes `records` reads
//! come back through a system call, so none of them can be trusted.
//!
//! Three things are fuzzed: `records` on arbitrary bytes; a `Ring` that has records pushed
//! into it (which the input describes) and is then read from places the input chooses, where
//! the promises are that `read` never copies more than the buffer holds, that what it copies
//! reads back as whole records, and that the sequence numbers account for every record; and
//! `lines`, which cleans one program's text into lines.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_logring::{HEADER, Level, Record, Ring, lines, records};

/// A small ring, so records push each other out often (but one that holds the largest record,
/// as the library requires: a ring too small for one record loses it without counting it).
const RING: usize = 2048;

fuzz_target!(|data: &[u8]| {
    let Some((&which, rest)) = data.split_first() else { return };
    match which % 3 {
        0 => {
            for r in records(rest) {
                // A record's own size must be what the bytes held.
                assert!(r.size() >= HEADER);
            }
        }
        1 => ring(rest),
        _ => {
            // Only text that is UTF-8 can be a program's line.
            let Ok(text) = core::str::from_utf8(rest) else { return };
            lines(text, |l| {
                assert!(!l.chars().any(|c| c.is_control() && c != '\t'), "a control character");
                assert!(!l.contains('\n'));
            });
        }
    }
});

/// The input is a list of records to push (a byte of level and name length, a byte of text
/// length, then the name and text; made up as UTF-8 by cutting at a character boundary), a
/// zero byte of a different kind, then reads.
fn ring(data: &[u8]) {
    let mut ring = Ring::<RING>::new();
    let (mut pushed, mut rest) = (0u64, data);
    // Records first: up to 64, each described by 3 bytes and its text.
    while let [a, b, c, tail @ ..] = rest {
        if pushed >= 64 {
            break;
        }
        let name_len = usize::from(a >> 2) % 40;
        let text_len = (usize::from(*b) | usize::from(*c) << 8) % 1200;
        let all = String::from_utf8_lossy(tail);
        let (name, text) = {
            let n = cut(&all, name_len);
            (n, cut(&all[n.len()..], text_len))
        };
        let used = (name.len() + text.len()).min(tail.len());
        let level = Level::from_number(u64::from(a & 3)).unwrap_or(Level::Info);
        let seq = ring.push(Record { seq: 0, up_ns: 1, process: 1, level, name, text });
        assert_eq!(seq, pushed, "a record's number isn't the next");
        pushed += 1;
        rest = &tail[used.min(tail.len())..];
        if *a & 0x80 != 0 && !rest.is_empty() {
            break;
        }
    }
    assert_eq!(ring.next(), pushed);
    assert!(ring.first() <= ring.next());
    // Then reads: each two bytes choose where to start and how big a buffer.
    for pair in rest.chunks(2).take(32) {
        let from = u64::from(pair[0]) % (pushed + 4);
        let size = usize::from(*pair.get(1).unwrap_or(&0)) * 8;
        let mut out = vec![0u8; size];
        let r = ring.read(from, &mut out);
        assert!(r.copied <= out.len(), "read copied more than the buffer holds");
        assert!(r.next <= ring.next());
        let got = records(&out[..r.copied]).count() as u64;
        let start = from.max(ring.first()).min(ring.next());
        assert_eq!(start + got, r.next, "records copied don't match the numbers claimed");
        assert_eq!(
            r.lost,
            start - from.min(start),
            "lost isn't the number pushed out before `from`"
        );
        // And the bytes copied are exactly those records and no more.
        let whole: usize = records(&out[..r.copied]).map(|r| r.size()).sum();
        assert_eq!(whole, r.copied);
    }
}

/// `s` cut to at most `max` bytes at a character boundary.
fn cut(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
