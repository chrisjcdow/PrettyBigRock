// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The virtio network device (virtio 1.x specification, section 5.1; docs/design/
//! 0037-network-devices.md, section 5). Queue 0 receives frames and queue 1 sends them. Every
//! frame travels in a 2 KiB *slot* of the shared **packet area** (`pbr-netdev`): a slot is a
//! piece of memory the network service and the driver pass between them, and the card reads and
//! writes it directly by DMA (direct memory access: the device reaching into memory without
//! the processor's help).
//!
//! **The header.** Each frame on the wire is preceded, between driver and device, by a 12-byte
//! virtio-net header (flags, offload hints, and a count of buffers). This driver asks for no
//! offloads, so the header it sends is all zeros. It is kept in the driver's own DMA memory and
//! one copy serves every send, since the device only reads it: the packet area must never
//! supply it, because the network service can write there at any moment and must not be able
//! to ask the device for checksum or segmentation help (decision 7). When receiving, the device
//! writes its header into the 64 bytes of headroom in front of the frame in the slot, so
//! the frame lands where the service expects it without being moved.
//!
//! **Nothing the device says is trusted.** [`Queue::pop`] already checks that a completion is
//! for a chain that was in flight and is not longer than the buffers; this module also checks
//! that the chain belongs to a slot we lent it, and that a received frame has a length a frame
//! can have. A received length that is impossible is counted as an error and the slot goes
//! straight back to the device, never to the service.
//!
//! The code is generic over [`Registers`], like the other devices, so the host tests run it
//! against a software device. (A *generic* in Rust is code written once for any type that
//! provides a stated set of methods, here the register accessors.)

use crate::queue::{self, Buffer, Queue};
use crate::transport::{self, Layout as TransportLayout, Transport};
use alloc::vec;
use alloc::vec::Vec;
use pbr_devices::regs::Registers;
use pbr_netdev::{Driver, Layout, MAX_AREA, MIN_FRAME};

/// The device has a MAC address in its configuration space.
pub const F_MAC: u64 = 1 << 5;
/// The device reports whether its link is up (and interrupts when that changes).
pub const F_STATUS: u64 = 1 << 16;
/// The device reports its speed and duplex.
pub const F_SPEED_DUPLEX: u64 = 1 << 63;

/// The size of the virtio-net header in virtio 1.x (it always includes `num_buffers`).
pub const HEADER_LEN: usize = 12;
/// The largest frame the card is said to send and receive (Ethernet's, without its checksum).
pub const MAX_FRAME_LEN: u32 = 1514;
/// The most entries in each queue.
const QUEUE_ENTRIES: u16 = 256;

/// Where things are in the driver's private DMA memory: the zero header, then the two queues
/// (each at most 8 KiB for 256 entries).
const HEADER_AT: usize = 0;
const RX_QUEUE_AT: usize = 4096;
const TX_QUEUE_AT: usize = RX_QUEUE_AT + 8192;
/// The DMA memory the device needs.
pub const DMA_NEEDED: usize = TX_QUEUE_AT + 8192;

/// The queue numbers.
const RX: u16 = 0;
const TX: u16 = 1;

/// Link status bit in the configuration space.
const S_LINK_UP: u16 = 1;
/// "The speed isn't known" in the configuration space.
const SPEED_UNKNOWN: u32 = 0xFFFF_FFFF;
const DUPLEX_FULL: u8 = 1;

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The transport failed.
    Transport(transport::Error),
    /// The queue failed (the device lied): the device must be reset.
    Queue(queue::Error),
    /// The DMA memory is too small or unaligned, or the packet area's bus address is no good.
    DmaMemory,
    /// The device has no MAC address (it doesn't offer `MAC`).
    NoMac,
    /// After a reset the device offered a different address or features than at first.
    Changed,
    /// A completion for something we didn't post, or an impossible state in our records.
    BadCompletion,
    /// The caller asked for something the card doesn't do (`set_help` other than 0).
    BadArgument,
    /// The service broke the packet area. This is the service's fault, not the device's: the
    /// card is fine, and the rings are dropped until the service opens it again.
    Ring(pbr_netdev::Error),
}

