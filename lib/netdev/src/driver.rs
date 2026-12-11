// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The driver's side of the packet area (note 0037, sections 1 and 2): taking frames to send
//! and empty slots to receive into, checking each before the card is pointed at it, and giving
//! slots back.

use crate::area::{self, Area, u16_at, u32_at};
use crate::{ENTRY_SIZE, Error, Layout, MIN_FRAME, Ring, SLOT_SIZE, to_service};
use alloc::vec;
use alloc::vec::Vec;
use granite::ring::{Consumer, Producer};

/// Where a slot is, as the driver sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    /// The service's.
    No,
    /// Taken from the send ring: the card is (or will be) sending its frame.
    Sending,
    /// Taken from the empty ring: the card may write a frame into it.
    Filling,
}

/// A frame the service asked to send, checked: its slot is now the driver's, and its length
/// fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Send {
    /// The slot; the frame starts at [`Layout::frame_offset`] of it.
    pub slot: u16,
    /// The frame's length, from [`MIN_FRAME`] to the card's largest.
    pub len: u16,
    /// Help asked of the card (`pbr.net`'s `HELP_*`); only bits `set_help` allowed.
    pub flags: u32,
}

/// The driver's side of one card's packet area.
pub struct Driver {
    area: Area,
    send: Consumer,
    sent: Producer,
    empty: Consumer,
    received: Producer,
    /// Where each slot is, by number.
    held: Vec<Held>,
    /// The send flags the service may use (help turned on with `set_help`).
    allowed_flags: u32,
    /// The longest frame the card sends: what a slot holds, unless the card says less.
    max_send: usize,
    /// Doorbell bits to ring on the service's notification.
    bell: u64,
}

impl Driver {
    /// Lays out the area at `base` (as many slots of [`SLOT_SIZE`] as fit in `len` bytes, the
    /// header saying so), sets up fresh, empty rings, and takes the driver's side of them: every
    /// slot is the service's. Done at each `open`, after the card has been stopped from using
    /// any slot it was given before.
    ///
    /// # Safety
    /// `base` must point at `len` bytes, mapped readable and writable for as long as the result
    /// lives, that nothing but this area uses.
    pub unsafe fn create(base: *mut u8, len: usize) -> Result<Driver, Error> {
        // SAFETY: as the caller promises.
        let area = unsafe { Area::lay_out(base, len, SLOT_SIZE) }?;
        area.init_rings()?;
        let count = area.layout().slot_count();
        let max_send = area.layout().max_frame();
        let mut d = Driver {
            send: area.consumer(Ring::Send)?,
            sent: area.producer(Ring::Sent)?,
            empty: area.consumer(Ring::Empty)?,
            received: area.producer(Ring::Received)?,
            area,
            held: vec![Held::No; count],
            allowed_flags: 0,
            max_send,
            bell: 0,
        };
        // Look at the two rings the service fills, finding them empty: that asks to be told
        // (note 0008's `consumer_waiting`), so the service's first frames and slots ring the
        // doorbell.
        if d.next_send()?.is_some() || d.next_empty()?.is_some() {
            return Err(Error::Broken("fresh rings weren't empty"));
        }
        Ok(d)
    }

    /// Which send flags the service may now use (`set_help`).
    pub fn allow_flags(&mut self, flags: u32) {
        self.allowed_flags = flags;
    }

    /// The area's layout: where each slot is, for pointing the card at it.
    pub fn layout(&self) -> &Layout {
        self.area.layout()
    }

    /// Refuses frames to send longer than `max` bytes (the card's own largest frame, which
    /// `pbr.net`'s `info` tells the service), as it refuses any other impossible frame.
    pub fn limit_send(&mut self, max: usize) {
        self.max_send = max.clamp(MIN_FRAME, self.area.layout().max_frame());
    }

    /// Takes the doorbell bits gathered since last asked (`to_service::*`).
    pub fn take_doorbell(&mut self) -> u64 {
        core::mem::take(&mut self.bell)
    }

    /// Slots the driver holds now, for sending and for filling.
    pub fn held(&self) -> (usize, usize) {
        let count = |h| self.held.iter().filter(|x| **x == h).count();
        (count(Held::Sending), count(Held::Filling))
    }

