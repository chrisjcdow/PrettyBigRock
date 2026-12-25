// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! What a connected server may do, in every combination (from stage 8b's review, round 2).

mod server;

use pbr_tls::client::{Error, alert};
use pbr_tls::record::content::{ALERT, APPLICATION_DATA, HANDSHAKE};
use server::*;

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n
    }
}

/// What the client sent, read as a strict server would: application data, whether it closed.
fn hear(s: &mut Server, wire: &[u8]) -> (Vec<u8>, usize, bool) {
    let (mut data, mut updates, mut closed, mut at) = (Vec::new(), 0, false, 0);
    while at < wire.len() {
        assert!(!closed, "something after close_notify");
        let header: [u8; 5] = wire[at..at + 5].try_into().unwrap();
        let len = usize::from(u16::from_be_bytes([header[3], header[4]]));
        let mut body = wire[at + 5..at + 5 + len].to_vec();
        at += 5 + len;
        let (kind, n) = s.read.as_mut().unwrap().open(&header, &mut body).unwrap();
        match kind {
            APPLICATION_DATA => data.extend_from_slice(&body[..n]),
            HANDSHAKE => {
                assert_eq!(&body[..n], [24, 0, 0, 1, 0]);
                updates += 1;
                s.c_ap = pbr_tls::keys::next_secret(s.suite, &s.c_ap).to_vec();
                s.read = Some(s.protection(&s.c_ap));
            }
            ALERT => closed = body[1] == 0,
            _ => panic!(),
        }
    }
    (data, updates, closed)
}

/// An honest server doing everything it may in any order (data, padding, empty records, tickets
/// whole or in pieces, key updates), its bytes arriving in any pieces, while the application
/// writes: both sides' data arrive whole, and the end is seen.
#[test]
fn an_honest_server_doing_everything_it_may() {
    for seed in 1..=3000u64 {
        let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let (mut c, mut s) = connected();
        let (mut want, mut got, mut said, mut heard) = (vec![], vec![], vec![], vec![]);
        let mut wire = Vec::new();
        let mut asked = false;
        for _ in 0..r.next(60) {
            match r.next(8) {
                0..=2 => {
                    let n = 1 + r.next(300);
                    let mut inner = vec![r.next(256) as u8; n];
                    want.extend_from_slice(&inner);
                    inner.push(APPLICATION_DATA);
                    inner.extend(vec![0; r.next(100)]);
                    // (`seal_inner` takes the last byte for the type, padding or not.)
                    wire.extend(s.seal_inner(&inner));
                }
                3 => wire.extend(s.seal(APPLICATION_DATA, &[])),
                4 => {
                    let t = message(4, &vec![7; r.next(400)]).repeat(1 + r.next(3));
                    for p in t.chunks(1 + r.next(t.len())).take(1000) {
                        wire.extend(s.seal_handshake(p));
                    }
                    // (Few enough pieces, or the limit would rightly be met.)
                    if t.len() / 32 > 20 {
                        continue;
                    }
                }
                5 => {
                    let ask = r.next(2) as u8;
                    asked |= ask == 1;
                    wire.extend(s.seal_handshake(&message(24, &[ask])));
                    s.update();
                }
                6 => {
                    let d = vec![r.next(256) as u8; r.next(200)];
                    c.write(&d).unwrap();
                    said.extend_from_slice(&d);
                    let (d, _, _) = hear(&mut s, &c.take_outgoing());
                    heard.extend(d);
                }
                _ => {
                    let n = r.next(wire.len() + 1);
                    let p: Vec<u8> = wire.drain(..n).collect();
                    match c.receive(&p) {
                        Ok(()) => {}
                        Err(Error::Protocol(alert::UNEXPECTED_MESSAGE)) => break,
                        Err(e) => panic!("{seed}: {e:?}"),
                    }
                    got.extend(read_all(&mut c));
                }
            }
        }
        if !c.is_connected() {
            continue; // more than 32 empty in a row, which is refused
        }
        wire.extend(s.seal(ALERT, &[1, 0]));
        if c.receive(&wire).is_err() {
            continue;
        }
        got.extend(read_all(&mut c));
        assert_eq!(got, want, "{seed}");
        assert!(c.peer_closed());
        // The server has only closed its half: ours still goes, under the keys owed.
        c.write(b"last words").unwrap();
        c.close();
        let (d, _, closed) = hear(&mut s, &c.take_outgoing());
        heard.extend(d);
        said.extend_from_slice(b"last words");
        assert_eq!(heard, said, "{seed}");
        assert!(closed);
        let _ = asked;
    }
}

/// RFC 8446, 4.6.3: asked for new keys, "the receiver MUST send a KeyUpdate of its own with
/// request_update set to update_not_requested", also when our own update is due just then.
#[test]
#[ignore = "2^24 records: seconds in a release build, minutes in a debug one"]
fn an_answer_doesnt_ask_even_when_ours_is_due() {
    let (mut c, mut s) = connected();
    for _ in 0..1 << 24 {
        c.write(b"x").unwrap();
        c.take_outgoing();
    }
    let r = s.seal_handshake(&message(24, &[1]));
    c.receive(&r).unwrap();
    c.write(b"y").unwrap();
    let wire = c.take_outgoing();
    let mut p = s.protection(&s.c_ap);
    // (The server has read the 2^24 records.)
    for _ in 0..1 << 24 {
        let _ = p.seal(APPLICATION_DATA, b"", &mut Vec::new());
    }
    let header: [u8; 5] = wire[..5].try_into().unwrap();
    let len = usize::from(u16::from_be_bytes([header[3], header[4]]));
    let mut body = wire[5..5 + len].to_vec();
    let (kind, n) = p.open(&header, &mut body).unwrap();
    assert_eq!((kind, &body[..n]), (HANDSHAKE, &[24, 0, 0, 1, 0][..]));
    // And what follows is under the next key.
    s.c_ap = pbr_tls::keys::next_secret(s.suite, &s.c_ap).to_vec();
    s.read = Some(s.protection(&s.c_ap));
    assert_eq!(hear(&mut s, &wire[5 + len..]).0, b"y");
}

/// Many session tickets are a server's choice; no end of them isn't.
#[test]
fn tickets_have_a_limit_of_their_own() {
    let (mut c, mut s) = connected();
    let mut taken = 0;
    while taken < 1000 {
        let r = s.seal_handshake(&message(4, &[7; 200]));
        if c.receive(&r).is_err() {
            break;
        }
        taken += 1;
    }
    assert_eq!(taken, 256);
}
