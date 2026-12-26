// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The rules every filesystem server enforces (docs/design/0014-files-and-file-trees.md,
//! sections 2 to 4 and 7), as plain logic that the host tests drive directly.
//!
//! A program refers to a file or folder through a capability: an endpoint capability to this
//! server carrying a **badge**, a number the kernel attaches to every request made through it.
//! The badge picks a record in the **object table**: which node (file or folder) and which
//! rights. Everything here starts from "which badge is asking?", so a program can never name a
//! record it wasn't given: it can only send requests through capabilities it holds.
//!
//! The server never climbs out of a folder: paths only go down (no `..`), so a folder
//! capability confines its holder to that folder and what's inside it.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;
use pbr_fs::{Entry, Filesystem, FsError, Kind, NodeId, Space, Stat, Version};

/// The right to read: a file's contents, a folder's listing.
pub const READ: u32 = 1;
/// The right to change: a file's contents, a folder's entries.
pub const WRITE: u32 = 2;
/// Every right there is.
pub const ALL: u32 = READ | WRITE;

/// The most records a server keeps (note 0014, section 3).
pub const LIMIT: usize = 65536;
/// The longest path, in bytes.
pub const MAX_PATH: usize = 4096;
/// The longest name, in characters.
pub const MAX_NAME: usize = 255;
/// The most bytes one read or write moves.
pub const MAX_IO: usize = 65536;
/// The most entries in one listing (`list<Entry, 56>` in `pbr.file`).
pub const MAX_LIST: usize = 56;
/// The most watches at once, of folders and files (note 0034, section 1): past it,
/// `TooManyOpen`.
pub const MAX_WATCHES: usize = 256;
/// The most bytes the server holds in drafts kept in memory, all together (for filesystems
/// without drafts of their own, FAT32; note 0035, section 2): past it, `TooBig`.
pub const MAX_MEMORY_DRAFTS: usize = 16 << 20;

/// A badge: a record's slot in the low 32 bits, the slot's generation in bits 32 to 62. Never
/// 0 (slot 0 is never used), and bit 63 is never set, so badges with it set (like the control
/// badge) can't collide with records.
pub type Badge = u64;

/// What can go wrong, as `pbr.file` says it (note 0014, section 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// No such name.
    NotFound,
    /// The name is taken.
    AlreadyExists,
    /// A folder was needed.
    NotAFolder,
    /// A file was needed.
    NotAFile,
    /// The capability lacks the right.
    NoRight,
    /// A name breaks the rules.
    BadName,
    /// Empty names, `.`, `..`, a leading `/`, or too long.
    BadPath,
    /// Only an empty folder can be removed.
    FolderNotEmpty,
    /// Not enough free space.
    NoSpace,
    /// The volume can't be written.
    ReadOnly,
    /// Beyond what the filesystem holds.
    TooBig,
    /// The node was removed.
    Gone,
    /// The volume's structures are damaged here.
    Damaged,
    /// The disk failed.
    DiskError,
    /// The record limit has been reached.
    TooManyOpen,
    /// Anything else wrong with the request.
    BadArgument,
    /// The file isn't at the version expected: someone else changed it (note 0035, section 2).
    Changed,
}

impl From<FsError> for Error {
    fn from(e: FsError) -> Error {
        match e {
            FsError::NotFound => Error::NotFound,
            FsError::AlreadyExists => Error::AlreadyExists,
            FsError::NotAFolder => Error::NotAFolder,
            FsError::NotAFile => Error::NotAFile,
            FsError::BadName => Error::BadName,
            FsError::FolderNotEmpty => Error::FolderNotEmpty,
            FsError::NoSpace => Error::NoSpace,
            FsError::ReadOnly => Error::ReadOnly,
            FsError::TooBig => Error::TooBig,
            FsError::Gone => Error::Gone,
            FsError::Damaged => Error::Damaged,
            FsError::Disk => Error::DiskError,
            FsError::BadArgument => Error::BadArgument,
        }
    }
}

/// Facts about a node, as a capability for it sees them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    /// The node's facts.
    pub stat: Stat,
    /// The capability's rights.
    pub rights: u32,
    /// The volume can't be written.
    pub read_only: bool,
}

