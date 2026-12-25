// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! A certificate, parsed (RFC 5280, section 4).
//!
//! A certificate is a signed SEQUENCE of three things: the *to-be-signed* part (who it is for,
//! who issued it, when it is valid, the key, and *extensions* that say what it may be used
//! for), the algorithm the issuer signed it with, and the signature. Everything is read here,
//! strictly, into [`Certificate`], which borrows from the certificate's own bytes. Nothing is
//! trusted yet: checking signatures, dates and names is `path`'s job.
//!
//! An extension marked *critical* must be understood or the certificate refused (RFC 5280,
//! 4.2): a CA can rely on that to limit what its certificates mean. The ones TLS needs are
//! read; certificate policies (and the two that constrain them) are recognised and ignored, as
//! web browsers' path checking does; anything else critical refuses the certificate.

use crate::der::{Error as DerError, Reader, tag};
use alloc::vec::Vec;

/// The most a certificate may be (note 0039, section 3).
pub const MAX_CERT: usize = 16 * 1024;
/// The most parts (relative distinguished names) a name may have.
const MAX_NAME_PARTS: usize = 64;
/// The most attributes one part may have (nearly all have one).
const MAX_PART_ATTRIBUTES: usize = 16;
/// The most names a certificate's subject alternative names, or a name constraint, may list.
const MAX_NAMES: usize = 1024;

/// Why a certificate couldn't be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Its DER is wrong.
    Der(DerError),
    /// Larger than [`MAX_CERT`], or too many names or parts.
    TooLarge,
    /// A version other than 1 or 3 (or extensions in a version 1 certificate).
    BadVersion,
    /// A signature algorithm or key type this library doesn't take (or one it refuses, such as
    /// anything with SHA-1).
    UnsupportedAlgorithm,
    /// The algorithm inside the signed part and the one outside it differ (RFC 5280, 4.1.1.2).
    AlgorithmMismatch,
    /// A key that isn't valid for its type.
    BadKey,
    /// An extension marked critical that isn't understood.
    UnknownCriticalExtension,
    /// The same extension twice.
    DuplicateExtension,
    /// An extension whose contents are wrong.
    BadExtension,
}

impl From<DerError> for Error {
    fn from(e: DerError) -> Error {
        Error::Der(e)
    }
}

/// Object identifiers, as their DER bytes (without tag and length).
pub(crate) mod oid {
    pub const RSA_ENCRYPTION: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
    pub const SHA256_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
    pub const SHA384_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c];
    pub const SHA512_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d];
    pub const RSASSA_PSS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a];
    pub const MGF1: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x08];
    pub const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
    pub const SHA384: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
    pub const SHA512: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03];
    pub const EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    pub const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    pub const P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
    pub const ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
    pub const ECDSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
    pub const ECDSA_SHA512: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x04];
    pub const ED25519: &[u8] = &[0x2b, 0x65, 0x70];
    // Extensions (2.5.29.*).
    pub const SUBJECT_KEY_ID: &[u8] = &[0x55, 0x1d, 0x0e];
    pub const KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
    pub const SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
    pub const BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
    pub const NAME_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x1e];
    pub const CERTIFICATE_POLICIES: &[u8] = &[0x55, 0x1d, 0x20];
    pub const AUTHORITY_KEY_ID: &[u8] = &[0x55, 0x1d, 0x23];
    pub const POLICY_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x24];
    pub const EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
    pub const INHIBIT_ANY_POLICY: &[u8] = &[0x55, 0x1d, 0x36];
    pub const ANY_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25, 0x00];
    /// An e-mail address inside a directory name (PKCS #9).
    pub const EMAIL_ADDRESS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x01];
    pub const SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];
}

/// A hash, as signature algorithms name them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hash {
    /// SHA-256.
    Sha256,
    /// SHA-384.
    Sha384,
    /// SHA-512.
    Sha512,
}

