// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Finding the network cards and keeping them found (docs/design/0038-network-stack.md,
//! sections 1 and 9; the cards themselves are note 0037's).
//!
//! The network service owns no hardware. The device manager starts a driver program for each
//! card (note 0011); this module asks it, through `pbr.devices`, for every device of class
//! network, and opens each with `pbr.net`, which hands over the card's **packet area** (the
//! memory frames move through) and two **doorbells** (notifications: one each way). It finds
//! the device manager through its supervisor, the root program (`pbr.supervisor.lookup`).
//!
//! The service's stack runs on one thread, the main one (section 9). But an endpoint can have
//! only one notification bound to it, and every card has a doorbell of its own, made by its
//! driver. So each card gets a small thread here (a [`Card`]) that waits on the card's doorbell
//! and wakes the main thread, and that also makes every call to the driver (asking about the
//! link, setting the multicast filter). A driver that stops answering then holds up only its
//! own card's thread, never the stack.
//!
//! The threads only *tell the main thread* what they find, through the [`Shared`] queue, and
//! wake it by signalling the notification bound to its endpoint.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use granite::endpoint::Endpoint;
use granite::interface::CallError;
use granite::lock::Lock;
use granite::memory::Memory;
use granite::notification::Notification;
use granite::sys::rights;
use granite::thread::{self, JoinHandle};
use granite::{Error, time};
use pbr_interfaces::pbr_devices::{self as devices, DeviceClass, DeviceState, DevicesError};
use pbr_interfaces::pbr_net as net;
use pbr_interfaces::pbr_supervisor::{self as supervisor, SupervisorError};
use pbr_netdev::to_service;

/// How long one call to the device manager or a driver may take.
const CALL_MS: u64 = 5_000;
/// How often the watcher looks at the device list while the device manager isn't signalling
/// changes (it does once watched; note 0029, section 7), and how often it looks anyway.
const CHECK_MS: u64 = 1_000;
const SLOW_MS: u64 = 10_000;
/// How many times opening one card may fail before it is left alone until the list changes.
const MAX_TRIES: u32 = 5;
/// The most cards this service drives. More are left alone, and the log says so.
pub const MAX_CARDS: usize = 16;

/// Bits on a card's own doorbell beyond what the driver rings (`pbr_netdev::to_service`): the
/// main thread asks the card's thread for something (`REQUEST`), and the kernel says the driver
/// has gone (`DRIVER_GONE`, through `watch_receiver`).
const REQUEST: u64 = 1 << 62;
const DRIVER_GONE: u64 = 1 << 63;

/// The bit, on the main thread's notification, that means "look at the queue and the cards".
pub const WAKE: u64 = 1 << 63;

/// Asks a card's thread to end (the main thread found the packet area broken); the watcher
/// then opens the card afresh.
pub fn stop(o: &Notification, flags: &Flags) {
    flags.stop.store(true, Ordering::Release);
    let _ = o.signal(REQUEST);
}

/// What a card's thread and the main thread share about the card.
pub struct Flags {
    /// The driver rang to say frames were sent or received: the main thread looks.
    pub frames: AtomicBool,
    /// The multicast addresses the main thread wants the card to receive, waiting to be set.
    pub multicast: Lock<Option<Vec<[u8; 6]>>>,
    /// Asked of the thread: end.
    stop: AtomicBool,
    /// Set by the thread as it ends.
    done: AtomicBool,
}

impl Flags {
    fn new() -> Flags {
        Flags {
            frames: AtomicBool::new(false),
            multicast: Lock::new(None),
            stop: AtomicBool::new(false),
            done: AtomicBool::new(false),
        }
    }
}

/// What the other threads tell the main thread. `key` is this module's number for one opening
/// of a card, new each time.
pub enum Message {
    /// A card was opened: its packet area to map, and the doorbells.
    Opened(Opened),
    /// A card's link changed.
    Link { key: u32, up: bool, megabits: u32 },
    /// A card has gone: its driver ended, or the device manager did. Its key means nothing
    /// afterwards.
    Gone { key: u32 },
}

