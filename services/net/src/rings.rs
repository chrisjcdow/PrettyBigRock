// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! A TCP connection's bytes, in the two rings in the app's memory
//! (docs/design/0038-network-stack.md, section 6.1).
//!
//! The app makes one memory object of `2 × (C + 4096)` bytes, `C` a power of two from 32 KiB to
//! 2 MiB, and *moves* its original capability to the service with `connect` or `accept` (an
//! original has nothing above it that could revoke it, so the app can't unmap it from under
//! the service: note 0038, Changes, 17 December). The service maps it and sets up two byte
//! rings (note 0008, kind 1), each in one half: a 4096-byte page for the ring's header, then `C`
//! bytes of data.
//! - **The send ring** (the first half): the app produces, the service consumes. TCP reads what
//!   to send from it with `peek` and lets go of bytes with `release` only once the other end
//!   has acknowledged them, so a lost segment is sent again from here.
//! - **The receive ring** (the second half): the service produces, the app consumes. TCP writes
//!   data that arrived out of order ahead of the gap with `write_at`, and `commit`s it once the
//!   gap is filled. The window offered to the other end is the room left in this ring.
//!
//! This is the [`Buffers`] the stack asks for. The app can change anything in the memory at any
//! moment; `granite::ring` checks every index it reads, and a ring found broken makes every
//! call here answer "nothing" and the connection is ended (the service sees [`Rings::broken`]).

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;
use granite::memory::{Mapping, Memory};
use granite::ring::{self, Consumer, Kind, Producer};
use granite::sys::{perm, rights};
use pbr_net::stack::Buffers;

/// Each ring's header page.
const HEADER: usize = 4096;
/// The smallest and largest ring.
pub const MIN_RING: usize = 32 * 1024;
pub const MAX_RING: usize = 2 * 1024 * 1024;

/// Why the memory can't be used for rings.
#[derive(Debug)]
pub enum Refused {
    /// Not an original capability, or without the rights to map it for reading and writing.
    NotOriginal,
    /// Not `2 × (C + 4096)` bytes for a power of two `C` in range.
    WrongSize,
    /// The kernel refused to map it.
    Map,
}

/// Both rings of one connection, and what the main thread needs to know of them.
pub struct Rings {
    send: Consumer,
    recv: Producer,
    /// Set when either ring is found broken: the connection is then ended.
    broken: bool,
    /// The socket's badge and the service's list of sockets whose app should be woken: when
    /// the app asked for the doorbell (it waits for data, or for room) and the stack has since
    /// given it what it waited for, the badge goes on the list.
    notify: Option<(u64, Rc<RefCell<Vec<u64>>>)>,
    /// How far the app had come in each ring when last looked at ([`Rings::progress`]): how much it
    /// had ever written, and ever read.
    seen: (u64, u64),
    /// How much the stack has ever let go of in the send ring, and put in the receive ring.
    released: u64,
    committed: u64,
    // The mapping last: the rings above point into it, and Rust drops fields in order.
    _mapping: Mapping,
    _memory: Memory,
}

/// The rings, shared between the stack (which holds a [`Buffers`]) and the service's record of
/// the socket. Both live on the one main thread, so a plain reference count (`Rc`) and a
/// `RefCell` (which checks at run time that only one user changes the value at a time) do.
pub type SharedRings = Rc<RefCell<Rings>>;

