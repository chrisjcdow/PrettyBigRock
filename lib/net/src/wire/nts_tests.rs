// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! NTS's records and extension fields, against a small server written here from RFC 8915.
//! (`tools/testnet.py` has a second one, in Python, for the boot tests.)

use super::*;
use alloc::vec;

const ID: [u8; UNIQUE_ID_LEN] = [7; UNIQUE_ID_LEN];
const NONCE: [u8; NONCE_LEN] = [9; NONCE_LEN];

fn record(kind: u16, body: &[u8]) -> Vec<u8> {
    [&kind.to_be_bytes()[..], &(body.len() as u16).to_be_bytes(), body].concat()
}

fn good() -> Vec<Vec<u8>> {
    vec![
        record(0x8001, &[0, 0]),
        record(0x8004, &[0, 15]),
        record(5, &[1; 100]),
        record(5, &[2; 100]),
        record(6, b"time.example"),
        record(7, &4123u16.to_be_bytes()),
        record(99, b"something new"),
        record(0x8000, &[]),
    ]
}

#[test]
fn agreements_read_back_however_they_arrive() {
    let all = good().concat();
    for n in 0..all.len() {
        assert_eq!(parse_agreement(&all[..n]), Ok(None), "after {n} bytes");
    }
    let a = parse_agreement(&all).unwrap().unwrap();
    assert_eq!((a.cookies.len(), a.server.as_deref(), a.port), (2, Some("time.example"), 4123));
    // Our own question is the three records and nothing else.
    assert_eq!(agreement_request(), [0x80, 1, 0, 2, 0, 0, 0x80, 4, 0, 2, 0, 15, 0x80, 0, 0, 0]);
}

#[test]
fn agreements_that_are_refused() {
    let with = |at: usize, r: Vec<u8>| {
        let mut all = good();
        all[at] = r;
        parse_agreement(&all.concat())
    };
    // Another protocol, none, another cipher, an error, a warning, a critical record we don't
    // know, an empty cookie, a server name with a line break, port 0, an end with a body.
    for (at, r) in [
        (0, record(0x8001, &[0, 1])),
        (0, record(0x8001, &[])),
        (1, record(0x8004, &[0, 30])),
        (2, record(0x8002, &[0, 1])),
        (2, record(0x8003, &[0, 1])),
        (6, record(0x8000 | 99, b"")),
        (2, record(5, b"")),
        (4, record(6, b"a\nb")),
        (5, record(7, &[0, 0])),
        (7, record(0x8000, &[1])),
        (6, record(6, b"a.second.server")),
    ] {
        assert!(with(at, r.clone()).is_err(), "{at} {r:?}");
    }
    // Without a protocol, a cipher or a cookie, the end comes too soon.
    for skip in [vec![0], vec![1], vec![2, 3]] {
        let all = good();
        let left = all.iter().enumerate().filter(|(i, _)| !skip.contains(i));
        let left: Vec<u8> = left.flat_map(|(_, r)| r.clone()).collect();
        assert_eq!(parse_agreement(&left), Err(Discard::Malformed), "without {skip:?}");
    }
    // A server that never stops.
    let endless = record(99, &[0; 60_000]);
    assert_eq!(parse_agreement(&endless), Err(Discard::Limit));
}

/// A server's answer to `q`: its header, our number, and `cookies` encrypted. `edit` may change
/// the answer before it is sealed.
pub(crate) fn answer(q: &[u8], cookies: &[Vec<u8>], edit: impl Fn(&mut Vec<u8>)) -> Vec<u8> {
    let mut a = q[..48].to_vec();
    (a[0], a[1]) = (0x24, 1);
    put_field(&mut a, field::UNIQUE_ID, &q[52..52 + UNIQUE_ID_LEN]);
    edit(&mut a);
    let mut hidden = Vec::new();
    for c in cookies {
        put_field(&mut hidden, field::COOKIE, c);
    }
    let nonce = [5u8; 16];
    let tag = AesSiv::new(&[2; 32]).unwrap().seal(&[&a, &nonce], &mut hidden);
    let mut body = Vec::from([0, 16]);
    body.extend_from_slice(&(16 + hidden.len() as u16).to_be_bytes());
    body.extend_from_slice(&nonce);
    body.extend_from_slice(&tag);
    body.extend_from_slice(&hidden);
    put_field(&mut a, field::AUTHENTICATOR, &body);
    a
}

