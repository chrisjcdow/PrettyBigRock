// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Firmware files that drivers may use (docs/design/0037-network-devices.md, section 6, and
//! DESIGN.md section 14): for now Realtek's PHY patch for Roxy's RTL8168E, which release images
//! carry (decided on Roxy, note 0037's Changes).
//!
//! "Firmware" here is a small file a device's maker ships for it, which the driver hands to the
//! device; it is not part of PrettyBigRock and is never in the repository. Each file is pinned
//! by its SHA-256 sum: the build takes it from the folder `PBR_FIRMWARE` names (`build/firmware`
//! after `cargo xtask firmware`, or a Linux distribution's `/lib/firmware`, where it may be
//! compressed with zstd) and refuses any other bytes than the ones tested on real hardware. So
//! two builds of a release, on CI and on Impala, put in exactly the same file.
//!
//! Each file's licence asks that its notice go with it, so the notice is kept here (it is a few
//! lines, and `cargo xtask firmware` checks it still matches the one published) and goes beside
//! the file in the start-up archive and on the boot partition.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use pbr_crypto::sha2::Sha256;

/// The release of linux-firmware (`git.kernel.org/.../firmware/linux-firmware.git`) that
/// `cargo xtask firmware` fetches from. The files are pinned by their sums, not by this tag, so
/// a newer tag holding the same bytes changes nothing.
pub const TAG: &str = "20261124";

const BASE: &str =
    "https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain";

/// A firmware file the images may carry.
pub struct File {
    /// Its path in linux-firmware, which is also its path under `firmware/` in the start-up
    /// archive (the name drivers' manifests give in `firmware PATH`).
    pub name: &'static str,
    /// The SHA-256 sum of the only bytes accepted. Moving to another version is this line,
    /// reviewed like any change, and a visit to the hardware it is for.
    pub sha256: &'static str,
    /// Its licence's file name in linux-firmware's `LICENSES/` folder, and the licence's text.
    pub licence: (&'static str, &'static str),
}

/// Realtek's licence for the `rtl_nic` files (linux-firmware's `LICENSES/LICENSE.r8169`).
const R8169: &str = "Copyright © 2011-2013, Realtek Semiconductor Corporation

Permission is hereby granted for the distribution of this firmware
data in hexadecimal or equivalent format, provided this copyright
notice is accompanying it.
";

pub const FILES: &[File] = &[File {
    // Roxy ran this file in M8's visit 1b (docs/roxy/m8-visit-1.md).
    name: "rtl_nic/rtl8168e-2.fw",
    sha256: "0a489929b270df1533645a75d55ff357fd66e42057aa4e198ab738930de39386",
    licence: ("LICENSE.r8169", R8169),
}];

