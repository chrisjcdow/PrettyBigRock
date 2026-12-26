// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The filesystem server's main loop (docs/design/0014-files-and-file-trees.md, section 7):
//! `pbr.file` requests go to [`Core`], answers with new capabilities are *derived* from the
//! capability the request came through (docs/design/0013-kernel-1.2.md, section 2), and gone
//! notices free records.
//!
//! A filesystem server is then just: mount the filesystem, and call [`run`].

use crate::core::{Badge, Core, Error, Info};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use granite::endpoint::{Endpoint, Event};
use granite::interface::OutCap;
use granite::notification::Notification;
use granite::sys::rights;
use granite::time;
use pbr_fs::{Filesystem, Kind};
use pbr_interfaces::pbr_file::{self as file, FileError, FileRights, NodeInfo, NodeKind, Space};
use pbr_interfaces::pbr_fs_control as control;
use pbr_interfaces::pbr_fs_host as host;

/// The badge of the control capability (`pbr.fs.control`), which only whoever started the
/// server holds. Records' badges never have bit 63 set, so it can't be confused with one.
pub const CONTROL: Badge = 1 << 63;

fn error(e: Error) -> FileError {
    match e {
        Error::NotFound => FileError::NotFound,
        Error::AlreadyExists => FileError::AlreadyExists,
        Error::NotAFolder => FileError::NotAFolder,
        Error::NotAFile => FileError::NotAFile,
        Error::NoRight => FileError::NoRight,
        Error::BadName => FileError::BadName,
        Error::BadPath => FileError::BadPath,
        Error::FolderNotEmpty => FileError::FolderNotEmpty,
        Error::NoSpace => FileError::NoSpace,
        Error::ReadOnly => FileError::ReadOnly,
        Error::TooBig => FileError::TooBig,
        Error::Gone => FileError::Gone,
        Error::Damaged => FileError::Damaged,
        Error::DiskError => FileError::DiskError,
        Error::TooManyOpen => FileError::TooManyOpen,
        Error::BadArgument => FileError::BadArgument,
        Error::Changed => FileError::Changed,
    }
}

fn kind(k: Kind) -> NodeKind {
    match k {
        Kind::File => NodeKind::File,
        Kind::Folder => NodeKind::Folder,
    }
}

fn node_info(i: &Info) -> NodeInfo {
    NodeInfo {
        kind: kind(i.stat.kind),
        rights: FileRights(i.rights),
        size: i.stat.size,
        created: i.stat.created,
        modified: i.stat.modified,
        hidden: i.stat.hidden,
        read_only: i.read_only,
    }
}

/// Reports a failed answer, other than to a caller that has gone.
fn answered(r: granite::Result<()>) {
    if let Err(e) = r
        && e != granite::Error::PeerGone
    {
        granite::warn!("fs: answer failed: {e}");
    }
}

/// `pbr.file`, for one request: `badge` is the capability it came through.
struct Files<'a, F: Filesystem> {
    core: &'a mut Core<F>,
    /// The notifications of folder watches (note 0034), by the watching capability's badge.
    notes: &'a mut BTreeMap<Badge, (Notification, u64)>,
    /// Set by the server's disk when the storage service said the volume's disk has gone.
    gone: Option<&'a AtomicBool>,
}

impl<F: Filesystem> Files<'_, F> {
    /// The answer for `e`: a disk failure on a disk that has been taken away (a USB stick
    /// pulled out) is `Gone`, so that programs can say what happened
    /// (docs/design/0030-usb-devices-and-disks.md, section 5).
    fn error(&self, e: Error) -> FileError {
        if e == Error::DiskError && self.gone.is_some_and(|g| g.load(Ordering::Relaxed)) {
            FileError::Gone
        } else {
            error(e)
        }
    }
}

