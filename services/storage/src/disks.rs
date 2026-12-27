// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The disks behind the cache: connections to disk drivers, and disks in memory
//! (docs/design/0015-storage-and-the-block-cache.md, sections 3 and 6; disks that come and go,
//! docs/design/0030-usb-devices-and-disks.md, section 5).
//!
//! **Finding disks.** The device manager lists every device, and signals a notification
//! whenever that list changes (`pbr.devices`' `watch`). Each time, [`Disks::poll`] looks again:
//! a new disk's driver is opened, and a disk no longer listed has been taken away (a USB stick
//! pulled out), which the storage service then deals with.
//!
//! **Drivers restarting.** A disk driver is a separate program that may crash and be restarted
//! by the device manager (note 0012). When that happens, calls to it fail with `PEER_GONE`;
//! [`Disks`] asks the device manager for the new driver and repeats the call. Block reads,
//! writes and flushes do the same thing if done twice, so repeating one is safe, and filesystem
//! servers never notice.
//!
//! **The device manager restarting.** It may end and be restarted by the root program (note
//! 0018), taking every driver with it. Calls to it then fail with `PEER_GONE` too, and [`Disks`]
//! looks it up again through the supervisor (`pbr.supervisor.lookup("devices")`). The new device
//! manager numbers its devices afresh, in whatever order they appear (a USB stick only once its
//! host driver has found it again), so a disk is recognised by its **fingerprint**: its size,
//! model, serial number, and its volumes' identities (note 0030, section 5). It keeps the number
//! the storage service first knew it by, so its volumes and their servers carry on.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;
use granite::endpoint::Endpoint;
use granite::interface::CallError;
use granite::notification::Notification;
use granite::sys::rights;
use granite::{Error, time};
use pbr_blockcache::{Backend, IoError};
use pbr_interfaces::pbr_block::{self as block, BlockError};
use pbr_interfaces::pbr_devices::{
    self as devices, DeviceClass, DeviceInfo, DeviceState, DevicesError,
};
use pbr_interfaces::pbr_supervisor::{self as supervisor, SupervisorError};
use pbr_partition::rules::{self, Bus};

/// Bytes in a sector: the only size supported in M5.
pub const SECTOR: usize = 512;
/// Disks in memory are numbered from here; real disks have the device manager's ids.
pub const RAM_DISK_BASE: u32 = 1000;
/// A disk whose device manager id is already some other disk's number (possible only after
/// the device manager restarts) is numbered from here instead.
const SPARE_BASE: u32 = 0x4000_0000;
/// How long a single call to a driver may take before the disk counts as failed.
const CALL_MS: u64 = 30_000;
/// How long to keep asking for a restarted driver, or for a disk to be found again after the
/// device manager restarted (a USB stick needs its host driver, the hubs and its own driver
/// started first: several seconds, more under emulation).
const RECONNECT_MS: u64 = 60_000;

/// What a disk is, to recognise it again after the device manager restarts.
#[derive(Clone, Debug)]
pub struct Fingerprint {
    pub sectors: u64,
    pub read_only: bool,
    pub bus: Bus,
    pub model: String,
    pub serial: String,
    /// Its volumes' identities, in table order. (Empty for a volume without one, such as a
    /// partition not yet formatted.)
    pub identities: Vec<String>,
}

impl Fingerprint {
    /// Whether `other` is the same disk. A volume whose identity was empty on either side
    /// matches anything: it may have been formatted since (its server chose a new RockFS
    /// `uuid`, which this service doesn't read again).
    fn same(&self, other: &Fingerprint) -> bool {
        self.sectors == other.sectors
            && self.read_only == other.read_only
            && self.bus == other.bus
            && self.model == other.model
            && self.serial == other.serial
            && self.identities.len() == other.identities.len()
            && self
                .identities
                .iter()
                .zip(&other.identities)
                .all(|(a, b)| a.is_empty() || b.is_empty() || a == b)
    }
}