/// One record: what a badge stands for.
#[derive(Clone, Copy)]
struct Object {
    node: NodeId,
    kind: Kind,
    rights: u32,
    /// Changes were made through it, so its going may complete a save (note 0014, section 6).
    wrote: bool,
    /// The nearest limit above it (note 0026, section 4), as an index into [`Core`]'s limits,
    /// or `None` if only the server's own [`LIMIT`] applies.
    limit: Option<u32>,
    /// The folder it was found in (`None` for the root, or a node opened as itself), whose
    /// watchers hear when it is written (note 0034).
    parent: Option<NodeId>,
    /// For a draft (note 0035, section 2): which one, in [`Core`]'s drafts. `node` is then the
    /// file it is a draft of.
    draft: Option<u32>,
}

/// A draft: a private copy of a file, published into it in one step (note 0035, section 2).
struct Draft {
    /// The file's version when the draft started: publishing checks it is still that.
    base: Version,
    /// Where the draft's contents are.
    store: Store,
}

/// Where a draft's contents are kept.
enum Store {
    /// In the filesystem, as its own node (RockFS: an extent list sharing the file's blocks).
    Native(NodeId),
    /// In this server's memory, for a filesystem with no drafts of its own.
    Memory(Vec<u8>),
}

/// A share of the records (note 0026, section 4): what is opened, created, reduced or limited
/// through a capability made by `pbr.file.limit` (and through what that opens, and so on) may
/// hold at most `max` records at once. One program with one grant could otherwise fill every
/// record the server has, and no other program could open anything on that volume.
///
/// Limits nest: a record counts against its nearest limit and every limit above that one.
/// `used` counts every record under the limit, directly or through a limit inside it, so a
/// limit is no longer needed exactly when `used` comes back to 0 (its first record was made
/// with it, so it never starts at 0); its slot is then reused.
#[derive(Clone, Copy)]
struct Share {
    max: u32,
    used: u32,
    /// The limit this one was set within.
    parent: Option<u32>,
}

struct Slot {
    generation: u32,
    object: Option<Object>,
}

/// The server's records, and the filesystem behind them.
pub struct Core<F: Filesystem> {
    /// The filesystem.
    pub fs: F,
    slots: Vec<Slot>,
    free: Vec<u32>,
    live: usize,
    limit: usize,
    /// For each node with changes not yet committed, how many records made changes to it.
    writers: BTreeMap<NodeId, usize>,
    /// The limits set with `limit`; `None` for a slot free to reuse.
    shares: Vec<Option<Share>>,
    /// Folder watches (note 0034): which folder each watching badge watches.
    watches: BTreeMap<Badge, NodeId>,
    /// Folders and files changed since the watchers were last told.
    changed: BTreeSet<NodeId>,
    /// Drafts, by number; numbers aren't reused while the server runs.
    drafts: BTreeMap<u32, Draft>,
    next_draft: u32,
    /// Bytes held in drafts kept in memory.
    memory_drafts: usize,
    /// Files changed through a record and not yet committed: their next commit is a new version.
    dirty: BTreeSet<NodeId>,
    /// For filesystems that keep no versions of their own: how many versions each file has
    /// been through since the server started, and a number that is different for each start of
    /// the server ([`Core::set_session`]), so a version from an earlier start never matches.
    counts: BTreeMap<NodeId, u64>,
    session: u64,
}

/// Checks a path against note 0014's rules and splits it into names.
pub fn split_path(path: &str) -> Result<Vec<&str>, Error> {
    if path.is_empty() || path.len() > MAX_PATH {
        return Err(Error::BadPath);
    }
    let mut names = Vec::new();
    for name in path.split('/') {
        if name.is_empty() || name == "." || name == ".." {
            return Err(Error::BadPath); // a leading or doubled `/`, or a step sideways or up
        }
        check_name(name)?;
        names.push(name);
    }
    Ok(names)
}

/// The rules for every name, whatever the filesystem (note 0014, section 4).
pub fn check_name(name: &str) -> Result<(), Error> {
    let chars = name.chars().count();
    if chars == 0 || chars > MAX_NAME || name == "." || name == ".." {
        return Err(Error::BadName);
    }
    if name.chars().any(|c| c == '/' || (c as u32) < 32 || c as u32 == 127) {
        return Err(Error::BadName);
    }
    Ok(())
}

impl<F: Filesystem> Core<F> {
    /// A server for `fs`, with no records yet.
    pub fn new(fs: F) -> Core<F> {
        Core::with_limit(fs, LIMIT)
    }

