// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Drivers: the manifests in the start-up archive, and giving a driver exactly its device's
//! capabilities (note 0011, sections 5 and 6).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use granite::Handle;
use granite::device::{DeviceMemory, Interrupts, IoPorts, bus_address};
use granite::endpoint::Endpoint;
use granite::memory::Memory;
use granite::process::{self, Spawn, Spawned};
use granite::sys::rights;
use pbr_archive::Archive;
use pbr_devices::machine::Screen;
use pbr_devices::manifest::{Class, Manifest};
use pbr_devices::pci::{BarKind, Function};
use pbr_devices::record::{Kind, MAX_BARS, MAX_BUFFERS, Message, Record, Screen as Screen2};
use pbr_driver::{ConfigPage, role};
use pbr_interfaces::pbr_supervisor as supervisor;

/// The BARs larger than this are not given to drivers (graphics apertures and the like are
/// for drivers written for them).
const MAX_BAR: u64 = 256 << 20;
/// The priority drivers run at: above ordinary programs, below interrupt delivery.
pub const PRIORITY: u8 = 2;

/// A driver found in the start-up archive.
pub struct Driver<'a> {
    /// Its name: the part of the file name after `drivers/`.
    pub name: String,
    /// Its manifest.
    pub manifest: Manifest,
    /// Its program.
    pub program: &'a [u8],
    /// The firmware file its manifest names, if the archive holds it.
    pub firmware: Option<&'a [u8]>,
}

/// Reads every driver manifest in the archive. Manifests that are wrong, and drivers without a
/// program, are reported and skipped.
pub fn load<'a>(archive: &Archive<'a>) -> Vec<Driver<'a>> {
    let mut out = Vec::new();
    for e in archive.entries() {
        let Some(name) = e.name.strip_prefix("drivers/").and_then(|n| n.strip_suffix(".drv"))
        else {
            continue;
        };
        let Some(program) = archive.find(&format!("drivers/{name}")) else {
            granite::warn!("devmgr: {} has no program; skipped.", e.name);
            continue;
        };
        match Manifest::parse(e.data) {
            Ok(manifest) => {
                // A firmware file that isn't there is not an error: the driver is told it's
                // absent by not being given one (note 0037, section 7).
                let firmware = manifest.firmware.as_ref().and_then(|path| {
                    let found = archive.find(&format!("firmware/{path}")).map(|f| f.data);
                    if found.is_none() {
                        granite::info!(
                            "devmgr: {name} would use firmware/{path}, which isn't here."
                        );
                    }
                    found
                });
                out.push(Driver {
                    name: String::from(name),
                    manifest,
                    program: program.data,
                    firmware,
                })
            }
            Err(err) => granite::warn!("devmgr: {} is wrong ({err:?}); skipped.", e.name),
        }
    }
    out
}

/// A device's class as `pbr.devices` names it.
pub fn device_class(c: Class) -> pbr_interfaces::pbr_devices::DeviceClass {
    use pbr_interfaces::pbr_devices::DeviceClass;
    match c {
        Class::Block => DeviceClass::Block,
        Class::Input => DeviceClass::Input,
        Class::Serial => DeviceClass::Serial,
        Class::Display => DeviceClass::Display,
        Class::Controller => DeviceClass::Controller,
        Class::UsbHost => DeviceClass::UsbHost,
        Class::Random => DeviceClass::Random,
        Class::Network => DeviceClass::Network,
        Class::Test => DeviceClass::Test,
    }
}

/// A PCI function's configuration space, in the two forms the device manager needs.
pub struct PciPart {
    /// The configuration space as the driver gets it: a copy kept apart from the one the device
    /// manager maps, so that revoking what the driver was given (which takes any copies it
    /// passed on) leaves the device manager's own mapping alone.
    pub config: DeviceMemory,
    /// The capability the mapping below hangs from.
    pub _own_config: DeviceMemory,
    /// The device manager's own mapping of it, made once: mapping and unmapping at every
    /// restart would leave page-table pages behind each time.
    pub page: ConfigPage,
}