impl From<transport::Error> for Error {
    fn from(e: transport::Error) -> Self {
        Error::Transport(e)
    }
}

impl From<queue::Error> for Error {
    fn from(e: queue::Error) -> Self {
        Error::Queue(e)
    }
}

impl From<pbr_netdev::Error> for Error {
    fn from(e: pbr_netdev::Error) -> Self {
        Error::Ring(e)
    }
}

/// Whether the cable is connected, and how fast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Link {
    /// Connected and working.
    pub up: bool,
    /// Its speed in megabits a second: 0 while down or when the device doesn't say.
    pub megabits: u32,
    /// Both ends can send at once (false when not known).
    pub full_duplex: bool,
}

/// Counters since the driver started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Frames the device finished sending.
    pub sent: u64,
    /// Frames received and given to the service.
    pub received: u64,
    /// Frames the card had nowhere to put (a virtio device doesn't say, so this stays 0).
    pub dropped: u64,
    /// Received frames of an impossible length, which were discarded.
    pub errors: u64,
}

/// One direction of the card: its queue and, for each descriptor chain in flight (indexed by
/// the chain's head), the slot it belongs to.
struct Side {
    queue: Queue,
    notify_offset: u32,
    slots: Vec<Option<u16>>,
}

/// A virtio network device, started.
pub struct Net<R: Registers, M: Registers> {
    transport: Transport<R>,
    dma: M,
    dma_bus: u64,
    area_bus: u64,
    vector: Option<u16>,
    /// The features accepted at the first start (a restart must get the same).
    features: u64,
    mac: [u8; 6],
    rx: Side,
    tx: Side,
    link: Link,
    counters: Counters,
}

/// Reads the link from the configuration space.
fn read_link<R: Registers>(t: &Transport<R>, features: u64) -> Result<Link, Error> {
    if features & F_STATUS == 0 {
        // Without a status the link can't be seen to be down.
        return Ok(Link { up: true, megabits: 0, full_duplex: false });
    }
    let (status, speed, duplex) = t.read_config(|c| {
        let status = c.read16(6)?;
        if features & F_SPEED_DUPLEX == 0 {
            return Ok((status, SPEED_UNKNOWN, 0xFF));
        }
        Ok((status, c.read32(12)?, c.read8(16)?))
    })?;
    if status & S_LINK_UP == 0 {
        return Ok(Link::default());
    }
    Ok(Link {
        up: true,
        megabits: if speed == SPEED_UNKNOWN { 0 } else { speed },
        full_duplex: duplex == DUPLEX_FULL,
    })
}

/// Creates one queue of the device: as large as the device allows up to [`QUEUE_ENTRIES`].
fn make_side<R: Registers>(
    t: &Transport<R>,
    dma: &impl Registers,
    dma_bus: u64,
    index: u16,
    at: usize,
    vector: Option<u16>,
) -> Result<Side, Error> {
    let max = t.queue_max(index)?;
    let size = transport::round_down_pow2(max.min(QUEUE_ENTRIES));
    // A send needs two descriptors, so a queue of one could never send.
    if size < 2 {
        return Err(transport::Error::BadQueue.into());
    }
    let queue = Queue::new(dma, at, dma_bus + at as u64, size).ok_or(Error::DmaMemory)?;
    let notify_offset = t.enable_queue(index, size, queue.addresses(), vector)?;
    Ok(Side { queue, notify_offset, slots: vec![None; usize::from(size)] })
}

impl<R: Registers, M: Registers> Net<R, M> {
    /// Resets the device and starts it, with no slot posted yet. `dma` is the driver's private
    /// DMA memory (first byte at bus address `dma_bus`) and `area_bus` the bus address of the
    /// packet area. `vector` is the one MSI-X vector the two queues and the configuration
    /// change use; `None` means the driver polls.
    pub fn start(
        layout: TransportLayout,
        bars: [Option<R>; 6],
        dma: M,
        dma_bus: u64,
        area_bus: u64,
        vector: Option<u16>,
    ) -> Result<Self, Error> {
        if dma.len() < DMA_NEEDED
            || !dma_bus.is_multiple_of(4096)
            || dma_bus.checked_add(dma.len() as u64).is_none()
            || !area_bus.is_multiple_of(4096)
            || area_bus.checked_add(MAX_AREA as u64).is_none()
        {
            return Err(Error::DmaMemory);
        }
        let t = Transport::new(layout, bars)?;
        let (features, mac, rx, tx) = Self::bring_up(&t, &dma, dma_bus, vector)?;
        let link = read_link(&t, features)?;
        Ok(Net {
            transport: t,
            dma,
            dma_bus,
            area_bus,
            vector,
            features,
            mac,
            rx,
            tx,
            link,
            counters: Counters::default(),
        })
    }

