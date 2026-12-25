// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The network service (docs/design/0038-network-stack.md): the one program that drives the
//! network. It opens every network card (`cards.rs`), runs the protocols of `lib/net` over
//! them (addresses from DHCP and router advertisements, names from DNS, the time from NTP),
//! and serves the network to apps as capabilities: `pbr.network` for what an app may do,
//! `pbr.socket` for each connection or port it opens (`serve.rs`).
//!
//! **One thread runs everything** (section 9): this one, in a loop. It sleeps in the kernel
//! until a call comes, a doorbell rings or a timer is due; then it takes frames from the cards,
//! hands them to the stack, sends what the stack answers, wakes the apps whose sockets changed,
//! and sleeps again. The stack itself does no I/O ("sans-I/O": note 0038, decision 1); this
//! file is the I/O. The other threads (one watching for cards, one for each card) only wake
//! this one.
//!
//! **Who may do what** is decided by the *badge* on the capability a call arrives through: a
//! number the kernel attaches when the capability is made and shows the service with every
//! call, which the caller can't change (note 0006, section 5):
//! - [`CONTROL`]: `pbr.network.control`, held by the users service (for the sandbox managers)
//!   and the self-test, which asks for grants;
//! - a **grant**'s badge: `pbr.network`, one per app, with the level and ports it may use;
//! - a **socket**'s badge: `pbr.socket`, one per connection or port.
//!
//! Grants and sockets have *watched* badges (note 0013): when the last capability carrying one
//! is gone, the kernel tells this service, which closes what belonged to it.

#![no_std]
#![no_main]

extern crate alloc;

mod cards;
mod rings;
mod serve;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use cards::{Message, Opened, Shared, Watcher};
use core::cell::RefCell;
use core::sync::atomic::Ordering;
use granite::endpoint::{Endpoint, Event as Received};
use granite::memory::Mapping;
use granite::notification::Notification;
use granite::process::role;
use granite::sys::{self, perm, rights};
use granite::{Error, Handle, thread, time};
use pbr_interfaces::pbr_supervisor as supervisor;
use pbr_net::dns::{QueryId, Resolver};
use pbr_net::ntp::Ntp;
use pbr_net::nts::Nts;
use pbr_net::stack::{CardId, Event, LOOPBACK, Stack};
use pbr_net::time::{Time, earliest};
use pbr_net::{IpAddr, Mac};
use pbr_netdev::Client;

granite::main!(main);

/// The badge of `pbr.network.control` (the root program's lookup table gives the same number:
/// `services/root/src/supervisor.rs`).
pub const CONTROL: u64 = 1;
/// The top byte of a badge says what it is for; the rest counts up and is never reused.
const GRANT: u64 = 1 << 56;
const SOCKET: u64 = 2 << 56;
const KIND_MASK: u64 = 0xff << 56;
/// How many doorbell bits apps' sockets share (bits 0 to 59 of the bound notification; bit 63
/// is the cards' [`cards::WAKE`]).
const BUCKETS: u64 = 60;
/// The most frames taken from one card before everything else gets a turn.
const FRAMES_AT_ONCE: usize = 256;
/// How long to wait to look the pool's NTP servers up again when a lookup failed.
const NTP_LOOKUP_RETRY: pbr_net::time::Duration = pbr_net::time::Duration::secs(600);
/// Where the time comes from beside the servers DHCP names (note 0038, section 8). (The one of
/// the pool's names that has IPv6 addresses too.)
const NTP_POOL: &str = "2.pool.ntp.org";
/// How many plain servers there should be: DHCP's, and then the pool's up to this many, so that
/// there are enough to outvote a wrong one and to step a clock no certificate can be checked by.
const PLAIN_SERVERS: usize = 4;
/// How often the pool is asked again: its servers come and go.
const NTP_POOL_AGAIN: pbr_net::time::Duration = pbr_net::time::Duration::secs(24 * 3600);
/// The servers whose time can be proved (NTS), asked whatever DHCP says: two, by different
/// operators, since a large change to the clock needs both, or one and a plain server (note
/// 0039, section 7, which also says why these).
const NTS_SERVERS: &[&str] = &["time.cloudflare.com", "nts.netnod.se"];
/// How long after the network comes up plain servers must wait for those before they may step
/// the clock themselves. (Longer than a server's first try can take, addresses and all.)
const NTS_FIRST: pbr_net::time::Duration = pbr_net::time::Duration::secs(20);
/// How often the stack's random numbers are seeded afresh.
const RESEED: pbr_net::time::Duration = pbr_net::time::Duration::secs(300);