/// One disk.
pub struct Disk {
    /// The device manager's name for it ("virtio-blk"), for the log.
    pub name: String,
    /// How big it is, how it is attached, its model and serial number, and its volumes'
    /// identities, as its driver says (`pbr.block`'s `info` and `details`). A driver that
    /// won't say what it is is taken to be an internal disk, the kind that is read-only
    /// unless the system lives on it.
    pub print: Fingerprint,
    pub removable: bool,
    /// The device manager's id for it now, and which device manager that was (they count up
    /// from 0 each time one is found afresh).
    device: u32,
    generation: u64,
    /// The connection to its driver; `None` while it is being reconnected.
    client: Option<block::Client>,
    /// Gone for good: the device manager has disabled it, or it isn't the disk it was.
    pub failed: bool,
}

/// Every disk: real ones through their drivers, and ones in memory.
pub struct Disks {
    /// The supervisor, to find the device manager through.
    supervisor: supervisor::Client,
    /// The device manager's `pbr.devices`, once found (and until it goes).
    devices: Option<devices::Client>,
    /// How many times the device manager has been found afresh after going, and when it last
    /// was (nanoseconds): disks from before it went have until `RECONNECT_MS` after that to be
    /// found again.
    generation: u64,
    found_again_at: u64,
    /// The notification the device manager signals (with these bits) when its list changes.
    watch: Option<(Notification, u64)>,
    pub real: BTreeMap<u32, Disk>,
    /// Disks in memory, by number: their bytes.
    pub ram: BTreeMap<u32, Vec<u8>>,
    /// Devices that aren't disks this service can use (sectors other than 512 bytes), which
    /// aren't looked at again while this device manager runs: (generation, device id).
    ignored: BTreeSet<(u64, u32)>,
    /// Disks found to have gone during a call (their driver said `Gone`, or the device
    /// manager no longer lists them), and disks that have appeared, for the storage service to
    /// deal with between requests.
    went: Vec<u32>,
    arrived: Vec<u32>,
    /// Whether, when the list was last looked at, a driver that could bring a disk was still
    /// starting (or the list couldn't be had, so nobody knows).
    pub starting: bool,
    /// The devices listed then and where their drivers were, and when that last changed
    /// (milliseconds since the machine started).
    listed: Vec<(u64, u32, DeviceState)>,
    pub changed_at: u64,
}

/// A call to a driver failed in a way that a new connection might fix.
fn connection_lost<E>(e: &CallError<E>) -> bool {
    matches!(e, CallError::Call(Error::PeerGone | Error::Revoked | Error::BadHandle))
}

/// Reads a disk straight through a driver's client, without the cache: for a disk's
/// fingerprint, before it is known which disk it is.
struct Direct<'a> {
    client: &'a block::Client,
    sectors: u64,
}

impl pbr_partition::Disk for Direct<'_> {
    fn sectors(&self) -> u64 {
        self.sectors
    }

    fn read(&mut self, sector: u64, buf: &mut [u8]) -> Result<(), pbr_partition::ReadError> {
        for (i, chunk) in buf.chunks_mut(65536).enumerate() {
            let at = sector + (i * 65536 / SECTOR) as u64;
            let data = self
                .client
                .read(at, (chunk.len() / SECTOR) as u32)
                .map_err(|_| pbr_partition::ReadError)?;
            if data.len() != chunk.len() {
                return Err(pbr_partition::ReadError);
            }
            chunk.copy_from_slice(&data);
        }
        Ok(())
    }
}

/// What a driver says about its disk, and the identities of the volumes on it. `None` if the
/// driver won't say how big the disk is, or its sectors aren't 512 bytes (logged).
fn fingerprint(client: &block::Client, name: &str) -> Option<(Fingerprint, bool)> {
    let info = match client.info() {
        Ok(i) => i,
        Err(e) => {
            granite::warn!("storage: {name} won't say its size: {e}");
            return None;
        }
    };
    if info.sector_size != SECTOR as u32 {
        granite::warn!(
            "storage: {name} has {}-byte sectors, which aren't supported yet.",
            info.sector_size
        );
        return None;
    }
    let (bus, model, serial, removable) = match client.details() {
        Ok(d) => {
            let bus = match d.bus {
                block::Bus::Usb => Bus::Usb,
                block::Bus::Virtual => Bus::Virtual,
                _ => Bus::Internal,
            };
            (bus, d.model, d.serial, d.removable)
        }
        Err(e) => {
            granite::warn!("storage: {name} won't say what it is ({e}).");
            (Bus::Internal, String::new(), String::new(), false)
        }
    };
    let identities = match pbr_partition::scan(&mut Direct { client, sectors: info.sector_count }) {
        Ok(found) => {
            found.volumes.iter().map(|v| rules::identity(v.unique, v.own, &serial)).collect()
        }
        Err(_) => Vec::new(),
    };
    let print = Fingerprint {
        sectors: info.sector_count,
        read_only: info.read_only,
        bus,
        model,
        serial,
        identities,
    };
    Some((print, removable))
}

