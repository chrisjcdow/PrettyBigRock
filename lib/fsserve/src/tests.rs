// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The server's rules, tested on the host with the filesystem in memory: every operation,
//! every right, the path rules, records and their going, saving when the last writer goes, the
//! record limit, and a hostile client sending random requests.

extern crate std;

use crate::core::{ALL, Core, Error, MAX_WATCHES, READ, WRITE, split_path};
use crate::memfs::MemFs;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use pbr_fs::Kind;

fn new() -> (Core<MemFs>, u64) {
    let mut c = Core::new(MemFs::new("Test"));
    let root = c.root().unwrap();
    (c, root)
}

#[test]
fn files_and_folders() {
    let (mut c, root) = new();
    let (docs, info) = c.create(root, "Docs", Kind::Folder, ALL).unwrap();
    assert_eq!((info.stat.kind, info.rights), (Kind::Folder, ALL));
    let (f, _) = c.create(docs, "letter.txt", Kind::File, ALL).unwrap();
    assert_eq!(c.write(f, 0, b"Dear Hema").unwrap(), 9);
    assert_eq!(c.write(f, 20, b"!").unwrap(), 1); // a gap reads as zeros
    assert_eq!(c.read(f, 0, 100).unwrap(), b"Dear Hema\0\0\0\0\0\0\0\0\0\0\0!");
    assert_eq!(c.read(f, 21, 100).unwrap(), b"");
    c.set_size(f, 4).unwrap();
    assert_eq!(c.info(f).unwrap().stat.size, 4);
    // Names compare with A-Z matching a-z; paths go through folders.
    let (g, _) = c.open(root, "docs/LETTER.TXT", READ).unwrap();
    assert_eq!(c.read(g, 0, 10).unwrap(), b"Dear");
    assert_eq!(c.create(root, "DOCS", Kind::Folder, ALL), Err(Error::AlreadyExists));
    // The wrong kind of node.
    assert_eq!(c.read(docs, 0, 1), Err(Error::NotAFile));
    assert_eq!(c.list(f, 0, 10), Err(Error::NotAFolder));
    assert_eq!(c.open(f, "x", READ).map(|_| ()), Err(Error::NotAFolder));
    assert_eq!(c.open(root, "Docs/letter.txt/x", READ).map(|_| ()), Err(Error::NotAFolder));
    assert_eq!(c.create(root, "Nope/new", Kind::File, ALL).map(|_| ()), Err(Error::NotFound));
}

#[test]
fn listing_in_pages() {
    let (mut c, root) = new();
    for i in 0..130 {
        c.create(root, &format!("file {i:03}"), Kind::File, READ).map(|(b, _)| c.gone(b)).unwrap();
    }
    let (mut cursor, mut names) = (0, Vec::new());
    loop {
        let (page, next) = c.list(root, cursor, 1000).unwrap();
        assert!(page.len() <= 56, "a page bigger than a reply can carry");
        names.extend(page.into_iter().map(|e| e.name));
        if next == 0 {
            break;
        }
        cursor = next;
    }
    let want: Vec<String> = (0..130).map(|i| format!("file {i:03}")).collect();
    assert_eq!(names, want);
    // A page of one at a time also works, and never repeats or skips.
    let (mut cursor, mut n) = (0, 0);
    loop {
        let (page, next) = c.list(root, cursor, 1).unwrap();
        n += page.len();
        if next == 0 {
            break;
        }
        cursor = next;
    }
    assert_eq!(n, 130);
}

