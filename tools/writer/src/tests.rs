// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The writer against drives that fail, images that change, and computers with disks that must be
//! left alone.

use super::*;
use pbr_crc::crc32;
use pbr_partition::Problem;
use pbr_release::{Manifest, SigningKeys, Trust};
use pbr_writer::ids;
use std::fs;

/// A drive in memory.
struct Pretend {
    holds: Vec<u8>,
    /// How many more writes work before it is pulled out.
    writes: usize,
    /// A byte that is never stored right.
    broken: Option<usize>,
}

impl Pretend {
    fn new(holds: Vec<u8>) -> Pretend {
        Pretend { holds, writes: usize::MAX, broken: None }
    }

    fn scan(&self) -> pbr_partition::Scan {
        struct Bytes<'a>(&'a [u8]);
        impl Disk for Bytes<'_> {
            fn sectors(&self) -> u64 {
                self.0.len() as u64 / 512
            }
            fn read(&mut self, sector: u64, buf: &mut [u8]) -> Result<(), ReadError> {
                let at = sector as usize * 512;
                buf.copy_from_slice(&self.0[at..at + buf.len()]);
                Ok(())
            }
        }
        pbr_partition::scan(&mut Bytes(&self.holds)).unwrap()
    }
}

impl Drive for Pretend {
    fn size(&self) -> u64 {
        self.holds.len() as u64
    }
    fn write(&mut self, at: u64, data: &[u8]) -> Result<(), String> {
        self.writes = self.writes.checked_sub(1).ok_or("it was pulled out")?;
        self.holds[at as usize..at as usize + data.len()].copy_from_slice(data);
        if let Some(b) = self.broken {
            self.holds[b] = 0xEE;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn read(&mut self, at: u64, into: &mut [u8]) -> Result<(), String> {
        into.copy_from_slice(&self.holds[at as usize..at as usize + into.len()]);
        Ok(())
    }
}

/// A disk of `mib` MiB with two partitions, the bytes `fill` in them, and the IDs `id`.
fn disk(mib: usize, fill: u8, id: u8) -> Vec<u8> {
    let sectors = (mib * MIB / 512) as u64;
    let mut d = vec![fill; mib * MIB];
    d[..MIB].fill(0);
    d[(mib - 1) * MIB..].fill(0);
    d[450] = 0xEE;
    d[454..458].copy_from_slice(&1u32.to_le_bytes());
    d[458..462].copy_from_slice(&(sectors as u32 - 1).to_le_bytes());
    d[510..512].copy_from_slice(&[0x55, 0xAA]);
    let mut entries = vec![0; 128 * 128];
    for (i, e) in entries.chunks_mut(128).take(2).enumerate() {
        e[..16].fill(0x77);
        e[16..32].fill(id + i as u8 + 1);
        let start = 2048 * (i as u64 + 1);
        e[32..40].copy_from_slice(&start.to_le_bytes());
        e[40..48].copy_from_slice(&(start + 2047).to_le_bytes());
    }
    for (own, other, list) in [(1, sectors - 1, 2), (sectors - 1, 1, sectors - 33)] {
        let mut h = [0; 92];
        h[..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x1_0000u32.to_le_bytes());
        h[12] = 92;
        for (at, v) in [(24, own), (32, other), (40, 34), (48, sectors - 34), (72, list)] {
            h[at..at + 8].copy_from_slice(&v.to_le_bytes());
        }
        h[56..72].fill(id);
        (h[80], h[84]) = (128, 128);
        h[88..92].copy_from_slice(&crc32(&entries).to_le_bytes());
        let sum = crc32(&h);
        h[16..20].copy_from_slice(&sum.to_le_bytes());
        let (own, list) = (own as usize * 512, list as usize * 512);
        d[own..own + 92].copy_from_slice(&h);
        d[list..list + entries.len()].copy_from_slice(&entries);
    }
    d
}

/// "Random" numbers that never repeat.
fn counting(from: u8) -> impl FnMut(&mut [u8]) -> Result<(), String> {
    let mut n = from;
    move |b| {
        n += 1;
        b.fill(n);
        Ok(())
    }
}

fn put(drive: &mut Pretend, image: &[u8], from: u8) -> Result<(), String> {
    let sha = Sha512::digest(image);
    write::write(drive, &mut &*image, image.len() as u64, &sha, counting(from), |_, _| true)
}

#[test]
fn what_is_written_is_the_image_with_ids_of_its_own() {
    let image = disk(5, 0xA5, 10);
    // On a drive of its size, a larger one, and one that isn't a whole number of MiB.
    for more in [0, 7 * MIB, 3 * MIB + 512 * 9] {
        let mut a = Pretend::new(vec![0xFF; image.len() + more]);
        put(&mut a, &image, 100).unwrap();
        let mut b = Pretend::new(vec![0xFF; image.len() + more]);
        put(&mut b, &image, 200).unwrap();
        assert_eq!(a.holds[MIB..4 * MIB], image[MIB..4 * MIB]);
        assert_eq!(a.holds[..512], image[..512], "what starts it is untouched");
        let mut ids: Vec<[u8; 16]> = Vec::new();
        for d in [&a, &b] {
            let scan = d.scan();
            assert_eq!((scan.table, scan.volumes.len()), (Table::Gpt, 2));
            assert_eq!(scan.problems, []);
            ids.push(d.holds[568..584].try_into().unwrap());
            ids.extend(scan.volumes.iter().map(|v| v.unique.unwrap()));
        }
        ids.push([10; 16]);
        let count = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), count, "every ID is new, and none is there twice");
        // The copy at the end is as good.
        if more == 0 {
            a.holds[512..1024].fill(0);
            let scan = a.scan();
            assert_eq!(
                (scan.volumes.len(), &scan.problems[..]),
                (2, &[Problem::UsedBackupGpt][..])
            );
        }
    }
}