/// An association whose server is [`answer`].
pub(crate) fn association(cookies: usize) -> Association {
    Association::new(&[1; 32], &[2; 32], vec![vec![0xc0; 100]; cookies]).unwrap()
}

#[test]
fn questions_are_what_the_rfc_says_and_ask_for_the_cookies_missing() {
    let mut a = association(3);
    let mut q = Vec::new();
    assert!(a.question(&mut q, 0x1234, &ID, &NONCE));
    // Walk the fields: our number, a cookie, a placeholder for each cookie missing (two are
    // left, one comes back anyway), the authenticator last.
    let (mut at, mut kinds, mut auth) = (48, Vec::new(), 0);
    while at < q.len() {
        let (kind, _, next) = take_field(&q, at).unwrap();
        kinds.push(kind);
        auth = at;
        at = next;
    }
    assert_eq!(kinds, [0x104, 0x204, 0x304, 0x304, 0x304, 0x304, 0x304, 0x404]);
    assert!(q.len() <= MAX_QUESTION, "{} bytes", q.len());
    // The server can check it.
    let (_, body, _) = take_field(&q, auth).unwrap();
    let tag: [u8; 16] = body[20..36].try_into().unwrap();
    assert!(AesSiv::new(&[1; 32]).unwrap().open(&[&q[..auth], &NONCE], &mut [], &tag));
    // With long cookies it still fits in one packet, and it can't be asked without one.
    let mut a = Association::new(&[1; 32], &[2; 32], vec![vec![0; 512]]).unwrap();
    q.clear();
    assert!(a.question(&mut q, 1, &ID, &NONCE) && q.len() <= MAX_QUESTION);
    q.clear();
    assert!(!a.question(&mut q, 1, &ID, &NONCE) && q.is_empty());
}

#[test]
fn genuine_answers_bring_cookies_and_others_change_nothing() {
    let mut a = association(1);
    let mut q = Vec::new();
    assert!(a.question(&mut q, 1, &ID, &NONCE));
    let new = vec![vec![0xc1; 100]; 10];
    let r = answer(&q, &new, |_| {});
    // Any bit changed anywhere is noticed.
    for i in 0..r.len() * 8 {
        let mut bad = r.clone();
        bad[i / 8] ^= 1 << (i % 8);
        assert!(a.open(&bad, &ID).is_err(), "bit {i}");
        assert_eq!(a.cookies(), 0);
    }
    // So are an answer to another question, and one cut short.
    assert_eq!(a.open(&r, &[8; 32]), Err(Discard::NotForUs));
    for n in 0..r.len() {
        assert!(a.open(&r[..n], &ID).is_err(), "{n} bytes");
    }
    assert_eq!(a.open(&r, &ID), Ok(Answer::Genuine));
    assert_eq!(a.cookies(), COOKIES, "no more than eight are kept");
}

#[test]
fn a_nak_is_told_from_a_forged_answer() {
    let mut a = association(1);
    let mut nak = vec![0u8; 48];
    nak[0] = 0x24;
    nak[12..16].copy_from_slice(b"NTSN");
    // Without our number it could be from anyone.
    assert!(a.open(&nak, &ID).is_err());
    put_field(&mut nak, field::UNIQUE_ID, &ID);
    assert_eq!(a.open(&nak, &ID), Ok(Answer::Refused));
    // The same with a time in it, and any other kiss, must be proved.
    nak[1] = 1;
    assert_eq!(a.open(&nak, &ID), Err(Discard::Forbidden));
    nak[1] = 0;
    nak[12..16].copy_from_slice(b"DENY");
    assert_eq!(a.open(&nak, &ID), Err(Discard::Forbidden));
}
