// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The inverse DCT: turning each 8 by 8 block of frequencies back into pixels.
//!
//! A JPEG stores each block of 8 by 8 pixels as 64 *frequencies* (how much of each pattern of
//! stripes and checks the block holds), most of them zero. Decoding multiplies each by its
//! quantisation step and applies the inverse discrete cosine transform (IDCT).
//!
//! **The same answer on every machine** (note 0040, decision 2): everything here is integer
//! arithmetic, so x86-64 and ARM64 produce identical pixels. The full-size transform is the
//! "slow but accurate" integer method of the Independent JPEG Group's library (the one its
//! `djpeg -dct int` uses): two passes of a fast one-dimensional transform in fixed point, with
//! 13 fractional bits in the constants and 2 extra bits kept between the passes. The
//! reduced-size transforms (a half, a quarter, an eighth) are that library's reduced methods:
//! they use only the low frequencies and give a 4 by 4, 2 by 2 or 1 by 1 block of pixels
//! directly, which is both faster and a better picture than shrinking afterwards. All of them
//! are written out here from the method's documented constants: each constant is
//! `round(x * 8192)` for the cosine-based number `x` in its name.
//!
//! Sums use `i64`, so even a hostile file's absurd coefficients cannot overflow (in Rust an
//! overflow is a panic in tests, and silent wrapping in release builds: neither is wanted).

/// Fractional bits in the constants.
const CONST_BITS: u32 = 13;
/// Extra fractional bits kept in the first pass's results.
const PASS1_BITS: u32 = 2;

const F_0_298: i64 = 2446;
const F_0_390: i64 = 3196;
const F_0_541: i64 = 4433;
const F_0_765: i64 = 6270;
const F_0_899: i64 = 7373;
const F_1_175: i64 = 9633;
const F_1_501: i64 = 12299;
const F_1_847: i64 = 15137;
const F_1_961: i64 = 16069;
const F_2_053: i64 = 16819;
const F_2_562: i64 = 20995;
const F_3_072: i64 = 25172;
// The reduced transforms' constants.
const F_0_211: i64 = 1730;
const F_0_509: i64 = 4176;
const F_0_601: i64 = 4926;
const F_0_720: i64 = 5906;
const F_0_850: i64 = 6967;
const F_1_061: i64 = 8697;
const F_1_272: i64 = 10426;
const F_1_451: i64 = 11893;
const F_2_172: i64 = 17799;
const F_3_624: i64 = 29692;

/// Divides by 2^`n`, rounding to nearest (halves up).
#[inline]
fn descale(x: i64, n: u32) -> i64 {
    (x + (1 << (n - 1))) >> n
}

/// A finished sample: shifted from the signed range to 0..=255 and clamped.
#[inline]
fn sample(x: i64) -> u8 {
    (x + 128).clamp(0, 255) as u8
}

/// One one-dimensional 8-point transform, descaling its results by `n` bits.
#[inline]
fn islow_1d(i: [i64; 8], n: u32) -> [i64; 8] {
    // Even part: frequencies 0, 2, 4, 6.
    let z1 = (i[2] + i[6]) * F_0_541;
    let t2 = z1 - i[6] * F_1_847;
    let t3 = z1 + i[2] * F_0_765;
    let t0 = (i[0] + i[4]) << CONST_BITS;
    let t1 = (i[0] - i[4]) << CONST_BITS;
    let t10 = t0 + t3;
    let t13 = t0 - t3;
    let t11 = t1 + t2;
    let t12 = t1 - t2;
    // Odd part: frequencies 1, 3, 5, 7.
    let (mut t0, mut t1, mut t2, mut t3) = (i[7], i[5], i[3], i[1]);
    let mut z1 = t0 + t3;
    let mut z2 = t1 + t2;
    let mut z3 = t0 + t2;
    let mut z4 = t1 + t3;
    let z5 = (z3 + z4) * F_1_175;
    t0 *= F_0_298;
    t1 *= F_2_053;
    t2 *= F_3_072;
    t3 *= F_1_501;
    z1 *= -F_0_899;
    z2 *= -F_2_562;
    z3 *= -F_1_961;
    z4 *= -F_0_390;
    z3 += z5;
    z4 += z5;
    t0 += z1 + z3;
    t1 += z2 + z4;
    t2 += z2 + z3;
    t3 += z1 + z4;
    [
        descale(t10 + t3, n),
        descale(t11 + t2, n),
        descale(t12 + t1, n),
        descale(t13 + t0, n),
        descale(t13 - t0, n),
        descale(t12 - t1, n),
        descale(t11 - t2, n),
        descale(t10 - t3, n),
    ]
}

