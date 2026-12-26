// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Drives on Linux: which there are, and writing to one.
//!
//! Linux describes every drive in files under `/sys/block`, a folder for each, and `/proc` says which
//! folders their filesystems appear at. Nothing here needs more than reading those.

use crate::{Found, MIB, write::Drive};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Where Linux keeps what is read here; the tests have a pretend one.
pub struct System {
    /// `/sys/block`.
    pub blocks: PathBuf,
    /// The text of `/proc/self/mountinfo`.
    pub mounts: String,
    /// The text of `/proc/swaps`.
    pub swaps: String,
}

impl System {
    /// This computer's.
    pub fn this() -> Result<System, String> {
        let read = |p: &str| fs::read_to_string(p).map_err(|e| format!("{p}: {e}"));
        Ok(System {
            blocks: "/sys/block".into(),
            mounts: read("/proc/self/mountinfo")?,
            // Not every Linux has swapping.
            swaps: read("/proc/swaps").unwrap_or_default(),
        })
    }

    /// Every drive that can be taken out: those Linux says are removable, and those on USB. The
    /// disk this computer runs from is never among them, even if it is a USB one.
    pub fn drives(&self) -> Result<Vec<Found>, String> {
        let entries =
            fs::read_dir(&self.blocks).map_err(|e| format!("{}: {e}", self.blocks.display()))?;
        let mut names: Vec<String> =
            entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
        names.sort();
        let mut out = Vec::new();
        for name in names {
            let folder = self.blocks.join(&name);
            // Without a `device` it isn't hardware: a loop device, or one made out of others.
            if !folder.join("device").exists() {
                continue;
            }
            let word =
                |p: &str| fs::read_to_string(folder.join(p)).unwrap_or_default().trim().to_string();
            // The folder is a link into the tree of buses the drive hangs from.
            let real = fs::canonicalize(&folder).unwrap_or_default();
            let usb = real.components().any(|c| c.as_os_str().to_string_lossy().starts_with("usb"));
            // (Always in units of 512 bytes, whatever the drive's own sectors are.)
            let size = word("size").parse::<u64>().unwrap_or(0) * 512;
            if !(usb || word("removable") == "1") || size == 0 || name.starts_with("sr") {
                continue;
            }
            let uses = self.uses(&folder, &name);
            if uses.iter().any(|u| self.is_the_system(u)) {
                continue;
            }
            let model = format!("{} {}", word("device/vendor"), word("device/model"));
            let problem = if word("queue/logical_block_size") != "512" {
                Some("its sectors aren't 512 bytes, which PrettyBigRock can't start from".into())
            } else if word("ro") == "1" {
                Some("it is write-protected".into())
            } else if uses.is_empty() {
                None
            } else {
                Some(format!("it is in use: unmount {} first", uses.join(" and ")))
            };
            let model = model.trim().to_string();
            out.push(Found { path: format!("/dev/{name}"), size, model, problem });
        }
        Ok(out)
    }

    /// What the drive is being used for: the folders its filesystems appear at, and `swap`.
    fn uses(&self, folder: &Path, name: &str) -> Vec<String> {
        // The drive, its partitions, and whatever is built on them: an encrypted disk is a device of
        // its own, which `holders` leads to.
        let mut devices = BTreeSet::new();
        let mut todo = vec![(folder.to_path_buf(), name.to_string())];
        while let Some((folder, name)) = todo.pop() {
            if !devices.insert(name.clone()) {
                continue;
            }
            for e in fs::read_dir(&folder).into_iter().flatten().flatten() {
                if e.path().join("partition").exists()
                    && let Ok(n) = e.file_name().into_string()
                {
                    todo.push((e.path(), n));
                }
            }
            for e in fs::read_dir(folder.join("holders")).into_iter().flatten().flatten() {
                if let Ok(n) = e.file_name().into_string() {
                    todo.push((self.blocks.join(&n), n));
                }
            }
        }
        let numbers: BTreeSet<String> = devices
            .iter()
            .flat_map(|d| [self.blocks.join(d), folder.join(d)])
            .filter_map(|p| fs::read_to_string(p.join("dev")).ok())
            .map(|n| n.trim().to_string())
            .collect();
        // Whether a path such as `/dev/sdb1`, or `/dev/mapper/home`, a link to `/dev/dm-0`, is one.
        let ours = |path: &str| {
            let real = fs::canonicalize(path).unwrap_or_else(|_| path.into());
            let name = real.file_name().map(|n| n.to_string_lossy().into_owned());
            path.starts_with("/dev/") && name.is_some_and(|n| devices.contains(&n))
        };
        let mut uses = Vec::new();
        for line in self.mounts.lines() {
            // "36 35 98:0 /root /folder rw,noatime shared:1 - ext4 /dev/sda1 rw": the device's
            // number is third, the folder fifth, and its path second after the dash.
            let words: Vec<&str> = line.split(' ').collect();
            let after = words.iter().position(|w| *w == "-").map_or(0, |i| i + 2);
            let (Some(number), Some(at)) = (words.get(2), words.get(4)) else { continue };
            // Both ways, since a filesystem that spans disks (btrfs) has a number of its own.
            if numbers.contains(*number) || words.get(after).is_some_and(|p| ours(p)) {
                uses.push(unescaped(at));
            }
        }
        if self.swaps.lines().skip(1).any(|l| l.split_whitespace().next().is_some_and(ours)) {
            uses.push("swap".into());
        }
        uses
    }

