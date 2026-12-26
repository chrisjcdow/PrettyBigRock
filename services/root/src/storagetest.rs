// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Connecting to the storage service, and its self-test (docs/design/0015-storage-and-the-block-
//! cache.md; note 0018, section 7, test 2). The build tool attaches three disks for it
//! (`xtask/src/testdisks.rs`): an MBR disk with a RockFS volume `Data` and a FAT32 volume
//! `USB`, a GPT disk with a RockFS volume `Home` and a FAT32 volume `PICTURES`, and an empty
//! disk. The test checks that the service finds exactly those volumes, that a volume's
//! capability reaches that volume and nothing else, that writes go through the cache and reach
//! the disk when flushed, that volumes in memory work, and that a disk driver crashing
//! underneath changes nothing a volume's user can see.

use crate::blocktest::Devmgr;
use crate::supervisor::{Kind, Supervisor};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use granite::endpoint::Endpoint;
use granite::interface::CallError;
use granite::process::Process;
use granite::time;
use pbr_interfaces::pbr_block::{self as block, BlockError};
use pbr_interfaces::pbr_devices::{DeviceClass, DevicesError};
use pbr_interfaces::pbr_file::{self as file, FileError, FileRights, NodeKind};
use pbr_interfaces::pbr_storage::{
    self as storage, BootDisk, Filesystem, StorageError, VolumeInfo, VolumeState,
};
use pbr_interfaces::pbr_storage_boot as storage_boot;
use pbr_interfaces::pbr_storage_debug as storage_debug;

/// Badges of the capabilities the root program mints from the storage service's endpoint
/// (`services/storage`'s `ADMIN`, `DEBUG` and `BOOT`).
const ADMIN: u64 = 1;
const DEBUG: u64 = 2;
const BOOT: u64 = 3;
const SECTOR: usize = 512;
const MIB: u64 = 1024 * 1024;

/// The storage service, and ways to talk to it.
pub struct Storage {
    pub process: Process,
    pub admin: storage::Client,
    pub debug: storage_debug::Client,
    pub boot: storage_boot::Client,
}

/// The storage service the supervisor is running, with clients for it. (After it is restarted,
/// these fail, and a new `Storage` is made.)
pub fn connect(sup: &Supervisor) -> Result<Storage, String> {
    let process = sup.process(Kind::Storage).ok_or("the storage service isn't running")?;
    let mut admin = storage::Client::new(sup.client(Kind::Storage, ADMIN, 30)?);
    let mut debug = storage_debug::Client::new(sup.client(Kind::Storage, DEBUG, 30)?);
    // The service finds its disks before it answers, which can take a while.
    admin.set_timeout_ms(60_000);
    debug.set_timeout_ms(60_000);
    let mut boot = storage_boot::Client::new(sup.client(Kind::Storage, BOOT, 30)?);
    boot.set_timeout_ms(60_000);
    Ok(Storage { process, admin, debug, boot })
}

/// The one volume matching all of these, or an error saying which wasn't found.
fn find<'a>(
    list: &'a [VolumeInfo],
    filesystem: Filesystem,
    label: &str,
    partition: u32,
    size: u64,
) -> Result<&'a VolumeInfo, String> {
    let mut it = list.iter().filter(|v| {
        v.filesystem == filesystem && v.label == label && v.partition == partition && v.size == size
    });
    match (it.next(), it.next()) {
        (Some(v), None) => Ok(v),
        (None, _) => {
            Err(format!("no {filesystem:?} volume \"{label}\" ({size} bytes) in {list:?}"))
        }
        (Some(_), Some(_)) => Err(format!("two {filesystem:?} volumes \"{label}\" in {list:?}")),
    }
}

/// A volume's `pbr.block`, as its filesystem server would get it.
fn volume(s: &Storage, id: u32) -> Result<block::Client, String> {
    let ep = s.debug.volume(id).map_err(|e| format!("asking for volume {id}: {e}"))?;
    let mut c = block::Client::new(ep);
    c.set_timeout_ms(60_000);
    Ok(c)
}

fn refused<T>(
    what: &str,
    r: Result<T, CallError<BlockError>>,
    want: BlockError,
) -> Result<(), String> {
    match r {
        Err(CallError::Service(e)) if e == want => Ok(()),
        Err(e) => Err(format!("{what}: expected {want:?}, got {e}")),
        Ok(_) => Err(format!("{what}: expected {want:?}, but it worked")),
    }
}

