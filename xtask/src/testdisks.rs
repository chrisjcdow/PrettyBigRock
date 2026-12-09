// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The disks the boot tests attach for the storage service's tests
//! (docs/design/0018-supervision-shell-and-m5-tests.md, section 7, test 2):
//! - `test-mbr.img`: an MBR, a RockFS volume labelled `Data` (8 MiB from 1 MiB) and a FAT32
//!   volume labelled `USB` (34 MiB);
//! - `test-gpt.img`: a GPT, a RockFS volume labelled `Home` (24 MiB) and a FAT32 volume (34 MiB)
//!   typed as basic data, labelled `PICTURES`. `Home` is also the system volume for the users
//!   and sandbox tests (note 0018, section 7, test 6): see [`SYSTEM`];
//! - `test-empty.img`: 2 MiB of zeros.
//!
//! RockFS volumes are formatted by `tools/rockfs.py`, the independent Python implementation, so
//! the storage service's identification is checked against a second writer. FAT32 volumes come
//! from the build tool's own writer (`image::fat32`).

use crate::{datadisk, image};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const SECTOR: usize = 512;
const MIB: u64 = 2048; // sectors

/// Where the MBR test disk's volumes are: (start, sectors).
pub const MBR_ROCKFS: (u64, u64) = (MIB, 8 * MIB);
pub const MBR_FAT: (u64, u64) = (9 * MIB, 34 * MIB);
/// A partition no filesystem server uses (its contents are zeros, so it counts as empty), for
/// the storage test's raw writes: writing under a mounted filesystem would damage it.
pub const MBR_RAW: (u64, u64) = (43 * MIB, 4 * MIB);
/// And the GPT test disk's. `Home` holds the test users' files, the desktop boot's two
/// screenshots among them: 1.5 MiB each of a real desktop (4 MiB was enough only while every
/// screenshot was black, until 9 December 2026).
pub const GPT_ROCKFS: (u64, u64) = (MIB, 24 * MIB);
pub const GPT_FAT: (u64, u64) = (25 * MIB, 34 * MIB);

/// A README on each FAT32 test volume, so it isn't empty.
const README: &[u8] = b"A FAT32 test volume for PrettyBigRock's storage tests.\n";