    /// The same, with a smaller limit on records (for tests).
    pub fn with_limit(fs: F, limit: usize) -> Core<F> {
        let empty = Slot { generation: 0, object: None };
        Core {
            fs,
            slots: vec![empty],
            free: Vec::new(),
            live: 0,
            limit,
            writers: BTreeMap::new(),
            shares: Vec::new(),
            watches: BTreeMap::new(),
            changed: BTreeSet::new(),
            drafts: BTreeMap::new(),
            next_draft: 1,
            memory_drafts: 0,
            dirty: BTreeSet::new(),
            counts: BTreeMap::new(),
            session: 0,
        }
    }

    /// Sets the number that tells this start of the server from others (the time it started,
    /// say), used in the versions it keeps for filesystems that keep none (note 0035,
    /// section 1).
    pub fn set_session(&mut self, session: u64) {
        self.session = session;
    }

    /// How many records there are.
    pub fn records(&self) -> usize {
        self.live
    }

    /// How many slots the table has grown to (records are reused, so this stays small).
    pub fn slots_used(&self) -> usize {
        self.slots.len()
    }

    /// How many limits are in use (for tests: they must all go when their records do).
    pub fn limits_used(&self) -> usize {
        self.shares.iter().filter(|s| s.is_some()).count()
    }

    /// A record for the root folder, with every right: the badge the server mints itself.
    pub fn root(&mut self) -> Result<Badge, Error> {
        let root = self.fs.root();
        self.add(root, Kind::Folder, ALL, None, None)
    }

    /// The limits from `limit` upwards, nearest first.
    fn chain(&self, mut limit: Option<u32>) -> Vec<u32> {
        let mut out = Vec::new();
        while let Some(i) = limit {
            out.push(i);
            limit = self.shares[i as usize].and_then(|s| s.parent);
        }
        out
    }

    /// Whether one more record fits under `limit`, every limit above it, and the server.
    fn room(&self, limit: Option<u32>) -> bool {
        self.live < self.limit
            && self
                .chain(limit)
                .iter()
                .all(|&i| self.shares[i as usize].is_none_or(|s| s.used < s.max))
    }

    /// Adds a record under `limit` (the nearest limit above it), if that and every limit above
    /// it has room, and the server as a whole has.
    fn add(
        &mut self,
        node: NodeId,
        kind: Kind,
        rights: u32,
        limit: Option<u32>,
        parent: Option<NodeId>,
    ) -> Result<Badge, Error> {
        if !self.room(limit) {
            return Err(Error::TooManyOpen);
        }
        for i in self.chain(limit) {
            if let Some(s) = &mut self.shares[i as usize] {
                s.used += 1;
            }
        }
        let index = match self.free.pop() {
            Some(i) => i,
            None => {
                self.slots.push(Slot { generation: 0, object: None });
                (self.slots.len() - 1) as u32
            }
        };
        let slot = &mut self.slots[index as usize];
        slot.object = Some(Object { node, kind, rights, wrote: false, limit, parent, draft: None });
        self.live += 1;
        Ok(u64::from(slot.generation) << 32 | u64::from(index))
    }

    /// The record `badge` names. The kernel only delivers badges this server minted, so an
    /// unknown one means its record went with a gone notice: the capability no longer exists.
    fn get(&self, badge: Badge) -> Result<Object, Error> {
        let (index, generation) = ((badge & 0xFFFF_FFFF) as usize, (badge >> 32) as u32);
        match self.slots.get(index) {
            Some(Slot { generation: g, object: Some(o) }) if *g == generation && index != 0 => {
                Ok(*o)
            }
            _ => Err(Error::BadArgument),
        }
    }

    /// Every capability carrying `badge` has gone: forget the record, and if it was the last
    /// one through which its file was changed, make the changes durable (note 0014, section 6).
    /// Also called when a reply carrying a new capability couldn't be delivered.
    pub fn gone(&mut self, badge: Badge) {
        let Ok(o) = self.get(badge) else { return };
        self.watches.remove(&badge);
        if let Some(id) = o.draft {
            self.drop_draft(id);
        }
        let index = (badge & 0xFFFF_FFFF) as usize;
        let slot = &mut self.slots[index];
        slot.object = None;
        // Generations wrap within 31 bits, so bit 63 of a badge is never set.
        slot.generation = (slot.generation + 1) & 0x7FFF_FFFF;
        self.free.push(index as u32);
        self.live -= 1;
        // It no longer counts against its limits; a limit with nothing left under it goes.
        for i in self.chain(o.limit) {
            let share = &mut self.shares[i as usize];
            if let Some(s) = share {
                s.used -= 1;
                if s.used == 0 {
                    *share = None;
                }
            }
        }
        if o.wrote {
            let left = match self.writers.get_mut(&o.node) {
                Some(n) => {
                    *n -= 1;
                    *n
                }
                None => 0,
            };
            if left == 0 {
                self.writers.remove(&o.node);
                // A file removed meanwhile is `Gone`: there's nothing left to save.
                if self.fs.commit(o.node).is_ok() {
                    self.committed(o.node);
                }
            }
        }
    }