fn read(c: &block::Client, sector: u64, count: u32) -> Result<Vec<u8>, String> {
    c.read(sector, count).map_err(|e| format!("reading {count} sectors at {sector}: {e}"))
}

/// Some recognisable data: `count` sectors, made from `seed`.
fn data(seed: u8, count: usize) -> Vec<u8> {
    (0..count * SECTOR).map(|i| seed.wrapping_add((i / 7) as u8)).collect()
}

/// Waits until the cache has `dirty` pages waiting (at most) or the deadline passes.
fn dirty(s: &Storage) -> Result<u32, String> {
    s.debug.cache().map(|r| r.dirty).map_err(|e| format!("asking about the cache: {e}"))
}

/// Waits until every volume in `ids` is served (at most 30 seconds).
fn ready(s: &Storage, ids: &[u32]) -> Result<(), String> {
    let end = time::after_ms(30_000);
    loop {
        let list = s.admin.list().map_err(|e| format!("listing volumes: {e}"))?;
        let states: Vec<(u32, VolumeState)> =
            list.iter().filter(|v| ids.contains(&v.id)).map(|v| (v.id, v.state)).collect();
        if states.len() == ids.len() && states.iter().all(|(_, st)| *st == VolumeState::Ready) {
            return Ok(());
        }
        if states.iter().any(|(_, st)| !matches!(st, VolumeState::Ready | VolumeState::Starting))
            || time::now() > end
        {
            return Err(format!("volumes not served: {states:?}"));
        }
        time::sleep_ms(50);
    }
}

/// Opens volume `id` and checks its root folder works: the volume's label, and a file
/// written and read back.
fn use_volume(s: &Storage, id: u32, label: &str, filesystem: &str) -> Result<(), String> {
    let all = FileRights(FileRights::READ.0 | FileRights::WRITE.0);
    let mut root = file::Client::new(Endpoint(
        s.admin.open(id).map_err(|e| format!("opening volume {id}: {e}"))?,
    ));
    root.set_timeout_ms(30_000);
    let space = root.space().map_err(|e| format!("volume {id}'s space: {e}"))?;
    if space.label != label || space.filesystem != filesystem {
        return Err(format!("volume {id} says it is {space:?}"));
    }
    let f = root
        .create("storage test.txt", NodeKind::File, all)
        .map_err(|e| format!("making a file on volume {id}: {e}"))?
        .node;
    f.write(0, b"written by the storage test").map_err(|e| format!("writing: {e}"))?;
    f.sync().map_err(|e| format!("saving: {e}"))?;
    match f.read(0, 100) {
        Ok(d) if d == b"written by the storage test" => Ok(()),
        other => Err(format!("volume {id}'s file read back as {other:?}")),
    }
}

