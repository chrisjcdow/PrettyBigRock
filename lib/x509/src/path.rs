// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Deciding whether to trust a server's certificate (RFC 5280, section 6; RFC 9525).
//!
//! A server sends its own certificate and, usually, the intermediate certificates between it
//! and a root. [`verify_server`] looks for a **path**: from the server's certificate, an issuer
//! whose name is its issuer's name and whose key checks its signature, and so on up to a root in
//! the trust store. Servers send incomplete, extra or misordered chains, so more than one path
//! is tried, in a depth-first search bounded both in length and in signature checks (so that a
//! crafted chain can't make it work forever). Along the chosen path every certificate must be
//! within its dates, every issuer a CA allowed to issue (basic constraints, key usage, path
//! length), the server's certificate meant for servers (extended key usage), the name asked for
//! among its names, and every name below a CA within that CA's name constraints.

use crate::cert::{Certificate, Error as CertError, NameConstraints, PublicKey};
use crate::verify::signature_ok;
use alloc::vec::Vec;

/// The most certificates a server may send (note 0039, section 3).
pub const MAX_CHAIN: usize = 8;
/// The most signatures checked while looking for a path.
const MAX_SIGNATURE_CHECKS: usize = 64;
/// Key usage bits.
const DIGITAL_SIGNATURE: u16 = 1;
const KEY_CERT_SIGN: u16 = 1 << 5;

/// Why a server's certificate wasn't trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A certificate couldn't be read.
    Certificate(CertError),
    /// No certificates, or more than [`MAX_CHAIN`].
    BadChain,
    /// No path to a trusted root: the issuer is unknown, or every candidate's signature failed.
    UnknownIssuer,
    /// A signature on the path doesn't check.
    BadSignature,
    /// A certificate on the path has expired.
    Expired,
    /// A certificate on the path isn't valid yet.
    NotYetValid,
    /// The computer's clock is earlier than this system was built, so it hasn't been set (no
    /// network time yet, and a battery clock that's wrong): dates can't be checked.
    ClockNotSet,
    /// An issuer on the path isn't allowed to issue certificates.
    NotCa,
    /// More CAs below one than its path length allows.
    PathTooLong,
    /// The server's certificate isn't for servers (its extended key usage, or a CA's).
    NotForServers,
    /// The server's certificate is itself a CA's, or its key usage doesn't allow signing.
    BadEndEntity,
    /// The name asked for isn't one the certificate names.
    NameMismatch,
    /// A name below a CA is outside its name constraints.
    NameConstraints,
    /// The root was distrusted for certificates issued after a date (Mozilla's list), and this
    /// one was.
    Distrusted,
    /// Too much work looking for a path.
    TooMuchWork,
}

impl From<CertError> for Error {
    fn from(e: CertError) -> Error {
        Error::Certificate(e)
    }
}

/// A root the store trusts: its name and key, and what limits it (from Mozilla's list).
#[derive(Clone, Debug)]
pub struct TrustAnchor<'a> {
    /// The root's subject name, as DER.
    pub subject: &'a [u8],
    /// Its key.
    pub key: PublicKey<'a>,
    /// Name constraints on what it may issue, if any.
    pub name_constraints: Option<NameConstraints<'a>>,
    /// Certificates it issued with a start date after this (seconds since 1970) aren't trusted.
    pub distrust_after: Option<i64>,
}

