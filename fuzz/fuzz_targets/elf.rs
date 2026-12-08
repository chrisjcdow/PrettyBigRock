// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Program files (`lib/elf`): the loader checks a file before any of it is mapped into memory,
//! and a program file comes from a disk someone else wrote. `Program::parse` (an
//! ordinary program) and `Kernel::parse` (the kernel's own file, which the boot loader
//! reads) must refuse or accept every file, for both x86-64 and AArch64, without crashing.
//! Every loadable segment of a file that is accepted must lie inside the file, and the
//! loader's reads (`segment_data`, `image`, `load_into`) must then succeed or fail cleanly.
//!
//! ELF files begin with a 64-byte header and a table of segment descriptions, and the
//! checks are on offsets and sizes in them, which random bytes seldom get right. So half the
//! inputs build a valid program with the library's own test builder (`testing::make`, with
//! a PrettyBigRock note and relocations), then change bytes the input chooses.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_elf::testing::{self, Ph};
use pbr_elf::{EM_AARCH64, EM_X86_64, Kernel, Program, Segment};

/// The most memory the fuzzer lets a loader reading ask for (the library allows 1 GiB).
const SMALL: u64 = 1 << 24;

fuzz_target!(|data: &[u8]| {
    let Some((&how, rest)) = data.split_first() else { return };
    let machine = if how & 2 == 0 { EM_X86_64 } else { EM_AARCH64 };
    if how & 1 == 0 {
        check(rest, machine);
        return;
    }
    // A made-up program: the input's bytes are the edits (3 bytes each: place and value),
    // and the rest of the first 64 bytes of the input pick sizes.
    let (edits, contents) = rest.split_at(rest.len().min(48));
    let reloc =
        if machine == EM_X86_64 { testing::RELATIVE_X86_64 } else { testing::RELATIVE_AARCH64 };
    let note = testing::note((1, 0), Some(0x4000));
    let relas = testing::relas(reloc, &[(0x1000, 0x10), (0x1008, 0x20)]);
    let mut dynamic = testing::dynamic(0x2000, 2);
    dynamic.resize(0x40, 0);
    let mut table = relas.clone();
    table.resize(0x100, 0);
    let code = &contents[..contents.len().min(64)];
    let phs: Vec<Ph<'_>> = vec![
        (testing::LOAD, 5, 0, code, 0x1000),
        (testing::LOAD, 6, 0x1000, &[0u8; 16], 0x1000),
        (testing::LOAD, 4, 0x2000, &table, 0x1000),
        (testing::DYNAMIC, 6, 0x1000, &dynamic, 0x40),
        (testing::NOTE, 4, 0, &note, note.len() as u64),
    ];
    let mut file = testing::make(3, machine, 0, &phs);
    for [lo, hi, value] in edits.as_chunks::<3>().0 {
        let at = usize::from(u16::from_le_bytes([*lo, *hi])) % file.len();
        file[at] = *value;
    }
    check(&file, machine);
});

/// Parses `file` as a program and as a kernel, and checks what is accepted.
fn check(file: &[u8], machine: u16) {
    if let Ok(p) = Program::parse(file, machine) {
        let segs: Vec<Segment> = p.segments().collect();
        segments_inside(file, &segs);
        let (lo, hi) = p.span();
        assert!(lo <= hi);
        let _ = p.relocation_count();
        for s in &segs {
            let (a, b) = s.pages();
            assert!(lo <= a && b <= hi, "a segment outside the span");
            if s.mem_len < SMALL {
                let _ = p.segment_data(s, 0x1_0000_0000);
            }
        }
        if hi - lo < SMALL {
            let _ = p.image(0x1_0000_0000);
        }
    }
    if let Ok(k) = Kernel::parse(file, machine) {
        let segs: Vec<Segment> = k.segments().collect();
        segments_inside(file, &segs);
        let (lo, hi) = k.span();
        assert!(lo <= hi);
        if hi - lo < SMALL {
            let mut dest = vec![0u8; (hi - lo) as usize];
            let _ = k.load_into(&mut dest);
        }
    }
}

/// The promise of `parse`: the bytes each segment takes from the file are in the file.
fn segments_inside(file: &[u8], segs: &[Segment]) {
    for s in segs {
        let end = s.file_offset.checked_add(s.file_len);
        assert!(end.is_some_and(|e| e <= file.len() as u64), "a segment outside its file");
        assert!(s.file_len <= s.mem_len, "a segment with more file than memory");
    }
}
