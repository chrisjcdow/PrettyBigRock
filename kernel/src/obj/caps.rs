// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The kernel-wide derivation tree, and copying, moving, closing and revoking capabilities
//! (docs/design/0006-objects-and-capabilities.md, section 5).
//!
//! Each node's value says where the capability is: a slot in a process's table, or a mapping
//! (the hidden node a mapping gets, so revoking a memory capability unmaps it everywhere).
//!
//! Locking: the tree's sleeping lock comes first, then a process's table lock or space lock
//! (never both at once). Looking a handle up needs only the table lock.

use super::endpoint::Watch;
use super::process::Process;
use super::table::Entry;
use super::{Error, Object, require, rights};
use crate::mem::space::{Backing, Mapping, perm};
use crate::sync::{Mutex, MutexGuard};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use pbr_captree::{NodeId, Tree};

/// Where a capability is.
pub enum Owner {
    /// Being set up.
    Nowhere,
    /// In a process's table.
    Table {
        /// The process.
        process: Weak<Process>,
        /// Its handle there.
        handle: u32,
    },
    /// A mapping in a process's address space.
    Mapping {
        /// The process.
        process: Weak<Process>,
        /// Where the mapping starts.
        addr: u64,
    },
    /// An interrupt bound to a notification (see `crate::irq`).
    Binding {
        /// The interrupt number.
        id: u32,
    },
}

/// The tree.
pub type CapTree = Tree<Owner>;

static TREE: Mutex<CapTree> = Mutex::new(Tree::new());

/// Takes the tree's lock, for an operation spanning several capabilities (message delivery).
#[track_caller]
pub fn lock() -> MutexGuard<'static, CapTree> {
    TREE.lock()
}

/// What happens when a capability is put in `owner`'s table.
pub fn added(e: &Entry, owner: &Arc<Process>) {
    if let Some(w) = &e.watch {
        w.cap_added();
    }
    match &e.object {
        Object::Endpoint(ep) => ep.cap_added(e.rights),
        Object::Process(p) => p.cap_added(owner),
        _ => {}
    }
}

/// What happens when a capability leaves `owner`'s table: counts kept by objects, and threads
/// waiting through it, which must look again.
pub fn removed(e: &Entry, owner: &Arc<Process>) {
    if let Some(w) = &e.watch {
        w.cap_removed();
    }
    match &e.object {
        Object::Endpoint(ep) => {
            // A receiver watch belongs to its capability and goes with it (note 0019, section
            // 2). First, so that a capability that is itself the last receiver doesn't signal
            // its own watch on the way out.
            ep.unwatch_receiver(e.node);
            ep.cap_removed(e.rights);
        }
        Object::Notification(n) => n.wake_waiters(),
        Object::Process(p) => p.cap_removed(owner),
        _ => {}
    }
}

/// The capability `h` names in `p`'s table.
pub fn lookup(p: &Process, h: u32) -> Result<Entry, Error> {
    p.table.lock().get(h).cloned()
}

/// The capability `h` names in `p`'s table, and whether it is an **original**: a node with no
/// parent in the derivation tree, so that no other capability can revoke it (and unmap what was
/// mapped through it). A service given memory by a client checks this before mapping it for
/// good (note 0038, Changes, 17 December). The tree is locked first, as everywhere, so the
/// answer is about the node as it is, not one that has just gone.
pub fn lookup_original(p: &Process, h: u32) -> Result<(Entry, bool), Error> {
    let tree = TREE.lock();
    let e = lookup(p, h)?;
    let original = tree.contains(e.node) && tree.parent(e.node).is_none();
    Ok((e, original))
}

/// Puts a capability for `object` in `p`'s table, as a new node under `parent` (or an original).
pub fn insert(
    tree: &mut CapTree,
    p: &Arc<Process>,
    object: Object,
    rights: u32,
    badge: u64,
    parent: Option<NodeId>,
) -> Result<u32, Error> {
    insert_entry(tree, p, object, rights, badge, None, parent)
}