/// The storage self-test. Returns a short summary.
pub fn run(s: &Storage, devmgr: &Devmgr) -> Result<String, String> {
    let list = s.admin.list().map_err(|e| format!("listing volumes: {e}"))?;

    // Exactly the test disks' volumes (other disks, such as ARM's boot disk, may be there too).
    let data_v = find(&list, Filesystem::RockFs, "Data", 1, 8 * MIB)?;
    let usb = find(&list, Filesystem::Fat32, "USB", 2, 34 * MIB)?;
    let home = find(&list, Filesystem::RockFs, "Home", 1, 24 * MIB)?;
    let empty = find(&list, Filesystem::Empty, "", 0, 2 * MIB)?;
    let raw_v = find(&list, Filesystem::Empty, "", 3, 4 * MIB)?;
    if data_v.disk != usb.disk
        || raw_v.disk != usb.disk
        || data_v.disk == home.disk
        || data_v.in_memory
    {
        return Err(format!("the volumes are on the wrong disks: {list:?}"));
    }
    // Every RockFS volume gets its own server, which mounts it and says it's ready.
    ready(s, &[data_v.id, home.id])?;
    // `Home` holds the system volume, as the users service will find (it says so through
    // `system_volume`, which this test does first): from then on its disk may be written even
    // if it is inside the machine (ARM64's is on AHCI, note 0031, section 3).
    let ahci = ahci(s, devmgr, &list, home)?;
    let list = s.admin.list().map_err(|e| format!("listing volumes: {e}"))?;

    // A volume's capability: its sector 0 is the volume's first sector, and nothing past its
    // end can be reached.
    let d = volume(s, data_v.id)?;
    let info = d.info().map_err(|e| format!("volume info: {e}"))?;
    if info.sector_count != 8 * MIB / SECTOR as u64 || info.sector_size != SECTOR as u32 {
        return Err(format!("the Data volume says it is {info:?}"));
    }
    if pbr_partition::rockfs_superblock(&read(&d, 0, 2)?).as_deref() != Some("Data") {
        return Err("the Data volume's first sectors aren't its superblock".into());
    }
    let h = volume(s, home.id)?;
    if pbr_partition::rockfs_superblock(&read(&h, 0, 2)?).as_deref() != Some("Home") {
        return Err("the Home volume (in a GPT) doesn't start at its superblock".into());
    }
    let u = volume(s, usb.id)?;
    if pbr_partition::fat32_boot_sector(&read(&u, 0, 1)?, usb.size / SECTOR as u64).as_deref()
        != Some("USB")
    {
        return Err("the USB volume doesn't start at its boot sector".into());
    }
    let end = info.sector_count;
    refused("reading the sector after the volume", d.read(end, 1), BlockError::OutOfRange)?;
    refused("reading across the volume's end", d.read(end - 1, 2), BlockError::OutOfRange)?;
    refused("reading at a huge sector", d.read(u64::MAX, 1), BlockError::OutOfRange)?;
    refused("reading too much", d.read(0, 129), BlockError::BadArgument)?;

    // Writes go through the cache: they read back at once, wait in the cache, and a flush
    // writes them to the disk. The sectors around them don't change. They go to the raw
    // partition, which no filesystem server uses: writing under a mounted filesystem would
    // damage it.
    let d = volume(s, raw_v.id)?;
    refused("writing part of a sector", d.write(0, &[1; 100]), BlockError::BadArgument)?;
    let before = read(&d, 99, 5)?;
    let new = data(0x40, 3);
    d.write(100, &new).map_err(|e| format!("writing: {e}"))?;
    let after = read(&d, 99, 5)?;
    if after[SECTOR..4 * SECTOR] != new[..]
        || after[..SECTOR] != before[..SECTOR]
        || after[4 * SECTOR..] != before[4 * SECTOR..]
    {
        return Err("a write read back wrongly, or changed the sectors beside it".into());
    }
    let big = data(0x80, 128);
    d.write(1000, &big).map_err(|e| format!("writing 64 KiB: {e}"))?;
    if read(&d, 1000, 128)? != big {
        return Err("a 64 KiB write read back wrongly".into());
    }
    if dirty(s)? == 0 {
        return Err("writes went straight to the disk instead of waiting in the cache".into());
    }
    d.flush().map_err(|e| format!("flushing: {e}"))?;
    if dirty(s)? != 0 {
        return Err("a flush left pages waiting".into());
    }

    // Opening a volume gives its root folder, through its server.
    use_volume(s, home.id, "Home", "RockFS")?;
    // FAT32 volumes get their own servers too (the USB volume is tested in `fattest`).
    let pictures = find(&list, Filesystem::Fat32, "PICTURES", 2, 34 * MIB)?;
    ready(s, &[usb.id, pictures.id])?;
    use_volume(s, pictures.id, "PICTURES", "FAT32")?;

    // A volume in memory: formatted as RockFS by its server, then served like any other.
    let tiny = s.admin.create_ram_volume(100 * 1024, "Tiny");
    if !matches!(tiny, Err(CallError::Service(StorageError::BadArgument))) {
        return Err(format!("a 100 KiB volume in memory wasn't refused: {tiny:?}"));
    }
    let ram_id = s
        .admin
        .create_ram_volume(4 * MIB, "Scratch")
        .map_err(|e| format!("making a volume in memory: {e}"))?;
    ready(s, &[ram_id])?;
    let list = s.admin.list().map_err(|e| format!("listing volumes: {e}"))?;
    let ram = find(&list, Filesystem::RockFs, "Scratch", 0, 4 * MIB)?;
    if ram.id != ram_id || !ram.in_memory {
        return Err(format!("the volume in memory is listed as {ram:?}"));
    }
    use_volume(s, ram_id, "Scratch", "RockFS")?;
    let r = volume(s, ram_id)?;
    if pbr_partition::rockfs_superblock(&read(&r, 0, 2)?).as_deref() != Some("Scratch") {
        return Err("the volume in memory doesn't start with its superblock".into());
    }
    refused("reading past the volume in memory", r.read(8192, 1), BlockError::OutOfRange)?;

    // Formatting: refused for anything with data on it; an empty disk gets an MBR with one
    // RockFS partition from 1 MiB, as 1.3 makes them, and is then served.
    let f = s.admin.format(data_v.id, "X");
    if !matches!(f, Err(CallError::Service(StorageError::NotEmpty))) {
        return Err(format!("formatting a RockFS volume wasn't refused: {f:?}"));
    }
    s.admin.format(empty.id, "Formatted").map_err(|e| format!("formatting the empty disk: {e}"))?;
    let list = s.admin.list().map_err(|e| format!("listing volumes: {e}"))?;
    let formatted = find(&list, Filesystem::Empty, "", 1, MIB)
        .or_else(|_| find(&list, Filesystem::RockFs, "Formatted", 1, MIB))?;
    if formatted.disk != empty.disk || list.iter().any(|v| v.id == empty.id) {
        return Err(format!("formatting left {list:?}"));
    }
    ready(s, &[formatted.id])?;
    use_volume(s, formatted.id, "Formatted", "RockFS")?;

    // A disk driver crashing underneath: the volume's user sees nothing. Writing and flushing
    // reach the new driver, and reads of sectors never read before come from it.
    let restarts = |id| -> Result<u32, String> {
        let l = devmgr.client.list_all().map_err(|e| format!("listing devices: {e}"))?;
        l.iter().find(|x| x.id == id).map(|x| x.restarts).ok_or_else(|| format!("no device {id}"))
    };
    let was = restarts(data_v.disk)?;
    devmgr.debug.stop(data_v.disk).map_err(|e| format!("stopping the disk's driver: {e}"))?;
    // (`d` is the raw partition, on the same disk as `u`, the USB volume.)
    let newer = data(0xC0, 4);
    d.write(200, &newer).map_err(|e| format!("writing after the driver crashed: {e}"))?;
    d.flush().map_err(|e| format!("flushing after the driver crashed: {e}"))?;
    if read(&u, 60_000, 128)? != vec![0u8; 128 * SECTOR] {
        return Err("sectors read from the restarted driver were wrong".into());
    }
    if read(&d, 200, 4)? != newer || read(&d, 100, 3)? != new {
        return Err("data written before and after the driver crashed read back wrongly".into());
    }
    if restarts(data_v.disk)? != was + 1 {
        return Err("the disk's driver wasn't restarted exactly once".into());
    }
    let boot = boot_disk(s)?;
    let plugged = coming_and_going(s, devmgr, data_v.id)?;
    Ok(format!("{} volumes, volumes in memory, a driver crash{ahci}{boot}{plugged}", list.len()))
}

