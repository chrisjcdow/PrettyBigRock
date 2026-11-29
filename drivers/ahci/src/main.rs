// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The AHCI (SATA) disk driver (docs/design/0030-usb-devices-and-disks.md, section 4): serves
//! `pbr.block` for every disk on one AHCI controller, over `pbr-ahci`.
//!
//! One driver serves all of a controller's disks, since they share its registers. Each disk is
//! listed with the device manager as a *child* of the controller (`pbr.driver.host.child`), so
//! that it is opened and recognised on its own; its requests arrive on this driver's one
//! endpoint under a badge naming the disk. Requests are taken one at a time, which keeps the
//! controller's state simple and is plenty for M7.
//!
//! Like `virtio-blk` it starts the controller from reset every time, so a restart by the device
//! manager (note 0012) begins from a known state; the device manager pairs the restarted
//! driver's disks with their old ids by port and serial number.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;
use granite::endpoint::{Endpoint, ReplyCap};
use granite::message::Incoming;
use granite::notification::Notification;
use granite::sys::rights;
use granite::time;
use pbr_ahci::{Clock, Controller, Error};
use pbr_devices::msi;
use pbr_devices::pci::{self, command};
use pbr_devices::regs::Registers;
use pbr_driver::{CLIENT_BADGE, Device, Dma, Mmio, Service, serve};
use pbr_interfaces::pbr_block::{self as block, BlockError, BlockInfo};
use pbr_interfaces::pbr_driver_host::{self as host, ChildClass};

granite::main!(main);

/// The BAR AHCI's registers are in (the "ABAR").
const ABAR: usize = 5;
/// The configuration-space register holding BAR 5's address.
const BAR5_REGISTER: u16 = 0x24;
/// Badges of the disks' capabilities: disk *i* is this plus *i*. (The controller's own, which
/// only the device manager holds, is `CLIENT_BADGE`.)
const DISK_BADGE: u64 = 0x100;
/// How long to wait for an interrupt before looking at the controller anyway, so that a lost
/// interrupt can't hang a request.
const POLL_MS: u64 = 10;

fn main(mut start: granite::Start) -> i32 {
    let device = match Device::from_start(&mut start) {
        Ok(d) => d,
        Err(e) => {
            granite::println!("ahci: {e}");
            return 1;
        }
    };
    match run(device) {
        Ok(never) => match never {},
        Err(why) => {
            granite::println!("ahci: {why}");
            1
        }
    }
}

/// The controller's registers: a window into the page the device manager gave. A controller's
/// registers may be smaller than a page (Intel's are 2 KiB), and the device manager then gives
/// the whole page they sit in, if nothing else is in it; where they start in it comes from the
/// BAR's address.
struct Window {
    page: Mmio,
    at: usize,
}

impl Registers for Window {
    fn len(&self) -> usize {
        self.page.len() - self.at
    }
    fn read8(&self, o: usize) -> u8 {
        self.page.read8(self.at + o)
    }
    fn read16(&self, o: usize) -> u16 {
        self.page.read16(self.at + o)
    }
    fn read32(&self, o: usize) -> u32 {
        // (`o` is within `len()`: the `Mmio` checks the sum against the page.)
        self.page.read32(self.at + o)
    }
    fn read64(&self, o: usize) -> u64 {
        self.page.read64(self.at + o)
    }
    fn write8(&self, o: usize, v: u8) {
        self.page.write8(self.at + o, v)
    }
    fn write16(&self, o: usize, v: u16) {
        self.page.write16(self.at + o, v)
    }
    fn write32(&self, o: usize, v: u32) {
        self.page.write32(self.at + o, v)
    }
    fn write64(&self, o: usize, v: u64) {
        self.page.write64(self.at + o, v)
    }
}

/// Waiting: until the controller's interrupt, or the time given.
struct Waiter {
    note: Notification,
    dev: Device,
}

