// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! A TLS connection over a TCP connection (`lib/socket`), for programs (note 0039, section 4):
//! [`TlsStream::connect`] makes the TCP connection, does the handshake and checks the
//! certificate against Mozilla's roots in one call, and then reads and writes like the
//! connection does.
//!
//! The certificate's dates are checked against the wall clock; a clock earlier than this
//! program was built (`PBR_BUILT`, the time of the source's last commit, which `cargo xtask`
//! gives the build) means it hasn't been set yet, which is reported as such rather than as a
//! certificate that isn't valid yet.

use crate::client::{Client, Config, Error, WebPki};
use alloc::boxed::Box;
use granite::time;
use pbr_socket::{Connection, Error as SocketError, Network};

/// When this program's source was last changed, in seconds since 1970 (0 if the build didn't
/// say).
fn built() -> i64 {
    option_env!("PBR_BUILT").and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// What went wrong with a TLS connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamError {
    /// TLS refused it (the certificate, the protocol, an alert).
    Tls(Error),
    /// The connection underneath failed.
    Socket(SocketError),
}

/// A TLS connection.
pub struct TlsStream {
    conn: Connection,
    client: Client,
    /// The connection underneath has ended.
    eof: bool,
}

impl TlsStream {
    /// Connects to `host` on `port` through the grant `net`, and does the handshake, all within
    /// `timeout_ms`, checking the certificate against Mozilla's roots.
    pub fn connect(
        net: &Network,
        host: &str,
        port: u16,
        timeout_ms: u32,
    ) -> Result<TlsStream, StreamError> {
        TlsStream::connect_with(
            net,
            host,
            port,
            timeout_ms,
            TlsStream::config(pbr_x509::roots::mozilla()),
        )
    }

    /// The usual configuration, trusting `roots`: the wall clock and the build's date for the
    /// certificates' dates, the kernel's random numbers, and HTTP/1.1 offered.
    pub fn config(roots: alloc::vec::Vec<pbr_x509::path::TrustAnchor<'static>>) -> Config {
        Config {
            verifier: Box::new(WebPki { roots, now: time::wall_seconds() as i64, built: built() }),
            // With the processor's AES instructions, AES-GCM is the fastest; without them,
            // ChaCha20-Poly1305 is, by far (note 0039, decision 3).
            aes_first: pbr_crypto::aes::fast(),
            alpn: Some(b"http/1.1"),
            random: Box::new(granite::random::fill),
        }
    }

    /// As [`TlsStream::connect`], with `config`.
    pub fn connect_with(
        net: &Network,
        host: &str,
        port: u16,
        timeout_ms: u32,
        config: Config,
    ) -> Result<TlsStream, StreamError> {
        let deadline = time::after_ms(u64::from(timeout_ms));
        let (conn, _) = net.connect(host, port, timeout_ms).map_err(StreamError::Socket)?;
        let mut s = TlsStream { conn, client: Client::new(config, host), eof: false };
        while !s.client.is_connected() {
            s.flush(deadline)?;
            s.fill(deadline)?;
        }
        s.flush(deadline)?;
        Ok(s)
    }

    /// Sends what the client has to send.
    fn flush(&mut self, deadline: u64) -> Result<(), StreamError> {
        let out = self.client.take_outgoing();
        if !out.is_empty() {
            self.conn.write_all(&out, deadline).map_err(StreamError::Socket)?;
        }
        Ok(())
    }

    /// Gives the client what has arrived (waiting for something, until `deadline`).
    fn fill(&mut self, deadline: u64) -> Result<(), StreamError> {
        let mut buf = [0u8; 16 * 1024];
        let n = self.conn.read(&mut buf, deadline).map_err(StreamError::Socket)?;
        if n == 0 {
            self.eof = true;
            return Err(StreamError::Tls(Error::Closed));
        }
        let r = self.client.receive(&buf[..n]);
        // Whatever the client owes (an alert, a key update) goes out even on an error.
        let _ = self.flush(deadline);
        r.map_err(StreamError::Tls)
    }

    /// Sends all of `data`, by `deadline`.
    pub fn write_all(&mut self, data: &[u8], deadline: u64) -> Result<(), StreamError> {
        self.client.write(data).map_err(StreamError::Tls)?;
        self.flush(deadline)
    }

    /// Reads up to `out.len()` bytes of the server's data, waiting until `deadline`. 0 once the
    /// server has closed (with close_notify, or by ending the connection after the data).
    pub fn read(&mut self, out: &mut [u8], deadline: u64) -> Result<usize, StreamError> {
        loop {
            let n = self.client.read(out);
            if n > 0 {
                return Ok(n);
            }
            if self.client.peer_closed() || self.eof {
                return Ok(0);
            }
            match self.fill(deadline) {
                Ok(()) => {}
                // A server that ends the TCP connection without close_notify after its answer
                // (HTTP/1.0's servers often do) has still finished.
                Err(StreamError::Tls(Error::Closed)) if self.eof => return Ok(0),
                Err(e) => return Err(e),
            }
        }
    }

    /// The cipher suite agreed.
    pub fn suite(&self) -> Option<crate::suite::Suite> {
        self.client.suite()
    }

    /// Says we are closing (close_notify), and sends it.
    pub fn close(&mut self) {
        self.client.close();
        let _ = self.flush(time::after_ms(1000));
    }
}