/// The partition the machine starts from (note 0042): everyone can read it, and only through
/// `pbr.storage.boot` can it, and the boot state, be written.
fn system_partition(s: &Storage, id: u32) -> Result<(), String> {
    const FILE: &str = "PBR/TEST.TXT";
    let both = FileRights(FileRights::READ.0 | FileRights::WRITE.0);
    let mut root = file::Client::new(Endpoint(
        s.admin.open(id).map_err(|e| format!("opening the system partition: {e}"))?,
    ));
    root.set_timeout_ms(30_000);
    root.open("PBR/A/manifest", FileRights::READ)
        .and_then(|o| o.node.read(0, 100))
        .map_err(|e| format!("reading slot A's manifest: {e}"))?;
    for (what, refused) in [
        ("open for writing", root.open("PBR/A/manifest", both).err()),
        ("make a file", root.create(FILE, NodeKind::File, both).err()),
        ("remove", root.remove("PBR/A/manifest").err()),
        ("rename", root.rename("PBR/A/manifest", "PBR/A/other", false).err()),
        ("take every right", root.reduce(both).err()),
    ] {
        if !matches!(refused, Some(CallError::Service(FileError::NoRight))) {
            return Err(format!("{what} on the system partition gave {refused:?}, not NoRight"));
        }
    }
    let parts = s.boot.open().map_err(|e| format!("opening pbr.storage.boot: {e}"))?;
    let mut system = file::Client::new(parts.system);
    system.set_timeout_ms(30_000);
    let written = system
        .create(FILE, NodeKind::File, both)
        .and_then(|o| o.node.write(0, b"an update").and_then(|_| o.node.sync()))
        .map_err(|e| format!("writing to the system partition: {e}"));
    written?;
    let back = root
        .open(FILE, FileRights::READ)
        .and_then(|o| o.node.read(0, 100))
        .map_err(|e| format!("reading it back: {e}"))?;
    if back != b"an update" {
        return Err(format!("the system partition gave back {back:?}"));
    }
    system.remove(FILE).map_err(|e| format!("removing it: {e}"))?;
    // The boot state: two copies, in 16 sectors that are a disk of their own.
    let mut state = block::Client::new(parts.state);
    state.set_timeout_ms(30_000);
    let info = state.info().map_err(|e| format!("asking about the boot state: {e}"))?;
    if info.sector_count != 16 || info.read_only {
        return Err(format!("the boot state's sectors are {info:?}"));
    }
    let sectors = read(&state, 0, 16)?;
    let mut copies = [[0u8; SECTOR]; pbr_slots::COPIES];
    for (copy, at) in copies.iter_mut().zip([0, 8]) {
        copy.copy_from_slice(&sectors[at * SECTOR..][..SECTOR]);
    }
    if pbr_slots::State::read(&copies).is_none() {
        return Err(String::from("there is no boot state where it should be"));
    }
    state.write(8, &copies[1]).map_err(|e| format!("writing the boot state: {e}"))?;
    state.flush().map_err(|e| format!("flushing the boot state: {e}"))?;
    refused("reading past the boot state", state.read(16, 1), BlockError::OutOfRange)?;
    refused("reading across its end", state.read(15, 2), BlockError::OutOfRange)?;
    refused("reading far away", state.read(u64::MAX, 1), BlockError::OutOfRange)?;
    refused("writing past it", state.write(16, &copies[1]), BlockError::OutOfRange)
}

