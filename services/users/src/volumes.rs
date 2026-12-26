// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The live `/Volumes` folder (docs/design/0030-usb-devices-and-disks.md, section 8).
//!
//! An administrator's session has every volume under `/Volumes`. Volumes now come and go while
//! the system runs (a USB stick plugged in or pulled out), and a running program's file tree
//! can't be changed from outside, so `/Volumes` is one entry: a small folder this service
//! serves itself, through `pbr.file` (note 0014). It holds nothing of its own:
//! - `list` shows the volumes that are ready now, by label (a repeated label gets " 2");
//! - `open` of `LABEL/rest/of/path` opens `rest/of/path` on that volume and answers with the
//!   volume's filesystem server's own capability, so everything afterwards goes straight to
//!   that server, which checks rights and read-only volumes as it always does;
//! - it can't be written to itself: nothing can be made, removed or renamed at its top.
//!
//! **Keeping it revocable.** A folder capability promises that revoking it takes back
//! everything reached through it (note 0014, section 3). Here what is reached through it comes
//! from the filesystem servers, so each `/Volumes` capability (each *node* below, one per
//! badge) opens volumes through **copies of its own** of the volumes' roots, derived from its
//! parent node's copies (and the top node's from this service's own root of the volume).
//! A session's top node goes when its sandbox manager ends, and then every copy is revoked:
//! nothing a session's apps opened under `/Volumes` outlives the session.
//!
//! The kernel tells this service only that a capability has gone, not whether it was closed or
//! revoked, and closing must not take anything back (a program may close a folder and keep the
//! files it opened). So a node that goes is forgotten and its copies are closed, which leaves
//! what was opened through it working. That leaves one gap, written down in note 0030's
//! Changes: taking `/Volumes` itself back from a running app (an app the session trusts, which
//! is given the whole tree) doesn't take back what it already opened through it; stopping the
//! app, or the session ending, does.
//!
//! A `limit` (note 0026, section 4) is passed on: a limited node's copies are made with
//! `limit`, so whatever is opened through it counts against that many records on each volume.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use granite::endpoint::{Endpoint, ReplyCap};
use granite::interface::{CallError, OutCap};
use granite::message::Incoming;
use granite::notification::Notification;
use granite::sys::rights;
use pbr_interfaces::pbr_file::{self as file, FileError, FileRights, NodeInfo, NodeKind, Space};
use pbr_interfaces::pbr_storage::{self as storage, VolumeState};
use pbr_manifest::volume_names;

/// The bit a `/Volumes` capability's badge carries; the node's number is in the low 32 bits.
pub const VOLUMES: u64 = 1 << 43;
/// The most nodes at once (each is a `reduce` or `limit` of a `/Volumes` capability): past it,
/// `TooManyOpen`.
const MAX_NODES: usize = 4096;
/// How long a call to a filesystem server made on a program's behalf may take.
const CALL_MS: u64 = 30_000;
/// What a session's top node may do.
const ALL_RIGHTS: u32 = FileRights::READ.0 | FileRights::WRITE.0;

/// A volume that is ready, with this service's own copy of its root folder.
struct Root {
    /// The storage service's number for it.
    id: u32,
    /// Its name under `/Volumes`.
    name: String,
    client: file::Client,
    /// What the root allows: reading only, for the partition the machine starts from.
    rights: u32,
}

/// One `/Volumes` capability's state.
struct Node {
    /// The session it belongs to.
    session: u32,
    /// The node it was reduced or limited from (`None` for a session's top node).
    parent: Option<u64>,
    rights: u32,
    /// Its `limit`'s records, if it was made with one.
    records: Option<u32>,
    /// Its copies of the volumes' roots, made when first needed, by volume number.
    copies: BTreeMap<u32, file::Client>,
    /// Who to tell when the volumes change (`watch`, note 0034): its notification and bits.
    watch: Option<(Notification, u64)>,
}

/// The folder, for every session.
pub struct Volumes {
    roots: Vec<Root>,
    nodes: BTreeMap<u64, Node>,
    next: u64,
}

/// A failed call to a filesystem server, as an answer: its own error, or `Gone` if the server
/// itself has gone (its volume was taken away, or it is being restarted).
fn forwarded(e: CallError<FileError>) -> FileError {
    match e {
        CallError::Service(e) => e,
        _ => FileError::Gone,
    }
}

