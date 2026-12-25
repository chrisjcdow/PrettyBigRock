// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Reading a file from a FAT32 volume, for the BIOS loader (docs/design/0004-loaders-and-boot-disk.md).
//! UEFI firmware reads FAT itself; a BIOS knows only sectors.
//!
//! FAT keeps a file in **clusters**, runs of sectors, and a table (the file allocation table that
//! gives it its name) with an entry for each cluster, saying which comes after it. A folder is a
//! file of 32-byte entries: a name of eight letters and three, the first cluster and the size.
//!
//! This only reads, finds files by their short names, and believes nothing: a damaged volume gives
//! "not there", never a read outside it or a loop without end. What the files hold is checked
//! afterwards, against the signed manifest (`slot.rs`).

/// A sector's size.
pub const SECTOR: usize = 512;

/// A disk, by whole sectors.
pub trait Sectors {
    /// Fills `buf` (whole sectors) from sector `at`. Answers whether it worked.
    fn read(&mut self, at: u64, buf: &mut [u8]) -> bool;
}

/// How many sectors of the table are read at once: neighbouring clusters' entries are neighbours.
const TABLE_AT_ONCE: usize = 8;

/// An opened volume.
pub struct Volume<D> {
    disk: D,
    /// The first sectors of the volume's table and data, and its clusters' size in sectors.
    table: u64,
    data: u64,
    per_cluster: u64,
    /// The first cluster number that doesn't exist (they start at 2).
    end: u32,
    root: u32,
    /// The part of the table last read, and which it is.
    cache: [u8; TABLE_AT_ONCE * SECTOR],
    cached: Option<u64>,
}

/// A file or folder that was found.
#[derive(Clone, Copy)]
struct Found {
    first: u32,
    size: u32,
    folder: bool,
}

fn u16_at(b: &[u8], o: usize) -> u32 {
    u32::from(u16::from_le_bytes([b[o], b[o + 1]]))
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

impl<D: Sectors> Volume<D> {
    /// Opens the volume in the `sectors` sectors from `start`. `None` if it isn't a sound FAT32
    /// volume.
    pub fn open(mut disk: D, start: u64, sectors: u64) -> Option<Volume<D>> {
        let mut b = [0; SECTOR];
        disk.read(start, &mut b).then_some(())?;
        let per_cluster = u32::from(b[13]);
        let (reserved, tables, table_size) = (u16_at(&b, 14), u32::from(b[16]), u32_at(&b, 36));
        let (total, root) = (u64::from(u32_at(&b, 32)), u32_at(&b, 44));
        let sound = b[510..] == [0x55, 0xAA]
            && u16_at(&b, 11) == SECTOR as u32
            && per_cluster.is_power_of_two()
            && reserved > 0
            && (1..=2).contains(&tables)
            // (These are zero on FAT32, and say how large FAT12 and FAT16 are.)
            && u16_at(&b, 17) == 0
            && u16_at(&b, 22) == 0
            && total <= sectors;
        let before = u64::from(reserved) + u64::from(tables) * u64::from(table_size);
        let clusters = total.checked_sub(before)? / u64::from(per_cluster.max(1));
        // The table has to have an entry for every cluster.
        let end = u32::try_from(clusters + 2).ok()?;
        let enough = u64::from(end) <= u64::from(table_size) * (SECTOR as u64 / 4);
        (sound && enough && end < 0x0FFF_FFF7).then_some(())?;
        Some(Volume {
            disk,
            table: start + u64::from(reserved),
            data: start + before,
            per_cluster: u64::from(per_cluster),
            end,
            root,
            cache: [0; TABLE_AT_ONCE * SECTOR],
            cached: None,
        })
    }

    /// The first sector of cluster `c`, if there is such a cluster.
    fn sector(&self, c: u32) -> Option<u64> {
        (2..self.end).contains(&c).then(|| self.data + u64::from(c - 2) * self.per_cluster)
    }

    /// What the table says of cluster `c`: the next one, or an end or damage, which are no cluster.
    fn next(&mut self, c: u32) -> Option<u32> {
        let at = u64::from(c) * 4;
        let part = at / self.cache.len() as u64;
        if self.cached != Some(part) {
            self.cached = None;
            let first = self.table + part * TABLE_AT_ONCE as u64;
            self.disk.read(first, &mut self.cache).then_some(())?;
            self.cached = Some(part);
        }
        // (The top four bits mean nothing.)
        Some(u32_at(&self.cache, (at % self.cache.len() as u64) as usize) & 0x0FFF_FFFF)
    }

    /// Finds `name` in the folder that starts at cluster `folder`.
    fn find(&mut self, folder: u32, name: &[u8; 11]) -> Option<Found> {
        let mut c = folder;
        // (A folder has at most 65,536 entries, so a table that goes round in a circle is given up.)
        for _ in 0..=65_536 * 32 / SECTOR {
            let first = self.sector(c)?;
            for s in 0..self.per_cluster {
                let mut b = [0; SECTOR];
                self.disk.read(first + s, &mut b).then_some(())?;
                for e in b.chunks_exact(32) {
                    // 0: no more entries. 0xE5: deleted. Attribute 8: a label, or a long name.
                    if e[0] == 0 {
                        return None;
                    }
                    if e[..11] == *name && e[0] != 0xE5 && e[11] & 8 == 0 {
                        let first = u16_at(e, 20) << 16 | u16_at(e, 26);
                        return Some(Found { first, size: u32_at(e, 28), folder: e[11] & 16 != 0 });
                    }
                }
            }
            c = self.next(c)?;
        }
        None
    }

    /// Reads the file at `path` (its folders separated by `/`, capitals or not) whole, if it is no
    /// larger than `most`. `memory` gives the room for it: at least as many bytes as it is asked
    /// for, which is the size rounded up to whole sectors. Answers the file's own bytes.
    pub fn read_file<'m>(
        &mut self,
        path: &str,
        most: usize,
        memory: impl FnOnce(usize) -> Option<&'m mut [u8]>,
    ) -> Option<&'m [u8]> {
        let mut at = Found { first: self.root, size: 0, folder: true };
        for part in path.split('/') {
            at.folder.then_some(())?;
            at = self.find(at.first, &short_name(part)?)?;
        }
        let size = at.size as usize;
        (!at.folder && size <= most).then_some(())?;
        if size == 0 {
            return Some(&[]);
        }
        let whole = size.next_multiple_of(SECTOR);
        let memory = memory(whole)?.get_mut(..whole)?;
        let mut left = &mut *memory;
        let mut c = at.first;
        while !left.is_empty() {
            // As many clusters as follow each other on the disk are read in one go.
            let from = self.sector(c)?;
            let mut run = 1;
            let cluster = self.per_cluster as usize * SECTOR;
            let mut next = c;
            while run * cluster < left.len() {
                next = self.next(next)?;
                if next != c + run as u32 {
                    break;
                }
                run += 1;
            }
            // (The run's last cluster has to exist; its first does.)
            self.sector(c + run as u32 - 1)?;
            let n = (run * cluster).min(left.len());
            let (now, later) = left.split_at_mut(n);
            self.disk.read(from, now).then_some(())?;
            left = later;
            c = next;
        }
        Some(&memory[..size])
    }
}

