// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Reading a PNG: chunks, then the pixels' squeezing, then their *filters*, then their format.
//!
//! The squeezed bytes in `IDAT` expand to rows of pixels, each row prefixed by a *filter type*
//! byte. A filter writes each byte as its difference from a prediction made from its
//! neighbours (the byte to the left, above, or both), because small differences compress far
//! better than the values themselves. Undoing it adds the prediction back (all sums modulo
//! 256, which is what a `u8`'s `wrapping_add` does: in Rust, `+` on a `u8` that passes 255 is
//! a bug and stops the program in tests, so wrapping is written out).
//!
//! An *interlaced* (Adam7) picture is stored as seven smaller pictures, each taking every
//! 8th or 4th or 2nd pixel in some pattern, so a viewer can show a coarse picture early; each
//! of the seven has its own rows and filters.
//!
//! Failures are values: a function that can fail returns a `Result`, either `Ok(answer)` or
//! `Err(why)`, and `?` after a call returns early with the error if there was one. Every
//! length from the file is checked before it is used to index a slice, because in Rust
//! indexing outside a slice stops the program with a *panic*, which a hostile file must never
//! be able to cause.

use crate::{MAX_PIXELS, MAX_SIDE, Picture, PngError, SIGNATURE};
use alloc::vec::Vec;

/// What `IHDR` says.
#[derive(Clone, Copy)]
struct Header {
    width: u32,
    height: u32,
    /// Bits in each sample: 1, 2, 4, 8 or 16.
    depth: u8,
    /// 0 grey, 2 red-green-blue, 3 palette, 4 grey and alpha, 6 RGB and alpha.
    colour: u8,
    interlaced: bool,
}

impl Header {
    /// Samples in each pixel.
    fn channels(&self) -> usize {
        match self.colour {
            2 => 3,
            4 => 2,
            6 => 4,
            _ => 1,
        }
    }

    fn bits_per_pixel(&self) -> usize {
        self.channels() * usize::from(self.depth)
    }

    /// Bytes in the filtered data's rows of `pixels` pixels, without the filter byte.
    fn row_bytes(&self, pixels: usize) -> usize {
        (pixels * self.bits_per_pixel()).div_ceil(8)
    }

    /// The passes: `(first column, first row, column step, row step)`; one pass covering all
    /// for a picture that isn't interlaced.
    fn passes(&self) -> &'static [(usize, usize, usize, usize)] {
        if self.interlaced {
            &[
                (0, 0, 8, 8),
                (4, 0, 8, 8),
                (0, 4, 4, 8),
                (2, 0, 4, 4),
                (0, 2, 2, 4),
                (1, 0, 2, 2),
                (0, 1, 1, 2),
            ]
        } else {
            &[(0, 0, 1, 1)]
        }
    }

    /// How many pixels wide and high a pass is (either may be 0 for a small interlaced picture).
    fn pass_size(&self, pass: (usize, usize, usize, usize)) -> (usize, usize) {
        let (x0, y0, dx, dy) = pass;
        let (w, h) = (self.width as usize, self.height as usize);
        (w.saturating_sub(x0).div_ceil(dx), h.saturating_sub(y0).div_ceil(dy))
    }

    /// The size of the filtered data, in bytes: for each non-empty pass, each row's filter byte
    /// and its pixels. `u64`, so no size can overflow it.
    fn data_len(&self) -> u64 {
        let mut total = 0u64;
        for &pass in self.passes() {
            let (w, h) = self.pass_size(pass);
            if w > 0 && h > 0 {
                total += (self.row_bytes(w) as u64 + 1) * h as u64;
            }
        }
        total
    }
}

/// One chunk, found and checked.
struct Chunk<'a> {
    kind: [u8; 4],
    body: &'a [u8],
}

