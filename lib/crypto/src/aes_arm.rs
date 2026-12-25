// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! AES and GHASH with an ARM64 processor's own instructions (note 0039, decision 3).
//!
//! ARMv8's optional "cryptography extension" has `AESE`, most of an AES round, `AESMC`, the rest
//! of it (MixColumns), and `PMULL`, which multiplies two 64-bit numbers without carries, the
//! step that multiplying in GF(2^128) is made of. They take the same time whatever the numbers
//! are, and work on the processor's 128-bit vector registers (`NEON`). Nearly every phone,
//! tablet and laptop has them, and so does the Raspberry Pi 5; the Pi 4 doesn't.
//!
//! `aes_x86.rs` does the same for x86-64, and explains **intrinsics** and why the functions here
//! are `unsafe` to call. Two things differ:
//!
//! - **A program can't ask the processor** what it has: the register that says so is the
//!   kernel's to read. PrettyBigRock's kernel tells programs in the system page (note 0007,
//!   section 1).
//! - **`AESE` adds the round key first**, where x86-64's `AESENC` adds it last. So here a round is
//!   "add this key, SubBytes, ShiftRows" and then MixColumns, and the last key is added by itself.

use core::arch::aarch64::{uint8x16_t, vaeseq_u8, vaesmcq_u8, vmull_p64};

/// How many blocks are encrypted together: a processor can start another block's round before
/// the first one's has finished, so eight at once take far less than eight times as long.
pub(crate) const TOGETHER: usize = 8;

/// Whether this processor has both instructions.
#[cfg(target_os = "prettybigrock")]
pub(crate) fn available() -> bool {
    use granite::sys::{feature, processor_features};
    const BOTH: u64 = feature::ARM64_AES | feature::ARM64_PMULL;
    processor_features() & BOTH == BOTH
}

/// Whether this processor has both instructions, for host tools and tests on Linux. Reading the
/// register that says so stops a program, but Linux then answers in the processor's place
/// (its "cpu-feature-registers" document). That is slow, so it is asked once.
#[cfg(target_os = "linux")]
pub(crate) fn available() -> bool {
    use core::sync::atomic::{AtomicU8, Ordering};
    const UNKNOWN: u8 = 0;
    const NO: u8 = 1;
    const YES: u8 = 2;
    static KNOWN: AtomicU8 = AtomicU8::new(UNKNOWN);
    match KNOWN.load(Ordering::Relaxed) {
        UNKNOWN => {
            let isar0: u64;
            // SAFETY: Linux answers this read for programs, with no other effect.
            unsafe {
                core::arch::asm!("mrs {}, ID_AA64ISAR0_EL1", out(reg) isar0, options(nomem, nostack));
            }
            // Bits 4 to 7: 1 for AES alone, 2 for PMULL as well.
            let has = (isar0 >> 4) & 0xf >= 2;
            KNOWN.store(if has { YES } else { NO }, Ordering::Relaxed);
            has
        }
        known => known == YES,
    }
}

/// Whether this processor has both instructions, elsewhere: only if this was compiled for a
/// processor that has them.
#[cfg(not(any(target_os = "prettybigrock", target_os = "linux")))]
pub(crate) fn available() -> bool {
    cfg!(target_feature = "aes")
}

/// A number as a vector register's 16 bytes, the lowest first.
fn vector(x: u128) -> uint8x16_t {
    // SAFETY: both types are 16 bytes, and every bit pattern is a value of either.
    unsafe { core::mem::transmute(x) }
}

/// A vector register's 16 bytes as a number.
fn number(x: uint8x16_t) -> u128 {
    // SAFETY: as in `vector`.
    unsafe { core::mem::transmute(x) }
}

/// Encrypts every block of `blocks` with the expanded key `keys`, held as [`crate::aes::Aes`]
/// holds them.
///
/// # Safety
///
/// [`available`] must have answered `true`.
#[target_feature(enable = "neon,aes")]
pub(crate) unsafe fn encrypt<const N: usize>(keys: &[u128], blocks: &mut [u128; N]) {
    // The last round has no MixColumns, so its key and the one added after it stand apart.
    let [rounds @ .., last_round, last] = keys else { return };
    // (Kept in registers from start to end: `N` is at most `TOGETHER`, and there are 32.)
    let mut state = blocks.map(vector);
    for key in rounds {
        let key = vector(*key);
        for s in &mut state {
            *s = vaesmcq_u8(vaeseq_u8(*s, key));
        }
    }
    let last_round = vector(*last_round);
    for (block, s) in blocks.iter_mut().zip(state) {
        *block = number(vaeseq_u8(s, last_round)) ^ last;
    }
}

/// The carry-less product of two 128-bit numbers, 256 bits long: (high half, low half).
///
/// # Safety
///
/// [`available`] must have answered `true`.
#[target_feature(enable = "neon,aes")]
pub(crate) unsafe fn carryless(x: u128, y: u128) -> (u128, u128) {
    // School multiplication with 64-bit digits.
    let (x1, x0) = ((x >> 64) as u64, x as u64);
    let (y1, y0) = ((y >> 64) as u64, y as u64);
    let low = vmull_p64(x0, y0);
    let high = vmull_p64(x1, y1);
    let middle = vmull_p64(x0, y1) ^ vmull_p64(x1, y0);
    (high ^ (middle >> 64), low ^ (middle << 64))
}