#[test]
fn rights_only_shrink() {
    let (mut c, root) = new();
    let (docs, _) = c.create(root, "Docs", Kind::Folder, ALL).unwrap();
    let (f, _) = c.create(docs, "a.txt", Kind::File, ALL).unwrap();
    c.write(f, 0, b"x").unwrap();
    let ro = c.reduce(docs, READ).unwrap();
    assert_eq!(c.info(ro).unwrap().rights, READ);
    // A read-only folder: nothing inside it can be changed, or opened for changing.
    assert_eq!(c.create(ro, "b.txt", Kind::File, READ).map(|_| ()), Err(Error::NoRight));
    assert_eq!(c.remove(ro, "a.txt"), Err(Error::NoRight));
    assert_eq!(c.rename(ro, "a.txt", "b.txt", false), Err(Error::NoRight));
    assert_eq!(c.open(ro, "a.txt", ALL).map(|_| ()), Err(Error::NoRight));
    let (r, _) = c.open(ro, "a.txt", READ).unwrap();
    assert_eq!(c.write(r, 0, b"y"), Err(Error::NoRight));
    assert_eq!(c.set_size(r, 0), Err(Error::NoRight));
    assert_eq!(c.read(r, 0, 1).unwrap(), b"x");
    // And never grow back.
    assert_eq!(c.reduce(ro, ALL), Err(Error::NoRight));
    assert_eq!(c.reduce(ro, 4), Err(Error::BadArgument));
    // A write-only folder can't be listed.
    let wo = c.reduce(docs, WRITE).unwrap();
    assert_eq!(c.list(wo, 0, 1).map(|_| ()), Err(Error::NoRight));
    // No rights at all: still `info`.
    let none = c.reduce(docs, 0).unwrap();
    assert!(c.info(none).is_ok());
    assert_eq!(c.open(none, "a.txt", READ).map(|_| ()), Err(Error::NoRight));
}

#[test]
fn paths_only_go_down() {
    for bad in ["", "/", "/a", "a/", "a//b", ".", "..", "a/..", "../a", "a/./b", "a/../b"] {
        assert_eq!(split_path(bad), Err(Error::BadPath), "{bad:?}");
    }
    assert_eq!(split_path(&"a/".repeat(2049)), Err(Error::BadPath)); // over 4096 bytes
    for bad in ["a\0b", "tab\there", "del\u{7F}", &"x".repeat(256)] {
        assert_eq!(split_path(bad), Err(Error::BadName), "{bad:?}");
    }
    assert_eq!(split_path(&"é".repeat(255)).unwrap().len(), 1); // characters, not bytes
    assert_eq!(split_path("a/b c/ünï.txt").unwrap(), ["a", "b c", "ünï.txt"]);

    // A folder's holder can reach what's inside it, and nothing else.
    let (mut c, root) = new();
    let (docs, _) = c.create(root, "Docs", Kind::Folder, ALL).unwrap();
    c.create(root, "Secret", Kind::File, ALL).unwrap();
    assert_eq!(c.open(docs, "../Secret", READ).map(|_| ()), Err(Error::BadPath));
    assert_eq!(c.open(docs, "/Secret", READ).map(|_| ()), Err(Error::BadPath));
    assert_eq!(c.open(docs, "Secret", READ).map(|_| ()), Err(Error::NotFound));
}

#[test]
fn removing_and_renaming() {
    let (mut c, root) = new();
    let (a, _) = c.create(root, "A", Kind::Folder, ALL).unwrap();
    c.create(root, "A/B", Kind::Folder, ALL).unwrap();
    let (f, _) = c.create(root, "A/B/f.txt", Kind::File, ALL).unwrap();
    c.write(f, 0, b"data").unwrap();
    // Moving keeps the node: capabilities for it still work.
    c.rename(root, "A/B/f.txt", "g.txt", false).unwrap();
    assert_eq!(c.read(f, 0, 10).unwrap(), b"data");
    assert_eq!(c.open(root, "A/B/f.txt", READ).map(|_| ()), Err(Error::NotFound));
    // A folder can't move into itself.
    assert_eq!(c.rename(root, "A", "A/B/A", false), Err(Error::BadArgument));
    assert_eq!(c.rename(a, "B", "B/C", false), Err(Error::BadArgument));
    // Replacing a file, only when asked.
    let (h, _) = c.create(root, "h.txt", Kind::File, ALL).unwrap();
    assert_eq!(c.rename(root, "g.txt", "h.txt", false), Err(Error::AlreadyExists));
    c.rename(root, "g.txt", "h.txt", true).unwrap();
    assert_eq!(c.info(h).map(|_| ()), Err(Error::Gone)); // the replaced file is gone
    assert_eq!(c.read(f, 0, 10).unwrap(), b"data");
    assert_eq!(c.rename(root, "h.txt", "A", true), Err(Error::AlreadyExists)); // never a folder
    // Removing: only empty folders; capabilities for removed nodes are `Gone`.
    assert_eq!(c.remove(root, "A"), Err(Error::FolderNotEmpty));
    c.remove(root, "h.txt").unwrap();
    assert_eq!(c.read(f, 0, 1), Err(Error::Gone));
    assert_eq!(c.reduce(f, READ), Err(Error::Gone));
    c.remove(root, "A/B").unwrap();
    c.remove(root, "A").unwrap();
    assert_eq!(c.list(a, 0, 1).map(|_| ()), Err(Error::Gone));
    // A new node in the same place is a different node.
    let (_, _) = c.create(root, "A", Kind::Folder, ALL).unwrap();
    assert_eq!(c.info(a).map(|_| ()), Err(Error::Gone));
}

