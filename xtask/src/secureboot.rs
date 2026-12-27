// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Testing Secure Boot in QEMU (docs/design/0042-releases-people-can-trust.md, section 7): firmware
//! that knows our certificate starts our loader, and doesn't start one that was changed or that
//! someone else signed.
//!
//! OVMF, QEMU's UEFI firmware, comes in a version with Secure Boot. Which certificates it knows is in
//! its **variables**, small named values kept in the flash chip, which QEMU keeps in a file. A person
//! would add a certificate from the firmware's setup screen; here [`variables`] writes the file as
//! the firmware would have left it.

use crate::{authenticode, keys, qemu, verified};
use std::fs;
use std::path::Path;
use std::time::Duration;

/// The name on the certificate of the public test key.
pub const TEST_NAME: &str = "PrettyBigRock TEST Secure Boot (its key is public)";

// GUIDs, 16-byte names, as UEFI keeps them (the first three parts little-endian).
const GLOBAL: [u8; 16] = guid(0x8be4df61, 0x93ca, 0x11d2, 0xaa0d_00e0_9803_2b8c);
const IMAGE_SECURITY: [u8; 16] = guid(0xd719b2cb, 0x3d3a, 0x4596, 0xa3bc_dad0_0e67_656f);
const X509: [u8; 16] = guid(0xa5c059a1, 0x94e4, 0x4aa7, 0x87b5_ab15_5c2b_f072);
/// Whoever added a certificate names themselves with a GUID; this one was picked at random.
const OWNER: [u8; 16] = guid(0x6d1f8a52, 0x7c0e, 0x4b39, 0x9e14_52b7_c3d0_a681);

const fn guid(a: u32, b: u16, c: u16, d: u64) -> [u8; 16] {
    let (a, b, c, d) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes(), d.to_be_bytes());
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]
}

/// OVMF's variables, from its `empty` ones, with `cert` as the only certificate it knows. There are three
/// lists: `db`, who may sign programs; `KEK`, who may change `db`; and `PK`, who owns the machine.
/// Once there is a `PK`, Secure Boot is on.
pub fn variables(empty: &[u8], cert: &[u8]) -> Result<Vec<u8>, String> {
    let bad = || "OVMF's variables aren't laid out as expected".to_string();
    let mut out = empty.to_vec();
    // The chip's header says its own length; then comes the store's, 28 bytes: a GUID, the size,
    // and "formatted" and "healthy". An unused place is all ones, as erased flash is.
    let header = usize::from(u16::from_le_bytes(
        *empty.get(48..).and_then(|b| b.first_chunk()).ok_or_else(bad)?,
    ));
    let mut at = header + 28;
    if empty.get(header + 20..header + 22) != Some(&[0x5a, 0xfe])
        || empty.get(at..at + 2) != Some(&[0xff, 0xff])
    {
        return Err(bad());
    }
    // A list of certificates, of one: its kind, its length, no header of its own, the length of an
    // entry, and the entry: who added it, and the certificate.
    let entry = 16 + cert.len() as u32;
    let list = [
        &X509[..],
        &(28 + entry).to_le_bytes(),
        &0u32.to_le_bytes(),
        &entry.to_le_bytes(),
        &OWNER,
        cert,
    ]
    .concat();
    for (name, owner) in [("PK", GLOBAL), ("KEK", GLOBAL), ("db", IMAGE_SECURITY)] {
        let name: Vec<u8> = name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        let mut v = vec![0xaa, 0x55, 0x3f, 0]; // a variable, wholly written
        // Kept when off, seen by the firmware and by the system, and changed only by an update that is
        // signed and dated.
        v.extend(0x27u32.to_le_bytes());
        v.extend([0; 8]); // a count that isn't used any more
        // Its date: year, month, day; the time of day and the rest are zeros.
        v.extend([0xea, 0x07, 1, 1]);
        v.extend([0; 12]);
        v.extend(0u32.to_le_bytes());
        v.extend((name.len() as u32).to_le_bytes());
        v.extend((list.len() as u32).to_le_bytes());
        v.extend(owner);
        v.extend(name);
        v.extend(&list);
        out.get_mut(at..at + v.len()).ok_or_else(bad)?.copy_from_slice(&v);
        at = (at + v.len()).next_multiple_of(4);
    }
    Ok(out)
}

/// What the kernel says once it has started.
const STARTED: &str = "Start-up report complete";
/// What OVMF says of a program it won't start, and what our loader never gets to say.
const REFUSED: &str = "Access Denied";
const LOADER: &str = "PrettyBigRock loader (UEFI";

