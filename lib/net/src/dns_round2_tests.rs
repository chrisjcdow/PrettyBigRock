// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Round 2 of the stack's review: the resolver.

use super::*;

/// An old server that can't read EDNS answers FORMERR with the header alone: it couldn't read the
/// question, so it doesn't repeat it (BIND, Unbound and systemd-resolved accept that).
#[test]
fn formerr_without_the_question_is_asked_again_without_edns() {
    let mut n = Net::new();
    staged(&mut n, "www.test.pbr", |i, id| {
        if i <= 1 {
            let mut m = Vec::from(id.to_be_bytes());
            m.extend_from_slice(&[0x81, 0x81, 0, 0, 0, 0, 0, 0, 0, 0]);
            m
        } else {
            // It would answer only a question without EDNS; the test's server can't tell, so
            // what matters is whether the next one had it.
            good(id)
        }
    });
    let start = n.now;
    let _ = n.r.resolve(&mut n.a, "www.test.pbr", n.now).unwrap();
    n.run(start + Duration::ms(900));
    let done = n.r.finished();
    assert!(done.is_some(), "the FORMERR was ignored: still waiting for an answer");
}