/// The two places of the BIOS loader's second stage (note 0042, Changes): the one in use can't be
/// written, whichever that is, nothing but the two can be made the one that starts, and the switch
/// goes there and back. (It is copied first, so the disk starts whichever is in use.)
fn bios_loader(s: &Storage) -> Result<(), String> {
    use pbr_slots::bios::{MAX_SECTORS, PLACE_SECTORS};
    let get = || -> Result<(u32, u32, [block::Client; 2]), String> {
        let b = s.boot.bios().map_err(|e| format!("asking for the BIOS loader: {e}"))?;
        let places = [b.first, b.second].map(|ep| {
            let mut c = block::Client::new(ep);
            c.set_timeout_ms(30_000);
            c
        });
        Ok((b.used, b.sectors, places))
    };
    let (used, sectors, places) = get()?;
    if used != 0 {
        return Err(format!("the BIOS loader is in place {used}"));
    }
    let mut loader = Vec::new();
    for at in 0..sectors {
        loader.extend(read(&places[0], u64::from(at), 1)?);
    }
    refused(
        "writing over the loader",
        places[0].write(0, &loader[..SECTOR]),
        BlockError::ReadOnly,
    )?;
    for (at, piece) in loader.chunks(SECTOR * 64).enumerate() {
        let done = places[1].write(at as u64 * 64, piece);
        done.map_err(|e| format!("writing the place not in use: {e}"))?;
    }
    places[1].flush().map_err(|e| format!("flushing it: {e}"))?;
    let end = u64::from(PLACE_SECTORS);
    refused(
        "writing past a place",
        places[1].write(end, &loader[..SECTOR]),
        BlockError::OutOfRange,
    )?;
    let no = storage_boot::BootError::NoBiosLoader;
    for (place, sectors) in [(2, 1), (u32::MAX, 1), (1, 0), (1, MAX_SECTORS + 1), (1, u32::MAX)] {
        crate::sandboxtest::refused("a loader nowhere", s.boot.use_bios(place, sectors), no)?;
    }
    for place in [1, 0] {
        s.boot.use_bios(place, sectors).map_err(|e| format!("using place {place}: {e}"))?;
        // The capabilities from before the switch follow it.
        let (now, long, _) = get()?;
        let (in_use, other) = (&places[place as usize], &places[1 - place as usize]);
        if (now, long) != (place, sectors) {
            return Err(format!("after using place {place}: place {now}, {long} sectors"));
        }
        refused(
            "writing the one in use",
            in_use.write(0, &loader[..SECTOR]),
            BlockError::ReadOnly,
        )?;
        other.write(0, &loader[..SECTOR]).map_err(|e| format!("writing the other: {e}"))?;
    }
    Ok(())
}