/// A card just opened.
pub struct Opened {
    pub key: u32,
    /// The device manager's number for it, which stays the same while its driver restarts.
    pub device: u32,
    pub model: String,
    pub mac: [u8; 6],
    /// The largest frame it carries, without Ethernet's checksum.
    pub max_frame: u32,
    pub area: Memory,
    /// Rung by the service to tell the driver about frames and slots.
    pub to_driver: Notification,
    /// The card's own doorbell, for the main thread to ring with requests ([`Card::request`]).
    pub to_thread: Notification,
    pub flags: Arc<Flags>,
    pub up: bool,
    pub megabits: u32,
}

/// Asks a card's thread to set the card's multicast filter to `macs`.
pub fn set_multicast(o: &Notification, flags: &Flags, macs: Vec<[u8; 6]>) {
    *flags.multicast.lock() = Some(macs);
    let _ = o.signal(REQUEST);
}

/// What the threads share with the main thread: the queue of messages.
///
/// Rust only lets a value be shared between threads in ways that cannot go wrong: an `Arc<T>`
/// is a pointer to a `T` that several threads own together, freed when the last owner lets go;
/// a [`Lock`] lets one thread at a time use the value inside it; an `AtomicBool` is a flag
/// threads read and change without a lock, one indivisible step at a time.
pub struct Shared {
    queue: Lock<VecDeque<Message>>,
    /// Bound to the main thread's endpoint.
    wake: Notification,
}

impl Shared {
    /// An empty queue, waking the main thread through `wake`.
    pub fn new(wake: Notification) -> Arc<Shared> {
        Arc::new(Shared { queue: Lock::new(VecDeque::new()), wake })
    }

    fn push(&self, m: Message) {
        self.queue.lock().push_back(m);
        self.poke();
    }

    /// Wakes the main thread.
    fn poke(&self) {
        // If this fails the main thread has gone, and nobody needs waking.
        let _ = self.wake.signal(WAKE);
    }

    /// Takes everything queued so far, in order.
    pub fn take(&self) -> VecDeque<Message> {
        core::mem::take(&mut *self.queue.lock())
    }
}

/// Whether a call failed because what it called has gone.
fn lost<E>(e: &CallError<E>) -> bool {
    matches!(e, CallError::Call(Error::PeerGone | Error::Revoked | Error::BadHandle))
}

/// One card being driven: its thread, and what the watcher knows of it.
struct Running {
    device: u32,
    flags: Arc<Flags>,
    thread: JoinHandle,
}

/// The device manager and the cards found through it: the watcher thread's state.
pub struct Watcher {
    supervisor: supervisor::Client,
    devmgr: Option<devices::Client>,
    /// Signalled by the device manager when its list changes, once `watching`.
    note: Option<Notification>,
    watching: bool,
    running: Vec<Running>,
    /// How many times each card has failed to open; at [`MAX_TRIES`] it is left alone.
    tries: Vec<(u32, u32)>,
    next_key: u32,
    shared: Arc<Shared>,
    /// The last problem reported, so the same one isn't reported every second.
    problem: Option<String>,
}

impl Watcher {
    pub fn new(supervisor: supervisor::Client, shared: Arc<Shared>) -> Watcher {
        Watcher {
            supervisor,
            devmgr: None,
            note: Notification::create().ok(),
            watching: false,
            running: Vec::new(),
            tries: Vec::new(),
            next_key: 1,
            shared,
            problem: None,
        }
    }

    /// The watcher thread's work, for ever: forget cards whose threads have ended, and open
    /// every card that is running and not open. A card whose driver is still starting is found
    /// by a later look, so nothing waits at start-up.
    pub fn watch(mut self) {
        loop {
            self.reap();
            self.look();
            let ms = if self.watching { SLOW_MS } else { CHECK_MS };
            match &self.note {
                Some(n) => {
                    let _ = n.wait(time::after_ms(ms));
                }
                None => time::sleep_ms(ms),
            }
        }
    }

