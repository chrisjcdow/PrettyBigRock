// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Where a connection's bytes live (note 0038, section 6.1). In the system they are the app's
//! two rings, in memory the app made, so a connection's buffers come out of the app's own
//! budget and the window we advertise is exactly the room left in its receive ring; the service
//! implements [`Buffers`] over them. Tests use [`VecBuffers`].
//!
//! The send side holds every byte from the oldest not yet acknowledged: TCP reads at an offset
//! to send or resend, and releases bytes once the other end has them. The receive side has
//! room after what the app hasn't read yet: TCP may write anywhere in that room (data that
//! arrived out of order waits there), and *commits* bytes, in order, when they are ready for the
//! app.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// A connection's two buffers. Every method must cope with any offset and length the stack
/// passes (the stack keeps within what the buffers said; a buffer that lies to the stack
/// harms only its own connection).
pub trait Buffers {
    /// How many bytes are held to send, from the oldest unacknowledged.
    fn send_len(&self) -> usize;
    /// Copies bytes from `offset` into `out`; answers how many there were.
    fn send_read(&self, offset: usize, out: &mut [u8]) -> usize;
    /// The first `n` bytes have arrived at the other end: their room may be reused.
    fn send_release(&mut self, n: usize);
    /// How much room there is to receive into, after what is committed and unread.
    fn recv_room(&self) -> usize;
    /// The receive buffer's whole size (to choose the window scale).
    fn recv_capacity(&self) -> usize;
    /// Writes `data` at `offset` into the room (within [`Buffers::recv_room`]).
    fn recv_write(&mut self, offset: usize, data: &[u8]);
    /// The first `n` bytes of the room are ready for the app, in order.
    fn recv_commit(&mut self, n: usize);
}

/// Buffers with no room, for a connection not yet accepted, and one with nothing left to carry.
pub struct NoBuffers;

/// The receive buffer an accepted connection is expected to get (for choosing its window scale
/// in the SYN-ACK): note 0038's largest ring, half of 4 MiB.
pub const EXPECTED_RING: usize = 2 * 1024 * 1024;

impl Buffers for NoBuffers {
    fn send_len(&self) -> usize {
        0
    }
    fn send_read(&self, _: usize, _: &mut [u8]) -> usize {
        0
    }
    fn send_release(&mut self, _: usize) {}
    fn recv_room(&self) -> usize {
        0
    }
    fn recv_capacity(&self) -> usize {
        EXPECTED_RING
    }
    fn recv_write(&mut self, _: usize, _: &[u8]) {}
    fn recv_commit(&mut self, _: usize) {}
}

/// Buffers in vectors, of fixed sizes: for tests, and for connections not yet accepted.
pub struct VecBuffers {
    send: VecDeque<u8>,
    send_capacity: usize,
    /// Committed bytes the app hasn't read.
    received: VecDeque<u8>,
    /// The room, holding bytes written ahead of a gap.
    room: Vec<u8>,
    recv_capacity: usize,
}

impl VecBuffers {
    /// Buffers of `send` and `recv` bytes.
    pub fn new(send: usize, recv: usize) -> VecBuffers {
        VecBuffers {
            send: VecDeque::new(),
            send_capacity: send,
            received: VecDeque::new(),
            room: alloc::vec![0; recv],
            recv_capacity: recv,
        }
    }

    /// Adds bytes to send, as many as fit; answers how many.
    pub fn write(&mut self, data: &[u8]) -> usize {
        let n = data.len().min(self.send_capacity - self.send.len());
        self.send.extend(&data[..n]);
        n
    }

    /// Takes everything committed, as the app reading.
    pub fn read_all(&mut self) -> Vec<u8> {
        let out: Vec<u8> = self.received.drain(..).collect();
        self.room.resize(self.recv_capacity - self.received.len(), 0);
        out
    }

    /// How many committed bytes wait to be read.
    pub fn readable(&self) -> usize {
        self.received.len()
    }
}

impl Buffers for VecBuffers {
    fn send_len(&self) -> usize {
        self.send.len()
    }

    fn send_read(&self, offset: usize, out: &mut [u8]) -> usize {
        let have = self.send.len().saturating_sub(offset);
        let n = have.min(out.len());
        for (i, b) in self.send.range(offset..offset + n).enumerate() {
            out[i] = *b;
        }
        n
    }

    fn send_release(&mut self, n: usize) {
        self.send.drain(..n.min(self.send.len()));
    }

    fn recv_room(&self) -> usize {
        self.room.len()
    }

    fn recv_capacity(&self) -> usize {
        self.recv_capacity
    }

    fn recv_write(&mut self, offset: usize, data: &[u8]) {
        let end = (offset + data.len()).min(self.room.len());
        if offset < end {
            self.room[offset..end].copy_from_slice(&data[..end - offset]);
        }
    }

    fn recv_commit(&mut self, n: usize) {
        let n = n.min(self.room.len());
        self.received.extend(self.room.drain(..n));
    }
}

/// [`VecBuffers`] shared between the stack and whoever plays the app: for the resolver's TCP
/// questions, and for tests. (In the system the app's rings are shared memory instead.)
#[derive(Clone)]
pub struct SharedBuffers(pub alloc::rc::Rc<core::cell::RefCell<VecBuffers>>);

impl SharedBuffers {
    /// Buffers of `send` and `recv` bytes.
    pub fn new(send: usize, recv: usize) -> SharedBuffers {
        SharedBuffers(alloc::rc::Rc::new(core::cell::RefCell::new(VecBuffers::new(send, recv))))
    }

    /// A handle for the stack.
    pub fn boxed(&self) -> alloc::boxed::Box<dyn Buffers> {
        alloc::boxed::Box::new(self.clone())
    }
}

impl Buffers for SharedBuffers {
    fn send_len(&self) -> usize {
        self.0.borrow().send_len()
    }
    fn send_read(&self, offset: usize, out: &mut [u8]) -> usize {
        self.0.borrow().send_read(offset, out)
    }
    fn send_release(&mut self, n: usize) {
        self.0.borrow_mut().send_release(n)
    }
    fn recv_room(&self) -> usize {
        self.0.borrow().recv_room()
    }
    fn recv_capacity(&self) -> usize {
        self.0.borrow().recv_capacity()
    }
    fn recv_write(&mut self, offset: usize, data: &[u8]) {
        self.0.borrow_mut().recv_write(offset, data)
    }
    fn recv_commit(&mut self, n: usize) {
        self.0.borrow_mut().recv_commit(n)
    }
}