impl Clock for Waiter {
    fn now_ms(&mut self) -> u64 {
        time::now() / 1_000_000
    }
    fn wait(&mut self, ms: u64) {
        let _ = self.note.wait(time::after_ms(ms.min(POLL_MS)));
        self.dev.acknowledge(0);
    }
}

fn run(mut dev: Device) -> Result<core::convert::Infallible, &'static str> {
    let mut cfg = dev.config.take().ok_or("no configuration space")?;
    let host_ep = dev.host.take().ok_or("no endpoint to the device manager")?;
    let dma = dev.dma.take().ok_or("no DMA memory")?;
    let bus = dma.bus();

    // Respond to memory accesses, do DMA, and use a message rather than the older lines.
    pci::update_command(&mut cfg, command::MEMORY | command::BUS_MASTER | command::INTX_DISABLE, 0);
    let (caps, sound) = pci::capabilities(&mut cfg);
    if !sound {
        return Err("the capability list is damaged");
    }
    let interrupts = match (msi::info(&mut cfg, &caps), dev.irqs.first()) {
        (Some(info), Some(irq)) => {
            msi::enable(&mut cfg, &info, irq.message).map_err(|_| "MSI can't reach the kernel")?;
            true
        }
        // No MSI (or no interrupt given): the controller is polled, every POLL_MS.
        _ => false,
    };
    let page = dev.bars[ABAR].take().ok_or("BAR 5 (the registers) wasn't given")?;
    let at = (pbr_devices::pci::Config::read(&mut cfg, BAR5_REGISTER) & 0xFF0) as usize;
    if at >= page.len() {
        return Err("BAR 5 isn't where it says");
    }
    let regs = Window { page, at };

    let service = Endpoint::create().map_err(|_| "can't make an endpoint")?;
    let note = dev.bind_interrupts(&service).map_err(|e| e.0)?;
    let mut waiter = Waiter { note, dev };
    let (controller, found) = Controller::start(regs, dma, bus, &mut waiter).map_err(|e| {
        granite::println!("ahci: the controller can't be started: {e:?}");
        "the controller can't be started"
    })?;
    if found.handover_late {
        granite::println!("ahci: the firmware didn't let go of the controller; taken anyway.");
    }
    for (port, why) in &found.skipped {
        granite::println!("ahci: port {port}: not used ({why:?}).");
    }
    granite::println!(
        "ahci: {} disks, {}.",
        controller.disks().len(),
        if interrupts { "interrupts" } else { "polled" }
    );

    // Each disk is listed, then the controller says it is ready.
    let mut parent = host::Client::new(host_ep);
    parent.set_deadline(time::after_ms(pbr_driver::READY_MS));
    for (i, d) in controller.disks().iter().enumerate() {
        let id = &d.identity;
        granite::println!(
            "ahci: port {}: \"{}\" ({}), {} MiB.",
            d.port,
            id.model,
            id.serial,
            id.sectors / 2048
        );
        let ep = service
            .mint(DISK_BADGE + i as u64, rights::SEND | rights::TRANSFER | rights::DUPLICATE)
            .map_err(|_| "can't make a disk's capability")?;
        let place = alloc::format!("port {}", d.port);
        if let Err(e) = parent.child(ChildClass::Block, &place, &id.model, &id.serial, ep.0) {
            granite::println!("ahci: port {}: the device manager didn't take it: {e}", d.port);
            return Err("the device manager didn't take a disk");
        }
    }
    let own = service
        .mint(CLIENT_BADGE, rights::SEND | rights::TRANSFER | rights::DUPLICATE)
        .map_err(|_| "can't make the controller's capability")?;
    parent.ready(own.0).map_err(|_| "the device manager didn't take the endpoint")?;
    let mut ahci = Ahci { controller, waiter, buffer: vec![0u8; 65536] };
    serve(&service, block::REQUEST_BUFFER, &mut ahci)
}

struct Ahci {
    controller: Controller<Window, Dma>,
    waiter: Waiter,
    /// Where a read is copied to, before going to the caller.
    buffer: Vec<u8>,
}

