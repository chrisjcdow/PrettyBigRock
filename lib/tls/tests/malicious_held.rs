// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Attacks by a malicious server or a machine in the middle that the client must refuse
//! (note 0039, decision 10). `malicious_server.rs` has the ones that once got through.

mod server;

use pbr_tls::client::{Client, Error, alert};
use pbr_tls::record::content::{ALERT, APPLICATION_DATA, CHANGE_CIPHER_SPEC, HANDSHAKE};
use pbr_tls::suite::Suite;
use server::*;

const S: Suite = Suite::Aes128GcmSha256;
const SUITES: [Suite; 3] =
    [Suite::Aes128GcmSha256, Suite::Aes256GcmSha384, Suite::ChaCha20Poly1305Sha256];

/// The connection must have ended with this alert, and must be of no more use.
#[track_caller]
fn refused(c: &mut Client, got: Result<(), Error>, want: u8) {
    assert_eq!(got, Err(Error::Protocol(want)));
    dead(c);
}

#[track_caller]
fn dead(c: &mut Client) {
    assert!(!c.is_connected());
    c.take_outgoing();
    assert_eq!(c.write(b"secret"), Err(Error::Closed));
    assert_eq!(c.receive(&ccs()), Err(Error::Closed));
    assert!(c.take_outgoing().is_empty());
}

#[test]
fn honest_servers_are_accepted_in_every_suite_and_group() {
    for suite in SUITES {
        for group in [HYBRID, X25519] {
            // All at once, and a byte at a time.
            for piece in [usize::MAX, 1] {
                let (mut c, mut s) = begin(suite, group);
                let m = s.hello().message();
                let mut wire = plain(HANDSHAKE, &m);
                s.said_hello(&m);
                wire.extend(ccs());
                wire.extend(s.flight());
                wire.extend(s.seal(APPLICATION_DATA, b"hello"));
                for p in wire.chunks(piece) {
                    c.receive(p).unwrap();
                }
                assert!(c.is_connected());
                assert_eq!(read_all(&mut c), b"hello");
            }
        }
    }
}

#[test]
fn every_handshake_message_left_out_or_swapped() {
    // EncryptedExtensions, Certificate, CertificateVerify, Finished: every sequence of up to
    // four of these, each message honest for what was said before it, but the right one.
    let mut tried = 0;
    for n in 1..=4u32 {
        for code in 0..4u32.pow(n) {
            let order: Vec<u32> = (0..n).map(|i| code / 4u32.pow(i) % 4).collect();
            let right = order == [0, 1, 2, 3];
            let prefix = [0, 1, 2, 3].starts_with(&order);
            let (mut c, mut s) = greeted();
            let mut result = Ok(());
            for o in &order {
                let m = match o {
                    0 => s.encrypted_extensions(&[]),
                    1 => s.certificate(),
                    2 => s.verify(),
                    _ => s.finished(),
                };
                let r = s.seal_handshake(&m);
                result = result.and(c.receive(&r));
            }
            assert_eq!(c.is_connected(), right, "{order:?}");
            assert_eq!(result.is_ok(), prefix, "{order:?}");
            tried += 1;
        }
    }
    assert_eq!(tried, 340);
}

#[test]
fn other_messages_at_every_point_of_the_handshake() {
    // Every message type, at every point where it isn't the one expected.
    for at in 0..5 {
        for kind in 0..=255u8 {
            for body in [&b""[..], &[0], &[0, 0, 0]] {
                let expected = [2, 8, 11, 15, 20][at];
                if kind == expected || (at == 2 && kind == 13) {
                    continue;
                }
                let (mut c, mut s) = if at == 0 { begin(S, X25519) } else { greeted() };
                let honest =
                    [s.encrypted_extensions(&[]), s.certificate(), s.verify(), s.finished()];
                for m in honest.iter().take(at.saturating_sub(1)) {
                    let r = s.seal_handshake(m);
                    c.receive(&r).unwrap();
                }
                let m = message(kind, body);
                let r = if at == 0 { plain(HANDSHAKE, &m) } else { s.seal_handshake(&m) };
                let got = c.receive(&r);
                refused(&mut c, got, alert::UNEXPECTED_MESSAGE);
            }
        }
    }
}

#[test]
fn after_the_handshake_only_tickets_and_key_updates() {
    for kind in 0..=255u8 {
        if kind == 4 {
            continue;
        }
        let (mut c, mut s) = connected();
        let r = s.seal_handshake(&message(kind, &[]));
        let got = c.receive(&r);
        let want = if kind == 24 { alert::ILLEGAL_PARAMETER } else { alert::UNEXPECTED_MESSAGE };
        refused(&mut c, got, want);
    }
    for bad in [&[2u8][..], &[0, 0], &[255]] {
        let (mut c, mut s) = connected();
        let r = s.seal_handshake(&message(24, bad));
        let got = c.receive(&r);
        refused(&mut c, got, alert::ILLEGAL_PARAMETER);
    }
}