impl Disks {
    /// No disks yet; the device manager is found through `supervisor`.
    pub fn new(supervisor: supervisor::Client) -> Disks {
        Disks {
            supervisor,
            devices: None,
            generation: 0,
            found_again_at: 0,
            watch: None,
            real: BTreeMap::new(),
            ram: BTreeMap::new(),
            ignored: BTreeSet::new(),
            went: Vec::new(),
            arrived: Vec::new(),
            starting: true,
            listed: Vec::new(),
            changed_at: 0,
        }
    }

    /// Has the device manager signal `bits` on `note` whenever its list changes, now and
    /// whenever it is found afresh after going.
    pub fn watch(&mut self, note: Notification, bits: u64) {
        self.watch = Some((note, bits));
        if let Some(d) = &self.devices {
            Self::ask_to_watch(d, self.watch.as_ref());
        } else {
            let _ = self.with_devices(|_| Ok(()));
        }
    }

    fn ask_to_watch(d: &devices::Client, watch: Option<&(Notification, u64)>) {
        let Some((note, bits)) = watch else { return };
        let r = note
            .0
            .duplicate(rights::SIGNAL | rights::TRANSFER)
            .map_err(CallError::Call)
            .and_then(|h| d.watch(Notification(h), *bits));
        if let Err(e) = r {
            granite::warn!("storage: can't watch the device manager's list: {e}");
        }
    }

    /// Makes `call` to the device manager, finding it through the supervisor first if need be,
    /// and again if it went away (until `RECONNECT_MS` has passed).
    fn with_devices<T>(
        &mut self,
        call: impl Fn(&devices::Client) -> Result<T, CallError<DevicesError>>,
    ) -> Result<T, CallError<DevicesError>> {
        let end = time::after_ms(RECONNECT_MS);
        loop {
            if self.devices.is_none() {
                match self.supervisor.lookup("devices") {
                    Ok(h) => {
                        let mut c = devices::Client::new(Endpoint(h));
                        c.set_timeout_ms(CALL_MS);
                        Self::ask_to_watch(&c, self.watch.as_ref());
                        self.devices = Some(c);
                    }
                    Err(e) if time::now() < end => {
                        if !matches!(e, CallError::Service(SupervisorError::NotReady)) {
                            granite::warn!("storage: can't find the device manager: {e}");
                        }
                        time::sleep_ms(50);
                        continue;
                    }
                    Err(_) => return Err(CallError::Call(Error::PeerGone)),
                }
            }
            let Some(d) = &self.devices else { continue };
            match call(d) {
                Err(e) if connection_lost(&e) && time::now() < end => {
                    granite::warn!("storage: the device manager has gone; finding it again.");
                    self.devices = None;
                    // Every id it gave out meant something to it alone.
                    self.generation += 1;
                    self.found_again_at = time::now();
                    self.ignored.clear();
                }
                r => return r,
            }
        }
    }