/// The label of the Roxy-like configuration's stick's third partition in the self-test boot
/// (`xtask/src/testdisks.rs`, `STICK_LABEL`).
const STICK_LABEL: &str = "Stick";

/// The disk the machine started from (note 0030, section 7): the storage service finds it from
/// the partition the loader recorded, and its volumes may be written. On the Roxy-like
/// configuration it is a USB stick, whose third partition is read and written.
fn boot_disk(s: &Storage) -> Result<String, String> {
    let end = time::after_ms(60_000);
    loop {
        match s.admin.boot_disk() {
            Ok(BootDisk::Found) => break,
            Ok(BootDisk::Waiting) if time::now() < end => time::sleep_ms(100),
            other => return Err(format!("the boot disk: {other:?}")),
        }
    }
    let list = s.admin.list().map_err(|e| format!("listing volumes: {e}"))?;
    let boot: Vec<&VolumeInfo> = list.iter().filter(|v| v.boot_disk).collect();
    let esp = boot
        .iter()
        .find(|v| v.filesystem == Filesystem::Fat32 && v.label == "PBR BOOT")
        .ok_or_else(|| format!("the boot disk's volumes are {boot:?}"))?;
    let access = |v: &VolumeInfo| {
        if v.id == esp.id { storage::Access::System } else { storage::Access::Writable }
    };
    if boot.iter().any(|v| v.disk != esp.disk || v.access != access(v)) {
        return Err(format!("the boot disk's volumes are {boot:?}"));
    }
    ready(s, &[esp.id])?;
    system_partition(s, esp.id)?;
    bios_loader(s)?;
    let Some(stick) = boot.iter().find(|v| v.label == STICK_LABEL) else {
        return Ok(String::from(", the boot disk found"));
    };
    if !stick.usb || stick.partition != 3 || !stick.identity.starts_with("gpt ") {
        return Err(format!("the stick's system partition is listed as {stick:?}"));
    }
    ready(s, &[stick.id])?;
    let mut root = file::Client::new(Endpoint(
        s.admin.open(stick.id).map_err(|e| format!("opening the stick: {e}"))?,
    ));
    root.set_timeout_ms(30_000);
    let hello = root
        .open("Stick/hello.txt", FileRights::READ)
        .and_then(|o| o.node.read(0, 100))
        .map_err(|e| format!("reading the stick's hello.txt: {e}"))?;
    if hello != b"Read from a USB stick.\n" {
        return Err(format!("the stick's hello.txt says {hello:?}"));
    }
    use_volume(s, stick.id, STICK_LABEL, "RockFS")?;
    Ok(String::from(", the boot disk found, a USB stick read and written"))
}

/// The label of the FAT32 stick the runner plugs in (`xtask/src/qemu.rs`).
const PLUGGED_LABEL: &str = "PLUGGED";

