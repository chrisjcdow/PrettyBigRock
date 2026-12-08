// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What the `rockfs` and `fat` fuzzers share (not a fuzzer itself: each includes this file
//! with `#[path = "fs_walk.rs"] mod fs_walk;`, and so each is still its own program).
//!
//! A *filesystem* is the way files and folders are laid out on a disk, and both libraries
//! implement the same `Filesystem` trait (`lib/fs`) over a `BlockDevice`, the disk's
//! sectors. This file has a disk that exists only in memory and is cheap to copy, and a walk
//! that uses a mounted volume every way a program would, checking the promises the trait makes.

use std::collections::BTreeMap;

use pbr_fs::{BlockDevice, DeviceError, Filesystem, Kind, NodeId, SECTOR};

/// A disk of `sectors` sectors in memory, in which only the sectors ever written are stored
/// (all the others read as zeros). A FAT32 volume is at least 32 MiB, and copying that much
/// for every input would make the fuzzer slow; this copies only what the volume really uses.
///
/// `#[derive(Clone)]` makes the compiler write a `clone` method that copies every field.
#[derive(Clone)]
pub struct Sparse {
    sectors: u64,
    map: BTreeMap<u64, Box<[u8; SECTOR]>>,
    pub read_only: bool,
}

impl Sparse {
    pub fn new(sectors: u64) -> Sparse {
        Sparse { sectors, map: BTreeMap::new(), read_only: false }
    }

    /// The sectors that hold something: where changing a byte is likely to matter.
    pub fn touched(&self) -> Vec<u64> {
        self.map.keys().copied().collect()
    }

    /// Reads `len` bytes from byte address `at` (the `rockfs` fuzzer uses this, `fat` doesn't).
    #[allow(dead_code, reason = "each fuzzer that includes this file uses what it needs")]
    pub fn get(&self, at: u64, len: usize) -> Vec<u8> {
        (0..len as u64)
            .map(|i| {
                let a = at + i;
                self.map.get(&(a / SECTOR as u64)).map_or(0, |s| s[(a % SECTOR as u64) as usize])
            })
            .collect()
    }

    /// Puts `bytes` at byte address `at`, if they fit on the disk.
    pub fn put(&mut self, at: u64, bytes: &[u8]) {
        for (i, &b) in bytes.iter().enumerate() {
            let a = at + i as u64;
            if a / SECTOR as u64 >= self.sectors {
                return;
            }
            let s = self.map.entry(a / SECTOR as u64).or_insert_with(|| Box::new([0; SECTOR]));
            s[(a % SECTOR as u64) as usize] = b;
        }
    }
}

