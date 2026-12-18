// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! The app's side of the network (docs/design/0038-network-stack.md, sections 1 and 6.1): a TCP
//! connection's bytes, moved through two rings in the app's own memory.
//!
//! An app holds `pbr.network` (its grant) and gets a `pbr.socket` capability for each
//! connection. The bytes don't travel in messages: the app makes one memory object, maps it,
//! and gives the network service its **original** capability for it, *moved* (an original has
//! nothing above it that could revoke it, so the app can't pull the memory from under the
//! service; note 0038, Changes, 17 December). The service sets up two byte rings in it (note
//! 0008): the first half carries what the app sends, the second what it receives. Both sides
//! ring the other's doorbell (a notification) when there is something to look at.
//!
//! The memory is the app's, charged to its budget: the window the other end may fill is the
//! room left in the app's receive ring, so a slow reader slows the sender and nothing piles up
//! in the service.
//!
//! [`Connection`] is the whole of it: [`Connection::connect`] or [`Connection::accept`], then
//! [`write`](Connection::write) and [`read`](Connection::read). M9's POSIX sockets are built
//! on it.
//!
//! [`Network`] holds the grant itself. If the network service crashes and is started again,
//! every capability it served dies with it, the grant included (connections are lost, as when a
//! cable is pulled). The app was also given a second capability, to its sandbox manager, that
//! can only ask for the network again (`network_again`, note 0038, Changes, 18 December):
//! `Network` asks through it by itself when a call fails that way, and tries the call once more.

#![no_std]

extern crate alloc;

use core::cell::RefCell;
use granite::endpoint::Endpoint;
use granite::handle::Handle;
use granite::interface::CallError;
use granite::memory::{Mapping, Memory};
use granite::notification::Notification;
use granite::ring::{Consumer, Producer, RingError};
use granite::sys::perm;
use granite::time;
use pbr_interfaces::pbr_network::{self as network, NetworkError};
use pbr_interfaces::pbr_sandbox as sandbox;
use pbr_interfaces::pbr_socket::{self as socket, SocketError, State};

/// The start-up role an app granted the network finds its grant at (note 0038, section 5).
pub const ROLE_NETWORK: u32 = 1006;
/// The start-up role of the capability that asks for the network again.
pub const ROLE_NETWORK_AGAIN: u32 = 1007;

/// Each ring's header page.
const HEADER: usize = 4096;
/// The ring size [`Connection::connect`] and [`Connection::accept`] use: 256 KiB each way,
/// enough to keep a gigabit busy across a city.
pub const DEFAULT_RING: usize = 256 * 1024;
/// The smallest ring the service takes.
pub const MIN_RING: usize = 32 * 1024;
/// The largest ring the service takes.
pub const MAX_RING: usize = 2 * 1024 * 1024;

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The network said no (for `connect`).
    Network(NetworkError),
    /// The socket said no.
    Socket(SocketError),
    /// The call itself failed: the service has gone, or the grant was taken back.
    Call(granite::Error),
    /// The other side broke a ring: the connection can't be used.
    Broken,
    /// Nothing happened in time.
    TimedOut,
    /// The ring size isn't a power of two from [`MIN_RING`] to [`MAX_RING`].
    BadSize,
}

impl<E: Into<Error>> From<CallError<E>> for Error {
    fn from(e: CallError<E>) -> Error {
        match e {
            CallError::Service(e) => e.into(),
            CallError::Call(e) => Error::Call(e),
            _ => Error::Call(granite::Error::InvalidArgument),
        }
    }
}

impl From<NetworkError> for Error {
    fn from(e: NetworkError) -> Error {
        Error::Network(e)
    }
}

impl From<SocketError> for Error {
    fn from(e: SocketError) -> Error {
        Error::Socket(e)
    }
}

impl From<RingError> for Error {
    fn from(_: RingError) -> Error {
        Error::Broken
    }
}

impl From<granite::Error> for Error {
    fn from(e: granite::Error) -> Error {
        Error::Call(e)
    }
}

/// Whether a failure means the network service has gone, so that the network may be asked
/// for again.
pub trait ServiceGone {
    /// True if this failure is the service having gone (or the grant having been revoked:
    /// asking again tells the two apart, as a grant taken back is refused).
    fn service_gone(&self) -> bool;
}

/// The call errors that mean what was called has gone.
fn gone_error(e: granite::Error) -> bool {
    matches!(e, granite::Error::PeerGone | granite::Error::Revoked | granite::Error::BadHandle)
}

impl<E> ServiceGone for CallError<E> {
    fn service_gone(&self) -> bool {
        matches!(self, CallError::Call(e) if gone_error(*e))
    }
}

impl ServiceGone for Error {
    fn service_gone(&self) -> bool {
        matches!(self, Error::Call(e) if gone_error(*e))
    }
}

