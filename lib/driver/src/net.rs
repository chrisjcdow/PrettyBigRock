// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What every network driver shares (docs/design/0037-network-devices.md): serving `pbr.net`,
//! handing out the packet area and the two doorbells, taking them back at each `open`, and
//! moving the area's rings along. A driver supplies only its card, as a [`Card`].
//!
//! **The packet area** is the driver's one buffer (the manifest's `buffers 1 SIZE`; its size,
//! and so how many slots it has, is the driver's choice, and its header says so): DMA memory
//! the device manager made for sharing, which it zeroes but never takes back when the driver
//! ends, so the network service can't be left mapping freed memory. `pbr-netdev` is both sides
//! of it; this module holds the driver's side and the capabilities.
//!
//! **Taking the card over.** Each `open` revokes the copies of the area and the doorbells it
//! gave before (revoking destroys every copy made from a capability, and unmaps the memory
//! wherever it was mapped), stops the card using any slot, and sets up fresh rings. So the
//! newest caller is the only one, and a network service that crashed can always open again.

use crate::Device;
use granite::endpoint::ReplyCap;
use granite::memory::{Mapping, Memory};
use granite::message::Incoming;
use granite::notification::Notification;
use granite::process;
use granite::sys::{perm, rights};
use pbr_interfaces::pbr_net::{self as net, NetError, NetInfo};
use pbr_netdev::{Driver, MAX_AREA, MIN_AREA, to_service};

/// Whether the cable is connected, and how fast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Link {
    /// Connected and working.
    pub up: bool,
    /// Its speed, in megabits a second (0 while down).
    pub megabits: u32,
    /// Both ends can send at once.
    pub full_duplex: bool,
}

/// Counters since the driver started (`pbr.net`'s `counters`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Frames the card sent.
    pub sent: u64,
    /// Frames it received and gave to the service.
    pub received: u64,
    /// Frames it had nowhere to put.
    pub dropped: u64,
    /// Frames the card or the driver refused.
    pub errors: u64,
}

/// What went wrong while moving frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardError {
    /// The service broke the packet area: the rings are dropped until it opens again.
    Ring(pbr_netdev::Error),
    /// The card failed or lied: the driver ends, to be started again (note 0012).
    Device(&'static str),
}

impl From<pbr_netdev::Error> for CardError {
    fn from(e: pbr_netdev::Error) -> Self {
        CardError::Ring(e)
    }
}

/// One network card: what differs between drivers. Every method is called from the driver's
/// one thread, in turn. (A trait is Rust's word for a set of methods a type promises to have,
/// like an interface in other languages.)
pub trait Card {
    /// The card's address, largest frame and the help it can give, and its name for people.
    fn info(&self) -> (NetInfo, &str);

    /// Its link now.
    fn link(&mut self) -> Link;

    /// Which multicast addresses to receive (see `pbr.net`).
    fn set_multicast(&mut self, addresses: &[[u8; 6]], all: bool) -> Result<(), NetError>;

    /// Turns help on or off: `BadArgument` for help [`info`](Card::info) didn't offer.
    fn set_help(&mut self, help: u32) -> Result<(), NetError>;

    /// The counters.
    fn counters(&self) -> Counters;

    /// Stops the card using any slot it was given (its queues emptied, what was in flight
    /// lost), before the rings are set up afresh at an `open`. A card that can't be stopped is
    /// [`CardError::Device`].
    fn forget_slots(&mut self) -> Result<(), CardError>;

    /// Does whatever the card needs: called when it interrupted, when the service rang, and at
    /// [`next_wake`](Card::next_wake). With `ring` (the service has the card open) it gives the
    /// card the frames to send and the empty slots, and gives back what the card finished.
    /// Returns whether the link changed.
    fn pump(&mut self, ring: Option<&mut Driver>) -> Result<bool, CardError>;

    /// When the card next needs [`pump`](Card::pump) without being asked (a link that hasn't
    /// come up, say), on the kernel's clock.
    fn next_wake(&self) -> Option<u64> {
        None
    }
}