#[test]
fn spoiled_server_hellos() {
    type Spoil = fn(&mut Hello);
    let cases: &[(&str, Spoil, u8)] = &[
        ("version", |h| h.version = 0x0304, alert::ILLEGAL_PARAMETER),
        ("session changed", |h| h.session[31] ^= 1, alert::ILLEGAL_PARAMETER),
        ("session missing", |h| h.session.clear(), alert::ILLEGAL_PARAMETER),
        ("session short", |h| h.session.truncate(31), alert::ILLEGAL_PARAMETER),
        ("suite not offered", |h| h.suite = 0x1304, alert::ILLEGAL_PARAMETER),
        ("suite of TLS 1.2", |h| h.suite = 0xc02f, alert::ILLEGAL_PARAMETER),
        ("compression", |h| h.compression = 1, alert::ILLEGAL_PARAMETER),
        ("no key share", |h| drop(h.exts.pop()), alert::MISSING_EXTENSION),
        ("TLS 1.2 chosen", |h| h.exts[0] = ext(43, &[3, 3]), alert::ILLEGAL_PARAMETER),
        ("a draft", |h| h.exts[0] = ext(43, &[0x7f, 28]), alert::ILLEGAL_PARAMETER),
        ("a list of versions", |h| h.exts[0] = ext(43, &[2, 3, 4]), alert::DECODE_ERROR),
        ("version twice", |h| h.exts.push(ext(43, &[3, 4])), alert::ILLEGAL_PARAMETER),
        ("share twice", |h| h.exts.push(h.exts[1].clone()), alert::ILLEGAL_PARAMETER),
        ("a cookie", |h| h.exts.push(ext(44, &[0, 1, 9])), alert::UNSUPPORTED_EXTENSION),
        ("a pre-shared key", |h| h.exts.push(ext(41, &[0, 0])), alert::UNSUPPORTED_EXTENSION),
        ("ALPN here", |h| h.exts.push(ext(16, &[0])), alert::UNSUPPORTED_EXTENSION),
        ("group without a share", |h| h.exts[1] = ext(51, &[0, 0x1d]), alert::DECODE_ERROR),
    ];
    for (what, spoil, want) in cases {
        let (mut c, mut s) = begin(S, X25519);
        let mut h = s.hello();
        spoil(&mut h);
        let got = c.receive(&plain(HANDSHAKE, &h.message()));
        assert_eq!(got, Err(Error::Protocol(*want)), "{what}");
        dead(&mut c);
    }
    // No version at all is TLS 1.2, with or without RFC 8446's downgrade marks.
    for mark in [0, 1] {
        let (mut c, mut s) = begin(S, X25519);
        let mut h = s.hello();
        h.exts.clear();
        h.suite = 0xc02f;
        h.random[24..].copy_from_slice(b"DOWNGRD\x01");
        h.random[31] = mark;
        assert_eq!(c.receive(&plain(HANDSHAKE, &h.message())), Err(Error::Version));
        dead(&mut c);
    }
    // Every shortening of it, and a byte more.
    let (_, mut s) = begin(S, X25519);
    let whole = s.hello().message();
    for n in 0..whole.len() - 4 {
        let (mut c, _) = begin(S, X25519);
        let got = c.receive(&plain(HANDSHAKE, &message(2, &whole[4..4 + n])));
        assert!(matches!(got, Err(Error::Protocol(_))), "{n}: {got:?}");
    }
    let mut long = whole[4..].to_vec();
    long.push(0);
    let (mut c, _) = begin(S, X25519);
    let got = c.receive(&plain(HANDSHAKE, &message(2, &long)));
    refused(&mut c, got, alert::DECODE_ERROR);
}

#[test]
fn bad_key_shares() {
    let try_share = |group: u16, share: &[u8]| {
        let (mut c, mut s) = begin(S, X25519);
        let mut h = s.hello();
        h.exts[1] = s.key_share(group, share);
        let got = c.receive(&plain(HANDSHAKE, &h.message()));
        refused(&mut c, got, alert::ILLEGAL_PARAMETER);
    };
    for n in [0, 1, 31, 33, 64, 1120] {
        try_share(X25519, &vec![9; n]);
    }
    // The points of small order, which give zeros whatever our key: as given, with the top bit
    // set, and above the prime.
    let mut small: Vec<[u8; 32]> = vec![[0; 32], [0; 32]];
    small[1][0] = 1;
    for h in [
        "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800",
        "5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157",
        "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
    ] {
        let b: Vec<u8> =
            (0..64).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect();
        small.push(b.try_into().unwrap());
    }
    for p in small {
        for top in [0, 0x80] {
            let mut p = p;
            p[31] |= top;
            try_share(X25519, &p);
            // The same as the hybrid's classical half: a good ML-KEM half doesn't excuse it.
            let mut both = vec![0x55; 1088];
            both.extend(p);
            try_share(HYBRID, &both);
        }
    }
    for n in [0, 32, 1088, 1119, 1121, 1184 + 32] {
        try_share(HYBRID, &vec![9; n]);
    }
    // Groups we named but sent no share for, and ones we didn't name.
    try_share(P256, &[4; 65]);
    try_share(0x0018, &[4; 97]);
    try_share(0x11eb, &[4; 1153]);
}

