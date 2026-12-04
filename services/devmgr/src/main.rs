// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The device manager (docs/design/0011-device-manager-and-drivers.md): finds the devices,
//! starts a driver for each, keeps the list of what is running, and hands clients the
//! endpoint of the driver for a device.
//!
//! It is started by the root program, which gives it the start-up archive and the device access
//! capabilities (note 0010, section 8). Its own endpoint (role 1000) is where clients call
//! `pbr.devices`; drivers report to a second endpoint it makes, with `pbr.driver.host`. The root
//! program supervises it (note 0018): it restarts the device manager if it ends, and keeps a copy
//! of every driver's DMA memory, through `pbr.supervisor` at role 5, until the next device
//! manager has switched the devices off. Its drivers are *tied* to it (note 0013), so they end
//! with it.

#![no_std]
#![no_main]

extern crate alloc;

mod drivers;
mod ecam;
mod phys;
mod supervise;
mod usb;

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use granite::Handle;
use granite::device::{DeviceMemory, Interrupts, IoPorts};
use granite::endpoint::{Endpoint, ReplyCap};
use granite::lock::Lock;
use granite::memory::Memory;
use granite::message::Incoming;
use granite::notification::Notification;
use granite::process::{Spawned, role};
use granite::sys::{kind, perm, rights};
use granite::thread;
use pbr_archive::Archive;
use pbr_devices::machine::Machine;
use pbr_devices::manifest::{AcpiId, Class, Legacy, Manifest, Target, choose};
use pbr_devices::pci;
use pbr_driver::{ConfigPage, Mmio, Service, serve};
use pbr_interfaces::pbr_acpi as acpi_if;
use pbr_interfaces::pbr_devices::{
    self as devices, DeviceClass, DeviceInfo, DeviceState, DevicesError,
};
use pbr_interfaces::pbr_devices_debug::{self as devices_debug, DebugError};
use pbr_interfaces::pbr_driver_host::{self as host, ChildClass, HostError};
use pbr_interfaces::pbr_supervisor as supervisor;
use pbr_platform::acpi;
use pbr_supervise::History;

granite::main!(main);

/// The role the root program gives the device manager's public endpoint.
const PUBLIC: u32 = role::OWN;
/// The role the root program gives the device manager its kernel log with `CONTROL` at, to be
/// passed on to the display driver only (note 0010, section 7).
const LOG_CONTROL: u32 = 1001;
/// The most devices listed to a client at once (what `pbr.devices.list` can carry).
const MAX_LISTED: usize = 16;
/// The most children one driver may list (an AHCI controller has at most 32 ports).
const MAX_CHILDREN: usize = 32;
/// The most clients watching the list.
const MAX_WATCHERS: usize = 16;
/// The longest path, product and serial number `pbr.devices` carries.
const MAX_PATH: usize = 64;

/// A device: one with a driver of its own, or a child its parent's driver serves (an AHCI
/// controller's disk, note 0030, section 4).
struct Entry {
    id: u32,
    name: String,
    class: Class,
    state: DeviceState,
    restarts: u32,
    /// The driver's endpoint, once it has said it is ready. For a child, the endpoint its
    /// parent's driver gave for it.
    service: Option<Handle>,
    /// The driver's process (none for a child, which lives in its parent's).
    process: Option<Spawned>,
    /// The device this one was found through, or 0.
    parent: u32,
    /// For a child, its place on its parent ("port 2"); empty otherwise.
    place: String,
    /// Where it is (`pbr.devices`' `path`).
    path: String,
    /// What it calls itself, and its serial number (children only, so far).
    product: String,
    serial: String,
    /// The driver declined the device (`pbr.driver.host.decline`): it isn't started again.
    declined: bool,
    /// What the driver was started with, kept for as long as the device exists: it keeps the
    /// interrupts and DMA memory alive, and a restarted driver is given the same ones.
    plan: Option<drivers::Plan>,
    /// Which driver (in the list `drivers::load` made) serves it.
    driver: usize,
    /// Where it is, for naming it (`00:03.0`, `com2`).
    label: String,
    /// When it crashed before.
    history: History,
    /// When (milliseconds on the clock) the next start is due, while it is waiting.
    due: Option<u64>,
    /// When the driver was last started (milliseconds on the clock).
    started_at: u64,
    /// For a USB interface: what the device manager knows of it on its host driver.
    usb: Option<usb::UsbPart>,
    /// For a USB host driver: whether it is being watched for changes since it was last ready,
    /// and, after a restart, until when (milliseconds) its interfaces from before may be found
    /// again.
    watched: bool,
    lost_until: Option<u64>,
}