/// Everything a driver is started with, made once for a device and kept across restarts (the
/// interrupts and DMA memory stay the same, so a restarted driver finds the device's world as
/// it was).
pub struct Plan {
    /// The device record.
    pub record: Memory,
    /// What sort of device it is.
    pub kind: Kind,
    /// The configuration space (PCI only).
    pub pci: Option<PciPart>,
    /// The BARs given, by index (for a framebuffer: its memory, as BAR 0).
    pub bars: Vec<(usize, DeviceMemory)>,
    /// The interrupts given (message-signalled for PCI, wired lines for legacy devices).
    pub irqs: Vec<Interrupts>,
    /// The DMA memory, if the manifest asks for any: the copy drivers are given theirs from,
    /// and the one that is revoked when a driver ends, to take back whatever it passed on.
    pub dma: Option<Memory>,
    /// The DMA memory's original capability. It is never revoked: the copy the supervisor keeps
    /// (note 0018, section 4) was made from it, and revoking destroys every copy made from a
    /// capability, so revoking this one would take the supervisor's with it.
    #[expect(dead_code, reason = "kept so that the memory lives; nothing needs to use it")]
    pub dma_root: Option<Memory>,
    /// A display driver's buffers (note 0020, section 4): more DMA memory, each its own memory
    /// object so that the driver can share one with its client. Unlike `dma` these are not
    /// revoked when the driver ends: its client has them mapped and may be drawing, and memory
    /// that vanished under it would end the client too. They only ever hold pictures.
    pub buffers: Vec<Memory>,
    /// I/O ports (legacy devices).
    pub ports: Option<IoPorts>,
    /// A second range of I/O ports, for a device whose ports aren't together.
    pub ports2: Option<IoPorts>,
    /// The kernel log with only the right `CONTROL`, for the firmware's framebuffer: whoever
    /// drives the screen must be able to stop the kernel drawing its text on it
    /// (`console_screen_release`, note 0010 section 7). Nothing else is given it.
    pub log_control: Option<Handle>,
    /// For a `class random` driver: the machine capability with `ENTROPY`, to pass on.
    pub entropy: Option<Handle>,
    /// A USB class driver's capability to its interface on the host driver (note 0029,
    /// section 6), opened afresh for each start.
    pub usb: Option<Handle>,
}

/// A wired interrupt line, as the firmware's `_PRT` routes a PCI function's pin to it (note
/// 0027, section 2): for a function without MSI, such as Roxy's EHCI controllers.
#[derive(Clone, Copy, Debug)]
pub struct Wired {
    /// The line's number (x86-64: the global system interrupt; ARM64: the GIC's ID).
    pub number: u32,
    /// Level-triggered (PCI's lines are, and may be shared).
    pub level: bool,
    /// Active low.
    pub active_low: bool,
}

/// Why a plan couldn't be made.
#[derive(Debug)]
pub struct PlanError(pub String);

fn err<E: core::fmt::Display>(what: &str) -> impl FnOnce(E) -> PlanError + '_ {
    move |e| PlanError(format!("{what}: {e}"))
}

/// The BARs of `f` a driver can be given, with the memory it gets for each (base, size):
/// memory, not enormous, and whole pages or alone in its page ([`pbr_devices::pci::Bar::pages`]). `all` is every
/// BAR of every function found.
fn givable<'a>(
    f: &'a Function,
    all: &'a [(u64, u64)],
) -> impl Iterator<Item = (u8, u64, u64)> + 'a {
    f.bars
        .iter()
        .filter(|b| b.kind != BarKind::Io && b.size <= MAX_BAR)
        .filter_map(|b| b.pages(all).map(|(base, size)| (b.index, base, size)))
}

