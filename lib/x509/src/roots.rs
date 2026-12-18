// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The built-in root store: Mozilla's roots trusted for websites (note 0039, section 3), as
//! `cargo xtask roots` writes them into `roots.bin` from `data/roots/certdata.txt` (NSS's list;
//! `data/roots/VERSION` says which release). `xtask/src/roots.rs` documents the table's layout,
//! which this reader must agree with; a test there checks the table is current.

use crate::cert::Certificate;
use crate::path::TrustAnchor;
use alloc::vec::Vec;

/// The table, built into whatever uses this library.
static TABLE: &[u8] = include_bytes!("roots.bin");

/// Each root's certificate DER and distrust-after date, as the table holds them. A table that
/// doesn't read (it is checked in, so only a broken build could make one) gives nothing.
pub fn certificates() -> Vec<(&'static [u8], Option<i64>)> {
    let mut out = Vec::new();
    let Some(rest) = TABLE.strip_prefix(b"PBRROOTS") else { return out };
    let Some((count, mut rest)) = rest.split_first_chunk::<4>() else { return out };
    for _ in 0..u32::from_le_bytes(*count) {
        let Some((&flag, r)) = rest.split_first() else { return Vec::new() };
        let Some((date, r)) = r.split_first_chunk::<8>() else { return Vec::new() };
        let Some((len, r)) = r.split_first_chunk::<2>() else { return Vec::new() };
        let len = u16::from_le_bytes(*len) as usize;
        if r.len() < len {
            return Vec::new();
        }
        let (der, r) = r.split_at(len);
        out.push((der, (flag == 1).then(|| i64::from_le_bytes(*date))));
        rest = r;
    }
    out
}

/// Mozilla's roots for websites, as trust anchors (with their distrust-after dates). A root
/// this library can't read is left out: one today, Microsec's e-Szigno TLS Root CA 2023, whose
/// key is on P-521, a curve note 0039 doesn't include (so nothing it issued could be checked).
pub fn mozilla() -> Vec<TrustAnchor<'static>> {
    certificates()
        .into_iter()
        .filter_map(|(der, distrust_after)| {
            let c = Certificate::parse_root(der).ok()?;
            Some(TrustAnchor { distrust_after, ..TrustAnchor::from_certificate(&c) })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cert::PublicKey;

    #[test]
    fn every_root_reads() {
        let all = certificates();
        assert!(all.len() > 100, "{} roots", all.len());
        let mut kinds = [0usize; 4];
        let mut unreadable = 0;
        for (der, _) in &all {
            let c = match Certificate::parse_root(der) {
                Ok(c) => c,
                // The P-521 root (see `mozilla`).
                Err(crate::cert::Error::UnsupportedAlgorithm) => {
                    unreadable += 1;
                    continue;
                }
                Err(e) => panic!("a root: {e:?}"),
            };
            assert!(c.ca || c.version == 1, "a root that isn't a CA");
            kinds[match c.key {
                PublicKey::Rsa { .. } => 0,
                PublicKey::P256(_) => 1,
                PublicKey::P384(_) => 2,
                PublicKey::Ed25519(_) => 3,
            }] += 1;
        }
        assert_eq!(unreadable, 1, "only the P-521 root is left out");
        assert_eq!(mozilla().len(), all.len() - unreadable, "every other root becomes an anchor");
        // RSA and both curves are all in use among them.
        assert!(kinds[0] > 0 && kinds[1] + kinds[2] > 0, "{kinds:?}");
        // Some are distrusted after a date (Mozilla's list has a few).
        assert!(all.iter().any(|(_, d)| d.is_some()));
        // Three are self-signed with SHA-1: read as roots, refused as anything else.
        let sha1 = all
            .iter()
            .filter(|(d, _)| Certificate::parse_root(d).is_ok() && Certificate::parse(d).is_err())
            .count();
        assert_eq!(sha1, 3);
    }
}