impl<'a> TrustAnchor<'a> {
    /// The anchor for a root certificate (its signature is never checked: it is trusted).
    pub fn from_certificate(c: &Certificate<'a>) -> TrustAnchor<'a> {
        TrustAnchor {
            subject: c.subject,
            key: c.key,
            name_constraints: c.name_constraints.clone(),
            distrust_after: None,
        }
    }
}

/// The name a client asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerName<'h> {
    /// A DNS name, such as "www.example.com" (any case; a final dot is allowed).
    Dns(&'h str),
    /// An IPv4 or IPv6 address (4 or 16 bytes).
    Ip(&'h [u8]),
}

/// What [`verify_server`] needs besides the certificates.
pub struct Context<'r, 'a> {
    /// The trust store.
    pub roots: &'r [TrustAnchor<'a>],
    /// The time now, in seconds since 1970.
    pub now: i64,
    /// When this system was built: a clock earlier than this hasn't been set.
    pub built: i64,
}

/// Whether `pattern` (a DNS name from a certificate) matches `host` (lower case, without a
/// final dot): equal ignoring case, or a wildcard "*.rest" matching exactly one label in place
/// of the "*". The wildcard must be the whole left-most label, and at least two labels must
/// follow it ("*.com" matches nothing) (RFC 9525, 6.3).
fn dns_matches(pattern: &[u8], host: &[u8]) -> bool {
    let pattern = pattern.strip_suffix(b".").unwrap_or(pattern);
    if let Some(rest) = pattern.strip_prefix(b"*.") {
        if rest.contains(&b'*') || rest.iter().filter(|b| **b == b'.').count() < 1 {
            return false;
        }
        let Some(dot) = host.iter().position(|b| *b == b'.') else { return false };
        let (first, after) = (&host[..dot], &host[dot + 1..]);
        return !first.is_empty() && after.eq_ignore_ascii_case(rest);
    }
    !pattern.contains(&b'*') && pattern.eq_ignore_ascii_case(host)
}

/// Whether DNS `name` is within constraint `c` (RFC 5280, 4.2.1.10): "example.com" covers it and
/// every name below; ".example.com" (as OpenSSL writes them) only the names below.
fn dns_within(name: &[u8], c: &[u8]) -> bool {
    let name = name.strip_prefix(b"*.").unwrap_or(name);
    if c.is_empty() {
        return true;
    }
    if c.starts_with(b".") {
        return name.len() > c.len() && name[name.len() - c.len()..].eq_ignore_ascii_case(c);
    }
    name.eq_ignore_ascii_case(c)
        || (name.len() > c.len()
            && name[name.len() - c.len()..].eq_ignore_ascii_case(c)
            && name[name.len() - c.len() - 1] == b'.')
}

/// Whether IP `addr` is within `c`, an address and a mask of the same family.
fn ip_within(addr: &[u8], c: &[u8]) -> bool {
    let half = c.len() / 2;
    addr.len() == half
        && addr.iter().zip(&c[..half]).zip(&c[half..]).all(|((a, n), m)| a & m == n & m)
}

/// Whether every name of `c` is allowed by `nc`.
fn names_allowed(c: &Certificate<'_>, nc: &NameConstraints<'_>) -> bool {
    let dns_ok = |d: &[u8]| {
        !nc.excluded_dns.iter().any(|x| dns_within(d, x))
            && (nc.permitted_dns.is_empty() || nc.permitted_dns.iter().any(|p| dns_within(d, p)))
    };
    let ip_ok = |a: &[u8]| {
        !nc.excluded_ip.iter().any(|x| ip_within(a, x))
            && (nc.permitted_ip.is_empty() || nc.permitted_ip.iter().any(|p| ip_within(a, p)))
    };
    c.dns_names.iter().all(|d| dns_ok(d)) && c.ip_addresses.iter().all(|a| ip_ok(a))
}

/// The search's state: the parsed chain, and the work done.
struct Search<'c, 'r, 'a> {
    end: &'c Certificate<'a>,
    intermediates: &'c [Certificate<'a>],
    ctx: &'c Context<'r, 'a>,
    checks: usize,
    /// The most specific reason a path failed, reported if none succeeds.
    best: Error,
}

impl Search<'_, '_, '_> {
    fn note(&mut self, e: Error) {
        // A failure deeper in the search (a bad date, a constraint) says more than "no issuer".
        if self.best == Error::UnknownIssuer || self.best == Error::BadSignature {
            self.best = e;
        }
    }

    fn signature(&mut self, key: &PublicKey<'_>, c: &Certificate<'_>) -> Result<bool, Error> {
        self.checks += 1;
        if self.checks > MAX_SIGNATURE_CHECKS {
            return Err(Error::TooMuchWork);
        }
        Ok(signature_ok(key, c.signature_algorithm, c.tbs, c.signature))
    }

    /// Dates, for a certificate on a candidate path.
    fn dates(&self, c: &Certificate<'_>) -> Result<(), Error> {
        let now = self.ctx.now;
        if now >= c.not_before && now <= c.not_after {
            return Ok(());
        }
        if now < self.ctx.built {
            return Err(Error::ClockNotSet);
        }
        Err(if now < c.not_before { Error::NotYetValid } else { Error::Expired })
    }

    /// Checks `issuer` as a CA for a path where `below` certificates (including the end
    /// entity) are under it, `cas_below` of them CAs.
    fn ca_ok(
        &self,
        issuer: &Certificate<'_>,
        cas_below: usize,
        path: &[usize],
    ) -> Result<(), Error> {
        if issuer.version == 3 && !issuer.ca {
            return Err(Error::NotCa);
        }
        if issuer.key_usage.is_some_and(|k| k & KEY_CERT_SIGN == 0) {
            return Err(Error::NotCa);
        }
        if issuer.path_len.is_some_and(|n| (cas_below as u64) > n) {
            return Err(Error::PathTooLong);
        }
        if issuer.ext_key_usage == Some(false) {
            return Err(Error::NotForServers);
        }
        self.dates(issuer)?;
        if let Some(nc) = &issuer.name_constraints {
            let below = path.iter().map(|i| &self.intermediates[*i]);
            if !names_allowed(self.end, nc) || below.into_iter().any(|c| !names_allowed(c, nc)) {
                return Err(Error::NameConstraints);
            }
        }
        Ok(())
    }

    /// Looks for an issuer of `c` (the end entity if `path` is empty, else the last
    /// intermediate on it). `path` holds the intermediates used so far.
    fn issuer_of(&mut self, c: &Certificate<'_>, path: &mut Vec<usize>) -> Result<(), Error> {
        // A root?
        for root in self.ctx.roots {
            if root.subject != c.issuer {
                continue;
            }
            if !self.signature(&root.key, c)? {
                self.note(Error::BadSignature);
                continue;
            }
            if let Some(nc) = &root.name_constraints {
                let ok = names_allowed(self.end, nc)
                    && path.iter().all(|i| names_allowed(&self.intermediates[*i], nc));
                if !ok {
                    self.note(Error::NameConstraints);
                    continue;
                }
            }
            if let Some(after) = root.distrust_after
                && self.end.not_before > after
            {
                self.note(Error::Distrusted);
                continue;
            }
            return Ok(());
        }
        // An intermediate not yet on the path.
        if path.len() + 1 >= MAX_CHAIN {
            return Err(Error::PathTooLong);
        }
        for i in 0..self.intermediates.len() {
            let candidate = &self.intermediates[i];
            if path.contains(&i) || candidate.subject != c.issuer {
                continue;
            }
            if !self.signature(&candidate.key, c)? {
                self.note(Error::BadSignature);
                continue;
            }
            if let Err(e) = self.ca_ok(candidate, path.len(), path) {
                self.note(e);
                continue;
            }
            path.push(i);
            match self.issuer_of(candidate, path) {
                Ok(()) => return Ok(()),
                Err(Error::TooMuchWork) => return Err(Error::TooMuchWork),
                Err(e) => self.note(e),
            }
            path.pop();
        }
        Err(self.best)
    }
}