/// An app's grant of the network, asked for again when the network service has restarted.
///
/// `RefCell` lets a method that takes `&self` replace the grant inside: Rust otherwise allows
/// changes only through `&mut`, and the borrow is checked as the program runs instead.
pub struct Network {
    grant: RefCell<Option<network::Client>>,
    again: Option<sandbox::Client>,
    /// The timeout given to each grant's calls, in milliseconds.
    timeout_ms: u64,
}

impl Network {
    /// The grant and the capability to ask for it again, as found at [`ROLE_NETWORK`] and
    /// [`ROLE_NETWORK_AGAIN`] (either may be missing: the grant, if the network service wasn't
    /// running when the app started). Each call through the grant waits at most `timeout_ms`.
    pub fn new(grant: Option<Handle>, again: Option<Handle>, timeout_ms: u64) -> Network {
        let grant = grant.map(|h| {
            let mut c = network::Client::new(Endpoint(h));
            c.set_timeout_ms(timeout_ms);
            c
        });
        let again = again.map(|h| {
            let mut c = sandbox::Client::new(Endpoint(h));
            c.set_timeout_ms(timeout_ms);
            c
        });
        Network { grant: RefCell::new(grant), again, timeout_ms }
    }

    /// Takes both from the program's start-up roles.
    pub fn from_start(start: &mut granite::Start, timeout_ms: u64) -> Network {
        let grant = start.take(ROLE_NETWORK);
        let again = start.take(ROLE_NETWORK_AGAIN);
        Network::new(grant, again, timeout_ms)
    }

    /// Whether this app was granted the network at all.
    pub fn granted(&self) -> bool {
        self.again.is_some() || self.grant.borrow().is_some()
    }

    /// Asks the sandbox manager for the network again. Answers whether a grant came back.
    pub fn ask_again(&self) -> bool {
        let Some(again) = &self.again else { return false };
        match again.network_again() {
            Ok(ep) => {
                let mut c = network::Client::new(ep);
                c.set_timeout_ms(self.timeout_ms);
                *self.grant.borrow_mut() = Some(c);
                true
            }
            Err(_) => false,
        }
    }

    /// Runs `f` with the grant; if it fails because the network service has gone (or there was
    /// no grant yet), asks for the network again and runs it once more. A failure that isn't
    /// that, or a second one, is answered as it is.
    pub fn call<T, E: ServiceGone>(
        &self,
        f: impl Fn(&network::Client) -> Result<T, E>,
        missing: E,
    ) -> Result<T, E> {
        // Each borrow ends with its statement, before `ask_again` replaces the grant (a borrow
        // still held then would make `borrow_mut` panic).
        let first = match self.grant.borrow().as_ref() {
            Some(c) => f(c),
            None => Err(missing),
        };
        let had_grant = self.grant.borrow().is_some();
        match first {
            Err(e) if e.service_gone() || !had_grant => {
                if !self.ask_again() {
                    return Err(e);
                }
                match self.grant.borrow().as_ref() {
                    Some(c) => f(c),
                    None => Err(e),
                }
            }
            other => other,
        }
    }

    /// Connects to `host` on `port` within `timeout_ms`, as [`Connection::connect`] does,
    /// asking for the network again if it has to.
    pub fn connect(
        &self,
        host: &str,
        port: u16,
        timeout_ms: u32,
    ) -> Result<(Connection, network::Address), Error> {
        self.call(
            |c| Connection::connect(c, host, port, timeout_ms),
            Error::Call(granite::Error::PeerGone),
        )
    }
}

/// Memory for two rings of `ring` bytes each, mapped: `2 × (ring + 4096)` bytes.
fn ring_memory(ring: usize) -> Result<(Memory, Mapping), Error> {
    if !ring.is_power_of_two() || !(MIN_RING..=MAX_RING).contains(&ring) {
        return Err(Error::BadSize);
    }
    let memory = Memory::create(2 * (ring + HEADER) as u64)?;
    let mapping = memory.map(perm::READ_WRITE)?;
    Ok((memory, mapping))
}

/// One TCP connection.
pub struct Connection {
    socket: socket::Client,
    /// What we send: we produce, the service consumes.
    send: Producer,
    /// What we receive: the service produces, we consume.
    recv: Consumer,
    to_service: Notification,
    bits: u64,
    to_app: Notification,
    /// Whether the other end has finished and everything it sent has been read.
    ended: bool,
    // Last: the rings above point into it, and fields are dropped in order.
    _mapping: Mapping,
}

impl Connection {
    /// Connects to `host` (a name, or an address as text) on `port`, through the grant `net`,
    /// within `timeout_ms`. Answers the connection and the address it reached.
    pub fn connect(
        net: &network::Client,
        host: &str,
        port: u16,
        timeout_ms: u32,
    ) -> Result<(Connection, network::Address), Error> {
        let (memory, mapping) = ring_memory(DEFAULT_RING)?;
        // The memory's capability is moved (the original goes, and with it any chance of this
        // program revoking the service's access); the mapping stays ours.
        let r = net.connect(host, port, timeout_ms, memory)?;
        Ok((Connection::attach(r.socket, mapping)?, r.remote))
    }

