// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What one dishonest operator, or someone on the local network who can't prove anything, tries to
//! do to the clock (from stage 8b's review; note 0039, decision 10). The client's clock is really
//! moved here, as the service moves it.

use super::*;

const SEC: i128 = 1_000_000_000;
const DAY: u64 = 86_400;

/// An operator that always says our clock is `by` out, however it really is.
fn always(by: i128) -> Option<Script> {
    // (A server's offset is from the truth; ours is what the client's clock is out by.)
    Some(Box::new(move |_, _, error| Some((error + by, Duration::ZERO))))
}

fn ran(mut b: Bus, secs: u64) -> Bus {
    b.apply = true;
    b.run(T0 + Duration::secs(secs));
    b
}

fn show(b: &Bus) -> String {
    let steps = b.made.iter().filter(|m| m.1.step).count();
    alloc::format!(
        "the clock is {:+.3} s out after {} slews and {steps} steps",
        b.client_error_ns as f64 / 1e9,
        b.made.len() - steps
    )
}

#[test]
fn one_dishonest_operator_cant_walk_the_clock_away() {
    // It, an honest NTS server, and four honest plain ones: ten days.
    let mut b = with_proof(&[0, 0, 0, 0, 0, 0], 2);
    b.servers[0].script = always(127_000_000);
    let b = ran(b, 10 * DAY);
    assert!(b.client_error_ns.abs() < SEC, "{}", show(&b));
}

#[test]
fn one_dishonest_operator_cant_hold_a_wrong_clock_where_it_is() {
    // The clock is an hour fast. Five honest servers say so, one of them with proof.
    let mut b = with_proof(&[0, 0, 0, 0, 0, 0], 2);
    b.client_error_ns = HOUR;
    b.servers[0].script = always(0);
    let b = ran(b, 2 * DAY);
    assert!(b.client_error_ns.abs() < SEC, "{}", show(&b));
}

#[test]
fn one_dishonest_operator_cant_walk_the_clock_back() {
    // The other NTS server can't be reached; four honest plain servers can.
    let mut b = with_proof(&[0, 0, 0, 0, 0], 1);
    b.servers[0].script = always(-127_000_000);
    let b = ran(b, 10 * DAY);
    assert!(b.client_error_ns.abs() < SEC, "{}", show(&b));
}

#[test]
fn an_operator_named_by_dhcp_too_isnt_counted_twice() {
    // DHCP (or pool.ntp.org) names the address of a server we have keys for.
    let mut b = with_proof(&[HOUR], 1);
    b.ntp.set_servers(&mut b.client, &[IpAddr::V4(ip(10))], T0);
    let b = ran(b, 60);
    assert_eq!(b.client_error_ns, 0, "one server alone: {}", show(&b));
}

#[test]
fn blocking_nts_after_a_proved_answer_gains_nothing() {
    // Both NTS servers are honest, then blocked; the plain ones are the attacker's.
    let mut b = with_proof(&[0, 0, 0, 0], 2);
    for s in &mut b.servers[2..] {
        s.script = always(-127_000_000);
    }
    b.apply = true;
    b.run(T0 + Duration::secs(60));
    assert!(b.ntp.is_proved() || !b.made.is_empty());
    b.servers[0].dead = true;
    b.servers[1].dead = true;
    b.run(T0 + Duration::secs(10 * DAY));
    assert!(b.client_error_ns.abs() < SEC, "{}", show(&b));
}

#[test]
fn a_plain_servers_rate_kiss_doesnt_hold_up_the_others() {
    // The clock is an hour slow, and two NTS servers and three plain ones agree on it. One more
    // plain one says "ask less often".
    let mut b = with_proof(&[0; 6], 2);
    b.client_error_ns = -HOUR;
    b.servers[5].kiss = Some(b"RATE");
    b.apply = true;
    b.run(T0 + Duration::secs(60));
    if b.client_error_ns != 0 {
        while b.client_error_ns != 0 && b.now < T0 + Duration::secs(DAY) {
            b.run(b.now + Duration::secs(10));
        }
        panic!("put right only after {} s", (b.now - T0).as_ms() / 1000);
    }
}

