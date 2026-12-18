// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

use super::*;
use std::vec;

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

/// Reads `bytes` as a response, `pieces` bytes at a time (0: all at once), then the end of the
/// connection: the head, the body, and the result.
fn read(bytes: &[u8], pieces: usize, head: bool) -> (Option<Head>, Vec<u8>, Result<(), Error>) {
    let mut r = Response::new(head);
    let mut body = Vec::new();
    let step = if pieces == 0 { bytes.len().max(1) } else { pieces };
    for chunk in bytes.chunks(step) {
        if let Err(e) = r.receive(chunk, &mut |b| body.extend_from_slice(b)) {
            return (r.head().cloned(), body, Err(e));
        }
    }
    let end = if r.done() { Ok(()) } else { r.end() };
    (r.head().cloned(), body, end)
}

/// The same reading at once and a byte at a time, which must agree.
fn both(bytes: &[u8]) -> (Option<Head>, Vec<u8>, Result<(), Error>) {
    let whole = read(bytes, 0, false);
    let bytewise = read(bytes, 1, false);
    assert_eq!(whole, bytewise, "a byte at a time differs from all at once");
    whole
}

#[test]
fn urls() {
    let u = url("https://Example.COM/a/b?c=d#frag");
    assert_eq!(
        (u.secure, u.host.as_str(), u.port, u.path.as_str()),
        (true, "example.com", 443, "/a/b?c=d")
    );
    assert_eq!(url("http://example.com").path, "/");
    assert_eq!(url("http://example.com?q").path, "/?q");
    assert_eq!(url("http://[fd77::1]:8080/x").authority(), "[fd77::1]:8080");
    assert_eq!(url("https://example.com:443/").authority(), "example.com");
    assert_eq!(url("https://example.com/x").text(), "https://example.com/x");
    for bad in [
        "ftp://x/",
        "http://",
        "http://u@x/",
        "http://x:0/",
        "http://x:99999/",
        "http://x/a b",
        "x.com",
    ] {
        assert!(Url::parse(bad).is_none(), "{bad}");
    }
}

#[test]
fn redirects() {
    let from = url("https://example.com/a/b");
    assert_eq!(
        redirect(&from, "https://www.example.com/").unwrap().text(),
        "https://www.example.com/"
    );
    assert_eq!(redirect(&from, "/c").unwrap().text(), "https://example.com/c");
    assert_eq!(redirect(&from, "c?d").unwrap().text(), "https://example.com/a/c?d");
    assert_eq!(redirect(&from, "//other.example/x").unwrap().text(), "https://other.example/x");
    assert!(redirect(&from, "http://example.com/").is_none(), "never from https to http");
    let plain = url("http://example.com/");
    assert_eq!(redirect(&plain, "https://example.com/").unwrap().text(), "https://example.com/");
}

#[test]
fn the_request() {
    assert_eq!(
        request(&url("https://example.com:8443/p?q"), false),
        "GET /p?q HTTP/1.1\r\nHost: example.com:8443\r\nUser-Agent: PrettyBigRock\r\nAccept: */*\r\n\
         Accept-Encoding: identity\r\nConnection: close\r\n\r\n"
    );
}

#[test]
fn bodies_by_length_chunks_and_close() {
    let (h, body, end) =
        both(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-A:  b \r\n\r\nhelloEXTRA");
    let h = h.unwrap();
    assert_eq!((h.status, h.reason.as_str(), h.header("x-a")), (200, "OK", Some("b")));
    assert_eq!((body, end), (b"hello".to_vec(), Ok(())), "what follows the length is ignored");
    let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\
        4;name=value\r\nWiki\r\n6\r\npedia \r\nE\r\nin \r\n\r\nchunks.\r\n0\r\nTrailer: x\r\n\r\n";
    let (_, body, end) = both(chunked);
    assert_eq!((body.as_slice(), end), (&b"Wikipedia in \r\n\r\nchunks."[..], Ok(())));
    let (_, body, end) = both(b"HTTP/1.0 200 OK\r\n\r\nuntil the end");
    assert_eq!((body.as_slice(), end), (&b"until the end"[..], Ok(())));
    // No body: HEAD, 204, 304; a zero length.
    assert_eq!(read(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n", 0, true).2, Ok(()));
    let (_, body, end) = both(b"HTTP/1.1 304 Not Modified\r\nContent-Length: 9\r\n\r\n");
    assert!(body.is_empty() && end.is_ok());
    assert_eq!(both(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").2, Ok(()));
}

#[test]
fn what_is_refused() {
    // Cut short, by length and by chunks.
    assert_eq!(both(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nhalf").2, Err(Error::Truncated));
    assert_eq!(
        both(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nab").2,
        Err(Error::Truncated)
    );
    // Both framings, two lengths, an unknown coding, a bad chunk size or chunk end.
    for bad in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n"[..],
        b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nContent-Length: 4\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: -3\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nabXY",
    ] {
        assert_eq!(both(bad).2, Err(Error::BadFraming), "{}", String::from_utf8_lossy(bad));
    }
    // Heads that can't be read: another version, a folded header, a space before the colon.
    for bad in [
        &b"HTTP/2 200 OK\r\n\r\n"[..],
        b"HTTP/1.1 20x OK\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nA: b\r\n folded\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nA : b\r\n\r\n",
    ] {
        assert_eq!(both(bad).2, Err(Error::BadHead), "{}", String::from_utf8_lossy(bad));
    }
    // Too large a head, and too many headers.
    let mut big = b"HTTP/1.1 200 OK\r\nX: ".to_vec();
    big.extend(vec![b'a'; MAX_HEAD]);
    assert_eq!(read(&big, 4096, false).2, Err(Error::HeadTooLarge));
    let mut many = b"HTTP/1.1 200 OK\r\n".to_vec();
    for i in 0..=MAX_HEADERS {
        many.extend(std::format!("X-{i}: y\r\n").as_bytes());
    }
    many.extend(b"\r\n");
    assert_eq!(both(&many).2, Err(Error::HeadTooLarge));
}