/// Gets everything for a driver for PCI function `f`: slices its BARs and configuration
/// space, allocates its interrupts and DMA memory, and writes its record. `page` is the device
/// manager's own mapping of the configuration space `config`. A copy of the DMA memory goes to
/// `keeper` (the supervisor) to keep, so that it outlives this device manager if it dies
/// (note 0018, section 4). `log_control` is the device manager's kernel log with `CONTROL`;
/// a display driver gets a copy with only that right. `wired`, for a function without MSI, is
/// the line its pin is routed to and the device manager's lines to slice it from.
#[allow(clippy::too_many_arguments)] // each is a different root capability or its mapping
pub fn plan(
    f: &Function,
    all_bars: &[(u64, u64)],
    config: DeviceMemory,
    page: ConfigPage,
    m: &Manifest,
    memory: &DeviceMemory,
    pool: Option<&Interrupts>,
    keeper: Option<&supervisor::Client>,
    log_control: Option<&Handle>,
    entropy: Option<&Handle>,
    wired: Option<(&Interrupts, Wired)>,
) -> Result<Plan, PlanError> {
    let mut record = Record::new(Kind::Pci);
    record.vendor = f.vendor;
    record.device = f.device;
    (record.class, record.subclass, record.prog_if, record.revision) =
        (f.class, f.subclass, f.prog_if, f.revision);

    let mut bars = Vec::new();
    for (index, base, size) in givable(f, all_bars) {
        let idx = usize::from(index);
        if idx >= MAX_BARS {
            continue;
        }
        // Every right, so that the capability can be copied to the driver (now, and again when
        // the driver is restarted); the driver is given only READ, WRITE and MAP.
        let slice = memory.slice(base, size, rights::ALL).map_err(err("slicing a BAR"))?;
        record.bars[idx] = size;
        bars.push((idx, slice));
    }

    let mut msis = Vec::new();
    if let (Some((lines, w)), true) = (wired, m.irqs > 0) {
        // One line, whatever the manifest asks: a function has one pin. The driver tells it
        // apart from a message-signalled interrupt by the record's address, 0. The line's
        // trigger and polarity are set before anyone binds it; a second function on the same
        // line finds it set already (and possibly bound), which is fine.
        let one =
            lines.slice(u64::from(w.number), 1, rights::ALL).map_err(err("slicing a line"))?;
        let mode = if w.level { granite::device::line_mode::LEVEL } else { 0 }
            | if w.active_low { granite::device::line_mode::ACTIVE_LOW } else { 0 };
        if let Err(e) = one.configure(0, mode) {
            granite::warn!(
                "devmgr: line {} can't be configured now ({e}); it is shared.",
                w.number
            );
        }
        record.interrupts[0] = Message { address: 0, data: w.number };
        msis.push(one);
    }
    for i in 0..if wired.is_some() { 0 } else { m.irqs as usize } {
        let pool = pool
            .ok_or_else(|| PlanError("the driver wants interrupts and there is no pool".into()))?;
        let msi = pool.msi_allocate().map_err(err("allocating an interrupt"))?;
        let (address, data) = msi.msi_info().map_err(err("reading an interrupt"))?;
        record.interrupts[i] = Message { address, data: data as u32 };
        msis.push(msi);
    }
    record.interrupt_count = msis.len() as u8;

    // Makes a piece of DMA memory, has the supervisor keep a copy, and finds its bus address
    // (the address the device uses for it). `low` asks for memory below 4 GiB, for a device
    // that can't reach further (`dma SIZE low`).
    let make = |size: u64, low: bool| -> Result<(Memory, u64), PlanError> {
        let flags = if low { granite::device::BELOW_4G } else { 0 };
        let mem = config.create_dma(size, flags).map_err(err("making DMA memory"))?;
        let bus = bus_address(&mem, &config, 0).map_err(err("finding the DMA memory's address"))?;
        if let Some(k) = keeper {
            // Any rights will do to keep it alive; it has to be transferable to be sent.
            let copy = mem
                .0
                .duplicate(rights::INSPECT | rights::TRANSFER)
                .map_err(err("copying DMA memory"))?;
            k.keep(Memory(copy)).map_err(|e| PlanError(format!("having DMA memory kept: {e}")))?;
        }
        Ok((mem, bus))
    };
    let (dma, dma_root) = if m.dma != 0 {
        let (root, bus) = make(m.dma, m.dma_low)?;
        (record.dma_bus, record.dma_size) = (bus, m.dma);
        let share = root.0.duplicate(rights::ALL).map_err(err("copying DMA memory"))?;
        (Some(Memory(share)), Some(root))
    } else {
        (None, None)
    };
    let mut buffers = Vec::new();
    let (count, each) = m.buffers;
    for i in 0..(count as usize).min(MAX_BUFFERS) {
        let (mem, bus) = make(each, false)?;
        record.buffers[i] = (bus, each);
        buffers.push(mem);
    }
    record.buffer_count = buffers.len() as u8;

    let own = config;
    let config =
        DeviceMemory(own.0.duplicate(rights::ALL).map_err(err("copying configuration space"))?);
    let part = PciPart { config, _own_config: own, page };
    let rec = write_record(&record)?;
    Ok(Plan {
        record: rec,
        kind: Kind::Pci,
        pci: Some(part),
        bars,
        irqs: msis,
        dma,
        dma_root,
        buffers,
        ports: None,
        ports2: None,
        log_control: if m.class == Class::Display { copy_log_control(log_control) } else { None },
        entropy: if m.class == Class::Random { copy_entropy(entropy) } else { None },
        usb: None,
    })
}