// A TLS handshake's post-quantum key exchange works on arrays of tens of kilobytes, more than
// the usual 256 KiB leaves room for beside everything else.
granite::stack_size!(1 << 20);

fn main(mut start: granite::Start) -> i32 {
    match run(&mut start) {
        Ok(()) => 0,
        Err(e) => {
            granite::error!("net: {e}");
            1
        }
    }
}

fn run(start: &mut granite::Start) -> Result<(), String> {
    // Role `OWN`: the endpoint this service answers on. Role `PARENT`: `pbr.supervisor`, the
    // root program, which finds the device manager for us. Role `CLOCK`: the machine
    // capability with only the right to adjust the wall clock (note 0038, section 8).
    let endpoint = Endpoint(start.take(role::OWN).ok_or("started without an endpoint to serve")?);
    let mut parent = supervisor::Client::new(Endpoint(
        start.take(role::PARENT).ok_or("started without a supervisor")?,
    ));
    parent.set_timeout_ms(10_000);
    let clock = start.take(role::CLOCK);
    if clock.is_none() {
        granite::warn!("net: started without the clock; NTP will only watch it.");
    }

    // The notification bound to the endpoint wakes the loop below as a call would. Bind it
    // before anything can signal it, so no signal is missed.
    let wake = Notification::create().map_err(|e| format!("making a notification: {e}"))?;
    endpoint.bind(&wake).map_err(|e| format!("binding a notification: {e}"))?;
    let for_cards = wake.0.duplicate(rights::SIGNAL).map_err(|e| format!("copying: {e}"))?;
    let shared = Shared::new(Notification(for_cards));
    let for_watcher = shared.clone();
    // The watcher is made on its own thread: it will hold the card threads' handles, which
    // can't be passed between threads. (It never ends, so it is never joined.)
    let _watcher = thread::spawn(move || Watcher::new(parent, for_watcher).watch())
        .map_err(|e| format!("starting a thread: {e}"))?;

    // The stack's secrets (TCP's first sequence numbers, SYN cookies, stable IPv6 addresses)
    // and its choices (ports, DNS question numbers) come from the kernel's random numbers
    // (note 0036).
    let mut seed = [0u8; 32];
    granite::random::fill(&mut seed);
    let nts = nts(start.args())?;
    let mut service = Service::new(Stack::new(seed), endpoint, wake, shared, clock, nts);
    granite::info!("net: running.");
    service.serve()
}

/// Key establishment with the NTS servers: the usual ones, checked against Mozilla's roots, or
/// those the root program names. It does so in the self-test, whose network isn't the internet:
/// `nts=NAME,NAME`, and `nts-ca=` the one certificate authority to trust for them instead, its
/// bytes in hexadecimal.
fn nts(args: &str) -> Result<Nts, String> {
    let arg = |name: &str| args.split_whitespace().find_map(|w| w.strip_prefix(name));
    let names: Vec<&str> = match arg("nts=") {
        Some(names) => names.split(',').collect(),
        None => NTS_SERVERS.to_vec(),
    };
    let ca: Option<&'static [u8]> = match arg("nts-ca=") {
        None => None,
        Some(hex) => {
            let byte = |at| hex.get(at..at + 2).and_then(|h| u8::from_str_radix(h, 16).ok());
            let der: Option<Vec<u8>> = (0..hex.len()).step_by(2).map(byte).collect();
            // (Kept for as long as the service runs, which is what `leak` says.)
            Some(der.ok_or("nts-ca isn't hexadecimal")?.leak())
        }
    };
    if let Some(der) = ca {
        // Checked here, once, so that a mistake is heard of.
        pbr_x509::cert::Certificate::parse_root(der).map_err(|e| format!("nts-ca: {e:?}"))?;
    }
    let config = move || {
        let roots = match ca.map(pbr_x509::cert::Certificate::parse_root) {
            Some(Ok(ca)) => vec![pbr_x509::path::TrustAnchor::from_certificate(&ca)],
            Some(Err(_)) => Vec::new(), // never: it was checked above
            None => pbr_x509::roots::mozilla(),
        };
        let mut config = pbr_tls::stream::TlsStream::config(roots);
        config.alpn = Some(pbr_net::wire::nts::ALPN);
        config
    };
    Ok(Nts::new(&names, alloc::boxed::Box::new(config)))
}

