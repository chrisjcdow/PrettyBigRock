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

#![no_std]

extern crate alloc;

use granite::endpoint::Endpoint;
use granite::interface::CallError;
use granite::memory::{Mapping, Memory};
use granite::notification::Notification;
use granite::ring::{Consumer, Producer, RingError};
use granite::sys::perm;
use granite::time;
use pbr_interfaces::pbr_network::{self as network, NetworkError};
use pbr_interfaces::pbr_socket::{self as socket, SocketError, State};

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