/// [`insert`], for a capability that carries a watched badge's record (note 0013).
pub fn insert_entry(
    tree: &mut CapTree,
    p: &Arc<Process>,
    object: Object,
    rights: u32,
    badge: u64,
    watch: Option<Arc<Watch>>,
    parent: Option<NodeId>,
) -> Result<u32, Error> {
    let node = match parent {
        Some(n) => tree.insert_child(n, Owner::Nowhere),
        None => tree.insert_root(Owner::Nowhere),
    }
    .map_err(|_| Error::OutOfMemory)?;
    let entry = Entry { object, rights, badge, watch, node };
    let h = match p.table.lock().insert(entry.clone()) {
        Ok(h) => h,
        Err(e) => {
            let _ = tree.remove(node);
            return Err(e);
        }
    };
    if let Some(o) = tree.get_mut(node) {
        *o = Owner::Table { process: Arc::downgrade(p), handle: h };
    }
    added(&entry, p);
    Ok(h)
}

/// A new original capability for `object`, with every right its type has.
pub fn create(p: &Arc<Process>, object: Object) -> Result<u32, Error> {
    let r = object.all_rights();
    insert(&mut TREE.lock(), p, object, r, 0, None)
}

/// A copy of `h` with rights masked by `mask`, and with `badge` if one is given (only an
/// unbadged endpoint capability can be given one).
pub fn duplicate(p: &Arc<Process>, h: u32, mask: u32, badge: Option<u64>) -> Result<u32, Error> {
    let mut tree = TREE.lock();
    let e = lookup(p, h)?;
    require(e.rights, rights::DUPLICATE)?;
    let (badge, watch) = match badge {
        Some(b) => {
            if !matches!(e.object, Object::Endpoint(_)) {
                return Err(Error::WrongType);
            }
            if e.badge != 0 {
                return Err(Error::BadState);
            }
            (b, None)
        }
        // A plain copy carries its original's badge, and shares its record if it's watched.
        None => (e.badge, e.watch.clone()),
    };
    insert_entry(&mut tree, p, e.object, e.rights & mask, badge, watch, Some(e.node))
}

/// `endpoint_mint_watched` (note 0013, section 1): a copy of the unbadged endpoint capability
/// `h` carrying `badge`, which the kernel counts so the endpoint's receiver is told when the
/// last capability carrying it has gone. Needs `DUPLICATE` and `RECEIVE`: only a service may
/// watch its own badges. The record is charged to `p`.
pub fn mint_watched(p: &Arc<Process>, h: u32, mask: u32, badge: u64) -> Result<u32, Error> {
    let mut tree = TREE.lock();
    let e = lookup(p, h)?;
    let Object::Endpoint(ep) = &e.object else { return Err(Error::WrongType) };
    require(e.rights, rights::DUPLICATE | rights::RECEIVE)?;
    if e.badge != 0 {
        return Err(Error::BadState);
    }
    // Badge 0 means "unbadged", which a client could mint from in turn.
    if badge == 0 {
        return Err(Error::InvalidArgument);
    }
    let watch = Watch::new(ep, badge, p.budget.charge(super::charge::NOTIFICATION)?);
    insert_entry(&mut tree, p, e.object, e.rights & mask, badge, Some(watch), Some(e.node))
}

/// `endpoint_watch_receiver` (docs/design/0019-kernel-1.3.md, section 2): asks for `bits` on
/// `n` once nobody can receive on the endpoint `h` names. Needs `SEND`: it is a client's
/// question about the service it calls. The watch belongs to this capability (not to copies
/// of it) and is charged to `p`.
pub fn watch_receiver(
    p: &Arc<Process>,
    h: u32,
    n: Arc<super::notification::Notification>,
    bits: u64,
) -> Result<(), Error> {
    // The tree's lock is held so the capability can't be closed, revoked or moved between
    // looking it up and recording the watch: `removed`, which takes the watch away again, runs
    // only after whoever removes the capability has held this lock.
    let _tree = TREE.lock();
    let e = lookup(p, h)?;
    let Object::Endpoint(ep) = &e.object else { return Err(Error::WrongType) };
    require(e.rights, rights::SEND)?;
    let charge = p.budget.charge(super::charge::NOTIFICATION)?;
    ep.watch_receiver(e.node, n, bits, charge);
    Ok(())
}