/// One card, opened.
struct Card {
    /// The watcher's number for this opening.
    key: u32,
    /// The stack's number for the card, kept while its driver restarts.
    id: CardId,
    model: String,
    mac: Mac,
    /// Whether it has a link, and its speed in megabits a second (0 if it doesn't say), for
    /// `status` (`pbr.network.control`).
    up: bool,
    megabits: u32,
    client: Client,
    /// The packet area: kept so it stays mapped while `client` uses it.
    _mapping: Mapping,
    to_driver: Notification,
    to_thread: Notification,
    flags: Arc<cards::Flags>,
    /// The multicast addresses last asked of the card.
    multicast: Vec<Mac>,
    /// Its addresses as last written to the log, so news that changes nothing (a router's
    /// advertisement repeating what it said, a lease renewed) isn't logged again.
    logged: String,
}

/// One app's grant (`pbr.network`).
struct Grant {
    level: serve::Level,
    ports: Vec<u16>,
    /// The copy of the service's notification this grant's sockets ring, revoked with it.
    doorbell: Notification,
    /// Its sockets' badges.
    sockets: BTreeSet<u64>,
}

/// Who is waiting for a lookup.
enum Asker {
    App(pbr_interfaces::pbr_network::resolve::Reply),
    /// A connection being made (by its number in `connects`).
    Connect(u64),
    /// The NTP servers' addresses.
    Ntp,
    /// An NTS server's, by its number.
    Nts(usize),
}

/// Something due at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Timer {
    /// A socket's waiting `receive` or `accept` gives up.
    Wait(u64),
    /// A connection being made gives up, or tries its next address.
    Connect(u64),
}

/// The service: the stack and everything around it, all on the main thread.
struct Service {
    stack: Stack,
    resolver: Resolver,
    ntp: Ntp,
    nts: Nts,
    /// Until when plain NTP servers wait for those that give proof; `None` until there is a
    /// network.
    nts_first_until: Option<Time>,
    /// The DNS servers last seen, to notice when they change.
    dns: Vec<IpAddr>,
    endpoint: Endpoint,
    /// Bound to the endpoint; grants' doorbells are copies of it.
    wake: Notification,
    shared: Arc<Shared>,
    /// The machine capability with `CLOCK`, if we were given it.
    clock: Option<Handle>,
    cards: Vec<Card>,
    /// The stack's card for each device the device manager named.
    card_ids: BTreeMap<u32, CardId>,
    grants: BTreeMap<u64, Grant>,
    sockets: BTreeMap<u64, serve::Socket>,
    /// Sockets by doorbell bit: the ones to look at when an app rings it.
    buckets: Vec<BTreeSet<u64>>,
    by_tcp: BTreeMap<pbr_net::stack::TcpId, u64>,
    by_udp: BTreeMap<pbr_net::stack::UdpId, u64>,
    by_listener: BTreeMap<pbr_net::stack::ListenerId, u64>,
    pings: BTreeMap<pbr_net::stack::PingId, pbr_interfaces::pbr_network::ping::Reply>,
    lookups: BTreeMap<QueryId, Asker>,
    connects: BTreeMap<u64, serve::Connect>,
    /// Connections being tried, by the connection being made they belong to.
    attempts: BTreeMap<pbr_net::stack::TcpId, u64>,
    timers: BTreeSet<(Time, Timer)>,
    /// Sockets whose app should be woken (their rings said so).
    dirty: Rc<RefCell<Vec<u64>>>,
    /// Counts up for badges and connection numbers; never reused.
    next: u64,
    /// The plain NTP servers DHCP names now, the pool's, and when to look those up.
    ntp_dhcp: Vec<IpAddr>,
    ntp_pool: Vec<IpAddr>,
    ntp_lookup_at: Option<Time>,
    /// A frame's worth of buffer, for receiving.
    frame: Vec<u8>,
    /// When to seed the stack's random numbers afresh.
    reseed_at: Time,
    /// Something is left over (frames from a busy card): don't sleep.
    again: bool,
}