/// Splits `LABEL/rest` into the volume's name and the rest (which may be empty).
fn split(path: &str) -> Result<(&str, &str), FileError> {
    let (name, rest) = path.split_once('/').unwrap_or((path, ""));
    if name.is_empty() || (path.contains('/') && rest.is_empty()) {
        return Err(FileError::BadPath);
    }
    Ok((name, rest))
}

impl Volumes {
    pub fn new() -> Volumes {
        Volumes { roots: Vec::new(), nodes: BTreeMap::new(), next: 1 }
    }

    /// Whether `badge` is a `/Volumes` capability's.
    pub fn is_ours(badge: u64) -> bool {
        badge & VOLUMES != 0
    }

    /// Looks at the storage service's volumes again: opens those that have become ready, and
    /// forgets those that aren't any more (or whose server was restarted under the same
    /// number), revoking every node's copies of them. Answers whether anything changed.
    pub fn refresh(&mut self, storage: &storage::Client) -> bool {
        let Ok(list) = storage.list() else { return false };
        let ready: Vec<&storage::VolumeInfo> =
            list.iter().filter(|v| v.state == VolumeState::Ready).collect();
        let mut changed = false;
        // Gone, not ready, or its server has gone (it was restarted).
        let stale: Vec<u32> = self
            .roots
            .iter()
            .filter(|r| {
                !ready.iter().any(|v| v.id == r.id)
                    || r.client.info().is_err_and(|e| !matches!(e, CallError::Service(_)))
            })
            .map(|r| r.id)
            .collect();
        for id in stale {
            self.forget(id);
            changed = true;
        }
        for v in &ready {
            if self.roots.iter().any(|r| r.id == v.id) {
                continue;
            }
            match storage.open(v.id) {
                Ok(h) => {
                    let mut client = file::Client::new(Endpoint(h));
                    client.set_timeout_ms(CALL_MS);
                    let rights = match v.access {
                        storage::Access::System => FileRights::READ.0,
                        _ => ALL_RIGHTS,
                    };
                    self.roots.push(Root { id: v.id, name: String::new(), client, rights });
                    changed = true;
                }
                Err(e) => granite::warn!("users: volume {} can't be opened: {e}", v.id),
            }
        }
        if changed {
            // Names in the storage service's order, so that the same labels get the same
            // " 2" as before.
            self.roots.sort_by_key(|r| ready.iter().position(|v| v.id == r.id));
            let labels: Vec<&str> = self
                .roots
                .iter()
                .map(|r| ready.iter().find(|v| v.id == r.id).map_or("", |v| v.label.as_str()))
                .collect();
            let names = volume_names(&labels);
            for (r, name) in self.roots.iter_mut().zip(names) {
                r.name = name;
            }
            let names: Vec<&str> = self.roots.iter().map(|r| r.name.as_str()).collect();
            granite::info!("users: /Volumes has {}.", names.join(", "));
            // Whoever watches `/Volumes` lists it again (note 0034).
            for n in self.nodes.values() {
                if let Some((note, bits)) = &n.watch {
                    let _ = note.signal(*bits);
                }
            }
        }
        changed
    }

    /// Forgets volume `id`: every node's copy of it is revoked.
    fn forget(&mut self, id: u32) {
        self.roots.retain(|r| r.id != id);
        for n in self.nodes.values_mut() {
            if let Some(c) = n.copies.remove(&id) {
                let _ = c.endpoint().0.revoke();
            }
        }
    }

    /// The top `/Volumes` capability for session `session`'s tree.
    pub fn session_root(&mut self, endpoint: &Endpoint, session: u32) -> Result<Endpoint, String> {
        let number = self.new_node(session, None, ALL_RIGHTS, None).ok_or("too many nodes")?;
        // *Watched*, so that this service hears when the last copy has gone (note 0013).
        endpoint
            .mint_watched(VOLUMES | number, rights::SEND | rights::TRANSFER | rights::DUPLICATE)
            .map_err(|e| {
                self.nodes.remove(&number);
                alloc::format!("minting /Volumes: {e}")
            })
    }

    fn new_node(
        &mut self,
        session: u32,
        parent: Option<u64>,
        rights: u32,
        records: Option<u32>,
    ) -> Option<u64> {
        if self.nodes.len() >= MAX_NODES {
            return None;
        }
        // Numbers go round after 2^32 nodes: one still in use is skipped, since a badge that
        // reached two nodes would reach the wrong volumes. (There is always a free one: at
        // most `MAX_NODES` are in use.)
        let mut number = self.next;
        while self.nodes.contains_key(&number) {
            number = (number + 1) & 0xFFFF_FFFF;
            if number == 0 {
                number = 1;
            }
        }
        self.next = (number + 1) & 0xFFFF_FFFF;
        if self.next == 0 {
            self.next = 1;
        }
        let node = Node { session, parent, rights, records, copies: BTreeMap::new(), watch: None };
        self.nodes.insert(number, node);
        Some(number)
    }