#[test]
fn a_forged_ml_kem_half_or_the_halves_the_wrong_way_round_agree_on_nothing() {
    for wrong in 0..3 {
        let (mut c, mut s) = begin(S, HYBRID);
        let mut h = s.hello();
        match wrong {
            0 => {
                // A ciphertext bit changed: ML-KEM gives another secret, not an error.
                let mut share = h.exts[1][8..].to_vec();
                share[100] ^= 1;
                h.exts[1] = s.key_share(HYBRID, &share);
            }
            1 => s.shared.rotate_left(32), // the X25519 secret first
            _ => s.shared.truncate(32),    // ML-KEM's alone
        }
        let m = h.message();
        c.receive(&plain(HANDSHAKE, &m)).unwrap();
        s.said_hello(&m);
        let ee = s.encrypted_extensions(&[]);
        let r = s.seal_handshake(&ee);
        let got = c.receive(&r);
        refused(&mut c, got, alert::BAD_RECORD_MAC);
    }
}

#[test]
fn a_retry_is_honoured_once_and_for_p256_only() {
    for suite in SUITES {
        for cookie in [None, Some(&b"remember me"[..])] {
            let (mut c, mut s) = begin(suite, P256);
            let random = s.transcript[6..38].to_vec();
            let m = s.retry(cookie).message();
            c.receive(&plain(HANDSHAKE, &m)).unwrap();
            c.receive(&ccs()).unwrap();
            s.retried(&m);
            let old = s.exts.clone();
            s.client_hello(&c.take_outgoing());
            // The second hello is the first but for the share and the cookie.
            assert_eq!(s.shares.iter().map(|(g, _)| *g).collect::<Vec<_>>(), [P256]);
            let but = |e: &[(u16, Vec<u8>)]| -> Vec<_> {
                e.iter().filter(|(k, _)| !matches!(k, 44 | 51)).cloned().collect()
            };
            assert_eq!(but(&old), but(&s.exts));
            let at = s.transcript.windows(32).filter(|w| *w == random).count();
            assert_eq!(at, 1, "the same random");
            let back = s.exts.iter().find(|(k, _)| *k == 44).map(|(_, v)| v[2..].to_vec());
            assert_eq!(back.as_deref(), cookie);
            let m = s.hello().message();
            c.receive(&plain(HANDSHAKE, &m)).unwrap();
            s.said_hello(&m);
            let flight = s.flight();
            c.receive(&flight).unwrap();
            assert!(c.is_connected());
        }
    }
    // For a group with a share already, or none of ours.
    for group in [X25519, HYBRID, 0x0018, 0] {
        let (mut c, s) = begin(S, group);
        let got = c.receive(&plain(HANDSHAKE, &s.retry(Some(b"x")).message()));
        refused(&mut c, got, alert::ILLEGAL_PARAMETER);
    }
}

fn retried() -> (Client, Server) {
    let (mut c, mut s) = begin(S, P256);
    let m = s.retry(None).message();
    c.receive(&plain(HANDSHAKE, &m)).unwrap();
    s.retried(&m);
    s.client_hello(&c.take_outgoing());
    (c, s)
}

#[test]
fn after_a_retry() {
    // Another retry, whatever for.
    for group in [P256, X25519, HYBRID] {
        let (mut c, mut s) = retried();
        s.group = group;
        assert!(c.receive(&plain(HANDSHAKE, &s.retry(Some(b"y")).message())).is_err());
        dead(&mut c);
    }
    // Another suite than the retry's.
    let (mut c, mut s) = retried();
    s.suite = Suite::Aes256GcmSha384;
    let m = s.hello().message();
    let got = c.receive(&plain(HANDSHAKE, &m));
    refused(&mut c, got, alert::ILLEGAL_PARAMETER);
    // A share for the group dropped from the second hello.
    let (mut c, mut s) = retried();
    let mut h = s.hello();
    h.exts[1] = s.key_share(X25519, &[9; 32]);
    let got = c.receive(&plain(HANDSHAKE, &h.message()));
    refused(&mut c, got, alert::ILLEGAL_PARAMETER);
    // Points not on the curve, compressed, at infinity, or of the wrong length.
    let mut off = [4; 65];
    off[1..].fill(1);
    for bad in [&off[..], &[0], &[], &[2; 33], &[4; 64], &[4; 66], &[0xff; 65]] {
        let (mut c, mut s) = retried();
        let mut h = s.hello();
        h.exts[1] = s.key_share(P256, bad);
        let got = c.receive(&plain(HANDSHAKE, &h.message()));
        refused(&mut c, got, alert::ILLEGAL_PARAMETER);
    }
    // A transcript without the "message hash": both hellos as they were.
    let (mut c, mut s) = begin(S, P256);
    let m = s.retry(None).message();
    c.receive(&plain(HANDSHAKE, &m)).unwrap();
    s.transcript.extend_from_slice(&m);
    s.client_hello(&c.take_outgoing());
    let m = s.hello().message();
    c.receive(&plain(HANDSHAKE, &m)).unwrap();
    s.said_hello(&m);
    let flight = s.flight();
    assert!(c.receive(&flight).is_err());
}