    /// Needs `right` on `o`.
    fn need(o: &Object, right: u32) -> Result<(), Error> {
        if o.rights & right == right { Ok(()) } else { Err(Error::NoRight) }
    }

    fn folder(&self, badge: Badge) -> Result<Object, Error> {
        let o = self.get(badge)?;
        if o.kind != Kind::Folder {
            return Err(Error::NotAFolder);
        }
        Ok(o)
    }

    fn file(&self, badge: Badge) -> Result<Object, Error> {
        let o = self.get(badge)?;
        if o.kind != Kind::File {
            return Err(Error::NotAFile);
        }
        Ok(o)
    }

    /// Follows `names` down from `node`. Every step must be a folder.
    fn walk(&mut self, mut node: NodeId, names: &[&str]) -> Result<NodeId, Error> {
        for name in names {
            if self.fs.stat(node)?.kind != Kind::Folder {
                return Err(Error::NotAFolder);
            }
            node = self.fs.lookup(node, name)?;
        }
        Ok(node)
    }

    /// Facts about what `badge` names.
    pub fn info(&mut self, badge: Badge) -> Result<Info, Error> {
        let o = self.get(badge)?;
        let stat = match o.draft {
            Some(id) => match &self.drafts.get(&id).ok_or(Error::Gone)?.store {
                Store::Native(d) => self.fs.stat(*d)?,
                Store::Memory(bytes) => Stat {
                    kind: Kind::File,
                    size: bytes.len() as u64,
                    created: 0,
                    modified: 0,
                    hidden: false,
                },
            },
            None => self.fs.stat(o.node)?,
        };
        Ok(Info { stat, rights: o.rights, read_only: self.fs.read_only() })
    }

    /// A new record for the same node with only `rights` (which must be a subset).
    pub fn reduce(&mut self, badge: Badge, rights: u32) -> Result<Badge, Error> {
        let o = self.get(badge)?;
        if o.draft.is_some() {
            // A draft belongs to the one record that made it.
            return Err(Error::BadArgument);
        }
        if rights & !ALL != 0 {
            return Err(Error::BadArgument);
        }
        Self::need(&o, rights)?;
        self.fs.stat(o.node)?; // a removed node stays removed
        self.add(o.node, o.kind, rights, o.limit, o.parent)
    }

    /// Like [`Core::reduce`], but the new record and everything made through it may hold at
    /// most `records` records at once, counting the new record itself; those also count against
    /// every limit above it (note 0026, section 4). A limit can be set within a limit, never
    /// above it: `records` may not be more than the nearest limit's own.
    pub fn limit(&mut self, badge: Badge, rights: u32, records: u32) -> Result<Badge, Error> {
        let o = self.get(badge)?;
        if rights & !ALL != 0 || records == 0 || o.draft.is_some() {
            return Err(Error::BadArgument);
        }
        if let Some(i) = o.limit
            && self.shares[i as usize].is_some_and(|s| records > s.max)
        {
            return Err(Error::BadArgument);
        }
        Self::need(&o, rights)?;
        self.fs.stat(o.node)?;
        // The new limit takes a free slot (or a new one); it starts with nothing under it and
        // gets its first record from `add`, which also checks the limits above have room.
        let share = Share { max: records, used: 0, parent: o.limit };
        let at = match self.shares.iter().position(|s| s.is_none()) {
            Some(i) => {
                self.shares[i] = Some(share);
                i
            }
            None => {
                self.shares.push(Some(share));
                self.shares.len() - 1
            }
        } as u32;
        match self.add(o.node, o.kind, rights, Some(at), o.parent) {
            Ok(b) => Ok(b),
            Err(e) => {
                self.shares[at as usize] = None;
                Err(e)
            }
        }
    }

    /// The volume's size and free space.
    pub fn space(&mut self, badge: Badge) -> Result<Space, Error> {
        self.get(badge)?;
        Ok(self.fs.space()?)
    }