struct Registry {
    devices: Vec<Entry>,
    /// The next id to give: ids are never reused while this device manager runs.
    next_id: u32,
    /// The next id to give a USB interface, from a range of their own ([`FIRST_USB_ID`]).
    next_usb_id: u32,
    /// Who to signal when the list changes, by the badge of the client's capability (0 for
    /// clients that can't be told apart, which are each kept), and the bits to signal.
    watchers: Vec<(u64, Notification, u64)>,
    /// For each driver, by its index in the list `drivers::load` made, the class of child its
    /// manifest allows (`children`), if any: `child` refuses every other.
    children: Vec<Option<Class>>,
}

impl Registry {
    /// A fresh id.
    fn new_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// A fresh id for a USB interface.
    fn new_usb_id(&mut self) -> u32 {
        let id = self.next_usb_id;
        self.next_usb_id += 1;
        id
    }

    /// Tells every watcher the list has changed. A watcher whose notification has gone is
    /// forgotten.
    fn changed(&mut self) {
        self.watchers.retain(|(_, n, bits)| n.signal(*bits).is_ok());
    }

    /// The children of device `parent` that its own process serves (an AHCI controller's
    /// disks). A USB host driver's interfaces have processes of their own, and aren't these.
    fn children_of(&mut self, parent: u32) -> impl Iterator<Item = &mut Entry> {
        self.devices
            .iter_mut()
            .filter(move |e| e.parent == parent && parent != 0 && e.usb.is_none())
    }
}

static REGISTRY: Lock<Registry> = Lock::new(Registry {
    devices: Vec::new(),
    next_id: 1,
    next_usb_id: FIRST_USB_ID,
    watchers: Vec::new(),
    children: Vec::new(),
});

/// USB interfaces are numbered from here. They are found by the supervising thread while the
/// AHCI controllers' disks are being listed by the drivers' thread, so in one numbering the two
/// would interleave differently each time; and until stage 6 the storage service finds its disks
/// again after a device manager restart by their numbers (note 0029, section 7, changes).
const FIRST_USB_ID: u32 = 1 << 16;

/// How many PCI functions this instance switched off at start, and when it had finished
/// (nanoseconds on the kernel's clock), for `pbr.devices.debug.quieted`.
static QUIETED: Lock<(u32, u64)> = Lock::new((0, 0));

fn main(mut start: granite::Start) -> i32 {
    match run(&mut start) {
        Ok(()) => 0,
        Err(why) => {
            granite::println!("devmgr: {why}");
            1
        }
    }
}

fn take(start: &mut granite::Start, r: u32, what: &str) -> Result<Handle, String> {
    start.take(r).ok_or_else(|| alloc::format!("started without {what}"))
}