#[test]
fn messages_across_a_key_change() {
    // Anything in the clear after the ServerHello in its record, whole or a part.
    for tail in [&message(8, &[0, 0])[..], &[8], &[8, 0, 0, 2]] {
        let (mut c, mut s) = begin(S, X25519);
        let mut m = s.hello().message();
        m.extend_from_slice(tail);
        let got = c.receive(&plain(HANDSHAKE, &m));
        refused(&mut c, got, alert::UNEXPECTED_MESSAGE);
    }
    // Anything after Finished under the handshake keys.
    for tail in [&message(4, &[0])[..], &[4], &message(24, &[0])] {
        let (mut c, mut s) = greeted();
        for m in [s.encrypted_extensions(&[]), s.certificate(), s.verify()] {
            let r = s.seal_handshake(&m);
            c.receive(&r).unwrap();
        }
        let mut m = s.finished();
        m.extend_from_slice(tail);
        let r = s.seal_handshake(&m);
        let got = c.receive(&r);
        refused(&mut c, got, alert::UNEXPECTED_MESSAGE);
    }
    // A whole record under the handshake keys after Finished, and one in the clear after the
    // ServerHello.
    let (mut c, mut s) = greeted();
    for m in [s.encrypted_extensions(&[]), s.certificate(), s.verify(), s.finished()] {
        let r = s.seal_handshake(&m);
        c.receive(&r).unwrap();
    }
    let r = s.seal(APPLICATION_DATA, b"old keys");
    let got = c.receive(&r);
    refused(&mut c, got, alert::BAD_RECORD_MAC);
    for kind in [ALERT, HANDSHAKE] {
        let (mut c, _) = greeted();
        let got = c.receive(&plain(kind, &[1, 0]));
        refused(&mut c, got, alert::UNEXPECTED_MESSAGE);
    }
}

#[test]
fn flights_packed_and_split_every_way() {
    for size in [1, 3, 5, 64, 100, 10_000] {
        let (mut c, mut s) = greeted();
        let all = [s.encrypted_extensions(&[]), s.certificate(), s.verify(), s.finished()].concat();
        for piece in all.chunks(size) {
            let r = s.seal_handshake(piece);
            c.receive(&r).unwrap();
        }
        assert!(c.is_connected(), "{size}");
    }
}

#[test]
fn empty_and_malformed_records() {
    for kind in [HANDSHAKE, ALERT] {
        let (mut c, _) = begin(S, X25519);
        assert!(c.receive(&plain(kind, &[])).is_err());
        let (mut c, mut s) = connected();
        let r = s.seal(kind, &[]);
        assert!(c.receive(&r).is_err());
        dead(&mut c);
    }
    // All zeros inside, unknown types inside, ChangeCipherSpec inside.
    let (mut c, mut s) = connected();
    let r = s.seal_inner(&[0; 40]);
    assert!(c.receive(&r).is_err());
    dead(&mut c);
    for kind in (1..=255).filter(|k| !matches!(*k, ALERT | HANDSHAKE | APPLICATION_DATA)) {
        let (mut c, mut s) = connected();
        let r = s.seal(kind, &[1]);
        let got = c.receive(&r);
        refused(&mut c, got, alert::UNEXPECTED_MESSAGE);
        // And as the outer type, before and after the keys.
        let (mut c, mut s) = connected();
        let mut r = s.seal(APPLICATION_DATA, b"x");
        r[0] = kind;
        let got = c.receive(&r);
        refused(&mut c, got, alert::UNEXPECTED_MESSAGE);
        // (A ChangeCipherSpec is dropped then, as it should be; nothing else is.)
        let (mut c, _) = begin(S, X25519);
        let dropped = c.receive(&plain(kind, &[1])).is_ok();
        assert_eq!(dropped, kind == CHANGE_CIPHER_SPEC, "record type {kind}");
    }
    // Application data in the clear, and encrypted before the handshake's end.
    let (mut c, _) = begin(S, X25519);
    let got = c.receive(&plain(APPLICATION_DATA, b"x"));
    refused(&mut c, got, alert::UNEXPECTED_MESSAGE);
    for said in 0..4 {
        let (mut c, mut s) = greeted();
        let ms = [s.encrypted_extensions(&[]), s.certificate(), s.verify()];
        for m in &ms[..said] {
            let r = s.seal_handshake(m);
            c.receive(&r).unwrap();
        }
        let r = s.seal(APPLICATION_DATA, b"x");
        let got = c.receive(&r);
        refused(&mut c, got, alert::UNEXPECTED_MESSAGE);
        assert!(read_all(&mut c).is_empty());
    }
    // Too short to hold a tag and a type.
    for n in 0..17 {
        let (mut c, _) = connected();
        let got = c.receive(&plain(APPLICATION_DATA, &vec![0; n]));
        refused(&mut c, got, alert::BAD_RECORD_MAC);
    }
    // A length over the limit is refused from the header alone.
    for (h, connect) in [([22, 3, 3, 0x41, 1], false), ([23, 3, 3, 0x41, 1], true)] {
        let mut c = if connect { connected().0 } else { begin(S, X25519).0 };
        let got = c.receive(&h);
        refused(&mut c, got, alert::RECORD_OVERFLOW);
    }
    let (mut c, _) = begin(S, X25519);
    let got = c.receive(&plain(HANDSHAKE, &[2; 16385]));
    refused(&mut c, got, alert::RECORD_OVERFLOW);
}