    /// Reads up to `max` bytes from `offset`.
    pub fn read(&mut self, badge: Badge, offset: u64, max: u32) -> Result<Vec<u8>, Error> {
        let o = self.file(badge)?;
        Self::need(&o, READ)?;
        let max = (max as usize).min(MAX_IO);
        if let Some(id) = o.draft {
            match &self.drafts.get(&id).ok_or(Error::Gone)?.store {
                Store::Memory(bytes) => {
                    let from = usize::try_from(offset).unwrap_or(usize::MAX).min(bytes.len());
                    return Ok(bytes[from..(from + max).min(bytes.len())].to_vec());
                }
                Store::Native(d) => {
                    let d = *d;
                    let mut buf = vec![0u8; max];
                    let n = self.fs.read(d, offset, &mut buf)?;
                    buf.truncate(n.min(max));
                    return Ok(buf);
                }
            }
        }
        let mut buf = vec![0u8; max];
        let n = self.fs.read(o.node, offset, &mut buf)?;
        buf.truncate(n.min(max));
        Ok(buf)
    }

    /// Notes that the record at `badge` changed its file.
    fn wrote(&mut self, badge: Badge, o: Object) {
        if !o.wrote {
            if let Some(Slot { object: Some(obj), .. }) =
                self.slots.get_mut((badge & 0xFFFF_FFFF) as usize)
            {
                obj.wrote = true;
            }
            *self.writers.entry(o.node).or_insert(0) += 1;
        }
        self.dirty.insert(o.node);
    }

    /// Writes `data` at `offset`.
    pub fn write(&mut self, badge: Badge, offset: u64, data: &[u8]) -> Result<u32, Error> {
        let o = self.file(badge)?;
        Self::need(&o, WRITE)?;
        if data.len() > MAX_IO {
            return Err(Error::BadArgument);
        }
        if let Some(id) = o.draft {
            let end = offset.checked_add(data.len() as u64).ok_or(Error::TooBig)?;
            self.draft_resize(id, None, Some(end))?;
            match &mut self.drafts.get_mut(&id).ok_or(Error::Gone)?.store {
                Store::Memory(bytes) => {
                    bytes[offset as usize..end as usize].copy_from_slice(data);
                }
                Store::Native(d) => {
                    let d = *d;
                    self.fs.write(d, offset, data)?;
                }
            }
            return Ok(data.len() as u32);
        }
        let n = self.fs.write(o.node, offset, data)?;
        self.wrote(badge, o);
        self.changed_in(o.parent);
        Ok(n as u32)
    }

    /// Sets the file's size.
    pub fn set_size(&mut self, badge: Badge, size: u64) -> Result<(), Error> {
        let o = self.file(badge)?;
        Self::need(&o, WRITE)?;
        if let Some(id) = o.draft {
            return self.draft_resize(id, Some(size), None);
        }
        self.fs.set_size(o.node, size)?;
        self.wrote(badge, o);
        self.changed_in(o.parent);
        Ok(())
    }

    /// Makes the file's changes durable. Needs `WRITE`: otherwise a program that can only read
    /// a file could make another's half-finished save durable, and a crash then would leave the
    /// file half saved, which "write everything, then `sync`" promises never happens on RockFS
    /// (note 0014, section 6).
    pub fn sync(&mut self, badge: Badge) -> Result<(), Error> {
        let o = self.file(badge)?;
        Self::need(&o, WRITE)?;
        if let Some(id) = o.draft {
            // A draft becomes durable only by being published.
            return self.drafts.get(&id).map(|_| ()).ok_or(Error::Gone);
        }
        self.fs.commit(o.node)?;
        self.committed(o.node);
        Ok(())
    }

    /// Opens `path` below the folder `badge` names, with `rights` (at most the folder's).
    pub fn open(&mut self, badge: Badge, path: &str, rights: u32) -> Result<(Badge, Info), Error> {
        let o = self.folder(badge)?;
        if rights & !ALL != 0 {
            return Err(Error::BadArgument);
        }
        Self::need(&o, rights)?;
        let names = split_path(path)?;
        // The folder it is in, then the node: a file remembers its folder for watchers.
        let (parent, node) = match names.split_last() {
            Some((last, parents)) => {
                let parent = self.walk(o.node, parents)?;
                (Some(parent), self.walk(parent, &[last])?)
            }
            None => (o.parent, o.node),
        };
        let stat = self.fs.stat(node)?;
        let b = self.add(node, stat.kind, rights, o.limit, parent)?;
        Ok((b, Info { stat, rights, read_only: self.fs.read_only() }))
    }

