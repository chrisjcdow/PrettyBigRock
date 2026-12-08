// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The messages programs send each other (`lib/interfaces`, generated from the files in
//! `interfaces/`; docs/design/0008-messages-and-interfaces.md). A program that offers a
//! service reads requests from any program that holds a capability to it, and a client reads
//! the service's replies, so every one of them must treat the bytes of a message as hostile:
//! a message that is the wrong size, has a list or a string pointing outside its buffer, an
//! option tag that is neither 0 nor 1, a number the interface has no name for, or more or
//! fewer capabilities than it should, must be refused with `Malformed`, never crash.
//!
//! The interface compiler lists every decoder and every struct of every interface for us
//! (`pbr_interfaces::ALL`), so a new operation or struct is fuzzed without being added here.
//! The first two bytes of the input pick a decoder (or, one time in four, a struct's round
//! trip: decoded, written again with `encode` and decoded again, it must be the same value);
//! the next picks which of the (up to 4) capabilities "arrived" with the message; then two
//! bytes give the length of the message's fixed part, and the rest is its fixed part and then
//! its variable part (the strings and lists, which the fixed part points into). Handles are
//! only numbers on the host (closing one does nothing), so the capabilities are made up.

#![no_main]

use granite::Handle;
use granite::interface::Decoder;
use libfuzzer_sys::fuzz_target;
use pbr_interfaces::ALL;

fuzz_target!(|data: &[u8]| {
    let Some((pick, rest)) = data.split_first_chunk::<2>() else { return };
    let Some((&arrived, rest)) = rest.split_first() else { return };
    let Some((len, rest)) = rest.split_first_chunk::<2>() else { return };
    let (fixed, var) = rest.split_at(usize::from(u16::from_le_bytes(*len)).min(rest.len()));
    let pick = usize::from(u16::from_le_bytes(*pick));
    if pick % 4 == 0 {
        let trips: Vec<_> = ALL.iter().flat_map(|(_, _, t)| t.iter()).collect();
        let (_, trip) = trips[(pick / 4) % trips.len()];
        trip(fixed, var);
        return;
    }
    let mut caps: [Option<Handle>; 4] = Default::default();
    for (i, slot) in caps.iter_mut().enumerate() {
        if arrived >> i & 1 != 0 {
            *slot = Some(Handle::from_raw(i as u32 + 1));
        }
    }
    let decoders: Vec<_> = ALL.iter().flat_map(|(_, d, _)| d.iter()).collect();
    let (_, decode) = decoders[pick % decoders.len()];
    decode(Decoder::new(fixed, var, caps));
});
