// SPDX-License-Identifier: MPL-2.0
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
pub fn built() -> i64 {
    option_env!("PBR_BUILT").and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// What went wrong with a TLS connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamError {
    /// TLS refused it (the certificate, the protocol, an alert).
    Tls(Error),
    /// The connection underneath failed.
    Socket(SocketError),
    /// The connection underneath ended without the server saying it was done (close_notify).
    /// Anyone on the way can end it, so what has arrived may not be all there was: a caller that
    /// can't tell from the data itself that it is whole must not take it as whole.
    Truncated,
}

/// A TLS connection.
pub struct TlsStream {
    conn: Connection,
    client: Client,
    /// Why no more can be read or written, once something went wrong: the same answer every time,
    /// so that an error never turns into "the end".
    failed: Option<StreamError>,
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
        let mut s = TlsStream { conn, client: Client::new(config, host), failed: None };
        while !s.client.is_connected() {
            s.flush(deadline)?;
            s.fill(deadline)?;
        }
        s.flush(deadline)?;
        Ok(s)
    }

    /// Sends what the client has to send. If that fails part way, half a record may have gone,
    /// and the server could make nothing of what came after it: so nothing may.
    fn flush(&mut self, deadline: u64) -> Result<(), StreamError> {
        let out = self.client.take_outgoing();
        if out.is_empty() {
            return Ok(());
        }
        self.conn.write_all(&out, deadline).map_err(|e| self.fail(StreamError::Socket(e)))
    }

    /// Notes `e` as why the stream no longer works, if nothing else was.
    fn fail(&mut self, e: StreamError) -> StreamError {
        *self.failed.get_or_insert(e)
    }

    /// Gives the client what has arrived (waiting for something, until `deadline`).
    fn fill(&mut self, deadline: u64) -> Result<(), StreamError> {
        // `Connection::read` looks at the clock only when it has to wait, and a server may always
        // have more ready, none of it any use to us.
        if time::now() >= deadline {
            return Err(StreamError::Socket(SocketError::TimedOut));
        }
        let mut buf = [0u8; 16 * 1024];
        // (Running out of time isn't noted as a failure: nothing is lost, and more may come.)
        let n = self.conn.read(&mut buf, deadline).map_err(StreamError::Socket)?;
        if n == 0 {
            return Err(self.fail(StreamError::Truncated));
        }
        if let Err(e) = self.client.receive(&buf[..n]) {
            let e = self.fail(StreamError::Tls(e));
            // The alert owed goes out if it can.
            let _ = self.flush(deadline);
            return Err(e);
        }
        self.flush(deadline)
    }

    /// Sends all of `data`, by `deadline`.
    pub fn write_all(&mut self, data: &[u8], deadline: u64) -> Result<(), StreamError> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        self.client.write(data).map_err(StreamError::Tls)?;
        self.flush(deadline)
    }

    /// Reads up to `out.len()` bytes of the server's data, waiting until `deadline`. 0 once the
    /// server has said it is done (close_notify); if the connection ends without that, what
    /// arrived is given first and then [`StreamError::Truncated`].
    pub fn read(&mut self, out: &mut [u8], deadline: u64) -> Result<usize, StreamError> {
        loop {
            let n = self.client.read(out);
            if n > 0 {
                return Ok(n);
            }
            if let Some(e) = self.failed {
                return Err(e);
            }
            if self.client.peer_closed() {
                return Ok(0);
            }
            // (An error is given once what came before it has been read.)
            if let Err(e) = self.fill(deadline)
                && self.failed.is_none()
            {
                return Err(e);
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
