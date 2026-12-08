// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The processor's own random-number instructions, and a fine cycle counter, for the kernel's
//! generator (docs/design/0036-kernel-1.6-random-numbers.md, section 2).
//!
//! `RDSEED` gives bits straight from the processor's noise source; `RDRAND` gives the output of
//! a generator the processor seeds from it. Either may say "not now" (the carry flag clear), and
//! Intel's advice is to try again a few times. Neither is ever trusted alone: what they give is
//! mixed into the kernel's pool with everything else.

use core::arch::asm;

/// The processor's best source, if it has one: `RDSEED`, else `RDRAND`.
pub fn hardware_source() -> Option<&'static str> {
    // CPUID leaf 7, EBX bit 18 is RDSEED; leaf 1, ECX bit 30 is RDRAND.
    let max = core::arch::x86_64::__cpuid(0).eax;
    if max >= 7 && core::arch::x86_64::__cpuid_count(7, 0).ebx & (1 << 18) != 0 {
        Some("RDSEED")
    } else if core::arch::x86_64::__cpuid(1).ecx & (1 << 30) != 0 {
        Some("RDRAND")
    } else {
        None
    }
}

/// One 64-bit word from the processor's source, if it answers within its retries.
pub fn hardware_word() -> Option<u64> {
    let seed = hardware_source()? == "RDSEED";
    // RDSEED runs dry more often than RDRAND (it waits for fresh noise), so it gets more tries.
    let tries = if seed { 100 } else { 10 };
    for _ in 0..tries {
        let value: u64;
        let ok: u8;
        // SAFETY: CPUID said the instruction exists; it only writes the two registers named.
        unsafe {
            if seed {
                asm!("rdseed {v}", "setc {ok}", v = out(reg) value, ok = out(reg_byte) ok,
                     options(nomem, nostack));
            } else {
                asm!("rdrand {v}", "setc {ok}", v = out(reg) value, ok = out(reg_byte) ok,
                     options(nomem, nostack));
            }
        }
        if ok != 0 {
            return Some(value);
        }
        core::hint::spin_loop();
    }
    None
}

/// The processor's cycle counter: the finest timer there is, for measuring jitter.
pub fn cycles() -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: RDTSC only reads the time-stamp counter into EDX:EAX.
    unsafe { asm!("rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack)) };
    u64::from(hi) << 32 | u64::from(lo)
}