#[test]
fn records_go_and_badges_are_never_reused() {
    let (mut c, root) = new();
    let (f, _) = c.create(root, "f", Kind::File, ALL).unwrap();
    assert_eq!(c.records(), 2);
    c.gone(f);
    assert_eq!(c.records(), 1);
    // The old badge names nothing, even once its slot is used again.
    let (g, _) = c.open(root, "f", READ).unwrap();
    assert_ne!(g, f);
    assert_eq!(g & 0xFFFF_FFFF, f & 0xFFFF_FFFF); // the same slot...
    assert_eq!(c.read(f, 0, 1), Err(Error::BadArgument)); // ...but not the same record
    c.gone(f); // a second notice for a stale badge changes nothing
    assert_eq!(c.records(), 2);
    for _ in 0..1000 {
        let (b, _) = c.open(root, "f", READ).unwrap();
        c.gone(b);
    }
    assert_eq!(c.records(), 2);
    // Slot 0 is never used; the root, `g`, and one slot reused 1000 times.
    assert_eq!(c.slots_used(), 4, "records aren't reused");
}

#[test]
fn saving_when_the_last_writer_goes() {
    let (mut c, root) = new();
    let (f, _) = c.create(root, "f", Kind::File, ALL).unwrap();
    let (g, _) = c.open(root, "f", ALL).unwrap();
    let (r, _) = c.open(root, "f", READ).unwrap();
    c.write(f, 0, b"one").unwrap();
    c.write(g, 0, b"two").unwrap();
    c.gone(f);
    assert_eq!(c.fs.commits, 0); // `g` changed it too, and is still open
    c.gone(r);
    assert_eq!(c.fs.commits, 0); // a reader going saves nothing
    c.gone(g);
    assert_eq!(c.fs.commits, 1);
    // `sync` saves at once; a file nobody changed has nothing to save.
    let (h, _) = c.open(root, "f", ALL).unwrap();
    c.set_size(h, 1).unwrap();
    c.sync(h).unwrap();
    assert_eq!(c.fs.commits, 2);
    // A reader can't make a writer's changes durable before the writer says so.
    let (ro, _) = c.open(root, "f", READ).unwrap();
    c.set_size(h, 2).unwrap();
    assert_eq!(c.sync(ro), Err(Error::NoRight));
    assert_eq!(c.fs.commits, 2);
    c.gone(ro);
    c.gone(h);
    assert_eq!(c.fs.commits, 3);
}

#[test]
fn the_record_limit() {
    let mut c = Core::with_limit(MemFs::new("Test"), 3);
    let root = c.root().unwrap();
    let (a, _) = c.create(root, "a", Kind::File, ALL).unwrap();
    c.open(root, "a", READ).unwrap();
    assert_eq!(c.open(root, "a", READ).map(|_| ()), Err(Error::TooManyOpen));
    assert_eq!(c.reduce(root, READ), Err(Error::TooManyOpen));
    c.gone(a);
    assert!(c.open(root, "a", READ).is_ok());
}

#[test]
fn read_only_volumes() {
    let (mut c, root) = new();
    let (f, _) = c.create(root, "f", Kind::File, ALL).unwrap();
    c.fs.read_only = true;
    assert!(c.info(root).unwrap().read_only);
    assert_eq!(c.write(f, 0, b"x"), Err(Error::ReadOnly));
    assert_eq!(c.create(root, "g", Kind::File, ALL).map(|_| ()), Err(Error::ReadOnly));
    assert_eq!(c.remove(root, "f"), Err(Error::ReadOnly));
}

/// A small, repeatable random number generator (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[(self.next() % from.len() as u64) as usize]
    }
}