    /// Creates `path`'s last name below the folder `badge` names (which needs `WRITE`), and
    /// opens it with `rights` (at most the folder's).
    pub fn create(
        &mut self,
        badge: Badge,
        path: &str,
        kind: Kind,
        rights: u32,
    ) -> Result<(Badge, Info), Error> {
        let o = self.folder(badge)?;
        if rights & !ALL != 0 {
            return Err(Error::BadArgument);
        }
        Self::need(&o, WRITE | rights)?;
        let names = split_path(path)?;
        let (last, parents) = names.split_last().ok_or(Error::BadPath)?;
        let parent = self.walk(o.node, parents)?;
        if self.fs.stat(parent)?.kind != Kind::Folder {
            return Err(Error::NotAFolder);
        }
        // Room for its record is checked first, so that a full share doesn't leave behind a
        // file made but not opened.
        if !self.room(o.limit) {
            return Err(Error::TooManyOpen);
        }
        let node = self.fs.create(parent, last, kind)?;
        self.changed_in(Some(parent));
        let stat = self.fs.stat(node)?;
        let b = self.add(node, kind, rights, o.limit, Some(parent))?;
        Ok((b, Info { stat, rights, read_only: self.fs.read_only() }))
    }

    /// Lists the folder from `cursor`: at most `max` entries, and never more than
    /// [`MAX_LIST`], the most `pbr.file`'s reply can carry with the longest names.
    pub fn list(
        &mut self,
        badge: Badge,
        cursor: u64,
        max: u32,
    ) -> Result<(Vec<Entry>, u64), Error> {
        let o = self.folder(badge)?;
        Self::need(&o, READ)?;
        let max = (max as usize).min(MAX_LIST);
        let mut out: Vec<Entry> = Vec::new();
        let next = self.fs.list(o.node, cursor, &mut |e| {
            if out.len() >= max {
                return false;
            }
            out.push(e);
            true
        })?;
        Ok((out, next))
    }

    /// Removes the file or empty folder `path` names, below the folder `badge` names.
    pub fn remove(&mut self, badge: Badge, path: &str) -> Result<(), Error> {
        let o = self.folder(badge)?;
        Self::need(&o, WRITE)?;
        let names = split_path(path)?;
        let (last, parents) = names.split_last().ok_or(Error::BadPath)?;
        let parent = self.walk(o.node, parents)?;
        // A folder removed tells its own watchers too: what they show has gone.
        let node = self.fs.lookup(parent, last).ok();
        self.fs.remove(parent, last)?;
        self.changed_in(Some(parent));
        self.changed_in(node);
        Ok(())
    }

    /// Renames or moves `from` to `to`, both below the folder `badge` names.
    pub fn rename(
        &mut self,
        badge: Badge,
        from: &str,
        to: &str,
        replace: bool,
    ) -> Result<(), Error> {
        let o = self.folder(badge)?;
        Self::need(&o, WRITE)?;
        let (f, t) = (split_path(from)?, split_path(to)?);
        let (f_last, f_parents) = f.split_last().ok_or(Error::BadPath)?;
        let (t_last, t_parents) = t.split_last().ok_or(Error::BadPath)?;
        let from_parent = self.walk(o.node, f_parents)?;
        let to_parent = self.walk(o.node, t_parents)?;
        // A folder moved or renamed tells its own watchers too: the path they show is gone.
        let node = self.fs.lookup(from_parent, f_last).ok();
        self.fs.rename(from_parent, f_last, to_parent, t_last, replace)?;
        self.changed_in(Some(from_parent));
        self.changed_in(Some(to_parent));
        self.changed_in(node);
        Ok(())
    }

    /// The version of the file `badge` names (note 0035, section 1). Needs `READ`.
    pub fn version(&mut self, badge: Badge) -> Result<Version, Error> {
        let o = self.file(badge)?;
        Self::need(&o, READ)?;
        if o.draft.is_some() {
            return Err(Error::BadArgument);
        }
        self.version_of(o.node)
    }