/// Starts `boot`, an image that starts, on `cfg` with Secure Boot on: as it is, with a loader
/// that was changed, and on a machine that knows somebody else's certificate.
pub fn test(cfg: &qemu::Config, boot: &Path, work: &Path) -> Result<(), String> {
    let fail = |case: &str, why: String| format!("Secure Boot, {case}: {why}");
    let ours = authenticode::certificate(&keys::test_secure_boot_key(), TEST_NAME)?;
    let theirs = authenticode::certificate(&keys::other_secure_boot_key(), "Somebody else")?;
    for (case, cert, change, starts) in [
        ("our loader", &ours, false, true),
        ("our loader, changed", &ours, true, false),
        ("another's certificate", &theirs, false, false),
    ] {
        let mut disk = fs::read(boot).map_err(|e| fail(case, e.to_string()))?;
        if change {
            // A letter of its first message: as small a change as there is, and not one that would
            // stop it.
            let (at, len) =
                verified::file(&disk, "EFI/BOOT/BOOTX64.EFI").map_err(|e| fail(case, e))?;
            let text = b"PrettyBigRock loader";
            let found = disk[at..at + len].windows(text.len()).position(|w| w == text);
            disk[at + found.ok_or_else(|| fail(case, "no message to change".into()))?] = b'p';
        }
        start(cfg, &disk, cert, starts, work).map_err(|e| fail(case, e))?;
    }
    Ok(())
}

/// Starts `disk`, made for trying Secure Boot on a real PC (`release::trial`): it must start on a
/// machine that knows its certificate, `cert`, and not on one that knows only the public test key's,
/// which would mean it was signed with that.
pub fn trial(cfg: &qemu::Config, disk: &[u8], cert: &[u8], work: &Path) -> Result<(), String> {
    let public = authenticode::certificate(&keys::test_secure_boot_key(), TEST_NAME)?;
    start(cfg, disk, cert, true, work).map_err(|e| format!("with its certificate: {e}"))?;
    start(cfg, disk, &public, false, work).map_err(|e| format!("with the public test key's: {e}"))
}

/// Starts `disk` with Secure Boot on and `cert` the only certificate known, and checks that it starts,
/// or (if not `starts`) that the firmware refuses it before it says anything.
fn start(
    cfg: &qemu::Config,
    disk: &[u8],
    cert: &[u8],
    starts: bool,
    work: &Path,
) -> Result<(), String> {
    let cfg = qemu::Config { secure_boot: true, ..*cfg };
    let path = work.join("secureboot.img");
    fs::write(work.join("secureboot.der"), cert).map_err(|e| e.to_string())?;
    crate::image::write_sparse(&path, disk)?;
    let limit = Duration::from_secs(300);
    let said = qemu::says(&cfg, &path, work, &[STARTED, REFUSED], limit, true, Duration::ZERO)?;
    let _ = fs::remove_file(&path);
    let right = if starts {
        said.contains(LOADER) && said.contains("Secure Boot is on") && said.contains(STARTED)
    } else {
        said.contains(REFUSED) && !said.to_ascii_lowercase().contains(&LOADER.to_lowercase())
    };
    if right { Ok(()) } else { Err(format!("not what it should do:\n{said}")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The certificates end up where OVMF's own tools put theirs, one after another.
    #[test]
    fn the_variables_are_laid_out_as_ovmf_reads_them() {
        let mut empty = vec![0xff; 4096];
        empty[48..50].copy_from_slice(&72u16.to_le_bytes());
        empty[72 + 20..72 + 28].copy_from_slice(&[0x5a, 0xfe, 0, 0, 0, 0, 0, 0]);
        let full = variables(&empty, &[7; 101]).unwrap();
        assert_eq!(full[..100], empty[..100]);
        let mut at = 100;
        for name in ["P\0K\0\0\0", "K\0E\0K\0\0\0", "d\0b\0\0\0"] {
            assert_eq!(full[at..at + 4], [0xaa, 0x55, 0x3f, 0]);
            let long = |o: usize| u32::from_le_bytes(full[o..o + 4].try_into().unwrap()) as usize;
            let (n, d) = (long(at + 36), long(at + 40));
            assert_eq!((&full[at + 60..at + 60 + n], d), (name.as_bytes(), 28 + 16 + 101));
            assert_eq!(long(at + 60 + n + 16), d);
            at = (at + 60 + n + d).next_multiple_of(4);
        }
        assert_eq!(full[at..], empty[at..]);
        assert!(variables(&full, &[7; 101]).is_err(), "it isn't empty any more");
        assert!(variables(&empty, &[7; 2000]).is_err(), "no room");
    }
}
