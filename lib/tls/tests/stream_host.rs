// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! `TlsStream` on the host. Its file is built only for PrettyBigRock, where `granite` and
//! `lib/socket` are; here it is compiled again, unchanged, over stand-ins for the two that keep
//! `lib/socket`'s rules (`Connection::read` gives what has arrived whatever the time is, and
//! only looks at the deadline when there is nothing) with a clock the test moves.

#![allow(missing_docs)] // the stand-ins are public only so that stream.rs finds them

extern crate alloc;
// `granite::time` and `pbr_socket::Connection` in stream.rs are then the modules below.
extern crate self as granite;
extern crate self as pbr_socket;

mod server;
#[allow(dead_code)] // only what the tests use
#[path = "../src/stream.rs"]
mod stream;

pub use pbr_tls::{client, suite};
use server::*;
use std::cell::Cell;
use std::sync::Mutex;
use stream::{StreamError, TlsStream};

thread_local! {
    /// Nanoseconds.
    static NOW: Cell<u64> = const { Cell::new(0) };
}

pub mod time {
    pub fn now() -> u64 {
        super::NOW.get()
    }
    pub fn after_ms(ms: u64) -> u64 {
        now() + ms * 1_000_000
    }
    pub fn wall_seconds() -> u64 {
        1_800_000_000
    }
}