/// How a certificate was signed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureAlgorithm {
    /// RSA, PKCS #1 v1.5, with the hash.
    RsaPkcs1(Hash),
    /// RSA-PSS, with the hash for both the message and MGF1, and a salt as long as the hash.
    RsaPss(Hash),
    /// ECDSA with the hash (the curve is the issuer key's).
    Ecdsa(Hash),
    /// Ed25519.
    Ed25519,
    /// A trusted root's own signature in an algorithm refused everywhere else (three of
    /// Mozilla's roots are self-signed with SHA-1). Only [`Certificate::parse_root`] gives this,
    /// and nothing checks it: a root is trusted as it is, not for its signature.
    Unchecked,
}

/// A certificate's public key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicKey<'a> {
    /// RSA: the modulus and exponent, big-endian, without leading zeros.
    Rsa {
        /// n.
        n: &'a [u8],
        /// e.
        e: &'a [u8],
    },
    /// A P-256 point, uncompressed (0x04, x, y).
    P256(&'a [u8]),
    /// A P-384 point, uncompressed.
    P384(&'a [u8]),
    /// An Ed25519 key.
    Ed25519(&'a [u8]),
}

/// What a CA may constrain the names below it to (RFC 5280, 4.2.1.10): DNS names and IP
/// addresses (with masks), permitted and excluded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NameConstraints<'a> {
    /// Permitted DNS subtrees (empty means no constraint of that kind).
    pub permitted_dns: Vec<&'a [u8]>,
    /// Excluded DNS subtrees.
    pub excluded_dns: Vec<&'a [u8]>,
    /// Permitted IP ranges: address then mask, 8 or 32 bytes.
    pub permitted_ip: Vec<&'a [u8]>,
    /// Excluded IP ranges.
    pub excluded_ip: Vec<&'a [u8]>,
    /// Permitted directory names (as a certificate's subject is), each as DER.
    pub permitted_directory: Vec<&'a [u8]>,
    /// Excluded directory names.
    pub excluded_directory: Vec<&'a [u8]>,
    /// The kinds of name it constrains that this library doesn't compare (e-mail, web
    /// addresses…), as [`Certificate::other_names`] counts them: a certificate below with a name
    /// of such a kind is refused, as RFC 5280 requires of a constraint that isn't processed.
    pub other_kinds: u16,
}

/// A parsed certificate, borrowing from its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Certificate<'a> {
    /// The whole certificate.
    pub der: &'a [u8],
    /// The signed part, as signed (tag and length included).
    pub tbs: &'a [u8],
    /// 1 or 3.
    pub version: u8,
    /// The serial number's bytes (as encoded).
    pub serial: &'a [u8],
    /// How the issuer signed it.
    pub signature_algorithm: SignatureAlgorithm,
    /// The issuer's name and the subject's, as DER (compared byte for byte).
    pub issuer: &'a [u8],
    /// See `issuer`.
    pub subject: &'a [u8],
    /// When it becomes valid and stops being valid, in seconds since 1970 (inclusive).
    pub not_before: i64,
    /// See `not_before`.
    pub not_after: i64,
    /// The subject's key.
    pub key: PublicKey<'a>,
    /// The signature.
    pub signature: &'a [u8],
    /// Basic constraints: whether it is a CA, and how many CAs may follow below it.
    pub ca: bool,
    /// See `ca`.
    pub path_len: Option<u64>,
    /// Key usage's bits (bit 0 is digitalSignature, 5 keyCertSign), if present.
    pub key_usage: Option<u16>,
    /// Extended key usage, if present: whether it includes serverAuth (or "any").
    pub ext_key_usage: Option<bool>,
    /// Subject alternative names: DNS names, and IP addresses (4 or 16 bytes).
    pub dns_names: Vec<&'a [u8]>,
    /// See `dns_names`.
    pub ip_addresses: Vec<&'a [u8]>,
    /// Its directory names besides the subject, as DER.
    pub directory_names: Vec<&'a [u8]>,
    /// The other kinds of name it has, a bit for each GeneralName tag number (bit 1 is e-mail,
    /// 6 a web address), an e-mail address in the subject included.
    pub other_names: u16,
    /// Name constraints, for a CA.
    pub name_constraints: Option<NameConstraints<'a>>,
    /// The subject key identifier and the authority key identifier's key part, as hints for
    /// finding the issuer.
    pub subject_key_id: Option<&'a [u8]>,
    /// See `subject_key_id`.
    pub authority_key_id: Option<&'a [u8]>,
}