#[test]
fn a_drive_pulled_out_at_any_moment_holds_nothing_or_everything() {
    let image = disk(5, 0xA5, 10);
    let mut whole = 0;
    for size in [5, 9] {
        for writes in 0.. {
            // It held another system before.
            let mut d = Pretend::new(disk(size, 0x5A, 50));
            d.writes = writes;
            if put(&mut d, &image, 100).is_ok() {
                whole += 1;
                break;
            }
            let scan = d.scan();
            if writes == 0 {
                assert_eq!(scan.volumes.len(), 2, "it hasn't been touched");
            } else {
                // Either nothing at all, or the old table's copy at the end until that is gone.
                let old = writes == 1 && d.holds[..MIB].iter().all(|b| *b == 0);
                assert!(scan.volumes.iter().all(|v| v.partition == 0) || old, "{writes}: {scan:?}");
            }
        }
    }
    assert_eq!(whole, 2);
}

#[test]
fn a_faulty_drive_is_found_and_left_empty() {
    let image = disk(5, 0xA5, 10);
    for broken in [700, MIB + 5, 4 * MIB - 1, 5 * MIB - 600] {
        let mut d = Pretend::new(vec![0; 6 * MIB]);
        d.broken = Some(broken);
        let e = put(&mut d, &image, 100).unwrap_err();
        assert!(e.contains(&format!("{} MiB from its start", broken / MIB)), "{e}");
        assert!(d.holds[..512].iter().all(|b| *b == 0));
    }
}

#[test]
fn a_write_that_is_stopped_leaves_nothing() {
    let image = disk(5, 0xA5, 10);
    let sha = Sha512::digest(&image);
    let mut stops = 0;
    for after in 0.. {
        let mut d = Pretend::new(disk(9, 0x5A, 50));
        let mut told = 0;
        let go_on = |_, _| {
            told += 1;
            told <= after
        };
        let done = write::write(&mut d, &mut &*image, 5 << 20, &sha, counting(1), go_on);
        match done {
            Err(e) => {
                assert!(e.contains("left empty"), "{e}");
                assert!(d.scan().volumes.iter().all(|v| v.partition == 0));
                stops += 1;
            }
            Ok(()) => break,
        }
    }
    // Three pieces between the first and the last, the end of writing, and four of the five read
    // back: after the last there is nothing left to stop.
    assert_eq!(stops, 8);
}

