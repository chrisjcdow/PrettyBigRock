// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Just enough of the **zip** format (PKWARE's APPNOTE) for a release's images (note 0042, section 8):
//! packing one file, and getting one file out by its name. Zip is what every computer can open
//! without installing anything.
//!
//! A zip file is the files one after another, each with a header, then a list of them all (the
//! *central directory*), and last a record saying where the list is. It is read from the end:
//! what the list says is what counts. Files over 4 GiB need an extension (zip64) that isn't here,
//! nor is encryption.

use crate::{InflateError, Level, deflate, inflate};
use alloc::vec::Vec;
use core::fmt;
use pbr_crc::crc32;

const FILE: u32 = 0x0403_4B50;
const LISTED: u32 = 0x0201_4B50;
const END: u32 = 0x0605_4B50;
const END_BYTES: usize = 22;
/// 1 January 1980, the first day the format can hold: a file made from the same bytes is always
/// the same file.
const DATE: u16 = 1 << 5 | 1;

/// Why a file can't be had from a zip file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZipError {
    /// It isn't a zip file, or it is damaged.
    Damaged,
    /// There is no file of that name in it.
    NotThere,
    /// The file is encrypted, or packed in a way this can't read.
    Unsupported,
    /// The packed file is damaged.
    Packed(InflateError),
}

impl fmt::Display for ZipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ZipError::Damaged => write!(f, "it isn't a zip file, or it is damaged"),
            ZipError::NotThere => write!(f, "the file isn't in it"),
            ZipError::Unsupported => write!(f, "the file is packed in a way this can't read"),
            ZipError::Packed(e) => write!(f, "{e}"),
        }
    }
}

/// A zip file holding one file, `data`, called `name`. `None` if either is too long for one.
pub fn zip(name: &str, data: &[u8], level: Level) -> Option<Vec<u8>> {
    let packed = deflate(data, level);
    let (length, size) = (u32::try_from(data.len()).ok()?, u32::try_from(packed.len()).ok()?);
    let name_len = u16::try_from(name.len()).ok()?;
    // What the file's own header and the list both say of it: the version needed (2.0), the flag
    // for a name in UTF-8, the method (deflate), the time and date, checksum, sizes, name's length.
    let mut about = Vec::new();
    for v in [20, 1 << 11, 8, 0, DATE] {
        about.extend_from_slice(&u16::to_le_bytes(v));
    }
    for v in [crc32(data), size, length] {
        about.extend_from_slice(&v.to_le_bytes());
    }
    about.extend_from_slice(&name_len.to_le_bytes());

    let mut out = Vec::with_capacity(packed.len() + 2 * name.len() + 98);
    out.extend_from_slice(&FILE.to_le_bytes());
    out.extend_from_slice(&about);
    out.extend_from_slice(&[0; 2]); // nothing extra
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(&packed);

    let list = u32::try_from(out.len()).ok()?;
    out.extend_from_slice(&LISTED.to_le_bytes());
    out.extend_from_slice(&[20, 0]); // made by version 2.0
    out.extend_from_slice(&about);
    // Nothing extra, no comment, the first disk, no attributes, and the header at 0.
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(name.as_bytes());

    let list_size = u32::try_from(out.len()).ok()?.checked_sub(list)?;
    out.extend_from_slice(&END.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]); // one disk, one file
    out.extend_from_slice(&list_size.to_le_bytes());
    out.extend_from_slice(&list.to_le_bytes());
    out.extend_from_slice(&[0; 2]); // no comment
    Some(out)
}