/// What the device record of a USB interface says (note 0029, section 6).
pub struct UsbRecord {
    pub vendor: u16,
    pub product: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub number: u8,
    /// 1 low, 2 full, 3 high speed.
    pub speed: u8,
}

/// Makes the plan for a USB class driver: its record, and `usb`, its capability to the
/// interface. It gets nothing else (note 0029, section 1).
pub fn plan_usb(r: &UsbRecord, usb: Handle) -> Result<Plan, PlanError> {
    let mut record = Record::new(Kind::UsbInterface);
    (record.vendor, record.device) = (r.vendor, r.product);
    (record.class, record.subclass, record.prog_if, record.revision) =
        (r.class, r.subclass, r.protocol, r.number);
    record.usb_speed = r.speed;
    Ok(Plan {
        record: write_record(&record)?,
        kind: Kind::UsbInterface,
        pci: None,
        bars: Vec::new(),
        irqs: Vec::new(),
        dma: None,
        dma_root: None,
        buffers: Vec::new(),
        ports: None,
        ports2: None,
        log_control: None,
        entropy: None,
        usb: Some(usb),
    })
}

/// A copy of the kernel log with the right to take the screen from the kernel, for a display
/// driver's plan. Without it the driver still works; the kernel just keeps drawing its text
/// on the screen too.
fn copy_log_control(log_control: Option<&Handle>) -> Option<Handle> {
    log_control.and_then(|h| {
        // (`DUPLICATE` and `TRANSFER` too, so that `start` can give the driver a copy: the driver's
        // copy has only `CONTROL`.)
        h.duplicate(rights::CONTROL | rights::DUPLICATE | rights::TRANSFER)
            .map_err(|e| granite::warn!("devmgr: copying the kernel log for the screen: {e}"))
            .ok()
    })
}

/// A copy of the machine capability with `ENTROPY`, for a hardware random generator's plan
/// (the driver's own copy has only `ENTROPY`).
fn copy_entropy(entropy: Option<&Handle>) -> Option<Handle> {
    entropy.and_then(|h| {
        h.duplicate(rights::ENTROPY | rights::DUPLICATE | rights::TRANSFER)
            .map_err(|e| granite::warn!("devmgr: copying the entropy capability: {e}"))
            .ok()
    })
}

fn write_record(record: &Record) -> Result<Memory, PlanError> {
    let rec = Memory::create(4096).map_err(err("making the record"))?;
    rec.write(0, &record.encode()).map_err(err("writing the record"))?;
    Ok(rec)
}

/// What a device the firmware's ACPI tables describe is given (note 0028, section 7): the I/O
/// port ranges its `_CRS` lists (a driver gets up to two), and its interrupt lines, numbered as
/// the firmware numbers them (an ISA line below 16, a global system interrupt above).
#[derive(Clone, Debug, Default)]
pub struct LegacySpec {
    /// (first port, how many), in the order `_CRS` lists them.
    pub ranges: Vec<(u64, u64)>,
    /// The interrupt lines.
    pub irqs: Vec<u64>,
}

/// Why a legacy plan couldn't be made: the kernel refused the ports (it keeps its console's,
/// note 0027, section 3), or something else went wrong.
pub enum LegacyError {
    KernelsPorts,
    Other(PlanError),
}