    /// Whether something used as `at` belongs to the running system.
    fn is_the_system(&self, at: &str) -> bool {
        ["/", "/boot", "/boot/efi", "/efi", "/usr", "/var", "/home", "swap"].contains(&at)
    }
}

/// A folder's name as `mountinfo` writes it, with a space as `\040`, as it is.
fn unescaped(s: &str) -> String {
    [("\\040", " "), ("\\011", "\t"), ("\\012", "\n"), ("\\134", "\\")]
        .iter()
        .fold(s.to_string(), |s, (from, to)| s.replace(from, to))
}

/// This computer's drives that can be taken out.
pub fn drives() -> Result<Vec<Found>, String> {
    System::this()?.drives()
}

/// `open`'s flag for reading and writing past the system's cache (x86-64 Linux's number for it),
/// so that what is read back is what the drive holds.
#[cfg(target_arch = "x86_64")]
const O_DIRECT: i32 = 0o40000;
#[cfg(target_arch = "aarch64")]
const O_DIRECT: i32 = 0o200000;
/// `open`'s flag that, for a drive, means "only if nothing else is using it": a second guard after
/// `uses`, and Linux's own.
const O_EXCL: i32 = 0o200;

/// A drive that has been opened.
pub struct OpenDrive {
    file: File,
    size: u64,
    /// `O_DIRECT` moves data straight between the drive and memory, so the memory has to start at a
    /// multiple of the drive's sectors: everything goes through here, from `start`.
    through: Vec<u8>,
    start: usize,
}

impl OpenDrive {
    /// Opens the drive at `path`.
    pub fn open(path: &str, size: u64) -> Result<OpenDrive, String> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).custom_flags(O_DIRECT | O_EXCL);
        let file = options.open(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::PermissionDenied => {
                format!("{path}: only an administrator can write to a drive; run this with `sudo`")
            }
            std::io::ErrorKind::ResourceBusy => format!("{path}: something is using it"),
            _ => format!("{path}: {e}"),
        })?;
        let through = vec![0; MIB + 4096];
        let start = through.as_ptr().align_offset(4096);
        Ok(OpenDrive { file, size, through, start })
    }

    /// Takes the drive from whatever is using it: on Linux nothing is, or it wouldn't have opened.
    pub fn claim(&mut self) -> Result<(), String> {
        Ok(())
    }

    /// Lets the system see what is on the drive now: Linux looks when a drive that was written to is
    /// closed.
    pub fn release(self) {}
}

impl Drive for OpenDrive {
    fn size(&self) -> u64 {
        self.size
    }

    fn write(&mut self, at: u64, data: &[u8]) -> Result<(), String> {
        let b = &mut self.through[self.start..self.start + data.len()];
        b.copy_from_slice(data);
        self.file.write_all_at(b, at).map_err(|e| format!("writing the drive: {e}"))
    }

    fn flush(&mut self) -> Result<(), String> {
        self.file.sync_all().map_err(|e| format!("writing the drive: {e}"))
    }

    fn read(&mut self, at: u64, into: &mut [u8]) -> Result<(), String> {
        let b = &mut self.through[self.start..self.start + into.len()];
        self.file.read_exact_at(b, at).map_err(|e| e.to_string())?;
        into.copy_from_slice(b);
        Ok(())
    }
}

/// Fills `into` with random bytes from the system.
pub fn random(into: &mut [u8]) -> Result<(), String> {
    use std::io::Read;
    let read = File::open("/dev/urandom").and_then(|mut f| f.read_exact(into));
    read.map_err(|e| format!("/dev/urandom: {e}"))
}