fn block_error(e: Error) -> BlockError {
    match e {
        Error::OutOfRange => BlockError::OutOfRange,
        Error::BadArgument | Error::NoSuchDisk => BlockError::BadArgument,
        _ => BlockError::DeviceError,
    }
}

/// Reports a failed answer (the caller may have gone, which is no fault of ours).
fn answered(r: granite::Result<()>) {
    if let Err(e) = r
        && e != granite::Error::PeerGone
    {
        granite::println!("ahci: answer failed: {e}");
    }
}

/// `pbr.block` for one disk.
struct Disk<'a> {
    ahci: &'a mut Ahci,
    index: usize,
}

impl Disk<'_> {
    fn log(&self, what: &str, e: Error) {
        if !matches!(e, Error::OutOfRange | Error::BadArgument) {
            let port = self.ahci.controller.disks().get(self.index).map_or(0, |d| d.port);
            granite::println!("ahci: port {port}: {what} failed: {e:?}");
        }
    }
}

impl block::Server for Disk<'_> {
    fn info(&mut self, reply: block::info::Reply) {
        answered(match self.ahci.controller.disks().get(self.index) {
            Some(d) => reply.ok(&BlockInfo {
                sector_size: pbr_ahci::SECTOR as u32,
                sector_count: d.identity.sectors,
                read_only: false,
            }),
            None => reply.err(BlockError::BadArgument),
        });
    }

    fn read(&mut self, sector: u64, count: u32, reply: block::read::Reply) {
        let len = (count as usize).saturating_mul(pbr_ahci::SECTOR);
        if len == 0 || len > self.ahci.buffer.len() {
            return answered(reply.err(BlockError::BadArgument));
        }
        let a = &mut *self.ahci;
        let r = a.controller.read(self.index, sector, &mut a.buffer[..len], &mut a.waiter);
        if let Err(e) = r {
            self.log("a read", e);
        }
        answered(match r {
            Ok(()) => reply.ok(&self.ahci.buffer[..len]),
            Err(e) => reply.err(block_error(e)),
        });
    }

    fn write(&mut self, sector: u64, data: Vec<u8>, reply: block::write::Reply) {
        let a = &mut *self.ahci;
        let r = a.controller.write(self.index, sector, &data, &mut a.waiter);
        if let Err(e) = r {
            self.log("a write", e);
        }
        answered(match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(block_error(e)),
        });
    }

    fn flush(&mut self, reply: block::flush::Reply) {
        let a = &mut *self.ahci;
        let r = a.controller.flush(self.index, &mut a.waiter);
        if let Err(e) = r {
            self.log("a flush", e);
        }
        answered(match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(block_error(e)),
        });
    }

    fn details(&mut self, reply: block::details::Reply) {
        answered(match self.ahci.controller.disks().get(self.index) {
            Some(d) => reply.ok(&d.identity.model, &d.identity.serial, false, block::Bus::Internal),
            None => reply.err(BlockError::BadArgument),
        });
    }
}

impl Service for Ahci {
    fn call(&mut self, msg: Incoming, buffer: &[u8], reply: ReplyCap) {
        // The badge says which disk; the controller's own capability (the device manager's)
        // reaches none of them.
        let disk = msg
            .badge
            .checked_sub(DISK_BADGE)
            .map(|i| i as usize)
            .filter(|&i| i < self.controller.disks().len());
        match disk {
            Some(index) => {
                let mut d = Disk { ahci: self, index };
                if let Some((_, reply)) = block::dispatch(&mut d, msg, buffer, reply) {
                    granite::interface::unknown(reply);
                }
            }
            None => granite::interface::unknown(reply),
        }
    }

    fn signal(&mut self, _bits: u64) {
        // An interrupt with no request waiting: clear it so that it can fire again.
        self.controller.clear_interrupts();
        self.waiter.dev.acknowledge(0);
    }
}
