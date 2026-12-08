// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The start-up archive's reader (`lib/archive`). Whatever the bytes, `parse` must answer
//! without crashing; and an archive it accepts, written again with `build` from the files it
//! lists, must read back as the same files (a "round trip").
//!
//! An archive carries a checksum, so random bytes almost never get past it to the code that
//! reads the file table. Half the inputs therefore make a real archive, change some of its
//! bytes, and put the checksum right again, so the fuzzer explores the table's checks too.
//!
//! `#![no_main]` says this program has no `main` of its own: libFuzzer provides it, and calls
//! the closure `fuzz_target!` is given once for every input it makes up.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&how, rest)) = data.split_first() else { return };
    if how & 1 == 0 {
        check(rest);
        return;
    }
    // A made-up archive: up to 8 files, named "f0".. and cut from the input, then up to 16
    // bytes changed at places the input chooses.
    let (edits, contents) = rest.split_at(rest.len().min(48));
    let names: Vec<String> = (0..8).map(|i| format!("f{i}")).collect();
    let count = usize::from(how >> 1) % 9;
    let chunk = contents.len().div_ceil(count.max(1)).max(1);
    let files: Vec<(&str, &[u8])> =
        names.iter().map(String::as_str).zip(contents.chunks(chunk)).take(count).collect();
    let Ok(mut bytes) = pbr_archive::build(&files) else { return };
    // `as_chunks::<3>()` views the slice as 3-byte arrays (and whatever is left over).
    for [lo, hi, value] in edits.as_chunks::<3>().0 {
        let at = usize::from(u16::from_le_bytes([*lo, *hi])) % bytes.len();
        bytes[at] = *value;
    }
    // The checksum covers everything with its own field (bytes 24 to 27) as zero.
    bytes[24..28].fill(0);
    let crc = pbr_crc::crc32(&bytes);
    bytes[24..28].copy_from_slice(&crc.to_le_bytes());
    check(&bytes);
});

/// Parses `data`, and if it is an archive, checks the round trip.
fn check(data: &[u8]) {
    let Ok(archive) = pbr_archive::Archive::parse(data) else { return };
    let files: Vec<(&str, &[u8])> = archive.entries().map(|e| (e.name, e.data)).collect();
    assert_eq!(files.len() as u32, archive.count(), "an entry the archive counts can't be read");
    let again = pbr_archive::build(&files).expect("files read from an archive can be written");
    let back = pbr_archive::Archive::parse(&again).expect("a written archive reads back");
    let back: Vec<(&str, &[u8])> = back.entries().map(|e| (e.name, e.data)).collect();
    assert_eq!(files, back);
}
