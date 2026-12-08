// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! JPEG pictures (`lib/jpeg`): hostile files. `decode` must answer for every input, at every
//! scale, within a small memory budget; a picture it accepts must have exactly the size
//! `info` and `Info::output_size` promised; and `info` must agree with `decode` about whether
//! the headers are fine.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_jpeg::{Options, Scale, decode, info};

/// Enough for a small picture, far below what a hostile header could ask for.
const BUDGET: u64 = 8 * 1024 * 1024;

fuzz_target!(|data: &[u8]| {
    let header = info(data);
    for scale in [Scale::Full, Scale::Half, Scale::Quarter, Scale::Eighth] {
        if let Ok(p) = decode(data, Options::new(scale, BUDGET)) {
            let i = header.expect("a picture decoded but its headers did not read");
            assert_eq!((p.width(), p.height()), i.output_size(scale), "size differs");
            assert_eq!(p.rgba().len() as u64, u64::from(p.width()) * u64::from(p.height()) * 4);
        }
    }
});