/// The driver's side of `pbr.net`, around its card.
pub struct Net<C: Card> {
    card: C,
    dev: Device,
    /// The packet area: the buffer the device manager gave, and our own mapping of it.
    _area: Memory,
    mapping: Mapping,
    /// The copy of the area every copy we hand out is made from, so that revoking it takes them
    /// all back.
    area_shared: Memory,
    /// The doorbell we ring for the service, and its revocable copy.
    to_service: Notification,
    to_service_shared: Notification,
    /// The revocable copy of the doorbell the service rings: our own notification, tied to our
    /// endpoint, so the service's ring arrives like an interrupt.
    to_driver_shared: Notification,
    /// The driver's side of the rings while a service has the card open.
    ring: Option<Driver>,
    /// Whether the area was found broken since the last `open` (said once in the log).
    broken: bool,
}

/// Ends the driver because the card failed, so the device manager starts it again.
fn fail(why: &str) -> ! {
    granite::error!("net: the card failed ({why}); ending so that I am restarted");
    process::exit(3);
}

/// Reports a failed answer (the caller may have gone, which is no fault of ours).
fn answered(r: granite::Result<()>) {
    if let Err(e) = r
        && e != granite::Error::PeerGone
    {
        granite::warn!("net: answer failed: {e}");
    }
}

/// The bus address of the packet area `dev` was given (its one buffer), to start the card with
/// before [`Net::new`] takes the area.
pub fn area_bus(dev: &Device) -> Result<u64, &'static str> {
    match dev.buffers.as_slice() {
        [(_, bus)] => Ok(*bus),
        _ => Err("a network driver needs exactly one buffer, for the packet area"),
    }
}

impl<C: Card> Net<C> {
    /// Takes the packet area from `dev`'s buffers, and `note` (the notification
    /// [`Device::bind_interrupts`] tied to the driver's endpoint) as the doorbell the service
    /// rings. The card was started first, with the area's bus address ([`area_bus`]).
    pub fn new(mut dev: Device, note: &Notification, card: C) -> Result<Self, &'static str> {
        if dev.buffers.len() != 1 {
            return Err("a network driver needs exactly one buffer, for the packet area");
        }
        let (area, _) = dev.buffers.remove(0);
        match area.size() {
            Ok(s) if (MIN_AREA as u64..=MAX_AREA as u64).contains(&s) => {}
            _ => return Err("the packet area is too small or too big"),
        }
        let mapping = area.map(perm::READ_WRITE).map_err(|_| "can't map the packet area")?;
        let copy =
            |h: &granite::Handle| h.duplicate(rights::ALL).map_err(|_| "can't copy a handle");
        let area_shared = Memory(copy(&area.0)?);
        let to_service = Notification::create().map_err(|_| "can't make a notification")?;
        let to_service_shared = Notification(copy(&to_service.0)?);
        let to_driver_shared = Notification(copy(&note.0)?);
        Ok(Net {
            card,
            dev,
            _area: area,
            mapping,
            area_shared,
            to_service,
            to_service_shared,
            to_driver_shared,
            ring: None,
            broken: false,
        })
    }

    /// The card, for the driver's own use.
    pub fn card(&mut self) -> &mut C {
        &mut self.card
    }

    /// Pumps the card and rings the service's doorbell if it asked for it.
    fn run_card(&mut self) {
        let mut bits = 0;
        match self.card.pump(self.ring.as_mut()) {
            Ok(link) => {
                if link {
                    bits |= to_service::LINK;
                }
            }
            Err(CardError::Ring(e)) => {
                if !self.broken {
                    granite::warn!(
                        "net: the service broke the packet area ({e:?}); waiting for it to open again"
                    );
                }
                self.broken = true;
                self.ring = None;
            }
            Err(CardError::Device(why)) => fail(why),
        }
        if let Some(r) = self.ring.as_mut() {
            bits |= r.take_doorbell();
            // The link bit is only for an open service; a doorbell nobody waits on is harmless.
            if bits != 0 {
                let _ = self.to_service.signal(bits);
            }
        }
    }

    /// Hands the area and doorbells to a new caller, taking them back from the last.
    fn take_over(&mut self) -> Result<(Memory, Notification, Notification), NetError> {
        self.ring = None;
        self.broken = false;
        let _ = self.area_shared.0.revoke();
        let _ = self.to_service_shared.0.revoke();
        let _ = self.to_driver_shared.0.revoke();
        if let Err(e) = self.card.forget_slots() {
            match e {
                CardError::Device(why) => fail(why),
                CardError::Ring(_) => return Err(NetError::DeviceError),
            }
        }
        if self.card.set_help(0).is_err() {
            return Err(NetError::DeviceError);
        }
        // SAFETY: the mapping is the whole area, writable, page-aligned, and ours alone until
        // the copies below are handed out (the old ones were just revoked).
        let mut ring =
            unsafe { Driver::create(self.mapping.as_mut_ptr(), self.mapping.len() as usize) }
                .map_err(|_| NetError::DeviceError)?;
        // A frame longer than the card sends is refused like any impossible one.
        ring.limit_send(self.card.info().0.max_frame as usize);
        let area = self
            .area_shared
            .0
            .duplicate(rights::READ | rights::WRITE | rights::MAP | rights::TRANSFER)
            .map_err(|_| NetError::DeviceError)?;
        // The service may wait on its doorbell, and only ring ours. It may ring its own too
        // (and copy it to do so): its card thread is woken through it by the service's main
        // thread, and by the kernel when this driver goes (note 0038, Changes, 17 December).
        // Only the service waits on it, so that wakes nobody else.
        let to_service = self
            .to_service_shared
            .0
            .duplicate(rights::WAIT | rights::SIGNAL | rights::DUPLICATE | rights::TRANSFER)
            .map_err(|_| NetError::DeviceError)?;
        let to_driver = self
            .to_driver_shared
            .0
            .duplicate(rights::SIGNAL | rights::TRANSFER)
            .map_err(|_| NetError::DeviceError)?;
        self.ring = Some(ring);
        Ok((Memory(area), Notification(to_service), Notification(to_driver)))
    }
}