    /// Looks at the device manager's list, `wait`ing (up to 30 seconds) for disk drivers it
    /// lists as starting, and for controllers whose drivers are starting (their disks come
    /// once they run). Opens every disk it hasn't seen (recognising one from before a
    /// device manager restart by its fingerprint), and notes which are new and which have gone
    /// ([`Disks::take_changes`]).
    pub fn poll(&mut self, wait: bool) {
        let end = time::after_ms(30_000);
        loop {
            let list = match self.with_devices(|d| d.list_all()) {
                Ok(l) => l,
                Err(e) => {
                    granite::warn!("storage: can't list devices: {e}");
                    self.starting = true;
                    return;
                }
            };
            self.notice_gone(&list);
            let listed: Vec<_> = list.iter().map(|d| (self.generation, d.id, d.state)).collect();
            if listed != self.listed {
                self.listed = listed;
                self.changed_at = time::now() / 1_000_000;
            }
            let mut waiting = false;
            for d in list.iter().filter(|d| d.kind == DeviceClass::Block) {
                match d.state {
                    DeviceState::Running => {}
                    DeviceState::Starting | DeviceState::Restarting => {
                        waiting = true;
                        continue;
                    }
                    // Given up on, unclaimed, or a state newer than this program.
                    _ => continue,
                }
                if self.owner(d.id).is_some() || self.ignored.contains(&(self.generation, d.id)) {
                    continue;
                }
                match self.open_device(d) {
                    Ok(Some(id)) => self.arrived.push(id),
                    Ok(None) => {}
                    Err(()) => waiting = true,
                }
            }
            // A controller whose driver is still starting (an AHCI controller) has no disks
            // listed yet: they appear as its children once it runs. Waiting only for the disks
            // already listed missed them, and the system volume on such a disk wasn't there
            // when the users service looked (ARM64's release boot, before alpha.2).
            waiting |= list.iter().any(|d| {
                d.kind == DeviceClass::Controller
                    && matches!(d.state, DeviceState::Starting | DeviceState::Restarting)
            });
            // A USB controller isn't waited for here (its sticks take seconds more, and come
            // through the watch), but the stick the machine started from may be behind it.
            self.starting = waiting
                || list.iter().any(|d| {
                    d.kind == DeviceClass::UsbHost
                        && matches!(d.state, DeviceState::Starting | DeviceState::Restarting)
                });
            if !wait || !waiting || time::now() > end {
                return;
            }
            time::sleep_ms(50);
        }
    }

    /// The disk device manager device `device` is now, if any.
    fn owner(&self, device: u32) -> Option<u32> {
        self.real
            .iter()
            .find(|(_, d)| d.device == device && d.generation == self.generation)
            .map(|(&id, _)| id)
    }

    /// Disks the device manager no longer lists have gone; so have disks from before it
    /// restarted that haven't been found again in time.
    fn notice_gone(&mut self, list: &[DeviceInfo]) {
        let generation = self.generation;
        let late = time::now() > self.found_again_at + RECONNECT_MS * 1_000_000;
        let went: Vec<u32> = self
            .real
            .iter()
            .filter(|(_, d)| {
                if d.generation == generation {
                    !list.iter().any(|x| x.id == d.device && x.kind == DeviceClass::Block)
                } else {
                    late
                }
            })
            .map(|(&id, _)| id)
            .collect();
        for id in went {
            self.mark_gone(id);
        }
    }

    fn mark_gone(&mut self, id: u32) {
        if let Some(d) = self.real.get_mut(&id) {
            d.client = None;
            if !self.went.contains(&id) {
                self.went.push(id);
            }
        }
    }

    /// The disks that have appeared, and those found to have gone, since this was last asked.
    /// Gone ones stay in `real` (with no driver) until the storage service calls
    /// [`Disks::forget`].
    pub fn take_changes(&mut self) -> (Vec<u32>, Vec<u32>) {
        let went = core::mem::take(&mut self.went);
        let arrived =
            core::mem::take(&mut self.arrived).into_iter().filter(|id| !went.contains(id));
        (arrived.collect(), went)
    }

    /// Records the identities of disk `id`'s volumes, as the storage service found them on
    /// scanning it (they change when a whole disk is given a partition table).
    pub fn set_identities(&mut self, id: u32, identities: Vec<String>) {
        if let Some(d) = self.real.get_mut(&id) {
            d.print.identities = identities;
        }
    }

    /// Whether disk `id` has been found to have gone (and not yet dealt with), or is no longer
    /// known at all: a request that failed on it failed because it was taken away.
    pub fn has_gone(&self, id: u32) -> bool {
        self.went.contains(&id) || (!self.real.contains_key(&id) && !self.ram.contains_key(&id))
    }

    /// Forgets disk `id` (it has gone).
    pub fn forget(&mut self, id: u32) {
        self.real.remove(&id);
        self.went.retain(|&d| d != id);
        self.arrived.retain(|&d| d != id);
    }

