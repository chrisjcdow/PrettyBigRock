// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The "value barrier" (note 0039, section 2): how a choice made by a secret stays free of
//! branches in the machine code as well as in the source.
//!
//! Code that must not branch on a secret bit turns the bit into a **mask**, all ones or all
//! zeros, and uses it to keep one of two values: `(a & mask) | (b & !mask)`. But a compiler may
//! notice that the mask has only two possible values and write the machine code as an `if`
//! after all, which is often faster, and whose time an attacker can measure. (This happened to
//! ML-KEM's reference code in 2024, with one version of Clang.) So the bit goes through
//! [`hidden`] first: the compiler can't see what comes out, so it has nothing to notice.

/// `x`, in a way the compiler can't follow: it must take the result to be any number at all.
#[inline(always)]
pub(crate) fn hidden(mut x: u64) -> u64 {
    // `asm!` puts machine instructions into the program: here none, only a comment naming the
    // register `x` is in. The compiler never reads what is inside, only what it is told goes in
    // and comes out, so it must assume `x` has changed.
    // SAFETY: no instructions run. `pure` and `nomem` say truthfully that the result depends
    // only on `x` and that no memory is touched.
    unsafe {
        core::arch::asm!("/* {0} */", inlateout(reg) x, options(pure, nomem, nostack, preserves_flags));
    }
    x
}

/// All ones if `choose`, else 0.
#[inline(always)]
pub(crate) fn mask(choose: bool) -> u64 {
    0u64.wrapping_sub(hidden(u64::from(choose)))
}