/// A stick plugged in while the system runs (note 0030, sections 5 and 10): it is found and
/// served, can be written (it is USB), and is pulled out by the runner during a write. The
/// write fails, the volume goes, and volume `other` is undisturbed. Only where there is USB.
fn coming_and_going(s: &Storage, devmgr: &Devmgr, other: u32) -> Result<String, String> {
    let devices = devmgr.client.list_all().map_err(|e| format!("listing devices: {e}"))?;
    if !devices.iter().any(|d| d.kind == DeviceClass::UsbHost) {
        return Ok(String::new());
    }
    granite::println!("Storage self-test: plug stick");
    let end = time::after_ms(60_000);
    let v = loop {
        let list = s.admin.list().map_err(|e| format!("listing volumes: {e}"))?;
        let found = list.iter().find(|v| v.label == PLUGGED_LABEL).cloned();
        match found {
            Some(v) if v.state == VolumeState::Ready => break v,
            _ if time::now() > end => return Err(format!("the plugged-in stick: {found:?}")),
            _ => time::sleep_ms(100),
        }
    };
    if v.filesystem != Filesystem::Fat32
        || !v.usb
        || v.boot_disk
        || v.access != storage::Access::Writable
        || v.partition != 0
        || !v.identity.starts_with("fat ")
    {
        return Err(format!("the plugged-in stick is listed as {v:?}"));
    }
    let mut root =
        file::Client::new(Endpoint(s.admin.open(v.id).map_err(|e| format!("opening it: {e}"))?));
    root.set_timeout_ms(30_000);
    let readme = root
        .open("README.TXT", FileRights::READ)
        .and_then(|o| o.node.read(0, 200))
        .map_err(|e| format!("reading the stick's README.TXT: {e}"))?;
    if !readme.starts_with(b"A stick plugged in") {
        return Err(format!("the stick's README.TXT says {readme:?}"));
    }
    let all = FileRights(FileRights::READ.0 | FileRights::WRITE.0);
    let mut f = root
        .create("PULLED.TXT", NodeKind::File, all)
        .map_err(|e| format!("making a file on the stick: {e}"))?
        .node;
    f.set_timeout_ms(30_000);
    f.write(0, b"before").and_then(|_| f.sync()).map_err(|e| format!("writing: {e}"))?;

    // Pulled out while being written: each write is saved at once, until one fails.
    granite::println!("Storage self-test: unplug stick");
    let end = time::after_ms(60_000);
    let block = [0x5Au8; 4096];
    let mut at = 0u64;
    let why = loop {
        match f.write(at, &block).and_then(|_| f.sync()) {
            Ok(()) => at += block.len() as u64,
            Err(e) => break e,
        }
        if time::now() > end {
            return Err(String::from("writing kept working after the stick was pulled out"));
        }
    };
    // The filesystem server says the volume has gone, or has itself ended with it (its
    // capability then fails).
    let why = match why {
        CallError::Service(FileError::Gone) | CallError::Call(_) => format!("{why}"),
        other => return Err(format!("the write failed with {other}, not Gone")),
    };
    let end = time::after_ms(30_000);
    loop {
        let list = s.admin.list().map_err(|e| format!("listing volumes: {e}"))?;
        if !list.iter().any(|x| x.id == v.id) {
            match list.iter().find(|x| x.id == other) {
                Some(o) if o.state == VolumeState::Ready => break,
                o => return Err(format!("another volume was disturbed: {o:?}")),
            }
        }
        if time::now() > end {
            return Err(format!("the pulled-out stick is still listed: {list:?}"));
        }
        time::sleep_ms(100);
    }
    Ok(format!(", a stick plugged in, written and pulled out during a write ({why})"))
}