/// A name as a folder's entries have it: eight letters and three, filled up with spaces, in
/// capitals. `None` if it doesn't fit.
fn short_name(name: &str) -> Option<[u8; 11]> {
    let (base, ext) = name.split_once('.').unwrap_or((name, ""));
    let fits = (1..=8).contains(&base.len()) && ext.len() <= 3 && !ext.contains('.');
    let mut out = [b' '; 11];
    fits.then(|| {
        out[..base.len()].copy_from_slice(base.as_bytes());
        out[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
        out.make_ascii_uppercase();
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram(Vec<u8>);
    impl Sectors for &mut Ram {
        fn read(&mut self, at: u64, buf: &mut [u8]) -> bool {
            let at = at as usize * SECTOR;
            let Some(from) = self.0.get(at..at + buf.len()) else { return false };
            buf.copy_from_slice(from);
            true
        }
    }

    const START: usize = 8;
    const TOTAL: usize = 70_000;
    const TABLE: usize = 600;

    /// A volume of one-sector clusters: `A/KERNEL.ELF` in pieces out of order, and `EMPTY`.
    fn volume() -> (Ram, Vec<u8>) {
        let mut d = vec![0u8; (START + TOTAL) * SECTOR];
        let v = &mut d[START * SECTOR..];
        v[11..13].copy_from_slice(&512u16.to_le_bytes());
        v[13] = 1;
        v[14] = 32;
        v[16] = 2;
        v[32..36].copy_from_slice(&(TOTAL as u32).to_le_bytes());
        v[36..40].copy_from_slice(&(TABLE as u32).to_le_bytes());
        v[44..48].copy_from_slice(&2u32.to_le_bytes());
        v[510..512].copy_from_slice(&[0x55, 0xAA]);
        let mut link = |c: u32, to: u32| {
            let at = 32 * SECTOR + 4 * c as usize;
            v[at..at + 4].copy_from_slice(&to.to_le_bytes());
        };
        const END: u32 = 0x0FFF_FFFF;
        link(2, 9); // the root goes on in cluster 9
        link(9, END);
        link(3, END);
        // The file: 10, 11, 12, then 2000 (whose entry is in another part of the table), 20, 21.
        for (c, to) in [(10, 11), (11, 12), (12, 2000), (2000, 20), (20, 21), (21, END)] {
            link(c, to);
        }
        let data: Vec<u8> = (0..5 * SECTOR as u32 + 100).map(|i| (i % 251) as u8).collect();
        let at = |c: usize| (32 + 2 * TABLE + c - 2) * SECTOR;
        for (i, c) in [10, 11, 12, 2000, 20, 21].into_iter().enumerate() {
            let part = &data[i * SECTOR..data.len().min((i + 1) * SECTOR)];
            v[at(c)..at(c) + part.len()].copy_from_slice(part);
        }
        let mut entry = |c: usize, i: usize, name: &[u8; 11], kind: u8, first: u16, size: u32| {
            let e = &mut v[at(c) + 32 * i..][..32];
            e[..11].copy_from_slice(name);
            e[11] = kind;
            e[26..28].copy_from_slice(&first.to_le_bytes());
            e[28..32].copy_from_slice(&size.to_le_bytes());
        };
        entry(2, 0, b"KERNEL  ELF", 8, 0, 0); // a label that looks like a file
        for i in 1..16 {
            entry(2, i, b"\xE5ONE       ", 0x20, 0, 0);
        }
        entry(9, 0, b"A          ", 0x10, 3, 0);
        entry(9, 1, b"EMPTY      ", 0x20, 0, 0);
        entry(3, 0, b"KERNEL  ELF", 0x20, 10, data.len() as u32);
        (Ram(d), data)
    }

    fn read(d: &mut Ram, path: &str, most: usize) -> Option<Vec<u8>> {
        let mut v = Volume::open(d, START as u64, TOTAL as u64)?;
        let room = |n| Some(&mut *vec![0u8; n].leak());
        v.read_file(path, most, room).map(<[u8]>::to_vec)
    }

    #[test]
    fn files_are_found_and_put_together() {
        let (mut d, data) = volume();
        assert_eq!(read(&mut d, "A/kernel.elf", 1 << 20), Some(data.clone()));
        assert_eq!(read(&mut d, "a/KERNEL.ELF", data.len()), Some(data.clone()));
        assert_eq!(read(&mut d, "A/kernel.elf", data.len() - 1), None, "larger than allowed");
        assert_eq!(read(&mut d, "empty", 0), Some(vec![]));
        for none in ["kernel.elf", "B/kernel.elf", "A", "empty/x", "A/kernel.elf/x", "", "A/"] {
            assert_eq!(read(&mut d, none, 1 << 20), None, "{none}");
        }
        assert_eq!(read(&mut d, "A/toolongname.elf", 1 << 20), None);
    }

    #[test]
    fn a_damaged_volume_is_never_read_past_nor_for_ever() {
        let (mut d, data) = volume();
        let table = (START + 32) * SECTOR;
        for (c, to) in [
            (9u32, 2u32),      // the root goes round
            (12, 10),          // the file goes round: it still ends at its size
            (12, 0),           // a free cluster
            (12, 0x0FFF_FFF7), // a bad one
            (12, 69_000),      // past the end
            (20, 0x0FFF_FFFF), // too short
        ] {
            let at = table + 4 * c as usize;
            let old: [u8; 4] = d.0[at..at + 4].try_into().unwrap();
            d.0[at..at + 4].copy_from_slice(&to.to_le_bytes());
            // (The root going round doesn't hide what is found before it does.)
            let whole = read(&mut d, "A/kernel.elf", 1 << 20).as_ref() == Some(&data);
            assert_eq!(whole, c == 9, "{c} to {to}");
            assert_eq!(read(&mut d, "nothing", 1 << 20), None);
            d.0[at..at + 4].copy_from_slice(&old);
        }
        // The boot sector, any byte of it any value: no panic, and nothing outside the volume.
        for i in 0..90 {
            for v in [0, 1, 0x7F, 0x80, 0xFF] {
                let at = START * SECTOR + i;
                let old = d.0[at];
                d.0[at] = v;
                let _ = read(&mut d, "A/kernel.elf", 1 << 20);
                d.0[at] = old;
            }
        }
    }
}
