// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! From decoded planes to RGBA pixels: chroma upsampling, colour conversion, orientation.
//!
//! JPEG usually keeps colour at a lower resolution than brightness ("chroma subsampling":
//! eyes notice sharp brightness changes more than sharp colour changes). The decoder keeps
//! one plane of samples per component; to make pixels, each plane is first stretched back to
//! the full size (*upsampling*), then Y, Cb and Cr are converted to red, green and blue.
//!
//! Which method is used, as in the Independent JPEG Group's library (`djpeg`'s defaults):
//! - **4:2:2 (h2v1) and 4:2:0 (h2v2): "fancy" triangle upsampling.** Each output sample is a
//!   weighted mean of the nearest input sample (weight 3/4) and the next nearest (1/4), in
//!   each direction that is doubled, with the library's exact integer rounding. The same for
//!   4:4:0 (h1v2).
//! - **Every other ratio, and any picture decoded at one eighth, replicate** the nearest
//!   input sample. (The library refuses ratios that aren't whole numbers; here they replicate
//!   the nearest sample too, which is an extension.)
//! - At a half or a quarter, a subsampled chroma plane is often decoded at a bigger block size
//!   instead (see `decoder.rs`), so it needs no upsampling at all.
//!
//! Colour conversion uses the library's fixed-point tables (16 fractional bits), so results
//! match it exactly. The picture edge: fancy upsampling treats the row above the first and
//! below the last as copies of them, and the samples beyond the real width are never used.

use alloc::vec;
use alloc::vec::Vec;

/// How one component's samples are brought to full size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Upsample {
    /// Already full size.
    Full,
    /// Twice as wide, same height, triangle weights.
    H2V1Fancy,
    /// Twice as wide and high, triangle weights.
    H2V2Fancy,
    /// Same width, twice as high, triangle weights.
    H1V2Fancy,
    /// Nearest sample: `x * num_x / den_x` and `y * num_y / den_y`.
    Replicate,
}

/// A component's plane as the output stage sees it.
pub(crate) struct PlaneView<'a> {
    pub plane: &'a [u8],
    pub stride: usize,
    /// The real samples (not counting block padding), width and height.
    pub down_w: usize,
    pub down_h: usize,
    pub method: Upsample,
    /// Replication: output `x` reads input `x * num_x / den_x` (same for y).
    pub num_x: u64,
    pub den_x: u64,
    pub num_y: u64,
    pub den_y: u64,
}

impl PlaneView<'_> {
    fn row(&self, r: usize) -> &[u8] {
        let r = r.min(self.down_h - 1);
        &self.plane[r * self.stride..r * self.stride + self.down_w]
    }

    /// Writes output row `y` (`out.len()` at least the output width plus 2) at full size.
    pub(crate) fn upsampled_row(&self, y: usize, out_w: usize, out: &mut [u8]) {
        match self.method {
            Upsample::Full => {
                let r = self.row(y);
                let n = out_w.min(r.len());
                out[..n].copy_from_slice(&r[..n]);
            }
            Upsample::H2V1Fancy => fancy_h2(self.row(y), out),
            Upsample::H1V2Fancy => {
                let r = y >> 1;
                let near = self.row(r);
                let far = if y & 1 == 0 { self.row(r.saturating_sub(1)) } else { self.row(r + 1) };
                let bias = if y & 1 == 0 { 1 } else { 2 };
                for ((o, &a), &b) in out.iter_mut().zip(near).zip(far) {
                    *o = ((u32::from(a) * 3 + u32::from(b) + bias) >> 2) as u8;
                }
            }
            Upsample::H2V2Fancy => {
                let r = y >> 1;
                let near = self.row(r);
                let far = if y & 1 == 0 { self.row(r.saturating_sub(1)) } else { self.row(r + 1) };
                let sums: Vec<u32> =
                    near.iter().zip(far).map(|(&a, &b)| u32::from(a) * 3 + u32::from(b)).collect();
                fancy_h2v2(&sums, out);
            }
            Upsample::Replicate => {
                let r = self.row((y as u64 * self.num_y / self.den_y) as usize);
                for (x, o) in out.iter_mut().enumerate().take(out_w) {
                    let sx = (x as u64 * self.num_x / self.den_x) as usize;
                    *o = r[sx.min(r.len() - 1)];
                }
            }
        }
    }
}

/// Horizontal triangle doubling of one row (at least 3 samples).
fn fancy_h2(i: &[u8], out: &mut [u8]) {
    let n = i.len();
    let g = |k: usize| u32::from(i[k]);
    out[0] = i[0];
    out[1] = ((g(0) * 3 + g(1) + 2) >> 2) as u8;
    for k in 1..n - 1 {
        let v = g(k) * 3;
        out[2 * k] = ((v + g(k - 1) + 1) >> 2) as u8;
        out[2 * k + 1] = ((v + g(k + 1) + 2) >> 2) as u8;
    }
    out[2 * n - 2] = ((g(n - 1) * 3 + g(n - 2) + 1) >> 2) as u8;
    out[2 * n - 1] = i[n - 1];
}

