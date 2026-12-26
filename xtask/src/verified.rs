// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Boot tests of verified boot (docs/design/0042-releases-people-can-trust.md, section 5): that the
//! loader starts nothing that was changed, says why, and falls back on the other slot. Each takes
//! a boot image, changes it on the disk as a failing stick or an attacker would, and watches what
//! the loader says. The kernel is never waited for, so each takes seconds.

use crate::{image, qemu};
use pbr_crypto::sha2::Sha512;
use pbr_slots::State;
use pbr_writer::write::{Drive, write};
use std::fs;
use std::path::Path;
use std::time::Duration;

/// What the loader says when it starts a kernel, and when it can't.
const STARTING: &str = "Starting PrettyBigRock";
const REFUSED: &str = "PrettyBigRock can't start";

/// A way to change an image, and what the loader must then say.
struct Case {
    name: &'static str,
    change: fn(&mut [u8], &str) -> Result<(), String>,
    says: &'static [&'static str],
    starts: bool,
    /// What it must say at the start after that, from the disk as the first left it.
    then: &'static [&'static str],
}

const CASES: &[Case] = &[
    Case {
        name: "a program changed",
        change: |disk, arch| {
            // The last byte of this processor's start-up archive, far from anything that would
            // be noticed otherwise.
            let (at, len) = file(disk, &format!("PBR/A/{arch}/startup.arc"))?;
            disk[at + len - 1] ^= 1;
            Ok(())
        },
        says: &["Slot A can't be started", "startup.arc: a file isn't what the manifest says"],
        starts: false,
        then: &[],
    },
    Case {
        name: "the kernel changed",
        change: |disk, arch| {
            let (at, len) = file(disk, &format!("PBR/A/{arch}/kernel.elf"))?;
            disk[at + len / 2] ^= 0x80;
            Ok(())
        },
        says: &["Slot A can't be started", "kernel.elf: a file isn't what the manifest says"],
        starts: false,
        then: &[],
    },
    Case {
        name: "the manifest changed",
        change: |disk, _| {
            // A hash made to fit a changed file is the clever version of the first two: any
            // change at all to the manifest does as well.
            let (at, len) = file(disk, "PBR/A/manifest")?;
            let digit = &mut disk[at + len - 100];
            *digit = if *digit == b'0' { b'1' } else { b'0' };
            Ok(())
        },
        says: &["its manifest: it has no good ed25519 signature by a trusted key"],
        starts: false,
        then: &[],
    },
    Case {
        name: "only one kind of signature",
        change: |disk, _| {
            // The second line's algorithm becomes one this loader doesn't know.
            let (at, len) = file(disk, "PBR/A/manifest.sig")?;
            let text = &disk[at..at + len];
            let name = b"slh-dsa-shake-256s";
            let i = text.windows(name.len()).position(|w| w == name).ok_or("no such line")?;
            disk[at + i] = b'x';
            Ok(())
        },
        says: &["its manifest: it has no good slh-dsa-shake-256s signature by a trusted key"],
        starts: false,
        then: &[],
    },
    Case {
        name: "slot A gone, and B good",
        change: |disk, _| {
            let at = entry(disk, "PBR/A")?;
            disk[at] = b'B';
            Ok(())
        },
        says: &["Slot A can't be started", "Slot B: PrettyBigRock", "signed and whole"],
        starts: true,
        then: &[],
    },
    Case {
        name: "an update waiting",
        change: |disk, _| {
            // Slot B holds the same system as A: its folder is A's.
            twin(disk, "PBR/A", b"B          ")?;
            image::write_state(disk, &State::new().installed());
            Ok(())
        },
        says: &["Slot B: PrettyBigRock", "an update, signed and whole; trying it once"],
        starts: true,
        // It was stopped before it came to a good start, as if it had hung.
        then: &["The update in slot B didn't come to a good start", "Slot A: PrettyBigRock"],
    },
    Case {
        name: "an update that isn't whole",
        change: |disk, _| {
            // Slot B is a folder with no manifest in it.
            twin(disk, "EFI/BOOT", b"B          ")?;
            image::write_state(disk, &State::new().installed());
            Ok(())
        },
        says: &["Slot B can't be started: manifest can't be read", "Slot A: PrettyBigRock"],
        starts: true,
        then: &["Slot A: PrettyBigRock"],
    },
];