/// The hash named by `o`.
fn hash_of(o: &[u8]) -> Option<Hash> {
    match o {
        oid::SHA256 => Some(Hash::Sha256),
        oid::SHA384 => Some(Hash::Sha384),
        oid::SHA512 => Some(Hash::Sha512),
        _ => None,
    }
}

/// An AlgorithmIdentifier for a signature: the algorithm, its parameters checked.
fn signature_algorithm(r: &mut Reader<'_>) -> Result<SignatureAlgorithm, Error> {
    let mut seq = r.sequence()?;
    let o = seq.oid()?;
    let alg = match o {
        oid::SHA256_WITH_RSA | oid::SHA384_WITH_RSA | oid::SHA512_WITH_RSA => {
            // Parameters NULL (RFC 4055, 5), or absent, which some issuers write.
            if !seq.is_empty() {
                seq.null()?;
            }
            SignatureAlgorithm::RsaPkcs1(match o {
                oid::SHA256_WITH_RSA => Hash::Sha256,
                oid::SHA384_WITH_RSA => Hash::Sha384,
                _ => Hash::Sha512,
            })
        }
        oid::ECDSA_SHA256 | oid::ECDSA_SHA384 | oid::ECDSA_SHA512 => {
            SignatureAlgorithm::Ecdsa(match o {
                oid::ECDSA_SHA256 => Hash::Sha256,
                oid::ECDSA_SHA384 => Hash::Sha384,
                _ => Hash::Sha512,
            })
        }
        oid::ED25519 => SignatureAlgorithm::Ed25519,
        oid::RSASSA_PSS => SignatureAlgorithm::RsaPss(pss_params(&mut seq)?),
        _ => return Err(Error::UnsupportedAlgorithm),
    };
    seq.finish()?;
    Ok(alg)
}

/// RSASSA-PSS-params (RFC 4055, 3.1), accepted only in the form TLS and the web use: the hash
/// given, MGF1 with the same hash, and a salt as long as the hash.
fn pss_params(seq: &mut Reader<'_>) -> Result<Hash, Error> {
    let mut p = seq.sequence()?;
    let mut h =
        p.optional(tag::explicit(0))?.map(Reader::new).ok_or(Error::UnsupportedAlgorithm)?;
    let mut hash_alg = h.sequence()?;
    let hash = hash_of(hash_alg.oid()?).ok_or(Error::UnsupportedAlgorithm)?;
    if !hash_alg.is_empty() {
        hash_alg.null()?;
    }
    hash_alg.finish()?;
    h.finish()?;
    let mut m =
        p.optional(tag::explicit(1))?.map(Reader::new).ok_or(Error::UnsupportedAlgorithm)?;
    let mut mgf = m.sequence()?;
    if mgf.oid()? != oid::MGF1 {
        return Err(Error::UnsupportedAlgorithm);
    }
    let mut mgf_hash = mgf.sequence()?;
    if hash_of(mgf_hash.oid()?) != Some(hash) {
        return Err(Error::UnsupportedAlgorithm);
    }
    if !mgf_hash.is_empty() {
        mgf_hash.null()?;
    }
    mgf_hash.finish()?;
    mgf.finish()?;
    m.finish()?;
    let number = |v| {
        let mut r = Reader::new(v);
        let n = r.small_unsigned()?;
        r.finish()?;
        Ok::<_, Error>(n)
    };
    let salt = p.optional(tag::explicit(2))?.map_or(Ok(20), number)?;
    let want = match hash {
        Hash::Sha256 => 32,
        Hash::Sha384 => 48,
        Hash::Sha512 => 64,
    };
    if salt != want {
        return Err(Error::UnsupportedAlgorithm);
    }
    // The trailer field: only its default, 1, exists, and DER never writes a default out.
    p.finish()?;
    Ok(hash)
}