    /// The version of `node`: the filesystem's own, or else one this server keeps: its start's
    /// number, its count of the file's versions, and the file's time and size.
    fn version_of(&mut self, node: NodeId) -> Result<Version, Error> {
        if let Some(v) = self.fs.version(node)? {
            return Ok(v);
        }
        let stat = self.fs.stat(node)?;
        let mut v = [0u8; 32];
        v[0..8].copy_from_slice(&self.session.to_le_bytes());
        v[8..16].copy_from_slice(&self.counts.get(&node).copied().unwrap_or(0).to_le_bytes());
        v[16..24].copy_from_slice(&stat.modified.to_le_bytes());
        v[24..32].copy_from_slice(&stat.size.to_le_bytes());
        Ok(v)
    }

    /// Notes that `node` was committed: if it had changes, that's a new version, and anyone
    /// watching it is told.
    fn committed(&mut self, node: NodeId) {
        if self.dirty.remove(&node) {
            *self.counts.entry(node).or_insert(0) += 1;
            self.changed_in(Some(node));
        }
    }

    /// Starts a draft of the file `badge` names, holding its committed contents, if it is at
    /// version `expected` now (`Changed` if not; an empty `expected` takes whatever it is).
    /// Needs `WRITE`. The draft is a new record with the same rights as `badge`'s, counted
    /// against the same limits (note 0035, section 2): never more, since a draft starts as a
    /// copy of the file, and a record that may only write must not read the file through it.
    pub fn draft(&mut self, badge: Badge, expected: &[u8]) -> Result<Badge, Error> {
        let o = self.file(badge)?;
        Self::need(&o, WRITE)?;
        if o.draft.is_some() || expected.len() > 32 {
            return Err(Error::BadArgument);
        }
        let base = self.version_of(o.node)?;
        if !expected.is_empty() && expected != base {
            return Err(Error::Changed);
        }
        let store = match self.fs.draft(o.node)? {
            Some(d) => Store::Native(d),
            None => Store::Memory(self.read_committed(o.node)?),
        };
        let id = self.next_draft;
        self.next_draft = self.next_draft.checked_add(1).ok_or(Error::TooManyOpen)?;
        if let Store::Memory(bytes) = &store {
            self.memory_drafts += bytes.len();
        }
        self.drafts.insert(id, Draft { base, store });
        match self.add(o.node, Kind::File, o.rights, o.limit, o.parent) {
            Ok(b) => {
                if let Some(Slot { object: Some(obj), .. }) =
                    self.slots.get_mut((b & 0xFFFF_FFFF) as usize)
                {
                    obj.draft = Some(id);
                }
                Ok(b)
            }
            Err(e) => {
                self.drop_draft(id);
                Err(e)
            }
        }
    }

    /// The whole of a file, for a draft kept in memory: within what memory drafts may hold.
    fn read_committed(&mut self, node: NodeId) -> Result<Vec<u8>, Error> {
        let size = self.fs.stat(node)?.size;
        let size = usize::try_from(size).map_err(|_| Error::TooBig)?;
        if self.memory_drafts.saturating_add(size) > MAX_MEMORY_DRAFTS {
            return Err(Error::TooBig);
        }
        let mut out = vec![0u8; size];
        let mut done = 0;
        while done < size {
            let end = (done + MAX_IO).min(size);
            let n = self.fs.read(node, done as u64, &mut out[done..end])?;
            if n == 0 {
                out.truncate(done);
                break;
            }
            done += n;
        }
        Ok(out)
    }

    /// Makes draft `id` `size` bytes long, or at least `at_least` bytes long.
    fn draft_resize(
        &mut self,
        id: u32,
        size: Option<u64>,
        at_least: Option<u64>,
    ) -> Result<(), Error> {
        let used = self.memory_drafts;
        let d = self.drafts.get_mut(&id).ok_or(Error::Gone)?;
        match &mut d.store {
            Store::Native(node) => {
                if let Some(size) = size {
                    self.fs.set_size(*node, size)?;
                }
            }
            Store::Memory(bytes) => {
                let now = bytes.len();
                let want = match (size, at_least) {
                    (Some(s), _) => s,
                    (None, Some(a)) => a.max(now as u64),
                    (None, None) => now as u64,
                };
                let want = usize::try_from(want).map_err(|_| Error::TooBig)?;
                if want > now && used + (want - now) > MAX_MEMORY_DRAFTS {
                    return Err(Error::TooBig);
                }
                bytes.resize(want, 0);
                self.memory_drafts = used - now + want;
            }
        }
        Ok(())
    }