fn run(start: &mut granite::Start) -> Result<(), String> {
    let selftest = start.args().split_whitespace().any(|w| w == "selftest");
    // `logscreen`: the screen stays the kernel log's (see the root program).
    let log_screen = start.args().split_whitespace().any(|w| w == "logscreen");
    let archive_mem = Memory(take(start, role::ARCHIVE, "the start-up archive")?);
    let memory = DeviceMemory(take(start, role::DEVICE_MEMORY, "device memory")?);
    let machine_mem = Memory(take(start, role::MACHINE, "the machine description")?);
    let pool = start.take(role::MSI_POOL).map(Interrupts);
    let io_ports = start.take(role::IO_PORTS).map(IoPorts);
    let lines = start.take(role::INTERRUPTS).map(Interrupts);
    let public = Endpoint(take(start, PUBLIC, "an endpoint to serve")?);
    let log_control = start.take(LOG_CONTROL);
    // Its supervisor (the root program), which keeps copies of DMA memory for it.
    let keeper = start.take(role::PARENT).map(|h| {
        let mut c = supervisor::Client::new(Endpoint(h));
        c.set_timeout_ms(10_000);
        c
    });

    let mapping =
        archive_mem.map(perm::READ).map_err(|e| alloc::format!("can't map the archive: {e}"))?;
    // SAFETY: the mapping is readable for its whole length and nothing writes to it.
    let bytes = unsafe { core::slice::from_raw_parts(mapping.as_ptr(), mapping.len() as usize) };
    let archive =
        Archive::parse(bytes).map_err(|e| alloc::format!("the archive is damaged: {e}"))?;
    let drivers = drivers::load(&archive);
    let manifests: Vec<Manifest> = drivers.iter().map(|d| d.manifest.clone()).collect();
    REGISTRY.lock().children = manifests.iter().map(|m| m.children).collect();
    granite::println!("devmgr: {} drivers known.", drivers.len());

    let mut page =
        alloc::vec![0u8; machine_mem.size().map_err(|e| alloc::format!("{e}"))?.min(4096) as usize];
    machine_mem
        .read(0, &mut page)
        .map_err(|e| alloc::format!("can't read the machine description: {e}"))?;
    let machine = Machine::decode(&page, pbr_devices::machine::FRAMEBUFFER_RECORD)
        .map_err(|e| alloc::format!("the machine description is wrong: {e:?}"))?;
    granite::println!(
        "devmgr: machine: ACPI root {:#x}, {} interrupts, {} framebuffers.",
        machine.rsdp,
        machine.interrupts,
        machine.framebuffers
    );

    // Drivers report here.
    let host_ep = Endpoint::create().map_err(|e| alloc::format!("{e}"))?;

    // PCI Express. First every function a driver is chosen for is found and switched off,
    // before any driver starts (note 0018, section 4): if an earlier device manager died, its
    // devices might still be doing DMA into memory the supervisor is keeping for them. Only then
    // is that memory released. (Functions no driver is chosen for were never given to anyone,
    // and are left alone: one of them may be the display the kernel's own console is on.)
    // The ACPI service: for routing the interrupt pins of PCI functions without MSI, and for
    // the devices its tables describe (below).
    let acpi = keeper.as_ref().and_then(acpi_client);
    let reader = phys::PhysReader::new(&memory);
    let mut regions = Vec::new();
    if machine.rsdp != 0
        && let Some(t) = acpi::find_table(&reader, machine.rsdp, b"MCFG")
    {
        acpi::mcfg(&reader, t, |r| regions.push(r));
    }
    if regions.is_empty() {
        granite::println!("devmgr: no PCI Express configuration space (no MCFG table).");
    }
    let mut found = Vec::new();
    // The memory (BARs) of every PCI device that has a display driver: (base, size).
    let mut display_memory: Vec<(u64, u64)> = Vec::new();
    // Every memory BAR of every function, so that a BAR smaller than a page is given its page
    // only if nothing else is in it (`Bar::pages`).
    let mut all_bars: Vec<(u64, u64)> = Vec::new();
    for region in regions.into_iter().filter(|r| r.segment == 0) {
        let segment = region.segment;
        let mut ecam = ecam::Ecam::new(&memory, region);
        let scan = pci::scan(&mut ecam, region.start_bus, region.end_bus);
        for p in &scan.problems {
            let a = p.addr;
            granite::println!(
                "devmgr: {:02x}:{:02x}.{}: {:?}",
                a.bus,
                a.device,
                a.function,
                p.kind
            );
        }
        all_bars.extend(
            scan.functions
                .iter()
                .flat_map(|f| f.bars.iter())
                .filter(|b| b.kind != pci::BarKind::Io)
                .map(|b| (b.base, b.size)),
        );
        for f in scan.functions {
            if f.class == 6 {
                continue; // bridges are followed by the scan, and need no driver
            }
            let a = f.addr;
            let target = Target::Pci {
                vendor: f.vendor,
                device: f.device,
                class: f.class,
                subclass: f.subclass,
                prog_if: f.prog_if,
            };
            let label = alloc::format!(
                "{:02x}:{:02x}.{} {:04x}:{:04x} (class {:02x}{:02x})",
                a.bus,
                a.device,
                a.function,
                f.vendor,
                f.device,
                f.class,
                f.subclass
            );
            let Some(i) = choose(&manifests, &target) else {
                granite::println!("devmgr: {label}: no driver.");
                continue;
            };
            granite::println!("devmgr: {label}: {}.", drivers[i].name);
            if manifests[i].class == Class::Display {
                // Remembered for the firmware's screen, below.
                display_memory.extend(f.bars.iter().map(|b| (b.base, b.size)));
            }
            let Some(config) = ecam.function(a) else {
                granite::println!("devmgr: {label}: can't get its configuration space.");
                continue;
            };
            // The device manager's own mapping of the function's configuration space, made once
            // and kept with the device (`drivers::PciPart`).
            let page = match config.map(0, 4096, perm::READ_WRITE) {
                Ok(m) => ConfigPage(Mmio::new(m)),
                Err(e) => {
                    granite::println!("devmgr: {label}: can't map its configuration space: {e}");
                    continue;
                }
            };
            let mut page = page;
            // A USB controller is taken from the firmware before it is switched off (note 0029,
            // section 2), whether or not its driver is ever started.
            if (f.class, f.subclass, f.prog_if) == pbr_devices::handover::EHCI_CLASS {
                take_from_firmware(&f, &mut page, &memory, &label);
            }
            pci::quiet(&mut page);
            found.push((segment, f, i, config, page));
        }
    }
    *QUIETED.lock() = (found.len() as u32, granite::time::now());
    if let Some(s) = &keeper {
        match s.release_kept() {
            Ok(()) => granite::println!(
                "devmgr: {} devices switched off; what an earlier device manager left is released.",
                found.len()
            ),
            Err(e) => granite::println!("devmgr: can't release what was kept: {e}"),
        }
    }
    // A function without MSI or MSI-X raises its interrupt on a wired line, which the
    // firmware's `_PRT` says (note 0027, section 2); its pin is in configuration space. Every
    // pin is routed before any driver starts: asking the ACPI service takes a while (it runs
    // AML), and drivers started meanwhile would wait for their `ready` to be answered, which
    // happens only once every device is started.
    let mut found: Vec<_> = found
        .into_iter()
        .map(|(segment, f, i, config, mut page)| {
            let msi = f.capabilities.iter().any(|c| c.id == 5 || c.id == 0x11);
            let wired = if drivers[i].manifest.irqs > 0 && !msi {
                let pin = (pbr_devices::pci::Config::read(&mut page, 0x3C) >> 8 & 0xFF) as u8;
                route(acpi.as_ref(), segment, f.addr, pin)
            } else {
                None
            };
            (segment, f, i, config, page, wired)
        })
        .collect();
    for (segment, f, i, config, page, wired) in found.drain(..) {
        let d = &drivers[i];
        let a = f.addr;
        let id = REGISTRY.lock().new_id();
        let plan = drivers::plan(
            &f,
            &all_bars,
            config,
            page,
            &d.manifest,
            &memory,
            pool.as_ref(),
            keeper.as_ref(),
            log_control.as_ref(),
            wired.as_ref().and_then(|w| lines.as_ref().map(|l| (l, *w))),
        )
        .map_err(|e| e.0);
        let label = alloc::format!("{:02x}:{:02x}.{}", a.bus, a.device, a.function);
        let path = alloc::format!("pci {segment:04x}:{label}");
        add(d, i, label, path, plan, &host_ep, id, selftest);
    }

    // The devices the firmware's ACPI tables describe (note 0028, section 7): the ACPI service
    // lists them, and a driver whose manifest matches one of a device's IDs is started for it.
    // Without the service, only what needs no AML is found: PCI devices with MSI.
    match acpi.as_ref().map(acpi_devices) {
        Some(Ok(listed)) => {
            if let (Some(io), Some(lines)) = (&io_ports, &lines) {
                for d in &listed {
                    acpi_device(d, &listed, &drivers, &manifests, io, lines, &host_ep, selftest);
                }
            }
        }
        Some(Err(e)) => granite::println!(
            "devmgr: the ACPI service can't be asked ({e}): only PCI devices with MSI are found."
        ),
        None => granite::println!("devmgr: no ACPI service: only PCI devices with MSI are found."),
    }
    // The firmware's screen. One is served; more would need a way to pick between them. If
    // it is drawn by a PCI device that has a display driver of its own, that driver has it:
    // one device never gets two drivers (note 0020, section 5).
    let owned = |s: &pbr_devices::machine::Screen| {
        display_memory.iter().any(|&(base, size)| s.inside(base, size))
    };
    if let Some(screen) = machine.screens.first() {
        if log_screen {
            granite::println!("devmgr: framebuffer: left to the kernel's log (logscreen).");
        } else if owned(screen) {
            granite::println!(
                "devmgr: framebuffer: the firmware's screen belongs to a device with its own \
                 display driver."
            );
        } else if let Some(i) = choose(&manifests, &Target::Legacy(Legacy::Framebuffer)) {
            let id = REGISTRY.lock().new_id();
            granite::println!(
                "devmgr: framebuffer ({}x{}): {}.",
                screen.width,
                screen.height,
                drivers[i].name
            );
            let plan =
                drivers::plan_framebuffer(screen, &memory, log_control.as_ref()).map_err(|e| e.0);
            let path = String::from("framebuffer 0");
            add(&drivers[i], i, String::from("fb0"), path, plan, &host_ep, id, selftest);
        } else {
            granite::println!("devmgr: framebuffer: no driver.");
        }
    }

    // Serve drivers on one thread and clients on another; this one watches the drivers.
    let host_ep = Arc::new(host_ep);
    let for_host = host_ep.clone();
    thread::spawn(move || serve(&for_host, host::REQUEST_BUFFER, &mut Host))
        .map_err(|e| alloc::format!("can't start a thread: {e}"))?;
    thread::spawn(move || serve(&public, devices::REQUEST_BUFFER, &mut Public { selftest }))
        .map_err(|e| alloc::format!("can't start a thread: {e}"))?;
    granite::println!("devmgr: ready.");
    supervise::run(&drivers, &host_ep, selftest)
}