/// SubjectPublicKeyInfo (RFC 5280, 4.1.2.7).
fn public_key<'a>(r: &mut Reader<'a>) -> Result<PublicKey<'a>, Error> {
    let mut spki = r.sequence()?;
    let mut alg = spki.sequence()?;
    let o = alg.oid()?;
    let key = match o {
        oid::RSA_ENCRYPTION => {
            alg.null()?;
            let mut k = Reader::new(spki.bit_string_bytes()?);
            let mut rsa = k.sequence()?;
            let (n, e) = (rsa.unsigned()?, rsa.unsigned()?);
            rsa.finish()?;
            k.finish()?;
            if n.is_empty() || e.is_empty() {
                return Err(Error::BadKey);
            }
            PublicKey::Rsa { n, e }
        }
        oid::EC_PUBLIC_KEY => {
            let curve = alg.oid()?;
            let point = spki.bit_string_bytes()?;
            match curve {
                oid::P256 if point.len() == 65 && point[0] == 4 => PublicKey::P256(point),
                oid::P384 if point.len() == 97 && point[0] == 4 => PublicKey::P384(point),
                oid::P256 | oid::P384 => return Err(Error::BadKey),
                _ => return Err(Error::UnsupportedAlgorithm),
            }
        }
        oid::ED25519 => {
            let k = spki.bit_string_bytes()?;
            if k.len() != 32 {
                return Err(Error::BadKey);
            }
            PublicKey::Ed25519(k)
        }
        _ => return Err(Error::UnsupportedAlgorithm),
    };
    alg.finish()?;
    spki.finish()?;
    Ok(key)
}

/// A Name, checked to be a SEQUENCE of SETs of SEQUENCEs (attribute type and value) and not too
/// long; its DER is what is compared.
fn name<'a>(r: &mut Reader<'a>) -> Result<&'a [u8], Error> {
    let whole = r.read_whole(tag::SEQUENCE)?;
    let mut parts = Reader::new(whole).sequence()?;
    let mut count = 0;
    while !parts.is_empty() {
        count += 1;
        if count > MAX_NAME_PARTS {
            return Err(Error::TooLarge);
        }
        let mut set = Reader::new(parts.read(tag::SET)?);
        if set.is_empty() {
            return Err(Error::Der(DerError::BadValue));
        }
        let mut attributes = 0;
        while !set.is_empty() {
            attributes += 1;
            if attributes > MAX_PART_ATTRIBUTES {
                return Err(Error::TooLarge);
            }
            attribute(&mut set)?;
        }
    }
    Ok(whole)
}

/// One attribute of a name: its type, and its value's tag and bytes.
pub(crate) type Attribute<'a> = (&'a [u8], u8, &'a [u8]);

/// Reads one attribute of a name.
fn attribute<'a>(set: &mut Reader<'a>) -> Result<Attribute<'a>, Error> {
    let mut atv = set.sequence()?;
    let kind = atv.oid()?;
    let (tag, value, _) = atv.read_any()?;
    atv.finish()?;
    Ok((kind, tag, value))
}

/// The parts of a name already checked by [`name`]: each a list of attributes.
pub(crate) fn name_parts(der: &[u8]) -> Vec<Vec<Attribute<'_>>> {
    let mut out = Vec::new();
    let Ok(mut parts) = Reader::new(der).sequence() else { return out };
    while let Ok(set) = parts.read(tag::SET) {
        let mut set = Reader::new(set);
        let mut part = Vec::new();
        while let Ok(a) = attribute(&mut set) {
            part.push(a);
        }
        out.push(part);
    }
    out
}

