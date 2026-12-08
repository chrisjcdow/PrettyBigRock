// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The processor's own random-number instructions, and a cycle counter, for the kernel's
//! generator (docs/design/0036-kernel-1.6-random-numbers.md, section 2).
//!
//! Armv8.5's `RNDRRS` reads a value freshly seeded from the processor's noise source and `RNDR`
//! one from its generator; both are system registers, and a failed read sets the Z flag. Not
//! every processor has them (the Cortex-A72 doesn't; QEMU's `max` does), and what they give is
//! never trusted alone: it is mixed into the kernel's pool with everything else.

use core::arch::asm;

/// The processor's best source, if it has one. `ID_AA64ISAR0_EL1` bits 60 to 63 say whether
/// `RNDR` and `RNDRRS` exist.
pub fn hardware_source() -> Option<&'static str> {
    let isar0: u64;
    // SAFETY: reading an ID register has no side effects and is allowed at EL1.
    unsafe { asm!("mrs {}, id_aa64isar0_el1", out(reg) isar0, options(nomem, nostack)) };
    (isar0 >> 60 & 0xF != 0).then_some("RNDRRS")
}

/// One 64-bit word from the processor's source, if it answers within ten tries.
pub fn hardware_word() -> Option<u64> {
    hardware_source()?;
    for _ in 0..10 {
        let value: u64;
        let ok: u64;
        // SAFETY: the ID register said RNDRRS exists (`s3_3_c2_c4_1` is its encoding, which
        // older assemblers don't know by name); it only writes the registers named and the flags.
        unsafe {
            asm!("mrs {v}, s3_3_c2_c4_1", "cset {ok}, ne", v = out(reg) value, ok = out(reg) ok,
                 options(nomem, nostack));
        }
        if ok != 0 {
            return Some(value);
        }
        core::hint::spin_loop();
    }
    None
}

/// The generic timer's counter: the finest timer the kernel may read, for measuring jitter.
pub fn cycles() -> u64 {
    super::clock_counter()
}
