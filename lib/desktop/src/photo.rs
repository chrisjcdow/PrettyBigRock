// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The photo wallpapers (docs/design/0040-pictures-screenshots-wallpapers.md, section 6).
//!
//! A photo has its own shape, and screens have theirs (wide, square-ish, portrait), so the photo
//! is never stretched: it is scaled until it **covers** the screen, and the part that doesn't
//! fit is cut away, keeping the photo's **focal point** (its subject: the mountain) as near the
//! middle of the screen as the photo's edges allow.
//!
//! - **Decoding at a smaller scale first** (decision 9): the JPEG is decoded at the smallest of
//!   full, 1/2, 1/4 and 1/8 size that still covers the screen. A 4000-pixel photo on a
//!   1920-pixel screen is decoded at half size: a quarter of the work and the memory.
//! - **Shrinking averages**: each screen pixel is the average of every photo pixel under it,
//!   so fine detail (the waves) doesn't shimmer into stripes as it would if pixels were simply
//!   skipped. Enlarging (a screen bigger than the photo) repeats the nearest pixel.
//!
//! All of it is integer arithmetic, so a screen of a given size always gets exactly the same
//! pixels: the reference pictures can check it.

use alloc::vec;
use alloc::vec::Vec;
use pbr_jpeg::{Options, Scale};

/// A photo wallpaper: the JPEG file, and its focal point as thousandths of its width and height
/// (after its EXIF orientation).
#[derive(Clone, Copy)]
pub struct Photo {
    /// The JPEG file's bytes.
    pub jpeg: &'static [u8],
    /// Where its subject is, from 0 to 1000 across and down.
    pub focus: (u32, u32),
}

/// The most memory decoding may take: the half-size photo, its planes and coefficients.
const DECODE_BUDGET: u64 = 24 << 20;

/// What went wrong drawing a photo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The JPEG couldn't be read (it is built in, so this means it is damaged).
    Jpeg,
    /// The screen's size is nothing or too big.
    Size,
}

/// The smallest scale at which a picture of `size` still covers `width` x `height`.
fn scale_for(info: &pbr_jpeg::Info, width: u32, height: u32) -> Scale {
    for s in [Scale::Eighth, Scale::Quarter, Scale::Half] {
        let (w, h) = info.output_size(s);
        if w >= width && h >= height {
            return s;
        }
    }
    Scale::Full
}

/// The photo drawn to cover a screen of `width` x `height` device pixels: `width * height` pixels,
/// each `0x00RRGGBB`, row by row.
pub fn cover(photo: &Photo, width: u32, height: u32) -> Result<Vec<u32>, Error> {
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return Err(Error::Size);
    }
    let info = pbr_jpeg::info(photo.jpeg).map_err(|_| Error::Jpeg)?;
    let scale = scale_for(&info, width, height);
    let picture = pbr_jpeg::decode(photo.jpeg, Options::new(scale, DECODE_BUDGET))
        .map_err(|_| Error::Jpeg)?;
    let (pw, ph) = (u64::from(picture.width()), u64::from(picture.height()));
    if pw == 0 || ph == 0 {
        return Err(Error::Jpeg);
    }
    let (sw, sh) = (u64::from(width), u64::from(height));
    // The part of the photo shown: the screen's shape, as large as the photo allows. Its size
    // is (cw, ch) photo pixels, in 1/256ths, so the averaging below stays exact.
    let (cw, ch) = if pw * sh >= ph * sw {
        // The photo is wider than the screen: all of its height, part of its width.
        (ph * sw * 256 / sh, ph * 256)
    } else {
        (pw * 256, pw * sh * 256 / sw)
    };
    // Placed so the focal point is in the middle, then moved back inside the photo.
    let fx = pw * 256 * u64::from(photo.focus.0.min(1000)) / 1000;
    let fy = ph * 256 * u64::from(photo.focus.1.min(1000)) / 1000;
    let x0 = fx.saturating_sub(cw / 2).min(pw * 256 - cw);
    let y0 = fy.saturating_sub(ch / 2).min(ph * 256 - ch);
    let rgba = picture.rgba();
    let pixel = |x: u64, y: u64| -> [u64; 3] {
        let i = ((y * pw + x) * 4) as usize;
        [u64::from(rgba[i]), u64::from(rgba[i + 1]), u64::from(rgba[i + 2])]
    };
    let mut out = vec![0u32; (sw * sh) as usize];
    for y in 0..sh {
        // The photo rows under screen row y, in 1/256ths: [top, bottom).
        let top = y0 + ch * y / sh;
        let bottom = (y0 + ch * (y + 1) / sh).max(top + 1);
        let (r0, r1) = (top / 256, bottom.div_ceil(256).min(ph));
        for x in 0..sw {
            let left = x0 + cw * x / sw;
            let right = (x0 + cw * (x + 1) / sw).max(left + 1);
            let (c0, c1) = (left / 256, right.div_ceil(256).min(pw));
            // The average of every photo pixel the screen pixel covers (at least one).
            let mut sum = [0u64; 3];
            let mut n = 0u64;
            for py in r0..r1.max(r0 + 1).min(ph) {
                for px in c0..c1.max(c0 + 1).min(pw) {
                    let p = pixel(px, py);
                    sum[0] += p[0];
                    sum[1] += p[1];
                    sum[2] += p[2];
                    n += 1;
                }
            }
            let n = n.max(1);
            // Each channel's average, rounded to the nearest.
            let [r, g, b] = sum.map(|c| (c + n / 2) / n);
            let rgb = (r << 16) | (g << 8) | b;
            out[(y * sw + x) as usize] = rgb as u32;
        }
    }
    Ok(out)
}