/// Makes the plan for a legacy device from the root capabilities.
pub fn plan_legacy(
    spec: &LegacySpec,
    ports: &IoPorts,
    lines: &Interrupts,
) -> Result<Plan, LegacyError> {
    let mut record = Record::new(Kind::Legacy);
    let mut slices = Vec::new();
    for &(first, count) in spec.ranges.iter().take(2) {
        match ports.slice(first, count, rights::ALL) {
            Ok(s) => slices.push(s),
            Err(granite::Error::NoRight | granite::Error::InvalidArgument) if slices.is_empty() => {
                return Err(LegacyError::KernelsPorts);
            }
            Err(e) => return Err(LegacyError::Other(PlanError(format!("slicing ports: {e}")))),
        }
    }
    let mut slices = slices.into_iter();
    let slice = slices.next().ok_or(LegacyError::Other(PlanError("no ports".into())))?;
    let ports2 = slices.next();
    let other = |e: PlanError| LegacyError::Other(e);
    let (_, _, first) = lines.info().map_err(err("reading the interrupt range")).map_err(other)?;
    let mut irqs = Vec::new();
    for (i, line) in spec.irqs.iter().take(record.interrupts.len()).enumerate() {
        let one = lines
            .slice(first + line, 1, rights::ALL)
            .map_err(err("slicing a line"))
            .map_err(other)?;
        record.interrupts[i] = Message { address: 0, data: (first + line) as u32 };
        irqs.push(one);
    }
    record.interrupt_count = irqs.len() as u8;
    Ok(Plan {
        record: write_record(&record).map_err(other)?,
        kind: Kind::Legacy,
        pci: None,
        bars: Vec::new(),
        irqs,
        dma: None,
        dma_root: None,
        buffers: Vec::new(),
        ports: Some(slice),
        ports2,
        log_control: None,
        entropy: None,
        usb: None,
    })
}

/// Makes the plan for the firmware's framebuffer `s`. `log_control` is the device manager's
/// kernel log with `CONTROL`, if it was given one; the driver gets a copy with only that right.
pub fn plan_framebuffer(
    s: &Screen,
    memory: &DeviceMemory,
    log_control: Option<&Handle>,
) -> Result<Plan, PlanError> {
    let format =
        s.format().ok_or_else(|| PlanError("the screen's format is unsupported".into()))?;
    let start = s.base & !4095;
    let size = (s.base - start + s.len).next_multiple_of(4096);
    if s.base != start {
        return Err(PlanError("the framebuffer isn't page aligned".into()));
    }
    let mut record = Record::new(Kind::Framebuffer);
    record.bars[0] = size;
    record.screen = Screen2 { width: s.width, height: s.height, stride: s.stride, format };
    let slice = memory.slice(start, size, rights::ALL).map_err(err("slicing the framebuffer"))?;
    let log_control = copy_log_control(log_control);
    Ok(Plan {
        record: write_record(&record)?,
        kind: Kind::Framebuffer,
        pci: None,
        bars: alloc::vec![(0, slice)],
        irqs: Vec::new(),
        dma: None,
        dma_root: None,
        buffers: Vec::new(),
        ports: None,
        ports2: None,
        log_control,
        entropy: None,
        usb: None,
    })
}