    fn report(&mut self, problem: String) {
        if self.problem.as_ref() != Some(&problem) {
            granite::warn!("net: {problem}");
            self.problem = Some(problem);
        }
    }

    /// Joins the card threads that have ended.
    fn reap(&mut self) {
        let mut i = 0;
        while i < self.running.len() {
            if self.running[i].flags.done.load(Ordering::Acquire) {
                let r = self.running.swap_remove(i);
                // (The thread has finished, so this doesn't wait.)
                let _ = r.thread.join();
            } else {
                i += 1;
            }
        }
    }

    /// The device manager has gone; the numbers it gave mean nothing to the next one. Each
    /// card's thread notices its driver going by itself; they are told to end anyway.
    fn devmgr_gone(&mut self) {
        granite::warn!("net: the device manager has gone; looking for it again.");
        self.devmgr = None;
        self.watching = false;
        self.tries.clear();
        for r in &self.running {
            r.flags.stop.store(true, Ordering::Release);
        }
    }

    fn connect(&mut self) -> bool {
        match self.supervisor.lookup("devices") {
            Ok(h) => {
                let mut client = devices::Client::new(Endpoint(h));
                client.set_timeout_ms(CALL_MS);
                self.devmgr = Some(client);
                true
            }
            Err(CallError::Service(SupervisorError::NotReady)) => false,
            Err(e) => {
                self.report(format!("can't find the device manager: {e}"));
                false
            }
        }
    }

    /// Looks at the device list once and opens every network card that is running and not
    /// open.
    fn look(&mut self) {
        if self.devmgr.is_none() && !self.connect() {
            return;
        }
        if !self.watching
            && let (Some(client), Some(n)) = (&self.devmgr, &self.note)
            && let Ok(copy) = n.0.duplicate(rights::SIGNAL | rights::TRANSFER)
        {
            self.watching = client.watch(Notification(copy), 1).is_ok();
        }
        let listed = match &self.devmgr {
            Some(client) => client.list_all(),
            None => return,
        };
        let list = match listed {
            Ok(list) => list,
            Err(e) => {
                if lost(&e) {
                    self.devmgr_gone();
                } else {
                    self.report(format!("can't list devices: {e}"));
                }
                return;
            }
        };
        self.problem = None;
        for d in list.iter().filter(|d| d.kind == DeviceClass::Network) {
            let tries = self.tries.iter().find(|t| t.0 == d.id).map_or(0, |t| t.1);
            if d.state != DeviceState::Running
                || tries >= MAX_TRIES
                || self.running.iter().any(|r| r.device == d.id)
            {
                continue;
            }
            if self.running.len() >= MAX_CARDS {
                self.report(format!(
                    "more than {MAX_CARDS} network cards; {} is left alone",
                    d.name
                ));
                continue;
            }
            match self.open(d.id) {
                Ok(()) => self.tries.retain(|t| t.0 != d.id),
                Err(None) => {}
                Err(Some(why)) => {
                    granite::warn!("net: can't use {}: {why}", d.name);
                    match self.tries.iter_mut().find(|t| t.0 == d.id) {
                        Some(t) => t.1 += 1,
                        None => self.tries.push((d.id, 1)),
                    }
                }
            }
        }
    }

