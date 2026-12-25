// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What `nts` does when a server gives no keys. (Agreeing on them is tested against
//! `tools/testnet.py`'s own NTS server, in `tests/testnet.rs`.)

use super::*;
use crate::stack::{CardId, Ipv4Config};
use crate::{Ipv4Addr, Mac};

const T0: Time = Time(1_000_000_000);

/// Trusts nobody.
struct Nobody;

impl pbr_tls::client::Verifier for Nobody {
    fn verify(
        &self,
        _: &[&[u8]],
        _: pbr_x509::path::ServerName<'_>,
    ) -> Result<(), pbr_x509::path::Error> {
        Err(pbr_x509::path::Error::UnknownIssuer)
    }
}

fn nts(hosts: &[&str]) -> Nts {
    let config = || Config {
        verifier: Box::new(Nobody),
        aes_first: true,
        alpn: Some(wire::ALPN),
        random: Box::new(|out: &mut [u8]| out.fill(7)),
    };
    Nts::new(hosts, Box::new(config))
}

/// A machine on a network where nobody answers.
fn alone() -> (Stack, CardId) {
    let mut s = Stack::new([1; 32]);
    let card = s.add_card(Mac([2, 0, 0, 0, 0, 1]), 1500);
    let addr = Ipv4Addr::new(10, 0, 0, 1);
    s.set_link_static(card, Some(Ipv4Config { addr, prefix_len: 24, router: None }));
    (s, card)
}

/// Runs until `until`, handing events on, throwing frames away.
fn run(n: &mut Nts, s: &mut Stack, mut now: Time, until: Time) {
    loop {
        let due = earliest(s.poll(now), n.poll(s, now));
        let mut busy = false;
        while let Some(e) = s.event() {
            busy |= n.handle(s, &e, now);
        }
        while s.transmit().is_some() {}
        match due {
            _ if busy => {}
            Some(t) if t < until => now = t.max(now + Duration(1)),
            _ => return,
        }
    }
}

#[test]
fn a_name_with_no_address_is_tried_again_later_and_later() {
    let (mut s, _) = alone();
    let mut n = nts(&["a.example"]);
    assert_eq!(n.poll(&mut s, T0), None, "nothing happens before there is a network");
    assert!(n.take_lookup().is_none() && n.first_tries());
    n.retry(T0);
    let mut now = T0;
    for wait in [64, 128, 256] {
        n.poll(&mut s, now);
        assert_eq!(n.take_lookup(), Some((0, String::from("a.example"))));
        n.looked_up(&mut s, 0, &[], now);
        assert_eq!(n.take_news(), Some((String::from("a.example"), Err(Failure::Lookup))));
        assert!(!n.first_tries(), "a failure is a try");
        let due = n.poll(&mut s, now).unwrap();
        assert_eq!(due, now + Duration::secs(wait));
        now = due;
    }
    // The network changing makes it start again at once.
    n.poll(&mut s, now);
    assert!(n.take_lookup().is_some());
    n.looked_up(&mut s, 0, &[], now);
    n.retry(now);
    n.poll(&mut s, now);
    assert!(n.take_lookup().is_some());
}

#[test]
fn addresses_that_dont_answer_are_given_up_one_after_another() {
    let (mut s, _) = alone();
    let mut n = nts(&["a.example"]);
    n.retry(T0);
    n.poll(&mut s, T0);
    assert!(n.take_lookup().is_some());
    let addrs = [2, 3, 4].map(|i| IpAddr::V4(Ipv4Addr::new(10, 0, 0, i)));
    n.looked_up(&mut s, 0, &addrs, T0);
    assert_eq!(s.tcp_count(), 1);
    // Two addresses at most, five seconds at most each: always over by ten.
    run(&mut n, &mut s, T0, T0 + Duration::secs(11));
    let (_, result) = n.take_news().expect("given up");
    assert!(matches!(result, Err(Failure::TimedOut | Failure::Connection(_))), "{result:?}");
    assert_eq!(s.tcp_count(), 0, "no connection is left behind");
    assert!(n.take_news().is_none() && n.take_agreed().is_none());
}

/// RFC 8915, 4.2: "Clients MUST NOT reset the retry interval
/// until they have performed a successful key establishment ... followed by a successful use" of
/// it. Someone who only listens and sends forged NAKs would otherwise have every machine that
/// can hear them agree on keys afresh every minute, for ever.
#[test]
fn keys_that_never_work_are_asked_for_less_and_less_often() {
    let mut n = nts(&["a.example"]);
    let mut now = T0;
    let mut waits = Vec::new();
    for _ in 0..6 {
        let keys = crate::wire::nts::tests::association(8);
        let addr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
        n.succeed(Agreed { host: 0, addr, port: 123, keys });
        n.renew(0, now);
        let Stage::Waiting(at) = n.hosts[0].stage else { panic!("not waiting") };
        waits.push((at - now).as_ms() / 1000);
        now = at;
    }
    assert!(waits[5] > waits[0], "{waits:?} seconds");
}
