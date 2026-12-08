// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The one piece of EXIF this library reads: which way up the camera held the picture.
//!
//! EXIF is a small TIFF file tucked into a JPEG's `APP1` segment. Phones store a photo taken
//! upright as sideways pixels and add the tag `Orientation` (0x0112) to say how to turn it.
//! Everything else in EXIF (place, time, camera) is ignored (note 0040, section 3).
//!
//! The segment is hostile input like the rest of the file: every read is checked, and
//! anything odd means "no orientation" (1, the picture as stored), never an error.

/// The orientation (1 to 8) in an `APP1` segment's contents, or `None` if it isn't EXIF, has
/// none, or is malformed.
pub(crate) fn orientation(seg: &[u8]) -> Option<u8> {
    let tiff = seg.strip_prefix(b"Exif\0\0")?;
    let big = match tiff.get(..4)? {
        b"MM\0*" => true,
        b"II*\0" => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if big { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) })
    };
    let u32_at = |at: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) })
    };
    let ifd = u32_at(4)? as usize;
    let count = usize::from(u16_at(ifd)?);
    for i in 0..count {
        let entry = ifd.checked_add(2)?.checked_add(i * 12)?;
        if u16_at(entry)? == 0x0112 {
            // Type 3 is SHORT; one value, stored in the first two bytes of the value field.
            if u16_at(entry + 2)? != 3 || u32_at(entry + 4)? != 1 {
                return None;
            }
            let v = u16_at(entry + 8)?;
            return (1..=8).contains(&v).then_some(v as u8);
        }
    }
    None
}