/// Closes `h`: its copies are given to its parent, so they keep working.
pub fn close(p: &Arc<Process>, h: u32) -> Result<(), Error> {
    let mut tree = TREE.lock();
    let e = p.table.lock().remove(h)?;
    let _ = tree.remove(e.node);
    drop(tree);
    removed(&e, p);
    Ok(())
}

/// Revokes `h`: destroys every capability derived from it, wherever it is, and keeps `h`.
pub fn revoke(p: &Arc<Process>, h: u32) -> Result<(), Error> {
    let mut tree = TREE.lock();
    let e = lookup(p, h)?;
    require(e.rights, rights::REVOKE)?;
    let mut dead = Vec::new();
    tree.revoke(e.node, |id, owner| dead.push((id, owner))).map_err(|_| Error::BadHandle)?;
    let mut gone_entries = Vec::new();
    let mut gone_maps: Vec<Mapping> = Vec::new();
    for (id, owner) in dead {
        match owner {
            Owner::Table { process, handle } => {
                let Some(q) = process.upgrade() else { continue };
                let x = {
                    let mut t = q.table.lock();
                    if t.holds(handle, id) { t.remove(handle).ok() } else { None }
                };
                if let Some(x) = x {
                    removed(&x, &q);
                    gone_entries.push(x);
                }
            }
            Owner::Mapping { process, addr } => {
                let Some(q) = process.upgrade() else { continue };
                let mut s = q.space.lock();
                if s.find(addr).is_some_and(|m| m.start == addr && m.node == Some(id))
                    && let Some(m) = s.remove(addr)
                {
                    gone_maps.push(m);
                }
            }
            Owner::Binding { id: irq } => crate::irq::release_node(irq, id),
            Owner::Nowhere => {}
        }
    }
    drop(tree);
    // The objects (and the memory behind the mappings) go only once nothing points at them.
    drop(gone_entries);
    drop(gone_maps);
    Ok(())
}

/// Moves or copies `h` from `from`'s table into `to`'s, with its rights masked by `mask`.
/// Returns the new handle and its rights.
pub fn give(
    tree: &mut CapTree,
    from: &Arc<Process>,
    h: u32,
    to: &Arc<Process>,
    mask: u32,
    moving: bool,
) -> Result<(u32, u32), Error> {
    let e = lookup(from, h)?;
    require(e.rights, rights::TRANSFER)?;
    if !moving {
        require(e.rights, rights::DUPLICATE)?;
        let r = e.rights & mask;
        let nh = insert_entry(tree, to, e.object, r, e.badge, e.watch, Some(e.node))?;
        return Ok((nh, r));
    }
    // A move keeps the node, and so its place in the tree. Put it in its new place first, so
    // counts kept by the object never pass through zero.
    let mut moved = e.clone();
    moved.rights &= mask;
    let nh = to.table.lock().insert(moved.clone())?;
    if let Some(o) = tree.get_mut(e.node) {
        *o = Owner::Table { process: Arc::downgrade(to), handle: nh };
    }
    added(&moved, to);
    // Nothing else can change `from`'s table entry while the tree is locked. The table's lock
    // must be let go before `removed`, as in `close` and `revoke`: `removed` takes the object's
    // own lock, and an endpoint's is held while a waiting caller checks its own table
    // (`still_held`), so holding a table's lock into it takes the two in the opposite order,
    // and two cores doing both at once wait for each other for ever. (In Rust, a lock guard
    // made in an `if let`'s condition lives until the end of the block, so it is taken out in a
    // statement of its own, whose guard is dropped at the semicolon.)
    let old = from.table.lock().remove(h);
    if let Ok(old) = old {
        removed(&old, from);
    }
    Ok((nh, moved.rights))
}