impl BlockDevice for Sparse {
    fn sectors(&self) -> u64 {
        self.sectors
    }
    fn read_only(&self) -> bool {
        self.read_only
    }
    fn read(&mut self, sector: u64, buf: &mut [u8]) -> Result<(), DeviceError> {
        let count = (buf.len() / SECTOR) as u64;
        if buf.is_empty() || !buf.len().is_multiple_of(SECTOR) || buf.len() > 65536 {
            return Err(DeviceError);
        }
        if sector.checked_add(count).is_none_or(|end| end > self.sectors) {
            return Err(DeviceError);
        }
        for (i, chunk) in buf.as_chunks_mut::<SECTOR>().0.iter_mut().enumerate() {
            match self.map.get(&(sector + i as u64)) {
                Some(s) => *chunk = **s,
                None => chunk.fill(0),
            }
        }
        Ok(())
    }
    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), DeviceError> {
        let count = (data.len() / SECTOR) as u64;
        if self.read_only
            || data.is_empty()
            || !data.len().is_multiple_of(SECTOR)
            || data.len() > 65536
        {
            return Err(DeviceError);
        }
        if sector.checked_add(count).is_none_or(|end| end > self.sectors) {
            return Err(DeviceError);
        }
        for (i, chunk) in data.as_chunks::<SECTOR>().0.iter().enumerate() {
            self.map.insert(sector + i as u64, Box::new(*chunk));
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<(), DeviceError> {
        Ok(())
    }
}

/// Lists every folder reachable from the root (bounded, as a hostile volume can loop), looks
/// up and reads what is listed, and answers the files found. Errors are fine; the promises
/// checked are the trait's: a read gives as many bytes as the file's size says, or as many as
/// were asked for.
pub fn walk(fs: &mut dyn Filesystem) -> Vec<NodeId> {
    let mut stack = vec![(fs.root(), 0u32)];
    let mut visited = 0;
    let mut files = Vec::new();
    while let Some((folder, depth)) = stack.pop() {
        visited += 1;
        if visited > 300 || depth > 40 {
            break;
        }
        let mut cursor = 0;
        for _ in 0..100 {
            let mut entries = Vec::new();
            let next = fs.list(folder, cursor, &mut |e| {
                entries.push(e);
                entries.len() < 64
            });
            let Ok(next) = next else { break };
            for e in entries {
                let Ok(id) = fs.lookup(folder, &e.name) else { continue };
                let Ok(stat) = fs.stat(id) else { continue };
                if stat.kind == Kind::Folder {
                    stack.push((id, depth + 1));
                } else {
                    files.push(id);
                    let mut buf = vec![0u8; 65536];
                    if let Ok(got) = fs.read(id, 0, &mut buf) {
                        assert_eq!(
                            got as u64,
                            stat.size.min(buf.len() as u64),
                            "a read didn't give what the size says"
                        );
                    }
                    let _ = fs.read(id, stat.size, &mut buf[..16]);
                    let _ = fs.read(id, u64::MAX - 1, &mut buf[..16]);
                }
            }
            cursor = next;
            if cursor == 0 {
                break;
            }
        }
    }
    let _ = fs.space();
    files
}

/// Changes the volume the ways a program does: makes a file and a folder, writes and reads
/// back, changes some of the files found, renames and removes. Nothing here may panic. What a
/// write returns `Ok` for must read back.
pub fn change(fs: &mut dyn Filesystem, files: &[NodeId]) {
    let root = fs.root();
    if let Ok(n) = fs.create(root, "fuzz-file", Kind::File) {
        let data: Vec<u8> = (0..9000u32).map(|i| (i * 7) as u8).collect();
        if fs.write(n, 0, &data) == Ok(data.len()) {
            let mut back = vec![0u8; data.len()];
            if fs.read(n, 0, &mut back) == Ok(data.len()) {
                assert!(back == data, "what was written reads back differently");
            }
        }
        let _ = fs.commit(n);
    }
    let _ = fs.create(root, "fuzz-folder", Kind::Folder);
    let _ = fs.rename(root, "fuzz-file", root, "fuzz-moved", false);
    for &f in files.iter().take(20) {
        let _ = fs.write(f, 100, b"patch");
        let _ = fs.set_size(f, 10);
        let _ = fs.commit(f);
    }
    let _ = fs.remove(root, "fuzz-moved");
    let _ = fs.remove(root, "fuzz-folder");
    let _ = fs.unmount();
}

/// A tree of files and folders to put in a volume that is made to be damaged: nested folders,
/// a folder with many files (so its listing takes more than one block or cluster), small and
/// large files, and one written in pieces so its storage is in several parts.
pub fn populate(fs: &mut dyn Filesystem) {
    let root = fs.root();
    let bytes = |seed: u32, len: usize| -> Vec<u8> {
        (0..len as u32).map(|i| (i.wrapping_mul(31) ^ seed) as u8).collect()
    };
    let docs = fs.create(root, "docs", Kind::Folder).unwrap();
    let deep = fs.create(docs, "deep", Kind::Folder).unwrap();
    let many = fs.create(root, "many", Kind::Folder).unwrap();
    let mut put = |dir: NodeId, name: &str, data: &[u8]| {
        let n = fs.create(dir, name, Kind::File).unwrap();
        fs.write(n, 0, data).unwrap();
        fs.commit(n).unwrap();
        n
    };
    for i in 0..24 {
        put(many, &format!("a-file-with-a-longish-name-{i}"), &bytes(i, 100 + i as usize * 50));
    }
    put(deep, "small", b"hello");
    put(docs, "big", &bytes(7, 20_000));
    let a = put(root, "frag-a", &[]);
    let b = put(root, "frag-b", &[]);
    for i in 0..8u64 {
        fs.write(a, i * 4096, &bytes(i as u32, 4096)).unwrap();
        fs.commit(a).unwrap();
        fs.write(b, i * 4096, &bytes(i as u32 + 100, 4096)).unwrap();
        fs.commit(b).unwrap();
    }
    fs.unmount().unwrap();
}