#[test]
fn change_cipher_spec() {
    // Before a ServerHello (nothing in 5's text allows it before it does harm), wrong bytes, and
    // after the handshake.
    for bad in [&[][..], &[0], &[2], &[1, 1]] {
        let (mut c, _) = greeted();
        let got = c.receive(&plain(CHANGE_CIPHER_SPEC, bad));
        refused(&mut c, got, alert::UNEXPECTED_MESSAGE);
    }
    let (mut c, _) = connected();
    let got = c.receive(&ccs());
    refused(&mut c, got, alert::UNEXPECTED_MESSAGE);
}

#[test]
fn replays_reordering_and_dropped_records() {
    for case in 0..3 {
        let (mut c, mut s) = connected();
        let (a, b) = (s.seal(APPLICATION_DATA, b"a"), s.seal(APPLICATION_DATA, b"b"));
        let wire = match case {
            0 => [a.clone(), a].concat(),
            1 => [b, a].concat(),
            _ => b,
        };
        let got = c.receive(&wire);
        refused(&mut c, got, alert::BAD_RECORD_MAC);
        assert_eq!(read_all(&mut c), if case == 0 { &b"a"[..] } else { b"" });
    }
    // The client's own record sent back to it.
    let (mut c, _) = connected();
    c.write(b"me").unwrap();
    let own = c.take_outgoing();
    let got = c.receive(&own);
    refused(&mut c, got, alert::BAD_RECORD_MAC);
    // The header is authenticated too: its version and its length.
    let (mut c, mut s) = connected();
    let mut r = s.seal(APPLICATION_DATA, b"a");
    r[2] = 1;
    let got = c.receive(&r);
    refused(&mut c, got, alert::BAD_RECORD_MAC);
}

#[test]
fn encrypted_extensions_spoiled() {
    let alpn = |p: &[u8]| {
        let mut v = vec![0, p.len() as u8 + 1, p.len() as u8];
        v.extend_from_slice(p);
        ext(16, &v)
    };
    let refuse: &[(&str, Vec<Vec<u8>>)] = &[
        ("another protocol", vec![alpn(b"h2")]),
        ("no protocol", vec![ext(16, &[0, 0])]),
        ("an empty protocol", vec![alpn(b"")]),
        ("two protocols", vec![ext(16, b"\0\x12\x08http/1.1\x08http/1.1")]),
        ("twice", vec![alpn(b"http/1.1"), alpn(b"http/1.1")]),
        ("a name in the answer", vec![ext(0, b"\0\x03\0\0\0")]),
        ("a key share", vec![ext(51, &[0, 0x1d, 0, 0])]),
        ("versions", vec![ext(43, &[3, 4])]),
        ("early data", vec![ext(42, &[])]),
        ("signature algorithms", vec![ext(13, &[0, 2, 4, 3])]),
        ("OCSP", vec![ext(5, &[])]),
        ("max_fragment_length", vec![ext(1, &[1])]),
        ("raw public keys", vec![ext(20, &[2])]),
        ("unknown", vec![ext(0xfafa, &[])]),
        ("a limit of 0", vec![ext(28, &[0, 0])]),
    ];
    for (what, exts) in refuse {
        let (mut c, mut s) = greeted();
        let m = s.encrypted_extensions(exts);
        let r = s.seal_handshake(&m);
        assert!(matches!(c.receive(&r), Err(Error::Protocol(_))), "{what}");
        dead(&mut c);
    }
    // The record limit the server asks for holds for the first record already.
    let (mut c, mut s) = greeted();
    let ee = s.encrypted_extensions(&[ext(28, &[0, 64]), alpn(b"http/1.1")]);
    for m in [ee, s.certificate(), s.verify(), s.finished()] {
        let r = s.seal_handshake(&m);
        c.receive(&r).unwrap();
    }
    c.write(&[7; 1000]).unwrap();
    let out = c.take_outgoing();
    let mut at = 0;
    while at < out.len() {
        let len = usize::from(u16::from_be_bytes([out[at + 3], out[at + 4]]));
        assert!(len <= 64 + 16);
        at += 5 + len;
    }
    assert_eq!(c.alpn(), Some(&b"http/1.1"[..]));
}

