// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! AES and GHASH with an x86-64 processor's own instructions (note 0039, decision 3).
//!
//! Since about 2010, x86-64 processors have an instruction that does a whole AES round
//! (`AESENC`) and one that multiplies two 64-bit numbers without carries (`PCLMULQDQ`), which
//! is what multiplying in GF(2^128) is made of. Both take the same time whatever the numbers
//! are, so they are as safe as the software in [`crate::aes`], and many times faster. They
//! work on the processor's 128-bit `XMM` registers.
//!
//! **Intrinsics** are functions the compiler turns into one particular instruction each, such
//! as `_mm_aesenc_si128`. A processor without the instruction stops the program when it meets
//! it, so functions using them are marked `#[target_feature(enable = "…")]`, and calling one
//! from ordinary code is `unsafe`: the caller must have checked ([`available`]).
//!
//! How the instructions are used follows Intel's two white papers, "Intel Advanced Encryption
//! Standard (AES) New Instructions Set" and "Intel Carry-Less Multiplication Instruction and
//! its Usage for Computing the GCM Mode".

use core::arch::x86_64::{
    __cpuid, __m128i, _mm_aesenc_si128, _mm_aesenclast_si128, _mm_clmulepi64_si128, _mm_xor_si128,
};
use core::sync::atomic::{AtomicU8, Ordering};

/// How many blocks are encrypted together: an AES round takes a processor several cycles, but
/// it can start another block's round every cycle, so eight at once take little longer than one.
pub(crate) const TOGETHER: usize = 8;

/// Whether this processor has both instructions. Asked of it once: in a virtual machine the
/// question (`CPUID`) stops the machine for the host to answer.
pub(crate) fn available() -> bool {
    // An atomic is a number several threads may use at once. If two ask first together, both
    // find the same answer, so nothing stronger than `Relaxed` is needed.
    const UNKNOWN: u8 = 0;
    const NO: u8 = 1;
    const YES: u8 = 2;
    static KNOWN: AtomicU8 = AtomicU8::new(UNKNOWN);
    match KNOWN.load(Ordering::Relaxed) {
        UNKNOWN => {
            // Leaf 1, ECX: bit 25 is AES, bit 1 is PCLMULQDQ (Intel's manual, volume 2, CPUID).
            const BOTH: u32 = 1 << 25 | 1 << 1;
            let has = __cpuid(1).ecx & BOTH == BOTH;
            KNOWN.store(if has { YES } else { NO }, Ordering::Relaxed);
            has
        }
        known => known == YES,
    }
}

/// A number as an XMM register's 128 bits.
fn xmm(x: u128) -> __m128i {
    // SAFETY: both types are 16 bytes, and every bit pattern is a value of either.
    unsafe { core::mem::transmute(x) }
}

/// An XMM register's 128 bits as a number.
fn number(x: __m128i) -> u128 {
    // SAFETY: as in `xmm`.
    unsafe { core::mem::transmute(x) }
}

/// Encrypts every block of `blocks` with the expanded key `keys` (the first round key, those
/// between, and the last). Blocks and keys are held as [`crate::aes::Aes`] holds them: the
/// first byte lowest, which is how the instruction wants them too.
///
/// # Safety
///
/// [`available`] must have answered `true`.
#[target_feature(enable = "sse2,aes")]
pub(crate) unsafe fn encrypt<const N: usize>(keys: &[u128], blocks: &mut [u128; N]) {
    let [first, between @ .., last] = keys else { return };
    // (Kept in registers from start to end: `N` is at most `TOGETHER`, and there are 16.)
    let mut state = blocks.map(|b| xmm(b ^ first));
    for key in between {
        let key = xmm(*key);
        for s in &mut state {
            *s = _mm_aesenc_si128(*s, key);
        }
    }
    let last = xmm(*last);
    for (block, s) in blocks.iter_mut().zip(state) {
        *block = number(_mm_aesenclast_si128(s, last));
    }
}

/// The carry-less product of two 128-bit numbers, 256 bits long: (high half, low half).
///
/// # Safety
///
/// [`available`] must have answered `true`.
#[target_feature(enable = "sse2,pclmulqdq")]
pub(crate) unsafe fn carryless(x: u128, y: u128) -> (u128, u128) {
    let (x, y) = (xmm(x), xmm(y));
    // School multiplication with 64-bit digits. The constant says which half of each number:
    // its bit 0 for x's, its bit 4 for y's.
    let low = number(_mm_clmulepi64_si128::<0x00>(x, y));
    let high = number(_mm_clmulepi64_si128::<0x11>(x, y));
    let middle = number(_mm_xor_si128(
        _mm_clmulepi64_si128::<0x01>(x, y),
        _mm_clmulepi64_si128::<0x10>(x, y),
    ));
    (high ^ (middle >> 64), low ^ (middle << 64))
}