/// The disks on AHCI (note 0030, sections 4 and 6; note 0031, section 3), wherever the
/// configuration has them: the foreign disk, which is listed as another disk, read and never
/// written; or the disk with the system volume, which becomes writable once it is named the
/// system's. Every configuration makes `home` the system volume. Returns what was tested, to
/// add to the summary.
fn ahci(
    s: &Storage,
    devmgr: &Devmgr,
    list: &[VolumeInfo],
    home: &VolumeInfo,
) -> Result<String, String> {
    let devices = devmgr.client.list_all().map_err(|e| format!("listing devices: {e}"))?;
    let controller = devices.iter().find(|d| d.name == "ahci");
    let on_ahci = |disk: u32| {
        controller.is_some_and(|c| devices.iter().any(|d| d.id == disk && d.parent == c.id))
    };
    // A controller can't be opened: only the device manager talks to its driver.
    if let Some(c) = controller {
        if c.kind != DeviceClass::Controller || !c.path.starts_with("pci ") {
            return Err(format!("the AHCI controller is listed as {c:?}"));
        }
        match devmgr.client.open(c.id) {
            Err(CallError::Service(DevicesError::NotAllowed)) => {}
            other => return Err(format!("opening the AHCI controller: {other:?}")),
        }
    }

    // The system volume.
    let was = home.access;
    if on_ahci(home.disk) != (was == storage::Access::OtherDisk) {
        return Err(format!("Home is listed as {home:?}"));
    }
    s.admin.system_volume(home.id).map_err(|e| format!("making Home the system volume: {e}"))?;
    if !matches!(
        s.admin.system_volume(home.id + 1000),
        Err(CallError::Service(StorageError::NoSuchVolume))
    ) {
        return Err("naming a volume that doesn't exist wasn't refused".into());
    }
    ready(s, &[home.id])?;
    let now = s.admin.list().map_err(|e| format!("listing volumes: {e}"))?;
    let home = now.iter().find(|v| v.id == home.id).ok_or("Home has gone")?;
    if home.access != storage::Access::Writable || !home.identity.starts_with("gpt 7B2E5C10-") {
        return Err(format!("Home, the system volume, is listed as {home:?}"));
    }
    // Only one disk is the system's.
    if let Some(other) = now.iter().find(|v| v.disk != home.disk && !v.in_memory) {
        match s.admin.system_volume(other.id) {
            Err(CallError::Service(StorageError::Unsupported)) => {}
            r => return Err(format!("a second system disk wasn't refused: {r:?}")),
        }
    }
    let mut tested = String::new();
    if on_ahci(home.disk) {
        tested.push_str(", the system disk on AHCI");
    }

    // The foreign disk: everything on it is listed as another disk's, served read-only, and
    // refuses writes; the runner checks afterwards that not one byte of it changed.
    // (Its volumes are told apart by their partitions' GUIDs, which `testdisks.rs` gives them:
    // the x86-64 boot disk is on AHCI too.)
    let foreign = |v: &&VolumeInfo| on_ahci(v.disk) && v.identity.starts_with("gpt F0E1D2C");
    if !list.iter().any(|v| foreign(&v)) {
        return Ok(tested);
    }
    let theirs = find(list, Filesystem::RockFs, "Theirs", 1, 4 * MIB)?;
    let photos = find(list, Filesystem::Fat32, "PHOTOS", 2, 34 * MIB)?;
    let other = find(list, Filesystem::Other, "", 3, 2 * MIB)?;
    for v in [theirs, photos, other] {
        let device =
            devices.iter().find(|d| d.id == v.disk).ok_or("the foreign disk isn't listed")?;
        if v.access != storage::Access::OtherDisk
            || v.usb
            || v.disk_name != "QEMU HARDDISK"
            || !v.identity.starts_with("gpt F0E1D2C")
            || !device.path.starts_with("pci 0000:00:1f.2 port ")
        {
            return Err(format!("a foreign volume is listed as {v:?}, on {device:?}"));
        }
    }
    ready(s, &[theirs.id, photos.id])?;
    for (v, label, filesystem) in [(theirs, "Theirs", "RockFS"), (photos, "PHOTOS", "FAT32")] {
        let mut root = file::Client::new(Endpoint(
            s.admin.open(v.id).map_err(|e| format!("opening {label}: {e}"))?,
        ));
        root.set_timeout_ms(30_000);
        let space = root.space().map_err(|e| format!("{label}'s space: {e}"))?;
        if space.label != label || space.filesystem != filesystem {
            return Err(format!("{label} says it is {space:?}"));
        }
        let made = root.create("mine.txt", NodeKind::File, FileRights::READ);
        if made.is_ok() {
            return Err(format!("a file could be made on {label}"));
        }
    }
    let b = volume(s, theirs.id)?;
    let first = read(&b, 0, 1)?;
    refused("writing to the foreign disk", b.write(0, &first), BlockError::ReadOnly)?;
    match s.admin.check(theirs.id, true) {
        Err(CallError::Service(StorageError::ReadOnly)) => {}
        r => return Err(format!("repairing a foreign volume wasn't refused: {r:?}")),
    }
    // A RockFS volume not shut down cleanly can still be checked read-only: it reports, and
    // repairs nothing.
    s.admin.check(theirs.id, false).map_err(|e| format!("checking Theirs: {e}"))?;
    ready(s, &[theirs.id])?;
    Ok(format!("{tested}, the foreign disk left alone"))
}