/// Starts a driver for a device whose plan is `plan`, and lists the device.
#[allow(clippy::too_many_arguments)]
fn add(
    d: &drivers::Driver<'_>,
    driver: usize,
    label: String,
    path: String,
    plan: Result<drivers::Plan, String>,
    host_ep: &Endpoint,
    id: u32,
    selftest: bool,
) {
    let mut history = History::new();
    history.started(supervise::now_ms());
    let started = plan.and_then(|plan| {
        drivers::start(d, &plan, host_ep, id, &label, &path, selftest)
            .map(|s| (s, plan))
            .map_err(|e| e.0)
    });
    let (state, process, plan) = match started {
        Ok((s, p)) => (DeviceState::Starting, Some(s), Some(p)),
        Err(why) => {
            granite::println!("devmgr: {label}: {why}");
            (DeviceState::Disabled, None, None)
        }
    };
    let mut g = REGISTRY.lock();
    g.devices.push(Entry {
        id,
        name: d.name.clone(),
        class: d.manifest.class,
        state,
        restarts: 0,
        service: None,
        process,
        parent: 0,
        place: String::new(),
        path: clip(path, MAX_PATH),
        product: String::new(),
        serial: String::new(),
        declined: false,
        plan,
        driver,
        label,
        history,
        due: None,
        started_at: supervise::now_ms(),
        usb: None,
        watched: false,
        lost_until: None,
    });
    g.changed();
}