/// Adds an entry `name` to the folder `PBR`, for the folder at `path`.
fn twin(disk: &mut [u8], path: &str, name: &[u8; 11]) -> Result<(), String> {
    let from = entry(disk, path)?;
    let mut copy: [u8; 32] = disk[from..from + 32].try_into().map_err(|_| "an entry")?;
    copy[..11].copy_from_slice(name);
    // The entries of `PBR` start with `.` and fit in one sector, zeros after the last.
    let folder = Fat::on(disk).cluster(first_cluster(disk, entry(disk, "PBR")?));
    let free = (0..16).map(|i| folder + 32 * i).find(|e| disk[*e] == 0).ok_or("no room")?;
    disk[free..free + 32].copy_from_slice(&copy);
    Ok(())
}

/// Runs every case on one configuration, from `boot`, an image that starts.
pub fn test(cfg: &qemu::Config, boot: &Path, work: &Path) -> Result<(), String> {
    let good = fs::read(boot).map_err(|e| format!("{}: {e}", boot.display()))?;
    let path = work.join("verified.img");
    for case in CASES {
        let fail = |why: String| format!("verified boot, {}: {why}", case.name);
        let mut disk = good.clone();
        (case.change)(&mut disk, cfg.arch).map_err(fail)?;
        image::write_sparse(&path, &disk).map_err(fail)?;
        for (says, starts, fresh) in [(case.says, case.starts, true), (case.then, true, false)] {
            if says.is_empty() {
                continue;
            }
            let until = [STARTING, REFUSED];
            let said = qemu::says(
                cfg,
                &path,
                work,
                &until,
                Duration::from_secs(300),
                fresh,
                Duration::ZERO,
            );
            let said = said.map_err(fail)?;
            for line in says {
                if !said.contains(line) {
                    return Err(fail(format!("the loader didn't say \"{line}\", but:\n{said}")));
                }
            }
            if said.contains(STARTING) != starts {
                let did = if starts { "started nothing" } else { "started it" };
                return Err(fail(format!("the loader {did}:\n{said}")));
            }
        }
    }
    let _ = fs::remove_file(&path);
    Ok(())
}

/// A drive in memory, for the image writer.
struct Stick(Vec<u8>);

