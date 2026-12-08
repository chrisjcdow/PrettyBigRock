// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Versions and drafts (docs/design/0035-files-that-change.md, sections 1 and 2; `drafts.rs`).
//!
//! The promises: a file's version changes at every commit and only then, and survives a
//! restart; a draft starts as the file's committed contents, is seen by nobody until published,
//! and publishing makes it the file's contents in one step, through a power cut too. And the
//! bookkeeping behind them: blocks shared by a draft and the file are never freed while either
//! uses them, and nothing is leaked or freed twice (every test ends with a clean check).

use super::*;
use crate::layout::CHANGE_COUNTS;
use std::vec;

/// The whole of what `node` reads as.
fn contents(fs: &mut RockFs<MemDisk>, node: NodeId) -> Vec<u8> {
    read_all(fs, node).unwrap()
}

/// Writes all of `data` to `node` from offset 0, in server-sized pieces, and sets its size.
fn write_all(fs: &mut RockFs<MemDisk>, node: NodeId, data: &[u8]) {
    for (i, chunk) in data.chunks(65536).enumerate() {
        fs.write(node, (i * 65536) as u64, chunk).unwrap();
    }
    fs.set_size(node, data.len() as u64).unwrap();
}

fn version(fs: &mut RockFs<MemDisk>, node: NodeId) -> [u8; 32] {
    fs.version(node).unwrap().unwrap()
}

#[test]
fn versions_change_at_commits_and_only_then() {
    let mut fs = fresh(256);
    let f = put(&mut fs, "a.txt", b"one").unwrap();
    let g = put(&mut fs, "b.txt", b"one").unwrap();
    let v1 = version(&mut fs, f);
    assert_ne!(v1, version(&mut fs, g), "two files with the same contents differ");
    fs.write(f, 0, b"two").unwrap();
    assert_eq!(version(&mut fs, f), v1, "an uncommitted write isn't a new version");
    fs.commit(f).unwrap();
    let v2 = version(&mut fs, f);
    assert_ne!(v2, v1);
    fs.commit(f).unwrap();
    assert_eq!(version(&mut fs, f), v2, "a commit with nothing to commit changes nothing");
    // Same size, same contents length, within the same second: still a new version.
    fs.write(f, 0, b"tw2").unwrap();
    fs.commit(f).unwrap();
    assert_ne!(version(&mut fs, f), v2);
    // A version survives a restart.
    let v3 = version(&mut fs, f);
    let mut fs = remount(fs);
    let f = node_at(&mut fs, "a.txt").unwrap();
    assert_eq!(version(&mut fs, f), v3);
    assert_clean(&mut fs);
}

#[test]
fn volumes_count_changes_from_format_or_first_mount() {
    let mut fs = fresh(64);
    assert_ne!(fs.sb.features_compat & CHANGE_COUNTS, 0, "a new volume counts");
    // A volume an older writer made (the bit clear) counts from its first writable mount.
    fs.sb.features_compat = 0;
    let fs = remount(fs);
    assert_ne!(fs.sb.features_compat & CHANGE_COUNTS, 0);
}

#[test]
fn a_draft_is_private_until_published() {
    let mut fs = fresh(256);
    let f = put(&mut fs, "doc.txt", b"original").unwrap();
    let v1 = version(&mut fs, f);
    let d = fs.draft(f).unwrap().unwrap();
    assert_eq!(contents(&mut fs, d), b"original", "a draft starts as the file");
    write_all(&mut fs, d, b"edited text");
    assert_eq!(contents(&mut fs, d), b"edited text");
    assert_eq!(contents(&mut fs, f), b"original", "nobody else sees a draft");
    assert_eq!(version(&mut fs, f), v1);
    fs.publish(d).unwrap();
    assert_eq!(contents(&mut fs, f), b"edited text", "the same node now holds the draft");
    assert_ne!(version(&mut fs, f), v1);
    assert_eq!(fs.read(d, 0, &mut [0; 4]), Err(FsError::Gone), "a published draft has gone");
    assert_clean(&mut fs);
    let mut fs = remount(fs);
    let f = node_at(&mut fs, "doc.txt").unwrap();
    assert_eq!(contents(&mut fs, f), b"edited text");
    assert_clean(&mut fs);
}

#[test]
fn a_draft_shares_the_blocks_it_does_not_change() {
    let mut fs = fresh(512);
    let big = bytes(1, 200 * 4096);
    let f = put(&mut fs, "big", &big).unwrap();
    let free_before = fs.bitmap.free();
    let d = fs.draft(f).unwrap().unwrap();
    assert_eq!(fs.bitmap.free(), free_before, "starting a draft copies nothing");
    fs.write(d, 4096 * 7 + 5, b"changed").unwrap();
    assert_eq!(fs.bitmap.free(), free_before - 1, "one changed block, one new block");
    fs.publish(d).unwrap();
    let mut want = big.clone();
    want[4096 * 7 + 5..4096 * 7 + 12].copy_from_slice(b"changed");
    assert_eq!(contents(&mut fs, f), want);
    assert_clean(&mut fs);
}

