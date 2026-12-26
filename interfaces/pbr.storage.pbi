// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// Disks and volumes (docs/design/0015-storage-and-the-block-cache.md, section 3; version 2
/// from docs/design/0030-usb-devices-and-disks.md, sections 5 to 7). Served by the storage
/// service. Holding it means power over every volume, so the root program gives it only to the
/// users service.
interface pbr.storage version 2;

/// What a volume's contents look like.
flexible enum Filesystem {
    RockFs @1,
    Fat32 @2,
    /// Nothing written yet: zeros.
    Empty @3,
    /// Something else. (Not `Unknown`, the name a flexible enum keeps for values a program
    /// doesn't know.)
    Other @4,
}

/// How a volume is.
flexible enum VolumeState {
    /// Its filesystem is being served: `open` works.
    Ready @1,
    /// Its filesystem server is starting.
    Starting @2,
    /// There's no filesystem server for what it contains.
    Unsupported @3,
    /// Its structures are damaged, so it isn't served.
    Damaged @4,
    /// Its disk has failed.
    Failed @5,
    /// Its disk has been taken away.
    Gone @6,
}

/// Why a volume can or can't be written (note 0030, section 6).
flexible enum Access {
    Writable @1,
    /// It is on a disk inside the machine that the system doesn't live on: read-only.
    OtherDisk @2,
    /// The disk itself refuses writes.
    WriteProtected @3,
    /// It is the partition the machine starts from: only the update service writes to it (note
    /// 0042), and `open` gives a folder for reading only.
    System @4,
}

/// Whether the disk the machine started from has been found (note 0030, section 7; note 0031,
/// section 2).
flexible enum BootDisk {
    /// The loader didn't say which partition it was read from, so none is looked for.
    NotExpected @1,
    /// Not yet: a USB stick takes several seconds to appear. `watch` says when the list changes.
    Waiting @2,
    Found @3,
    /// Not within a minute of the storage service starting.
    NotFound @4,
    /// Two disks hold the partition the machine started from (two sticks written from one
    /// image), so neither is taken to be it, and both are read-only.
    TwoFound @5,
}

/// One volume.
struct VolumeInfo {
    /// Its number, for the other operations.
    id: u32,
    /// The disk it's on: the device manager's id for the disk when it was first found (kept
    /// if the device manager restarts and numbers it afresh), or 1000 and up for a disk in
    /// memory.
    disk: u32,
    /// Its partition's number from 1, or 0 for a whole disk.
    partition: u32,
    filesystem: Filesystem,
    state: VolumeState,
    label: string<64>,
    /// Its size in bytes.
    size: u64,
    in_memory: bool,
    /// Whether it may be written, and if not, why.
    access: Access,
    /// It is on the disk the machine started from (note 0030, section 7).
    boot_disk: bool,
    /// The disk is a USB device.
    usb: bool,
    /// The volume's identity, which stays the same across boots (note 0030, section 5): `gpt
    /// GUID` on a GPT disk, otherwise `rockfs UUID` or `fat SERIAL DISKSERIAL`; empty for
    /// anything else.
    identity: string<80>,
    /// The disk's model, for people ("QEMU HARDDISK").
    disk_name: string<64>,
}

/// Every volume.
@1 fn list() -> (volumes: list<VolumeInfo, 32>) error StorageError;

/// A copy of the volume's root folder capability: with every right, or for reading only if its
/// access is `System`.
@2 fn open(id: u32) -> (root: handle<any>) error StorageError;

/// Makes a volume in memory of `size` bytes (rounded down to 4 KiB), formatted as RockFS with
/// `label`. Its server formats it and then serves it: `open` answers `NotReady` until then.
@3 fn create_ram_volume(size: u64, label: string<64>) -> (id: u32) error StorageError;

/// Puts a RockFS volume on an empty volume. An empty whole disk first gets an MBR with one
/// partition from 1 MiB, as 1.3 does, and the partition is a new volume (with a new id). Its
/// server formats it and then serves it: `list` says when it is ready.
@4 fn format(id: u32, label: string<64>) -> () error StorageError;

/// Has every filesystem server save its volume and mark it clean, then flushes every disk.
/// Answers once every server has finished (`DiskError` if one didn't). Afterwards most
/// operations fail with `ShutDown`.
@5 fn shutdown() -> () error StorageError;

/// Checks a RockFS volume and, with `repair`, repairs what it can
/// (docs/design/0026-apps-m6-tests-and-stages.md, section 2): its filesystem server is stopped
/// (everything opened through it fails, as when a server restarts), a server is started to
/// check it and report, then the volume is served again. Answers with the report and how many
/// problems were found. FAT32 volumes: `Unsupported`; repairing a read-only one: `ReadOnly`; a check
/// already under way: `NotReady`.
@6 fn check(id: u32, repair: bool) -> (report: string<4000>, problems: u32) error StorageError;

/// Signals `bits` on `note` whenever the list changes: a volume appears, goes, or changes its
/// state or access. Replaces any earlier watch.
@7 fn watch(note: handle<notification>, bits: u64) -> () error StorageError;

/// Whether the disk the machine started from has been found.
@8 fn boot_disk() -> (state: BootDisk) error StorageError;

/// The users service has chosen this volume as the system volume (note 0030, section 7): its
/// disk may be written from now on, and its volumes' servers are started again writable if
/// they were serving read-only (so they are `Starting` for a moment). Only one disk is the
/// system's while the service runs: another volume afterwards is `Unsupported`.
@9 fn system_volume(id: u32) -> () error StorageError;

/// What can go wrong.
flexible enum StorageError {
    NoSuchVolume @1,
    /// Its filesystem server is starting: ask again.
    NotReady @2,
    /// `format` was asked to format something that isn't empty.
    NotEmpty @3,
    /// Not enough memory.
    NoMemory @4,
    /// A disk failed.
    DiskError @5,
    /// The service has been shut down.
    ShutDown @6,
    /// It can't be done to this volume, or not yet.
    Unsupported @7,
    /// A size or label is out of range.
    BadArgument @8,
    /// The volume's disk may not be written (note 0030, section 6).
    ReadOnly @9,
}