impl Service {
    fn new(
        stack: Stack,
        endpoint: Endpoint,
        wake: Notification,
        shared: Arc<Shared>,
        clock: Option<Handle>,
        nts: Nts,
    ) -> Service {
        let mut ntp = Ntp::default();
        ntp.built(i128::from(pbr_tls::stream::built()) * 1_000_000_000);
        Service {
            stack,
            resolver: Resolver::default(),
            ntp,
            nts,
            nts_first_until: None,
            dns: Vec::new(),
            endpoint,
            wake,
            shared,
            clock,
            cards: Vec::new(),
            card_ids: BTreeMap::new(),
            grants: BTreeMap::new(),
            sockets: BTreeMap::new(),
            buckets: vec![BTreeSet::new(); BUCKETS as usize],
            by_tcp: BTreeMap::new(),
            by_udp: BTreeMap::new(),
            by_listener: BTreeMap::new(),
            pings: BTreeMap::new(),
            lookups: BTreeMap::new(),
            connects: BTreeMap::new(),
            attempts: BTreeMap::new(),
            timers: BTreeSet::new(),
            dirty: Rc::new(RefCell::new(Vec::new())),
            next: 1,
            ntp_dhcp: Vec::new(),
            ntp_pool: Vec::new(),
            ntp_lookup_at: None,
            frame: vec![0u8; pbr_netdev::MAX_SLOT_SIZE],
            again: false,
            reseed_at: Self::now(),
        }
    }

    /// The monotonic clock, as the stack counts time.
    fn now() -> Time {
        Time(time::now())
    }