    /// Resets the device and takes it through the handshake to ready, with both queues made
    /// and empty. Returns what it negotiated and its address.
    fn bring_up(
        t: &Transport<R>,
        dma: &M,
        dma_bus: u64,
        vector: Option<u16>,
    ) -> Result<(u64, [u8; 6], Side, Side), Error> {
        t.reset()?;
        let features = t.negotiate(F_MAC | F_STATUS | F_SPEED_DUPLEX)?;
        if features & F_MAC == 0 {
            t.fail();
            return Err(Error::NoMac);
        }
        let mac = t.read_config(|c| {
            let mut mac = [0u8; 6];
            for (i, b) in mac.iter_mut().enumerate() {
                *b = c.read8(i as u32)?;
            }
            Ok(mac)
        })?;
        t.set_config_vector(vector)?;
        let rx = make_side(t, dma, dma_bus, RX, RX_QUEUE_AT, vector)?;
        let tx = make_side(t, dma, dma_bus, TX, TX_QUEUE_AT, vector)?;
        // The header the device reads before every frame: all zeros, never changed. It is
        // written before the device is started, and again after every reset.
        dma.write_bytes(HEADER_AT, &[0u8; HEADER_LEN]);
        t.driver_ok()?;
        Ok((features, mac, rx, tx))
    }

    /// The card's hardware address.
    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    /// The link as last seen.
    pub fn link(&self) -> Link {
        self.link
    }

    /// The counters.
    pub fn counters(&self) -> Counters {
        self.counters
    }

    /// How many receive buffers and how many sends the device holds now.
    pub fn in_flight(&self) -> (u16, u16) {
        (self.rx.queue.in_flight(), self.tx.queue.in_flight())
    }

    /// Turns the card's help on or off. The card offers none, so only 0 is accepted.
    pub fn set_help(&mut self, help: u32) -> Result<(), Error> {
        if help == 0 { Ok(()) } else { Err(Error::BadArgument) }
    }

    /// Which multicast addresses to receive. Without the control queue the device can't be
    /// told, and it already receives every multicast frame (QEMU's default, and the specification's
    /// for a device with no filter), so this accepts any request and does nothing: the network
    /// service sees a superset of what it asked for, which it must cope with anyway.
    pub fn set_multicast(&mut self, _addresses: &[[u8; 6]], _all: bool) -> Result<(), Error> {
        Ok(())
    }

    /// Stops the device using every slot: resets it and starts it again with both queues made
    /// afresh and empty. The counters are kept. A device that now offers something different
    /// is [`Error::Changed`].
    pub fn forget_slots(&mut self) -> Result<(), Error> {
        let (features, mac, rx, tx) =
            Self::bring_up(&self.transport, &self.dma, self.dma_bus, self.vector)?;
        if features != self.features || mac != self.mac {
            self.transport.fail();
            return Err(Error::Changed);
        }
        self.rx = rx;
        self.tx = tx;
        Ok(())
    }

    /// Resets the device, abandoning everything in flight.
    pub fn stop(&mut self) {
        let _ = self.transport.reset();
    }

    /// Gives slot `slot` to the device for receiving into.
    fn post_receive(&mut self, l: &Layout, slot: u16) -> Result<(), Error> {
        // The device writes its header just before the frame, in the slot's headroom, then the
        // frame itself.
        let bus = self.area_bus + (l.frame_offset(slot) - HEADER_LEN) as u64;
        let len = (HEADER_LEN + l.max_frame()) as u32;
        let buffer = Buffer { bus, len, device_writes: true };
        let head = self.rx.queue.push(&self.dma, &[buffer])?;
        self.rx.slots[usize::from(head)] = Some(slot);
        Ok(())
    }

