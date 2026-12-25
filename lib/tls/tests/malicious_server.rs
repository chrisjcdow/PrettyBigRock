// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Attacks by a malicious server, or by a machine in the middle, that got through when stage
//! 8b's first review tried them (note 0039, decision 10).

mod server;

use pbr_tls::client::{Client, Error, alert};
use pbr_tls::record::content::{ALERT, APPLICATION_DATA, HANDSHAKE};
use pbr_tls::suite::Suite;
use server::*;

const S: Suite = Suite::Aes128GcmSha256;

/// A machine in the middle, with no keys at all, puts a close_notify in the clear in front of
/// the ServerHello. The handshake then finishes, and the application is told that the server,
/// whose certificate was checked, has closed properly without saying anything.
#[test]
fn a_close_in_the_clear_isnt_the_servers() {
    let (mut c, mut s) = begin(S, X25519);
    let m = s.hello().message();
    let mut wire = plain(ALERT, &[1, 0]);
    wire.extend(plain(HANDSHAKE, &m));
    s.said_hello(&m);
    wire.extend(s.flight());
    let r = c.receive(&wire);
    assert!(
        r.is_err() || !(c.is_connected() && c.peer_closed()),
        "connected, and 'the server has closed', on a stranger's word"
    );
}

/// Nor may a handshake go on after the server's own close_notify.
#[test]
fn a_handshake_doesnt_go_on_after_a_close() {
    let (mut c, mut s) = greeted();
    let close = s.seal(ALERT, &[1, 0]);
    let r = c.receive(&close);
    let flight = s.flight();
    assert!(r.is_err() || c.receive(&flight).is_err() || !c.is_connected());
}

/// RFC 8446, 6.1: whatever comes after close_notify is ignored, not an error.
#[test]
fn what_comes_after_a_close_is_ignored() {
    let (mut c, mut s) = connected();
    let mut wire = s.seal(APPLICATION_DATA, b"all of it");
    wire.extend(s.seal(ALERT, &[1, 0]));
    wire.extend(b"anything at all, from anyone");
    assert_eq!(c.receive(&wire), Ok(()));
    assert_eq!(read_all(&mut c), b"all of it");
}

/// RFC 8446, 5.1: a KeyUpdate must end its record. A message's beginning under the old key may
/// not be finished under the new one.
#[test]
fn no_message_spans_a_key_update() {
    let ticket = message(4, &[9; 50]);
    let (mut c, mut s) = connected();
    let mut m = message(24, &[0]);
    m.extend_from_slice(&ticket[..20]);
    let r = s.seal_handshake(&m);
    let first = c.receive(&r);
    s.update();
    let r = s.seal_handshake(&ticket[20..]);
    let second = c.receive(&r);
    assert!(
        first == Err(Error::Protocol(alert::UNEXPECTED_MESSAGE)),
        "a message begun under one key was finished under the next: {first:?}, {second:?}"
    );
}

/// RFC 8446, 5.1: nothing may come between the pieces of a handshake message.
#[test]
fn nothing_between_a_messages_pieces() {
    for kind in [APPLICATION_DATA, ALERT] {
        let ticket = message(4, &[9; 50]);
        let (mut c, mut s) = connected();
        let r = s.seal_handshake(&ticket[..20]);
        c.receive(&r).unwrap();
        let r = s.seal(kind, &[1, 0]);
        assert_eq!(
            c.receive(&r),
            Err(Error::Protocol(alert::UNEXPECTED_MESSAGE)),
            "record type {kind} in the middle of a message"
        );
    }
}

/// One record of KeyUpdates that each ask for ours: RFC 8446, 4.6.3, lets a silent client
/// answer them all once. Answering each makes 16 KiB from the server cost us thousands of key
/// derivations and five times as many bytes to send.
#[test]
fn a_flood_of_key_updates_is_answered_once() {
    let (mut c, mut s) = connected();
    let r = s.seal_handshake(&message(24, &[1]).repeat(3000));
    let before = std::time::Instant::now();
    let got = c.receive(&r);
    let out = c.take_outgoing().len();
    assert!(
        got.is_err() || out < 100,
        "{} bytes in, {out} bytes out, {:?} of work",
        r.len(),
        before.elapsed()
    );
}