#[test]
fn certificates_and_their_proof() {
    // No certificate, a request context, an extension in an entry, an empty one, junk.
    for body in [
        &[0u8, 0, 0, 0][..],
        &[1, 9, 0, 0, 0],
        &[0, 0, 0, 5, 0, 0, 1, 0x30, 0, 0],
        &[0, 0, 0, 10, 0, 0, 1, 0x30, 0, 4, 0, 5, 0, 0],
        &[0, 0, 0, 4, 0, 0, 1, 0x30],
        &[0, 0, 0, 0, 0],
        &[],
    ] {
        let (mut c, mut s) = greeted();
        let ee = s.encrypted_extensions(&[]);
        let r = s.seal_handshake(&ee);
        c.receive(&r).unwrap();
        let m = s.say(message(11, body));
        let r = s.seal_handshake(&m);
        // (An entry that is only nonsense is the verifier's to refuse; here it trusts anyone,
        // so the client's own reading of the leaf must refuse it at the next message.)
        let got = c.receive(&r).and_then(|()| {
            let m = s.verify();
            let r = s.seal_handshake(&m);
            c.receive(&r)
        });
        assert!(matches!(got, Err(Error::Protocol(_))), "{body:?}: {got:?}");
        dead(&mut c);
    }
    // More certificates than any chain has.
    let (mut c, mut s) = greeted();
    let one = certificate(&ed25519_spki(&s.sign.public()));
    let ee = s.encrypted_extensions(&[]);
    let r = s.seal_handshake(&ee);
    c.receive(&r).unwrap();
    let m = s.certificate_of(&[&one[..]; 9]);
    let r = s.seal_handshake(&m);
    let got = c.receive(&r);
    refused(&mut c, got, alert::BAD_CERTIFICATE);
}

/// What the client says to a CertificateVerify made by `verify` for a certificate with `spki`.
fn proof(spki: &[u8], verify: impl Fn(&mut Server) -> Vec<u8>) -> Result<(), Error> {
    let (mut c, mut s) = greeted();
    let leaf = certificate(spki);
    let ms = [s.encrypted_extensions(&[]), s.certificate_of(&[&leaf])];
    for m in &ms {
        let r = s.seal_handshake(m);
        c.receive(&r).unwrap();
    }
    let m = verify(&mut s);
    let r = s.seal_handshake(&m);
    let got = c.receive(&r);
    if got.is_err() {
        dead(&mut c);
    }
    got
}

#[test]
fn certificate_verify() {
    let ed = {
        let (_, s) = greeted();
        ed25519_spki(&s.sign.public())
    };
    let bad = Err(Error::Protocol(alert::DECRYPT_ERROR));
    let wrong_scheme = Err(Error::Protocol(alert::ILLEGAL_PARAMETER));
    assert_eq!(proof(&ed, |s| s.verify()), Ok(()));
    // The client's context string, and TLS 1.2's none.
    assert_eq!(proof(&ed, |s| s.verify_with(b"TLS 1.3, client CertificateVerify", 0x0807)), bad);
    assert_eq!(proof(&ed, |s| s.verify_with(b"", 0x0807)), bad);
    // Over an earlier transcript, another connection's (its randoms differ).
    assert_eq!(
        proof(&ed, |s| {
            s.transcript.pop();
            s.verify()
        }),
        bad
    );
    // Another key's certificate.
    assert_eq!(
        proof(
            &ed25519_spki(&{ pbr_crypto::ed25519::SecretKey::from_seed(&[8; 32]).public() }),
            |s| s.verify()
        ),
        bad
    );
    // Every scheme there is, for each kind of key: only the key's own reach the check at all
    // (an answer of "the signature is wrong"); PKCS #1 v1.5 (0x0401...), SHA-1 (0x0201, 0x0203),
    // SHA-224, P-521, RSA-PSS with a PSS key (0x0809...), Ed448, ML-DSA never do.
    let mut n = [0xc5; 256];
    n[255] = 0x35;
    let mut p256 = vec![4];
    p256.extend(unhex("6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296"));
    p256.extend(unhex("4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"));
    let mut p384 = vec![4];
    p384.extend(unhex("aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7"));
    p384.extend(unhex("3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f"));
    let keys: [(Vec<u8>, &[u16]); 4] = [
        (ed, &[0x0807]),
        (ec_spki(&[6, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7], &p256), &[0x0403]),
        (ec_spki(&[6, 5, 0x2b, 0x81, 4, 0, 0x22], &p384), &[0x0503]),
        (rsa_spki(&n, &[1, 0, 1]), &[0x0804, 0x0805, 0x0806]),
    ];
    let schemes: Vec<u16> = (0..=9u16).flat_map(|h| (0..=0x1f).map(move |s| h << 8 | s)).collect();
    for (spki, own) in &keys {
        for scheme in &schemes {
            let got = proof(spki, |s| {
                let mut b = scheme.to_be_bytes().to_vec();
                b.extend([0, 8, 0x30, 6, 2, 1, 1, 2, 1, 1]);
                s.say(message(15, &b))
            });
            let want = if own.contains(scheme) { bad } else { wrong_scheme };
            assert_eq!(got, want, "{scheme:04x}");
        }
    }
    // ECDSA signatures of zeros, too long, and not DER.
    for sig in [
        &[0x30, 6, 2, 1, 0, 2, 1, 0][..],
        &[0x30, 6, 2, 1, 1, 2, 1, 0],
        &[0x30, 0],
        &[],
        &[0x30, 0x80, 2, 1, 1, 2, 1, 1, 0, 0],
        &[0x30, 6, 2, 1, 0x81, 2, 1, 1],
        &[0x30, 6, 2, 1, 1, 2, 1, 1, 0],
    ] {
        let got = proof(&keys[1].0, |s| {
            let mut b = vec![4, 3, 0, sig.len() as u8];
            b.extend_from_slice(sig);
            s.say(message(15, &b))
        });
        assert_eq!(got, bad, "{sig:?}");
    }
}

