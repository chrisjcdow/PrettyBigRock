// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! What honest servers send that isn't quite as it should be (from stage 8b's review, round 2).

use pbr_http::{Error, Head, Response, Url, redirect};

fn read(bytes: &[u8]) -> Result<(Head, Vec<u8>), Error> {
    let mut r = Response::new(false);
    let mut body = Vec::new();
    r.receive(bytes, &mut |b| body.extend_from_slice(b))?;
    if !r.done() {
        r.end()?;
    }
    Ok((r.head().unwrap().clone(), body))
}

/// RFC 9110, 5.5 and RFC 9112, 4: a header's value and the reason may hold bytes from 0x80 up
/// (obs-text), of no known encoding: "SHOULD treat as opaque data". Older servers write Latin-1.
#[test]
fn latin_1_in_a_header_doesnt_lose_the_page() {
    for head in [
        &b"HTTP/1.1 200 OK\r\nContent-Disposition: inline; filename=\"caf\xe9.txt\"\r\nContent-Length: 2\r\n\r\nhi"[..],
        b"HTTP/1.1 200 Trouv\xe9\r\nContent-Length: 2\r\n\r\nhi",
    ] {
        let got = read(head);
        assert_eq!(got.map(|(h, b)| (h.status, b)), Ok((200, b"hi".to_vec())));
    }
}

/// RFC 9112, 5.2: "A user agent that receives an obs-fold in a response message ... MUST replace
/// each received obs-fold with one or more SP octets prior to interpreting the field value."
/// (Refusing is what a *server* does with a request.)
#[test]
fn a_folded_header_is_unfolded() {
    let got = read(
        b"HTTP/1.1 200 OK\r\nContent-Security-Policy: default-src 'self';\r\n\timg-src *\r\nContent-Length: 2\r\n\r\nhi",
    );
    assert_eq!(got.map(|(h, b)| (h.status, b)), Ok((200, b"hi".to_vec())));
}

/// A head whose lines end with a newline alone is refused (RFC 9112, 2.2: a recipient MAY take
/// it), and at once, not waited for until the time runs out.
#[test]
fn lines_that_end_with_a_newline_alone() {
    let mut r = Response::new(false);
    let got = r.receive(b"HTTP/1.0 200 OK\nContent-Length: 2\n\nhi", &mut |_| {});
    assert_eq!(got, Err(Error::BadHead));
}

/// `Location` with a space or other bytes a URL shouldn't have: browsers and curl write %20.
#[test]
fn a_location_with_a_space() {
    let from = Url::parse("https://site.example/").unwrap();
    assert_eq!(redirect(&from, "/my page").map(|u| u.path).as_deref(), Some("/my%20page"));
}

/// A value folded straight after its colon (or before nothing) is the value, without the
/// spaces the fold became: `Head::headers` promises it trimmed, and `Content-Length` needs it.
#[test]
fn a_fold_at_a_values_end_leaves_no_space() {
    for head in [
        &b"HTTP/1.1 200 OK\r\nContent-Length:\r\n 2\r\n\r\nhi"[..],
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n \r\n\r\nhi",
    ] {
        let got = read(head);
        assert_eq!(
            got.map(|(h, b)| (h.header("content-length").map(String::from), b)),
            Ok((Some("2".into()), b"hi".to_vec()))
        );
    }
}
