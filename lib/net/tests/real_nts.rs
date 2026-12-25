// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Our NTS (note 0039, section 7) with the two real operators the network service uses, over the
//! host's own network. Never run by itself, since the tests don't touch the internet (note
//! 0043); run it by hand after a change to TLS or NTS, or to see whether the servers still do
//! what we expect:
//!
//!     cargo test -p pbr-net --test real_nts -- --ignored --nocapture

use pbr_net::wire::{ntp, nts};
use pbr_tls::client::{Client, Config, WebPki};
use std::io::{Read, Write};
use std::net::{TcpStream, UdpSocket};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap()
}

fn random(out: &mut [u8]) {
    std::fs::File::open("/dev/urandom").unwrap().read_exact(out).unwrap();
}

/// How far the host's clock is from `host`'s, in seconds.
fn ask(host: &str) -> f64 {
    let config = Config {
        verifier: Box::new(WebPki {
            roots: pbr_x509::roots::mozilla(),
            now: now().as_secs() as i64,
            built: 0,
        }),
        aes_first: true,
        alpn: Some(nts::ALPN),
        random: Box::new(random),
    };
    let mut sock = TcpStream::connect((host, nts::KE_PORT)).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut tls = Client::new(config, host);
    let (mut asked, mut reply, mut buf) = (false, Vec::new(), [0u8; 4096]);
    let agreement = loop {
        if tls.is_connected() && !asked {
            assert_eq!(tls.alpn(), Some(nts::ALPN));
            tls.write(&nts::agreement_request()).unwrap();
            asked = true;
        }
        sock.write_all(&tls.take_outgoing()).unwrap();
        let n = sock.read(&mut buf).unwrap();
        assert_ne!(n, 0, "{host} hung up");
        tls.receive(&buf[..n]).unwrap();
        loop {
            match tls.read(&mut buf) {
                0 => break,
                n => reply.extend_from_slice(&buf[..n]),
            }
        }
        if let Some(a) = nts::parse_agreement(&reply).unwrap() {
            break a;
        }
    };
    println!(
        "{host}: {:?}, {} cookies of {} bytes, time from {:?} port {}",
        tls.suite().unwrap(),
        agreement.cookies.len(),
        agreement.cookies[0].len(),
        agreement.server,
        agreement.port
    );
    let key = |to_us| tls.export(nts::EXPORT_LABEL, &nts::export_context(to_us), 32).unwrap();
    let cookies = agreement.cookies.clone();
    let mut keys = nts::Association::new(&key(false), &key(true), cookies).unwrap();

    let to = agreement.server.as_deref().unwrap_or(host);
    let udp =
        UdpSocket::bind(if sock.peer_addr().unwrap().is_ipv6() { "[::]:0" } else { "0.0.0.0:0" });
    let udp = udp.unwrap();
    udp.connect((to, agreement.port)).unwrap();
    udp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    // A few tries, since UDP may lose any of them.
    for _ in 0..4 {
        let (mut stamp, mut id, mut nonce) = ([0; 8], [0; 32], [0; 16]);
        random(&mut stamp);
        random(&mut id);
        random(&mut nonce);
        let stamp = u64::from_be_bytes(stamp);
        let mut q = Vec::new();
        assert!(keys.question(&mut q, stamp, &id, &nonce));
        let sent = now().as_nanos() as i128;
        udp.send(&q).unwrap();
        let Ok(n) = udp.recv(&mut buf) else { continue };
        let back = now().as_nanos() as i128;
        assert_eq!(keys.open(&buf[..n], &id), Ok(nts::Answer::Genuine));
        let r = ntp::parse(&buf[..n]).unwrap();
        assert!(r.origin == stamp && (1..16).contains(&r.stratum));
        assert_eq!(keys.cookies(), nts::COOKIES, "a new cookie for the one spent");
        let theirs = ntp::to_unix_ns(r.receive, sent) + ntp::to_unix_ns(r.transmit, back);
        return (theirs - sent - back) as f64 / 2e9;
    }
    panic!("{host} gave keys, but {to} port {} never answered", agreement.port);
}

#[test]
#[ignore = "asks real servers on the internet; run by hand"]
fn the_real_servers_prove_their_time() {
    for host in ["time.cloudflare.com", "nts.netnod.se"] {
        let off = ask(host);
        println!("{host}: this computer's clock is {off:+.4} s from it");
        assert!(off.abs() < 60.0);
    }
}