    /// Opens device `d` and adds it as a disk, or attaches it to the disk from before a device
    /// manager restart that it is. `Ok(Some(number))` for a new disk; `Ok(None)` for one found
    /// again or not usable; `Err` if it should be tried again later.
    fn open_device(&mut self, d: &DeviceInfo) -> Result<Option<u32>, ()> {
        let client = match self.connect(d.id) {
            Ok(c) => c,
            // Only a driver the device manager has given up on is final; anything else may
            // pass (a driver still starting, a device just going).
            Err(CallError::Service(DevicesError::Disabled)) => return Ok(None),
            Err(e) => {
                if !matches!(
                    e,
                    CallError::Service(DevicesError::NotReady | DevicesError::NoSuchDevice)
                ) {
                    granite::warn!("storage: can't open device {}: {e}", d.id);
                }
                return Err(());
            }
        };
        let label = alloc::format!("device {} ({})", d.id, d.name);
        let Some((print, removable)) = fingerprint(&client, &label) else {
            self.ignored.insert((self.generation, d.id));
            return Ok(None);
        };
        // A disk from before the device manager restarted, found again.
        let generation = self.generation;
        if let Some((&id, disk)) =
            self.real.iter_mut().find(|(_, x)| x.generation != generation && x.print.same(&print))
        {
            granite::info!("storage: disk {id} found again, as device {}.", d.id);
            disk.device = d.id;
            disk.generation = generation;
            disk.client = Some(client);
            return Ok(None);
        }
        let mut id = d.id;
        if self.real.contains_key(&id) || (RAM_DISK_BASE..RAM_DISK_BASE + 1000).contains(&id) {
            id = (SPARE_BASE..).find(|n| !self.real.contains_key(n)).unwrap_or(SPARE_BASE);
        }
        self.real.insert(
            id,
            Disk {
                name: d.name.clone(),
                print,
                removable,
                device: d.id,
                generation,
                client: Some(client),
                failed: false,
            },
        );
        Ok(Some(id))
    }

    /// Opens device `device`'s driver.
    fn connect(&mut self, device: u32) -> Result<block::Client, CallError<DevicesError>> {
        let h = self.with_devices(|d| d.open(device))?;
        let mut c = block::Client::new(Endpoint(h));
        c.set_deadline(time::after_ms(CALL_MS));
        Ok(c)
    }

    /// Asks the device manager for disk `id`'s driver again, after its connection was lost.
    /// Returns whether a new connection was made. If the device has gone, the disk is noted as
    /// gone ([`Disks::take_changes`]); if it answers as some other disk, it fails.
    fn reconnect(&mut self, id: u32) -> bool {
        let Some(d) = self.real.get_mut(&id) else { return false };
        d.client = None;
        let end = time::after_ms(RECONNECT_MS);
        loop {
            let Some(d) = self.real.get(&id) else { return false };
            if d.generation != self.generation {
                // The device manager has restarted: look for the disk among what it lists now.
                self.poll(false);
                if self.real.get(&id).is_some_and(|d| d.client.is_some()) {
                    return true;
                }
                if time::now() > end {
                    granite::warn!("storage: disk {id} wasn't found again; it has gone.");
                    self.mark_gone(id);
                    return false;
                }
                time::sleep_ms(50);
                continue;
            }
            let device = d.device;
            match self.connect(device) {
                // (The call may itself have found the device manager gone: then the next time
                // round looks for the disk by its fingerprint.)
                Ok(_) if self.real.get(&id).is_some_and(|d| d.generation != self.generation) => {}
                Ok(c) => {
                    let name = alloc::format!("disk {id}");
                    let same =
                        fingerprint(&c, &name).is_some_and(|(p, _)| self.real[&id].print.same(&p));
                    let Some(d) = self.real.get_mut(&id) else { return false };
                    if !same {
                        granite::error!(
                            "storage: disk {id} isn't the disk it was; its volumes fail."
                        );
                        d.failed = true;
                        return false;
                    }
                    granite::info!("storage: reconnected to disk {id}'s driver.");
                    d.client = Some(c);
                    return true;
                }
                Err(CallError::Service(DevicesError::Disabled)) => {
                    granite::error!(
                        "storage: disk {id}'s driver has been given up on; its volumes fail."
                    );
                    if let Some(d) = self.real.get_mut(&id) {
                        d.failed = true;
                    }
                    return false;
                }
                Err(CallError::Service(DevicesError::NoSuchDevice))
                    if self.real.get(&id).is_some_and(|d| d.generation == self.generation) =>
                {
                    // The same device manager no longer has it: unplugged.
                    self.mark_gone(id);
                    return false;
                }
                Err(e) if time::now() > end => {
                    granite::error!("storage: disk {id}'s driver is gone ({e}); its volumes fail.");
                    if let Some(d) = self.real.get_mut(&id) {
                        d.failed = true;
                    }
                    return false;
                }
                Err(_) => time::sleep_ms(50),
            }
        }
    }

