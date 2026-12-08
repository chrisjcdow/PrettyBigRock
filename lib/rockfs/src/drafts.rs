// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Drafts and versions (docs/design/0035-files-that-change.md, sections 1 and 2).
//!
//! A **draft** is a private copy of a file that a program writes, which nobody else sees until
//! it is **published**: then it becomes the file's contents in one step. On RockFS a draft costs
//! almost nothing to start, because of copy-on-write (see `content.rs`): it is just a second
//! extent list, which at first points at exactly the blocks the file's committed version uses.
//! Writing to the draft writes new blocks for the parts that change, as any change does;
//! publishing is an ordinary commit of the file's inode with the draft's extent list.
//!
//! The care needed is in **freeing blocks**. A file's committed blocks may now be pointed at by
//! drafts too, so when the file moves on (a commit, or another draft published) the blocks its
//! old version used can't simply be freed: a draft may still be reading them. Those blocks are
//! kept as the file's **orphans** until no draft points at them any more, and freed then.
//!
//! A draft is named by a `NodeId` whose inode number is 0, which no file or folder ever has
//! (inode 0 is never used), and whose upper half says which draft. Drafts live only in memory:
//! after a crash a draft is simply gone, and the blocks it wrote are unreferenced space that
//! the next check recovers, like any unfinished change.

use crate::content::{Pending, Target, Update};
use crate::extents::Extent;
use crate::inode::Inode;
use crate::runs::{Run, RunSet};
use crate::volume::RockFs;
use alloc::rc::Rc;
use alloc::vec::Vec;
use pbr_fs::{BlockDevice, FsError, NodeId, Version};

/// A draft: the file it is of, and its contents as they will be. `Pending`'s `fresh` holds the
/// blocks the draft wrote (only the draft points at them); its `stale` is unused.
pub(crate) struct Draft {
    /// The file's inode number.
    pub n: u32,
    /// Its generation, so a draft of a file that was removed is `Gone`.
    pub generation: u32,
    /// The draft's contents.
    pub p: Pending,
}

/// Whether `node` names a draft rather than a file or folder.
pub(crate) fn is_draft(node: NodeId) -> bool {
    node & 0xFFFF_FFFF == 0 && node != 0
}

/// The blocks an extent list points at.
fn runs_of(extents: &[Extent]) -> RunSet {
    let mut set = RunSet::default();
    for e in extents {
        set.insert(e.run());
    }
    set
}

/// The blocks of `a` that are not in `b`, and those that are.
fn split(a: &RunSet, b: &RunSet) -> (Vec<Run>, Vec<Run>) {
    let mut outside = a.clone();
    let mut inside = Vec::new();
    for r in b.runs() {
        let (taken, _) = outside.take(*r);
        inside.extend(taken);
    }
    (outside.runs().to_vec(), inside)
}

impl<D: BlockDevice> RockFs<D> {
    /// The version of `node`'s committed contents: its inode number and generation (which file),
    /// and its change count, modification time and size (which version). The count alone
    /// would do on a volume that has always counted; with the time and size too, a version
    /// written by a writer that doesn't count (1.3, which leaves the count at zero) still
    /// differs from the one before.
    pub(crate) fn version_of(&mut self, node: NodeId) -> Result<Version, FsError> {
        if is_draft(node) {
            return Err(FsError::BadArgument);
        }
        let (n, inode) = self.resolve(node)?;
        let mut v = [0u8; 32];
        v[0..4].copy_from_slice(&n.to_le_bytes());
        v[4..8].copy_from_slice(&inode.generation.to_le_bytes());
        v[8..16].copy_from_slice(&inode.changes.to_le_bytes());
        v[16..24].copy_from_slice(&inode.modified.to_le_bytes());
        v[24..32].copy_from_slice(&inode.size.to_le_bytes());
        Ok(v)
    }

    /// Starts a draft of file `node`, holding its committed contents.
    pub(crate) fn draft_start(&mut self, node: NodeId) -> Result<NodeId, FsError> {
        self.writable()?;
        let (n, inode) = self.resolve_file(node)?;
        let p = self.new_pending(n, &inode)?;
        let id = self.next_draft;
        // Draft numbers are never reused while mounted (a 32-bit count of drafts started), so an
        // old draft's `NodeId` can't reach a newer draft.
        self.next_draft = self.next_draft.checked_add(1).ok_or(FsError::NoSpace)?;
        self.drafts.insert(id, Draft { n, generation: inode.generation, p });
        Ok(u64::from(id) << 32)
    }

    /// The draft `node` names, checked to be of a file that still exists.
    fn draft_get(&mut self, node: NodeId) -> Result<u32, FsError> {
        let id = (node >> 32) as u32;
        let (n, generation) = match self.drafts.get(&id) {
            Some(d) => (d.n, d.generation),
            None => return Err(FsError::Gone),
        };
        let inode = self.read_inode(n, true)?;
        if !inode.in_use() || inode.generation != generation {
            return Err(FsError::Gone);
        }
        Ok(id)
    }

    /// A draft's size and modification time.
    pub(crate) fn draft_stat(&mut self, node: NodeId) -> Result<(u64, u64), FsError> {
        let id = self.draft_get(node)?;
        let d = &self.drafts[&id];
        Ok((d.p.size, d.p.modified))
    }

    /// A draft's size and extent list, for reading it.
    pub(crate) fn draft_contents(
        &mut self,
        node: NodeId,
    ) -> Result<(u64, Rc<Vec<Extent>>), FsError> {
        let id = self.draft_get(node)?;
        let d = &self.drafts[&id];
        Ok((d.p.size, d.p.extents.clone()))
    }