    /// Opens card `device` and starts its thread. `Err(None)`: not ready, try at the next look.
    fn open(&mut self, device: u32) -> Result<(), Option<String>> {
        let opened = match &self.devmgr {
            Some(c) => c.open(device),
            None => return Err(None),
        };
        let ep = match opened {
            Ok(h) => Endpoint(h),
            Err(CallError::Service(DevicesError::NotReady)) => return Err(None),
            Err(e) if lost(&e) => {
                self.devmgr_gone();
                return Err(None);
            }
            Err(e) => return Err(Some(format!("the device manager: {e}"))),
        };
        let fail = |what: &str, e: CallError<net::NetError>| {
            if lost(&e) { None } else { Some(format!("{what}: {e}")) }
        };
        let mut client = net::Client::new(ep);
        client.set_timeout_ms(CALL_MS);
        let info = client.info().map_err(|e| fail("asking what it is", e))?;
        let link = client.link().map_err(|e| fail("asking about its link", e))?;
        let o = client.open().map_err(|e| fail("opening it", e))?;
        // The card's thread waits on its doorbell; the kernel rings it too when the driver's
        // endpoint loses its last receiver (note 0019, section 2): the driver has gone.
        let doorbell = o.to_service;
        client
            .endpoint()
            .watch_receiver(&doorbell, DRIVER_GONE)
            .map_err(|e| Some(format!("watching the driver: {e}")))?;
        let to_thread = Notification(
            doorbell
                .0
                .duplicate(rights::SIGNAL)
                .map_err(|e| Some(format!("copying its doorbell: {e}")))?,
        );
        let key = self.next_key;
        self.next_key = self.next_key.wrapping_add(1).max(1);
        let flags = Arc::new(Flags::new());
        // The main thread hears of the card before anything its thread says about it.
        self.shared.push(Message::Opened(Opened {
            key,
            device,
            model: String::from(info.model.trim()),
            mac: info.info.address,
            max_frame: info.info.max_frame,
            area: o.area,
            to_driver: o.to_driver,
            to_thread,
            flags: flags.clone(),
            up: link.up,
            megabits: link.megabits,
        }));
        let card =
            Card { key, client, doorbell, flags: flags.clone(), shared: self.shared.clone() };
        // `move ||` makes a closure that takes what it uses with it: how a thread is given its
        // card.
        match thread::spawn(move || card.run()) {
            Ok(thread) => {
                self.running.push(Running { device, flags, thread });
                Ok(())
            }
            Err(e) => {
                self.shared.push(Message::Gone { key });
                Err(Some(format!("starting a thread: {e}")))
            }
        }
    }
}

/// One card's thread: it waits on the card's doorbell, passes on what the driver rang, and
/// makes the driver calls the main thread asks for.
struct Card {
    key: u32,
    client: net::Client,
    doorbell: Notification,
    flags: Arc<Flags>,
    shared: Arc<Shared>,
}

impl Card {
    fn run(self) {
        loop {
            // A slow look now and then, so a stop asked by the watcher is seen.
            let bits = match self.doorbell.wait(time::after_ms(SLOW_MS)) {
                Ok(b) => b,
                Err(Error::TimedOut) => 0,
                // The doorbell stopped working: the driver took it back.
                Err(_) => break,
            };
            if bits & DRIVER_GONE != 0 || self.flags.stop.load(Ordering::Acquire) {
                break;
            }
            if bits & (to_service::SENT | to_service::RECEIVED) != 0 {
                self.flags.frames.store(true, Ordering::Release);
                self.shared.poke();
            }
            if bits & to_service::LINK != 0 {
                match self.client.link() {
                    Ok(l) => self.shared.push(Message::Link {
                        key: self.key,
                        up: l.up,
                        megabits: l.megabits,
                    }),
                    Err(e) if lost(&e) => break,
                    Err(e) => granite::warn!("net: asking a card about its link: {e}"),
                }
            }
            if bits & REQUEST != 0 {
                let want = self.flags.multicast.lock().take();
                if let Some(macs) = want {
                    // More than the card's filter holds: every multicast frame, and the stack
                    // drops what isn't for it.
                    let all = macs.len() > 32;
                    let list = if all { &[][..] } else { &macs[..] };
                    match self.client.set_multicast(list, all) {
                        Ok(()) => {}
                        Err(e) if lost(&e) => break,
                        Err(e) => granite::warn!("net: setting a card's multicast filter: {e}"),
                    }
                }
            }
        }
        self.shared.push(Message::Gone { key: self.key });
        self.flags.done.store(true, Ordering::Release);
    }
}