impl<C: Card> net::Server for Net<C> {
    fn info(&mut self, reply: net::info::Reply) {
        let (info, model) = self.card.info();
        answered(reply.ok(&info, model));
    }

    fn open(&mut self, reply: net::open::Reply) {
        match self.take_over() {
            Ok((area, to_service, to_driver)) => {
                answered(reply.ok(area, to_service, to_driver));
                granite::debug!("net: opened");
            }
            Err(e) => answered(reply.err(e)),
        }
    }

    fn link(&mut self, reply: net::link::Reply) {
        let l = self.card.link();
        answered(reply.ok(l.up, l.megabits, l.full_duplex));
    }

    fn set_multicast(
        &mut self,
        addresses: alloc::vec::Vec<[u8; 6]>,
        all: bool,
        reply: net::set_multicast::Reply,
    ) {
        answered(match self.card.set_multicast(&addresses, all) {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn set_help(&mut self, help: u32, reply: net::set_help::Reply) {
        let r = self.card.set_help(help);
        if r.is_ok()
            && let Some(ring) = self.ring.as_mut()
        {
            // Only asking the card to fill in checksums is a send flag.
            ring.allow_flags(help & net::HELP_FILL_CHECKSUMS);
        }
        answered(match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.err(e),
        });
    }

    fn counters(&mut self, reply: net::counters::Reply) {
        let c = self.card.counters();
        answered(reply.ok(c.sent, c.received, c.dropped, c.errors));
    }
}

impl<C: Card> crate::Service for Net<C> {
    fn call(&mut self, msg: Incoming, buffer: &[u8], reply: ReplyCap) {
        if crate::debug::enabled(&self.dev.args) && crate::debug::is_debug(&msg) {
            crate::debug::dispatch(msg, buffer, reply);
        } else if let Some((_, reply)) = net::dispatch(self, msg, buffer, reply) {
            granite::interface::unknown(reply);
        }
    }

    // An interrupt, or the service's doorbell: they share one notification, so either way the
    // card and the rings are looked at.
    fn signal(&mut self, _bits: u64) {
        self.run_card();
        for i in 0..self.dev.irqs.len() {
            self.dev.acknowledge(i);
        }
    }

    fn next_wake(&self) -> Option<u64> {
        self.card.next_wake()
    }

    fn wake(&mut self) {
        self.run_card();
    }
}
