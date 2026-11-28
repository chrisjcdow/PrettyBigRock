// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Reading a disk's answer to ATA's `IDENTIFY DEVICE` (ACS-3, section 7.12): 256 16-bit words
//! saying what the disk is and can do. Only what PrettyBigRock needs is read, and all of it is
//! checked, since it comes from the device.

use alloc::string::String;

/// What `IDENTIFY DEVICE` said, as far as it is used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// How many 512-byte sectors the disk has.
    pub sectors: u64,
    /// The model ("QEMU HARDDISK", "ST500DM002-1BD142"), with the padding removed.
    pub model: String,
    /// The serial number.
    pub serial: String,
}

/// Why a disk's answer can't be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentifyError {
    /// The disk lacks 48-bit addressing, which every disk since about 2003 has.
    NoLba48,
    /// The answer carries ATA's checksum signature, and the checksum is wrong.
    BadChecksum,
    /// Its logical sectors aren't 512 bytes: this many bytes (the storage service supports
    /// only 512, note 0015).
    SectorSize(u32),
    /// It says it has no sectors, or more than 48-bit addressing can reach.
    BadSize,
}

/// The size of the answer in bytes.
pub const SIZE: usize = 512;

fn word(data: &[u8; SIZE], i: usize) -> u16 {
    u16::from_le_bytes([data[2 * i], data[2 * i + 1]])
}

/// ATA stores text two characters to a word with the first in the high byte, so each pair is
/// swapped back. Trailing (and leading) spaces are padding; anything that isn't printable ASCII
/// becomes `?`, since it ends up in logs and on screen.
fn text(data: &[u8; SIZE], words: core::ops::Range<usize>) -> String {
    let mut s = String::new();
    for i in words {
        let [lo, hi] = word(data, i).to_le_bytes();
        for c in [hi, lo] {
            s.push(if (0x20..0x7F).contains(&c) { char::from(c) } else { '?' });
        }
    }
    String::from(s.trim())
}

/// Reads an answer.
pub fn parse(data: &[u8; SIZE]) -> Result<Identity, IdentifyError> {
    // Word 255: if its low byte is 0xA5, its high byte makes all 512 bytes sum to zero.
    if data[510] == 0xA5 && data.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)) != 0 {
        return Err(IdentifyError::BadChecksum);
    }
    // Word 83 bit 10: 48-bit addressing supported; word 86 bit 10: enabled. (Word 83's top two
    // bits must be 01 for the word to mean anything.)
    let w83 = word(data, 83);
    if w83 & 0xC000 != 0x4000 || w83 & (1 << 10) == 0 || word(data, 86) & (1 << 10) == 0 {
        return Err(IdentifyError::NoLba48);
    }
    let sectors = (0..4).fold(0u64, |n, i| n | u64::from(word(data, 100 + i)) << (16 * i));
    if sectors == 0 || sectors >= 1 << 48 {
        return Err(IdentifyError::BadSize);
    }
    // Word 106: valid if its top two bits are 01; bit 12 says logical sectors are longer than
    // 256 words, and words 117 and 118 then give the length in words.
    let w106 = word(data, 106);
    if w106 & 0xC000 == 0x4000 && w106 & (1 << 12) != 0 {
        let words = u32::from(word(data, 117)) | u32::from(word(data, 118)) << 16;
        let bytes = words.saturating_mul(2);
        if bytes != 512 {
            return Err(IdentifyError::SectorSize(bytes));
        }
    }
    Ok(Identity { sectors, model: text(data, 27..47), serial: text(data, 10..20) })
}

/// An answer such as a disk gives, for the tests: `sectors` sectors, these strings, and the
/// checksum signature with a correct checksum.
#[cfg(test)]
pub fn make(sectors: u64, model: &str, serial: &str) -> [u8; SIZE] {
    let mut d = [0u8; SIZE];
    let mut put = |i: usize, v: u16| d[2 * i..2 * i + 2].copy_from_slice(&v.to_le_bytes());
    let put_text = |put: &mut dyn FnMut(usize, u16), first: usize, n: usize, s: &str| {
        let mut b = alloc::vec![b' '; 2 * n];
        b[..s.len()].copy_from_slice(s.as_bytes());
        for i in 0..n {
            put(first + i, u16::from(b[2 * i]) << 8 | u16::from(b[2 * i + 1]));
        }
    };
    put_text(&mut put, 10, 10, serial);
    put_text(&mut put, 27, 20, model);
    put(49, 1 << 8 | 1 << 9); // DMA and LBA
    put(83, 0x4000 | 1 << 10);
    put(86, 1 << 10);
    for i in 0..4 {
        put(100 + i, (sectors >> (16 * i)) as u16);
    }
    put(106, 0x4000);
    seal(&mut d);
    d
}

/// Puts the checksum signature and a correct checksum in word 255.
#[cfg(test)]
pub fn seal(d: &mut [u8; SIZE]) {
    d[510] = 0xA5;
    d[511] = 0;
    let sum = d.iter().fold(0u8, |s, b| s.wrapping_add(*b));
    d[511] = sum.wrapping_neg();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_disk() {
        let d = make(1 << 21, "QEMU HARDDISK", "QM00001");
        let id = parse(&d).unwrap();
        assert_eq!(
            id,
            Identity { sectors: 1 << 21, model: "QEMU HARDDISK".into(), serial: "QM00001".into() }
        );
    }

    #[test]
    fn refuses_what_it_cant_use() {
        let mut d = make(1000, "M", "S");
        d[20] ^= 1; // a byte of the serial number changed: the checksum no longer matches
        assert_eq!(parse(&d), Err(IdentifyError::BadChecksum));
        // Without the signature, the checksum isn't looked at.
        d[510] = 0;
        assert!(parse(&d).is_ok());

        let mut d = make(1000, "M", "S");
        d[2 * 86 + 1] &= !(1 << 2); // 48-bit addressing not enabled
        seal(&mut d);
        assert_eq!(parse(&d), Err(IdentifyError::NoLba48));

        assert_eq!(parse(&make(0, "M", "S")), Err(IdentifyError::BadSize));
        assert_eq!(parse(&make(1 << 48, "M", "S")), Err(IdentifyError::BadSize));

        // 4096-byte logical sectors: 2048 words.
        let mut d = make(1000, "M", "S");
        d[2 * 106 + 1] |= 1 << 4;
        d[2 * 117..2 * 117 + 2].copy_from_slice(&2048u16.to_le_bytes());
        seal(&mut d);
        assert_eq!(parse(&d), Err(IdentifyError::SectorSize(4096)));
    }

    #[test]
    fn text_is_unswapped_trimmed_and_made_printable() {
        let mut d = make(8, "  WDC WD5000", "\u{7f}X");
        d[2 * 28] = 0x01; // a control character in the model (its fourth)
        seal(&mut d);
        let id = parse(&d).unwrap();
        assert_eq!(id.model, "W?C WD5000");
        assert_eq!(id.serial, "?X");
    }
}