#[test]
fn a_draft_keeps_its_blocks_when_the_file_moves_on() {
    let mut fs = fresh(512);
    let old = bytes(2, 40 * 4096);
    let f = put(&mut fs, "f", &old).unwrap();
    let d = fs.draft(f).unwrap().unwrap();
    // The file is rewritten and committed: its old blocks would normally be freed now.
    write_all(&mut fs, f, &bytes(3, 40 * 4096));
    fs.commit(f).unwrap();
    // Another file takes nearly all the space that is free, so any block wrongly freed is
    // overwritten (the allocator would otherwise prefer blocks it hasn't used yet).
    let room = fs.available(false).saturating_sub(4) as usize;
    put(&mut fs, "filler", &bytes(10, room * 4096)).unwrap();
    assert_eq!(contents(&mut fs, d), old, "the draft still reads the version it started from");
    fs.discard(d).unwrap();
    assert!(fs.orphans.is_empty(), "with the draft gone, its old blocks are freed");
    assert_clean(&mut fs);
}

#[test]
fn two_drafts_and_the_file() {
    let mut fs = fresh(512);
    let base = bytes(4, 20 * 4096);
    let f = put(&mut fs, "f", &base).unwrap();
    let a = fs.draft(f).unwrap().unwrap();
    let b = fs.draft(f).unwrap().unwrap();
    fs.write(a, 0, b"from a").unwrap();
    fs.write(b, 4096 * 3, b"from b").unwrap();
    fs.publish(a).unwrap();
    let mut want_a = base.clone();
    want_a[..6].copy_from_slice(b"from a");
    assert_eq!(contents(&mut fs, f), want_a);
    // `b` started from the version before `a`: it still reads that, untouched by `a`.
    let mut want_b = base.clone();
    want_b[4096 * 3..4096 * 3 + 6].copy_from_slice(b"from b");
    assert_eq!(contents(&mut fs, b), want_b);
    fs.publish(b).unwrap();
    assert_eq!(contents(&mut fs, f), want_b);
    assert!(fs.orphans.is_empty());
    assert_clean(&mut fs);
}

#[test]
fn publishing_drops_the_files_uncommitted_changes() {
    let mut fs = fresh(256);
    let f = put(&mut fs, "f", &bytes(5, 10 * 4096)).unwrap();
    let d = fs.draft(f).unwrap().unwrap();
    write_all(&mut fs, d, b"the draft");
    fs.write(f, 0, &bytes(6, 3 * 4096)).unwrap();
    fs.publish(d).unwrap();
    assert_eq!(contents(&mut fs, f), b"the draft");
    assert!(fs.pending.is_empty());
    assert_clean(&mut fs);
}

#[test]
fn drafts_go_with_their_file_and_at_unmount() {
    let mut fs = fresh(256);
    let f = put(&mut fs, "f", &bytes(7, 8 * 4096)).unwrap();
    let d = fs.draft(f).unwrap().unwrap();
    fs.write(d, 0, &bytes(8, 4 * 4096)).unwrap();
    let root = fs.root();
    fs.remove(root, "f").unwrap();
    assert_eq!(fs.read(d, 0, &mut [0; 4]), Err(FsError::Gone));
    assert!(fs.drafts.is_empty() && fs.orphans.is_empty());
    assert_clean(&mut fs);

    let g = put(&mut fs, "g", &bytes(9, 8 * 4096)).unwrap();
    let d = fs.draft(g).unwrap().unwrap();
    fs.write(d, 0, &bytes(10, 4 * 4096)).unwrap();
    let mut fs = remount(fs);
    let g = node_at(&mut fs, "g").unwrap();
    assert_eq!(contents(&mut fs, g), bytes(9, 8 * 4096), "an unpublished draft is never saved");
    assert_clean(&mut fs);
}

#[test]
fn a_power_cut_while_publishing_leaves_the_old_or_the_new() {
    let old = bytes(11, 12 * 4096);
    let new = bytes(12, 9 * 4096 + 100);
    for cut in 0.. {
        let mut fs = fresh(256);
        let f = put(&mut fs, "f", &old).unwrap();
        let d = fs.draft(f).unwrap().unwrap();
        write_all(&mut fs, d, &new);
        fs.dev.fail_after_writes = Some(fs.dev.writes + cut);
        let done = fs.publish(d).is_ok();
        let mut disk = fs.into_device();
        disk.fail_after_writes = None;
        let mut fs = RockFs::mount(disk, clock, false).unwrap();
        let f = node_at(&mut fs, "f").unwrap();
        let got = contents(&mut fs, f);
        assert!(got == old || got == new, "after a cut at write {cut}: neither old nor new");
        if done {
            assert_eq!(got, new);
        }
        assert_clean(&mut fs);
        if done {
            break;
        }
    }
}

#[test]
fn a_draft_of_a_folder_or_a_folder_as_a_draft_is_refused() {
    let mut fs = fresh(64);
    let dir = mkdir(&mut fs, "d").unwrap();
    assert_eq!(fs.draft(dir), Err(FsError::NotAFile));
    assert_eq!(fs.publish(dir), Err(FsError::BadArgument));
    assert_eq!(fs.read(vec![0u64; 1][0] | 7 << 32, 0, &mut [0; 1]), Err(FsError::Gone));
}