    /// Session `session` has ended: everything opened through its `/Volumes` is taken back.
    pub fn end_session(&mut self, session: u32) {
        let tops: Vec<u64> =
            self.nodes.iter().filter(|(_, n)| n.session == session).map(|(&b, _)| b).collect();
        for b in tops {
            self.remove(b);
        }
    }

    /// The last copy of the capability with `badge` has gone (closed, revoked, or its holder
    /// ended). A session's top node going is the session ending: everything opened under its
    /// `/Volumes` is taken back. Any other node is forgotten, and the nodes made from it now
    /// hang from its parent: as with a filesystem server's capabilities, closing one doesn't
    /// take back what was made through it (note 0014, section 3), so its copies are closed,
    /// not revoked, and the kernel gives what was derived from them to their parents.
    pub fn gone(&mut self, badge: u64) {
        if !Self::is_ours(badge) {
            return;
        }
        let number = badge & 0xFFFF_FFFF;
        let Some(node) = self.nodes.get(&number) else { return };
        let (session, parent) = (node.session, node.parent);
        if parent.is_none() {
            return self.end_session(session);
        }
        for n in self.nodes.values_mut() {
            if n.parent == Some(number) {
                n.parent = parent;
            }
        }
        self.nodes.remove(&number);
    }

    /// Forgets node `number` and every node made from it, revoking their copies: everything
    /// opened through them is taken back.
    fn remove(&mut self, number: u64) {
        let mut doomed = alloc::vec![number];
        let mut i = 0;
        while i < doomed.len() {
            let b = doomed[i];
            doomed.extend(self.nodes.iter().filter(|(_, n)| n.parent == Some(b)).map(|(&c, _)| c));
            i += 1;
        }
        for b in doomed {
            if let Some(n) = self.nodes.remove(&b) {
                for c in n.copies.values() {
                    let _ = c.endpoint().0.revoke();
                }
            }
        }
    }

    /// Node `number`'s copy of volume `id`'s root, made (and its ancestors' copies first) if
    /// it hasn't one yet.
    fn copy(&mut self, number: u64, id: u32) -> Result<&file::Client, FileError> {
        // The nodes from `number` up to the first that has a copy (or the top), lowest first.
        let mut chain = Vec::new();
        let mut b = number;
        loop {
            let n = self.nodes.get(&b).ok_or(FileError::Gone)?;
            if n.copies.contains_key(&id) {
                break;
            }
            chain.push(b);
            match n.parent {
                Some(p) => b = p,
                None => break,
            }
        }
        // Made from the top down, each from its parent's copy.
        for &b in chain.iter().rev() {
            let n = &self.nodes[&b];
            let base = match n.parent {
                Some(p) => self.nodes.get(&p).and_then(|p| p.copies.get(&id)),
                None => self.roots.iter().find(|r| r.id == id).map(|r| &r.client),
            }
            .ok_or(FileError::Gone)?;
            // (More rights than the root has can't be asked for.)
            let allowed = self.roots.iter().find(|r| r.id == id).ok_or(FileError::Gone)?.rights;
            let rights = FileRights(n.rights & allowed);
            let mut made = match n.records {
                Some(records) => base.limit(rights, records),
                None => base.reduce(rights),
            }
            .map_err(forwarded)?;
            made.set_timeout_ms(CALL_MS);
            if let Some(n) = self.nodes.get_mut(&b) {
                n.copies.insert(id, made);
            }
        }
        self.nodes.get(&number).and_then(|n| n.copies.get(&id)).ok_or(FileError::Gone)
    }

    /// The volume called `name`, and node `number`'s copy of its root.
    fn volume(&mut self, number: u64, name: &str) -> Result<&file::Client, FileError> {
        let id = self.roots.iter().find(|r| r.name == name).map(|r| r.id);
        self.copy(number, id.ok_or(FileError::NotFound)?)
    }