    /// Throws draft `id` away.
    fn drop_draft(&mut self, id: u32) {
        match self.drafts.remove(&id).map(|d| d.store) {
            Some(Store::Native(node)) => {
                let _ = self.fs.discard(node);
            }
            Some(Store::Memory(bytes)) => self.memory_drafts -= bytes.len(),
            None => {}
        }
    }

    /// Publishes the draft `badge` names (note 0035, section 2): makes it the file's contents,
    /// durably and in one step, if the file is still at the version the draft started from and
    /// has no changes waiting to be committed through another record; `Changed` otherwise, and
    /// the draft is kept (it can still be saved somewhere else). `force` publishes whatever the
    /// file is now: the user chose to keep their own. Answers the file's new version; the
    /// draft has gone afterwards.
    pub fn publish(&mut self, badge: Badge, force: bool) -> Result<Version, Error> {
        let o = self.file(badge)?;
        let id = o.draft.ok_or(Error::BadArgument)?;
        let base = self.drafts.get(&id).ok_or(Error::Gone)?.base;
        if !force && (self.version_of(o.node)? != base || self.dirty.contains(&o.node)) {
            return Err(Error::Changed);
        }
        match self.drafts.remove(&id).map(|d| d.store) {
            Some(Store::Native(d)) => {
                if let Err(e) = self.fs.publish(d) {
                    self.drafts.insert(id, Draft { base, store: Store::Native(d) });
                    return Err(e.into());
                }
            }
            Some(Store::Memory(bytes)) => {
                // Without drafts of its own, the filesystem replaces the whole file in one step
                // (FAT32 does), or, if it can't, is given it piece by piece and one commit: as
                // safe through a power cut as that filesystem's commit is.
                let result = match self.fs.replace(o.node, &bytes) {
                    Ok(true) => Ok(()),
                    Ok(false) => self.copy_in(o.node, &bytes),
                    Err(e) => Err(e.into()),
                };
                self.memory_drafts -= bytes.len();
                if let Err(e) = result {
                    self.memory_drafts += bytes.len();
                    self.drafts.insert(id, Draft { base, store: Store::Memory(bytes) });
                    return Err(e);
                }
            }
            None => return Err(Error::Gone),
        }
        // The file's uncommitted changes were replaced; this is a new version.
        self.dirty.insert(o.node);
        self.committed(o.node);
        self.changed_in(o.parent);
        self.version_of(o.node)
    }

    /// Writes `bytes` as the whole of file `node` and commits it.
    fn copy_in(&mut self, node: NodeId, bytes: &[u8]) -> Result<(), Error> {
        for (i, chunk) in bytes.chunks(MAX_IO).enumerate() {
            self.fs.write(node, (i * MAX_IO) as u64, chunk)?;
        }
        self.fs.set_size(node, bytes.len() as u64)?;
        Ok(self.fs.commit(node)?)
    }

    /// Watches the folder or file `badge` names (note 0034; note 0035, section 3): from now on
    /// [`Core::take_signals`] answers `badge` after something changes in the folder, or after a
    /// new version of the file is committed. Needs `READ`; replaces this badge's earlier watch
    /// (the same node, so nothing else changes); at most [`MAX_WATCHES`] at once.
    pub fn watch(&mut self, badge: Badge) -> Result<(), Error> {
        let o = self.get(badge)?;
        if o.draft.is_some() {
            return Err(Error::BadArgument);
        }
        Self::need(&o, READ)?;
        if !self.watches.contains_key(&badge) && self.watches.len() >= MAX_WATCHES {
            return Err(Error::TooManyOpen);
        }
        self.watches.insert(badge, o.node);
        Ok(())
    }

    /// Notes that the entries of `folder` changed, if anyone watches it.
    fn changed_in(&mut self, folder: Option<NodeId>) {
        if let Some(f) = folder
            && self.watches.values().any(|&w| w == f)
        {
            self.changed.insert(f);
        }
    }

    /// The badges whose folders have changed since the last call: the server signals each
    /// one's notification.
    pub fn take_signals(&mut self) -> Vec<Badge> {
        if self.changed.is_empty() {
            return Vec::new();
        }
        let changed = core::mem::take(&mut self.changed);
        self.watches.iter().filter(|(_, n)| changed.contains(n)).map(|(&b, _)| b).collect()
    }

    /// Commits everything and marks the volume clean.
    pub fn unmount(&mut self) -> Result<(), Error> {
        self.writers.clear();
        Ok(self.fs.unmount()?)
    }
}