/// The two odd-part sums of the 4-point reduced transform, from frequencies 7, 5, 3, 1.
#[inline]
fn odd4(z1: i64, z2: i64, z3: i64, z4: i64) -> (i64, i64) {
    let t0 = -z1 * F_0_211 + z2 * F_1_451 - z3 * F_2_172 + z4 * F_1_061;
    let t2 = -z1 * F_0_509 - z2 * F_0_601 + z3 * F_0_899 + z4 * F_2_562;
    (t0, t2)
}

/// The 4-point reduced transform of frequencies 0..3 and 5..7 (4 is ignored), descaling
/// by `n` bits.
#[inline]
fn red4_1d(i: [i64; 8], n: u32) -> [i64; 4] {
    let t0 = i[0] << (CONST_BITS + 1);
    let t2 = i[2] * F_1_847 - i[6] * F_0_765;
    let t10 = t0 + t2;
    let t12 = t0 - t2;
    let (o0, o2) = odd4(i[7], i[5], i[3], i[1]);
    [descale(t10 + o2, n), descale(t12 + o0, n), descale(t12 - o0, n), descale(t10 - o2, n)]
}

/// The 2-point reduced transform of frequencies 0, 1, 3, 5, 7.
#[inline]
fn red2_1d(i: [i64; 8], n: u32) -> [i64; 2] {
    let t10 = i[0] << (CONST_BITS + 2);
    let t0 = -i[7] * F_0_720 + i[5] * F_0_850 - i[3] * F_1_272 + i[1] * F_3_624;
    [descale(t10 + t0, n), descale(t10 - t0, n)]
}

/// Turns one block of frequencies (`coef`, in natural order: row = vertical frequency) into
/// `size` by `size` samples (`size` is 8, 4, 2 or 1) written to `out`, a row `stride` bytes
/// wide, starting at its first sample. `quant` is the block's quantisation table, in the same
/// order. `out` must hold `size` rows: the caller guarantees it (the slice is checked, so a
/// mistake panics in tests rather than writing elsewhere).
pub(crate) fn idct(
    coef: &[i16; 64],
    quant: &[u16; 64],
    size: usize,
    out: &mut [u8],
    stride: usize,
) {
    let deq = |k: usize| i64::from(coef[k]) * i64::from(quant[k]);
    // A block with only a DC value is flat, whatever the size: the formulas below give
    // exactly this (checked by a test), without the work.
    if coef[1..].iter().all(|&c| c == 0) {
        let v = sample(descale(deq(0), 3));
        for r in 0..size {
            out[r * stride..r * stride + size].fill(v);
        }
        return;
    }
    match size {
        8 => {
            let mut ws = [0i64; 64];
            for c in 0..8 {
                let col: [i64; 8] = core::array::from_fn(|r| deq(r * 8 + c));
                let res = islow_1d(col, CONST_BITS - PASS1_BITS);
                for r in 0..8 {
                    ws[r * 8 + c] = res[r];
                }
            }
            for r in 0..8 {
                let row: [i64; 8] = core::array::from_fn(|c| ws[r * 8 + c]);
                let res = islow_1d(row, CONST_BITS + PASS1_BITS + 3);
                for c in 0..8 {
                    out[r * stride + c] = sample(res[c]);
                }
            }
        }
        4 => {
            let mut ws = [0i64; 32];
            for c in (0..8).filter(|&c| c != 4) {
                let col: [i64; 8] = core::array::from_fn(|r| deq(r * 8 + c));
                let res = red4_1d(col, CONST_BITS - PASS1_BITS + 1);
                for r in 0..4 {
                    ws[r * 8 + c] = res[r];
                }
            }
            for r in 0..4 {
                let row: [i64; 8] = core::array::from_fn(|c| ws[r * 8 + c]);
                let res = red4_1d(row, CONST_BITS + PASS1_BITS + 3 + 1);
                for c in 0..4 {
                    out[r * stride + c] = sample(res[c]);
                }
            }
        }
        2 => {
            let mut ws = [0i64; 16];
            for c in [0usize, 1, 3, 5, 7] {
                let col: [i64; 8] = core::array::from_fn(|r| deq(r * 8 + c));
                let res = red2_1d(col, CONST_BITS - PASS1_BITS + 2);
                for r in 0..2 {
                    ws[r * 8 + c] = res[r];
                }
            }
            for r in 0..2 {
                let row: [i64; 8] = core::array::from_fn(|c| ws[r * 8 + c]);
                let res = red2_1d(row, CONST_BITS + PASS1_BITS + 3 + 2);
                for c in 0..2 {
                    out[r * stride + c] = sample(res[c]);
                }
            }
        }
        _ => out[0] = sample(descale(deq(0), 3)),
    }
}