    /// Serves a `pbr.file` request that came through a `/Volumes` capability. Answers the
    /// request back if it is for something else.
    pub fn dispatch(
        &mut self,
        msg: Incoming,
        buffer: &[u8],
        reply: ReplyCap,
    ) -> Option<(Incoming, ReplyCap)> {
        if !self.nodes.contains_key(&(msg.badge & 0xFFFF_FFFF)) {
            granite::warn!("users: a /Volumes capability that has gone was called.");
        }
        file::dispatch(self, msg, buffer, reply)
    }

    /// The node a request came through: its number and rights.
    fn node(&self, badge: u64) -> Result<(u64, u32), FileError> {
        let number = badge & 0xFFFF_FFFF;
        self.nodes.get(&number).map(|n| (number, n.rights)).ok_or(FileError::Gone)
    }

    /// A node below `badge`'s with `rights` (and a limit of `records`): its number.
    fn child(&mut self, badge: u64, r: FileRights, records: Option<u32>) -> Result<u64, FileError> {
        let (number, rights) = self.node(badge)?;
        if let Some(records) = records {
            // A limit within a limit, never above it.
            let mut b = Some(number);
            while let Some(n) = b.and_then(|b| self.nodes.get(&b)) {
                if records == 0 || n.records.is_some_and(|above| records > above) {
                    return Err(FileError::BadArgument);
                }
                b = n.parent;
            }
        }
        let session = self.nodes[&number].session;
        self.new_node(session, Some(number), rights & r.0, records).ok_or(FileError::TooManyOpen)
    }
}

fn answered(r: granite::Result<()>) {
    if let Err(e) = r
        && e != granite::Error::PeerGone
    {
        granite::warn!("users: answer failed: {e}");
    }
}

impl file::Server for Volumes {
    fn info(&mut self, reply: file::info::Reply) {
        answered(match self.node(reply.badge()) {
            Ok((_, rights)) => reply.ok(&NodeInfo {
                kind: NodeKind::Folder,
                rights: FileRights(rights),
                size: 0,
                created: 0,
                modified: 0,
                hidden: false,
                // Nothing can be written at its top (each volume says for itself).
                read_only: true,
            }),
            Err(e) => reply.err(e),
        })
    }

    fn reduce(&mut self, r: FileRights, reply: file::reduce::Reply) {
        match self.child(reply.badge(), r, None) {
            // Derived from the caller's capability: revoking that revokes this too.
            Ok(n) => {
                if reply.ok(OutCap::derived(VOLUMES | n, rights::ALL)).is_err() {
                    self.remove(n);
                }
            }
            Err(e) => answered(reply.err(e)),
        }
    }

    fn limit(&mut self, r: FileRights, records: u32, reply: file::limit::Reply) {
        match self.child(reply.badge(), r, Some(records)) {
            Ok(n) => {
                if reply.ok(OutCap::derived(VOLUMES | n, rights::ALL)).is_err() {
                    self.remove(n);
                }
            }
            Err(e) => answered(reply.err(e)),
        }
    }

    fn watch(&mut self, note: Notification, bits: u64, reply: file::watch::Reply) {
        answered(match self.node(reply.badge()) {
            Err(e) => reply.err(e),
            Ok((_, rights)) if rights & FileRights::READ.0 == 0 => reply.err(FileError::NoRight),
            Ok((number, _)) => {
                if let Some(n) = self.nodes.get_mut(&number) {
                    n.watch = Some((note, bits));
                }
                reply.ok()
            }
        })
    }

    fn space(&mut self, reply: file::space::Reply) {
        answered(match self.node(reply.badge()) {
            Ok(_) => reply.ok(&Space {
                total: 0,
                free: 0,
                label: String::from("Volumes"),
                filesystem: String::new(),
            }),
            Err(e) => reply.err(e),
        })
    }

    fn read(&mut self, _offset: u64, _max: u32, reply: file::read::Reply) {
        answered(reply.err(FileError::NotAFile))
    }

    fn write(&mut self, _offset: u64, _data: Vec<u8>, reply: file::write::Reply) {
        answered(reply.err(FileError::NotAFile))
    }

    fn set_size(&mut self, _size: u64, reply: file::set_size::Reply) {
        answered(reply.err(FileError::NotAFile))
    }

    fn sync(&mut self, reply: file::sync::Reply) {
        answered(reply.err(FileError::NotAFile))
    }

    // Versions and drafts are a file's (note 0035), and everything served here is a folder.
    fn version(&mut self, reply: file::version::Reply) {
        answered(reply.err(FileError::NotAFile))
    }