/// Formats `sectors` sectors of `path` from `start` as RockFS, with `tools/rockfs.py`.
fn rockfs(path: &Path, start: u64, sectors: u64, label: &str) -> Result<(), String> {
    let tools = concat!(env!("CARGO_MANIFEST_DIR"), "/../tools");
    let script = format!(
        "import sys; sys.path.insert(0, {tools:?}); import rockfs\n\
         with open({p:?}, 'r+b') as f: rockfs.format_volume(f, {o}, {l}, {label:?})",
        p = path.display().to_string(),
        o = start * SECTOR as u64,
        l = sectors * SECTOR as u64,
    );
    let st = Command::new("python3")
        .args(["-I", "-c", &script])
        .status()
        .map_err(|e| format!("running python3: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("tools/rockfs.py couldn't format {}", path.display()))
    }
}

/// What the GPT disk's RockFS volume holds, making it a system volume (note 0017, section 2):
/// two users, `chris` (an administrator) and `alice`, their rules and homes, and a few files
/// the sandbox test's app looks for. (Path, contents; `None` for a folder.) The root program's
/// sandbox test (`services/root/src/sandboxtest.rs`) relies on exactly this.
pub const SYSTEM: &[(&str, Option<&str>)] = &[
    ("System", None),
    (
        "System/users.txt",
        Some("# PrettyBigRock users\nuser chris admin \"Chris\"\nuser alice standard \"Alice\"\n"),
    ),
    ("System/rules", None),
    (
        "System/rules/chris.txt",
        Some(
            "# The sandbox test's app may not be trusted, nor have music.\ndistrust sandboxed\ndeny sandboxed music\n",
        ),
    ),
    ("System/rules/alice.txt", Some("")),
    ("Users", None),
    ("Users/chris", None),
    ("Users/chris/Documents", None),
    ("Users/chris/Documents/a.txt", Some("hello")),
    ("Users/chris/Pictures", None),
    ("Users/chris/Pictures/p.png", Some("not really a picture")),
    ("Users/chris/Music", None),
    ("Users/chris/Music/m.ogg", Some("not really music")),
    ("Users/chris/Videos", None),
    ("Users/chris/Downloads", None),
    ("Users/chris/Notes", None),
    ("Users/chris/Notes/todo.txt", Some("write M5")),
    ("Users/chris/Secret", None),
    ("Users/chris/Secret/s.txt", Some("nobody else may read this")),
    // The desktop's own folder (note 0024, section 4), with its screen arrangement: the desktop
    // boot's second screen at 2x, right of the first (note 0026, section 6).
    ("Users/chris/Apps", None),
    ("Users/chris/Apps/desktop", None),
    ("Users/chris/Apps/desktop/screens.txt", Some(SCREENS)),
    ("Users/alice", None),
    ("Users/alice/Documents", None),
    ("Users/alice/Documents/diary.txt", Some("Alice's diary")),
    ("Users/alice/Pictures", None),
    ("Users/alice/Pictures/q.png", Some("Alice's picture")),
    ("Users/alice/Music", None),
    ("Users/alice/Videos", None),
    ("Users/alice/Downloads", None),
];

/// The desktop's `screens.txt` on the test system volume: for the two virtio-gpu machines, the
/// first screen (1280 x 800) main, the second at 2x beside it. Other machines' screens aren't
/// named, so it changes nothing for them.
pub const SCREENS: &str = "# The desktop boot's screens (xtask/src/testdisks.rs)\nscreen \"RHT-1234-00000000 Virtual-1\" at 0,0 scale 100 main\nscreen \"RHT-1234-00000000 Virtual-2\" at 1280,0 scale 200\n";

/// Puts [`SYSTEM`] on the RockFS volume in `path` (a disk with one), with `tools/rockfs.py`.
fn system_volume(path: &Path) -> Result<(), String> {
    let tools = concat!(env!("CARGO_MANIFEST_DIR"), "/../tools");
    let mut script = format!(
        "import sys; sys.path.insert(0, {tools:?}); import rockfs\nv = rockfs.Volume({p:?})\n",
        p = path.display().to_string()
    );
    for (name, data) in SYSTEM {
        script.push_str(&match data {
            None => format!("v.create({name:?}, rockfs.T_DIR)\n"),
            Some(d) => format!("v.create({name:?}, rockfs.T_FILE, {d:?}.encode())\n"),
        });
    }
    script.push_str("v.close()\n");
    let st = Command::new("python3")
        .args(["-I", "-c", &script])
        .status()
        .map_err(|e| format!("running python3: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("tools/rockfs.py couldn't set up the system volume on {}", path.display()))
    }
}

fn put(disk: &mut [u8], sector: u64, bytes: &[u8]) {
    let at = sector as usize * SECTOR;
    disk[at..at + bytes.len()].copy_from_slice(bytes);
}

/// An MBR entry: type, first sector, sectors.
fn mbr_entry(disk: &mut [u8], i: usize, kind: u8, start: u64, len: u64) {
    let e = 446 + 16 * i;
    disk[e + 4] = kind;
    disk[e + 8..e + 12].copy_from_slice(&(start as u32).to_le_bytes());
    disk[e + 12..e + 16].copy_from_slice(&(len as u32).to_le_bytes());
    disk[510] = 0x55;
    disk[511] = 0xAA;
}

/// Writes the MBR test disk.
pub fn mbr_disk(path: &Path) -> Result<(), String> {
    let total = MBR_RAW.0 + MBR_RAW.1;
    let mut disk = vec![0u8; total as usize * SECTOR];
    mbr_entry(&mut disk, 0, 0x7F, MBR_ROCKFS.0, MBR_ROCKFS.1);
    mbr_entry(&mut disk, 1, 0x0C, MBR_FAT.0, MBR_FAT.1);
    mbr_entry(&mut disk, 2, 0xDA, MBR_RAW.0, MBR_RAW.1); // 0xDA: "non-filesystem data"
    let fat =
        image::fat32_labelled(&[("README.TXT", README)], MBR_FAT.0, MBR_FAT.1, b"USB        ")?;
    put(&mut disk, MBR_FAT.0, &fat);
    fs::write(path, &disk).map_err(|e| format!("writing {}: {e}", path.display()))?;
    rockfs(path, MBR_ROCKFS.0, MBR_ROCKFS.1, "Data")
}

/// Writes the GPT test disk.
pub fn gpt_disk(path: &Path) -> Result<(), String> {
    let total = GPT_FAT.0 + GPT_FAT.1 + MIB; // room for the backup GPT
    let mut disk = vec![0u8; total as usize * SECTOR];
    image::protective_mbr(&mut disk[..SECTOR], total);
    let parts: [image::GptPart<'_>; 2] = [
        (
            "03971446-6A02-47DC-BB5F-6A7572E5247C", // RockFS
            "7B2E5C10-0000-4000-8000-524F434B4653",
            GPT_ROCKFS.0,
            GPT_ROCKFS.1,
            "Home",
        ),
        (
            "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7", // basic data
            "7B2E5C11-0000-4000-8000-464154333220",
            GPT_FAT.0,
            GPT_FAT.1,
            "Pictures",
        ),
    ];
    image::gpt_table(&mut disk, total, &parts);
    let fat =
        image::fat32_labelled(&[("README.TXT", README)], GPT_FAT.0, GPT_FAT.1, b"PICTURES   ")?;
    put(&mut disk, GPT_FAT.0, &fat);
    fs::write(path, &disk).map_err(|e| format!("writing {}: {e}", path.display()))?;
    rockfs(path, GPT_ROCKFS.0, GPT_ROCKFS.1, "Home")?;
    system_volume(path)
}

/// Where the foreign disk's volumes are (note 0031, section 3): (start, sectors).
pub const FOREIGN_ROCKFS: (u64, u64) = (MIB, 4 * MIB);
pub const FOREIGN_FAT: (u64, u64) = (5 * MIB, 34 * MIB);
pub const FOREIGN_OTHER: (u64, u64) = (39 * MIB, 2 * MIB);
/// Its file name, and the copy of its bytes it is compared with after each boot.
pub const FOREIGN_DISK: &str = "test-foreign.img";
pub const FOREIGN_COPY: &str = "test-foreign.orig";

/// Writes the foreign disk, the stand-in for a disk inside someone else's machine that
/// PrettyBigRock must not write to (note 0030, section 6; note 0031, section 3): a GPT with a
/// RockFS volume left as if the power had gone (its "cleanly shut down" mark unset), a FAT32
/// volume with its "dirty" bit set, and a partition of a kind PrettyBigRock doesn't know,
/// filled with a pattern, as an NTFS one would be. Every one of those invites a filesystem to
/// tidy up; the runner checks afterwards that not one byte changed ([`check_foreign`]).
pub fn foreign_disk(path: &Path) -> Result<(), String> {
    let total = FOREIGN_OTHER.0 + FOREIGN_OTHER.1 + MIB;
    let mut disk = vec![0u8; total as usize * SECTOR];
    image::protective_mbr(&mut disk[..SECTOR], total);
    let parts: [image::GptPart<'_>; 3] = [
        (
            "03971446-6A02-47DC-BB5F-6A7572E5247C", // RockFS
            "F0E1D2C3-0000-4000-8000-464F5245494E",
            FOREIGN_ROCKFS.0,
            FOREIGN_ROCKFS.1,
            "Theirs",
        ),
        (
            "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7", // basic data
            "F0E1D2C4-0000-4000-8000-464F5245494E",
            FOREIGN_FAT.0,
            FOREIGN_FAT.1,
            "Photos",
        ),
        (
            "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7", // basic data, as Windows marks NTFS
            "F0E1D2C5-0000-4000-8000-464F5245494E",
            FOREIGN_OTHER.0,
            FOREIGN_OTHER.1,
            "Windows",
        ),
    ];
    image::gpt_table(&mut disk, total, &parts);
    let mut fat = image::fat32_labelled(
        &[("README.TXT", b"Someone else's photos.\n")],
        FOREIGN_FAT.0,
        FOREIGN_FAT.1,
        b"PHOTOS     ",
    )?;
    // The "dirty" bit: bit 27 of FAT entry 1 is set when the volume was unmounted cleanly, so
    // it is cleared in both copies of the table.
    let reserved = u16::from_le_bytes([fat[14], fat[15]]) as usize;
    let fat_sectors = u32::from_le_bytes([fat[36], fat[37], fat[38], fat[39]]) as usize;
    for copy in 0..2 {
        let at = (reserved + copy * fat_sectors) * SECTOR + 4;
        let entry = u32::from_le_bytes([fat[at], fat[at + 1], fat[at + 2], fat[at + 3]]);
        fat[at..at + 4].copy_from_slice(&(entry & !0x0800_0000).to_le_bytes());
    }
    put(&mut disk, FOREIGN_FAT.0, &fat);
    let other: Vec<u8> = (0..FOREIGN_OTHER.1 as usize * SECTOR).map(|i| (i % 251) as u8).collect();
    put(&mut disk, FOREIGN_OTHER.0, &other);
    fs::write(path, &disk).map_err(|e| format!("writing {}: {e}", path.display()))?;
    rockfs(path, FOREIGN_ROCKFS.0, FOREIGN_ROCKFS.1, "Theirs")?;
    // The RockFS superblock's `state` (bytes 76 to 79) is 0 once shut down cleanly; 1 says it
    // was in use. Its checksum (bytes 1020 to 1023) covers it, so that is written again.
    let mut disk = fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let sb = FOREIGN_ROCKFS.0 as usize * SECTOR;
    disk[sb + 76..sb + 80].copy_from_slice(&1u32.to_le_bytes());
    let sum = pbr_crc::crc32(&disk[sb..sb + 1020]);
    disk[sb + 1020..sb + 1024].copy_from_slice(&sum.to_le_bytes());
    fs::write(path, &disk).map_err(|e| format!("writing {}: {e}", path.display()))?;
    fs::write(path.with_file_name(FOREIGN_COPY), &disk)
        .map_err(|e| format!("writing the foreign disk's copy: {e}"))
}

/// After a boot: the foreign disk must be exactly as it was made. Names the first sector that
/// differs.
pub fn check_foreign(work: &Path) -> Result<(), String> {
    let now = fs::read(work.join(FOREIGN_DISK)).map_err(|e| format!("the foreign disk: {e}"))?;
    let was = fs::read(work.join(FOREIGN_COPY)).map_err(|e| format!("its copy: {e}"))?;
    if now.len() != was.len() {
        return Err(format!("the foreign disk changed size ({} to {})", was.len(), now.len()));
    }
    match now.chunks(SECTOR).zip(was.chunks(SECTOR)).position(|(a, b)| a != b) {
        None => Ok(()),
        Some(sector) => Err(format!("the foreign disk was written to: sector {sector} changed")),
    }
}

/// The Roxy-like configuration's boot disk (docs/design/0031-stick-tests-and-stages.md,
/// section 3): a USB stick made from the test boot image, attached writable.
pub const STICK: &str = "test-stick.img";
/// The label of the stick's third partition in the self-test boot, which has no users on it:
/// the users service then falls back to the test GPT disk's `Home`, which the self-test's
/// other tests rely on (note 0031, Changes).
pub const STICK_LABEL: &str = "Stick";
/// What the stick's third partition holds in the self-test boot: a file the storage self-test
/// reads, and a folder for what it writes.
const STICK_FILES: &[(&str, Option<&str>)] =
    &[("Stick", None), ("Stick/hello.txt", Some("Read from a USB stick.\n"))];

/// Makes the test stick in `work` from `boot` (the boot image the test runs), for the
/// Roxy-like configuration. For the self-test boot (`users` false) its third partition is a
/// RockFS volume labelled [`STICK_LABEL`] with no users; for the desktop boot it is a system
/// volume labelled `Home` with [`SYSTEM`], which the users service must choose over the test
/// GPT disk's own `Home` because the machine started from the stick (note 0030, section 7).
pub fn stick(work: &Path, boot: &Path, users: bool) -> Result<PathBuf, String> {
    let image = fs::read(boot).map_err(|e| format!("reading {}: {e}", boot.display()))?;
    let mut disk = image::stick_from(&image, pbr_manifest::VERSION)?;
    let files: Vec<datadisk::Entry> = if users { SYSTEM } else { STICK_FILES }
        .iter()
        .map(|(p, d)| (String::from(*p), d.map(|t| t.as_bytes().to_vec())))
        .collect();
    let label = if users { "Home" } else { STICK_LABEL };
    let volume = datadisk::volume_with(image::SYSTEM_SECTORS * SECTOR as u64, label, &files)?;
    let at = image::SYSTEM_START as usize * SECTOR;
    disk[at..at + volume.len()].copy_from_slice(&volume);
    let path = work.join(STICK);
    image::write_sparse(&path, &disk)?;
    Ok(path)
}

/// The test disks [`make`] made in `work`, as they are now.
pub fn paths(work: &Path) -> Vec<PathBuf> {
    vec![work.join(MBR_DISK), work.join(GPT_DISK), work.join("test-empty.img")]
}

/// The MBR disk's file name (the boot tests attach it writable and check it afterwards).
pub const MBR_DISK: &str = "test-mbr.img";
/// The GPT disk's file name (attached writable too: its `Home` volume is the system volume,
/// which the shell test changes and the runner checks afterwards).
pub const GPT_DISK: &str = "test-gpt.img";

/// Writes every storage test disk into `work`, and returns their paths.
pub fn make(work: &Path) -> Result<Vec<PathBuf>, String> {
    let (mbr, gpt, empty) = (work.join(MBR_DISK), work.join(GPT_DISK), work.join("test-empty.img"));
    mbr_disk(&mbr)?;
    gpt_disk(&gpt)?;
    fs::write(&empty, vec![0u8; MIB as usize * 2 * SECTOR]).map_err(|e| format!("{e}"))?;
    Ok(vec![mbr, gpt, empty])
}

#[cfg(test)]
mod tests {
    use super::*;
    use pbr_partition::{Filesystem, Table};

    struct File(Vec<u8>);

    impl pbr_partition::Disk for File {
        fn sectors(&self) -> u64 {
            (self.0.len() / SECTOR) as u64
        }
        fn read(&mut self, sector: u64, buf: &mut [u8]) -> Result<(), pbr_partition::ReadError> {
            let at = sector as usize * SECTOR;
            buf.copy_from_slice(&self.0[at..at + buf.len()]);
            Ok(())
        }
    }

    /// The test disks are what the storage self-test expects, as `lib/partition` reads them:
    /// a check of both against each other, and of `tools/rockfs.py`'s formatting.
    #[test]
    fn the_test_disks() {
        let dir = std::env::temp_dir().join(format!("pbr-testdisks-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let paths = make(&dir).unwrap();
        let scan = |p: &Path| pbr_partition::scan(&mut File(fs::read(p).unwrap())).unwrap();
        let summary = |s: &pbr_partition::Scan| -> Vec<(u32, u64, u64, Filesystem, String)> {
            s.volumes
                .iter()
                .map(|v| (v.partition, v.start, v.sectors, v.filesystem, v.label.clone()))
                .collect()
        };
        let m = scan(&paths[0]);
        assert_eq!(m.table, Table::Mbr);
        assert_eq!(
            summary(&m),
            [
                (1, MBR_ROCKFS.0, MBR_ROCKFS.1, Filesystem::RockFs, "Data".into()),
                (2, MBR_FAT.0, MBR_FAT.1, Filesystem::Fat32, "USB".into()),
                (3, MBR_RAW.0, MBR_RAW.1, Filesystem::Empty, String::new()),
            ]
        );
        let g = scan(&paths[1]);
        assert_eq!((g.table, g.problems.clone()), (Table::Gpt, vec![]));
        assert_eq!(
            summary(&g),
            [
                (1, GPT_ROCKFS.0, GPT_ROCKFS.1, Filesystem::RockFs, "Home".into()),
                (2, GPT_FAT.0, GPT_FAT.1, Filesystem::Fat32, "PICTURES".into()),
            ]
        );
        let e = scan(&paths[2]);
        assert_eq!(summary(&e), [(0, 0, 2 * MIB, Filesystem::Empty, String::new())]);
        // Linux's own checker finds both FAT32 volumes sound (when it's installed).
        if Command::new("fsck.fat").arg("--help").output().is_ok() {
            for (disk, (start, sectors)) in [(&paths[0], MBR_FAT), (&paths[1], GPT_FAT)] {
                let bytes = fs::read(disk).unwrap();
                let part = dir.join("part.img");
                let at = start as usize * SECTOR;
                fs::write(&part, &bytes[at..at + sectors as usize * SECTOR]).unwrap();
                let out = Command::new("fsck.fat").arg("-n").arg(&part).output().unwrap();
                assert!(
                    out.status.success(),
                    "fsck.fat -n on {}:\n{}",
                    disk.display(),
                    String::from_utf8_lossy(&out.stdout)
                );
            }
        } else {
            println!("the_test_disks: fsck.fat isn't installed; the FAT32 volumes weren't checked");
        }

        // The foreign disk: its three volumes, the RockFS one marked as not shut down cleanly
        // (and still sound otherwise: its checksum was written again), and the check that
        // compares it with its copy.
        let foreign = dir.join(FOREIGN_DISK);
        foreign_disk(&foreign).unwrap();
        let f = scan(&foreign);
        assert_eq!((f.table, f.problems.clone()), (Table::Gpt, vec![]));
        assert_eq!(
            summary(&f),
            [
                (1, FOREIGN_ROCKFS.0, FOREIGN_ROCKFS.1, Filesystem::RockFs, "Theirs".into()),
                (2, FOREIGN_FAT.0, FOREIGN_FAT.1, Filesystem::Fat32, "PHOTOS".into()),
                (3, FOREIGN_OTHER.0, FOREIGN_OTHER.1, Filesystem::Unknown, String::new()),
            ]
        );
        let bytes = fs::read(&foreign).unwrap();
        let sb = FOREIGN_ROCKFS.0 as usize * SECTOR;
        assert_eq!(bytes[sb + 76..sb + 80], 1u32.to_le_bytes(), "RockFS left in use");
        assert_eq!(check_foreign(&dir), Ok(()));
        let mut changed = bytes.clone();
        changed[FOREIGN_FAT.0 as usize * SECTOR + 3 * SECTOR + 7] ^= 1;
        fs::write(&foreign, &changed).unwrap();
        let why = check_foreign(&dir).unwrap_err();
        assert!(why.contains(&format!("sector {}", FOREIGN_FAT.0 + 3)), "{why}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The system volume is written as [`SYSTEM`] says, and checks clean with `rockfs.py`.
    #[test]
    fn the_system_volume() {
        let dir = std::env::temp_dir().join(format!("pbr-system-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gpt.img");
        gpt_disk(&path).unwrap();
        let rockfs = concat!(env!("CARGO_MANIFEST_DIR"), "/../tools/rockfs.py");
        let run = |args: &[&str]| {
            let out = Command::new("python3")
                .arg("-I")
                .arg(rockfs)
                .arg(&path)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "rockfs.py {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };
        run(&["check"]);
        for (name, data) in SYSTEM {
            if let Some(d) = data {
                assert_eq!(run(&["cat", name]), *d, "{name}");
            }
        }
        assert!(run(&["ls", "Users/chris"]).contains("Secret"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