    /// Gives the device the frame in slot `slot`, `len` bytes long, to send.
    fn post_send(&mut self, l: &Layout, slot: u16, len: u16) -> Result<(), Error> {
        let header = Buffer {
            bus: self.dma_bus + HEADER_AT as u64,
            len: HEADER_LEN as u32,
            device_writes: false,
        };
        let frame = Buffer {
            bus: self.area_bus + l.frame_offset(slot) as u64,
            len: u32::from(len),
            device_writes: false,
        };
        let head = self.tx.queue.push(&self.dma, &[header, frame])?;
        self.tx.slots[usize::from(head)] = Some(slot);
        Ok(())
    }

    /// Does everything there is to do now: called after an interrupt, when the service rang,
    /// and when polling. With `ring` (the service has the card open) it gives back finished
    /// sends and received frames, and hands the device the next frames to send and empty
    /// slots; without it, no slot is lent to the device, so it only watches the link. `now` is
    /// the time (nanoseconds since start) stamped on frames received. Returns whether the
    /// link changed.
    ///
    /// An [`Error::Ring`] says the service broke the packet area; any other error means the
    /// device failed or lied.
    pub fn pump(&mut self, ring: Option<&mut Driver>, now: u64) -> Result<bool, Error> {
        // Reading the interrupt status clears it, so the next interrupt is told apart. With
        // MSI-X it isn't needed to know what happened (everything is looked at below), but
        // the device may hold the interrupt until it is read.
        let _ = self.transport.isr();
        if self.transport.status() & transport::status::NEEDS_RESET != 0 {
            return Err(transport::Error::NeedsReset.into());
        }
        if let Some(ring) = ring {
            self.pump_frames(ring, now)?;
        }
        let link = read_link(&self.transport, self.features)?;
        let changed = link != self.link;
        self.link = link;
        Ok(changed)
    }

    fn pump_frames(&mut self, ring: &mut Driver, now: u64) -> Result<(), Error> {
        // Where the slots are, as the driver laid out the area at `open`. (A small value, copied
        // so that `ring` can still be used mutably below.)
        let l = *ring.layout();
        let (mut kick_rx, mut kick_tx) = (false, false);

        // Finished sends go back to the service.
        while let Some(done) = self.tx.queue.pop(&self.dma)? {
            let slot = self.tx.slots[usize::from(done.head)].take().ok_or(Error::BadCompletion)?;
            ring.sent(slot, true)?;
            self.counters.sent += 1;
        }

        // Received frames go to the service, unless their length is impossible.
        while let Some(done) = self.rx.queue.pop(&self.dma)? {
            let slot = self.rx.slots[usize::from(done.head)].take().ok_or(Error::BadCompletion)?;
            let written = done.written as usize;
            if !(HEADER_LEN + MIN_FRAME..=HEADER_LEN + l.max_frame()).contains(&written) {
                // The slot is still ours: back to the device, never to the service.
                self.counters.errors += 1;
                self.post_receive(&l, slot)?;
                kick_rx = true;
                continue;
            }
            ring.received(slot, written - HEADER_LEN, 0, now)?;
            self.counters.received += 1;
        }

        // New frames to send, while the queue has the two descriptors each one needs. The
        // free room is checked before the frame is taken from the ring, so one that was
        // taken is always sent.
        while usize::from(self.tx.queue.size()) - 2 * usize::from(self.tx.queue.in_flight()) >= 2 {
            let Some(send) = ring.next_send()? else { break };
            self.post_send(&l, send.slot, send.len)?;
            kick_tx = true;
        }

        // New empty slots, while the queue has room.
        while self.rx.queue.in_flight() < self.rx.queue.size() {
            let Some(slot) = ring.next_empty()? else { break };
            self.post_receive(&l, slot)?;
            kick_rx = true;
        }

        if kick_tx {
            self.transport.notify(TX, self.tx.notify_offset);
        }
        if kick_rx {
            self.transport.notify(RX, self.rx.notify_offset);
        }
        Ok(())
    }
}