    /// A number never used before.
    fn fresh(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Serves for ever.
    fn serve(&mut self) -> Result<(), String> {
        let mut buffer = vec![0u8; serve::REQUEST_BUFFER];
        loop {
            let deadline = self.work();
            let deadline =
                if self.again { time::NOW } else { deadline.map_or(time::FOREVER, |t| t.0) };
            match self.endpoint.receive(&mut buffer, deadline) {
                Ok(Received::Call(msg, reply)) => self.call(msg, &buffer, reply),
                Ok(Received::Signal(bits)) => self.signal(bits),
                Ok(Received::Gone(badge)) => self.gone(badge),
                Err(Error::TimedOut) => {}
                Err(e) => {
                    granite::warn!("net: receive failed: {e}");
                    time::sleep_ms(10);
                }
            }
        }
    }

    /// Does everything that is ready, and answers when something is next due.
    fn work(&mut self) -> Option<Time> {
        self.again = false;
        self.reseed(Self::now());
        self.messages();
        self.receive_frames();
        let mut due;
        // Polling and handling events can each make work for the other (a lookup finishing
        // starts a connection, whose first segment is a frame); go round until nothing is left.
        let mut rounds = 0;
        loop {
            let now = Self::now();
            let wall = time::wall_now().map_or(0, i128::from);
            due = self.stack.poll(now);
            due = earliest(due, self.resolver.poll(&mut self.stack, now));
            self.timers_due(now);
            self.ntp_lookup(now);
            // (Before the NTP client, which may be given a server to ask at once.)
            due = earliest(due, self.nts_work(now));
            due = earliest(due, self.ntp.poll(&mut self.stack, wall, now));
            let busy = self.events(now) | self.lookups_finished(now) | self.transmit(now);
            rounds += 1;
            self.again |= busy && rounds >= 16;
            if !busy || rounds >= 16 {
                break;
            }
        }
        if self.adjust_clock() {
            due = Some(Self::now());
        }
        self.wake_apps();
        due = earliest(due, self.timers.first().map(|t| t.0));
        due = earliest(due, self.ntp_lookup_at);
        due
    }

    /// Mixes fresh random bytes into the stack's generator every so often, whenever there is work
    /// to do anyway: two copies of a virtual machine would otherwise go on choosing the same ports
    /// and numbers for ever (note 0036, decision 7).
    fn reseed(&mut self, now: Time) {
        if now < self.reseed_at {
            return;
        }
        self.reseed_at = now + RESEED;
        let mut seed = [0u8; 32];
        granite::random::fill(&mut seed);
        self.stack.add_random(&seed);
    }

    /// Handles what the card threads queued.
    fn messages(&mut self) {
        for m in self.shared.take() {
            match m {
                Message::Opened(o) => self.opened(o),
                Message::Link { key, up, megabits } => {
                    if let Some(c) = self.cards.iter_mut().find(|c| c.key == key) {
                        (c.up, c.megabits) = (up, megabits);
                        let id = c.id;
                        if up && megabits > 0 {
                            granite::info!("net: {}: link up at {megabits} Mbit/s.", c.model);
                        } else if up {
                            granite::info!("net: {}: link up.", c.model);
                        } else {
                            granite::info!("net: {}: link down.", c.model);
                        }
                        self.stack.set_link(id, up, Self::now());
                    }
                }
                Message::Gone { key } => {
                    if let Some(at) = self.cards.iter().position(|c| c.key == key) {
                        let c = self.cards.remove(at);
                        granite::info!("net: {} has gone.", c.model);
                        self.stack.set_link(c.id, false, Self::now());
                    }
                }
            }
        }
    }

    /// A card was opened: map its packet area and start using it.
    fn opened(&mut self, o: Opened) {
        let model = o.model.clone();
        match self.attach(o) {
            Ok(()) => {}
            Err(e) => granite::warn!("net: can't use {model}: {e}"),
        }
    }

    fn attach(&mut self, o: Opened) -> Result<(), String> {
        let mapping = o.area.map(perm::READ_WRITE).map_err(|e| format!("mapping its area: {e}"))?;
        // SAFETY: the mapping is the packet area, readable and writable, and is kept in the
        // same `Card` as the client for as long as it lives. (The driver could take the area
        // back only by being opened again, which only this service does.)
        let mut client = unsafe { Client::attach(mapping.as_mut_ptr(), mapping.len() as usize) }
            .map_err(|e| format!("its packet area: {e:?}"))?;
        client.fill().map_err(|e| format!("lending slots: {e:?}"))?;
        let bits = client.take_doorbell();
        if bits != 0 {
            let _ = o.to_driver.signal(bits);
        }
        // The stack's IP payload is the frame less Ethernet's 14-byte header.
        let mtu = (o.max_frame as usize).saturating_sub(14);
        let id = match self.card_ids.get(&o.device) {
            Some(id) => *id,
            None => {
                let id = self.stack.add_card(Mac(o.mac), mtu);
                self.card_ids.insert(o.device, id);
                id
            }
        };
        granite::info!(
            "net: {} ({}) opened, link {}.",
            o.model,
            Mac(o.mac),
            match (o.up, o.megabits) {
                (false, _) => String::from("down"),
                // (A virtual card has no speed.)
                (true, 0) => String::from("up"),
                (true, m) => format!("up at {m} Mbit/s"),
            }
        );
        self.cards.retain(|c| c.id != id);
        self.cards.push(Card {
            key: o.key,
            id,
            model: o.model,
            mac: Mac(o.mac),
            up: o.up,
            megabits: o.megabits,
            client,
            _mapping: mapping,
            to_driver: o.to_driver,
            to_thread: o.to_thread,
            flags: o.flags,
            multicast: Vec::new(),
            logged: String::new(),
        });
        self.stack.set_link(id, o.up, Self::now());
        self.set_multicast(id);
        // Frames may have come before we were listening.
        if let Some(c) = self.cards.last() {
            c.flags.frames.store(true, Ordering::Release);
        }
        Ok(())
    }

    /// Asks a card to receive the multicast addresses the stack needs, if they changed.
    fn set_multicast(&mut self, id: CardId) {
        let want = self.stack.multicast_macs(id);
        if let Some(c) = self.cards.iter_mut().find(|c| c.id == id)
            && c.multicast != want
        {
            cards::set_multicast(&c.to_thread, &c.flags, want.iter().map(|m| m.0).collect());
            c.multicast = want;
        }
    }

    /// Takes the frames each card has received, and gets back the slots of those it sent.
    fn receive_frames(&mut self) {
        let now = Self::now();
        let mut broken = Vec::new();
        for c in &mut self.cards {
            if !c.flags.frames.swap(false, Ordering::AcqRel) {
                continue;
            }
            if let Err(e) = c.client.collect_sent() {
                broken.push((c.key, format!("{e:?}")));
                continue;
            }
            let mut n = 0;
            loop {
                match c.client.receive(&mut self.frame) {
                    Ok(Some(f)) => self.stack.receive(c.id, &self.frame[..f.len], now),
                    Ok(None) => break,
                    Err(e) => {
                        broken.push((c.key, format!("{e:?}")));
                        break;
                    }
                }
                n += 1;
                if n >= FRAMES_AT_ONCE {
                    // More may be waiting: come back once everything else has had a turn.
                    c.flags.frames.store(true, Ordering::Release);
                    self.again = true;
                    break;
                }
            }
            let bits = c.client.take_doorbell();
            if bits != 0 {
                let _ = c.to_driver.signal(bits);
            }
        }
        for (key, why) in broken {
            self.card_broken(key, &why);
        }
    }

    /// A card's packet area is broken (its driver wrote nonsense): stop using it. Its thread
    /// is told to end, and the watcher opens the card afresh.
    fn card_broken(&mut self, key: u32, why: &str) {
        if let Some(at) = self.cards.iter().position(|c| c.key == key) {
            let c = self.cards.remove(at);
            granite::warn!("net: {}'s packet area is broken ({why}); opening it again.", c.model);
            cards::stop(&c.to_thread, &c.flags);
            self.stack.set_link(c.id, false, Self::now());
        }
    }

    /// Sends what the stack has to send. Frames to the loopback card come straight back in.
    /// Answers whether there was anything.
    fn transmit(&mut self, now: Time) -> bool {
        let mut any = false;
        let mut broken = Vec::new();
        while let Some((id, frame)) = self.stack.transmit() {
            any = true;
            if id == LOOPBACK {
                self.stack.receive(LOOPBACK, &frame, now);
            } else if let Some(c) = self.cards.iter_mut().find(|c| c.id == id) {
                let mut sent = c.client.send(&frame);
                if sent == Err(pbr_netdev::Error::NoSlot) {
                    // Every slot is lent: take back those already sent, and try once more. A
                    // frame that still doesn't fit is dropped, as a full card would; TCP sends
                    // it again.
                    if c.client.collect_sent().is_err() {
                        broken.push(c.key);
                    }
                    sent = c.client.send(&frame);
                }
                if let Err(pbr_netdev::Error::Broken(_)) = sent {
                    broken.push(c.key);
                }
            }
            self.stack.recycle(frame);
        }
        for c in &mut self.cards {
            let bits = c.client.take_doorbell();
            if bits != 0 {
                let _ = c.to_driver.signal(bits);
            }
        }
        for key in broken {
            self.card_broken(key, "sending");
        }
        any
    }

    /// Hands the stack's news to whoever it is for. Answers whether there was any.
    fn events(&mut self, now: Time) -> bool {
        let mut any = false;
        let wall = time::wall_now().map_or(0, i128::from);
        while let Some(e) = self.stack.event() {
            any = true;
            if self.resolver.handle(&mut self.stack, &e, now)
                || self.ntp.handle(&mut self.stack, &e, wall, now)
                || self.nts.handle(&mut self.stack, &e, now)
            {
                continue;
            }
            match e {
                Event::AddressesChanged(card) => self.addresses_changed(card, now),
                Event::Limit(l) => granite::warn!("net: a limit was reached: {l:?}."),
                e => self.socket_event(e, now),
            }
        }
        any
    }

    /// A card's addresses changed: say what they are now, set its multicast filter, and use
    /// the NTP servers DHCP named.
    fn addresses_changed(&mut self, card: CardId, now: Time) {
        let mut text = String::new();
        if let Some(v4) = self.stack.ipv4(card) {
            text += &format!(" {}/{}", v4.addr, v4.prefix_len);
            if let Some(r) = v4.router {
                text += &format!(" (router {r})");
            }
        }
        for a in self.stack.ipv6(card) {
            text += &format!(" {}/{}", a.addr, a.prefix_len);
        }
        let mut changed = false;
        if let Some(c) = self.cards.iter_mut().find(|c| c.id == card)
            && c.logged != text
        {
            changed = true;
            granite::info!(
                "net: {} has{}.",
                c.model,
                if text.is_empty() { " no addresses" } else { &text }
            );
            c.logged = text;
        }
        self.set_multicast(card);

        // Servers that couldn't be reached may be now. (Not without a DNS server to ask, since
        // a try that is bound to fail would only count as their first.)
        let dns = self.stack.dns_servers();
        let new_dns = dns != self.dns;
        changed |= new_dns;
        self.dns = dns;
        if changed && !self.dns.is_empty() {
            self.nts.retry(now);
            self.ntp.retry(now);
            // Another network's pool servers are nearer, and its DNS may be the first that works.
            // (Not at every change of address: each answer brings other servers to get to know.)
            if new_dns || self.ntp_pool.is_empty() {
                self.ntp_lookup_at = Some(now);
            }
        }
        // (Counted from when they can be looked up, or the time would be over before they were
        // asked: a link's own IPv6 address comes well before any DNS server.)
        if !self.dns.is_empty() && self.nts_first_until.is_none() {
            self.nts_first_until = Some(now + NTS_FIRST);
        }

        let mut servers: Vec<IpAddr> = Vec::new();
        for id in self.card_ids.values() {
            if let Some(l) = self.stack.lease(*id) {
                servers.extend(l.ntp.iter().map(|a| IpAddr::V4(*a)));
            }
        }
        // What DHCP names now, and only that: the last network's servers aren't this one's.
        if servers != self.ntp_dhcp {
            self.ntp_dhcp = servers;
            self.set_plain_servers(now);
        }
    }

    /// Gives the NTP client its plain servers: DHCP's first, then the pool's until there are
    /// enough.
    fn set_plain_servers(&mut self, now: Time) {
        let mut servers = self.ntp_dhcp.clone();
        let wanted = PLAIN_SERVERS.max(servers.len());
        let others = self.ntp_pool.iter().filter(|a| !self.ntp_dhcp.contains(a));
        servers.extend(others.take(wanted - servers.len()));
        self.ntp.set_servers(&mut self.stack, &servers, now);
    }

    /// Moves NTS along: what is due, lookups to start, keys to pass to the NTP client and keys it
    /// has no more use for. Answers when to come back.
    fn nts_work(&mut self, now: Time) -> Option<Time> {
        while let Some(host) = self.ntp.take_lost() {
            granite::info!("net: a time server no longer accepts our NTS keys; asking for new.");
            self.nts.renew(host, now);
        }
        while let Some(host) = self.ntp.take_working() {
            self.nts.working(host);
        }
        self.nts.poll(&mut self.stack, now);
        while let Some((host, name)) = self.nts.take_lookup() {
            if self.lookup(&name, Asker::Nts(host), now).is_err() {
                self.nts.looked_up(&mut self.stack, host, &[], now);
            }
        }
        // (Again: a lookup that failed at once is to be tried later.)
        let due = self.nts.poll(&mut self.stack, now);
        while let Some(agreed) = self.nts.take_agreed() {
            self.ntp.add_proved(&mut self.stack, agreed, now);
        }
        while let Some((name, result)) = self.nts.take_news() {
            match result {
                Ok(()) => granite::info!("net: NTS keys agreed with {name}: its time is proved."),
                Err(e) => granite::info!("net: no NTS keys from {name}: {e:?}."),
            }
        }
        let wait = self.nts_first_until.filter(|t| *t > now && self.nts.first_tries());
        self.ntp.expect_proof(wait.is_some(), now);
        earliest(due, wait)
    }

    /// Looks up the pool's NTP servers when it is time to. (Not before there is a DNS server to
    /// ask: `addresses_changed` sets the time then.)
    fn ntp_lookup(&mut self, now: Time) {
        if !self.ntp_lookup_at.is_some_and(|t| t <= now) {
            return;
        }
        self.ntp_lookup_at = Some(now + NTP_POOL_AGAIN);
        match self.resolver.resolve(&mut self.stack, NTP_POOL, now) {
            Ok(q) => {
                self.lookups.insert(q, Asker::Ntp);
            }
            Err(_) => self.ntp_lookup_at = Some(now + NTP_LOOKUP_RETRY),
        }
    }

    /// Answers the lookups that have finished. Answers whether any had.
    fn lookups_finished(&mut self, now: Time) -> bool {
        let mut any = false;
        while let Some((q, result)) = self.resolver.finished() {
            any = true;
            match self.lookups.remove(&q) {
                Some(Asker::App(reply)) => serve::resolved(reply, result),
                Some(Asker::Connect(n)) => self.connect_resolved(n, result, now),
                Some(Asker::Ntp) => match result {
                    Ok(addrs) => {
                        self.ntp_pool = addrs;
                        self.set_plain_servers(now);
                    }
                    Err(_) => self.ntp_lookup_at = Some(now + NTP_LOOKUP_RETRY),
                },
                Some(Asker::Nts(host)) => {
                    let found = result.unwrap_or_default();
                    self.nts.looked_up(&mut self.stack, host, &found, now);
                }
                None => {}
            }
        }
        any
    }

    /// Starts a lookup for `asker`; the answer comes through [`Service::lookups_finished`].
    fn lookup(
        &mut self,
        name: &str,
        asker: Asker,
        now: Time,
    ) -> Result<(), pbr_net::dns::NameError> {
        let q = self.resolver.resolve(&mut self.stack, name, now)?;
        self.lookups.insert(q, asker);
        Ok(())
    }

    /// Makes the adjustment NTP decided on, if any. Answers whether there was one: NTP then has to
    /// be polled again, with the clock as it is now.
    fn adjust_clock(&mut self) -> bool {
        let Some(a) = self.ntp.take_adjustment() else { return false };
        let Some(clock) = &self.clock else { return true };
        let how = if a.step { "stepped" } else { "slewed" };
        match sys::clock_adjust(clock.raw(), a.offset_ns, a.step) {
            // The sign is written separately: half a second back is -0 whole seconds, and
            // integer -0 prints as "0".
            Ok(()) => granite::info!(
                "net: the clock was {how} by {}{}.{:03} s{}.",
                if a.offset_ns < 0 { "-" } else { "+" },
                a.offset_ns.unsigned_abs() / 1_000_000_000,
                a.offset_ns.unsigned_abs() % 1_000_000_000 / 1_000_000,
                if a.proved { ", proved by NTS" } else { "" }
            ),
            Err(e) => granite::warn!("net: the clock couldn't be {how}: {e}"),
        }
        if a.step {
            // A certificate that looked expired, or not valid yet, may be good after all.
            self.nts.retry(Self::now());
        }
        true
    }

    /// Wakes the apps whose rings asked for it.
    fn wake_apps(&mut self) {
        let dirty = core::mem::take(&mut *self.dirty.borrow_mut());
        for badge in dirty {
            self.wake_app(badge);
        }
    }

    /// The bound notification's bits: the cards, or apps' sockets.
    fn signal(&mut self, bits: u64) {
        // (The cards' bit is handled in `work`, which looks at every card's flag anyway.)
        let now = Self::now();
        for b in 0..BUCKETS {
            if bits & (1 << b) == 0 {
                continue;
            }
            let badges: Vec<u64> = self.buckets[b as usize].iter().copied().collect();
            for badge in badges {
                self.socket_rang(badge, now);
            }
        }
    }

    /// The doorbell bits for a socket's number.
    fn bucket_bits(number: u64) -> u64 {
        1 << (number % BUCKETS)
    }

    /// Files a socket under its doorbell bit.
    fn file_socket(&mut self, badge: u64) {
        self.buckets[(badge % BUCKETS) as usize].insert(badge);
    }

    /// Takes a socket off its doorbell bit's list.
    fn unfile_socket(&mut self, badge: u64) {
        self.buckets[(badge % BUCKETS) as usize].remove(&badge);
    }

    /// A watched badge's last capability has gone.
    fn gone(&mut self, badge: u64) {
        match badge & KIND_MASK {
            GRANT => self.grant_gone(badge),
            SOCKET => self.close_socket(badge),
            _ => {}
        }
    }

    /// A grant has gone (taken back, or the app ended): its sockets close, and its doorbell is
    /// taken back from every app that had a copy.
    fn grant_gone(&mut self, badge: u64) {
        let Some(g) = self.grants.remove(&badge) else { return };
        let _ = g.doorbell.0.revoke();
        for s in g.sockets {
            self.close_socket(s);
        }
    }

    /// A new grant's badge.
    fn grant_badge(&mut self) -> u64 {
        GRANT | self.fresh()
    }

    /// A new socket's badge.
    fn socket_badge(&mut self) -> u64 {
        SOCKET | self.fresh()
    }

    /// Makes the copy of the bound notification a new grant's sockets ring.
    fn grant_doorbell(&self) -> granite::Result<Notification> {
        let r = rights::SIGNAL | rights::DUPLICATE | rights::TRANSFER | rights::REVOKE;
        self.wake.0.duplicate(r).map(Notification)
    }

    /// The endpoint, for minting.
    fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Dispatches a call by the badge it came through.
    fn call(
        &mut self,
        msg: granite::message::Incoming,
        buffer: &[u8],
        reply: granite::endpoint::ReplyCap,
    ) {
        let badge = msg.badge;
        if badge == CONTROL {
            serve::control_call(self, msg, buffer, reply);
        } else if badge & KIND_MASK == GRANT {
            serve::network_call(self, msg, buffer, reply);
        } else if badge & KIND_MASK == SOCKET {
            serve::socket_call(self, msg, buffer, reply);
        } else {
            granite::interface::unknown(reply);
        }
    }
}