fn unhex(h: &str) -> Vec<u8> {
    (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect()
}

#[test]
fn finished_must_be_exactly_right() {
    for case in 0..5 {
        let (mut c, mut s) = greeted();
        for m in [s.encrypted_extensions(&[]), s.certificate(), s.verify()] {
            let r = s.seal_handshake(&m);
            c.receive(&r).unwrap();
        }
        let mut mac = s.finished()[4..].to_vec();
        match case {
            0 => mac[31] ^= 1,
            1 => mac[0] ^= 0x80,
            2 => mac.clear(),
            3 => drop(mac.pop()),
            _ => mac.push(0),
        }
        let r = s.seal_handshake(&message(20, &mac));
        assert_eq!(c.export(b"x", b"", 32), None);
        let got = c.receive(&r);
        refused(&mut c, got, alert::DECRYPT_ERROR);
        assert_eq!(c.export(b"x", b"", 32), None);
    }
}

#[test]
fn key_updates_both_ways() {
    for suite in SUITES {
        let (mut c, mut s) = begin(suite, X25519);
        let m = s.hello().message();
        c.receive(&plain(HANDSHAKE, &m)).unwrap();
        s.said_hello(&m);
        let flight = s.flight();
        c.receive(&flight).unwrap();
        c.take_outgoing();
        for round in 0..20u8 {
            // The server moves on; asked or not, what it sends next is under the new key.
            let ask = round % 2;
            let r = s.seal_handshake(&message(24, &[ask]));
            c.receive(&r).unwrap();
            s.update();
            let r = s.seal(APPLICATION_DATA, &[round]);
            c.receive(&r).unwrap();
            assert_eq!(read_all(&mut c), [round]);
            c.write(&[round; 3]).unwrap();
            let mut out = c.take_outgoing();
            for want in if ask == 1 { &[HANDSHAKE, APPLICATION_DATA][..] } else { &[23] } {
                let len = usize::from(u16::from_be_bytes([out[3], out[4]]));
                let header: [u8; 5] = out[..5].try_into().unwrap();
                let mut body: Vec<u8> = out.drain(..5 + len).skip(5).collect();
                let (kind, n) = s.read.as_mut().unwrap().open(&header, &mut body).unwrap();
                assert_eq!(kind, *want);
                if kind == HANDSHAKE {
                    assert_eq!(&body[..n], [24, 0, 0, 1, 0], "an answer doesn't ask again");
                    s.c_ap = pbr_tls::keys::next_secret(suite, &s.c_ap).to_vec();
                    s.read = Some(s.protection(&s.c_ap));
                } else {
                    assert_eq!(&body[..n], [round; 3]);
                }
            }
            assert!(out.is_empty());
        }
        // The key before the last is no good any more.
        let old = s.seal_handshake(&message(24, &[0]));
        c.receive(&old).unwrap();
        let r = s.seal(APPLICATION_DATA, b"old");
        assert_eq!(c.receive(&r), Err(Error::Protocol(alert::BAD_RECORD_MAC)));
    }
}

#[test]
fn user_canceled_is_only_a_word_before_the_close() {
    let (mut c, mut s) = connected();
    for (kind, body) in [(21, &[1, 90][..]), (23, b"the last of it"), (21, &[1, 0])] {
        let r = s.seal(kind, body);
        assert_eq!(c.receive(&r), Ok(()));
    }
    assert_eq!(read_all(&mut c), b"the last of it");
    assert!(c.peer_closed());
}

/// A server may only want its cookie back, to know the client can hear it: the same shares go
/// again.
#[test]
fn a_retry_for_a_cookie_alone() {
    let (mut c, mut s) = begin(Suite::Aes128GcmSha256, X25519);
    let mut h = s.retry(Some(b"cookie"));
    h.exts.remove(1);
    let m = h.message();
    c.receive(&plain(HANDSHAKE, &m)).unwrap();
    s.retried(&m);
    let before = s.shares.clone();
    s.client_hello(&c.take_outgoing());
    assert_eq!(s.shares, before);
    assert!(s.exts.contains(&(44, b"\x00\x06cookie".to_vec())));
    let m = s.hello().message();
    let mut wire = plain(HANDSHAKE, &m);
    s.said_hello(&m);
    wire.extend(s.flight());
    c.receive(&wire).unwrap();
    assert!(c.is_connected());
    // With neither a cookie nor a group, it asks for nothing.
    let (mut c, s) = begin(Suite::Aes128GcmSha256, X25519);
    let mut h = s.retry(None);
    h.exts.remove(1);
    let got = c.receive(&plain(HANDSHAKE, &h.message()));
    refused(&mut c, got, alert::ILLEGAL_PARAMETER);
}

#[test]
fn alerts() {
    // Any alert but close_notify, and the user_canceled that may come before it, ends it,
    // whatever level it claims.
    for level in [0, 1, 2, 255] {
        for a in (1..=255u8).filter(|a| *a != alert::USER_CANCELED) {
            let (mut c, mut s) = connected();
            let r = s.seal(ALERT, &[level, a]);
            assert_eq!(c.receive(&r), Err(Error::PeerAlert(a)));
            dead(&mut c);
        }
    }
    for bad in [&[1u8][..], &[1, 0, 0], &[1, 0, 1, 0]] {
        let (mut c, mut s) = connected();
        let r = s.seal(ALERT, bad);
        let got = c.receive(&r);
        refused(&mut c, got, alert::DECODE_ERROR);
        assert!(!c.peer_closed());
    }
}

#[test]
fn a_handshake_message_larger_than_any() {
    let (mut c, mut s) = greeted();
    let r = s.seal_handshake(&[8, 0x02, 0x80, 1]);
    assert!(c.receive(&r).is_err(), "refused from its length alone");
    dead(&mut c);
}

#[test]
fn random_damage_never_panics_or_connects() {
    // Any single byte of an honest server's whole side changed: never a panic, and never a
    // connection unless the byte is one with no meaning (a record's legacy version).
    let honest = {
        let (_, mut s) = begin(S, X25519);
        let m = s.hello().message();
        s.said_hello(&m);
        [plain(HANDSHAKE, &m), s.flight()].concat()
    };
    for i in 0..honest.len() {
        for x in [1, 0x80, 0xff] {
            let mut bent = honest.clone();
            bent[i] ^= x;
            let (mut c, _) = begin(S, X25519);
            let _ = c.receive(&bent);
            assert!(!c.is_connected() || matches!(i, 1 | 2), "byte {i}");
        }
    }
}

#[test]
fn random_damage_inside_the_encryption() {
    // The server's messages changed at random and then encrypted properly (what a random fuzzer
    // can't do), split into records at random, before and after the handshake's end. Never a
    // panic, and never a connection. `PBR_TLS_ROUNDS` sets how many.
    let rounds: u32 =
        std::env::var("PBR_TLS_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(300);
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let mut random = move |below: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 8) as usize % below
    };
    let alpn = ext(16, b"\0\x09\x08http/1.1");
    for _ in 0..rounds {
        let (mut c, mut s) = greeted();
        let honest = [
            s.encrypted_extensions(&[alpn.clone(), ext(28, &[2, 0]), ext(10, &[0, 2, 0, 29])]),
            s.say(message(13, &[0, 0, 8, 0, 13, 0, 4, 0, 2, 8, 7])),
            s.certificate(),
            s.verify(),
            s.finished(),
        ]
        .concat();
        let mut bent = honest.clone();
        for _ in 0..=random(3) {
            let at = random(bent.len());
            match random(4) {
                0 => bent[at] ^= 1 << random(8),
                1 => bent[at] = random(256) as u8,
                2 => drop(bent.remove(at)),
                _ => bent.insert(at, random(256) as u8),
            }
        }
        let mut rest = &bent[..];
        while !rest.is_empty() {
            let (piece, after) = rest.split_at((1 + random(700)).min(rest.len()));
            rest = after;
            let r = s.seal_handshake(piece);
            if c.receive(&r).is_err() {
                dead(&mut c);
                break;
            }
        }
        assert!(!c.is_connected() || bent == honest);
        // Once connected: random messages.
        let (mut c, mut s) = connected();
        for _ in 0..20 {
            let kind = [ALERT, HANDSHAKE, HANDSHAKE, APPLICATION_DATA][random(4)];
            let mut data: Vec<u8> = (0..random(40)).map(|_| random(256) as u8).collect();
            if kind == HANDSHAKE && random(4) > 0 {
                data = message([4, 24, 13][random(3)], &data);
            }
            let r = s.seal(kind, &data);
            if c.receive(&r).is_err() {
                dead(&mut c);
                break;
            }
            read_all(&mut c);
        }
    }
}

#[test]
#[ignore = "prints measurements"]
fn how_long_a_flood_takes() {
    let (mut c, mut s) = connected();
    let r = s.seal_handshake(&message(24, &[1]).repeat(3276));
    let t = std::time::Instant::now();
    c.receive(&r).unwrap();
    println!("a record of 3276 KeyUpdates: {:?}, {} out", t.elapsed(), c.take_outgoing().len());
    let (mut c, mut s) = connected();
    let r: Vec<u8> = (0..700).flat_map(|_| s.seal(APPLICATION_DATA, &[])).collect();
    let t = std::time::Instant::now();
    c.receive(&r).unwrap();
    println!("{} bytes of 700 empty records: {:?}", r.len(), t.elapsed());
}
