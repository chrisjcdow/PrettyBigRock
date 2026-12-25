// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The texts of a signed release (`lib/release`, note 0042): manifests, signature files and key
//! lists. Signatures are read before anything is known to be trusted, so they above all may not
//! crash the reader. The first byte chooses which reader gets the rest.
//!
//! The promise beside not crashing: each text has exactly one spelling, so whatever was read
//! is written back as the very same bytes (but for signatures of unknown algorithms, which are
//! passed over; those must still read back the same).

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_release::{KeyList, Manifest, Signatures};

fuzz_target!(|data: &[u8]| {
    let Some((&which, text)) = data.split_first() else { return };
    match which % 3 {
        0 => {
            if let Ok(m) = Manifest::parse(text) {
                assert_eq!(m.to_text().expect("what was read can be written").as_bytes(), text);
            }
        }
        1 => {
            if let Ok(k) = KeyList::parse(text) {
                assert_eq!(k.to_text().as_bytes(), text);
            }
        }
        _ => {
            if let Ok(s) = Signatures::parse(text) {
                assert_eq!(Signatures::parse(s.to_text().as_bytes()), Ok(s));
            }
        }
    }
});