/// `s`, cut to at most `max` bytes at a character boundary.
fn clip(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

/// The ACPI service, found through the supervisor.
fn acpi_client(keeper: &supervisor::Client) -> Option<acpi_if::Client> {
    match keeper.lookup("acpi") {
        Ok(ep) => {
            let mut c = acpi_if::Client::new(Endpoint(ep));
            c.set_timeout_ms(30_000);
            Some(c)
        }
        Err(e) => {
            granite::println!("devmgr: the ACPI service can't be found ({e}).");
            None
        }
    }
}

/// Where the firmware routes PCI function `a`'s interrupt pin `pin` (1 to 4, INTA to INTD).
fn route(
    acpi: Option<&acpi_if::Client>,
    segment: u16,
    a: pci::Address,
    pin: u8,
) -> Option<drivers::Wired> {
    let label = alloc::format!("{:02x}:{:02x}.{}", a.bus, a.device, a.function);
    if !(1..=4).contains(&pin) {
        granite::println!("devmgr: {label}: no MSI and no interrupt pin.");
        return None;
    }
    let Some(acpi) = acpi else {
        granite::println!("devmgr: {label}: no MSI, and no ACPI service to route its pin.");
        return None;
    };
    match acpi.route(segment, a.bus, a.device, pin) {
        Ok(l) => {
            granite::println!(
                "devmgr: {label}: INT{} is line {} ({}, active {}).",
                char::from(b'A' + pin - 1),
                l.number,
                if l.level { "level" } else { "edge" },
                if l.active_low { "low" } else { "high" }
            );
            Some(drivers::Wired { number: l.number, level: l.level, active_low: l.active_low })
        }
        Err(e) => {
            granite::println!("devmgr: {label}: its pin can't be routed ({e}).");
            None
        }
    }
}

/// Takes EHCI controller `f` from the firmware (note 0029, section 2), reading its `HCCPARAMS`
/// through a mapping of its registers' page made for the purpose.
fn take_from_firmware(
    f: &pci::Function,
    page: &mut ConfigPage,
    memory: &DeviceMemory,
    label: &str,
) {
    use pbr_devices::handover::{self, Handover};
    use pbr_devices::regs::Registers;
    // Memory decoding off: the firmware isn't using it either.
    if pbr_devices::pci::Config::read(page, 4) & 2 == 0 {
        return;
    }
    let Some(bar) = f.bars.iter().find(|b| b.index == 0 && b.kind != pci::BarKind::Io) else {
        return;
    };
    let base = bar.base & !0xFFF;
    let at = (bar.base & 0xFFF) as usize;
    let hcc = memory
        .slice(base, 4096, rights::READ | rights::MAP)
        .and_then(|m| m.map(0, 4096, perm::READ))
        .map(|m| Mmio::new(m).read32(at + pbr_usb_regs::HCCPARAMS));
    let hcc = match hcc {
        Ok(v) => v,
        Err(e) => {
            granite::println!("devmgr: {label}: can't read its registers to take it ({e}).");
            return;
        }
    };
    match handover::ehci(page, hcc, |ms| granite::time::sleep_ms(u64::from(ms))) {
        Handover::NoCapability => {}
        Handover::Taken => granite::println!("devmgr: {label}: taken from the firmware."),
        Handover::Late => granite::println!(
            "devmgr: {label}: the firmware didn't let go in a second; taken anyway."
        ),
    }
}

/// EHCI's register holding `EECP` (`pbr-usb` has the rest; the device manager needs this one).
mod pbr_usb_regs {
    pub const HCCPARAMS: usize = 0x08;
}

/// Every device the ACPI service lists.
fn acpi_devices(c: &acpi_if::Client) -> Result<Vec<acpi_if::Device>, String> {
    let mut out = Vec::new();
    let mut first = 0;
    loop {
        let r = c.devices(first).map_err(|e| alloc::format!("{e}"))?;
        out.extend(r.devices);
        match r.next {
            Some(n) if n > first && out.len() < 1024 => first = n,
            _ => return Ok(out),
        }
    }
}

/// IDs the PS/2 controller's mouse port goes by: it has its own namespace device, but the
/// keyboard port's driver serves both, so it is given that device's line too.
const MOUSE_PORTS: [&str; 2] = ["PNP0F13", "PNP0F03"];

/// Finds a driver for a device the ACPI service listed, by its `_HID` and then its `_CID`s,
/// and starts it.
#[allow(clippy::too_many_arguments)]
fn acpi_device(
    d: &acpi_if::Device,
    all: &[acpi_if::Device],
    drivers: &[drivers::Driver<'_>],
    manifests: &[Manifest],
    io: &IoPorts,
    lines: &Interrupts,
    host_ep: &Endpoint,
    selftest: bool,
) {
    let ids = || core::iter::once(&d.hid).chain(d.compatible.iter());
    let Some(i) = ids()
        .filter_map(|id| AcpiId::parse(id))
        .find_map(|id| choose(manifests, &Target::Acpi(id)))
    else {
        return;
    };
    // The label: the device's own name in the namespace, as `com2` for `\_SB.PCI0.SF8.COM2`.
    let label = d.path.rsplit('.').next().unwrap_or(&d.path).to_ascii_lowercase();
    let mut spec = drivers::LegacySpec {
        ranges: d.ports.iter().map(|p| (u64::from(p.first), u64::from(p.count))).collect(),
        irqs: d.lines.iter().map(|l| u64::from(l.number)).collect(),
    };
    if ids().any(|id| id == "PNP0303") {
        let mouse = all.iter().find(|m| {
            core::iter::once(&m.hid)
                .chain(m.compatible.iter())
                .any(|id| MOUSE_PORTS.contains(&id.as_str()))
        });
        spec.irqs
            .extend(mouse.into_iter().flat_map(|m| m.lines.iter().map(|l| u64::from(l.number))));
    }
    match drivers::plan_legacy(&spec, io, lines) {
        Err(drivers::LegacyError::KernelsPorts) => {
            granite::println!("devmgr: {label} ({}): the kernel's console.", d.path);
        }
        plan => {
            granite::println!("devmgr: {label} ({}, {}): {}.", d.path, d.hid, drivers[i].name);
            let id = REGISTRY.lock().new_id();
            let plan = plan.map_err(|e| match e {
                drivers::LegacyError::Other(e) => e.0,
                drivers::LegacyError::KernelsPorts => String::from("the kernel's ports"),
            });
            let path = alloc::format!("acpi {}", d.path);
            add(&drivers[i], i, label, path, plan, host_ep, id, selftest);
        }
    }
}

/// Reports a failed answer (the caller may have gone).
fn answered(r: granite::Result<()>) {
    if let Err(e) = r
        && e != granite::Error::PeerGone
    {
        granite::println!("devmgr: answer failed: {e}");
    }
}

/// What clients call: `pbr.devices` (and, in self-test runs, `pbr.devices.debug`).
struct Public {
    selftest: bool,
}

impl Service for Public {
    fn call(&mut self, msg: Incoming, buffer: &[u8], reply: ReplyCap) {
        // Both interfaces are version 1, so the debug one is told apart by its operation
        // numbers; `devices::dispatch` would answer them as unknown.
        let debug = msg.label >> 16 == u32::from(devices_debug::VERSION)
            && matches!(
                (msg.label & 0xFFFF) as u16,
                devices_debug::stop::OP | devices_debug::forgive::OP | devices_debug::quieted::OP
            );
        if self.selftest && debug {
            if let Some((_, reply)) = devices_debug::dispatch(self, msg, buffer, reply) {
                granite::interface::unknown(reply);
            }
        } else if let Some((_, reply)) = devices::dispatch(self, msg, buffer, reply) {
            granite::interface::unknown(reply);
        }
    }
    fn signal(&mut self, _bits: u64) {}
}

impl devices::Server for Public {
    fn list(&mut self, first: u32, reply: devices::list::Reply) {
        let (infos, next) = {
            let g = REGISTRY.lock();
            let mut all: Vec<&Entry> = g.devices.iter().filter(|e| e.id >= first).collect();
            all.sort_by_key(|e| e.id);
            let next = all.get(MAX_LISTED).map(|e| e.id);
            let infos: Vec<DeviceInfo> = all.iter().take(MAX_LISTED).map(|e| info(e)).collect();
            (infos, next)
        };
        answered(reply.ok(&infos, next));
    }

    fn open(&mut self, id: u32, reply: devices::open::Reply) {
        let result = {
            let g = REGISTRY.lock();
            let find = |id: u32| g.devices.iter().find(|e| e.id == id);
            match find(id) {
                None => Err(DevicesError::NoSuchDevice),
                Some(e) if e.state == DeviceState::Disabled => Err(DevicesError::Disabled),
                // A controller's driver is the device manager's to talk to; its children are
                // what clients open.
                Some(e) if matches!(e.class, Class::Controller | Class::UsbHost) => {
                    Err(DevicesError::NotAllowed)
                }
                Some(e) if e.declined => Err(DevicesError::NoSuchDevice),
                Some(e) => {
                    // The process serving it: its own (a USB interface's class driver has its
                    // own), or for an AHCI controller's disk its parent's. One that has ended
                    // but hasn't been noticed yet is not ready either.
                    let owner =
                        if e.parent == 0 || e.usb.is_some() { Some(e) } else { find(e.parent) };
                    let alive =
                        owner.and_then(|o| o.process.as_ref()).is_some_and(supervise::alive);
                    match (&e.service, e.state) {
                        (Some(h), DeviceState::Running) if alive => h
                            .duplicate(rights::SEND | rights::TRANSFER | rights::DUPLICATE)
                            .map_err(|err| {
                                granite::println!(
                                    "devmgr: {}: its endpoint can't be copied: {err}",
                                    e.name
                                );
                                DevicesError::NotReady
                            }),
                        _ => Err(DevicesError::NotReady),
                    }
                }
            }
        };
        answered(match result {
            Ok(h) => reply.ok(h),
            Err(e) => reply.err(e),
        });
    }

    fn watch(&mut self, note: Notification, bits: u64, reply: devices::watch::Reply) {
        let badge = reply.badge();
        {
            let mut g = REGISTRY.lock();
            if badge != 0 {
                g.watchers.retain(|(b, _, _)| *b != badge);
            }
            if g.watchers.len() >= MAX_WATCHERS {
                g.watchers.remove(0);
            }
            g.watchers.push((badge, note, bits));
        }
        answered(reply.ok());
    }
}

/// What `pbr.devices` says about a device.
fn info(e: &Entry) -> DeviceInfo {
    DeviceInfo {
        id: e.id,
        kind: if e.declined { DeviceClass::None } else { drivers::device_class(e.class) },
        state: if e.declined { DeviceState::Unclaimed } else { e.state },
        name: e.name.clone(),
        restarts: e.restarts,
        parent: e.parent,
        path: e.path.clone(),
        product: e.product.clone(),
        serial: e.serial.clone(),
    }
}

impl devices_debug::Server for Public {
    fn quieted(&mut self, reply: devices_debug::quieted::Reply) {
        let (functions, at) = *QUIETED.lock();
        answered(reply.ok(functions, at));
    }

    fn stop(&mut self, id: u32, reply: devices_debug::stop::Reply) {
        let ok = {
            let g = REGISTRY.lock();
            g.devices
                .iter()
                .find(|e| e.id == id)
                .and_then(|e| e.process.as_ref())
                .is_some_and(|p| p.process.stop(9).is_ok())
        };
        answered(if ok { reply.ok() } else { reply.err(DebugError::NoSuchDevice) });
    }

    fn forgive(&mut self, id: u32, reply: devices_debug::forgive::Reply) {
        let ok = {
            let mut g = REGISTRY.lock();
            g.devices.iter_mut().find(|e| e.id == id).map(|e| e.history.forgive()).is_some()
        };
        answered(if ok { reply.ok() } else { reply.err(DebugError::NoSuchDevice) });
    }
}

/// What drivers call: `pbr.driver.host`. The caller is known by the badge on its endpoint.
struct Host;

impl Service for Host {
    fn call(&mut self, msg: Incoming, buffer: &[u8], reply: ReplyCap) {
        if let Some((_, reply)) = host::dispatch(self, msg, buffer, reply) {
            granite::interface::unknown(reply);
        }
    }
    fn signal(&mut self, _bits: u64) {}
}

impl host::Server for Host {
    fn ready(&mut self, service: Handle, reply: host::ready::Reply) {
        let id = reply.badge() as u32;
        // What arrives must be an endpoint that can be sent to.
        let sound = granite::interface::check_kind(&service, kind::ENDPOINT, true).is_ok();
        let result = {
            let mut g = REGISTRY.lock();
            let r = match g.devices.iter_mut().find(|e| e.id == id) {
                Some(e)
                    if sound
                        && !e.declined
                        && matches!(e.state, DeviceState::Starting | DeviceState::Restarting) =>
                {
                    e.service = Some(service);
                    e.state = DeviceState::Running;
                    granite::println!(
                        "devmgr: {} is running ({} ms after it started).",
                        e.name,
                        supervise::now_ms().saturating_sub(e.started_at)
                    );
                    Ok(())
                }
                _ => Err(HostError::BadState),
            };
            if r.is_ok() {
                // Its children are running with it. One it had before a restart and didn't
                // list again has gone (a disk taken out while the driver was down).
                for c in g.children_of(id) {
                    if c.service.is_some() {
                        c.state = DeviceState::Running;
                    }
                }
                // (A USB host driver's interfaces are its class drivers', not its own.)
                g.devices.retain(|e| e.parent != id || e.service.is_some() || e.usb.is_some());
                g.changed();
            }
            r
        };
        answered(match result {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn child(
        &mut self,
        class: ChildClass,
        place: String,
        product: String,
        serial: String,
        service: Handle,
        reply: host::child::Reply,
    ) {
        let parent = reply.badge() as u32;
        let class = match class {
            ChildClass::Block => Some(Class::Block),
            ChildClass::Input => Some(Class::Input),
            ChildClass::Serial => Some(Class::Serial),
            ChildClass::Display => Some(Class::Display),
            _ => None,
        };
        let sound = granite::interface::check_kind(&service, kind::ENDPOINT, true).is_ok();
        let result = match class {
            Some(class) if sound && !place.is_empty() => {
                child(parent, class, place, product, serial, service)
            }
            _ => Err(HostError::BadArgument),
        };
        answered(match result {
            Ok(id) => reply.ok(id),
            Err(e) => reply.err(e),
        });
    }

    fn reconnect(&mut self, reply: host::reconnect::Reply) {
        // Answered later, by the supervising thread, once the interface is found again (or
        // isn't): it is the one that talks to host drivers (`usb::poll`).
        let id = reply.badge() as u32;
        let mut g = REGISTRY.lock();
        match g.devices.iter_mut().find(|e| e.id == id).and_then(|e| e.usb.as_mut()) {
            Some(u) => {
                u.waiting = Some(reply);
                drop(g);
                supervise::wake_up();
            }
            None => {
                drop(g);
                answered(reply.err(HostError::Gone));
            }
        }
    }

    fn decline(&mut self, reason: String, reply: host::decline::Reply) {
        let id = reply.badge() as u32;
        let result = {
            let mut g = REGISTRY.lock();
            // A driver of its own: a device without a parent, or a USB interface (whose class
            // driver is its own process). An AHCI disk can't decline; its controller's driver
            // serves it.
            let own = |e: &Entry| e.parent == 0 || e.usb.is_some();
            let r = match g.devices.iter_mut().find(|e| e.id == id && own(e)) {
                Some(e) if matches!(e.state, DeviceState::Starting | DeviceState::Restarting) => {
                    granite::println!("devmgr: {} declined {}: {reason}", e.name, e.path);
                    e.declined = true;
                    Ok(())
                }
                _ => Err(HostError::BadState),
            };
            if r.is_ok() {
                g.devices.retain(|e| e.parent != id);
                g.changed();
            }
            r
        };
        answered(match result {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }
}

/// Lists a device that driver `parent` serves itself (note 0030, section 4). A child it had
/// before a restart, at the same place with the same serial number, keeps its id.
fn child(
    parent: u32,
    class: Class,
    place: String,
    product: String,
    serial: String,
    service: Handle,
) -> Result<u32, HostError> {
    let mut g = REGISTRY.lock();
    let Some(p) = g.devices.iter().find(|e| e.id == parent && e.parent == 0) else {
        return Err(HostError::BadState);
    };
    if p.declined || !matches!(p.state, DeviceState::Starting | DeviceState::Restarting) {
        return Err(HostError::BadState);
    }
    // Only the class its manifest names: otherwise any driver could list, say, an input child,
    // and the input service would take its keys as typed (M7's review, note 0030's Changes).
    if g.children.get(p.driver).copied().flatten() != Some(class) {
        granite::println!("devmgr: {} may not list a {class:?} device; refused.", p.name);
        return Err(HostError::NotAllowed);
    }
    let (name, path, driver) = (p.name.clone(), alloc::format!("{} {place}", p.path), p.driver);
    let (state, restarts) = (p.state, p.restarts);
    // Listed already since this start: a place given twice.
    if g.devices.iter().any(|e| e.parent == parent && e.place == place && e.service.is_some()) {
        return Err(HostError::TooMany);
    }
    if let Some(old) = g
        .children_of(parent)
        .find(|e| e.service.is_none() && e.place == place && e.serial == serial)
    {
        old.service = Some(service);
        old.product = clip(product, MAX_PATH);
        old.restarts = restarts;
        return Ok(old.id);
    }
    if g.devices.iter().filter(|e| e.parent == parent).count() >= MAX_CHILDREN {
        return Err(HostError::TooMany);
    }
    let id = g.new_id();
    g.devices.push(Entry {
        id,
        name,
        class,
        state,
        restarts,
        service: Some(service),
        process: None,
        parent,
        place,
        path: clip(path, MAX_PATH),
        product: clip(product, MAX_PATH),
        serial: clip(serial, MAX_PATH),
        declined: false,
        plan: None,
        driver,
        label: String::new(),
        history: History::new(),
        due: None,
        started_at: supervise::now_ms(),
        usb: None,
        watched: false,
        lost_until: None,
    });
    g.changed();
    Ok(id)
}