/// The file called `name` in the zip file `data`, if it is at most `max_output` bytes.
pub fn unzip(data: &[u8], name: &str, max_output: usize) -> Result<Vec<u8>, ZipError> {
    let bytes = |at: usize, n: usize| -> Result<&[u8], ZipError> {
        data.get(at..at.checked_add(n).ok_or(ZipError::Damaged)?).ok_or(ZipError::Damaged)
    };
    let short = |at: usize| bytes(at, 2).map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])));
    let long = |at: usize| bytes(at, 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    // The last record is at the very end, unless a comment follows it, which can be 64 KiB.
    let last = data.len().checked_sub(END_BYTES).ok_or(ZipError::Damaged)?;
    let end = (last.saturating_sub(0xFFFF)..=last)
        .rev()
        .find(|&at| long(at) == Ok(END) && short(at + 20) == Ok(last - at))
        .ok_or(ZipError::Damaged)?;
    let mut at = long(end + 16)? as usize;
    for _ in 0..short(end + 10)? {
        if long(at)? != LISTED {
            return Err(ZipError::Damaged);
        }
        let (name_len, more) = (short(at + 28)?, short(at + 30)? + short(at + 32)?);
        if bytes(at + 46, name_len)? != name.as_bytes() {
            at += 46 + name_len + more;
            continue;
        }
        let (flags, method) = (short(at + 8)?, short(at + 10)?);
        let (sum, size, length) = (long(at + 16)?, long(at + 20)?, long(at + 24)?);
        let from = long(at + 42)? as usize;
        // (All ones where a zip64 record has the real value.)
        if flags & 1 != 0 || [size, length].contains(&u32::MAX) {
            return Err(ZipError::Unsupported);
        }
        if long(from)? != FILE {
            return Err(ZipError::Damaged);
        }
        let from = from + 30 + short(from + 26)? + short(from + 28)?;
        let packed = bytes(from, size as usize)?;
        if length as usize > max_output {
            return Err(ZipError::Packed(InflateError::TooBig));
        }
        let out = match method {
            0 => packed.to_vec(),
            8 => inflate(packed, length as usize).map_err(ZipError::Packed)?,
            _ => return Err(ZipError::Unsupported),
        };
        if out.len() != length as usize || crc32(&out) != sum {
            return Err(ZipError::Damaged);
        }
        return Ok(out);
    }
    Err(ZipError::NotThere)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn a_file_comes_back_as_it_was() {
        for data in [&b""[..], b"rock", &[7; 100_000]] {
            let z = zip("a rock.img", data, Level::Fast).unwrap();
            assert_eq!(unzip(&z, "a rock.img", 100_000).unwrap(), data);
            assert_eq!(unzip(&z, "rock.img", 100_000), Err(ZipError::NotThere));
            // Downloaded in part, or with something after it.
            for n in 0..z.len() {
                assert!(unzip(&z[..n], "a rock.img", 100_000).is_err());
            }
        }
        let z = zip("a", &[7; 100], Level::Fast).unwrap();
        assert_eq!(unzip(&z, "a", 99), Err(ZipError::Packed(InflateError::TooBig)));
    }

    #[test]
    fn a_damaged_one_is_refused_or_gives_the_same_file() {
        let data: Vec<u8> = (0..3000u32).flat_map(|i| (i * i).to_le_bytes()).collect();
        let z = zip("a", &data, Level::Default).unwrap();
        for i in 0..z.len() {
            for change in [1, 0x80, 0xFF] {
                let mut bad = z.clone();
                bad[i] ^= change;
                // Some bytes, such as the date, change nothing that matters.
                if let Ok(out) = unzip(&bad, "a", 1 << 20) {
                    assert_eq!(out, data, "byte {i}");
                }
            }
        }
    }

    /// Info-ZIP's tools, Linux's usual ones, read ours, and theirs are read here.
    #[test]
    fn zip_and_unzip_agree() {
        let dir = std::env::temp_dir().join(std::format!("pbr-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |program: &str, args: &[&str]| {
            Command::new(program).args(args).current_dir(&dir).output().ok()
        };
        let data: Vec<u8> = (0..60_000u32).map(|i| (i / 7) as u8).collect();
        std::fs::write(dir.join("ours.zip"), zip("rock.img", &data, Level::Default).unwrap())
            .unwrap();
        let (Some(out), Some(_)) = (run("unzip", &["-p", "ours.zip"]), run("zip", &["-v"])) else {
            std::eprintln!("skipped: no `zip` and `unzip` here");
            return;
        };
        assert!(out.status.success() && out.stdout == data);
        std::fs::write(dir.join("rock.img"), &data).unwrap();
        std::fs::write(dir.join("other"), b"something else").unwrap();
        for args in [&["-q", "a.zip", "other", "rock.img"][..], &["-0q", "b.zip", "rock.img"]] {
            assert!(run("zip", args).unwrap().status.success());
            let z = std::fs::read(dir.join(args[1])).unwrap();
            assert_eq!(unzip(&z, "rock.img", 1 << 20).unwrap(), data);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
