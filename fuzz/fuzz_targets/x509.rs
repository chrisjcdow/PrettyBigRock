// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Certificates (`lib/x509`, note 0039, section 3). A TLS server sends whatever bytes it likes
//! as its certificates, before anything about it is known, so reading them must end in an
//! error, never a crash, a hang or unbounded memory, whatever they are. The input is read as a
//! certificate; one that reads is then used as TLS uses it: as a chain of itself (and itself
//! again as an intermediate) checked against itself as a trusted root, for the names it holds,
//! at its own start date. The DER reader's pieces are also run over the raw input.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_x509::cert::Certificate;
use pbr_x509::der::{Reader, tag};
use pbr_x509::path::{Context, ServerName, TrustAnchor, verify_server};

fuzz_target!(|data: &[u8]| {
    let mut r = Reader::new(data);
    let _ = r.clone().time();
    let _ = r.clone().oid();
    let _ = r.clone().unsigned();
    let _ = r.clone().bit_string_flags();
    while r.read_any().is_ok() {}
    let _ = Reader::new(data).read(tag::SEQUENCE);

    let Ok(c) = Certificate::parse(data) else { return };
    let roots = [TrustAnchor::from_certificate(&c)];
    let ctx = Context { roots: &roots, now: c.not_before, built: 0 };
    for name in c.dns_names.iter().filter_map(|n| core::str::from_utf8(n).ok()) {
        let _ = verify_server(&[data, data], ServerName::Dns(name), &ctx);
    }
    for ip in &c.ip_addresses {
        let _ = verify_server(&[data], ServerName::Ip(ip), &ctx);
    }
    let _ = verify_server(&[data], ServerName::Dns("www.test.pbr"), &ctx);
});