/// The same name can be another stick by the time it is opened. (On Linux, where a plain file can
/// stand in for the drive.)
#[cfg(target_os = "linux")]
#[test]
fn a_drive_that_was_swapped_is_not_taken() {
    let file = std::env::temp_dir().join(format!("pbr-writer-drive-{}", std::process::id()));
    fs::write(&file, []).unwrap();
    let found = |model: &str| Found {
        path: file.to_str().unwrap().into(),
        size: 1 << 20,
        model: model.into(),
        problem: None,
    };
    let e = take(&found("Ultra"), || Ok(vec![found("Other")])).err().unwrap();
    assert!(e.contains("isn't there any more"), "{e}");
    assert!(take(&found("Ultra"), || Ok(vec![found("Other"), found("Ultra")])).is_ok());
    fs::remove_file(file).unwrap();
}

#[test]
fn an_image_that_changes_or_does_not_fit_is_not_written() {
    let image = disk(5, 0xA5, 10);
    let mut changed = image.clone();
    changed[2 * MIB] ^= 1;
    let sha = Sha512::digest(&image);
    let mut d = Pretend::new(vec![0xFF; 6 * MIB]);
    let e = write::write(&mut d, &mut &*changed, 5 << 20, &sha, counting(1), |_, _| true);
    assert!(e.unwrap_err().contains("changed while"));
    assert!(d.holds[..MIB].iter().all(|b| *b == 0));

    let mut small = Pretend::new(vec![0xFF; 5 * MIB - 512]);
    assert!(put(&mut small, &image, 1).unwrap_err().contains("too small"));
    assert!(small.holds.iter().all(|b| *b == 0xFF), "it wasn't touched");
    let mut d = Pretend::new(vec![0xFF; 6 * MIB]);
    assert!(put(&mut d, &image[..5 * MIB - 512], 1).is_err());
    assert!(d.holds.iter().all(|b| *b == 0xFF));
}

#[test]
fn only_a_good_partition_table_gets_new_ids() {
    let image = disk(4, 0, 10);
    let try_it = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut i = image.clone();
        change(&mut i);
        let (head, tail) = i.split_at_mut(3 * MIB);
        ids::renew(&mut head[..MIB], tail, 4 * 2048, counting(1))
    };
    assert_eq!(try_it(&|_| ()), Ok(()));
    let end = 4 * MIB;
    // Any byte of either header or list.
    for at in [512, 512 + 60, 1024, 1024 + 200, end - 512, end - 500, end - 33 * 512 + 130] {
        assert!(try_it(&|i| i[at] ^= 1).is_err(), "byte {at}");
    }
}

/// Writes to a disk of the machine's own, `PBR_WRITER_DISK` (as `/dev/loop0` or
/// `\\.\PhysicalDrive1`) of `PBR_WRITER_BYTES` bytes, and reads it back. **It loses what it holds**, so
/// this runs only when asked for, on GitHub's machines, with a disk made for it.
#[test]
#[ignore = "it overwrites the disk that PBR_WRITER_DISK names"]
fn a_real_disk_is_written_and_read_back() {
    let path = std::env::var("PBR_WRITER_DISK").unwrap();
    let size = std::env::var("PBR_WRITER_BYTES").unwrap().parse().unwrap();
    let image = disk(8, 0xA5, 10);
    let sha = Sha512::digest(&image);
    // Twice: the second time there are partitions on it that the system may be using.
    for _ in 0..2 {
        let mut d = system::OpenDrive::open(&path, size).unwrap();
        d.claim().unwrap();
        write::write(&mut d, &mut &*image, 8 << 20, &sha, system::random, |_, _| true).unwrap();
        assert!(holds(&mut d).starts_with("with partitions: "));
        d.release();
    }
}