    /// Writes `patch` into a draft and makes it `new_size` bytes long, copy-on-write.
    pub(crate) fn draft_modify(
        &mut self,
        node: NodeId,
        patch: Option<(u64, &[u8])>,
        new_size: Option<u64>,
    ) -> Result<(), FsError> {
        self.writable()?;
        let id = self.draft_get(node)?;
        let Some(mut d) = self.drafts.remove(&id) else { return Err(FsError::Gone) };
        let end = match patch {
            Some((off, data)) => off.checked_add(data.len() as u64).ok_or(FsError::TooBig)?,
            None => 0,
        };
        let size = new_size.unwrap_or(d.p.size.max(end));
        let cow = match self.cow_apply(&d.p.extents, d.p.size, size, patch, false) {
            Ok(c) => c,
            Err(e) => {
                self.drafts.insert(id, d);
                return Err(e);
            }
        };
        // Blocks the change dropped: ones the draft wrote itself are freed at once; ones it
        // shared with the file (or with the file's older versions) stay where they belong.
        for run in cow.dropped {
            let (own, _shared) = d.p.fresh.take(run);
            self.release(&own);
        }
        for r in cow.new_runs {
            d.p.fresh.insert(r);
        }
        d.p.extents = Rc::new(cow.extents);
        d.p.size = size;
        d.p.modified = self.now();
        d.p.dirty = true;
        self.drafts.insert(id, d);
        Ok(())
    }

    /// Every block the drafts of file `n` point at, leaving out draft `except`.
    fn draft_blocks(&self, n: u32, except: Option<u32>) -> RunSet {
        let mut set = RunSet::default();
        for (id, d) in &self.drafts {
            if d.n == n && Some(*id) != except {
                for r in runs_of(&d.p.extents).runs() {
                    set.insert(*r);
                }
            }
        }
        set
    }

    /// Of `runs`, which file `n`'s version no longer uses, frees those no draft points at and
    /// keeps the rest as the file's orphans. Called once the new version is on the disk.
    pub(crate) fn release_shared(&mut self, n: u32, runs: &[Run]) {
        let shared = self.draft_blocks(n, None);
        let mut dropped = RunSet::default();
        for r in runs {
            dropped.insert(*r);
        }
        let (free, kept) = split(&dropped, &shared);
        self.release(&free);
        if !kept.is_empty() {
            let orphans = self.orphans.entry(n).or_default();
            for r in kept {
                orphans.insert(r);
            }
        }
    }

    /// Frees file `n`'s orphans that no draft and no committed version points at any more.
    fn tidy_orphans(&mut self, n: u32, committed: &[Extent]) {
        let Some(orphans) = self.orphans.remove(&n) else { return };
        let mut still = self.draft_blocks(n, None);
        for r in runs_of(committed).runs() {
            still.insert(*r);
        }
        let (free, kept) = split(&orphans, &still);
        self.release(&free);
        // Blocks a published draft made part of the file again are the file's now, not orphans.
        let committed = runs_of(committed);
        let mut left = RunSet::default();
        for r in kept {
            let (_, outside) = committed.clone().take(r);
            for o in outside {
                left.insert(o);
            }
        }
        if !left.runs().is_empty() {
            self.orphans.insert(n, left);
        }
    }

    /// Makes draft `node` the file's contents, durably, in one step (note 0035, section 2).
    /// Changes the file had that weren't committed are dropped: the server only publishes over
    /// them when the user chose to.
    pub(crate) fn draft_publish(&mut self, node: NodeId) -> Result<(), FsError> {
        self.writable()?;
        let id = self.draft_get(node)?;
        let n = self.drafts[&id].n;
        let inode: Inode = self.read_inode(n, true)?;
        let loaded = self.extents_loaded(n, &inode)?;
        // The file's own uncommitted changes go: their new blocks were only theirs.
        if let Some(p) = self.pending.remove(&n) {
            self.release(p.fresh.runs());
        }
        let Some(d) = self.drafts.remove(&id) else { return Err(FsError::Gone) };
        // What the committed version uses and the draft doesn't is freed after the commit, or
        // kept as an orphan while another draft still points at it.
        let (dropped, _) = split(&runs_of(&loaded.extents), &runs_of(&d.p.extents));
        let update = Update {
            target: Target::Inode(n),
            size: d.p.size,
            modified: d.p.modified,
            extents: &d.p.extents,
            old_tree: &loaded.tree,
            release: &[],
            privileged: false,
        };
        if let Err(e) = self.commit_update(&update) {
            // Nothing took effect; the draft is still there to publish again or save elsewhere.
            self.drafts.insert(id, d);
            return Err(e);
        }
        self.release_shared(n, &dropped);
        let extents = d.p.extents.clone();
        self.tidy_orphans(n, &extents);
        Ok(())
    }

    /// Throws draft `node` away, freeing the blocks only it used.
    pub(crate) fn draft_discard(&mut self, node: NodeId) -> Result<(), FsError> {
        let id = (node >> 32) as u32;
        let Some(d) = self.drafts.remove(&id) else { return Err(FsError::Gone) };
        self.release(d.p.fresh.runs());
        let n = d.n;
        if let Ok(inode) = self.read_inode(n, true)
            && inode.in_use()
            && inode.generation == d.generation
            && let Ok(loaded) = self.extents_loaded(n, &inode)
        {
            self.tidy_orphans(n, &loaded.extents);
        } else {
            // The file has gone: nothing committed points at its orphans.
            self.tidy_orphans(n, &[]);
        }
        Ok(())
    }

    /// Throws away every draft of file `n` (it is being removed).
    pub(crate) fn discard_drafts_of(&mut self, n: u32) {
        let ids: Vec<u32> = self.drafts.iter().filter(|(_, d)| d.n == n).map(|(i, _)| *i).collect();
        for id in ids {
            let _ = self.draft_discard(u64::from(id) << 32);
        }
    }
}
