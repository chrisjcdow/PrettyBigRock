// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What `fetch` makes of the URLs typed to it (from stage 8b's review).

use pbr_shell::network::url;

/// RFC 9110, 4.2.5, and RFC 3986, 3.5: a fragment is never sent (it may hold a secret, such as
/// a key or a token in a link).
#[test]
fn a_fragment_is_never_sent() {
    let u = url("https://example.com/doc#key=SECRET").unwrap();
    let sent = pbr_http::request(&u, false);
    assert!(!sent.contains("SECRET"), "{sent}");
}

/// `http://HOST?QUERY` and `http://HOST#FRAGMENT` name HOST.
#[test]
fn the_host_ends_at_a_question_mark_or_a_hash() {
    for text in ["http://example.com?q=1", "http://example.com#top"] {
        let got = url(text).unwrap();
        assert_eq!(got.host, "example.com", "{text}");
    }
}

/// What `lib/http` refuses in a host (a line break would start a header of its own), the
/// shell's parser lets through, straight into the request.
#[test]
fn a_host_is_checked_before_it_goes_into_the_request() {
    for text in ["http://a\r\nX-Injected: y/", "http://a b/", "http://a\\@b/".trim_end_matches('/')]
    {
        assert!(pbr_http::Url::parse(text).is_none());
        if let Ok(u) = url(text) {
            panic!("{text:?} is sent as {:?}", pbr_http::request(&u, false));
        }
    }
}