pub mod random {
    pub fn fill(out: &mut [u8]) {
        out.fill(1);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    TimedOut,
}

/// What the other end does: given what the client has sent, more bytes; `None` ends the
/// connection; no bytes means nothing arrives before the deadline.
type Script = Box<dyn FnMut(Vec<u8>) -> Option<Vec<u8>>>;

pub struct Connection {
    script: Script,
    sent: Vec<u8>,
    arrived: Vec<u8>,
    ended: bool,
}

thread_local! {
    /// The next write gets only this many bytes out before its deadline.
    static STUCK_AFTER: Cell<Option<usize>> = const { Cell::new(None) };
    /// How many bytes have been written.
    static WROTE: Cell<usize> = const { Cell::new(0) };
}

impl Connection {
    pub fn read(&mut self, out: &mut [u8], deadline: u64) -> Result<usize, Error> {
        // Ten microseconds a read.
        NOW.set(NOW.get() + 10_000);
        assert!(NOW.get() < deadline + 5_000_000_000, "still reading 5 seconds past the deadline");
        if self.arrived.is_empty() && !self.ended {
            match (self.script)(std::mem::take(&mut self.sent)) {
                None => self.ended = true,
                Some(b) => self.arrived = b,
            }
        }
        if self.ended && self.arrived.is_empty() {
            return Ok(0);
        }
        if self.arrived.is_empty() {
            NOW.set(deadline.max(NOW.get()));
            return Err(Error::TimedOut);
        }
        let n = out.len().min(self.arrived.len());
        out[..n].copy_from_slice(&self.arrived[..n]);
        self.arrived.drain(..n);
        Ok(n)
    }
    pub fn write_all(&mut self, data: &[u8], _: u64) -> Result<(), Error> {
        let n = STUCK_AFTER.take().unwrap_or(data.len()).min(data.len());
        self.sent.extend_from_slice(&data[..n]);
        WROTE.set(WROTE.get() + n);
        if n < data.len() { Err(Error::TimedOut) } else { Ok(()) }
    }
}

pub struct Network(Mutex<Option<Script>>);

impl Network {
    pub fn connect(&self, _: &str, _: u16, _: u32) -> Result<(Connection, ()), Error> {
        let script = self.0.lock().unwrap().take().unwrap();
        Ok((Connection { script, sent: Vec::new(), arrived: Vec::new(), ended: false }, ()))
    }
}

/// Connects to a server that is honest until connected, and then does as `then` says.
fn stream(mut then: impl FnMut(&mut Server) -> Option<Vec<u8>> + 'static) -> TlsStream {
    let mut s = Server::new(suite::Suite::Aes128GcmSha256, X25519);
    let mut greeted = false;
    let script = move |sent: Vec<u8>| {
        if greeted {
            return then(&mut s);
        }
        greeted = true;
        s.client_hello(&sent);
        let m = s.hello().message();
        let mut wire = plain(22, &m);
        s.said_hello(&m);
        wire.extend(s.flight());
        Some(wire)
    };
    let net = Network(Mutex::new(Some(Box::new(script))));
    TlsStream::connect_with(&net, "www.test.pbr", 443, 1000, config()).unwrap()
}

#[test]
fn a_proper_end() {
    let mut step = 0;
    let mut t = stream(move |s| {
        step += 1;
        match step {
            1 => Some(s.seal(23, b"page")),
            2 => Some(s.seal(21, &[1, 0])),
            _ => None,
        }
    });
    let mut buf = [0; 100];
    assert_eq!(t.read(&mut buf, time::after_ms(1000)), Ok(4));
    assert_eq!(t.read(&mut buf, time::after_ms(1000)), Ok(0));
}

/// Someone in the middle ends the TCP connection part way through a page. The reader must be
/// able to tell that from the server's own end (RFC 8446, 6.1: "a truncation attack").
#[test]
fn a_cut_connection_isnt_a_proper_end() {
    let mut said = false;
    let mut t = stream(move |s| {
        if std::mem::replace(&mut said, true) {
            return None;
        }
        // Half a page, and even part of the next record.
        let mut wire = s.seal(23, b"Balance: 1");
        let next = s.seal(23, b",000,000");
        wire.extend(&next[..9]);
        Some(wire)
    });
    let mut buf = [0; 100];
    assert_eq!(t.read(&mut buf, time::after_ms(1000)), Ok(10));
    let end = t.read(&mut buf, time::after_ms(1000));
    assert!(end.is_err(), "the same answer as for close_notify: {end:?}");
}

/// After an error, reading again must not turn into "the end".
#[test]
fn an_error_stays_an_error() {
    let mut said = false;
    let mut t = stream(move |s| {
        if std::mem::replace(&mut said, true) {
            return None;
        }
        let mut r = s.seal(23, b"forged");
        r[7] ^= 1;
        Some(r)
    });
    let mut buf = [0; 100];
    let first = t.read(&mut buf, time::after_ms(1000));
    assert_eq!(first, Err(StreamError::Tls(client::Error::Protocol(20))));
    let second = t.read(&mut buf, time::after_ms(1000));
    assert!(second.is_err(), "first {first:?}, then {second:?}");
}

/// A server that always has another record of nothing ready must not hold a reader past its
/// deadline.
#[test]
fn empty_records_dont_outlast_the_deadline() {
    let mut t = stream(|s| Some(s.seal(23, &[])));
    let mut buf = [0; 100];
    assert!(t.read(&mut buf, time::after_ms(1000)).is_err());
}

/// Nor may a machine in the middle, with ChangeCipherSpec, hold one still connecting.
#[test]
fn change_cipher_specs_dont_outlast_the_deadline() {
    let mut s = Server::new(suite::Suite::Aes128GcmSha256, X25519);
    let mut greeted = false;
    let script = move |sent: Vec<u8>| {
        if std::mem::replace(&mut greeted, true) {
            return Some(ccs());
        }
        s.client_hello(&sent);
        Some(plain(22, &s.hello().message()))
    };
    let net = Network(Mutex::new(Some(Box::new(script))));
    assert!(TlsStream::connect_with(&net, "www.test.pbr", 443, 1000, config()).is_err());
}

/// A write that ran out of time part way through a record leaves half a record sent. What is
/// written next must follow the other half, or be refused; not follow a hole.
#[test]
fn a_write_that_timed_out_leaves_no_hole() {
    let mut t = stream(|s| Some(s.seal(23, b"x")));
    STUCK_AFTER.set(Some(10));
    let first = t.write_all(b"pay 100 pounds to alice", time::after_ms(1000));
    assert!(first.is_err());
    let second = t.write_all(b"and then log out", time::after_ms(1000));
    assert!(second.is_err(), "taken, though the server can read nothing after half a record");
}

/// `lib/socket`'s `Connection::read` gives what has arrived whatever the time is; so must this
/// ("reads and writes like the connection does"). An app that polls with a deadline of now is
/// otherwise never given anything, and never told of the end.
#[test]
fn what_has_arrived_is_given_whatever_the_time() {
    let mut step = 0;
    let mut t = stream(move |s| {
        step += 1;
        match step {
            1 => Some(s.seal(23, b"page")),
            _ => Some(s.seal(21, &[1, 0])),
        }
    });
    let mut buf = [0; 100];
    let got: Vec<_> = (0..20).map(|_| t.read(&mut buf, time::now())).collect();
    assert!(got.contains(&Ok(4)), "20 polls of a connection with data ready: {got:?}");
}

/// Reading into no room answers 0 at once, as `Connection::read` does; it doesn't wait, and
/// doesn't gather whatever the server sends in memory.
#[test]
fn a_read_with_no_room_doesnt_gather_the_page() {
    use std::rc::Rc;
    let sent = Rc::new(Cell::new(0usize));
    let count = sent.clone();
    let mut t = stream(move |s| {
        count.set(count.get() + 16_000);
        (count.get() < 64 << 20).then(|| s.seal(23, &[b'x'; 16_000]))
    });
    let got = t.read(&mut [], time::after_ms(1000));
    assert!(sent.get() <= 32_000, "{got:?} after taking {} bytes into memory", sent.get());
}

/// "Half a record may have gone, and the server could make nothing of what came after it: so
/// nothing may" (`flush`): not `close`'s alert either.
#[test]
fn a_close_after_half_a_record_sends_nothing() {
    let mut t = stream(|s| Some(s.seal(23, b"x")));
    STUCK_AFTER.set(Some(10));
    assert!(t.write_all(b"pay 100 pounds to alice", time::after_ms(1000)).is_err());
    let before = WROTE.get();
    t.close();
    assert_eq!(WROTE.get() - before, 0, "bytes sent after half a record");
}

/// A server may answer and stop listening while the application still writes (HTTP's 413, RFC
/// 9110, 15.5.14). The write fails; the answer, already here, can still be read, as it can
/// from a `Connection`.
#[test]
fn an_answer_is_read_after_a_write_failed() {
    let mut t = stream(|s| Some(s.seal(23, b"413 too much")));
    STUCK_AFTER.set(Some(10));
    assert!(t.write_all(&[b'x'; 5000], time::after_ms(1000)).is_err());
    let mut buf = [0; 100];
    assert_eq!(t.read(&mut buf, time::after_ms(1000)), Ok(12));
}
