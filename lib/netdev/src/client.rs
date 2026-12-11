// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The service's side of the packet area (note 0037, sections 1 and 2): sending frames,
//! getting their slots back, and receiving.

use crate::area::{self, Area, u16_at, u32_at};
use crate::{ENTRY_SIZE, Error, Layout, Ring, to_driver};
use alloc::vec;
use alloc::vec::Vec;
use granite::ring::{Consumer, Producer};

/// Where a slot is, as the service sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lent {
    /// Ours.
    No,
    /// Lent through the send ring, with a frame in it.
    ToSend,
    /// Lent through the empty ring, to be filled.
    ToFill,
}

/// A frame received, copied into the caller's buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Its length: the first `len` bytes of the buffer.
    pub len: usize,
    /// What the card checked (`pbr.net`'s `HELP_*`); 0 while its help is off.
    pub flags: u32,
    /// When the driver saw it, in nanoseconds since the machine started.
    pub time: u64,
}

/// The service's side of one card's packet area.
pub struct Client {
    area: Area,
    send: Producer,
    sent: Consumer,
    empty: Producer,
    received: Consumer,
    /// Where each slot is, by number.
    lent: Vec<Lent>,
    /// Slots that are ours and idle, to send with or lend for receiving.
    free: Vec<u16>,
    /// How many slots are lent through the empty ring.
    filling: usize,
    /// Doorbell bits to ring on the driver's notification.
    bell: u64,
}

impl Client {
    /// The service's side of the area at `base`, which the driver has just set up (`open`): its
    /// header is read and checked, and every slot is ours; [`fill`](Client::fill) lends some
    /// for receiving.
    ///
    /// # Safety
    /// `base` must point at `len` bytes, mapped readable and writable for as long as the result
    /// lives. What they hold may be anything.
    pub unsafe fn attach(base: *mut u8, len: usize) -> Result<Client, Error> {
        // SAFETY: as the caller promises.
        let area = unsafe { Area::read(base, len) }?;
        let count = area.layout().slot_count();
        Ok(Client {
            send: area.producer(Ring::Send)?,
            sent: area.consumer(Ring::Sent)?,
            empty: area.producer(Ring::Empty)?,
            received: area.consumer(Ring::Received)?,
            area,
            lent: vec![Lent::No; count],
            // Popped from the end, so slot 0 is used first. (`count` fits 16 bits: the
            // layout's checks saw to that.)
            free: (0..count as u16).rev().collect(),
            filling: 0,
            bell: 0,
        })
    }

    /// The area's layout, as the driver wrote it and this side checked it.
    pub fn layout(&self) -> &Layout {
        self.area.layout()
    }

    /// Slots that are ours and idle.
    pub fn free_slots(&self) -> usize {
        self.free.len()
    }

    /// Takes the doorbell bits gathered since last asked (`to_driver::*`): the caller signals
    /// them on the driver's notification. 0 when the driver didn't ask to be told.
    pub fn take_doorbell(&mut self) -> u64 {
        core::mem::take(&mut self.bell)
    }

    /// Sends `frame` (an Ethernet frame without its checksum, which the card adds): copies it
    /// into a free slot and lends that to the driver. [`Error::NoSlot`] while every slot is
    /// lent: collect sent ones first.
    pub fn send(&mut self, frame: &[u8]) -> Result<(), Error> {
        if !self.layout().frame_fits(frame.len()) {
            return Err(Error::BadFrame);
        }
        let Some(slot) = self.free.pop() else { return Err(Error::NoSlot) };
        self.area.write_frame(slot, frame);
        let mut e = [0u8; ENTRY_SIZE];
        e[0..2].copy_from_slice(&slot.to_le_bytes());
        e[2..4].copy_from_slice(&(frame.len() as u16).to_le_bytes());
        // Flags (help asked of the card) and the reserved bytes stay 0: help is off.
        self.lent[usize::from(slot)] = Lent::ToSend;
        if area::push(&mut self.send, &e)? {
            self.bell |= to_driver::SEND;
        }
        Ok(())
    }

    /// Takes back the slots of frames the driver has finished sending. Returns how many were
    /// sent and how many the card refused.
    pub fn collect_sent(&mut self) -> Result<(u32, u32), Error> {
        let (mut sent, mut refused) = (0, 0);
        while let Some(e) = area::pop(&mut self.sent)? {
            let slot = u16_at(&e, 0);
            match self.lent.get(usize::from(slot)) {
                Some(Lent::ToSend) => {}
                Some(_) => {
                    return Err(Error::Broken("the driver gave back a slot not lent to send"));
                }
                None => return Err(Error::Broken("the driver named a slot that doesn't exist")),
            }
            self.lent[usize::from(slot)] = Lent::No;
            self.free.push(slot);
            if u16_at(&e, 2) == 0 { sent += 1 } else { refused += 1 }
        }
        Ok((sent, refused))
    }

    /// Lends free slots to the driver for receiving, until [`Layout::receive_slots`] are
    /// lent. Done after attaching, and by [`receive`](Client::receive) as it takes each frame.
    pub fn fill(&mut self) -> Result<(), Error> {
        let want = self.layout().receive_slots();
        while self.filling < want {
            let Some(slot) = self.free.pop() else { break };
            let mut e = [0u8; ENTRY_SIZE];
            e[0..2].copy_from_slice(&slot.to_le_bytes());
            self.lent[usize::from(slot)] = Lent::ToFill;
            self.filling += 1;
            if area::push(&mut self.empty, &e)? {
                self.bell |= to_driver::EMPTY;
            }
        }
        Ok(())
    }

    /// Takes one received frame, copied into `out` (at least [`Layout::max_frame`] bytes), and lends
    /// its slot out again. `None` if none is waiting. The copy is the one copy a received frame
    /// costs (decision 3): the stack never looks at memory the other side can still change.
    pub fn receive(&mut self, out: &mut [u8]) -> Result<Option<Frame>, Error> {
        if out.len() < self.layout().max_frame() {
            return Err(Error::BadFrame);
        }
        let Some(e) = area::pop(&mut self.received)? else { return Ok(None) };
        // Each field is read once, from our own copy of the entry, and checked before use.
        let (slot, len, flags) = (u16_at(&e, 0), usize::from(u16_at(&e, 2)), u32_at(&e, 4));
        let time = u64::from(u32_at(&e, 8)) | (u64::from(u32_at(&e, 12)) << 32);
        match self.lent.get(usize::from(slot)) {
            Some(Lent::ToFill) => {}
            Some(_) => return Err(Error::Broken("the driver filled a slot not lent to fill")),
            None => return Err(Error::Broken("the driver named a slot that doesn't exist")),
        }
        if !self.layout().frame_fits(len) {
            return Err(Error::Broken("the driver gave a frame of an impossible length"));
        }
        self.area.read_frame(slot, &mut out[..len]);
        self.lent[usize::from(slot)] = Lent::No;
        self.filling -= 1;
        self.free.push(slot);
        self.fill()?;
        Ok(Some(Frame { len, flags, time }))
    }
}
