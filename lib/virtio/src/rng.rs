// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The virtio entropy device (virtio 1.x specification, section 5.4): a hardware random
//! generator. The driver puts an empty buffer on the one queue ("requestq"); the device fills
//! some or all of it with random bytes and returns it, saying how many it wrote. Asking again
//! means putting the buffer back.
//!
//! Nothing the device writes is trusted: a completion for a buffer the driver didn't post is an
//! error (and the queue is then broken until reset), and a device may give fewer bytes than
//! asked, even none, which the caller has to cope with. The bytes are only ever fed to the
//! kernel's pool as extra input (note 0036), never used as the random numbers themselves.

use crate::queue::{self, Buffer, Queue};
use crate::transport::{self, Layout as TransportLayout, Transport};
use pbr_devices::regs::Registers;

/// The most bytes one request can ask for.
pub const MAX_REQUEST: usize = 64;
/// Where the queue is in the DMA memory (it needs 66 bytes for 2 entries)...
const QUEUE_AT: usize = 0;
/// ...and where the buffer is, after it.
const BUFFER_AT: usize = 128;
/// The queue has room for one request at a time; a second entry costs nothing.
const QUEUE_ENTRIES: u16 = 2;
/// The DMA memory a generator needs (the device manager gives whole 4 KiB pages).
pub const DMA_NEEDED: usize = BUFFER_AT + MAX_REQUEST;

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The transport failed.
    Transport(transport::Error),
    /// The queue failed (the device lied).
    Queue(queue::Error),
    /// The DMA memory is too small or unaligned.
    DmaMemory,
    /// A request is already waiting for its answer.
    Busy,
    /// A request for no bytes, or for more than [`MAX_REQUEST`].
    BadRequest,
    /// A completion for a buffer that isn't ours, or with nothing waiting for it.
    BadCompletion,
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

/// A virtio entropy device, started.
pub struct Rng<R: Registers, M: Registers> {
    transport: Transport<R>,
    dma: M,
    dma_bus: u64,
    queue: Queue,
    notify_offset: u32,
    /// The head of the request in flight, if any.
    pending: Option<u16>,
}

impl<R: Registers, M: Registers> Rng<R, M> {
    /// Resets the device and starts it, with no request made yet.
    pub fn start(
        layout: TransportLayout,
        bars: [Option<R>; 6],
        dma: M,
        dma_bus: u64,
        vector: Option<u16>,
    ) -> Result<Self, Error> {
        if dma.len() < DMA_NEEDED
            || !dma_bus.is_multiple_of(4096)
            || dma_bus.checked_add(dma.len() as u64).is_none()
        {
            return Err(Error::DmaMemory);
        }
        let t = Transport::new(layout, bars)?;
        t.reset()?;
        t.negotiate(0)?;
        t.set_config_vector(None)?;
        let max = t.queue_max(0)?;
        let size = transport::round_down_pow2(max.min(QUEUE_ENTRIES));
        let queue = Queue::new(&dma, QUEUE_AT, dma_bus, size).ok_or(Error::DmaMemory)?;
        let notify_offset = t.enable_queue(0, size, queue.addresses(), vector)?;
        t.driver_ok()?;
        // The buffer is wiped between requests; make sure it starts clean too.
        dma.write_bytes(BUFFER_AT, &[0u8; MAX_REQUEST]);
        Ok(Rng { transport: t, dma, dma_bus, queue, notify_offset, pending: None })
    }

    /// Asks the device for `len` random bytes (1 to [`MAX_REQUEST`]). The answer comes later,
    /// with an interrupt; collect it with [`take`](Rng::take).
    pub fn request(&mut self, len: usize) -> Result<(), Error> {
        if self.pending.is_some() {
            return Err(Error::Busy);
        }
        if len == 0 || len > MAX_REQUEST {
            return Err(Error::BadRequest);
        }
        let bus = self.dma_bus + BUFFER_AT as u64;
        let head =
            self.queue.push(&self.dma, &[Buffer { bus, len: len as u32, device_writes: true }])?;
        self.pending = Some(head);
        self.transport.notify(0, self.notify_offset);
        Ok(())
    }

    /// True while a request is waiting for the device.
    pub fn is_waiting(&self) -> bool {
        self.pending.is_some()
    }

    /// Reads the interrupt status (clearing it).
    pub fn interrupt_status(&self) -> u8 {
        self.transport.isr()
    }

    /// If the device has answered, copies what it gave into the start of `out` (at most
    /// `out.len()` bytes), wipes the device's buffer, and returns how many bytes it gave, which
    /// may be fewer than were asked for, or 0. `None` if the answer isn't there yet.
    pub fn take(&mut self, out: &mut [u8]) -> Result<Option<usize>, Error> {
        let Some(done) = self.queue.pop(&self.dma)? else { return Ok(None) };
        if self.pending != Some(done.head) {
            return Err(Error::BadCompletion);
        }
        self.pending = None;
        // `pop` has checked that `written` is no more than the request's length.
        let n = (done.written as usize).min(MAX_REQUEST);
        let k = n.min(out.len());
        self.dma.read_bytes(BUFFER_AT, &mut out[..k]);
        self.dma.write_bytes(BUFFER_AT, &[0u8; MAX_REQUEST]);
        Ok(Some(k))
    }

    /// Resets the device.
    pub fn stop(&mut self) {
        let _ = self.transport.reset();
    }
}