impl<F: Filesystem> file::Server for Files<'_, F> {
    fn watch(&mut self, note: Notification, bits: u64, reply: file::watch::Reply) {
        let b = reply.badge();
        answered(match self.core.watch(b) {
            Ok(()) => {
                self.notes.insert(b, (note, bits));
                reply.ok()
            }
            Err(e) => reply.err(self.error(e)),
        })
    }

    fn info(&mut self, reply: file::info::Reply) {
        let b = reply.badge();
        answered(match self.core.info(b) {
            Ok(i) => reply.ok(&node_info(&i)),
            Err(e) => reply.err(self.error(e)),
        })
    }

    fn reduce(&mut self, r: FileRights, reply: file::reduce::Reply) {
        let b = reply.badge();
        match self.core.reduce(b, r.0) {
            Ok(nb) => {
                if reply.ok(OutCap::derived(nb, rights::ALL)).is_err() {
                    self.core.gone(nb);
                }
            }
            Err(e) => answered(reply.err(self.error(e))),
        }
    }

    fn limit(&mut self, r: FileRights, records: u32, reply: file::limit::Reply) {
        let b = reply.badge();
        match self.core.limit(b, r.0, records) {
            Ok(nb) => {
                if reply.ok(OutCap::derived(nb, rights::ALL)).is_err() {
                    self.core.gone(nb);
                }
            }
            Err(e) => answered(reply.err(self.error(e))),
        }
    }

    fn space(&mut self, reply: file::space::Reply) {
        let b = reply.badge();
        answered(match self.core.space(b) {
            Ok(s) => reply.ok(&Space {
                total: s.total,
                free: s.free,
                label: s.label,
                filesystem: String::from(s.filesystem),
            }),
            Err(e) => reply.err(self.error(e)),
        })
    }

    fn read(&mut self, offset: u64, max: u32, reply: file::read::Reply) {
        let b = reply.badge();
        answered(match self.core.read(b, offset, max) {
            Ok(d) => reply.ok(&d),
            Err(e) => reply.err(self.error(e)),
        })
    }

    fn write(&mut self, offset: u64, data: Vec<u8>, reply: file::write::Reply) {
        let b = reply.badge();
        answered(match self.core.write(b, offset, &data) {
            Ok(n) => reply.ok(n),
            Err(e) => reply.err(self.error(e)),
        })
    }

    fn set_size(&mut self, size: u64, reply: file::set_size::Reply) {
        let b = reply.badge();
        answered(match self.core.set_size(b, size) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(self.error(e)),
        })
    }

    fn sync(&mut self, reply: file::sync::Reply) {
        let b = reply.badge();
        answered(match self.core.sync(b) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(self.error(e)),
        })
    }

    fn version(&mut self, reply: file::version::Reply) {
        let b = reply.badge();
        answered(match self.core.version(b) {
            Ok(v) => reply.ok(&v),
            Err(e) => reply.err(self.error(e)),
        })
    }

    fn draft(&mut self, expected: Vec<u8>, reply: file::draft::Reply) {
        let b = reply.badge();
        let result = self.core.draft(b, &expected);
        // As with `open`: the draft's capability is derived from the caller's, and if the
        // answer can't be delivered the draft goes at once.
        match result {
            Ok(d) => {
                if reply.ok(OutCap::derived(d, rights::ALL)).is_err() {
                    self.core.gone(d);
                }
            }
            Err(e) => answered(reply.err(self.error(e))),
        }
    }

    fn publish(&mut self, force: bool, reply: file::publish::Reply) {
        let b = reply.badge();
        answered(match self.core.publish(b, force) {
            Ok(v) => reply.ok(&v),
            Err(e) => reply.err(self.error(e)),
        })
    }

    fn open(&mut self, path: String, r: FileRights, reply: file::open::Reply) {
        let b = reply.badge();
        let result = self.core.open(b, &path, r.0);
        // A new record's capability is derived from the caller's (note 0013). If the answer
        // can't be delivered, no capability was made, so the record goes at once: no gone
        // notice would ever come for it.
        match result {
            Ok((nb, info)) => {
                // `rights::ALL` keeps every endpoint right the caller's capability has.
                if reply.ok(OutCap::derived(nb, rights::ALL), &node_info(&info)).is_err() {
                    self.core.gone(nb);
                }
            }
            Err(e) => answered(reply.err(self.error(e))),
        }
    }

    fn create(&mut self, path: String, k: NodeKind, r: FileRights, reply: file::create::Reply) {
        let b = reply.badge();
        let result = match k {
            NodeKind::File => self.core.create(b, &path, Kind::File, r.0),
            NodeKind::Folder => self.core.create(b, &path, Kind::Folder, r.0),
        };
        // A new record's capability is derived from the caller's (note 0013). If the answer
        // can't be delivered, no capability was made, so the record goes at once: no gone
        // notice would ever come for it.
        match result {
            Ok((nb, info)) => {
                // `rights::ALL` keeps every endpoint right the caller's capability has.
                if reply.ok(OutCap::derived(nb, rights::ALL), &node_info(&info)).is_err() {
                    self.core.gone(nb);
                }
            }
            Err(e) => answered(reply.err(self.error(e))),
        }
    }

    fn list(&mut self, cursor: u64, max: u32, reply: file::list::Reply) {
        let b = reply.badge();
        answered(match self.core.list(b, cursor, max) {
            Ok((entries, next)) => {
                let out: Vec<file::Entry> = entries
                    .into_iter()
                    .map(|e| file::Entry {
                        name: e.name,
                        kind: kind(e.kind),
                        size: e.size,
                        modified: e.modified,
                        hidden: e.hidden,
                    })
                    .collect();
                reply.ok(&out, next)
            }
            Err(e) => reply.err(self.error(e)),
        })
    }

    fn remove(&mut self, path: String, reply: file::remove::Reply) {
        let b = reply.badge();
        answered(match self.core.remove(b, &path) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(self.error(e)),
        })
    }

    fn rename(&mut self, from: String, to: String, replace: bool, reply: file::rename::Reply) {
        let b = reply.badge();
        answered(match self.core.rename(b, &from, &to, replace) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(self.error(e)),
        })
    }
}

/// `pbr.fs.control`.
struct Control<'a, F: Filesystem> {
    core: &'a mut Core<F>,
    stop: bool,
}