/// Reads the chunk at `*pos` and moves `*pos` past it. Its length must fit the file and its
/// CRC must match.
fn next_chunk<'a>(data: &'a [u8], pos: &mut usize) -> Result<Chunk<'a>, PngError> {
    let head = data.get(*pos..*pos + 8).ok_or(PngError::Truncated)?;
    let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    let kind = [head[4], head[5], head[6], head[7]];
    // A chunk's length is at most 2^31 - 1, and its name is four letters.
    if len > 0x7FFF_FFFF || !kind.iter().all(u8::is_ascii_alphabetic) {
        return Err(PngError::BadChunk);
    }
    let body_at = *pos + 8;
    let end = body_at + len as usize;
    let body = data.get(body_at..end).ok_or(PngError::Truncated)?;
    let crc = data.get(end..end + 4).ok_or(PngError::Truncated)?;
    let want = u32::from_be_bytes([crc[0], crc[1], crc[2], crc[3]]);
    if want != pbr_crc::update(pbr_crc::crc32(&kind), body) {
        return Err(PngError::BadChecksum);
    }
    *pos = end + 4;
    Ok(Chunk { kind, body })
}

/// Reads the signature and `IHDR`, and checks the size against the limits.
fn read_header(data: &[u8]) -> Result<(Header, usize), PngError> {
    if data.get(..8) != Some(&SIGNATURE[..]) {
        return Err(PngError::NotAPng);
    }
    let mut pos = 8;
    let chunk = next_chunk(data, &mut pos)?;
    if &chunk.kind != b"IHDR" {
        return Err(PngError::Misplaced);
    }
    let b = chunk.body;
    if b.len() != 13 {
        return Err(PngError::BadHeader);
    }
    let width = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let height = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
    let (depth, colour) = (b[8], b[9]);
    // Which depths each pixel format allows (PNG's table 11.1).
    let depth_ok = match colour {
        0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(depth, 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(depth, 8 | 16),
        _ => false,
    };
    // Compression method 0 (deflate), filter method 0, interlace 0 (none) or 1 (Adam7).
    if width == 0
        || height == 0
        || width > 0x7FFF_FFFF
        || height > 0x7FFF_FFFF
        || !depth_ok
        || b[10] != 0
        || b[11] != 0
        || b[12] > 1
    {
        return Err(PngError::BadHeader);
    }
    if width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(PngError::TooBig);
    }
    Ok((Header { width, height, depth, colour, interlaced: b[12] == 1 }, pos))
}

/// The size of the picture in a PNG file, from its header alone: `(width, height)`. The header
/// is checked (CRC, formats, limits), the rest of the file isn't read.
pub fn info(data: &[u8]) -> Result<(u32, u32), PngError> {
    let (h, _) = read_header(data)?;
    Ok((h.width, h.height))
}

/// How a pixel's see-through-ness is given, besides alpha samples.
enum Transparent<'a> {
    No,
    /// This grey value (as the file stores it, at its depth) is see-through.
    Grey(u16),
    /// This red, green, blue.
    Rgb(u16, u16, u16),
    /// Alpha for each palette entry (those past the end are opaque).
    Palette(&'a [u8]),
}