    /// Makes `call` to disk `id`'s driver, once more after reconnecting if the driver went away
    /// in between. Every call gets a fresh deadline. A driver that says the disk is `Gone` (a
    /// USB stick pulled out) has the disk noted as gone.
    fn with_driver<T>(
        &mut self,
        id: u32,
        call: impl Fn(&block::Client) -> Result<T, CallError<BlockError>>,
    ) -> Result<T, IoError> {
        for attempt in 0..2 {
            let Some(d) = self.real.get_mut(&id) else { return Err(IoError) };
            if d.failed {
                return Err(IoError);
            }
            let Some(c) = d.client.as_mut() else { return Err(IoError) };
            c.set_deadline(time::after_ms(CALL_MS));
            match call(c) {
                Ok(v) => return Ok(v),
                Err(CallError::Service(BlockError::Gone)) => {
                    self.mark_gone(id);
                    return Err(IoError);
                }
                Err(e) if attempt == 0 && connection_lost(&e) => {
                    if !self.reconnect(id) {
                        return Err(IoError);
                    }
                }
                Err(_) => return Err(IoError),
            }
        }
        Err(IoError)
    }

    /// Adds a disk in memory of `bytes` bytes (whole sectors). Returns its number, or `None` if
    /// there isn't the memory for it.
    pub fn add_ram(&mut self, bytes: u64) -> Option<u32> {
        let mut v: Vec<u8> = Vec::new();
        // `try_reserve_exact` asks for the memory without stopping the program if there isn't
        // any (an ordinary `Vec` allocation would).
        v.try_reserve_exact(usize::try_from(bytes).ok()?).ok()?;
        v.resize(bytes as usize, 0);
        let id = RAM_DISK_BASE + self.ram.len() as u32;
        self.ram.insert(id, v);
        Some(id)
    }

    /// How many sectors disk `id` has.
    pub fn sectors(&self, id: u32) -> u64 {
        match self.ram.get(&id) {
            Some(v) => (v.len() / SECTOR) as u64,
            None => self.real.get(&id).map_or(0, |d| d.print.sectors),
        }
    }
}

/// The cache reads and writes real disks through here. (Disks in memory don't go through the
/// cache: they already are memory.)
impl Backend for Disks {
    fn read(&mut self, disk: u32, sector: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let count = (buf.len() / SECTOR) as u32;
        let data = self.with_driver(disk, |c| c.read(sector, count))?;
        // The driver is another program: never trust it to have sent the right amount.
        if data.len() != buf.len() {
            return Err(IoError);
        }
        buf.copy_from_slice(&data);
        Ok(())
    }

    fn write(&mut self, disk: u32, sector: u64, data: &[u8]) -> Result<(), IoError> {
        self.with_driver(disk, |c| c.write(sector, data))
    }

    fn flush(&mut self, disk: u32) -> Result<(), IoError> {
        self.with_driver(disk, |c| c.flush())
    }
}

/// Reading a disk directly, without the cache, for its partition table: `lib/partition`
/// reads through this.
pub struct Raw<'a> {
    pub disks: &'a mut Disks,
    pub id: u32,
}

impl pbr_partition::Disk for Raw<'_> {
    fn sectors(&self) -> u64 {
        self.disks.sectors(self.id)
    }

    fn read(&mut self, sector: u64, buf: &mut [u8]) -> Result<(), pbr_partition::ReadError> {
        if let Some(v) = self.disks.ram.get(&self.id) {
            let at = usize::try_from(sector).map_err(|_| pbr_partition::ReadError)? * SECTOR;
            let src = v.get(at..at + buf.len()).ok_or(pbr_partition::ReadError)?;
            buf.copy_from_slice(src);
            return Ok(());
        }
        // A partition table read is small; split it at the driver's 64 KiB limit anyway.
        for (i, chunk) in buf.chunks_mut(65536).enumerate() {
            let at = sector + (i * 65536 / SECTOR) as u64;
            Backend::read(self.disks, self.id, at, chunk).map_err(|_| pbr_partition::ReadError)?;
        }
        Ok(())
    }
}