/// A client sending random requests with random paths and badges, real and made up: nothing
/// may panic, records must add up, and no badge may reach more than its rights allow.
#[test]
fn a_hostile_client() {
    let (mut c, root) = new();
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let paths = ["a", "b", "a/b", "a/b/c", "", "..", "a/../b", "/a", "A", "x/y", "a//b", "é"];
    let mut held: Vec<(u64, u32)> = alloc::vec![(root, ALL)];
    for _ in 0..20_000 {
        let i = (rng.next() % held.len() as u64) as usize;
        let (b, rights) = held[i];
        let b = if rng.next().is_multiple_of(10) { rng.next() & 0x7FFF_FFFF_FFFF_FFFF } else { b };
        let p = rng.pick(&paths);
        let want = (rng.next() % 4) as u32;
        let new = match rng.next() % 15 {
            0 => c.open(b, p, want).map(|x| x.0),
            1 => c
                .create(
                    b,
                    p,
                    if rng.next().is_multiple_of(2) { Kind::File } else { Kind::Folder },
                    want,
                )
                .map(|x| x.0),
            2 => c.reduce(b, want),
            3 => c.remove(b, p).map(|_| 0),
            4 => c.rename(b, p, rng.pick(&paths), rng.next().is_multiple_of(2)).map(|_| 0),
            5 => c.write(b, rng.next() % 100, b"hello").map(|_| 0),
            6 => c.read(b, rng.next() % 100, 50).map(|_| 0),
            7 => c.set_size(b, rng.next() % 200).map(|_| 0),
            8 => c.list(b, rng.next() % 3, 5).map(|_| 0),
            9 => c.sync(b).map(|_| 0),
            10 => c.info(b).map(|_| 0),
            11 => c.version(b).map(|_| 0),
            12 => c.draft(b, &[]),
            13 => c.publish(b, rng.next().is_multiple_of(2)).map(|_| 0),
            _ => {
                if held.len() > 1 && i != 0 {
                    let (gone, _) = held.swap_remove(i);
                    c.gone(gone);
                }
                Ok(0)
            }
        };
        // A new record never has more rights than the record it came from.
        if let Ok(n) = new
            && n != 0
        {
            let r = c.info(n).map(|x| x.rights).unwrap_or(0);
            if b == held[i.min(held.len() - 1)].0 {
                assert_eq!(r & !rights, 0, "a record gained rights");
            }
            held.push((n, r));
        }
    }
    for (b, _) in held.drain(..) {
        c.gone(b);
    }
    assert_eq!(c.records(), 0);
}

/// Records per grant (note 0026, section 4): a limit holds whatever is opened through it, a
/// limit inside another counts against both, and one full share doesn't stop another.
#[test]
fn limits_share_records() {
    let (mut c, root) = new();
    let (a, _) = c.create(root, "a", Kind::Folder, ALL).unwrap();
    let (f, _) = c.create(root, "a/f", Kind::File, ALL).unwrap();
    c.gone(f);
    // A share of 3: the limited record itself and two more.
    let g = c.limit(a, ALL, 3).unwrap();
    assert_eq!(c.info(g).unwrap().rights, ALL);
    let (f1, _) = c.open(g, "f", READ).unwrap();
    let f2 = c.reduce(f1, READ).unwrap();
    assert_eq!(c.open(g, "f", READ).map(|_| ()), Err(Error::TooManyOpen));
    assert_eq!(c.reduce(g, READ), Err(Error::TooManyOpen));
    // Creating through a full share makes nothing.
    assert_eq!(c.create(g, "new", Kind::File, ALL).map(|_| ()), Err(Error::TooManyOpen));
    assert_eq!(c.open(a, "new", READ).map(|_| ()), Err(Error::NotFound));
    // Another grant of the same folder is unaffected.
    let h = c.limit(a, READ, 2).unwrap();
    let (h1, _) = c.open(h, "f", READ).unwrap();
    // And the unlimited record above can still open.
    let (x, _) = c.open(a, "f", READ).unwrap();
    c.gone(f2);
    let (f3, _) = c.open(g, "f", READ).unwrap();
    // A limit within a limit: never above it, and counting against both.
    assert_eq!(c.limit(g, READ, 4), Err(Error::BadArgument));
    c.gone(f3);
    let inner = c.limit(g, READ, 3).unwrap();
    assert_eq!(c.open(inner, "f", READ).map(|_| ()), Err(Error::TooManyOpen));
    c.gone(f1);
    let (i1, _) = c.open(inner, "f", READ).unwrap();
    // Rights still only shrink; zero records is no share at all.
    assert_eq!(c.limit(h, ALL, 1), Err(Error::NoRight));
    assert_eq!(c.limit(a, READ, 0), Err(Error::BadArgument));
    assert_eq!(c.limit(a, 4, 1), Err(Error::BadArgument));
    assert_eq!(c.limits_used(), 3);
    for b in [i1, inner, g, h1, h, x] {
        c.gone(b);
    }
    assert_eq!(c.limits_used(), 0);
    // The limits' slots are reused.
    let again = c.limit(a, READ, 1).unwrap();
    assert_eq!(c.limits_used(), 1);
    c.gone(again);
    c.gone(a);
    c.gone(root);
    assert_eq!(c.records(), 0);
    assert_eq!(c.limits_used(), 0);
}

