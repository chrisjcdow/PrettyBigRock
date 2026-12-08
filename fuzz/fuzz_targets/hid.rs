// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! USB keyboards, mice and tablets (`lib/hid`). A HID device describes its reports in a small
//! language (the "report descriptor"), and then sends reports in that layout. Both come from
//! the device, which can be broken or hostile, so the parser must answer with a descriptor or
//! an error, and the decoder must turn any bytes into events without crashing, whatever
//! descriptor they were read against.
//!
//! The input is split in two: its first byte says how long the descriptor is (so the
//! fuzzer can change either part on its own), and what is left is a stream of reports, each
//! cut to the longest the descriptor can give (`max_report_len`) and fed to one `Decoder`,
//! which remembers keys held down between reports. The invariants are the limits that
//! `lib/hid`'s documentation promises: no report longer than `MAX_REPORT_BYTES`, no more than
//! `MAX_FIELDS` fields, every field inside its report.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_hid::{Decoder, Descriptor, MAX_DESCRIPTOR, MAX_FIELDS, MAX_REPORT_BYTES, kind, parse};

fuzz_target!(|data: &[u8]| {
    let Some((&len, rest)) = data.split_first() else { return };
    // Descriptors are a few dozen to a few hundred bytes: the byte scaled to 0..1020 reaches
    // the interesting sizes without most inputs being all descriptor.
    let at = (usize::from(len) * 4).min(rest.len());
    let (desc, reports) = rest.split_at(at);
    let Ok(desc) = parse(desc) else { return };
    check(&desc);
    let _ = kind(&desc);
    let max = desc.max_report_len().max(1);
    let mut decoder = Decoder::new(desc);
    for report in reports.chunks(max).take(64) {
        let _ = decoder.report(report);
    }
    let _ = decoder.release_all();
});

/// The limits a parsed descriptor keeps.
fn check(desc: &Descriptor) {
    let mut fields = 0;
    for r in &desc.reports {
        assert!(r.bits.div_ceil(8) as usize <= MAX_REPORT_BYTES, "a report that is too long");
        assert_eq!(r.id.is_some(), desc.uses_report_ids(), "report IDs mixed");
        for f in &r.fields {
            fields += 1;
            let end = u64::from(f.offset) + u64::from(f.size) * u64::from(f.count);
            assert!(end <= u64::from(r.bits), "a field outside its report");
        }
    }
    assert!(fields <= MAX_FIELDS, "more fields than the limit");
    assert!(desc.max_report_len() <= MAX_REPORT_BYTES + 1);
    let _ = MAX_DESCRIPTOR;
}