    /// Takes the next frame to send, checked. `None` if there is none.
    pub fn next_send(&mut self) -> Result<Option<Send>, Error> {
        let Some(e) = area::pop(&mut self.send)? else { return Ok(None) };
        let (slot, len, flags) = (u16_at(&e, 0), u16_at(&e, 2), u32_at(&e, 4));
        self.take(slot, Held::Sending)?;
        if !(MIN_FRAME..=self.max_send).contains(&usize::from(len)) {
            return Err(Error::Broken("the service sent a frame of an impossible length"));
        }
        if flags & !self.allowed_flags != 0 {
            return Err(Error::Broken("the service asked for help that isn't on"));
        }
        Ok(Some(Send { slot, len, flags }))
    }

    /// Takes the next empty slot to receive into. `None` if there is none.
    pub fn next_empty(&mut self) -> Result<Option<u16>, Error> {
        let Some(e) = area::pop(&mut self.empty)? else { return Ok(None) };
        let slot = u16_at(&e, 0);
        self.take(slot, Held::Filling)?;
        Ok(Some(slot))
    }

    /// Checks that `slot` exists and is the service's, and makes it the driver's.
    fn take(&mut self, slot: u16, how: Held) -> Result<(), Error> {
        match self.held.get(usize::from(slot)) {
            Some(Held::No) => {}
            Some(_) => return Err(Error::Broken("the service lent a slot it had already lent")),
            None => return Err(Error::Broken("the service named a slot that doesn't exist")),
        }
        self.held[usize::from(slot)] = how;
        Ok(())
    }

    /// Gives back a slot the driver holds as `how`.
    fn give(&mut self, slot: u16, how: Held) -> Result<(), Error> {
        if self.held.get(usize::from(slot)) != Some(&how) {
            return Err(Error::NotHeld);
        }
        self.held[usize::from(slot)] = Held::No;
        Ok(())
    }

    /// Gives back a slot taken with [`next_send`](Driver::next_send): `ok` if the card sent it,
    /// not if it refused.
    pub fn sent(&mut self, slot: u16, ok: bool) -> Result<(), Error> {
        self.give(slot, Held::Sending)?;
        let mut e = [0u8; ENTRY_SIZE];
        e[0..2].copy_from_slice(&slot.to_le_bytes());
        e[2..4].copy_from_slice(&u16::from(!ok).to_le_bytes());
        if area::push(&mut self.sent, &e)? {
            self.bell |= to_service::SENT;
        }
        Ok(())
    }

    /// Gives back a slot taken with [`next_empty`](Driver::next_empty), now holding a frame of
    /// `len` bytes that the driver saw at `time` (nanoseconds since start). A length outside
    /// [`MIN_FRAME`] to [`Layout::max_frame`] is [`Error::BadFrame`] and the slot stays the driver's,
    /// to be given to the card again.
    pub fn received(&mut self, slot: u16, len: usize, flags: u32, time: u64) -> Result<(), Error> {
        if !self.area.layout().frame_fits(len) {
            return Err(Error::BadFrame);
        }
        self.give(slot, Held::Filling)?;
        let mut e = [0u8; ENTRY_SIZE];
        e[0..2].copy_from_slice(&slot.to_le_bytes());
        e[2..4].copy_from_slice(&(len as u16).to_le_bytes());
        e[4..8].copy_from_slice(&flags.to_le_bytes());
        e[8..16].copy_from_slice(&time.to_le_bytes());
        if area::push(&mut self.received, &e)? {
            self.bell |= to_service::RECEIVED;
        }
        Ok(())
    }

    /// Copies the frame to send in `s`'s slot into `out` (`s.len` bytes), for a device that
    /// can't read it by DMA itself, and for tests.
    pub fn read_frame(&self, s: &Send, out: &mut [u8]) -> Result<(), Error> {
        if self.held.get(usize::from(s.slot)) != Some(&Held::Sending)
            || out.len() != usize::from(s.len)
        {
            return Err(Error::NotHeld);
        }
        self.area.read_frame(s.slot, out);
        Ok(())
    }

    /// Writes a received frame into a slot taken with [`next_empty`](Driver::next_empty), for
    /// a device that can't write it by DMA itself, and for tests.
    pub fn write_frame(&self, slot: u16, frame: &[u8]) -> Result<(), Error> {
        if self.held.get(usize::from(slot)) != Some(&Held::Filling) {
            return Err(Error::NotHeld);
        }
        if frame.len() > self.area.layout().max_frame() {
            return Err(Error::BadFrame);
        }
        self.area.write_frame(slot, frame);
        Ok(())
    }
}