/// Records that carry nothing, without end, and KeyUpdates one to a record: other TLS libraries
/// stop at 32 (BoringSSL) or so.
#[test]
fn records_that_carry_nothing_have_a_limit() {
    let mut endless = Vec::new();
    for kind in ["empty data", "key updates", "tickets", "change_cipher_spec"] {
        let (mut c, mut s) = if kind == "change_cipher_spec" { greeted() } else { connected() };
        let mut n = 0;
        while n < 20_000 {
            let r = match kind {
                "empty data" => s.seal(APPLICATION_DATA, &[]),
                "key updates" => {
                    let r = s.seal_handshake(&message(24, &[0]));
                    s.update();
                    r
                }
                "tickets" => s.seal_handshake(&message(4, &[])),
                _ => ccs(),
            };
            if c.receive(&r).is_err() {
                break;
            }
            n += 1;
        }
        if n == 20_000 {
            endless.push(kind);
        }
    }
    assert!(endless.is_empty(), "20,000 in a row were taken of: {endless:?}");
}

/// RFC 8449, 4, and RFC 8446, 5.4: the limit counts the padding. We say 2^14 + 1, so more than
/// that inside a record is a record_overflow.
#[test]
fn the_record_limit_counts_padding() {
    let (mut c, mut s) = connected();
    let mut inner = vec![0; (1 << 14) + 1];
    inner[0] = b'x';
    inner[1] = APPLICATION_DATA;
    let r = s.seal_inner(&inner);
    assert_eq!(c.receive(&r), Ok(()), "exactly the limit");
    inner.push(0);
    let r = s.seal_inner(&inner);
    assert_eq!(c.receive(&r), Err(Error::Protocol(alert::RECORD_OVERFLOW)), "one more");
}

/// RFC 8446, 5.4: a record of nothing but zeros is an unexpected_message.
#[test]
fn a_record_of_zeros_alone() {
    let (mut c, mut s) = connected();
    let r = s.seal_inner(&[0; 40]);
    assert_eq!(c.receive(&r), Err(Error::Protocol(alert::UNEXPECTED_MESSAGE)));
}

/// Every record the client sends must be one a server can read: at most 2^14 bytes, and as long
/// as its header says.
fn records_add_up(mut out: &[u8]) -> Result<(), String> {
    while !out.is_empty() {
        let len = usize::from(u16::from_be_bytes([out[3], out[4]]));
        if !(20..=23).contains(&out[0]) || len > (1 << 14) || out.len() < 5 + len {
            return Err(format!("a record of type {} and length {len}", out[0]));
        }
        out = &out[5 + len..];
    }
    Ok(())
}