/// Reads a PNG file into a [`Picture`]. `budget` is the most memory, in bytes, that decoding may
/// use for the picture and its working copies; a picture that would need more is `OverBudget`,
/// before anything is set aside.
pub fn decode(data: &[u8], budget: usize) -> Result<Picture, PngError> {
    let (header, mut pos) = read_header(data)?;
    let mut palette: Option<&[u8]> = None;
    let mut trns: Option<&[u8]> = None;
    let mut idat: Vec<&[u8]> = Vec::new();
    // The IDAT chunks must come one after another; once something else comes, the run is over.
    let mut idat_over = false;
    loop {
        let chunk = next_chunk(data, &mut pos)?;
        let started = !idat.is_empty();
        if &chunk.kind != b"IDAT" && started {
            idat_over = true;
        }
        match &chunk.kind {
            b"IHDR" => return Err(PngError::Misplaced),
            b"PLTE" => {
                if palette.is_some() || trns.is_some() || started {
                    return Err(PngError::Misplaced);
                }
                let entries = chunk.body.len() / 3;
                // A palette picture's palette has at most 2^depth colours; a true-colour
                // picture may carry one as a suggestion, which is ignored; grey has none.
                let limit = if header.colour == 3 { 1usize << header.depth } else { 256 };
                if matches!(header.colour, 0 | 4)
                    || chunk.body.len() % 3 != 0
                    || entries == 0
                    || entries > limit
                {
                    return Err(PngError::BadPalette);
                }
                if header.colour == 3 {
                    palette = Some(chunk.body);
                }
            }
            b"tRNS" => {
                if trns.is_some() || started {
                    return Err(PngError::Misplaced);
                }
                let ok = match header.colour {
                    0 => chunk.body.len() == 2,
                    2 => chunk.body.len() == 6,
                    3 => palette.is_some_and(|p| chunk.body.len() <= p.len() / 3),
                    _ => false,
                };
                if !ok {
                    return Err(if header.colour == 3 && palette.is_none() {
                        PngError::Misplaced
                    } else {
                        PngError::BadTransparency
                    });
                }
                trns = Some(chunk.body);
            }
            b"IDAT" => {
                if idat_over {
                    return Err(PngError::Misplaced);
                }
                idat.push(chunk.body);
            }
            b"IEND" => {
                if !chunk.body.is_empty() {
                    return Err(PngError::BadChunk);
                }
                break;
            }
            // Bit 5 of a type's first letter is set for lower case: ancillary, may be skipped.
            kind if kind[0] & 0x20 != 0 => {}
            _ => return Err(PngError::UnknownCritical),
        }
    }
    if idat.is_empty() {
        return Err(PngError::MissingData);
    }
    if header.colour == 3 && palette.is_none() {
        return Err(PngError::MissingPalette);
    }

    // Everything decoding sets aside: the squeezed data joined (if it came in pieces), the
    // unsqueezed rows, and the picture. Checked before any of it is allocated.
    let raw_len = header.data_len();
    let pixels = u64::from(header.width) * u64::from(header.height);
    let joined: u64 = if idat.len() > 1 { idat.iter().map(|c| c.len() as u64).sum() } else { 0 };
    let need = raw_len.saturating_add(pixels * 4).saturating_add(joined);
    if need > budget as u64 {
        return Err(PngError::OverBudget);
    }

    let squeezed: alloc::borrow::Cow<'_, [u8]> = if idat.len() == 1 {
        alloc::borrow::Cow::Borrowed(idat[0])
    } else {
        let mut v = Vec::new();
        v.try_reserve_exact(joined as usize).map_err(|_| PngError::OutOfMemory)?;
        for c in &idat {
            v.extend_from_slice(c);
        }
        alloc::borrow::Cow::Owned(v)
    };
    let mut raw = pbr_deflate::zlib_decompress_known_size(&squeezed, raw_len as usize)
        .map_err(PngError::BadData)?;
    drop(squeezed);

    let transparent = match (header.colour, trns) {
        (0, Some(t)) => {
            Transparent::Grey(u16::from_be_bytes([t[0], t[1]]) & sample_mask(header.depth))
        }
        (2, Some(t)) => Transparent::Rgb(
            u16::from_be_bytes([t[0], t[1]]) & sample_mask(header.depth),
            u16::from_be_bytes([t[2], t[3]]) & sample_mask(header.depth),
            u16::from_be_bytes([t[4], t[5]]) & sample_mask(header.depth),
        ),
        (3, Some(t)) => Transparent::Palette(t),
        _ => Transparent::No,
    };
    let format = Format { header, palette: palette.unwrap_or(&[]), transparent };

    let mut out: Vec<u32> = Vec::new();
    out.try_reserve_exact(pixels as usize).map_err(|_| PngError::OutOfMemory)?;
    out.resize(pixels as usize, 0);
    let width = header.width as usize;
    let bpp = header.bits_per_pixel().div_ceil(8);
    let mut at = 0usize;
    for &pass in header.passes() {
        let (pw, ph) = header.pass_size(pass);
        if pw == 0 || ph == 0 {
            continue;
        }
        let row_bytes = header.row_bytes(pw);
        let size = (row_bytes + 1) * ph;
        let part = &mut raw[at..at + size];
        at += size;
        unfilter(part, row_bytes, ph, bpp)?;
        let (x0, y0, dx, dy) = pass;
        let mut line = alloc::vec![0u32; pw];
        for (y, row) in part.chunks_exact(row_bytes + 1).enumerate() {
            format.convert_row(&row[1..], &mut line)?;
            let base = (y0 + y * dy) * width + x0;
            if dx == 1 {
                out[base..base + pw].copy_from_slice(&line);
            } else {
                for (x, &p) in line.iter().enumerate() {
                    out[base + x * dx] = p;
                }
            }
        }
    }
    Picture::new(header.width, header.height, out).ok_or(PngError::BadHeader)
}