#[test]
fn a_question_in_flight_when_the_clock_is_stepped_isnt_misread() {
    // Two honest NTS servers, A and B, and the attacker's one plain one, P, on a network where
    // the attacker can lose and delay packets. Our clock starts 8 s slow.
    let mut b = with_proof(&[0, 0, 0], 2);
    b.client_error_ns = -8 * SEC;
    // A's first three answers are lost and its fourth held back for a second and a half; then
    // nothing.
    b.servers[0].script = Some(Box::new(|n, _, _| (n == 4).then_some((0, Duration::ms(1500)))));
    // P is silent until A's fourth question is on its way, then agrees with B: a step of 8 s.
    // After it P says 3.25 s more, which is what A's answer is misread as.
    b.servers[2].script = Some(Box::new(|n, _, error| match n {
        1..=3 => None,
        4 => Some((SEC / 4, Duration::ms(500))),
        _ => Some((error + 3 * SEC + SEC / 4, Duration::ZERO)),
    }));
    b.apply = true;
    b.run(T0 + Duration::secs(3000));
    assert!(b.made[0].1.step, "the first step, which is right: {:?}", b.made);
    assert!(b.client_error_ns.abs() < 2 * SEC, "{}: {:?}", show(&b), b.made);
}

#[test]
fn a_forged_nak_doesnt_beat_the_real_answer() {
    // RFC 8915, 5.7: "the client SHOULD wait until the next poll for a valid NTS-protected
    // response". Someone who can listen and send, but not stop packets, answers first.
    let mut b = with_proof(&[50_000_000], 1);
    b.servers[0].proof = Some(Proved::NakFirst);
    let a = b.adjustment_within(20);
    assert_eq!(b.ntp.take_lost(), None, "the keys were given up");
    assert!(a.is_some());
}

#[test]
fn no_socket_to_ask_from_is_waited_out() {
    let mut b = with_proof(&[0], 1);
    while b.client.udp_open(0).is_ok() {}
    let now = b.now;
    let due = b.ntp.poll(&mut b.client, TRUE0, now);
    assert!(due.is_none_or(|t| t > now), "due again at once, and a cookie is gone each time");
}

#[test]
fn a_clock_at_1970_still_reads_the_time_after_2038() {
    let t = 2_209_032_000i128 * SEC; // 1 January 2040
    assert_eq!(wire::to_unix_ns(wire::from_unix_ns(t), 0), t);
}

#[test]
fn delays_alone_move_the_clock_no_further_than_a_second() {
    // Someone holds back every answer of two honest NTS servers for as long as
    // the client waits, for three days.
    let mut b = with_proof(&[0, 0], 2);
    for s in &mut b.servers {
        s.script = Some(Box::new(|_, _, _| Some((0, Duration::ms(1999)))));
    }
    let b = ran(b, 3 * DAY);
    assert!(b.made.iter().any(|m| m.1.step) && b.client_error_ns.abs() < SEC, "{}", show(&b));
}

#[test]
fn forged_plain_servers_cant_outvote_two_that_prove_it() {
    // Everything but NTS is the attacker's, and all of it agrees.
    let mut b = with_proof(&[0; 10], 2);
    b.client_error_ns = 40_000_000;
    for s in &mut b.servers[2..] {
        s.script = always(-127_000_000);
    }
    let b = ran(b, 10 * DAY);
    assert!(b.client_error_ns.abs() < SEC / 100, "{}", show(&b));
}

#[test]
fn a_server_that_says_it_is_before_this_system_was_built_is_wrong() {
    let mut b = Bus::new(&[-HOUR * 24 * 400; 4]);
    b.ntp.built(TRUE0 - 1000 * SEC);
    let b = ran(b, 5000);
    assert_eq!(b.client_error_ns, 0, "{}", show(&b));
}

#[test]
#[ignore = "takes a while"]
fn a_year_of_one_dishonest_operator() {
    let mut b = with_proof(&[0, 0, 0, 0, 0, 0], 2);
    b.servers[0].script = always(127_000_000);
    let b = ran(b, 365 * DAY);
    assert!(b.client_error_ns.abs() < SEC, "{}", show(&b));
}

/// `Ntp::retry` while a question to a server that hasn't been answering is in flight.
#[test]
fn asking_again_while_a_question_is_in_flight_doesnt_spin() {
    let mut b = Bus::new(&[0]);
    b.servers[0].dead = true;
    b.run(T0 + Duration::secs(67)); // asked again at 66 s
    assert!(b.ntp.servers[0].asking.is_some() && b.ntp.servers[0].unanswered == 1);
    let now = b.now;
    b.ntp.retry(&mut b.client, now);
    let due = b.ntp.poll(&mut b.client, TRUE0, now).unwrap();
    assert!(due > now, "come back at {due:?}, it says, at {now:?}: until the question times out");
}
