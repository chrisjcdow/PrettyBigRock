// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The virtio network card driver (docs/design/0037-network-devices.md, section 5): serves
//! `pbr.net` for the network card QEMU offers, over `pbr-virtio`. Everything every network
//! driver shares (the interface, the packet area, the doorbells) is `pbr_driver::net`; this
//! file starts the device and tells that server how to talk to it, as a [`Card`].
//!
//! Like the other virtio drivers it starts the device from reset, and a device that lies makes
//! the driver end, so that the device manager starts it again (note 0012). With no interrupt
//! to use it polls the card every 10 milliseconds.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use granite::endpoint::Endpoint;
use granite::time;
use pbr_devices::msix;
use pbr_devices::pci::{self, command};
use pbr_driver::net::{Card, CardError, Counters, Link};
use pbr_driver::{Device, Dma, Mmio, host_ready, serve};
use pbr_interfaces::pbr_net::{self, NetError, NetInfo};
use pbr_netdev::Driver;
use pbr_virtio::net::{self, Net as Hw};
use pbr_virtio::transport::find_layout;

granite::main!(main);

/// How often a card with no interrupt is looked at, in milliseconds.
const POLL_MS: u64 = 10;

fn main(mut start: granite::Start) -> i32 {
    let device = match Device::from_start(&mut start) {
        Ok(d) => d,
        Err(e) => {
            granite::error!("virtio-net: {e}");
            return 1;
        }
    };
    match run(device) {
        Ok(never) => match never {},
        Err(why) => {
            granite::error!("virtio-net: {why}");
            1
        }
    }
}

fn run(mut dev: Device) -> Result<core::convert::Infallible, &'static str> {
    let mut cfg = dev.config.take().ok_or("no configuration space")?;
    let host = dev.host.take().ok_or("no endpoint to the device manager")?;
    let dma = dev.dma.take().ok_or("no DMA memory")?;
    let dma_bus = dma.bus();
    // The packet area is the driver's one buffer. `pbr_driver::net::Net::new` takes it from
    // the device; its bus address is read here so that the card can be started first, and a
    // card that can't be started is reported properly.
    let area_bus = match dev.buffers.as_slice() {
        [(_, bus)] => *bus,
        _ => return Err("a network driver needs exactly one buffer, for the packet area"),
    };

    // The function: respond to memory accesses, be allowed to do DMA and write interrupt
    // messages, and not use the older interrupt lines.
    pci::update_command(&mut cfg, command::MEMORY | command::BUS_MASTER | command::INTX_DISABLE, 0);
    let (caps, sound) = pci::capabilities(&mut cfg);
    if !sound {
        return Err("the capability list is damaged");
    }
    let sizes = dev.record.bars;
    let layout =
        find_layout(&mut cfg, &caps, &sizes).map_err(|_| "the virtio structures are unusable")?;

    // Interrupts: the MSI-X table in its BAR gets the messages the kernel gave us. One vector
    // serves both queues and configuration changes.
    let vector = match msix::info(&mut cfg, &caps) {
        Some(info) if !dev.irqs.is_empty() => {
            let size = sizes.get(usize::from(info.bar)).copied().unwrap_or(0);
            msix::check(&info, size).map_err(|_| "the MSI-X table is unusable")?;
            let table = dev.bars[usize::from(info.bar)]
                .as_ref()
                .ok_or("the MSI-X table's BAR wasn't given")?;
            let messages: Vec<_> = dev.irqs.iter().map(|i| i.message).collect();
            msix::enable(&mut cfg, &info, table, &messages).map_err(|_| "can't enable MSI-X")?;
            Some(0)
        }
        _ => None, // no interrupts: the card is polled
    };

    let service = Endpoint::create().map_err(|_| "can't make an endpoint")?;
    let note = dev.bind_interrupts(&service).map_err(|e| e.0)?;
    let bars = core::mem::replace(&mut dev.bars, [const { None }; 6]);
    let hw = Hw::start(layout, bars, dma, dma_bus, area_bus, vector).map_err(|e| {
        granite::error!("virtio-net: the device can't be started: {e:?}");
        "the device can't be started"
    })?;
    let mac = hw.mac();
    granite::info!(
        "virtio-net: address {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link {}",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5],
        if hw.link().up { "up" } else { "down" },
    );
    granite::debug!(
        "virtio-net: {}",
        if vector.is_some() { "interrupts" } else { "polled every 10 ms" }
    );

    let card = Nic { hw, next_poll: vector.is_none().then(|| time::after_ms(POLL_MS)) };
    let mut net = pbr_driver::net::Net::new(dev, &note, |_| card)?;
    host_ready(host, &service).map_err(|_| "the device manager didn't take the endpoint")?;
    serve(&service, pbr_net::REQUEST_BUFFER, &mut net)
}

/// The card, as the shared `pbr.net` server sees it.
struct Nic {
    hw: Hw<Mmio, Dma>,
    /// When a polled card is next looked at (`None` with interrupts).
    next_poll: Option<u64>,
}

/// What to tell the log and the device manager about a device fault.
fn device_fault(e: net::Error) -> CardError {
    granite::error!("virtio-net: the device failed: {e:?}");
    CardError::Device(match e {
        net::Error::Transport(_) => "the virtio transport failed",
        net::Error::Queue(_) => "the device lied about a queue",
        net::Error::Changed => "the device changed across a reset",
        _ => "the device failed",
    })
}

impl Card for Nic {
    fn info(&self) -> (NetInfo, &str) {
        let info = NetInfo { address: self.hw.mac(), max_frame: net::MAX_FRAME_LEN, help: 0 };
        (info, "virtio-net")
    }

    fn link(&mut self) -> Link {
        let l = self.hw.link();
        Link { up: l.up, megabits: l.megabits, full_duplex: l.full_duplex }
    }

    // The device receives every multicast frame already, so there is nothing to tell it.
    fn set_multicast(&mut self, addresses: &[[u8; 6]], all: bool) -> Result<(), NetError> {
        self.hw.set_multicast(addresses, all).map_err(|_| NetError::DeviceError)
    }

    fn set_help(&mut self, help: u32) -> Result<(), NetError> {
        self.hw.set_help(help).map_err(|_| NetError::BadArgument)
    }

    fn counters(&self) -> Counters {
        let c = self.hw.counters();
        Counters { sent: c.sent, received: c.received, dropped: c.dropped, errors: c.errors }
    }

    fn forget_slots(&mut self) -> Result<(), CardError> {
        self.hw.forget_slots().map_err(device_fault)
    }

    fn pump(&mut self, ring: Option<&mut Driver>) -> Result<bool, CardError> {
        if self.next_poll.is_some() {
            self.next_poll = Some(time::after_ms(POLL_MS));
        }
        match self.hw.pump(ring, time::now()) {
            Ok(changed) => {
                if changed {
                    let l = self.hw.link();
                    if l.up {
                        granite::info!(
                            "virtio-net: link up, {} Mbit/s{}",
                            l.megabits,
                            if l.full_duplex { ", full duplex" } else { "" }
                        );
                    } else {
                        granite::info!("virtio-net: link down");
                    }
                }
                Ok(changed)
            }
            Err(net::Error::Ring(e)) => Err(CardError::Ring(e)),
            Err(e) => Err(device_fault(e)),
        }
    }

    fn next_wake(&self) -> Option<u64> {
        self.next_poll
    }
}