impl<F: Filesystem> control::Server for Control<'_, F> {
    /// Answers at once, then (back in [`run`]) saves everything and stops. It has to be this
    /// way round: saving writes to the volume through the storage service, which may be the
    /// one asking, and it can't answer those writes while it waits for this answer.
    fn unmount(&mut self, reply: control::unmount::Reply) {
        self.stop = true;
        answered(reply.ok())
    }

    fn records(&mut self, reply: control::records::Reply) {
        answered(reply.ok(self.core.records() as u32))
    }
}

/// The bit of the stop notification that asks the server to unmount.
pub const STOP: u64 = 1;

/// Serves `fs` on `endpoint` (with every right, so the server can mint from it) until it is
/// unmounted, telling `parent` (`pbr.fs.host`) the root folder and the control capability
/// first. Returns the exit status for the program: 0 if the volume was saved and marked clean
/// when it was unmounted, 1 if not.
///
/// `gone`, if given, is set by the volume's disk when the storage service says the disk has
/// been taken away: disk failures are then answered `Gone`.
///
/// It is unmounted by `pbr.fs.control`'s `unmount`, or when [`STOP`] is signalled on `stop`.
/// The storage service uses `stop`: signalling never waits, and the storage service must never
/// wait for a server, since a server may at that moment be waiting for it (to write to its
/// volume). `stop` is *bound* to the endpoint (note 0008), so its signals arrive in the same
/// receive as calls.
pub fn run<F: Filesystem>(
    fs: F,
    endpoint: Endpoint,
    parent: Endpoint,
    label: &str,
    stop: Option<Notification>,
    gone: Option<&AtomicBool>,
) -> i32 {
    if let Some(n) = &stop
        && let Err(e) = endpoint.bind(n)
    {
        granite::error!("fs: can't bind the stop notification: {e}");
        return 1;
    }
    let mut core = Core::new(fs);
    // Versions this server keeps itself (for FAT32) must differ from an earlier start's: the
    // wall clock and the time since the machine started, together, do that well enough until
    // random numbers come (note 0036; note 0035, section 1).
    core.set_session(time::wall_now().unwrap_or(0) ^ time::now().rotate_left(32));
    let Ok(root) = core.root() else { return 1 };
    // The same folder for reading only, for a volume that not everyone may write (note 0042).
    let Ok(reading) = core.reduce(root, crate::core::READ) else { return 1 };
    // The root's two capabilities are the only ones for files the server mints itself; everything
    // else is derived from them, or from something derived from them.
    let caps = rights::SEND | rights::TRANSFER | rights::DUPLICATE | rights::REVOKE;
    let (root_cap, reading_cap, control_cap) = match (
        endpoint.mint_watched(root, caps),
        endpoint.mint_watched(reading, caps),
        endpoint.mint(CONTROL, rights::SEND | rights::TRANSFER),
    ) {
        (Ok(r), Ok(o), Ok(c)) => (r, o, c),
        _ => {
            granite::error!("fs: can't make the root's capability");
            return 1;
        }
    };
    let mut client = host::Client::new(parent);
    client.set_timeout_ms(30_000);
    if let Err(e) = client.ready(root_cap, reading_cap, control_cap, label) {
        granite::error!("fs: the host didn't take the root folder: {e}");
        return 1;
    }
    let mut buffer = alloc::vec![0u8; file::REQUEST_BUFFER];
    // Folder watches' notifications (note 0034), by badge; the core says which to signal.
    let mut notes: BTreeMap<Badge, (Notification, u64)> = BTreeMap::new();
    loop {
        match endpoint.receive(&mut buffer, time::FOREVER) {
            Ok(Event::Call(msg, reply)) => {
                if msg.badge == CONTROL {
                    let mut c = Control { core: &mut core, stop: false };
                    if let Some((_, r)) = control::dispatch(&mut c, msg, &buffer, reply) {
                        granite::interface::unknown(r);
                    }
                    if c.stop {
                        return unmount(&mut core);
                    }
                } else {
                    let mut f = Files { core: &mut core, notes: &mut notes, gone };
                    if let Some((_, r)) = file::dispatch(&mut f, msg, &buffer, reply) {
                        granite::interface::unknown(r);
                    }
                }
                // Whoever watches a folder that just changed is told. (A watcher that has
                // gone is forgotten when its gone notice comes.)
                for b in core.take_signals() {
                    if let Some((n, bits)) = notes.get(&b) {
                        let _ = n.signal(*bits);
                    }
                }
            }
            Ok(Event::Gone(badge)) => {
                core.gone(badge);
                notes.remove(&badge);
            }
            Ok(Event::Signal(bits)) if bits & STOP != 0 => return unmount(&mut core),
            Ok(Event::Signal(_)) => {}
            Err(e) => {
                granite::warn!("fs: receive failed: {e}");
                time::sleep_ms(10);
            }
        }
    }
}

/// Saves everything and marks the volume clean: the exit status for the program.
fn unmount<F: Filesystem>(core: &mut Core<F>) -> i32 {
    match core.unmount() {
        Ok(()) => 0,
        Err(e) => {
            granite::error!("fs: the volume couldn't be saved: {e:?}");
            1
        }
    }
}
