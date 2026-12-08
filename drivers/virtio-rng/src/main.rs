// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The virtio random-number generator driver (docs/design/0036-kernel-1.6-random-numbers.md,
//! section 5): asks QEMU's entropy device for 64 bytes at start and once a minute afterwards,
//! and adds them to the kernel's random pool.
//!
//! The driver serves nothing to other programs (`class random`). What makes it special is the
//! capability it is given: the machine with only the `ENTROPY` right, which lets it say
//! "here are some bytes for the pool" (`random_add`) and nothing else. The kernel mixes them in
//! without counting on them, so even a lying device can't weaken the pool.
//!
//! Like the other virtio drivers it starts the device from reset, and a device that lies makes
//! the driver end, so that the device manager starts it again (note 0012).

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use granite::endpoint::{Endpoint, ReplyCap};
use granite::message::Incoming;
use granite::{Handle, process, random, time};
use pbr_devices::msix;
use pbr_devices::pci::{self, command};
use pbr_driver::role;
use pbr_driver::{Device, Dma, Mmio, Service, host_ready, serve};
use pbr_virtio::rng::{self, Rng};
use pbr_virtio::transport::find_layout;

granite::main!(main);

/// How many bytes each request asks for.
const REQUEST: usize = 64;
/// How long to wait between requests.
const INTERVAL_MS: u64 = 60_000;

fn main(mut start: granite::Start) -> i32 {
    // The ENTROPY capability is given only to `class random` drivers. Without it there is
    // nothing this driver can do with the bytes, so it doesn't even start the device.
    let Some(entropy) = start.take(role::ENTROPY) else {
        granite::error!("virtio-rng: no ENTROPY capability to feed the random pool; nothing to do");
        return 1;
    };
    let device = match Device::from_start(&mut start) {
        Ok(d) => d,
        Err(e) => {
            granite::error!("virtio-rng: {e}");
            return 1;
        }
    };
    match run(device, entropy) {
        Ok(never) => match never {},
        Err(why) => {
            granite::error!("virtio-rng: {why}");
            3
        }
    }
}

fn run(mut dev: Device, entropy: Handle) -> Result<core::convert::Infallible, &'static str> {
    let mut cfg = dev.config.take().ok_or("no configuration space")?;
    let host = dev.host.take().ok_or("no endpoint to the device manager")?;
    let dma = dev.dma.take().ok_or("no DMA memory")?;
    let bus = dma.bus();

    // Respond to memory accesses, be allowed to do DMA (the device writes the bytes into our
    // memory itself) and write interrupt messages, and not use the older interrupt lines.
    pci::update_command(&mut cfg, command::MEMORY | command::BUS_MASTER | command::INTX_DISABLE, 0);
    let (caps, sound) = pci::capabilities(&mut cfg);
    if !sound {
        return Err("the capability list is damaged");
    }
    let sizes = dev.record.bars;
    let layout =
        find_layout(&mut cfg, &caps, &sizes).map_err(|_| "the virtio structures are unusable")?;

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
        _ => return Err("no interrupts to use"),
    };

    let service = Endpoint::create().map_err(|_| "can't make an endpoint")?;
    let _note = dev.bind_interrupts(&service).map_err(|e| e.0)?;
    let bars = core::mem::replace(&mut dev.bars, [const { None }; 6]);
    let mut hw = Rng::start(layout, bars, dma, bus, vector).map_err(|e| {
        granite::error!("virtio-rng: the device can't be started: {e:?}");
        "the device can't be started"
    })?;
    // The first request goes out now; the answer wakes the service loop with an interrupt.
    hw.request(REQUEST).map_err(|_| "can't ask the device for bytes")?;
    let mut s =
        Feeder { hw, dev, entropy, announced: false, next: None, bytes: [0; rng::MAX_REQUEST] };
    host_ready(host, &service).map_err(|_| "the device manager didn't take the endpoint")?;
    serve(&service, 0, &mut s)
}

struct Feeder {
    hw: Rng<Mmio, Dma>,
    dev: Device,
    entropy: Handle,
    /// The first bytes have been added and said so in the log.
    announced: bool,
    /// When the next request is due (on the kernel's clock), while none is waiting.
    next: Option<u64>,
    /// Where the device's bytes are copied to before they go to the kernel.
    bytes: [u8; rng::MAX_REQUEST],
}

impl Feeder {
    /// Takes the device's answer if it has come, and adds it to the pool.
    fn collect(&mut self) {
        let n = match self.hw.take(&mut self.bytes) {
            Ok(Some(n)) => n,
            Ok(None) => return,
            Err(e) => {
                granite::error!(
                    "virtio-rng: the device lied ({e:?}); ending so that I am restarted"
                );
                self.hw.stop();
                process::exit(3);
            }
        };
        // Whatever came, the next request is a minute from now.
        self.next = Some(time::after_ms(INTERVAL_MS));
        if n == 0 {
            granite::warn!("virtio-rng: the generator gave no bytes; trying again later");
        } else if let Err(e) = random::add(&self.entropy, &self.bytes[..n]) {
            granite::warn!("virtio-rng: the kernel refused the bytes: {e}");
        } else if !self.announced {
            self.announced = true;
            granite::info!("virtio-rng: the generator gave {n} bytes");
        } else {
            granite::debug!("virtio-rng: the generator gave {n} bytes");
        }
        wipe(&mut self.bytes);
    }
}

/// Overwrites `bytes` with zeros, in a way the compiler may not leave out: after this, the
/// random bytes the kernel now holds aren't also lying around in this program's memory. (A
/// plain `fill(0)` on something never read again is exactly what an optimiser removes.)
fn wipe(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference to a byte.
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

impl Service for Feeder {
    // Nothing is served: whoever sends anything is told the call isn't understood.
    fn call(&mut self, _msg: Incoming, _buffer: &[u8], reply: ReplyCap) {
        granite::interface::unknown(reply);
    }

    fn signal(&mut self, _bits: u64) {
        self.hw.interrupt_status();
        self.collect();
        for i in 0..self.dev.irqs.len() {
            self.dev.acknowledge(i);
        }
    }

    fn next_wake(&self) -> Option<u64> {
        self.next
    }

    fn wake(&mut self) {
        self.next = None;
        if self.hw.request(REQUEST).is_err() {
            granite::error!("virtio-rng: can't ask the device for bytes; ending to be restarted");
            self.hw.stop();
            process::exit(3);
        }
    }
}