/// Maps part of the memory object or device memory `mem` (a capability in `caller`'s table)
/// into `target`. Returns where. The mapping gets a hidden node under the capability, so
/// revoking that capability, or one it came from, unmaps it. `combining` asks for
/// write-combining caching (device memory only).
#[allow(clippy::too_many_arguments)]
pub fn map(
    caller: &Arc<Process>,
    mem: u32,
    target: &Arc<Process>,
    offset: u64,
    len: u64,
    addr: u64,
    perms: u32,
    combining: bool,
) -> Result<u64, Error> {
    let mut tree = TREE.lock();
    let e = lookup(caller, mem)?;
    require(e.rights, rights::MAP)?;
    if matches!(e.object, Object::DeviceMemory(_)) && perms & perm::EXECUTE != 0 {
        return Err(Error::InvalidArgument); // device memory is never executable
    }
    let mut max = 0;
    for (p, r) in
        [(perm::READ, rights::READ), (perm::WRITE, rights::WRITE), (perm::EXECUTE, rights::EXECUTE)]
    {
        if e.rights & r != 0 {
            max |= p;
        }
    }
    if perms & !max != 0 {
        return Err(Error::NoRight);
    }
    let end = offset.checked_add(len).ok_or(Error::InvalidArgument)?;
    let (backing, size) = match &e.object {
        Object::Memory(m) => {
            if combining {
                return Err(Error::InvalidArgument);
            }
            (Backing::Memory(m.clone()), m.size())
        }
        Object::DeviceMemory(d) => {
            if perms & perm::EXECUTE != 0 {
                return Err(Error::InvalidArgument);
            }
            if len != 0 && end <= d.range.len() {
                let r = pbr_ranges::Range::new(d.range.start() + offset, len)
                    .map_err(|_| Error::InvalidArgument)?;
                if super::device::memory_is_owned(&r) {
                    return Err(Error::InvalidArgument);
                }
            }
            (Backing::Device { phys: d.range.start(), combining, _owner: d.clone() }, d.range.len())
        }
        _ => return Err(Error::WrongType),
    };
    if len == 0 || end > size {
        return Err(Error::InvalidArgument);
    }
    let node = tree.insert_child(e.node, Owner::Nowhere).map_err(|_| Error::OutOfMemory)?;
    let result = {
        let mut space = target.space.lock();
        let start = if addr == 0 { space.choose(len) } else { Ok(addr) };
        start.and_then(|start| {
            space
                .map(Mapping { start, len, mem: backing, offset, perms, max, node: Some(node) })
                .map(|()| start)
        })
    };
    match result {
        Ok(start) => {
            if let Some(o) = tree.get_mut(node) {
                *o = Owner::Mapping { process: Arc::downgrade(target), addr: start };
            }
            Ok(start)
        }
        Err(err) => {
            let _ = tree.remove(node);
            Err(err)
        }
    }
}

/// Makes a new object from the capability `h` (which needs `DUPLICATE`), as a child of it in
/// the derivation tree, with `h`'s rights masked by `mask`: slices of ranges, and interrupts
/// made from a pool. `make` gets the capability's entry.
pub fn derive(
    p: &Arc<Process>,
    h: u32,
    mask: u32,
    make: impl FnOnce(&Entry) -> Result<Object, Error>,
) -> Result<u32, Error> {
    let mut tree = TREE.lock();
    let e = lookup(p, h)?;
    require(e.rights, rights::DUPLICATE)?;
    let object = make(&e)?;
    insert(&mut tree, p, object, e.rights & mask, 0, Some(e.node))
}

