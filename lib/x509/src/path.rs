// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Deciding whether to trust a server's certificate (RFC 5280, section 6; RFC 9525).
//!
//! A server sends its own certificate and, usually, the intermediate certificates between it
//! and a root. [`verify_server`] looks for a **path**: from the server's certificate, an issuer
//! whose name is its issuer's name and whose key checks its signature, and so on up to a root in
//! the trust store. Servers send incomplete, extra or misordered chains, so more than one path
//! is tried, in a depth-first search bounded both in length and in signature checks (so that a
//! crafted chain can't make it work for long). Along the chosen path every certificate must be
//! within its dates, every issuer a CA allowed to issue (basic constraints, key usage, path
//! length), the server's certificate meant for servers (extended key usage), the name asked for
//! among its names, and every name below a CA within that CA's name constraints.

use crate::cert::{
    Attribute, Certificate, Error as CertError, NameConstraints, PublicKey, name_parts,
};
use crate::verify::signature_ok;
use alloc::vec::Vec;

/// The most certificates a server may send (note 0039, section 3).
pub const MAX_CHAIN: usize = 8;
/// The most steps (an issuer tried for a certificate) while looking for a path.
const MAX_STEPS: usize = 64;
/// The most comparisons of a name with a constraint, for one server.
const MAX_COMPARISONS: usize = 100_000;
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
    /// When it becomes valid and stops being valid (seconds since 1970).
    pub validity: (i64, i64),
    /// How many CAs may be below it, if it says.
    pub path_len: Option<u64>,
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
            validity: (c.not_before, c.not_after),
            path_len: c.path_len,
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
/// follow it ("*.com" matches nothing) (RFC 9525, 6.3). A name written with a final dot in a
/// certificate matches nothing (RFC 5280, 4.2.1.6 has no such form).
fn dns_matches(pattern: &[u8], host: &[u8]) -> bool {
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

/// Whether DNS `name`, which has no wildcard, is within constraint `c` (RFC 5280, 4.2.1.10): "example.com" covers it and
/// every name below; ".example.com" (as OpenSSL writes them) only the names below.
fn dns_within(name: &[u8], c: &[u8]) -> bool {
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

/// Whether everything `name` can stand for is within `c`. "*.example.com" stands for the names
/// one label below example.com, so ".example.com" covers it too.
fn dns_permitted(name: &[u8], c: &[u8]) -> bool {
    match name.strip_prefix(b"*.") {
        Some(rest) => {
            dns_within(rest, c)
                || c.strip_prefix(b".").is_some_and(|c| c.eq_ignore_ascii_case(rest))
        }
        None => dns_within(name, c),
    }
}

/// Whether anything `name` can stand for is within `c`: as well as the above, "*.example.com" can
/// stand for "secret.example.com" itself.
fn dns_excluded(name: &[u8], c: &[u8]) -> bool {
    dns_permitted(name, c)
        || name.strip_prefix(b"*.").is_some_and(|rest| {
            let dot = c.iter().position(|b| *b == b'.');
            dot.is_some_and(|d| d > 0 && c[d + 1..].eq_ignore_ascii_case(rest))
        })
}

/// Whether two attributes of directory names are the same, ignoring case and how the text is
/// encoded (RFC 5280, 7.1), or `None` if that can't be told: old encodings aren't read here.
fn same_attribute(a: Attribute<'_>, b: Attribute<'_>) -> Option<bool> {
    // UTF8String, PrintableString and IA5String, which are all UTF-8 (or ASCII, a part of it).
    let text = |t: u8| matches!(t, 0x0c | 0x13 | 0x16);
    // Letters, digits, marks and spaces. Others can be the same to a person, or to the rules for
    // comparing (a tab counts as a space, other control characters as nothing: RFC 4518, 2.2).
    let plain = |v: &[u8]| v.iter().all(|b| (b' '..=b'~').contains(b));
    // The same words, so that spaces at the ends don't count, nor how many there are between.
    let same_words = |x: &[u8], y: &[u8]| {
        let words = |v| <[u8]>::split(v, |b: &u8| *b == b' ').filter(|w| !w.is_empty());
        let (mut x, mut y) = (words(x), words(y));
        loop {
            match (x.next(), y.next()) {
                (None, None) => return true,
                (Some(x), Some(y)) if x.eq_ignore_ascii_case(y) => {}
                _ => return false,
            }
        }
    };
    if a.0 != b.0 {
        Some(false)
    } else if (a.1, a.2) == (b.1, b.2) || (text(a.1) && text(b.1) && same_words(a.2, b.2)) {
        Some(true)
    } else if text(a.1) && text(b.1) && plain(a.2) && plain(b.2) {
        Some(false)
    } else {
        None
    }
}

/// Whether directory name `name` is within `c`: starts with all of `c`'s parts, in order. `None`
/// if that can't be told.
fn directory_within(name: &[u8], c: &[u8]) -> Option<bool> {
    let (name, c) = (name_parts(name), name_parts(c));
    if name.len() < c.len() {
        return Some(false);
    }
    let mut sure = true;
    for (n, c) in name.iter().zip(&c) {
        if n.len() != c.len() {
            return Some(false);
        }
        // A part is a set: each attribute of one must be somewhere in the other.
        for a in c {
            let answers = n.iter().map(|b| same_attribute(*a, *b));
            match answers.max_by_key(|x| x.map_or(1, |same| if same { 2 } else { 0 })) {
                Some(Some(true)) => {}
                Some(None) => sure = false,
                _ => return Some(false),
            }
        }
    }
    sure.then_some(true)
}

/// Whether IP `addr` is within `c`, an address and a mask of the same family.
fn ip_within(addr: &[u8], c: &[u8]) -> bool {
    let half = c.len() / 2;
    addr.len() == half
        && addr.iter().zip(&c[..half]).zip(&c[half..]).all(|((a, n), m)| a & m == n & m)
}

/// What comparing the directory names may cost: each attribute of a name with each of a
/// constraint's, and more for long ones, since comparing takes time in proportion to their length.
fn directory_comparisons(c: &Certificate<'_>, nc: &NameConstraints<'_>) -> usize {
    // How many names, their attributes (and the names themselves), and their bytes.
    let size = |names: &mut dyn Iterator<Item = &&[u8]>| {
        names.fold((0, 0, 0), |(count, attributes, bytes), n| {
            let mine = 1 + name_parts(n).iter().map(Vec::len).sum::<usize>();
            (count + 1, attributes + mine, bytes + n.len())
        })
    };
    let limits = size(&mut nc.permitted_directory.iter().chain(&nc.excluded_directory));
    if limits.0 == 0 {
        return 0;
    }
    let names = size(&mut c.directory_names.iter().chain([&c.subject]));
    names.1 * limits.1 + (names.2 * limits.0 + limits.2 * names.0) / 64
}

/// How many comparisons [`names_allowed`] may make.
fn comparisons(c: &Certificate<'_>, nc: &NameConstraints<'_>) -> usize {
    c.dns_names.len() * (nc.permitted_dns.len() + nc.excluded_dns.len())
        + c.ip_addresses.len() * (nc.permitted_ip.len() + nc.excluded_ip.len())
        + directory_comparisons(c, nc)
}

/// Whether every name of `c` is allowed by `nc`.
fn names_allowed(c: &Certificate<'_>, nc: &NameConstraints<'_>) -> bool {
    let dns_ok = |d: &[u8]| {
        !nc.excluded_dns.iter().any(|x| dns_excluded(d, x))
            && (nc.permitted_dns.is_empty() || nc.permitted_dns.iter().any(|p| dns_permitted(d, p)))
    };
    // Where a comparison can't be told, it counts against the name.
    let directory_ok = |d: &[u8]| {
        !nc.excluded_directory.iter().any(|x| directory_within(d, x) != Some(false))
            && (nc.permitted_directory.is_empty()
                || nc.permitted_directory.iter().any(|p| directory_within(d, p) == Some(true)))
    };
    // An empty subject isn't a name.
    let subject_ok = name_parts(c.subject).is_empty() || directory_ok(c.subject);
    let ip_ok = |a: &[u8]| {
        !nc.excluded_ip.iter().any(|x| ip_within(a, x))
            && (nc.permitted_ip.is_empty() || nc.permitted_ip.iter().any(|p| ip_within(a, p)))
    };
    c.dns_names.iter().all(|d| dns_ok(d))
        && c.ip_addresses.iter().all(|a| ip_ok(a))
        && subject_ok
        && c.directory_names.iter().all(|d| directory_ok(d))
        && c.other_names & nc.other_kinds == 0
}

/// The search's state: the parsed chain, and the work done.
struct Search<'c, 'r, 'a> {
    end: &'c Certificate<'a>,
    intermediates: &'c [Certificate<'a>],
    ctx: &'c Context<'r, 'a>,
    steps: usize,
    comparisons: usize,
    /// Signatures already checked, by issuer (a root's number, or an intermediate's after them)
    /// and certificate: a search that comes back to a pair doesn't check it again. A stranger
    /// chooses the certificates, and with them how long a check takes.
    checked: Vec<(usize, *const u8, bool)>,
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

    /// Whether issuer number `issuer`, whose key is `key`, signed `c`.
    fn signature(&mut self, issuer: usize, key: &PublicKey<'_>, c: &Certificate<'_>) -> bool {
        // (Each certificate's bytes are in one place, so where they are says which it is.)
        let which = c.der.as_ptr();
        if let Some(known) = self.checked.iter().find(|k| (k.0, k.1) == (issuer, which)) {
            return known.2;
        }
        let ok = signature_ok(key, c.signature_algorithm, c.tbs, c.signature);
        self.checked.push((issuer, which, ok));
        ok
    }

    /// Counts one more issuer tried.
    fn step(&mut self) -> Result<(), Error> {
        self.steps += 1;
        if self.steps > MAX_STEPS { Err(Error::TooMuchWork) } else { Ok(()) }
    }

    /// Whether now is between two dates.
    fn dates(&self, (from, to): (i64, i64)) -> Result<(), Error> {
        let now = self.ctx.now;
        if now < from {
            Err(Error::NotYetValid)
        } else if now > to {
            Err(Error::Expired)
        } else {
            Ok(())
        }
    }

    /// How many of the CAs on `path` count towards a path length: a CA's new key signed by its
    /// old one (the same name twice) isn't one more CA (RFC 5280, 6.1.4 (l)).
    fn cas(&self, path: &[usize]) -> u64 {
        let counts = |i: &&usize| {
            let c = &self.intermediates[**i];
            c.subject != c.issuer
        };
        path.iter().filter(counts).count() as u64
    }

    /// Checks `issuer` as a CA with `path` below it, all but its name constraints.
    fn ca_ok(&self, issuer: &Certificate<'_>, path: &[usize]) -> Result<(), Error> {
        // (A version 1 certificate has no way to say it is a CA, so it isn't one here.)
        if !issuer.ca {
            return Err(Error::NotCa);
        }
        if issuer.key_usage.is_some_and(|k| k & KEY_CERT_SIGN == 0) {
            return Err(Error::NotCa);
        }
        if issuer.path_len.is_some_and(|n| self.cas(path) > n) {
            return Err(Error::PathTooLong);
        }
        if issuer.ext_key_usage == Some(false) {
            return Err(Error::NotForServers);
        }
        self.dates((issuer.not_before, issuer.not_after))
    }

    /// Checks everything below a CA with constraints `nc`, `path` and the server's own
    /// certificate, against them.
    fn constrained(&mut self, nc: &NameConstraints<'_>, path: &[usize]) -> Result<(), Error> {
        // (A CA's own renewal is let by, as RFC 5280, 6.1.4 (b) says.)
        let below = path.iter().map(|i| &self.intermediates[*i]).filter(|c| c.subject != c.issuer);
        for c in below.chain([self.end]) {
            self.comparisons += comparisons(c, nc);
            if self.comparisons > MAX_COMPARISONS {
                return Err(Error::TooMuchWork);
            }
            if !names_allowed(c, nc) {
                return Err(Error::NameConstraints);
            }
        }
        Ok(())
    }

    /// The last checks, on a whole path to `root`: its limits, and every CA's name constraints
    /// (left until now because they can take long, and few paths get this far).
    fn whole_path_ok(&mut self, root: &TrustAnchor<'_>, path: &[usize]) -> Result<(), Error> {
        self.dates(root.validity)?;
        if root.path_len.is_some_and(|n| self.cas(path) > n) {
            return Err(Error::PathTooLong);
        }
        if root.distrust_after.is_some_and(|after| self.end.not_before > after) {
            return Err(Error::Distrusted);
        }
        if let Some(nc) = &root.name_constraints {
            self.constrained(nc, path)?;
        }
        for (at, i) in path.iter().enumerate() {
            if let Some(nc) = &self.intermediates[*i].name_constraints {
                self.constrained(nc, &path[..at])?;
            }
        }
        Ok(())
    }

    /// Looks for an issuer of `c` (the end entity if `path` is empty, else the last
    /// intermediate on it). `path` holds the intermediates used so far.
    fn issuer_of(&mut self, c: &Certificate<'_>, path: &mut Vec<usize>) -> Result<(), Error> {
        // A root?
        for (n, root) in self.ctx.roots.iter().enumerate() {
            if root.subject != c.issuer {
                continue;
            }
            self.step()?;
            if !self.signature(n, &root.key, c) {
                self.note(Error::BadSignature);
                continue;
            }
            match self.whole_path_ok(root, path) {
                Ok(()) => return Ok(()),
                Err(Error::TooMuchWork) => return Err(Error::TooMuchWork),
                Err(e) => self.note(e),
            }
        }
        // An intermediate not yet on the path. (There are fewer than `MAX_CHAIN`.)
        for i in 0..self.intermediates.len() {
            let candidate = &self.intermediates[i];
            if path.contains(&i) || candidate.subject != c.issuer {
                continue;
            }
            self.step()?;
            // Signed by it first, so that a stranger's look-alike doesn't choose the reason
            // reported.
            if !self.signature(self.ctx.roots.len() + i, &candidate.key, c) {
                self.note(Error::BadSignature);
                continue;
            }
            if let Err(e) = self.ca_ok(candidate, path) {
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
    // Dates mean nothing by a clock that hasn't been set, whether they seem right or wrong: an
    // old certificate, whose key may be known by now, would be in date again.
    if ctx.now < ctx.built {
        return Err(Error::ClockNotSet);
    }
    let end = Certificate::parse(chain[0])?;
    // Servers send certificates that aren't needed (an old root, a cross-signature on a curve we
    // don't have). One that can't be read can't be on a path; it is the reason given only if
    // there turns out to be no path.
    let mut unreadable = None;
    let mut intermediates = Vec::new();
    for der in &chain[1..] {
        match Certificate::parse(der) {
            Ok(c) => intermediates.push(c),
            Err(e) => unreadable = unreadable.or(Some(e)),
        }
    }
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
            // An address, however it is written, matches only IP entries. (No top-level domain
            // is a number.)
            let last = host.rsplit(|b| *b == b'.').next().unwrap_or(host);
            !last.iter().all(u8::is_ascii_digit)
                && end.dns_names.iter().any(|p| dns_matches(p, host))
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
        steps: 0,
        comparisons: 0,
        checked: Vec::new(),
        best: Error::UnknownIssuer,
    };
    search.dates((end.not_before, end.not_after))?;
    match (search.issuer_of(&end, &mut Vec::new()), unreadable) {
        (Err(Error::UnknownIssuer), Some(e)) => Err(Error::Certificate(e)),
        (answer, _) => answer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_as_rfc9525_says() {
        assert!(dns_matches(b"www.example.com", b"www.example.com"));
        assert!(dns_matches(b"WWW.Example.COM", b"www.example.com"));
        assert!(!dns_matches(b"www.example.com.", b"www.example.com"), "no final dot");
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
        assert!(dns_permitted(b"*.media.test.pbr", b"test.pbr"));
        assert!(dns_permitted(b"*.test.pbr", b".test.pbr"));
        assert!(!dns_permitted(b"*.test.pbr", b"a.test.pbr"), "only some of them");
        assert!(dns_excluded(b"*.test.pbr", b"a.test.pbr"), "one of them");
        assert!(!dns_excluded(b"*.test.pbr", b"b.a.test.pbr"), "a wildcard is one label");
        assert!(!dns_excluded(b"*.test.pbr", b".a.test.pbr"), "only names below a");
        assert!(ip_within(&[192, 168, 77, 9], &[192, 168, 77, 0, 255, 255, 255, 0]));
        assert!(!ip_within(&[192, 168, 78, 9], &[192, 168, 77, 0, 255, 255, 255, 0]));
        assert!(!ip_within(&[0; 16], &[192, 168, 77, 0, 255, 255, 255, 0]), "another family");
    }
}