/// Horizontal triangle doubling of a row of vertical sums (3 * near + far).
fn fancy_h2v2(s: &[u32], out: &mut [u8]) {
    let n = s.len();
    out[0] = ((s[0] * 4 + 8) >> 4) as u8;
    out[1] = ((s[0] * 3 + s[1] + 7) >> 4) as u8;
    for k in 1..n - 1 {
        out[2 * k] = ((s[k] * 3 + s[k - 1] + 8) >> 4) as u8;
        out[2 * k + 1] = ((s[k] * 3 + s[k + 1] + 7) >> 4) as u8;
    }
    out[2 * n - 2] = ((s[n - 1] * 3 + s[n - 2] + 8) >> 4) as u8;
    out[2 * n - 1] = ((s[n - 1] * 4 + 7) >> 4) as u8;
}

/// The YCbCr to RGB tables.
pub(crate) struct YccTables {
    cr_r: [i32; 256],
    cb_b: [i32; 256],
    cr_g: [i32; 256],
    cb_g: [i32; 256],
}

impl YccTables {
    /// Builds them as the library does: 1.40200, 1.77200, 0.71414 and 0.34414 in 16-bit
    /// fixed point (91881, 116130, 46802, 22554), with rounding.
    pub(crate) fn new() -> YccTables {
        let mut t = YccTables { cr_r: [0; 256], cb_b: [0; 256], cr_g: [0; 256], cb_g: [0; 256] };
        for i in 0..256usize {
            let x = i as i32 - 128;
            t.cr_r[i] = (91881 * x + 32768) >> 16;
            t.cb_b[i] = (116130 * x + 32768) >> 16;
            t.cr_g[i] = -46802 * x;
            t.cb_g[i] = -22554 * x + 32768;
        }
        t
    }

    #[inline]
    fn rgb(&self, y: u8, cb: u8, cr: u8) -> [u8; 3] {
        let y = i32::from(y);
        let (cb, cr) = (usize::from(cb), usize::from(cr));
        let c = |v: i32| v.clamp(0, 255) as u8;
        [c(y + self.cr_r[cr]), c(y + ((self.cb_g[cb] + self.cr_g[cr]) >> 16)), c(y + self.cb_b[cb])]
    }
}

/// How the components make colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Colour {
    Grey,
    Ycc,
    Rgb,
}

/// Where each decoded pixel goes so the picture comes out the right way up: pixel `(x, y)`
/// of the `w` by `h` decoded picture is stored at index `c + x * sx + y * sy`. `orientation`
/// is EXIF's 1 to 8. (The output is `h` wide for 5 to 8.)
pub(crate) fn placement(orientation: u8, w: i64, h: i64) -> (i64, i64, i64) {
    match orientation {
        2 => (w - 1, -1, w),
        3 => (w * h - 1, -1, -w),
        4 => ((h - 1) * w, 1, -w),
        5 => (0, h, 1),
        6 => (h - 1, h, -1),
        7 => (w * h - 1, -h, -1),
        8 => ((w - 1) * h, -h, 1),
        _ => (0, 1, w),
    }
}

/// Converts the planes to RGBA (alpha 255) in a new buffer of `w * h * 4` bytes, placed by
/// `orientation`. The caller has already checked the size against its budget.
#[allow(clippy::needless_range_loop)] // `x` indexes every component's row at once
pub(crate) fn render(
    views: &[PlaneView<'_>],
    colour: Colour,
    orientation: u8,
    w: usize,
    h: usize,
) -> Vec<u8> {
    let mut rgba = vec![255u8; w * h * 4];
    let (c, sx, sy) = placement(orientation, w as i64, h as i64);
    let tables = YccTables::new();
    let mut rows: Vec<Vec<u8>> = views.iter().map(|_| vec![0u8; w + 16]).collect();
    for y in 0..h {
        for (v, row) in views.iter().zip(rows.iter_mut()) {
            v.upsampled_row(y, w, row);
        }
        let base = c + y as i64 * sy;
        for x in 0..w {
            let px = match colour {
                Colour::Grey => [rows[0][x]; 3],
                Colour::Rgb => [rows[0][x], rows[1][x], rows[2][x]],
                Colour::Ycc => tables.rgb(rows[0][x], rows[1][x], rows[2][x]),
            };
            let at = (base + x as i64 * sx) as usize * 4;
            rgba[at..at + 3].copy_from_slice(&px);
        }
    }
    rgba
}