/// Binds interrupt number `index` of the range `h` to `notification`, signalling `bits`.
pub fn bind_interrupt(
    p: &Arc<Process>,
    h: u32,
    index: u64,
    notification: Arc<super::notification::Notification>,
    bits: u64,
) -> Result<(), Error> {
    let mut tree = TREE.lock();
    let e = lookup(p, h)?;
    let Object::Interrupts(irq) = &e.object else { return Err(Error::WrongType) };
    require(e.rights, rights::BIND)?;
    let number = irq.number(index)?;
    let node = tree.insert_child(e.node, Owner::Nowhere).map_err(|_| Error::OutOfMemory)?;
    let binding = crate::irq::Binding {
        process: p.id,
        notification,
        bits,
        node,
        _object: irq.clone(),
        owed: false,
    };
    match crate::irq::bind(number, binding) {
        Ok(()) => {
            if let Some(o) = tree.get_mut(node) {
                *o = Owner::Binding { id: number };
            }
            Ok(())
        }
        Err(err) => {
            let _ = tree.remove(node);
            Err(err)
        }
    }
}

/// Releases the binding of interrupt `index` of the range `h`, which `p` must have made.
pub fn unbind_interrupt(p: &Arc<Process>, h: u32, index: u64) -> Result<(), Error> {
    let mut tree = TREE.lock();
    let e = lookup(p, h)?;
    let Object::Interrupts(irq) = &e.object else { return Err(Error::WrongType) };
    require(e.rights, rights::BIND)?;
    let number = irq.number(index)?;
    let node = crate::irq::unbind(number, p.id)?;
    let _ = tree.remove(node);
    Ok(())
}

/// Maps a memory object the kernel holds directly (not through a capability) into `target`:
/// for the root program, before it has any capabilities. The mapping has no node.
pub fn map_kernel(
    target: &Process,
    mem: Arc<crate::mem::object::MemoryObject>,
    addr: u64,
    perms: u32,
) -> Result<u64, Error> {
    let len = mem.size();
    let mut space = target.space.lock();
    let start = if addr == 0 { space.choose(len)? } else { addr };
    space.map(Mapping {
        start,
        len,
        mem: Backing::Memory(mem),
        offset: 0,
        perms,
        max: perms,
        node: None,
    })?;
    Ok(start)
}

/// Removes a mapping [`map_kernel`] made of `mem` at `addr`, if it is still there. The program may
/// have unmapped it and mapped something of its own in its place; that has a node in the
/// derivation tree, and isn't this function's to touch.
pub fn unmap_kernel(target: &Process, mem: &Arc<crate::mem::object::MemoryObject>, addr: u64) {
    let mut space = target.space.lock();
    let ours = space.find(addr).is_some_and(|m| {
        m.start == addr
            && m.node.is_none()
            && matches!(&m.mem, Backing::Memory(o) if Arc::ptr_eq(o, mem))
    });
    let removed = if ours { space.remove(addr) } else { None };
    // The lock goes first: dropping the mapping may free the memory object.
    drop(space);
    drop(removed);
}

/// Removes the mappings exactly covering `[addr, addr + len)` from `target`.
pub fn unmap(target: &Arc<Process>, addr: u64, len: u64) -> Result<(), Error> {
    let mut tree = TREE.lock();
    let maps = target.space.lock().unmap(addr, len)?;
    for m in &maps {
        if let Some(n) = m.node {
            let _ = tree.remove(n);
        }
    }
    drop(tree);
    drop(maps);
    Ok(())
}

/// Closes every capability a process holds and removes every mapping: the end of a process.
pub fn teardown(p: &Arc<Process>) {
    let mut tree = TREE.lock();
    let entries = p.table.lock().drain();
    for (_, e) in &entries {
        let _ = tree.remove(e.node);
    }
    let maps = p.space.lock().clear();
    for m in &maps {
        if let Some(n) = m.node {
            let _ = tree.remove(n);
        }
    }
    for n in crate::irq::release_process(p.id) {
        let _ = tree.remove(n);
    }
    drop(tree);
    for (_, e) in &entries {
        removed(e, p);
    }
}