impl Drive for Stick {
    fn size(&self) -> u64 {
        self.0.len() as u64
    }
    fn write(&mut self, at: u64, data: &[u8]) -> Result<(), String> {
        self.0[at as usize..at as usize + data.len()].copy_from_slice(data);
        Ok(())
    }
    fn flush(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn read(&mut self, at: u64, into: &mut [u8]) -> Result<(), String> {
        into.copy_from_slice(&self.0[at as usize..at as usize + into.len()]);
        Ok(())
    }
}

/// A disk made by the image writer (`tools/writer`, note 0042, section 8) starts. It is larger than the
/// image, as sticks are, and its IDs are its own: the loader tells the system the ID of the
/// partition it came from, and the storage service must find that one among the disks.
/// (`boot` is an ordinary system: the self-test's waits for a runner to press keys for it.)
pub fn written(cfg: &qemu::Config, boot: &Path, work: &Path) -> Result<(), String> {
    let fail = |why: String| format!("a disk from the image writer: {why}");
    let image = fs::read(boot).map_err(|e| fail(format!("{}: {e}", boot.display())))?;
    let mut stick = Stick(vec![0; image.len() + (3 << 20) + 9 * 512]);
    // Not random, so that each run is the same: they need only differ from the image's.
    let mut next = 0;
    let ids = |b: &mut [u8]| {
        next += 1;
        b.fill(next);
        Ok(())
    };
    let sha512 = Sha512::digest(&image);
    write(&mut stick, &mut &*image, image.len() as u64, &sha512, ids, |_, _| true).map_err(fail)?;
    if stick.0[..1 << 20] == image[..1 << 20] {
        return Err(fail("it has the image's own IDs".into()));
    }
    let path = work.join("written.img");
    image::write_sparse(&path, &stick.0).map_err(fail)?;
    let until = ["is the one the machine started from", REFUSED];
    let limit = Duration::from_secs(300);
    let said = qemu::says(cfg, &path, work, &until, limit, true, Duration::ZERO).map_err(fail)?;
    if !said.contains(until[0]) {
        return Err(fail(format!("the system didn't find it:\n{said}")));
    }
    let _ = fs::remove_file(&path);
    Ok(())
}

/// An update that starts, but whose display server ends each time (`image`). The text shell comes up
/// in the desktop's place and works, which must not pass for a good start: the next start is the
/// system before it.
pub fn broken_update(cfg: &qemu::Config, image: &Path, work: &Path) -> Result<(), String> {
    eprintln!("  (an update that breaks the desktop)");
    let fail = |why: String| format!("an update that breaks the desktop: {why}");
    let path = work.join("broken-update.img");
    fs::copy(image, &path).map_err(|e| fail(e.to_string()))?;
    let run = |until: &str, fresh, after| {
        qemu::says(cfg, &path, work, &[until], Duration::from_secs(300), fresh, after)
    };
    // Longer than the minute after which a good start would be recorded.
    let said = run("be a good one", true, Duration::from_secs(80)).map_err(fail)?;
    let expected = ["Slot B: PrettyBigRock", "trying it once", "the console is started"];
    if let Some(missing) = expected.iter().find(|l| !said.contains(**l)) {
        return Err(fail(format!("it didn't say \"{missing}\", but:\n{said}")));
    }
    if said.contains("a good start") {
        return Err(fail(format!("it was found good:\n{said}")));
    }
    let said = run(STARTING, false, Duration::ZERO).map_err(fail)?;
    if !said.contains("The update in slot B didn't come to a good start")
        || !said.contains("Slot A: PrettyBigRock")
    {
        return Err(fail(format!("it wasn't taken back:\n{said}")));
    }
    let _ = fs::remove_file(&path);
    Ok(())
}

/// Where on the disk the directory entry of `path`, on the EFI system partition, is.
fn entry(disk: &[u8], path: &str) -> Result<usize, String> {
    let fat = Fat::on(disk);
    let mut cluster = fat.root;
    let mut at = 0;
    for part in path.split('/') {
        let name = image::short_name(&part.to_ascii_uppercase())?;
        let mut c = cluster;
        at = loop {
            let start = fat.cluster(c);
            let mut entries = (0..fat.cluster_bytes / 32).map(|i| start + 32 * i);
            if let Some(e) = entries.find(|e| disk[*e..*e + 11] == name) {
                break e;
            }
            c = fat.next(disk, c).ok_or_else(|| format!("{path} isn't on the image"))?;
        };
        cluster = first_cluster(disk, at);
    }
    Ok(at)
}

/// Where a file's bytes are, and how many. (The image writer keeps every file in one piece.)
pub fn file(disk: &[u8], path: &str) -> Result<(usize, usize), String> {
    let e = entry(disk, path)?;
    let len = u32::from_le_bytes([disk[e + 28], disk[e + 29], disk[e + 30], disk[e + 31]]);
    Ok((Fat::on(disk).cluster(first_cluster(disk, e)), len as usize))
}

fn first_cluster(disk: &[u8], e: usize) -> u32 {
    let half = |o: usize| u32::from(u16::from_le_bytes([disk[e + o], disk[e + o + 1]]));
    half(20) << 16 | half(26)
}

/// Just enough of the EFI system partition's FAT32 to find a file on it.
struct Fat {
    table: usize,
    data: usize,
    cluster_bytes: usize,
    root: u32,
}

impl Fat {
    fn on(disk: &[u8]) -> Fat {
        let v = image::ESP_START as usize * 512;
        let word = |o: usize| usize::from(u16::from_le_bytes([disk[v + o], disk[v + o + 1]]));
        let long = |o: usize| word(o) + (word(o + 2) << 16);
        let table = v + word(14) * 512;
        Fat {
            table,
            data: table + usize::from(disk[v + 16]) * long(36) * 512,
            cluster_bytes: usize::from(disk[v + 13]) * 512,
            root: long(44) as u32,
        }
    }

    fn cluster(&self, c: u32) -> usize {
        self.data + (c as usize - 2) * self.cluster_bytes
    }

    fn next(&self, disk: &[u8], c: u32) -> Option<u32> {
        let at = self.table + 4 * c as usize;
        let n = u32::from_le_bytes([disk[at], disk[at + 1], disk[at + 2], disk[at + 3]]);
        (n & 0x0FFF_FFFF < 0x0FFF_FFF8).then_some(n & 0x0FFF_FFFF)
    }
}