/// The bits a sample of `depth` bits can use.
fn sample_mask(depth: u8) -> u16 {
    if depth == 16 { 0xFFFF } else { (1u16 << depth) - 1 }
}

/// Undoes the row filters of one pass, in place. `data` is `rows` rows of a filter byte and
/// `row_bytes` bytes; `bpp` is the bytes in a whole pixel (1 if a pixel is smaller), which is how
/// far "the byte to the left" is.
fn unfilter(data: &mut [u8], row_bytes: usize, rows: usize, bpp: usize) -> Result<(), PngError> {
    let stride = row_bytes + 1;
    // The row above the first is all zeros.
    let zeros = alloc::vec![0u8; row_bytes];
    for r in 0..rows {
        let (done, rest) = data.split_at_mut(r * stride);
        let prior: &[u8] = if r == 0 { &zeros } else { &done[(r - 1) * stride + 1..] };
        let filter = rest[0];
        let row = &mut rest[1..stride];
        match filter {
            0 => {}
            1 => {
                for i in bpp..row_bytes {
                    row[i] = row[i].wrapping_add(row[i - bpp]);
                }
            }
            2 => {
                for i in 0..row_bytes {
                    row[i] = row[i].wrapping_add(prior[i]);
                }
            }
            3 => {
                for i in 0..row_bytes {
                    let left = if i >= bpp { u16::from(row[i - bpp]) } else { 0 };
                    row[i] = row[i].wrapping_add(((left + u16::from(prior[i])) / 2) as u8);
                }
            }
            4 => {
                for i in 0..row_bytes {
                    let (left, up_left) =
                        if i >= bpp { (row[i - bpp], prior[i - bpp]) } else { (0, 0) };
                    row[i] = row[i].wrapping_add(paeth(left, prior[i], up_left));
                }
            }
            _ => return Err(PngError::BadFilter),
        }
    }
    Ok(())
}

/// The Paeth predictor: of the left, above and upper-left bytes, the one closest to
/// `left + above - upper_left` (the plane through them), preferring left, then above.
pub(crate) fn paeth(left: u8, above: u8, upper_left: u8) -> u8 {
    let (a, b, c) = (i16::from(left), i16::from(above), i16::from(upper_left));
    let p = a + b - c;
    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
    if pa <= pb && pa <= pc {
        left
    } else if pb <= pc {
        above
    } else {
        upper_left
    }
}

/// What turns the stored samples into pixels.
struct Format<'a> {
    header: Header,
    /// The palette's bytes (red, green, blue for each entry); empty if there isn't one.
    palette: &'a [u8],
    transparent: Transparent<'a>,
}

/// Sample number `i` of a row, at `depth` bits (samples run on from the high bits of each byte
/// for 1, 2 and 4 bits).
fn sample(row: &[u8], i: usize, depth: u8) -> u16 {
    match depth {
        8 => u16::from(row[i]),
        16 => u16::from_be_bytes([row[2 * i], row[2 * i + 1]]),
        d => {
            let bit = i * usize::from(d);
            let shift = 8 - usize::from(d) - (bit % 8);
            u16::from((row[bit / 8] >> shift) & ((1u8 << d) - 1))
        }
    }
}