/// Whether the server's certificate chain (`chain[0]` the server's own, then whatever else it
/// sent, in any order) is trusted for `name`, at `ctx.now`.
pub fn verify_server(
    chain: &[&[u8]],
    name: ServerName<'_>,
    ctx: &Context<'_, '_>,
) -> Result<(), Error> {
    if chain.is_empty() || chain.len() > MAX_CHAIN {
        return Err(Error::BadChain);
    }
    let end = Certificate::parse(chain[0])?;
    let intermediates =
        chain[1..].iter().map(|d| Certificate::parse(d)).collect::<Result<Vec<_>, _>>()?;
    // The server's own certificate.
    if end.ca || end.key_usage.is_some_and(|k| k & DIGITAL_SIGNATURE == 0) {
        return Err(Error::BadEndEntity);
    }
    if end.ext_key_usage == Some(false) {
        return Err(Error::NotForServers);
    }
    let named = match name {
        ServerName::Dns(host) => {
            let host = host.strip_suffix('.').unwrap_or(host).as_bytes();
            end.dns_names.iter().any(|p| dns_matches(p, host))
        }
        ServerName::Ip(addr) => end.ip_addresses.contains(&addr),
    };
    if !named {
        return Err(Error::NameMismatch);
    }
    let mut search = Search {
        end: &end,
        intermediates: &intermediates,
        ctx,
        checks: 0,
        best: Error::UnknownIssuer,
    };
    search.dates(&end)?;
    search.issuer_of(&end, &mut Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_as_rfc9525_says() {
        assert!(dns_matches(b"www.example.com", b"www.example.com"));
        assert!(dns_matches(b"WWW.Example.COM", b"www.example.com"));
        assert!(dns_matches(b"www.example.com.", b"www.example.com"));
        assert!(dns_matches(b"*.example.com", b"www.example.com"));
        assert!(!dns_matches(b"*.example.com", b"example.com"), "one label, not none");
        assert!(!dns_matches(b"*.example.com", b"a.b.example.com"), "one label, not two");
        assert!(!dns_matches(b"w*.example.com", b"www.example.com"), "only a whole label");
        assert!(!dns_matches(b"*.com", b"example.com"), "not a whole top-level domain");
        assert!(!dns_matches(b"www.*.com", b"www.example.com"));
        assert!(!dns_matches(b"*.*.example.com", b"a.b.example.com"));
    }

    #[test]
    fn name_constraints_cover_what_rfc5280_says() {
        assert!(dns_within(b"www.test.pbr", b"test.pbr"));
        assert!(dns_within(b"test.pbr", b"test.pbr"));
        assert!(!dns_within(b"eviltest.pbr", b"test.pbr"), "a whole label");
        assert!(dns_within(b"www.test.pbr", b".test.pbr"));
        assert!(!dns_within(b"test.pbr", b".test.pbr"), "below only");
        assert!(dns_within(b"*.media.test.pbr", b"test.pbr"));
        assert!(ip_within(&[192, 168, 77, 9], &[192, 168, 77, 0, 255, 255, 255, 0]));
        assert!(!ip_within(&[192, 168, 78, 9], &[192, 168, 77, 0, 255, 255, 255, 0]));
        assert!(!ip_within(&[0; 16], &[192, 168, 77, 0, 255, 255, 255, 0]), "another family");
    }
}