/// Random opens, reductions, limits and goings, checked against a model that works out every
/// limit's count from which record each record was made through.
#[test]
fn limits_against_a_model() {
    let mut c = Core::with_limit(MemFs::new("Test"), 40);
    let root = c.root().unwrap();
    c.create(root, "f", Kind::File, ALL).map(|(b, _)| c.gone(b)).unwrap();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    // The model: for each live record, its badge and the chain of limits above it (as ids
    // into `maxes`), nearest first.
    let mut maxes: Vec<u32> = Vec::new();
    let mut held: Vec<(u64, Vec<usize>)> = alloc::vec![(root, Vec::new())];
    let count =
        |held: &[(u64, Vec<usize>)], l: usize| held.iter().filter(|h| h.1.contains(&l)).count();
    for _ in 0..20_000 {
        let i = (rng.next() % held.len() as u64) as usize;
        let (b, chain) = held[i].clone();
        let room = held.len() < 40 && chain.iter().all(|&l| count(&held, l) < maxes[l] as usize);
        match rng.next() % 5 {
            0 | 1 => {
                let r = if c.info(b).unwrap().stat.kind == Kind::Folder {
                    c.open(b, "f", READ).map(|x| x.0)
                } else {
                    c.reduce(b, READ)
                };
                assert_eq!(r.is_ok(), room, "open or reduce disagreed with the model");
                if let Ok(n) = r {
                    held.push((n, chain));
                }
            }
            2 => {
                let records = (rng.next() % 6) as u32 + 1;
                let nearest = chain.first().map(|&l| maxes[l]);
                let r = c.limit(b, READ, records);
                if nearest.is_some_and(|m| records > m) {
                    assert_eq!(r, Err(Error::BadArgument));
                } else {
                    assert_eq!(r.is_ok(), room, "limit disagreed with the model");
                }
                if let Ok(n) = r {
                    maxes.push(records);
                    let mut chain = chain;
                    chain.insert(0, maxes.len() - 1);
                    held.push((n, chain));
                }
            }
            _ => {
                if i != 0 {
                    let (gone, _) = held.swap_remove(i);
                    c.gone(gone);
                }
            }
        }
        assert_eq!(c.records(), held.len());
        // A limit is kept exactly while something is under it.
        let live = (0..maxes.len()).filter(|&l| count(&held, l) > 0).count();
        assert_eq!(c.limits_used(), live);
    }
    for (b, _) in held.drain(..) {
        c.gone(b);
    }
    assert_eq!(c.records(), 0);
    assert_eq!(c.limits_used(), 0);
}