/// A sample of `depth` bits as 8 bits: 16 bits rounded, fewer bits stretched to cover 0 to 255
/// (so a 1-bit 1 is 255, not 128).
fn to8(v: u16, depth: u8) -> u32 {
    match depth {
        8 => u32::from(v),
        16 => (u32::from(v) * 255 + 32767) / 65535,
        d => u32::from(v) * 255 / u32::from(sample_mask(d)),
    }
}

impl Format<'_> {
    /// Turns one row's samples into pixels: `line.len()` of them.
    fn convert_row(&self, row: &[u8], line: &mut [u32]) -> Result<(), PngError> {
        let depth = self.header.depth;
        let argb = |a: u32, r: u32, g: u32, b: u32| a << 24 | r << 16 | g << 8 | b;
        match (self.header.colour, depth) {
            // The common 8-bit cases directly.
            (2, 8) => {
                for (p, s) in line.iter_mut().zip(row.chunks_exact(3)) {
                    let (r, g, b) = (u16::from(s[0]), u16::from(s[1]), u16::from(s[2]));
                    let clear = matches!(self.transparent, Transparent::Rgb(tr, tg, tb) if (r, g, b) == (tr, tg, tb));
                    *p =
                        argb(if clear { 0 } else { 255 }, u32::from(r), u32::from(g), u32::from(b));
                }
            }
            (6, 8) => {
                for (p, s) in line.iter_mut().zip(row.chunks_exact(4)) {
                    *p = argb(u32::from(s[3]), u32::from(s[0]), u32::from(s[1]), u32::from(s[2]));
                }
            }
            (0, _) => {
                for (i, p) in line.iter_mut().enumerate() {
                    let v = sample(row, i, depth);
                    let g = to8(v, depth);
                    let clear = matches!(self.transparent, Transparent::Grey(t) if t == v);
                    *p = argb(if clear { 0 } else { 255 }, g, g, g);
                }
            }
            (2, _) => {
                for (i, p) in line.iter_mut().enumerate() {
                    let (r, g, b) = (
                        sample(row, 3 * i, depth),
                        sample(row, 3 * i + 1, depth),
                        sample(row, 3 * i + 2, depth),
                    );
                    let clear = matches!(self.transparent, Transparent::Rgb(tr, tg, tb) if (r, g, b) == (tr, tg, tb));
                    *p = argb(
                        if clear { 0 } else { 255 },
                        to8(r, depth),
                        to8(g, depth),
                        to8(b, depth),
                    );
                }
            }
            (3, _) => {
                for (i, p) in line.iter_mut().enumerate() {
                    let index = usize::from(sample(row, i, depth));
                    let rgb = self
                        .palette
                        .get(3 * index..3 * index + 3)
                        .ok_or(PngError::BadPaletteIndex)?;
                    let alpha = match self.transparent {
                        Transparent::Palette(t) => t.get(index).copied().unwrap_or(255),
                        _ => 255,
                    };
                    *p = argb(
                        u32::from(alpha),
                        u32::from(rgb[0]),
                        u32::from(rgb[1]),
                        u32::from(rgb[2]),
                    );
                }
            }
            (4, _) => {
                for (i, p) in line.iter_mut().enumerate() {
                    let g = to8(sample(row, 2 * i, depth), depth);
                    *p = argb(to8(sample(row, 2 * i + 1, depth), depth), g, g, g);
                }
            }
            _ => {
                // 6, 16 bits.
                for (i, p) in line.iter_mut().enumerate() {
                    let c = |k: usize| to8(sample(row, 4 * i + k, depth), depth);
                    *p = argb(c(3), c(0), c(1), c(2));
                }
            }
        }
        Ok(())
    }
}
