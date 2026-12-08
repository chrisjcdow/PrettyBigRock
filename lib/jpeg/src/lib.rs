// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Reading JPEG pictures (`lib/jpeg`, note 0040, section 3): the photos a camera or a website
//! gives, and the desktop's photo wallpaper.
//!
//! What is read: ITU-T T.81 baseline (also called sequential) and progressive JPEG, with
//! Huffman coding, 8-bit samples, one component (grey) or three (YCbCr as JFIF says, or RGB if
//! an Adobe marker says so), any sampling factors, restart markers. What is refused, each with
//! its own [`Error::Unsupported`] text: arithmetic coding, 12-bit samples, lossless and
//! hierarchical JPEG, and pictures of four components (CMYK).
//!
//! **The same pixels on every machine** (note 0040, decision 2): the inverse DCT, the colour
//! conversion and the upsampling use integer arithmetic only, exactly as the Independent JPEG
//! Group's library does with `djpeg -dct int`, so a picture decodes to the same bytes on
//! x86-64 and ARM64 and equals that tool's output. See `idct.rs` and `output.rs`.
//!
//! **Scaled decoding** (decision 9): [`Scale`] decodes at a half, a quarter or an eighth of the
//! size. This is not a decode followed by a shrink: each 8 by 8 block is turned into 4 by 4,
//! 2 by 2 or 1 by 1 pixels directly, from the low frequencies alone, so it is also much less
//! work.
//!
//! **EXIF orientation** is applied to the result (a phone's photo comes out the way up it was
//! taken); no other EXIF is read, and bad EXIF is ignored.
//!
//! **Files are hostile input** (note 0002). The size limits are [`MAX_SIDE`] and
//! [`MAX_PIXELS`]; the memory the decoding needs (including a progressive picture's
//! frequencies) is worked out and compared with [`Options::max_bytes`] before any is
//! allocated; the number of scans is bounded; no input makes the decoder panic or loop
//! without end. A file whose data is cut short or broken is refused as a whole, not shown
//! half-grey.
//!
//! `#![no_std]` means the library uses only Rust's `core` and `alloc` (not the operating
//! system's), so PrettyBigRock programs can use it; the tests use the standard library.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod bits;
mod decoder;
mod exif;
mod idct;
mod output;
#[cfg(test)]
mod tests;

use alloc::vec::Vec;
use core::fmt;

/// The most pixels along one side.
pub const MAX_SIDE: u32 = 16_384;
/// The most pixels in a picture (64 million; 256 MiB as RGBA).
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// How much smaller than the file's size to decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scale {
    /// The full size.
    Full,
    /// Half the width and height (rounded up).
    Half,
    /// A quarter.
    Quarter,
    /// An eighth.
    Eighth,
}

impl Scale {
    /// 1, 2, 4 or 8: the number the size is divided by.
    pub fn denominator(self) -> usize {
        match self {
            Scale::Full => 1,
            Scale::Half => 2,
            Scale::Quarter => 4,
            Scale::Eighth => 8,
        }
    }
}

/// What the caller asks of [`decode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// The size to decode at.
    pub scale: Scale,
    /// The most memory the decoding may use, in bytes: the planes, the frequencies of a
    /// progressive picture and the RGBA result. A picture needing more is refused with
    /// [`Error::OverBudget`] before anything is allocated.
    pub max_bytes: u64,
}

impl Options {
    /// Options for `scale` within `max_bytes`.
    pub fn new(scale: Scale, max_bytes: u64) -> Options {
        Options { scale, max_bytes }
    }
}

/// What the headers say about a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    /// Width as stored, before orientation.
    pub width: u32,
    /// Height as stored, before orientation.
    pub height: u32,
    /// 1 (grey) or 3 (colour).
    pub components: u8,
    /// Whether it is progressive.
    pub progressive: bool,
    /// EXIF orientation, 1 to 8 (1 if there is none, or it is unreadable). 5 to 8 turn the
    /// picture on its side.
    pub orientation: u8,
}

impl Info {
    /// The size [`decode`] gives at `scale`, as `(width, height)`, orientation included.
    pub fn output_size(&self, scale: Scale) -> (u32, u32) {
        let d = scale.denominator() as u32;
        let (w, h) = (self.width.div_ceil(d), self.height.div_ceil(d));
        if self.orientation >= 5 { (h, w) } else { (w, h) }
    }
}

/// A decoded picture: `width` by `height` pixels of 8-bit RGBA (4 bytes each, alpha always
/// 255), the top row first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Picture {
    /// How many pixels wide.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// How many pixels high.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The pixels, `R, G, B, A` for each, row after row.
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// Gives the pixels up, to keep them without copying.
    pub fn into_rgba(self) -> Vec<u8> {
        self.rgba
    }
}

/// Why a file can't be opened as a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// It doesn't start with a JPEG's start marker.
    NotAJpeg,
    /// The file ends before the picture does.
    CutShort,
    /// The file breaks a rule of the format: the text says which.
    Corrupt(&'static str),
    /// A valid kind of JPEG this library doesn't read: the text says which.
    Unsupported(&'static str),
    /// More than [`MAX_SIDE`] on a side or [`MAX_PIXELS`] in all.
    TooBig,
    /// Decoding would need more than [`Options::max_bytes`].
    OverBudget {
        /// The bytes it would need.
        needed: u64,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotAJpeg => write!(f, "it is not a JPEG picture"),
            Error::CutShort => write!(f, "the file ends too soon"),
            Error::Corrupt(what) => write!(f, "the file is damaged: {what}"),
            Error::Unsupported(what) => write!(f, "not supported: {what}"),
            Error::TooBig => write!(f, "the picture is too big"),
            Error::OverBudget { needed } => {
                write!(f, "decoding it needs {needed} bytes, more than is allowed")
            }
        }
    }
}

/// Reads the headers only: the size and kind, without decoding. The desktop uses it to
/// choose a [`Scale`].
pub fn info(bytes: &[u8]) -> Result<Info, Error> {
    decoder::info(bytes)
}

/// Decodes `bytes` at `options.scale`, within `options.max_bytes`.
pub fn decode(bytes: &[u8], options: Options) -> Result<Picture, Error> {
    decoder::decode(bytes, options)
}