    /// Waits up to `timeout_ms` for a connection on `listener`. Answers it, and who it is from.
    pub fn accept(
        listener: &socket::Client,
        timeout_ms: u32,
    ) -> Result<(Connection, socket::Address, u16), Error> {
        let (memory, mapping) = ring_memory(DEFAULT_RING)?;
        let r = listener.accept(memory, timeout_ms)?;
        Ok((Connection::attach(r.socket.into_endpoint(), mapping)?, r.remote, r.remote_port))
    }

    /// Takes up the rings the service set up in `mapping`, for the socket `ep`.
    fn attach(ep: Endpoint, mapping: Mapping) -> Result<Connection, Error> {
        let mut socket = socket::Client::new(ep);
        socket.set_timeout_ms(10_000);
        let half = mapping.len() as usize / 2;
        let base = mapping.as_mut_ptr();
        // SAFETY: both halves are inside the mapping, which is readable and writable, starts on
        // a page (so is aligned to 64), and lives in the same struct as the rings. The service
        // set the rings up before it answered; the ring code checks whatever it finds.
        let (send, recv) =
            unsafe { (Producer::new(base, half)?, Consumer::new(base.add(half), half)?) };
        let r = socket.rings()?;
        Ok(Connection {
            socket,
            send,
            recv,
            to_service: r.to_service,
            bits: r.bits,
            to_app: r.to_app,
            ended: false,
            _mapping: mapping,
        })
    }

    /// The socket, for `state` and the like.
    pub fn socket(&self) -> &socket::Client {
        &self.socket
    }

    /// Rings the service's doorbell: there is something new in the rings.
    fn ring(&self) {
        let _ = self.to_service.signal(self.bits);
    }

    /// Writes as much of `data` as fits now, without waiting. Answers how much.
    pub fn write(&mut self, data: &[u8]) -> Result<usize, Error> {
        match self.send.write(data) {
            Ok((n, _)) => {
                self.ring();
                Ok(n)
            }
            Err(RingError::WouldBlock) => Ok(0),
            Err(e) => Err(e.into()),
        }
    }

    /// Writes all of `data`, waiting for room until `deadline` (on the monotonic clock).
    pub fn write_all(&mut self, mut data: &[u8], deadline: u64) -> Result<(), Error> {
        while !data.is_empty() {
            let n = self.write(data)?;
            data = &data[n..];
            if n == 0 {
                self.check_alive()?;
                self.wait(deadline)?;
            }
        }
        Ok(())
    }

    /// Reads what has arrived into `out`, waiting for something until `deadline`. Answers how
    /// much: 0 when the other end has finished and everything it sent has been read.
    pub fn read(&mut self, out: &mut [u8], deadline: u64) -> Result<usize, Error> {
        if out.is_empty() || self.ended {
            return Ok(0);
        }
        loop {
            match self.recv.read(out) {
                Ok((n, _)) => {
                    // The room freed opens the window: tell the service.
                    self.ring();
                    return Ok(n);
                }
                Err(RingError::WouldBlock) => {}
                Err(e) => return Err(e.into()),
            }
            // Nothing to read: the other end may have finished, or the connection failed.
            match self.socket.state()?.state {
                State::Finished | State::Closed => {
                    // Anything that came before the end is in the ring already.
                    if self.recv.available()? == 0 {
                        self.ended = true;
                        return Ok(0);
                    }
                    continue;
                }
                State::Failed => return Err(self.failure()),
                _ => {}
            }
            self.wait(deadline)?;
        }
    }

    /// Nothing more will be written: the other end sees the end once it has read everything.
    pub fn shutdown(&self) -> Result<(), Error> {
        self.ring();
        self.socket.shutdown()?;
        Ok(())
    }

    /// Fails if the connection has.
    fn check_alive(&self) -> Result<(), Error> {
        match self.socket.state()?.state {
            State::Failed => Err(self.failure()),
            State::Closed => Err(Error::Socket(SocketError::Gone)),
            _ => Ok(()),
        }
    }

    /// Why the connection failed.
    fn failure(&self) -> Error {
        match self.socket.state() {
            Ok(s) => Error::Socket(s.error),
            Err(e) => e.into(),
        }
    }

    /// Sleeps until the service rings, or the deadline.
    fn wait(&self, deadline: u64) -> Result<(), Error> {
        if time::now() >= deadline {
            return Err(Error::TimedOut);
        }
        match self.to_app.wait(deadline) {
            Ok(_) | Err(granite::Error::TimedOut) => Ok(()),
            Err(e) => Err(Error::Call(e)),
        }
    }
}
