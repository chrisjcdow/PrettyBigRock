// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! HTTP responses and redirects (`lib/http`, note 0039, section 5): whatever a web server
//! sends must end in an answer or an error, never a crash, a hang or unbounded memory. Two
//! things must also hold for every input. However the network splits the bytes up, the result
//! is the same: a parser whose answer depends on where a packet ended can be made to see
//! something other than what was sent. And an https page never redirects to plain http.
//!
//! The input's first byte says how the rest is split, and whether the request was `HEAD`.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_http::{Error, Head, Response, Url, redirect, request};

/// Reads `data` in pieces of `step` bytes, then the connection's end: the head, the body and
/// how it ended.
fn read(data: &[u8], step: usize, head: bool) -> (Option<Head>, Vec<u8>, Result<(), Error>) {
    let mut response = Response::new(head);
    let mut body = Vec::new();
    for piece in data.chunks(step) {
        if let Err(e) = response.receive(piece, &mut |b| body.extend_from_slice(b)) {
            return (response.head().cloned(), body, Err(e));
        }
    }
    let end = if response.done() { Ok(()) } else { response.end() };
    assert!(body.len() <= data.len(), "more body than was sent");
    assert_eq!(response.body_len, body.len() as u64);
    (response.head().cloned(), body, end)
}

fuzz_target!(|data: &[u8]| {
    let Some((&how, data)) = data.split_first() else { return };
    let head = how & 1 != 0;
    let whole = read(data, data.len().max(1), head);
    let split = read(data, usize::from(how >> 1) + 1, head);
    assert_eq!(whole, split, "the result depends on how the bytes were split");

    // Where a redirect leads, from an https page: the header's value, or the input itself.
    let Some(from) = Url::parse("https://www.test.pbr/a/b?c") else { return };
    let location = whole.0.as_ref().and_then(|h| h.header("location"));
    for to in [location, core::str::from_utf8(data).ok()].into_iter().flatten() {
        if let Some(url) = redirect(&from, to) {
            assert!(url.secure, "from https to plain http");
            // A URL that was accepted is written into a request: it can't add lines to it.
            let request = request(&url, false);
            assert_eq!(request.matches("\r\n").count(), request.lines().count());
            assert_eq!(request.matches('\n').count(), request.matches("\r\n").count());
            assert_eq!(request.matches("\r\n\r\n").count(), 1);
            assert_eq!(Url::parse(&url.text()).map(|u| u.text()), Some(url.text()));
        }
    }
});
