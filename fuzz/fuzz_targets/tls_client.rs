// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The TLS client (`lib/tls`, note 0039, section 4). Whatever a server sends arrives before
//! anything about it can be trusted, so the client must answer any bytes with an alert and an
//! error, never a crash, a hang or unbounded memory. The input is cut into pieces (its first
//! byte says how large) and given to a fresh client as if from a server; whatever happens, the
//! client is then asked for what to send, for data, and to close. Without the server's keys a
//! fuzzer can't get past the encrypted part of the handshake, but everything before it (records,
//! ServerHello, HelloRetryRequest, alerts, the compatibility ChangeCipherSpec) is in reach, and
//! the verifier here accepts any chain so that nothing stops short for that reason.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_tls::client::{Client, Config, Verifier};
use pbr_x509::path::{Error, ServerName};

struct AcceptAll;

impl Verifier for AcceptAll {
    fn verify(&self, _: &[&[u8]], _: ServerName<'_>) -> Result<(), Error> {
        Ok(())
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&size, rest)) = data.split_first() else { return };
    let mut n = 0u8;
    let config = Config {
        verifier: Box::new(AcceptAll),
        aes_first: size & 1 == 0,
        alpn: Some(b"http/1.1"),
        random: Box::new(move |out: &mut [u8]| {
            for b in out.iter_mut() {
                n = n.wrapping_mul(31).wrapping_add(7);
                *b = n;
            }
        }),
    };
    let mut c = Client::new(config, if size & 2 == 0 { "www.test.pbr" } else { "192.168.77.1" });
    let _ = c.take_outgoing();
    for piece in rest.chunks(usize::from(size) + 1) {
        let r = c.receive(piece);
        let _ = c.take_outgoing();
        if r.is_err() {
            break;
        }
    }
    let _ = c.write(b"GET / HTTP/1.1\r\n\r\n");
    let mut buf = [0u8; 256];
    let _ = c.read(&mut buf);
    c.close();
    let _ = c.take_outgoing();
});