    fn draft(&mut self, _expected: Vec<u8>, reply: file::draft::Reply) {
        answered(reply.err(FileError::NotAFile))
    }

    fn publish(&mut self, _force: bool, reply: file::publish::Reply) {
        answered(reply.err(FileError::NotAFile))
    }

    fn open(&mut self, path: String, r: FileRights, reply: file::open::Reply) {
        let opened = (|| {
            let (number, rights) = self.node(reply.badge())?;
            if r.0 & !rights != 0 {
                return Err(FileError::NoRight);
            }
            let (name, rest) = split(&path)?;
            let root = self.volume(number, name)?;
            if rest.is_empty() {
                // The volume's root itself: a copy derived from this node's.
                let node = root.reduce(r).map_err(forwarded)?;
                let info = node.info().map_err(forwarded)?;
                Ok((node, info))
            } else {
                let o = root.open(rest, r).map_err(forwarded)?;
                Ok((o.node, o.info))
            }
        })();
        answered(match opened {
            Ok((node, info)) => reply.ok(node, &info),
            Err(e) => reply.err(e),
        })
    }

    fn create(&mut self, path: String, kind: NodeKind, r: FileRights, reply: file::create::Reply) {
        let made = (|| {
            let (number, rights) = self.node(reply.badge())?;
            if r.0 & !rights != 0 || rights & FileRights::WRITE.0 == 0 {
                return Err(FileError::NoRight);
            }
            let (name, rest) = split(&path)?;
            if rest.is_empty() {
                // A volume can't be made here.
                return Err(FileError::NoRight);
            }
            let c = self.volume(number, name)?.create(rest, kind, r).map_err(forwarded)?;
            Ok((c.node, c.info))
        })();
        answered(match made {
            Ok((node, info)) => reply.ok(node, &info),
            Err(e) => reply.err(e),
        })
    }

    fn list(&mut self, cursor: u64, max: u32, reply: file::list::Reply) {
        answered(match self.node(reply.badge()) {
            Err(e) => reply.err(e),
            Ok((_, rights)) if rights & FileRights::READ.0 == 0 => reply.err(FileError::NoRight),
            Ok(_) => {
                let first = usize::try_from(cursor).unwrap_or(usize::MAX).min(self.roots.len());
                let end = first.saturating_add((max as usize).clamp(1, 56)).min(self.roots.len());
                let entries: Vec<file::Entry> = self.roots[first..end]
                    .iter()
                    .map(|r| file::Entry {
                        name: r.name.clone(),
                        kind: NodeKind::Folder,
                        size: 0,
                        modified: 0,
                        hidden: false,
                    })
                    .collect();
                let next = if end < self.roots.len() { end as u64 } else { 0 };
                reply.ok(&entries, next)
            }
        })
    }

    fn remove(&mut self, path: String, reply: file::remove::Reply) {
        let r = (|| {
            let (number, rights) = self.node(reply.badge())?;
            if rights & FileRights::WRITE.0 == 0 {
                return Err(FileError::NoRight);
            }
            let (name, rest) = split(&path)?;
            if rest.is_empty() {
                return Err(FileError::NoRight);
            }
            self.volume(number, name)?.remove(rest).map_err(forwarded)
        })();
        answered(match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        })
    }

    fn rename(&mut self, from: String, to: String, replace: bool, reply: file::rename::Reply) {
        let r = (|| {
            let (number, rights) = self.node(reply.badge())?;
            if rights & FileRights::WRITE.0 == 0 {
                return Err(FileError::NoRight);
            }
            let ((a, from), (b, to)) = (split(&from)?, split(&to)?);
            if from.is_empty() || to.is_empty() {
                // Volumes can't be renamed here.
                return Err(FileError::NoRight);
            }
            if a != b {
                // A move between volumes is a copy, which is the caller's to do.
                return Err(FileError::BadArgument);
            }
            self.volume(number, a)?.rename(from, to, replace).map_err(forwarded)
        })();
        answered(match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::split;
    use pbr_interfaces::pbr_file::FileError;

    #[test]
    fn paths_split_at_the_volume() {
        assert_eq!(split("USB"), Ok(("USB", "")));
        assert_eq!(split("USB/a/b.txt"), Ok(("USB", "a/b.txt")));
        assert_eq!(split(""), Err(FileError::BadPath));
        assert_eq!(split("/a"), Err(FileError::BadPath));
        assert_eq!(split("USB/"), Err(FileError::BadPath));
    }
}