/// Note 0034: a folder's watcher is told of each kind of change in it, and only in it.
#[test]
fn a_watched_folder_tells_of_changes_in_it_and_only_in_it() {
    let (mut c, root) = new();
    let (docs, _) = c.create(root, "Docs", Kind::Folder, ALL).unwrap();
    let (deep, _) = c.create(docs, "Deep", Kind::Folder, ALL).unwrap();
    c.create(root, "Other", Kind::Folder, ALL).unwrap();
    let (watcher, _) = c.open(root, "Docs", READ).unwrap();
    c.watch(watcher).unwrap();
    assert!(c.take_signals().is_empty(), "nothing has changed yet");
    // Made in it.
    let (f, _) = c.create(docs, "a.txt", Kind::File, ALL).unwrap();
    assert_eq!(c.take_signals(), [watcher]);
    assert!(c.take_signals().is_empty(), "told once per change");
    // A file in it written, and resized; also one opened by its path from the root.
    c.write(f, 0, b"hi").unwrap();
    assert_eq!(c.take_signals(), [watcher]);
    let (g, _) = c.open(root, "Docs/a.txt", ALL).unwrap();
    c.set_size(g, 1).unwrap();
    assert_eq!(c.take_signals(), [watcher]);
    // Changes elsewhere, or deeper down, don't count.
    c.create(root, "Other/b.txt", Kind::File, ALL).unwrap();
    c.create(deep, "c.txt", Kind::File, ALL).unwrap();
    assert!(c.take_signals().is_empty());
    // Renamed out of it, into it, and removed.
    c.rename(root, "Docs/a.txt", "Other/a.txt", false).unwrap();
    assert_eq!(c.take_signals(), [watcher]);
    c.rename(root, "Other/b.txt", "Docs/b.txt", false).unwrap();
    assert_eq!(c.take_signals(), [watcher]);
    c.remove(root, "Docs/b.txt").unwrap();
    assert_eq!(c.take_signals(), [watcher]);
    // A failed change tells nothing.
    assert!(c.remove(root, "Docs/nothing").is_err());
    assert!(c.take_signals().is_empty());
    // A watched folder removed, or moved, tells its own watcher: what it shows has gone.
    let (sub, _) = c.create(docs, "Sub", Kind::Folder, ALL).unwrap();
    c.watch(sub).unwrap();
    c.take_signals();
    c.rename(root, "Docs/Sub", "Other/Sub", false).unwrap();
    let mut told = c.take_signals();
    told.sort_unstable();
    let mut want = [watcher, sub];
    want.sort_unstable();
    assert_eq!(told, want);
    c.remove(root, "Other/Sub").unwrap();
    assert_eq!(c.take_signals(), [sub]);
    // Once the watching capability has gone, nobody is told.
    c.gone(watcher);
    c.create(docs, "d.txt", Kind::File, ALL).unwrap();
    assert!(c.take_signals().is_empty());
}

#[test]
fn only_what_can_be_read_can_be_watched_and_watches_are_bounded() {
    let (mut c, root) = new();
    let (f, _) = c.create(root, "a.txt", Kind::File, ALL).unwrap();
    // Files can be watched too (note 0035, section 3), with `READ` like folders.
    c.watch(f).unwrap();
    c.gone(f);
    let blind = c.reduce(root, WRITE).unwrap();
    assert_eq!(c.watch(blind), Err(Error::NoRight));
    // Watching again through the same capability replaces, and isn't counted twice.
    c.watch(root).unwrap();
    c.watch(root).unwrap();
    let mut watchers = Vec::new();
    for _ in 1..MAX_WATCHES {
        let b = c.reduce(root, READ).unwrap();
        c.watch(b).unwrap();
        watchers.push(b);
    }
    let one_more = c.reduce(root, READ).unwrap();
    assert_eq!(c.watch(one_more), Err(Error::TooManyOpen));
    // A change tells every watcher of the folder.
    c.create(root, "b.txt", Kind::File, ALL).unwrap();
    assert_eq!(c.take_signals().len(), MAX_WATCHES);
    // One going makes room.
    c.gone(watchers[0]);
    c.watch(one_more).unwrap();
}

// --- Versions, drafts and watched files (docs/design/0035-files-that-change.md) ---------------

/// Makes `path` hold `data`, committed, and gives a record for it with every right.
fn file_with(c: &mut Core<MemFs>, root: u64, path: &str, data: &[u8]) -> u64 {
    let (f, _) = c.create(root, path, Kind::File, ALL).unwrap();
    c.write(f, 0, data).unwrap();
    c.sync(f).unwrap();
    f
}