/// The bit in [`Certificate::other_names`] for the GeneralName tagged `t`, of a kind not
/// compared: other name, e-mail, X.400 address, EDI party, web address, registered ID. Each kind
/// has one right tag; a DNS name's or a directory name's number with a wrong one mustn't be taken
/// for a kind of its own, or a constraint written so would never apply.
fn kind_bit(t: u8) -> Result<u16, Error> {
    match t {
        0xa0 | 0x81 | 0xa3 | 0xa5 | 0x86 | 0x88 => Ok(1 << (t & 0x1f)),
        _ => Err(Error::BadExtension),
    }
}

/// Whether `d` is a DNS name a constraint may give: labels of letters, digits, `-` and `_`,
/// perhaps with a dot in front; or nothing, which means every name. Anything else (a wildcard,
/// a final dot) would silently never match, which for an exclusion is the wrong way to fail.
fn constrains_dns(d: &[u8]) -> bool {
    let label = |l: &[u8]| {
        !l.is_empty() && l.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    d.is_empty() || d.strip_prefix(b".").unwrap_or(d).split(|b| *b == b'.').all(label)
}

impl<'a> Certificate<'a> {
    /// Reads a certificate from its DER, refusing anything section 3 of note 0039 refuses.
    pub fn parse(der: &'a [u8]) -> Result<Certificate<'a>, Error> {
        Certificate::parse_with(der, false)
    }

    /// Reads a root of the trust store: as [`Certificate::parse`], except that a signature
    /// algorithm refused elsewhere becomes [`SignatureAlgorithm::Unchecked`], since a root's own
    /// signature is never checked.
    pub fn parse_root(der: &'a [u8]) -> Result<Certificate<'a>, Error> {
        Certificate::parse_with(der, true)
    }

    fn parse_with(der: &'a [u8], root: bool) -> Result<Certificate<'a>, Error> {
        // (An unsupported algorithm leaves the reader past its AlgorithmIdentifier.)
        let algorithm = |r: &mut Reader<'a>| match signature_algorithm(r) {
            Err(Error::UnsupportedAlgorithm) if root => Ok(SignatureAlgorithm::Unchecked),
            other => other,
        };
        if der.len() > MAX_CERT {
            return Err(Error::TooLarge);
        }
        let mut outer = Reader::new(der);
        let mut cert = outer.sequence()?;
        outer.finish()?;
        let tbs = cert.read_whole(tag::SEQUENCE)?;
        let outer_bytes = cert.clone().read_whole(tag::SEQUENCE)?;
        let outer_alg = algorithm(&mut cert)?;
        let signature = cert.bit_string_bytes()?;
        cert.finish()?;

        let mut t = Reader::new(tbs).sequence()?;
        let version = match t.optional(tag::explicit(0))? {
            Some(v) => {
                let mut v = Reader::new(v);
                let n = v.small_unsigned()?;
                v.finish()?;
                match n {
                    2 => 3,
                    // An explicit v1 is the DEFAULT written out, which DER forbids.
                    _ => return Err(Error::BadVersion),
                }
            }
            None => 1,
        };
        // (Negative ones exist, from CAs that made a mistake; needless leading bytes don't read.)
        let serial = t.read(tag::INTEGER)?;
        let padded = matches!(serial, [0, b, ..] if b & 0x80 == 0)
            || matches!(serial, [0xff, b, ..] if b & 0x80 != 0);
        if serial.is_empty() || serial.len() > 21 || padded {
            return Err(Error::Der(DerError::BadValue));
        }
        // The signature covers only the one inside, so the two must be the same bytes.
        let inner_bytes = t.clone().read_whole(tag::SEQUENCE)?;
        let inner_alg = algorithm(&mut t)?;
        if inner_alg != outer_alg || inner_bytes != outer_bytes {
            return Err(Error::AlgorithmMismatch);
        }
        let issuer = name(&mut t)?;
        if name_parts(issuer).is_empty() {
            return Err(Error::Der(DerError::BadValue));
        }
        let mut validity = t.sequence()?;
        let (not_before, not_after) = (validity.time()?, validity.time()?);
        validity.finish()?;
        let subject = name(&mut t)?;
        let key = public_key(&mut t)?;
        // Unique identifiers (v2 and v3 only), which nothing uses; skipped.
        let unique =
            t.optional(tag::implicit(1))?.is_some() | t.optional(tag::implicit(2))?.is_some();
        if unique && version == 1 {
            return Err(Error::BadVersion);
        }
        let email = name_parts(subject).iter().flatten().any(|a| a.0 == oid::EMAIL_ADDRESS);
        let mut c = Certificate {
            der,
            tbs,
            version,
            serial,
            signature_algorithm: outer_alg,
            issuer,
            subject,
            not_before,
            not_after,
            key,
            signature,
            ca: false,
            path_len: None,
            key_usage: None,
            ext_key_usage: None,
            dns_names: Vec::new(),
            ip_addresses: Vec::new(),
            directory_names: Vec::new(),
            other_names: if email { 1 << 1 } else { 0 },
            name_constraints: None,
            subject_key_id: None,
            authority_key_id: None,
        };
        if let Some(exts) = t.optional(tag::explicit(3))? {
            if version != 3 {
                return Err(Error::BadVersion);
            }
            let mut wrapper = Reader::new(exts);
            let list = wrapper.sequence()?;
            wrapper.finish()?;
            c.extensions(list)?;
        }
        t.finish()?;
        Ok(c)
    }

    /// Reads the subject alternative names: DNS names (`[2]` IA5String), IP addresses (`[7]`
    /// OCTET STRING), directory names (`[4]`), and which other kinds there are.
    fn alternative_names(&mut self, mut names: Reader<'a>) -> Result<(), Error> {
        if names.is_empty() {
            return Err(Error::BadExtension);
        }
        let mut count = 0;
        while !names.is_empty() {
            count += 1;
            if count > MAX_NAMES {
                return Err(Error::TooLarge);
            }
            let (t, value, _) = names.read_any()?;
            match t {
                0x82 if !value.is_ascii() => return Err(Error::BadExtension),
                0x82 => self.dns_names.push(value),
                0x87 => self.ip_addresses.push(value),
                0xa4 => self.directory_names.push(directory_name(value)?),
                _ => self.other_names |= kind_bit(t)?,
            }
        }
        Ok(())
    }

    /// Reads the extensions.
    fn extensions(&mut self, mut list: Reader<'a>) -> Result<(), Error> {
        let mut seen: Vec<&[u8]> = Vec::new();
        while !list.is_empty() {
            let mut ext = list.sequence()?;
            let id = ext.oid()?;
            let critical = if ext.peek_tag() == Some(tag::BOOLEAN) {
                // DER: the DEFAULT (false) is never written out.
                if !ext.boolean()? {
                    return Err(Error::Der(DerError::BadValue));
                }
                true
            } else {
                false
            };
            let value = ext.read(tag::OCTET_STRING)?;
            ext.finish()?;
            if seen.contains(&id) {
                return Err(Error::DuplicateExtension);
            }
            seen.push(id);
            let mut v = Reader::new(value);
            match id {
                oid::BASIC_CONSTRAINTS => {
                    let mut bc = v.sequence()?;
                    if bc.peek_tag() == Some(tag::BOOLEAN) {
                        self.ca = bc.boolean()?;
                        if !self.ca {
                            return Err(Error::Der(DerError::BadValue));
                        }
                    }
                    if bc.peek_tag() == Some(tag::INTEGER) {
                        // (Only a CA may have one.)
                        if !self.ca {
                            return Err(Error::BadExtension);
                        }
                        self.path_len = Some(bc.small_unsigned()?);
                    }
                    bc.finish()?;
                }
                oid::KEY_USAGE => {
                    let (bits, _) = v.bit_string_flags()?;
                    if bits.is_empty() || bits.len() > 2 {
                        return Err(Error::BadExtension);
                    }
                    // Bit 0 is the most significant bit of the first byte.
                    let mut ku = 0u16;
                    for (i, b) in bits.iter().enumerate() {
                        for j in 0..8 {
                            if b & (0x80 >> j) != 0 {
                                ku |= 1 << (8 * i + j);
                            }
                        }
                    }
                    self.key_usage = Some(ku);
                }
                oid::EXT_KEY_USAGE => {
                    let mut eku = v.sequence()?;
                    let mut server = false;
                    if eku.is_empty() {
                        return Err(Error::BadExtension);
                    }
                    while !eku.is_empty() {
                        let o = eku.oid()?;
                        server |= o == oid::SERVER_AUTH || o == oid::ANY_EXT_KEY_USAGE;
                    }
                    self.ext_key_usage = Some(server);
                }
                oid::SUBJECT_ALT_NAME => {
                    self.alternative_names(v.sequence()?)?;
                }
                oid::NAME_CONSTRAINTS => {
                    self.name_constraints = Some(name_constraints(&mut v)?);
                }
                oid::SUBJECT_KEY_ID => self.subject_key_id = Some(v.read(tag::OCTET_STRING)?),
                oid::AUTHORITY_KEY_ID => {
                    let mut aki = v.sequence()?;
                    self.authority_key_id = aki.optional(tag::implicit(0))?;
                    // The issuer's name and serial ([1] and [2]) aren't used.
                    while !aki.is_empty() {
                        aki.read_any()?;
                    }
                }
                // Policies: recognised, not processed (as browsers do for the web).
                oid::CERTIFICATE_POLICIES | oid::POLICY_CONSTRAINTS | oid::INHIBIT_ANY_POLICY => {
                    v = Reader::new(&[]);
                }
                _ if critical => return Err(Error::UnknownCriticalExtension),
                _ => v = Reader::new(&[]),
            }
            v.finish()?;
        }
        Ok(())
    }
}

/// A GeneralName's directoryName: a Name inside an explicit tag, whose contents are `v`.
fn directory_name(v: &[u8]) -> Result<&[u8], Error> {
    let mut r = Reader::new(v);
    let n = name(&mut r)?;
    r.finish()?;
    Ok(n)
}

/// NameConstraints (RFC 5280, 4.2.1.10): permitted `[0]` and excluded `[1]` subtrees, each a
/// GeneralSubtree whose minimum is 0 and maximum absent, as the RFC requires.
pub(crate) fn name_constraints<'a>(v: &mut Reader<'a>) -> Result<NameConstraints<'a>, Error> {
    let mut nc = v.sequence()?;
    let mut out = NameConstraints::default();
    let mut count = 0;
    for (t, excluded) in [(tag::explicit(0), false), (tag::explicit(1), true)] {
        let Some(trees) = nc.optional(t)? else { continue };
        let mut trees = Reader::new(trees);
        if trees.is_empty() {
            return Err(Error::BadExtension);
        }
        while !trees.is_empty() {
            let mut subtree = trees.sequence()?;
            let (t, value, _) = subtree.read_any()?;
            // minimum and maximum: DER leaves out the default 0, and the RFC forbids a maximum.
            subtree.finish()?;
            let (dns, ip, directory) = if excluded {
                (&mut out.excluded_dns, &mut out.excluded_ip, &mut out.excluded_directory)
            } else {
                (&mut out.permitted_dns, &mut out.permitted_ip, &mut out.permitted_directory)
            };
            match t {
                0x82 if constrains_dns(value) => dns.push(value),
                0x82 => return Err(Error::BadExtension),
                0xa4 => directory.push(directory_name(value)?),
                0x87 if value.len() == 8 || value.len() == 32 => ip.push(value),
                0x87 => return Err(Error::BadExtension),
                _ => out.other_kinds |= kind_bit(t)?,
            }
            count += 1;
            if count > MAX_NAMES {
                return Err(Error::TooLarge);
            }
        }
    }
    nc.finish()?;
    // One that constrains nothing isn't allowed: whatever was meant, it wasn't that.
    if count == 0 {
        return Err(Error::BadExtension);
    }
    Ok(out)
}
