// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The RTL8168 driver (docs/design/0037-network-devices.md, section 6): serves `pbr.net` for
//! Realtek's gigabit Ethernet chip, Roxy's network card, over `pbr-rtl8168` (the chip's logic,
//! host-tested against a simulated chip). Everything every network driver shares is
//! `pbr_driver::net`; this file starts the chip and tells that server how to talk to it.
//!
//! Only the RTL8168E is driven: any other version is declined with its XID in the log, so a
//! newer card is reported rather than driven wrongly. The PHY patch (`rtl8168e-2.fw`) is used
//! if the device manager gives it, after `pbr-rtl8168` has checked it whole; without it the
//! driver says so and carries on. Each step of bringing the link up is logged at `debug`, so
//! a Roxy visit with `log=debug` shows where a link stopped.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use granite::endpoint::Endpoint;
use granite::{process, time};
use pbr_devices::msi;
use pbr_devices::pci::{self, Config, cap, command};
use pbr_driver::net::{Card, CardError, Counters, Link};
use pbr_driver::{Device, Dma, Mmio, host_ready, serve};
use pbr_interfaces::pbr_driver_host as host;
use pbr_interfaces::pbr_net::{self, NetError, NetInfo};
use pbr_netdev::Driver;
use pbr_rtl8168::{Chip, Error, Host, Patch};

granite::main!(main);

/// The chip's registers are in BAR 2 (BAR 0 is the same registers as I/O ports).
const REGISTERS_BAR: usize = 2;
/// How often a chip is looked at when the device manager could give it no interrupt at all (no
/// MSI, and no route known for its wired line), in milliseconds.
const POLL_MS: u64 = 10;

fn main(mut start: granite::Start) -> i32 {
    let device = match Device::from_start(&mut start) {
        Ok(d) => d,
        Err(e) => {
            granite::error!("rtl8168: {e}");
            return 1;
        }
    };
    match run(device) {
        Ok(never) => match never {},
        Err(why) => {
            granite::error!("rtl8168: {why}");
            1
        }
    }
}

/// The driver's clock and log, for `pbr-rtl8168`. Its waits are for things the chip has no
/// interrupt for (its reset finishing, a PHY register read or written), so they sleep.
struct Kernel;

impl Host for Kernel {
    fn now_ns(&mut self) -> u64 {
        time::now()
    }
    fn wait_us(&mut self, us: u64) {
        time::sleep_until(time::now().saturating_add(us.saturating_mul(1000)));
    }
    fn debug(&mut self, what: core::fmt::Arguments<'_>) {
        granite::debug!("{what}");
    }
}

/// Switches off the PCI Express link's power saving (ASPM, active-state power management) for
/// this device: the link to the chip goes into low-power states by itself when idle, and this
/// family's links are known to drop with it on (note 0037, section 6). ASPM control is the low
/// two bits of the link control register, 16 bytes into the PCI Express capability.
fn no_power_saving(cfg: &mut impl Config, caps: &[pci::Capability]) {
    let Some(express) = caps.iter().find(|c| c.id == cap::EXPRESS) else { return };
    let at = u16::from(express.offset) + 0x10;
    let control = cfg.read(at) & 0xffff;
    if control & 3 != 0 {
        // The upper half is the link status, whose writable bits are cleared by writing 1:
        // write 0s there to leave them alone.
        cfg.write(at, control & !3);
        granite::debug!("rtl8168: PCI Express power saving (ASPM) switched off");
    }
}

/// Tells the device manager this chip isn't one the driver drives, and ends.
fn decline(host_ep: Endpoint, reason: &str) -> ! {
    granite::warn!("rtl8168: declining the card: {reason}");
    if let Err(e) = host::Client::new(host_ep).decline(reason) {
        granite::warn!("rtl8168: declining failed: {e}");
    }
    process::exit(0);
}