#[test]
fn versions_change_with_each_commit_and_only_then() {
    let (mut c, root) = new();
    let f = file_with(&mut c, root, "a.txt", b"one");
    let v1 = c.version(f).unwrap();
    assert_eq!(c.version(f).unwrap(), v1);
    c.write(f, 0, b"two").unwrap();
    c.sync(f).unwrap();
    let v2 = c.version(f).unwrap();
    assert_ne!(v2, v1, "same size, same second: still a new version");
    c.sync(f).unwrap();
    assert_eq!(c.version(f).unwrap(), v2, "a commit of nothing isn't a new version");
    // Another start of the server: versions from before never match.
    let (mut d, droot) = new();
    d.set_session(7);
    let g = file_with(&mut d, droot, "a.txt", b"one");
    assert_ne!(d.version(g).unwrap(), v1);
    // Reading the version needs `READ`; a folder has none.
    let w = c.reduce(f, WRITE).unwrap();
    assert_eq!(c.version(w), Err(Error::NoRight));
    assert_eq!(c.version(root), Err(Error::NotAFile));
}

#[test]
fn a_draft_is_private_until_published() {
    let (mut c, root) = new();
    let f = file_with(&mut c, root, "doc.txt", b"original");
    let v1 = c.version(f).unwrap();
    let d = c.draft(f, &v1).unwrap();
    assert_eq!(c.read(d, 0, 100).unwrap(), b"original", "a draft starts as the file");
    c.set_size(d, 0).unwrap();
    c.write(d, 0, b"edited").unwrap();
    assert_eq!(c.read(f, 0, 100).unwrap(), b"original", "nobody else sees a draft");
    assert_eq!(c.info(d).unwrap().stat.size, 6);
    let v2 = c.publish(d, false).unwrap();
    assert_ne!(v2, v1);
    assert_eq!(c.version(f).unwrap(), v2);
    assert_eq!(c.read(f, 0, 100).unwrap(), b"edited");
    assert_eq!(c.read(d, 0, 1), Err(Error::Gone), "a published draft has gone");
    c.gone(d);
    c.gone(f);
    assert_eq!(c.records(), 1, "only the root's record is left");
}

#[test]
fn a_save_over_someone_elses_change_is_refused_and_loses_nothing() {
    let (mut c, root) = new();
    let mine = file_with(&mut c, root, "shared.txt", b"start");
    let (theirs, _) = c.open(root, "shared.txt", ALL).unwrap();
    let v = c.version(mine).unwrap();
    let d = c.draft(mine, &v).unwrap();
    c.write(d, 0, b"MINE!").unwrap();
    // Someone else saves meanwhile.
    c.write(theirs, 0, b"THEIRS").unwrap();
    assert_eq!(c.publish(d, false), Err(Error::Changed), "their change isn't committed yet");
    c.sync(theirs).unwrap();
    assert_eq!(c.publish(d, false), Err(Error::Changed));
    assert_eq!(c.read(mine, 0, 100).unwrap(), b"THEIRS", "their save is untouched");
    assert_eq!(c.read(d, 0, 100).unwrap(), b"MINE!", "and so is mine, kept in the draft");
    // A draft can't start from a version that is gone either.
    assert_eq!(c.draft(mine, &v), Err(Error::Changed));
    // "Keep mine": publishing with force.
    c.publish(d, true).unwrap();
    assert_eq!(c.read(theirs, 0, 100).unwrap(), b"MINE!");
}

#[test]
fn drafts_need_write_belong_to_their_record_and_go_with_it() {
    let (mut c, root) = new();
    let f = file_with(&mut c, root, "a.txt", b"x");
    let reader = c.reduce(f, READ).unwrap();
    assert_eq!(c.draft(reader, &[]), Err(Error::NoRight));
    // A draft has its maker's rights and no more: one that may only write can't read the
    // file's contents through its draft (the hostile-client test found this).
    let writer = c.reduce(f, WRITE).unwrap();
    let blind = c.draft(writer, &[]).unwrap();
    assert_eq!(c.read(blind, 0, 1), Err(Error::NoRight));
    assert_eq!(c.info(blind).unwrap().rights, WRITE);
    c.gone(blind);
    assert_eq!(c.draft(root, &[]), Err(Error::NotAFile));
    assert_eq!(c.draft(f, &[0; 33]), Err(Error::BadArgument));
    assert_eq!(c.publish(f, true), Err(Error::BadArgument), "only a draft is published");
    let d = c.draft(f, &[]).unwrap();
    assert_eq!(c.draft(d, &[]), Err(Error::BadArgument), "no draft of a draft");
    assert_eq!(c.reduce(d, READ), Err(Error::BadArgument));
    assert_eq!(c.limit(d, READ, 2), Err(Error::BadArgument));
    assert_eq!(c.watch(d), Err(Error::BadArgument));
    c.sync(d).unwrap(); // nothing to do: a draft is durable only when published
    c.write(d, 0, b"y").unwrap();
    c.gone(d);
    assert_eq!(c.read(f, 0, 10).unwrap(), b"x", "a draft whose capability went is thrown away");
}