/// A pretend `/sys/block`: an internal disk the system runs from, a USB stick, a USB disk with an
/// encrypted partition, a card reader with nothing in it, and a loop device.
#[cfg(target_os = "linux")]
#[test]
fn only_drives_that_can_be_taken_out_are_offered() {
    let root = std::env::temp_dir().join(format!("pbr-writer-sys-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let blocks = root.join("block");
    fs::create_dir_all(&blocks).unwrap();
    let write = |p: PathBuf, text: &str| {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    };
    let disk = |name: &str, bus: &str, removable: &str, size: &str, number: usize| {
        let real = root.join("devices").join(bus).join(name);
        let files = [
            ("removable", removable),
            ("size", size),
            ("ro", "0"),
            ("dev", &format!("8:{number}")),
            ("queue/logical_block_size", "512"),
            ("device/vendor", "SanDisk "),
            ("device/model", "Ultra  "),
        ];
        for (f, text) in files {
            write(real.join(f), &format!("{text}\n"));
        }
        for part in 1..=2 {
            write(real.join(format!("{name}{part}/partition")), "1\n");
            write(real.join(format!("{name}{part}/dev")), &format!("8:{}\n", number + part));
        }
        std::os::unix::fs::symlink(&real, blocks.join(name)).unwrap();
        real
    };
    disk("sda", "pci0/ata1", "0", "2000000000", 0);
    disk("sdb", "pci0/usb2/2-1", "1", "62500000", 16);
    let locked = disk("sdc", "pci0/usb2/2-2", "0", "2000000000", 32);
    write(locked.join("sdc2/holders/dm-0/x"), "");
    write(blocks.join("dm-0/dev"), "252:0\n");
    disk("sdd", "pci0/usb2/2-3", "1", "0", 48);
    write(blocks.join("loop0/size"), "1000\n");

    let see = |mounts: &str, swaps: &str| {
        let s = System { blocks: blocks.clone(), mounts: mounts.into(), swaps: swaps.into() };
        let list = s.drives().unwrap();
        list.into_iter().map(|d| (d.path, d.problem.unwrap_or_default())).collect::<Vec<_>>()
    };
    let at = |number: &str, folder: &str, from: &str| {
        format!("36 35 {number} / {folder} rw,noatime shared:1 - ext4 {from} rw\n")
    };
    let of = |list: &[(&str, &str)]| -> Vec<(String, String)> {
        list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    };
    use system::System;
    let (sdb, sdc) = ("/dev/sdb", "/dev/sdc");
    let system = at("8:2", "/", "/dev/sda2");
    assert_eq!(see(&system, ""), of(&[(sdb, ""), (sdc, "")]));
    // One in use says so, by the device's number or its name, with spaces in the folder's name.
    let used = "it is in use: unmount /media/My stick first";
    for m in
        [at("8:17", "/media/My\\040stick", "x"), at("0:44", "/media/My\\040stick", "/dev/sdb1")]
    {
        assert_eq!(see(&(system.clone() + &m), ""), of(&[(sdb, used), (sdc, "")]));
    }
    // A computer that runs from a USB disk, through its encryption, or swaps to one, keeps it.
    assert_eq!(see(&at("252:0", "/", "/dev/mapper/x"), ""), of(&[(sdb, "")]));
    assert_eq!(see(&at("8:33", "/boot/efi", "/dev/sdc1"), ""), of(&[(sdb, "")]));
    let swaps = "Filename Type Size Used Priority\n/dev/sdc1 partition 1 0 -2\n";
    assert_eq!(see(&system, swaps), of(&[(sdb, "")]));

    let s = System { blocks: blocks.clone(), mounts: system, swaps: String::new() };
    assert_eq!(s.drives().unwrap()[0].to_string(), "SanDisk Ultra, 32 GB (/dev/sdb)");
    let _ = fs::remove_dir_all(root);
}

/// A release with one file in it: the keys that sign it, those to trust, and its list.
fn release_of(name: &str, bytes: &[u8]) -> (SigningKeys, KeyList, String) {
    let release = SigningKeys::from_seed(Trust::Release, &[1; 32]);
    let mut keys = release.public(Trust::Release).to_vec();
    keys.extend(SigningKeys::from_seed(Trust::Root, &[2; 32]).public(Trust::Root));
    let manifest = Manifest {
        version: "2.0.0".into(),
        security: 1,
        date: "2026-12-26".into(),
        keys: 1,
        files: vec![FileEntry::of(name, bytes)],
    };
    (release, KeyList { version: 1, keys }, manifest.to_text().unwrap())
}

/// A signed image in `folder`, for the window's test.
#[cfg(windows)]
pub fn signed_image(folder: &Path) -> (PathBuf, KeyList) {
    let bytes = disk(48, 0xA5, 10);
    let (release, keys, text) = release_of("rock.img", &bytes);
    fs::create_dir_all(folder).unwrap();
    fs::write(folder.join("rock.img"), bytes).unwrap();
    fs::write(folder.join("rock.manifest"), &text).unwrap();
    let signatures = release.sign(text.as_bytes()).unwrap().to_text();
    fs::write(folder.join("rock.manifest.sig"), signatures).unwrap();
    (folder.join("rock.img"), keys)
}

#[test]
fn an_image_is_checked_against_the_signed_list() {
    let folder = std::env::temp_dir().join(format!("pbr-writer-image-{}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let bytes = vec![7; MIB + 5];
    let (release, keys, text) = release_of("rock.img", &bytes);
    let image = folder.join("rock.img");
    fs::write(&image, &bytes).unwrap();
    let why = || Image::check_with(&image, &keys).err().unwrap_or_default();
    assert!(why().contains("must be in the same folder"));
    fs::write(folder.join("rock.manifest"), &text).unwrap();
    assert!(why().contains("rock.manifest.sig"));
    let signatures = release.sign(text.as_bytes()).unwrap().to_text();
    fs::write(folder.join("rock.manifest.sig"), &signatures).unwrap();
    assert_eq!(why(), "");
    assert_eq!(Image::check_with(&image, &keys).unwrap().length, bytes.len() as u64);

    // The same in a `.zip`, and one with another image under the same name.
    let packed = folder.join("rock.img.zip");
    let pack = |b: &[u8]| pbr_deflate::zip::zip("rock.img", b, pbr_deflate::Level::Fast).unwrap();
    fs::write(&packed, pack(&bytes)).unwrap();
    let mut out = Vec::new();
    Image::check_with(&packed, &keys).unwrap().from.read_to_end(&mut out).unwrap();
    assert_eq!(out, bytes);
    let mut other = bytes.clone();
    other[5] = 8;
    fs::write(&packed, pack(&other)).unwrap();
    assert!(Image::check_with(&packed, &keys).err().unwrap().contains("isn't what was released"));
    fs::write(&packed, &pack(&bytes)[..100]).unwrap();
    assert!(Image::check_with(&packed, &keys).err().unwrap().contains("download it again"));

    let mut changed = bytes.clone();
    changed[MIB + 1] = 8;
    fs::write(&image, &changed).unwrap();
    assert!(why().contains("isn't what was released"));
    fs::write(&image, &bytes).unwrap();
    // The same list signed by nobody we trust, and an image the list doesn't have.
    let other = SigningKeys::from_seed(Trust::Release, &[3; 32]);
    let theirs = other.sign(text.as_bytes()).unwrap().to_text();
    fs::write(folder.join("rock.manifest.sig"), theirs).unwrap();
    assert!(why().contains("signature by a trusted key"));
    fs::write(folder.join("rock.manifest.sig"), signatures).unwrap();
    fs::copy(&image, folder.join("other.img")).unwrap();
    let e = Image::check_with(&folder.join("other.img"), &keys).err().unwrap();
    assert!(e.contains("other.img isn't in"));
    let _ = fs::remove_dir_all(folder);
}

/// The keys built into this program can be read, on whatever system it was built: Git for Windows
/// once changed how the list's lines end.
#[test]
fn the_built_in_keys_are_good() {
    assert!(KeyList::parse(pbr_release::TRUSTED).is_ok());
}

#[test]
fn sizes_are_as_on_the_box() {
    for (bytes, text) in
        [(747_634_688, "748 MB"), (4_004_511_744, "4.0 GB"), (31_914_983_424, "32 GB")]
    {
        assert_eq!(size(bytes), text);
    }
}

#[test]
fn a_drive_says_what_it_holds() {
    let mut d = Pretend::new(disk(5, 0xA5, 10));
    assert_eq!(
        holds(&mut d),
        "with partitions: one without a name (of another kind, 1 MB), one without a name (of \
         another kind, 1 MB)"
    );
    d.holds.fill(0);
    assert_eq!(holds(&mut d), "with no partitions this program knows");
}
