// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! What a hostile server or site tries (from stage 8b's review; note 0039, decision 10).

use pbr_http::{Error, Response, Url, redirect};

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

/// Note 0039, section 5: "never to a different port's plain HTTP".
#[test]
fn a_redirect_never_goes_to_another_ports_plain_http() {
    for (from, to) in [
        ("http://site.example/", "http://site.example:8080/"),
        ("http://site.example/", "http://192.168.1.1:631/admin?reset=1"),
        ("http://site.example/", "http://127.0.0.1:9100/"),
        ("http://site.example/", "//localhost:22/"),
        ("http://site.example:8080/", "http://site.example:9090/"),
    ] {
        let got = redirect(&url(from), to).map(|u| u.text());
        assert_eq!(got, None, "{from} to {to}");
    }
}

/// Trailers count towards no limit, so a server that never stops sending them keeps `fetch`
/// going for ever after the page itself has ended.
#[test]
fn trailers_have_a_limit() {
    let mut r = Response::new(false);
    r.receive(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n",
        &mut |_| {},
    )
    .unwrap();
    let line = b"X-Trailer: the page ended long ago\r\n".repeat(1000);
    let mut sent = 0;
    while sent < 64 << 20 {
        if r.receive(&line, &mut |_| {}).is_err() {
            return;
        }
        sent += line.len();
    }
    panic!("{sent} bytes of trailers taken, and more would be; done: {}", r.done());
}

/// RFC 9112, 6.1: an HTTP/1.0 message with Transfer-Encoding "MUST" be treated as faulty.
#[test]
fn an_http_1_0_answer_cant_be_chunked() {
    let mut r = Response::new(false);
    let got = r.receive(
        b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n",
        &mut |_| {},
    );
    assert_eq!(got, Err(Error::BadFraming));
}

/// After an error, a caller that goes on is given it again.
#[test]
fn an_error_is_final() {
    let mut r = Response::new(false);
    let both = b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nTransfer-Encoding: chunked\r\n\r\n\
        HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n";
    assert_eq!(r.receive(both, &mut |_| {}), Err(Error::BadFraming));
    let mut body = Vec::new();
    let again = r.receive(b"hi", &mut |b| body.extend_from_slice(b));
    assert!(again.is_err(), "went on: done {}, body {body:?}", r.done());
}

/// RFC 3986, 4.1 and 5.2.2: a reference that starts with a scheme is absolute. These aren't
/// pages on the same site.
#[test]
fn another_scheme_isnt_a_relative_path() {
    for to in ["mailto:bob@site.example", "javascript:x", "data:text/plain,hi", "http:x"] {
        let got = redirect(&url("https://site.example/a/b"), to).map(|u| u.text());
        assert_eq!(got, None, "{to}");
    }
}

/// Every way of cutting short a body whose length is told is noticed.
#[test]
fn no_cut_is_a_success() {
    for whole in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\nhello, world"[..],
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: Chunked\r\n\r\n5;x=\"0\"\r\nhello\r\n7\r\n, world\r\n0\r\nA: b\r\n\r\n",
    ] {
        for cut in 0..=whole.len() {
            let mut r = Response::new(false);
            r.receive(&whole[..cut], &mut |_| {}).unwrap();
            assert_eq!(r.end().is_ok(), cut == whole.len(), "{cut}");
        }
    }
    // Sizes at and past what a u64 (or an i64) holds, signs, underscores, prefixes.
    for size in ["10000000000000000", "ffffffffffffffff", "+5", "-5", "0x5", "5_0", "5 5", "", ";x"]
    {
        let text = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{size}\r\nhello");
        let mut r = Response::new(false);
        assert!(r.receive(text.as_bytes(), &mut |_| {}).is_err(), "chunk {size:?}");
    }
    for len in ["18446744073709551616", "+5", "-0", "5,5", "5, 6", "0x5", "5 5", ""] {
        let text = format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n\r\nhello");
        let mut r = Response::new(false);
        assert!(r.receive(text.as_bytes(), &mut |_| {}).is_err(), "length {len:?}");
    }
}
