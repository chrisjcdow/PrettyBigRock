// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// Writing the disk the machine starts from
/// (docs/design/0042-releases-people-can-trust.md, section 6 and Changes). Served by the storage
/// service, under a badge that only the update service is given: whoever holds it can replace
/// the system and its loaders.
interface pbr.storage.boot version 1;

/// The EFI system partition's root folder with every right (everyone else's is read-only), and
/// the last 16 sectors of the BIOS boot partition, which hold the boot state, as a disk of their
/// own.
@1 fn open() -> (system: handle<pbr.file>, state: handle<pbr.block>) error BootError;

/// What can go wrong.
flexible enum BootError {
    /// The disk the machine started from isn't there, or can't be told from another.
    NoBootDisk @1,
    /// It hasn't the two partitions, as sticks written by older versions haven't.
    NoPartitions @2,
    /// The filesystem server is starting: ask again.
    NotReady @3,
    /// The filesystem is damaged, or its disk failed.
    Damaged @4,
    /// The service is shutting down.
    ShutDown @5,
}
