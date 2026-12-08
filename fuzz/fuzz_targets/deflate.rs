// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Deflate (`lib/deflate`), compressed data that any file or web page can hand us. The reader
//! must answer for every input (raw, zlib and gzip), never make more than the bound it is given
//! (a decompression bomb is an error, not an allocation), and never panic; whatever it does
//! read must, compressed again at any level, read back as the same bytes (a "round trip"). And
//! the writer must be valid for any input at all: the input itself, taken as data, goes
//! through every level and every wrapper and comes back equal.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_deflate::{
    Level, deflate, gzip_compress, gzip_decompress, inflate, zlib_compress, zlib_decompress,
    zlib_decompress_prefix,
};

/// The most output any read here may make.
const MAX: usize = 1 << 20;

fn level(n: u8) -> Level {
    match n % 4 {
        0 => Level::Store,
        1 => Level::Fast,
        2 => Level::Default,
        _ => Level::Best,
    }
}

fuzz_target!(|data: &[u8]| {
    // Reading: whatever the bytes, within the bound.
    let mut read = Vec::new();
    if let Ok(out) = inflate(data, MAX) {
        assert!(out.len() <= MAX, "inflate passed its bound");
        read.push(out);
    }
    if let Ok(out) = zlib_decompress(data, MAX) {
        assert!(out.len() <= MAX, "zlib passed its bound");
        read.push(out);
    }
    if let Ok((out, used)) = zlib_decompress_prefix(data, MAX) {
        assert!(out.len() <= MAX && used <= data.len(), "zlib prefix out of bounds");
    }
    if let Ok(out) = gzip_decompress(data, MAX) {
        assert!(out.len() <= MAX, "gzip passed its bound");
        read.push(out);
    }
    // A tiny bound is never passed either, and refuses rather than cutting short.
    if let Ok(out) = inflate(data, 16) {
        assert!(out.len() <= 16);
    }
    for out in read {
        let again = inflate(&deflate(&out, Level::Fast), out.len()).expect("our output reads");
        assert_eq!(out, again);
    }

    // Writing: the input as data, every level.
    let (first, body) = match data.split_first() {
        Some((&f, b)) => (f, b),
        None => (0, data),
    };
    let l = level(first);
    let raw = deflate(body, l);
    assert_eq!(inflate(&raw, body.len()).as_deref(), Ok(body), "raw round trip");
    let z = zlib_compress(body, l);
    assert_eq!(zlib_decompress(&z, body.len()).as_deref(), Ok(body), "zlib round trip");
    let g = gzip_compress(body, l);
    assert_eq!(gzip_decompress(&g, body.len()).as_deref(), Ok(body), "gzip round trip");
    // Never much bigger than the input (stored blocks cost 5 bytes for each 65535).
    assert!(raw.len() <= body.len() + 16, "output grew");
});