/// A HelloRetryRequest is in the clear, so anyone in the middle can write one, with a cookie as
/// long as they like. The client must refuse it, or send it back in records that are well
/// formed.
#[test]
fn a_huge_cookie_makes_no_broken_record() {
    let mut wrong = Vec::new();
    for n in [16_000, 16_384, 40_000, 65_400, 65_517] {
        let (mut c, s) = begin(S, P256);
        let m = s.retry(Some(&vec![0xaa; n])).message();
        let mut got = Ok(());
        for p in m.chunks(1 << 14) {
            got = got.and(c.receive(&plain(HANDSHAKE, p)));
        }
        if got.is_ok()
            && let Err(why) = records_add_up(&c.take_outgoing())
        {
            wrong.push(format!("cookie of {n}: {why}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// RFC 8446, 4.2.2: a cookie has at least one byte.
#[test]
fn an_empty_cookie_doesnt_decode() {
    let (mut c, s) = begin(S, P256);
    let got = c.receive(&plain(HANDSHAKE, &s.retry(Some(b"")).message()));
    assert_eq!(got, Err(Error::Protocol(alert::DECODE_ERROR)));
}

/// RFC 8446, 4.1.4: a second HelloRetryRequest is an unexpected_message.
#[test]
fn a_second_retry_is_unexpected() {
    let (mut c, s) = begin(S, P256);
    let m = plain(HANDSHAKE, &s.retry(None).message());
    c.receive(&m).unwrap();
    assert_eq!(c.receive(&m), Err(Error::Protocol(alert::UNEXPECTED_MESSAGE)));
}

/// RFC 8446, 5: a change_cipher_spec is dropped from the moment the first ClientHello is sent.
#[test]
fn change_cipher_spec_before_the_server_hello_is_dropped() {
    let (mut c, _) = begin(S, X25519);
    assert_eq!(c.receive(&ccs()), Ok(()));
}

/// An extension we didn't send isn't one the server may answer: with an address for a name, no
/// server_name goes out (RFC 6066, 3).
#[test]
fn server_name_answered_but_not_asked() {
    let mut c = Client::new(config(), "192.168.77.1");
    let mut s = Server::new(S, X25519);
    s.client_hello(&c.take_outgoing());
    assert!(s.exts.iter().all(|(k, _)| *k != 0), "none was sent");
    let m = s.hello().message();
    c.receive(&plain(HANDSHAKE, &m)).unwrap();
    s.said_hello(&m);
    let m = s.encrypted_extensions(&[ext(0, &[])]);
    let r = s.seal_handshake(&m);
    assert_eq!(c.receive(&r), Err(Error::Protocol(alert::UNSUPPORTED_EXTENSION)));
}

/// "Failing closed: any unexpected field or length" (note 0039, section 4).
#[test]
fn malformed_things_that_are_skipped() {
    let mut taken = Vec::new();
    // supported_groups that aren't a list.
    let (mut c, mut s) = greeted();
    let m = s.encrypted_extensions(&[ext(10, &[1, 2, 3])]);
    let r = s.seal_handshake(&m);
    if c.receive(&r).is_ok() {
        taken.push("supported_groups of nonsense");
    }
    // Requests for our certificate: with a context (4.3.2: empty in the handshake), without
    // signature_algorithms (which must be there), with nonsense for extensions.
    for (what, body) in [
        ("a CertificateRequest with a context", &[1, 7, 0, 8, 0, 13, 0, 4, 0, 2, 8, 7][..]),
        ("a CertificateRequest without signature_algorithms", &[0, 0, 0]),
        ("a CertificateRequest of nonsense", &[0, 0, 3, 1, 2, 3]),
    ] {
        let (mut c, mut s) = greeted();
        let m = s.encrypted_extensions(&[]);
        let r = s.seal_handshake(&m);
        c.receive(&r).unwrap();
        let r = s.seal_handshake(&message(13, body));
        if c.receive(&r).is_ok() {
            taken.push(what);
        }
    }
    assert!(taken.is_empty(), "taken: {taken:#?}");
}

/// The server's record limit is for every record of ours (RFC 8449, 4), our answer to a
/// CertificateRequest with a long context among them.
#[test]
fn our_certificate_keeps_to_the_limit() {
    let (mut c, mut s) = greeted();
    let ee = s.encrypted_extensions(&[ext(28, &[0, 64])]);
    let mut body = vec![255];
    body.extend([1; 255]);
    body.extend([0, 0]);
    let request = s.say(message(13, &body));
    let mut ok = Ok(());
    for m in [ee, request, s.certificate(), s.verify(), s.finished()] {
        let r = s.seal_handshake(&m);
        ok = ok.and(c.receive(&r));
    }
    let out = c.take_outgoing();
    let mut at = 0;
    while ok.is_ok() && at < out.len() {
        let len = usize::from(u16::from_be_bytes([out[at + 3], out[at + 4]]));
        assert!(len <= 64 + 16, "a record of {} for a limit of 64", len - 16);
        at += 5 + len;
    }
}

/// RFC 8446, 6: the secrets of a failed connection must be forgotten.
#[test]
fn a_failed_connection_exports_nothing() {
    let (mut c, _) = connected();
    assert!(c.export(b"EXPORTER-test", b"", 32).is_some());
    assert!(c.receive(&plain(APPLICATION_DATA, &[0; 40])).is_err());
    assert_eq!(c.export(b"EXPORTER-test", b"", 32), None);
}