#[test]
fn drafts_in_memory_are_bounded() {
    let (mut c, root) = new();
    let f = file_with(&mut c, root, "a", b"");
    let d = c.draft(f, &[]).unwrap();
    let big = alloc::vec![7u8; 65536];
    let mut at = 0u64;
    let refused = loop {
        match c.write(d, at, &big) {
            Ok(_) => at += big.len() as u64,
            Err(e) => break e,
        }
    };
    assert_eq!(refused, Error::TooBig);
    assert_eq!(at as usize, crate::core::MAX_MEMORY_DRAFTS);
    c.set_size(d, 10).unwrap();
    // The room is given back as drafts shrink and go.
    let e = c.draft(f, &[]).unwrap();
    c.write(e, 0, &big).unwrap();
    c.gone(d);
    c.gone(e);
}

#[test]
fn a_watched_file_is_told_of_each_new_version() {
    let (mut c, root) = new();
    let f = file_with(&mut c, root, "a.txt", b"one");
    let (watcher, _) = c.open(root, "a.txt", READ).unwrap();
    c.watch(watcher).unwrap();
    c.write(f, 0, b"two").unwrap();
    assert!(c.take_signals().is_empty(), "uncommitted changes aren't a version");
    c.sync(f).unwrap();
    assert_eq!(c.take_signals(), [watcher]);
    let d = c.draft(f, &[]).unwrap();
    c.write(d, 0, b"three").unwrap();
    assert!(c.take_signals().is_empty(), "a draft is private");
    c.publish(d, false).unwrap();
    assert_eq!(c.take_signals(), [watcher]);
    // The last writer going commits, which is a new version too.
    c.write(f, 0, b"four").unwrap();
    c.gone(f);
    assert_eq!(c.take_signals(), [watcher]);
}

/// The same rules over RockFS, whose drafts and versions are its own (an extent list sharing the
/// file's blocks; the change count on the disk): the server must give the same answers.
#[test]
fn drafts_and_versions_over_rockfs() {
    use pbr_fs::memdisk::MemDisk;
    let mut disk = MemDisk::new(256 * 8);
    pbr_rockfs::format(&mut disk, "Test", [7; 16], 1_700_000_000).unwrap();
    let fs = pbr_rockfs::RockFs::mount(disk, || 1_800_000_000, false).unwrap();
    let mut c = Core::new(fs);
    let root = c.root().unwrap();
    let (mine, _) = c.create(root, "doc.txt", Kind::File, ALL).unwrap();
    c.write(mine, 0, b"start").unwrap();
    c.sync(mine).unwrap();
    let (theirs, _) = c.open(root, "doc.txt", ALL).unwrap();
    let (watcher, _) = c.open(root, "doc.txt", READ).unwrap();
    c.watch(watcher).unwrap();
    let v = c.version(mine).unwrap();
    let d = c.draft(mine, &v).unwrap();
    c.write(d, 0, b"MINE!").unwrap();
    assert_eq!(c.read(theirs, 0, 10).unwrap(), b"start");
    c.write(theirs, 0, b"THEIRS").unwrap();
    c.sync(theirs).unwrap();
    assert_eq!(c.take_signals(), [watcher]);
    assert_eq!(c.publish(d, false), Err(Error::Changed));
    assert_eq!(c.read(d, 0, 10).unwrap(), b"MINE!");
    let v2 = c.publish(d, true).unwrap();
    assert_eq!(c.version(theirs).unwrap(), v2);
    assert_eq!(c.read(theirs, 0, 10).unwrap(), b"MINE!");
    assert_eq!(c.take_signals(), [watcher]);
    c.unmount().unwrap();
    assert!(c.fs.check(false).unwrap().is_empty());
}