/// Starts the driver for `plan`. `host` is the endpoint drivers report to; the driver's copy is
/// badged with `id`. `path` is the device's (`pci 0000:00:1d.0`): a PCI driver is told its
/// address in its arguments (`at=0000:00:1d.0`), which a USB host driver names paths with.
pub fn start(
    d: &Driver<'_>,
    plan: &Plan,
    host: &Endpoint,
    id: u32,
    label: &str,
    path: &str,
    selftest: bool,
) -> Result<Spawned, PlanError> {
    let name = format!("{}@{label}", d.name);
    let badged = host
        .mint(u64::from(id), rights::SEND | rights::TRANSFER)
        .map_err(err("minting the host endpoint"))?;
    let mut grants: Vec<(u32, u32, u32, bool)> = Vec::new();
    grants.push((role::HOST, badged.0.raw(), rights::SEND, true));
    grants.push((
        role::RECORD,
        plan.record.0.raw(),
        rights::READ | rights::MAP | rights::INSPECT,
        false,
    ));
    if let Some(pci) = &plan.pci {
        grants.push((
            role::CONFIG,
            pci.config.0.raw(),
            rights::READ | rights::WRITE | rights::MAP,
            false,
        ));
    }
    // A display driver passes its memory on to clients, so it may copy it.
    let pass_on =
        if plan.kind == Kind::Framebuffer { rights::DUPLICATE | rights::TRANSFER } else { 0 };
    for (i, bar) in &plan.bars {
        grants.push((
            role::BAR + *i as u32,
            bar.0.raw(),
            rights::READ | rights::WRITE | rights::MAP | pass_on,
            false,
        ));
    }
    let irq_role = if plan.kind == Kind::Pci { role::MSI } else { role::LEGACY_IRQ };
    for (i, irq) in plan.irqs.iter().enumerate() {
        grants.push((irq_role + i as u32, irq.0.raw(), rights::BIND | rights::ACKNOWLEDGE, false));
    }
    if let Some(ports) = &plan.ports {
        grants.push((role::PORTS, ports.0.raw(), rights::READ | rights::WRITE, false));
    }
    if let Some(ports) = &plan.ports2 {
        grants.push((role::PORTS_2, ports.0.raw(), rights::READ | rights::WRITE, false));
    }
    if let Some(dma) = &plan.dma {
        grants.push((
            role::DMA,
            dma.0.raw(),
            rights::READ | rights::WRITE | rights::MAP | rights::INSPECT,
            false,
        ));
    }
    // A display driver shares each buffer with its client, so it may copy and pass them on.
    for (i, buffer) in plan.buffers.iter().enumerate() {
        grants.push((
            role::BUFFER + i as u32,
            buffer.0.raw(),
            rights::READ
                | rights::WRITE
                | rights::MAP
                | rights::INSPECT
                | rights::DUPLICATE
                | rights::TRANSFER
                | rights::REVOKE,
            false,
        ));
    }
    // Only a display driver may take the screen from the kernel.
    if let Some(log) = &plan.log_control
        && d.manifest.class == Class::Display
    {
        grants.push((role::LOG_CONTROL, log.raw(), rights::CONTROL, false));
    }
    // Only a hardware random generator's driver may feed the kernel's random pool.
    if let Some(e) = &plan.entropy
        && d.manifest.class == Class::Random
    {
        grants.push((role::ENTROPY, e.raw(), rights::ENTROPY, false));
    }
    // A USB class driver's one device capability: its interface. Sending to it is all it
    // needs; copying it would let a class driver hand its interface to someone else.
    if let Some(usb) = &plan.usb {
        grants.push((role::USB, usb.raw(), rights::SEND, false));
    }
    // In self-test runs the driver also serves `pbr.driver.debug`.
    let mut args = d.manifest.args.clone();
    if let Some(at) = path.strip_prefix("pci ") {
        args = format!("{args} at={at}");
    }
    if selftest {
        args = format!("{args} selftest");
    }
    let args = String::from(args.trim());
    // The firmware file, copied into memory of its own that the driver may only read: its
    // length, then its bytes (`role::FIRMWARE`). Made afresh for each start, so a driver that
    // wrote to it somehow would change nothing for the next.
    let firmware = match d.firmware {
        Some(bytes) => {
            let mem =
                Memory::create(8 + bytes.len() as u64).map_err(err("making firmware memory"))?;
            mem.write(0, &(bytes.len() as u64).to_le_bytes()).map_err(err("writing firmware"))?;
            mem.write(8, bytes).map_err(err("writing firmware"))?;
            Some(mem)
        }
        None => None,
    };
    if let Some(mem) = &firmware {
        grants.push((
            role::FIRMWARE,
            mem.0.raw(),
            rights::READ | rights::MAP | rights::INSPECT,
            false,
        ));
    }
    let spawned = process::spawn(&Spawn {
        name: &name,
        program: d.program,
        budget: d.manifest.budget,
        priority: PRIORITY,
        caps: &grants,
        log: true,
        args: &args,
        // Tied (note 0013): if the device manager ends, its drivers end first.
        tied: true,
        file_tree: &[],
    });
    spawned.map_err(|e| PlanError(format!("starting {name}: {e}")))
}