fn run(mut dev: Device) -> Result<core::convert::Infallible, &'static str> {
    let mut cfg = dev.config.take().ok_or("no configuration space")?;
    let host_ep = dev.host.take().ok_or("no endpoint to the device manager")?;
    let dma = dev.dma.take().ok_or("no DMA memory")?;
    let dma_bus = dma.bus();
    let area_bus = pbr_driver::net::area_bus(&dev)?;
    let regs = dev.bars[REGISTERS_BAR].take().ok_or("the register BAR wasn't given")?;

    // The interrupt: a message (MSI) if the device manager gave one, which it does for any chip
    // that has MSI (Roxy's does); otherwise the chip's wired line (the record's address 0),
    // perhaps shared with other devices (note 0027), which works because `pump` looks at the
    // chip's own status and does nothing if the interrupt wasn't its. Only with neither, if the
    // firmware didn't say where the line goes, is the chip polled. Respond to memory accesses
    // and do DMA either way; the older wired interrupt is switched off only with MSI.
    let msi_given = dev.irqs.first().is_some_and(|i| i.message.address != 0);
    let (set, clear) =
        if msi_given { (command::INTX_DISABLE, 0) } else { (0, command::INTX_DISABLE) };
    pci::update_command(&mut cfg, command::MEMORY | command::BUS_MASTER | set, clear);
    let (caps, sound) = pci::capabilities(&mut cfg);
    if !sound {
        return Err("the capability list is damaged");
    }
    no_power_saving(&mut cfg, &caps);

    // Only now, with memory accesses on, do the chip's registers answer: the device manager
    // leaves every device switched off until its driver starts it. (Reading the version before
    // this read all ones, XID 0xfcf, on Roxy's first visit.)
    let xid = match pbr_rtl8168::xid(&regs) {
        Ok(x) => x,
        Err(_) => return Err("the chip's registers read as all ones: it isn't answering"),
    };
    if !pbr_rtl8168::supported(xid) {
        decline(host_ep, &alloc::format!("XID {xid:#x} isn't an RTL8168E, the only one tested"));
    }
    if msi_given {
        let info = msi::info(&mut cfg, &caps).ok_or("an MSI was given, but the chip has none")?;
        msi::enable(&mut cfg, &info, dev.irqs[0].message)
            .map_err(|_| "MSI can't reach the kernel")?;
    }
    let interrupt = match (msi_given, dev.irqs.is_empty()) {
        (true, _) => "MSI",
        (false, false) => "a wired line",
        (false, true) => {
            granite::warn!("rtl8168: no interrupt was given; polling every {POLL_MS} ms");
            "polled"
        }
    };

    // The PHY patch, checked whole before any of it is used.
    let patch_bytes: Vec<u8> = dev.firmware.take().unwrap_or_default();
    let patch = if patch_bytes.is_empty() {
        granite::info!("rtl8168: no PHY patch given; starting without it");
        None
    } else {
        match Patch::check(&patch_bytes) {
            Ok(p) => Some(p),
            Err(e) => {
                granite::warn!("rtl8168: the PHY patch is refused ({e:?}); starting without it");
                None
            }
        }
    };

    let service = Endpoint::create().map_err(|_| "can't make an endpoint")?;
    let note = dev.bind_interrupts(&service).map_err(|e| e.0)?;
    let mut kernel = Kernel;
    let chip = Chip::start(regs, dma, dma_bus, area_bus, patch.as_ref(), &mut kernel);
    let chip = match chip {
        Ok(c) => c,
        Err(e) => {
            granite::error!("rtl8168: the chip can't be started: {e:?}");
            return Err("the chip can't be started");
        }
    };
    let a = chip.address();
    granite::info!(
        "rtl8168: RTL8168E (XID {xid:#x}), address {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, PHY patch {}, {}",
        a[0],
        a[1],
        a[2],
        a[3],
        a[4],
        a[5],
        if patch.is_some() { "used" } else { "not used" },
        interrupt,
    );
    let polled = dev.irqs.is_empty();
    let card = Nic { chip, kernel, polled, next_poll: time::after_ms(POLL_MS) };
    let mut net = pbr_driver::net::Net::new(dev, &note, card)?;
    host_ready(host_ep, &service).map_err(|_| "the device manager didn't take the endpoint")?;
    serve(&service, pbr_net::REQUEST_BUFFER, &mut net)
}

/// The card, as the shared `pbr.net` server sees it.
struct Nic {
    chip: Chip<Mmio, Dma>,
    kernel: Kernel,
    polled: bool,
    next_poll: u64,
}

/// Maps the chip's failures: the service's broken area is the service's; anything else is the
/// chip's, and ends the driver to be started again.
fn card_error(e: Error) -> CardError {
    match e {
        Error::Ring(r) => CardError::Ring(r),
        Error::Gone => CardError::Device("the chip has gone"),
        Error::SystemError => CardError::Device("the chip reported a bus error"),
        Error::Reset => CardError::Device("the chip didn't reset"),
        Error::Phy => CardError::Device("the PHY didn't answer"),
        _ => CardError::Device("the chip failed"),
    }
}

impl Card for Nic {
    fn info(&self) -> (NetInfo, &str) {
        let info = NetInfo {
            address: self.chip.address(),
            max_frame: pbr_rtl8168::MAX_FRAME as u32,
            help: 0,
        };
        (info, "Realtek RTL8168E")
    }

    fn link(&mut self) -> Link {
        let l = self.chip.link();
        Link { up: l.up, megabits: l.megabits, full_duplex: l.full_duplex }
    }

    fn set_multicast(&mut self, addresses: &[[u8; 6]], all: bool) -> Result<(), NetError> {
        self.chip.set_multicast(all || !addresses.is_empty());
        Ok(())
    }

    fn set_help(&mut self, help: u32) -> Result<(), NetError> {
        if help == 0 { Ok(()) } else { Err(NetError::BadArgument) }
    }

    fn counters(&self) -> Counters {
        let c = self.chip.counters();
        Counters { sent: c.sent, received: c.received, dropped: c.dropped, errors: c.errors }
    }

    fn forget_slots(&mut self) -> Result<(), CardError> {
        self.chip.forget_slots(&mut self.kernel).map_err(card_error)
    }

    fn pump(&mut self, ring: Option<&mut Driver>) -> Result<bool, CardError> {
        self.next_poll = time::after_ms(POLL_MS);
        let changed = self.chip.pump(ring, &mut self.kernel).map_err(card_error)?;
        if changed {
            let l = self.chip.link();
            if l.up {
                granite::info!(
                    "rtl8168: link up, {} Mbit/s, {} duplex",
                    l.megabits,
                    if l.full_duplex { "full" } else { "half" }
                );
            } else {
                granite::info!("rtl8168: link down");
            }
        }
        Ok(changed)
    }

    fn next_wake(&self) -> Option<u64> {
        let retry = self.chip.next_wake();
        if self.polled {
            Some(retry.map_or(self.next_poll, |r| r.min(self.next_poll)))
        } else {
            retry
        }
    }
}