impl Rings {
    /// Maps `memory` and sets up its two rings.
    pub fn new(memory: Memory) -> Result<SharedRings, Refused> {
        match memory.0.is_original() {
            Ok(true) => {}
            _ => return Err(Refused::NotOriginal),
        }
        let need = rights::READ | rights::WRITE | rights::MAP;
        match memory.0.info() {
            Ok((_, r)) if r & need == need => {}
            _ => return Err(Refused::NotOriginal),
        }
        let size = memory.size().map_err(|_| Refused::WrongSize)? as usize;
        let half = size / 2;
        let c = half.wrapping_sub(HEADER);
        if !size.is_multiple_of(2) || !c.is_power_of_two() || !(MIN_RING..=MAX_RING).contains(&c) {
            return Err(Refused::WrongSize);
        }
        let mapping = memory.map(perm::READ_WRITE).map_err(|_| Refused::Map)?;
        let base = mapping.as_mut_ptr();
        // SAFETY: both halves lie inside the mapping, which is readable and writable, starts on
        // a page and so is aligned to 64, and is kept in the same struct as the rings for as
        // long as they live. Nobody can unmap it: the capability is an original, and ours.
        // The app may write anything into it meanwhile, which `granite::ring` copes with.
        let (send, recv) = unsafe {
            let second = base.add(half);
            for at in [base, second] {
                ring::init(at, half, Kind::Bytes, 1).map_err(|_| Refused::WrongSize)?;
            }
            (
                Consumer::new(base, half).map_err(|_| Refused::WrongSize)?,
                Producer::new(second, half).map_err(|_| Refused::WrongSize)?,
            )
        };
        Ok(Rc::new(RefCell::new(Rings {
            send,
            recv,
            broken: false,
            notify: None,
            seen: (0, 0),
            released: 0,
            committed: 0,
            _mapping: mapping,
            _memory: memory,
        })))
    }

    /// Whether a ring was found broken.
    pub fn broken(&self) -> bool {
        self.broken
    }

    /// From now on, puts `badge` on `list` whenever the app should be woken.
    pub fn watch(&mut self, badge: u64, list: Rc<RefCell<Vec<u64>>>) {
        self.notify = Some((badge, list));
    }

    /// The app asked to be woken, and now should be.
    fn ask_app(&self) {
        if let Some((badge, list)) = &self.notify {
            list.borrow_mut().push(*badge);
        }
    }

    /// Whether the app has done anything since last asked: written more to send, or read what
    /// was received. The main thread asks this of the sockets under a doorbell bit the app rang.
    pub fn progress(&mut self) -> bool {
        // (Not how full they are: an app that has read all that came since leaves its ring as empty
        // as before, and the stack has to know it did.)
        let waiting = self.recv.capacity() as usize - self.recv_room();
        let now =
            (self.released + self.send_len() as u64, self.committed.wrapping_sub(waiting as u64));
        let moved = now != self.seen;
        self.seen = now;
        moved
    }

    /// Whether the app left received data unread (letting go of the socket then resets the
    /// connection, as RFC 9293 says).
    pub fn unread(&self) -> bool {
        self.recv.free().is_ok_and(|f| (f as usize) < self.recv.capacity() as usize)
    }

    fn check<T: Default>(&mut self, r: Result<T, ring::RingError>) -> T {
        r.unwrap_or_else(|_| {
            self.broken = true;
            T::default()
        })
    }
}

/// The stack's view of a connection's rings.
pub struct RingBuffers(pub SharedRings);

impl Buffers for RingBuffers {
    fn send_len(&self) -> usize {
        self.0.borrow_mut().send_len()
    }

    fn send_read(&self, offset: usize, out: &mut [u8]) -> usize {
        let mut r = self.0.borrow_mut();
        if r.broken {
            return 0;
        }
        let got = r.send.peek(offset, out);
        r.check(got)
    }

    fn send_release(&mut self, n: usize) {
        let mut r = self.0.borrow_mut();
        if r.broken {
            return;
        }
        r.released += n as u64;
        let asked = r.send.release(n);
        if r.check(asked) {
            r.ask_app();
        }
    }

    fn recv_room(&self) -> usize {
        self.0.borrow_mut().recv_room()
    }

    fn recv_capacity(&self) -> usize {
        self.0.borrow().recv.capacity() as usize
    }

    fn recv_write(&mut self, offset: usize, data: &[u8]) {
        let mut r = self.0.borrow_mut();
        if r.broken {
            return;
        }
        let wrote = r.recv.write_at(offset, data).map(|_| ());
        r.check(wrote)
    }

    fn recv_commit(&mut self, n: usize) {
        let mut r = self.0.borrow_mut();
        if r.broken {
            return;
        }
        r.committed += n as u64;
        let asked = r.recv.commit(n);
        if r.check(asked) {
            r.ask_app();
        }
    }
}

impl Rings {
    fn send_len(&mut self) -> usize {
        if self.broken {
            return 0;
        }
        let n = self.send.available().map(|n| n as usize);
        self.check(n)
    }

    fn recv_room(&mut self) -> usize {
        if self.broken {
            return 0;
        }
        let n = self.recv.free().map(|n| n as usize);
        self.check(n)
    }
}
