// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! PNG pictures (`lib/png`): files someone else made, with a width and height written in them
//! that must not be believed without checking. `decode` must answer for every file, within the
//! small memory budget it is given here, and a picture it accepts must have exactly
//! `width * height` pixels within the limits. A picture it reads, written again by `encode`,
//! must read back as the same picture (a "round trip"); and a picture made from the fuzzer's
//! bytes must survive writing and reading at every level and in both formats.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_png::{Colour, Level, MAX_PIXELS, MAX_SIDE, Picture, decode, encode, info};

/// The memory a decode may use here: small, so the fuzzer finds the checks that refuse more.
const BUDGET: usize = 1 << 22;

fuzz_target!(|data: &[u8]| {
    let header = info(data);
    if let Ok(picture) = decode(data, BUDGET) {
        let (w, h) = (u64::from(picture.width()), u64::from(picture.height()));
        assert!(
            w > 0 && h > 0 && w <= u64::from(MAX_SIDE) && h <= u64::from(MAX_SIDE),
            "size out of range"
        );
        assert!(w * h <= MAX_PIXELS, "a picture over the limit");
        assert_eq!(picture.pixels().len() as u64, w * h, "pixels don't match the size");
        assert_eq!(header, Ok((picture.width(), picture.height())), "info and decode disagree");
        if w * h <= 1 << 16 {
            let again = decode(&encode(&picture, Colour::Rgba, Level::Fast), BUDGET)
                .expect("a picture that was written reads back");
            assert_eq!(picture, again);
            let rgb = decode(&encode(&picture, Colour::Rgb, Level::Default), BUDGET)
                .expect("an RGB picture reads back");
            let opaque: Vec<u32> = picture.pixels().iter().map(|p| p | 0xFF00_0000).collect();
            assert_eq!(rgb.pixels(), opaque.as_slice());
        }
    }

    // A picture made from the bytes: the first two give its shape, the rest its pixels.
    if let [a, b, rest @ ..] = data {
        let (w, h) = (u32::from(*a) % 40 + 1, u32::from(*b) % 40 + 1);
        let pixels: Vec<u32> = (0..w * h)
            .map(|i| {
                let k = (i as usize * 4) % rest.len().max(1);
                let byte = |j: usize| {
                    u32::from(rest.get((k + j) % rest.len().max(1)).copied().unwrap_or(0))
                };
                byte(3) << 24 | byte(0) << 16 | byte(1) << 8 | byte(2)
            })
            .collect();
        let picture = Picture::new(w, h, pixels).expect("a small picture");
        for level in [Level::Store, Level::Fast, Level::Default, Level::Best] {
            let file = encode(&picture, Colour::Rgba, level);
            assert_eq!(decode(&file, BUDGET).as_ref(), Ok(&picture), "RGBA round trip");
        }
    }
});
