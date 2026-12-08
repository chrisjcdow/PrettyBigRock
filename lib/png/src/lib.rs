// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Reading and writing PNG pictures (docs/design/0040-pictures-screenshots-wallpapers.md,
//! section 2).
//!
//! PNG is the picture format that loses nothing: screenshots, icons and drawings are kept pixel
//! for pixel, and squeezed with deflate (`pbr_deflate`). A file is an 8-byte signature and then
//! *chunks*: a length, a 4-letter type, that many bytes, and a CRC-32 checksum of the type and
//! bytes, so that damage is noticed instead of trusted. `IHDR` says the size and the pixel
//! format, `PLTE` a palette, `tRNS` which colours are see-through, `IDAT` carries the squeezed
//! pixels, `IEND` ends the file. A type starting with a lower-case letter is *ancillary* (a
//! reader may skip it, as for a text comment); one starting with a capital is *critical* (a
//! reader that doesn't know it can't read the picture rightly).
//!
//! - [`decode`] reads **every** kind the standard allows: greyscale, colour, palette, with or
//!   without alpha (see-through-ness), 1 to 16 bits a sample, Adam7-interlaced or not. Whatever
//!   the file holds, the answer is a [`Picture`] of 8-bit red, green, blue and alpha (16-bit
//!   samples are rounded to 8). Colour profiles and gamma are ignored: the screen is treated
//!   as sRGB, as everything else here is.
//! - [`encode`] writes 8-bit RGB or RGBA, not interlaced, each row filtered the way that makes
//!   it compress best.
//!
//! **Files are hostile input** (note 0002). A header may claim a picture of four billion
//! pixels, a chunk may be longer than the file, a stream may expand into gigabytes. [`decode`]
//! checks every chunk's length and CRC, refuses sizes over [`MAX_SIDE`] and [`MAX_PIXELS`] and
//! the caller's memory budget before it sets anything aside, and never panics, whatever the
//! bytes (the tests and the fuzzer feed it damaged files by the million).
//!
//! `#![no_std]` means this library uses only Rust's `core` and `alloc` libraries (not the
//! operating system's), so PrettyBigRock programs can use it; the tests use the standard
//! library.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

mod decode;
mod encode;

#[cfg(test)]
mod tests;

use alloc::vec::Vec;
use core::fmt;

pub use decode::{decode, info};
pub use encode::{Colour, encode, encode_rgb, encode_rgba};
pub use pbr_deflate::Level;

/// The most pixels along either side.
pub const MAX_SIDE: u32 = 16_384;
/// The most pixels in all (64 million: 256 MiB as 4 bytes each).
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// A picture: `width` by `height` pixels, row after row, the top row first, each pixel
/// `0xAARRGGBB` (alpha in the top byte: 0xFF fully visible, 0 fully see-through; the colour is
/// not multiplied by it). A picture read from a PNG without transparency has alpha 0xFF
/// throughout, so `pixel & 0x00FF_FFFF` is the `0x00RRGGBB` the drawing library uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
}

impl Picture {
    /// The picture, or `None` if it has no pixels, is more than [`MAX_SIDE`] on a side or
    /// [`MAX_PIXELS`] in all, or `pixels` isn't exactly `width * height` long. (That check is
    /// what lets everything else in this library trust a `Picture`.)
    pub fn new(width: u32, height: u32, pixels: Vec<u32>) -> Option<Picture> {
        let count = u64::from(width) * u64::from(height);
        if count == 0
            || width > MAX_SIDE
            || height > MAX_SIDE
            || count > MAX_PIXELS
            || pixels.len() as u64 != count
        {
            return None;
        }
        Some(Picture { width, height, pixels })
    }

    /// How many pixels wide.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// How many pixels high.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The pixels, `0xAARRGGBB`, row after row, the top row first.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// Gives the pixels up, to keep them without copying.
    pub fn into_pixels(self) -> Vec<u32> {
        self.pixels
    }

    /// Whether every pixel is fully visible (alpha 0xFF).
    pub fn is_opaque(&self) -> bool {
        self.pixels.iter().all(|&p| p >> 24 == 0xFF)
    }
}

/// Why a file can't be opened as a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PngError {
    /// It doesn't start with the PNG signature.
    NotAPng,
    /// The file ends inside a chunk, or before `IEND`.
    Truncated,
    /// A chunk's name isn't four letters, or its length is more than a chunk may be.
    BadChunk,
    /// A chunk's CRC-32 doesn't match its bytes.
    BadChecksum,
    /// `IHDR` is wrong: the wrong length, a size of 0, a pixel format that doesn't exist, or a
    /// method other than 0.
    BadHeader,
    /// The picture is more than [`MAX_SIDE`] on a side or [`MAX_PIXELS`] in all.
    TooBig,
    /// Reading the picture would need more memory than the caller allowed.
    OverBudget,
    /// There is no memory for the picture.
    OutOfMemory,
    /// A chunk is where the standard doesn't allow it, or twice, or the first chunk isn't `IHDR`.
    Misplaced,
    /// A critical chunk this reader doesn't know.
    UnknownCritical,
    /// `PLTE` is the wrong size, or where the pixel format has no palette.
    BadPalette,
    /// A palette picture has no `PLTE`.
    MissingPalette,
    /// `tRNS` is the wrong size, or where the pixel format has no use for it.
    BadTransparency,
    /// There is no `IDAT`: no pixels.
    MissingData,
    /// The squeezed pixels can't be read, or don't expand to the size the header says.
    BadData(pbr_deflate::InflateError),
    /// A row's filter type isn't 0 to 4.
    BadFilter,
    /// A pixel names a palette entry that doesn't exist.
    BadPaletteIndex,
}

impl fmt::Display for PngError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PngError::NotAPng => write!(f, "it is not a PNG picture"),
            PngError::Truncated => write!(f, "the file ends too soon"),
            PngError::BadChunk => write!(f, "a part of the file is damaged"),
            PngError::BadChecksum => write!(f, "a part of the file fails its checksum"),
            PngError::BadHeader => write!(f, "the picture's header is not valid"),
            PngError::TooBig => write!(f, "the picture is too big"),
            PngError::OverBudget => write!(f, "the picture needs more memory than is allowed"),
            PngError::OutOfMemory => write!(f, "there is no memory for the picture"),
            PngError::Misplaced => write!(f, "a part of the file is out of place"),
            PngError::UnknownCritical => write!(f, "the file needs a feature this reader lacks"),
            PngError::BadPalette => write!(f, "the palette is not valid"),
            PngError::MissingPalette => write!(f, "the picture has no palette"),
            PngError::BadTransparency => write!(f, "the transparency information is not valid"),
            PngError::MissingData => write!(f, "the file has no picture data"),
            PngError::BadData(e) => write!(f, "the picture data is damaged: {e}"),
            PngError::BadFilter => write!(f, "a row has an invalid filter"),
            PngError::BadPaletteIndex => {
                write!(f, "a pixel uses a colour that is not in the palette")
            }
        }
    }
}

/// The 8 bytes every PNG file starts with. The odd first byte (above 127) and the line-end
/// bytes are there so that a file damaged by a text-mode copy is noticed at once.
pub(crate) const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