/// `cargo xtask firmware`: fetches every file in [`FILES`] from linux-firmware at [`TAG`] into
/// `build/firmware/`, checks its sum, and checks its licence still reads as kept here.
pub fn fetch(root: &Path) -> Result<(), String> {
    let out = root.join("build/firmware");
    for f in FILES {
        let bytes = download(&format!("{BASE}/{}?h={TAG}", f.name))?;
        check(f, &bytes, "linux-firmware")?;
        let (licence_name, licence_text) = f.licence;
        let licence = download(&format!("{BASE}/LICENSES/{licence_name}?h={TAG}"))?;
        if licence != licence_text.as_bytes() {
            return Err(format!(
                "firmware: linux-firmware's {licence_name} at {TAG} no longer reads as \
                 xtask/src/firmware.rs keeps it; read it and update the copy"
            ));
        }
        let path = out.join(f.name);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        fs::write(&path, &bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("firmware: {} ({} bytes), checked", f.name, bytes.len());
    }
    println!("firmware: in build/firmware; build with PBR_FIRMWARE=build/firmware");
    Ok(())
}

/// Fetches `url`. What comes is anybody's until its hash has been checked.
pub fn download(url: &str) -> Result<Vec<u8>, String> {
    println!("fetching {url}");
    let o = Command::new("curl")
        .args(["--proto", "=https", "--tlsv1.2", "-sSfL", url])
        .output()
        .map_err(|e| format!("can't run curl: {e}"))?;
    if !o.status.success() {
        return Err(format!("fetching {url} failed"));
    }
    Ok(o.stdout)
}

/// Refuses `bytes` unless they are exactly the version of `f` that is pinned.
fn check(f: &File, bytes: &[u8], from: &str) -> Result<(), String> {
    has_sha256(bytes, f.sha256).map_err(|got| {
        format!(
            "firmware: {} from {from} has SHA-256 {got}, not the {} tested on real hardware; \
             a new version is a change to xtask/src/firmware.rs",
            f.name, f.sha256
        )
    })
}

/// Whether `bytes` have this SHA-256; if not, the one they have.
pub fn has_sha256(bytes: &[u8], sha256: &str) -> Result<(), String> {
    let got: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    if got == sha256 { Ok(()) } else { Err(got) }
}

/// The files for the start-up archive, each under `firmware/` (the file and its licence beside
/// it), and the licences for the boot partition: empty without `PBR_FIRMWARE`.
pub struct Firmware {
    pub archive: Vec<(String, Vec<u8>)>,
    pub esp: Vec<(String, Vec<u8>)>,
}

/// The firmware `PBR_FIRMWARE` names (relative to the repository, or absolute). Every file in
/// [`FILES`] must be there, plain or as `.zst`, and be the pinned version: a build asked for the
/// firmware never quietly leaves it out.
pub fn from_env(root: &Path) -> Result<Firmware, String> {
    let mut fw = Firmware { archive: Vec::new(), esp: Vec::new() };
    let dir = match env::var_os("PBR_FIRMWARE") {
        Some(d) if !d.is_empty() => root.join(PathBuf::from(d)),
        _ => return Ok(fw),
    };
    for f in FILES {
        let plain = dir.join(f.name);
        let packed = dir.join(format!("{}.zst", f.name));
        let bytes = if plain.is_file() {
            fs::read(&plain).map_err(|e| format!("{}: {e}", plain.display()))?
        } else if packed.is_file() {
            let o = Command::new("zstd").arg("-dc").arg(&packed).output().map_err(|e| {
                format!("unpacking {} (is `zstd` installed?): {e}", packed.display())
            })?;
            if !o.status.success() {
                return Err(format!("zstd couldn't unpack {}", packed.display()));
            }
            o.stdout
        } else {
            return Err(format!(
                "PBR_FIRMWARE: {} isn't in {} (`cargo xtask firmware` fetches it)",
                f.name,
                dir.display()
            ));
        };
        check(f, &bytes, &dir.display().to_string())?;
        println!("firmware: {} ({} bytes) from {}", f.name, bytes.len(), dir.display());
        let (licence_name, licence_text) = f.licence;
        // The licence goes in the same folder as the file, in the archive and on the boot
        // partition. That partition keeps only 8.3 names (as FAT did before long names), so
        // there `LICENSE.r8169` becomes `r8169.txt`.
        let folder = f.name.rsplit_once('/').map_or("", |(d, _)| d);
        let short = licence_name.trim_start_matches("LICENSE.");
        fw.archive.push((format!("firmware/{}", f.name), bytes));
        // Files from one maker share a licence: one copy of it in each place.
        for (list, path) in [
            (&mut fw.archive, format!("firmware/{folder}/{licence_name}")),
            (&mut fw.esp, format!("firmware/{folder}/{short}.txt")),
        ] {
            if !list.iter().any(|(p, _)| *p == path) {
                list.push((path, licence_text.into()));
            }
        }
    }
    Ok(fw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_sums_are_sha256_in_lower_case_hex() {
        for f in FILES {
            assert_eq!(f.sha256.len(), 64, "{}", f.name);
            assert!(f.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
            assert!(f.name.contains('/'), "{} sits in a folder, as in linux-firmware", f.name);
        }
    }

    #[test]
    fn other_bytes_are_refused() {
        let e = check(&FILES[0], b"not Realtek's patch", "a test").unwrap_err();
        assert!(e.contains("not the 0a489929"), "{e}");
    }
}
