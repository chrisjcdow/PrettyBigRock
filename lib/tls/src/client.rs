// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! The client's state machine (RFC 8446, sections 2 and 4).
//!
//! [`Client::new`] writes the ClientHello; then [`Client::receive`] takes whatever bytes arrived
//! and [`Client::take_outgoing`] gives whatever must be sent, until [`Client::is_connected`].
//! After that [`Client::write`] and [`Client::read`] carry the application's data.
//!
//! The handshake, from the client's side:
//!
//! 1. ClientHello: the suites, groups and signature algorithms we take, and **key shares** for
//!    X25519MLKEM768 (post-quantum and classical together) and X25519.
//! 2. ServerHello: the server's choices and its key share. Both sides now have the shared
//!    secret, and everything after this is encrypted with handshake keys. (A server that wants
//!    a group we sent no share for, P-256, answers with a HelloRetryRequest instead, once.)
//! 3. EncryptedExtensions, Certificate, CertificateVerify (the server's signature over the
//!    handshake so far, proving it holds the certificate's key) and Finished (a MAC over it all).
//! 4. Our Finished; then application data, each way under its own keys.
//!
//! **Failing closed** (note 0039, section 4): a message out of order, an extension we didn't
//! offer, a length that doesn't add up, a bad signature or MAC: each ends the connection with
//! the alert RFC 8446 names, sent to the server, and an [`Error`] that says which.

use crate::codec::{DecodeError, Reader, put_u16, put_u24, with_length};
use crate::keys;
use crate::record::{self, MAX_CIPHERTEXT, MAX_PLAINTEXT, Protection, content};
use crate::suite::Suite;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use pbr_crypto::ecc::{p256, p384};
use pbr_crypto::ml_kem;
use pbr_crypto::rsa;
use pbr_crypto::sha2::{Sha256, Sha384};
use pbr_crypto::wipe::{Secret, wipe};
use pbr_crypto::x25519;
use pbr_x509::cert::{Certificate, PublicKey};
use pbr_x509::path::{self, ServerName};

/// Alerts (RFC 8446, section 6).
pub mod alert {
    /// The connection is ending, normally.
    pub const CLOSE_NOTIFY: u8 = 0;
    /// A message that wasn't expected now.
    pub const UNEXPECTED_MESSAGE: u8 = 10;
    /// A record that didn't authenticate.
    pub const BAD_RECORD_MAC: u8 = 20;
    /// A record too long.
    pub const RECORD_OVERFLOW: u8 = 22;
    /// No acceptable set of parameters.
    pub const HANDSHAKE_FAILURE: u8 = 40;
    /// A certificate that is wrong (its signature, its name).
    pub const BAD_CERTIFICATE: u8 = 42;
    /// A certificate that has expired or isn't valid yet.
    pub const CERTIFICATE_EXPIRED: u8 = 45;
    /// A certificate not accepted for another reason.
    pub const CERTIFICATE_UNKNOWN: u8 = 46;
    /// A field out of range, or inconsistent with others.
    pub const ILLEGAL_PARAMETER: u8 = 47;
    /// A certificate chain not ending at a trusted root.
    pub const UNKNOWN_CA: u8 = 48;
    /// A message that doesn't decode.
    pub const DECODE_ERROR: u8 = 50;
    /// A signature or Finished that doesn't check.
    pub const DECRYPT_ERROR: u8 = 51;
    /// A version we don't do (anything before TLS 1.3).
    pub const PROTOCOL_VERSION: u8 = 70;
    /// The other side's person gave up (a close_notify usually follows).
    pub const USER_CANCELED: u8 = 90;
    /// Something went wrong on our side.
    pub const INTERNAL_ERROR: u8 = 80;
    /// A required extension was missing.
    pub const MISSING_EXTENSION: u8 = 109;
    /// An extension we didn't offer.
    pub const UNSUPPORTED_EXTENSION: u8 = 110;
    /// An application protocol we didn't offer.
    pub const NO_APPLICATION_PROTOCOL: u8 = 120;
}

/// Why a connection failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The server's certificate wasn't trusted (`lib/x509` says why).
    Certificate(path::Error),
    /// The computer's clock hasn't been set, so certificates' dates can't be checked.
    ClockNotSet,
    /// The server doesn't speak TLS 1.3.
    Version,
    /// The server broke the protocol; we sent it this alert.
    Protocol(u8),
    /// The server sent this alert.
    PeerAlert(u8),
    /// The connection has been closed.
    Closed,
}

/// How a server's certificate chain is judged: `lib/x509`'s path building in practice
/// ([`WebPki`]); a test may give another.
pub trait Verifier {
    /// Whether `chain` (the server's certificate first) is trusted for `name`.
    fn verify(&self, chain: &[&[u8]], name: ServerName<'_>) -> Result<(), path::Error>;
}

/// The usual verifier: a trust store (Mozilla's roots, `pbr_x509::roots::mozilla`), the time
/// now, and when this system was built (for telling an unset clock from an expired
/// certificate).
pub struct WebPki {
    /// The trust store.
    pub roots: Vec<path::TrustAnchor<'static>>,
    /// Seconds since 1970, now.
    pub now: i64,
    /// Seconds since 1970 when the system was built.
    pub built: i64,
}

impl Verifier for WebPki {
    fn verify(&self, chain: &[&[u8]], name: ServerName<'_>) -> Result<(), path::Error> {
        let ctx = path::Context { roots: &self.roots, now: self.now, built: self.built };
        path::verify_server(chain, name, &ctx)
    }
}

/// What a connection is made with.
pub struct Config {
    /// Judges the server's certificate.
    pub verifier: Box<dyn Verifier>,
    /// Offer AES-GCM before ChaCha20-Poly1305 (where the processor has AES instructions).
    pub aes_first: bool,
    /// The application protocol to offer (ALPN, RFC 7301), such as `http/1.1`.
    pub alpn: Option<&'static [u8]>,
    /// Fills a buffer with random bytes (the kernel's generator, note 0036).
    pub random: Random,
}

/// A source of random bytes: fills the buffer it is given.
pub type Random = Box<dyn FnMut(&mut [u8])>;

/// Groups (RFC 8446, 4.2.7; RFC 10024 for the hybrid).
const X25519MLKEM768: u16 = 0x11ec;
const X25519: u16 = 0x001d;
const SECP256R1: u16 = 0x0017;
const GROUPS: [u16; 3] = [X25519MLKEM768, X25519, SECP256R1];

/// Signature schemes (4.2.3): the ones a server may sign the handshake with, then RSA PKCS #1
/// v1.5, which is only for certificates.
const ECDSA_P256_SHA256: u16 = 0x0403;
const ECDSA_P384_SHA384: u16 = 0x0503;
const RSA_PSS_SHA256: u16 = 0x0804;
const RSA_PSS_SHA384: u16 = 0x0805;
const RSA_PSS_SHA512: u16 = 0x0806;
const ED25519: u16 = 0x0807;
const SCHEMES: [u16; 9] = [
    ECDSA_P256_SHA256,
    ECDSA_P384_SHA384,
    RSA_PSS_SHA256,
    RSA_PSS_SHA384,
    RSA_PSS_SHA512,
    ED25519,
    0x0401,
    0x0501,
    0x0601,
];

/// Extensions (4.2).
mod ext {
    pub const SERVER_NAME: u16 = 0;
    pub const SUPPORTED_GROUPS: u16 = 10;
    pub const SIGNATURE_ALGORITHMS: u16 = 13;
    pub const ALPN: u16 = 16;
    /// RFC 8449.
    pub const RECORD_SIZE_LIMIT: u16 = 28;
    pub const SUPPORTED_VERSIONS: u16 = 43;
    pub const COOKIE: u16 = 44;
    pub const KEY_SHARE: u16 = 51;
}

/// Handshake message types (4).
mod msg {
    pub const CLIENT_HELLO: u8 = 1;
    pub const SERVER_HELLO: u8 = 2;
    pub const NEW_SESSION_TICKET: u8 = 4;
    pub const ENCRYPTED_EXTENSIONS: u8 = 8;
    pub const CERTIFICATE: u8 = 11;
    pub const CERTIFICATE_REQUEST: u8 = 13;
    pub const CERTIFICATE_VERIFY: u8 = 15;
    pub const FINISHED: u8 = 20;
    pub const KEY_UPDATE: u8 = 24;
    pub const MESSAGE_HASH: u8 = 254;
}

/// The random value that marks a ServerHello as a HelloRetryRequest (4.1.3): SHA-256 of
/// "HelloRetryRequest".
const HRR_RANDOM: [u8; 32] = [
    0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91,
    0xc2, 0xa2, 0x11, 0x16, 0x7a, 0xbb, 0x8c, 0x5e, 0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
];

/// The most a handshake message may be (a chain of 8 certificates of 16 KiB, with room).
const MAX_HANDSHAKE: usize = 160 * 1024;
/// Records sent under one key before a key update is asked for (note 0039, section 4).
const KEY_UPDATE_AFTER: u64 = 1 << 24;
/// The most records in a row that bring the application nothing (tickets, key updates, empty
/// ones, ChangeCipherSpecs). Each costs the server little and us some work, so a stranger could
/// keep us busy with them for ever; no honest server sends so many.
const MAX_EMPTY_RECORDS: u32 = 32;
/// The most session tickets taken (and dropped: we don't resume). Servers send a few after the
/// handshake, how many being their administrator's choice, so they aren't counted with the above.
const MAX_TICKETS: u32 = 256;
/// The longest cookie a HelloRetryRequest may give us to send back. (RFC 8446 has no limit but
/// 64 KiB; this keeps our second ClientHello within one record.)
const MAX_COOKIE: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    ServerHello,
    EncryptedExtensions,
    Certificate,
    CertificateVerify,
    Finished,
    Connected,
    Closed,
}

/// One TLS 1.3 connection, from the client's side.
pub struct Client {
    config: Config,
    name: Name,
    state: State,
    suite: Option<Suite>,
    /// Every handshake message so far, for the transcript hash.
    transcript: Vec<u8>,
    random: [u8; 32],
    session_id: [u8; 32],
    x25519: Option<x25519::SecretKey>,
    mlkem: Option<ml_kem::DecapsulationKey>,
    p256: Option<p256::SecretKey>,
    /// The key shares we sent (public values), by group.
    shares: Vec<(u16, Vec<u8>)>,
    /// The suite a HelloRetryRequest chose (the ServerHello must choose it too).
    retried: Option<Suite>,
    ccs_sent: bool,
    certificate_requested: bool,
    /// The server asked for new keys from us too: a KeyUpdate goes before our next data.
    update_owed: bool,
    /// Records in a row that brought the application nothing.
    empty_records: u32,
    /// Session tickets so far.
    tickets: u32,
    leaf: Vec<u8>,
    alpn: Option<Vec<u8>>,
    /// The most data the server lets us put in a record.
    record_limit: usize,
    s_hs: Secret,
    c_hs: Secret,
    s_ap: Secret,
    c_ap: Secret,
    /// What [`Client::export`] draws from, once connected.
    exporter: Secret,
    read: Option<Protection>,
    write: Option<Protection>,
    incoming: Vec<u8>,
    handshake: Vec<u8>,
    outgoing: Vec<u8>,
    received: Vec<u8>,
    peer_closed: bool,
}

/// The name asked for, kept.
enum Name {
    Dns(String),
    Ip(Vec<u8>),
}

impl Client {
    /// Starts a connection to `host` (a DNS name, or an address as text), writing the
    /// ClientHello to be sent.
    pub fn new(mut config: Config, host: &str) -> Client {
        let name = match parse_ip(host) {
            Some(ip) => Name::Ip(ip),
            None => Name::Dns(String::from(host.strip_suffix('.').unwrap_or(host))),
        };
        let mut random = [0u8; 32];
        let mut session_id = [0u8; 32];
        let mut seeds = [0u8; 96];
        (config.random)(&mut random);
        (config.random)(&mut session_id);
        (config.random)(&mut seeds);
        // (Each part looked at where it is, not copied: one place to wipe.)
        let parts = seeds.as_chunks::<32>().0;
        let x = x25519::SecretKey::from_bytes(&parts[0]);
        let (ek, dk) = ml_kem::keygen(ml_kem::ML_KEM_768, &parts[1], &parts[2]);
        wipe(&mut seeds);
        let mut hybrid = ek;
        hybrid.extend_from_slice(&x.public_key());
        let shares = alloc::vec![(X25519MLKEM768, hybrid), (X25519, x.public_key().to_vec())];
        let mut c = Client {
            config,
            name,
            state: State::ServerHello,
            suite: None,
            transcript: Vec::new(),
            random,
            session_id,
            x25519: Some(x),
            mlkem: Some(dk),
            p256: None,
            shares,
            retried: None,
            ccs_sent: false,
            certificate_requested: false,
            update_owed: false,
            empty_records: 0,
            tickets: 0,
            leaf: Vec::new(),
            alpn: None,
            record_limit: MAX_PLAINTEXT,
            s_hs: Secret::zeros(0),
            c_hs: Secret::zeros(0),
            s_ap: Secret::zeros(0),
            c_ap: Secret::zeros(0),
            exporter: Secret::zeros(0),
            read: None,
            write: None,
            incoming: Vec::new(),
            handshake: Vec::new(),
            outgoing: Vec::new(),
            received: Vec::new(),
            peer_closed: false,
        };
        let hello = c.client_hello(None);
        c.transcript.extend_from_slice(&hello);
        record::plain(content::HANDSHAKE, &hello, true, &mut c.outgoing);
        c
    }

    /// The ClientHello, with (after a HelloRetryRequest) its cookie.
    fn client_hello(&self, cookie: Option<&[u8]>) -> Vec<u8> {
        let mut m = alloc::vec![msg::CLIENT_HELLO];
        with_length(&mut m, 3, |b| {
            put_u16(b, 0x0303);
            b.extend_from_slice(&self.random);
            with_length(b, 1, |s| s.extend_from_slice(&self.session_id));
            with_length(b, 2, |s| {
                let suites = if self.config.aes_first {
                    [Suite::Aes128GcmSha256, Suite::Aes256GcmSha384, Suite::ChaCha20Poly1305Sha256]
                } else {
                    [Suite::ChaCha20Poly1305Sha256, Suite::Aes128GcmSha256, Suite::Aes256GcmSha384]
                };
                for su in suites {
                    put_u16(s, su.code());
                }
            });
            b.extend_from_slice(&[1, 0]);
            with_length(b, 2, |e| {
                if let Name::Dns(host) = &self.name {
                    extension(e, ext::SERVER_NAME, |x| {
                        with_length(x, 2, |l| {
                            l.push(0);
                            with_length(l, 2, |n| n.extend_from_slice(host.as_bytes()));
                        });
                    });
                }
                extension(e, ext::SUPPORTED_GROUPS, |x| {
                    with_length(x, 2, |l| GROUPS.iter().for_each(|g| put_u16(l, *g)));
                });
                extension(e, ext::SIGNATURE_ALGORITHMS, |x| {
                    with_length(x, 2, |l| SCHEMES.iter().for_each(|s| put_u16(l, *s)));
                });
                if let Some(p) = self.config.alpn {
                    extension(e, ext::ALPN, |x| {
                        with_length(x, 2, |l| with_length(l, 1, |n| n.extend_from_slice(p)));
                    });
                }
                // The largest record we take (RFC 8449), content type included: TLS's own limit.
                // Saying so lets a server with less memory than that say its own.
                extension(e, ext::RECORD_SIZE_LIMIT, |x| put_u16(x, MAX_PLAINTEXT as u16 + 1));
                extension(e, ext::SUPPORTED_VERSIONS, |x| {
                    with_length(x, 1, |l| put_u16(l, 0x0304))
                });
                if let Some(cookie) = cookie {
                    extension(e, ext::COOKIE, |x| {
                        with_length(x, 2, |l| l.extend_from_slice(cookie))
                    });
                }
                extension(e, ext::KEY_SHARE, |x| {
                    with_length(x, 2, |l| {
                        for (g, k) in &self.shares {
                            put_u16(l, *g);
                            with_length(l, 2, |s| s.extend_from_slice(k));
                        }
                    });
                });
            });
        });
        m
    }

    /// Bytes to send to the server, if any.
    pub fn take_outgoing(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.outgoing)
    }

    /// Whether the handshake has finished and application data can flow.
    pub fn is_connected(&self) -> bool {
        self.state == State::Connected
    }

    /// Whether the server has said it is closing (close_notify): nothing more will arrive
    /// after what [`Client::read`] still has.
    pub fn peer_closed(&self) -> bool {
        self.peer_closed
    }

    /// The application protocol the server chose (ALPN), if it chose one.
    pub fn alpn(&self) -> Option<&[u8]> {
        self.alpn.as_deref()
    }

    /// The suite agreed, once the ServerHello has arrived.
    pub fn suite(&self) -> Option<Suite> {
        self.suite
    }

    /// Takes bytes from the server. An error ends the connection; the alert for it, if one is
    /// owed, is left in [`Client::take_outgoing`]. Whatever comes after the server's
    /// close_notify is ignored: it isn't the server's (RFC 8446, 6.1).
    pub fn receive(&mut self, data: &[u8]) -> Result<(), Error> {
        if self.state == State::Closed {
            return Err(Error::Closed);
        }
        if self.peer_closed {
            return Ok(());
        }
        self.incoming.extend_from_slice(data);
        let r = self.records();
        if let Err(e) = r {
            // The alert owed for our side's refusal (none when the server sent one, or the
            // connection was already closed).
            let owed = match e {
                Error::Protocol(a) => Some(a),
                Error::Version => Some(alert::PROTOCOL_VERSION),
                Error::Certificate(pe) => Some(certificate_alert(pe)),
                Error::ClockNotSet => Some(alert::CERTIFICATE_UNKNOWN),
                Error::PeerAlert(_) | Error::Closed => None,
            };
            if let Some(a) = owed {
                self.send_alert(a);
            }
            self.forget();
        }
        r
    }

    /// Ends the connection and forgets its keys, so that nothing more can be read, written or
    /// drawn from it (RFC 8446, 6). What had already arrived can still be read.
    fn forget(&mut self) {
        self.state = State::Closed;
        (self.read, self.write) = (None, None);
        (self.x25519, self.mlkem, self.p256) = (None, None, None);
        for s in
            [&mut self.s_hs, &mut self.c_hs, &mut self.s_ap, &mut self.c_ap, &mut self.exporter]
        {
            *s = Secret::zeros(0);
        }
    }

    /// Handles every complete record that has arrived.
    fn records(&mut self) -> Result<(), Error> {
        let mut at = 0;
        let result = loop {
            let rest = &self.incoming[at..];
            if rest.len() < 5 {
                break Ok(());
            }
            let len = usize::from(u16::from_be_bytes([rest[3], rest[4]]));
            if len > MAX_CIPHERTEXT {
                break Err(Error::Protocol(alert::RECORD_OVERFLOW));
            }
            if rest.len() < 5 + len {
                break Ok(());
            }
            let header: [u8; 5] = [rest[0], rest[1], rest[2], rest[3], rest[4]];
            let mut body = rest[5..5 + len].to_vec();
            at += 5 + len;
            if let Err(e) = self.record(&header, &mut body) {
                break Err(e);
            }
            if self.peer_closed {
                at = self.incoming.len();
                break Ok(());
            }
        };
        self.incoming.drain(..at);
        result
    }

    /// One record.
    fn record(&mut self, header: &[u8; 5], body: &mut [u8]) -> Result<(), Error> {
        let kind = header[0];
        // The compatibility ChangeCipherSpec (appendix D.4): one byte, 0x01, at any time during
        // the handshake; ignored.
        if kind == content::CHANGE_CIPHER_SPEC {
            if *body != [1] || self.state == State::Connected {
                return Err(Error::Protocol(alert::UNEXPECTED_MESSAGE));
            }
            return self.empty_record();
        }
        let (inner, len) = match &mut self.read {
            None => {
                if kind == content::ALERT {
                    return self.alert(body);
                }
                if kind != content::HANDSHAKE || body.is_empty() {
                    return Err(Error::Protocol(alert::UNEXPECTED_MESSAGE));
                }
                if body.len() > MAX_PLAINTEXT {
                    return Err(Error::Protocol(alert::RECORD_OVERFLOW));
                }
                (kind, body.len())
            }
            Some(p) => {
                if kind != content::APPLICATION_DATA {
                    return Err(Error::Protocol(alert::UNEXPECTED_MESSAGE));
                }
                p.open(header, body).map_err(Error::Protocol)?
            }
        };
        let data = &body[..len];
        // Nothing may come between the pieces of a handshake message (section 5.1).
        if inner != content::HANDSHAKE && !self.handshake.is_empty() {
            return Err(Error::Protocol(alert::UNEXPECTED_MESSAGE));
        }
        match inner {
            content::HANDSHAKE => {
                if self.state == State::Connected {
                    self.empty_record()?;
                }
                if data.is_empty() {
                    return Err(Error::Protocol(alert::UNEXPECTED_MESSAGE));
                }
                self.handshake.extend_from_slice(data);
                self.messages()
            }
            content::ALERT => self.alert(data),
            content::APPLICATION_DATA if self.state == State::Connected => {
                if data.is_empty() {
                    return self.empty_record();
                }
                self.empty_records = 0;
                self.received.extend_from_slice(data);
                Ok(())
            }
            _ => Err(Error::Protocol(alert::UNEXPECTED_MESSAGE)),
        }
    }

    /// Counts a record that brought the application nothing.
    fn empty_record(&mut self) -> Result<(), Error> {
        self.empty_records += 1;
        if self.empty_records > MAX_EMPTY_RECORDS {
            return Err(Error::Protocol(alert::UNEXPECTED_MESSAGE));
        }
        Ok(())
    }

    /// An alert from the server. Until the handshake is done, "closing" is a failure like any
    /// other: the first alerts travel in the clear, where anyone can write one, and an
    /// application must never be told that a server whose certificate was checked had nothing to
    /// say, on a stranger's word.
    fn alert(&mut self, data: &[u8]) -> Result<(), Error> {
        let [_level, description] = data else {
            return Err(Error::Protocol(alert::DECODE_ERROR));
        };
        match *description {
            alert::CLOSE_NOTIFY if self.state == State::Connected => {
                self.peer_closed = true;
                return Ok(());
            }
            alert::CLOSE_NOTIFY => return Err(Error::Closed),
            // Said before a close_notify, which is what counts.
            alert::USER_CANCELED if self.state == State::Connected => return self.empty_record(),
            _ => {}
        }
        Err(Error::PeerAlert(*description))
    }

    /// Handles every complete handshake message buffered.
    fn messages(&mut self) -> Result<(), Error> {
        loop {
            if self.handshake.len() < 4 {
                return Ok(());
            }
            let len = (self.handshake[1] as usize) << 16
                | (self.handshake[2] as usize) << 8
                | self.handshake[3] as usize;
            if len > MAX_HANDSHAKE {
                return Err(Error::Protocol(alert::ILLEGAL_PARAMETER));
            }
            if self.handshake.len() < 4 + len {
                return Ok(());
            }
            let whole: Vec<u8> = self.handshake.drain(..4 + len).collect();
            let keys_before = self.read.as_ref().map(Protection::count).is_some();
            let state_before = self.state;
            self.message(whole[0], &whole)?;
            // A message that changes the keys must end its record (section 5.1).
            let changed = whole[0] == msg::KEY_UPDATE
                || self.state != state_before
                    && matches!(self.state, State::EncryptedExtensions | State::Connected);
            if (changed || !keys_before && self.read.is_some()) && !self.handshake.is_empty() {
                return Err(Error::Protocol(alert::UNEXPECTED_MESSAGE));
            }
        }
    }

    /// One handshake message (`whole` includes its type and length).
    fn message(&mut self, kind: u8, whole: &[u8]) -> Result<(), Error> {
        let body = &whole[4..];
        match (self.state, kind) {
            (State::ServerHello, msg::SERVER_HELLO) => self.server_hello(body, whole),
            (State::EncryptedExtensions, msg::ENCRYPTED_EXTENSIONS) => {
                self.encrypted_extensions(body)?;
                self.transcript.extend_from_slice(whole);
                self.state = State::Certificate;
                Ok(())
            }
            (State::Certificate, msg::CERTIFICATE_REQUEST) if !self.certificate_requested => {
                certificate_request(body)?;
                self.certificate_requested = true;
                self.transcript.extend_from_slice(whole);
                Ok(())
            }
            (State::Certificate, msg::CERTIFICATE) => {
                self.certificate(body)?;
                self.transcript.extend_from_slice(whole);
                self.state = State::CertificateVerify;
                Ok(())
            }
            (State::CertificateVerify, msg::CERTIFICATE_VERIFY) => {
                self.certificate_verify(body)?;
                self.transcript.extend_from_slice(whole);
                self.state = State::Finished;
                Ok(())
            }
            (State::Finished, msg::FINISHED) => self.finished(body, whole),
            (State::Connected, msg::NEW_SESSION_TICKET) => {
                self.tickets += 1;
                self.empty_records = self.empty_records.saturating_sub(1);
                if self.tickets > MAX_TICKETS {
                    return Err(Error::Protocol(alert::UNEXPECTED_MESSAGE));
                }
                Ok(())
            }
            (State::Connected, msg::KEY_UPDATE) => self.key_update(body),
            _ => Err(Error::Protocol(alert::UNEXPECTED_MESSAGE)),
        }
    }

    fn hash(&self) -> Vec<u8> {
        match self.suite.map_or(32, Suite::hash_len) {
            32 => Sha256::digest(&self.transcript).to_vec(),
            _ => Sha384::digest(&self.transcript).to_vec(),
        }
    }

    /// ServerHello, or a HelloRetryRequest (4.1.3, 4.1.4).
    fn server_hello(&mut self, body: &[u8], whole: &[u8]) -> Result<(), Error> {
        let illegal = Error::Protocol(alert::ILLEGAL_PARAMETER);
        let mut r = Reader::new(body);
        let version = r.u16().map_err(decode)?;
        let random = r.bytes(32).map_err(decode)?;
        let session = r.vec8().map_err(decode)?;
        let suite_code = r.u16().map_err(decode)?;
        let compression = r.u8().map_err(decode)?;
        let exts = r.vec16().map_err(decode)?;
        r.finish().map_err(decode)?;
        let hrr = random == HRR_RANDOM;
        let mut versions = None;
        let mut share: Option<(u16, &[u8])> = None;
        let mut cookie = None;
        let mut seen = Vec::new();
        let mut e = Reader::new(exts);
        while !e.is_empty() {
            let t = e.u16().map_err(decode)?;
            let v = e.vec16().map_err(decode)?;
            if seen.contains(&t) {
                return Err(Error::Protocol(alert::ILLEGAL_PARAMETER));
            }
            seen.push(t);
            let mut x = Reader::new(v);
            match t {
                ext::SUPPORTED_VERSIONS => versions = Some(x.u16().map_err(decode)?),
                ext::KEY_SHARE if hrr => share = Some((x.u16().map_err(decode)?, &[][..])),
                ext::KEY_SHARE => {
                    share = Some((x.u16().map_err(decode)?, x.vec16().map_err(decode)?))
                }
                ext::COOKIE if hrr => {
                    let c = x.vec16().map_err(decode)?;
                    if c.is_empty() {
                        return Err(Error::Protocol(alert::DECODE_ERROR));
                    }
                    if c.len() > MAX_COOKIE {
                        return Err(illegal);
                    }
                    cookie = Some(c.to_vec());
                }
                _ => return Err(Error::Protocol(alert::UNSUPPORTED_EXTENSION)),
            }
            x.finish().map_err(decode)?;
        }
        if versions != Some(0x0304) {
            return Err(if versions.is_none() {
                Error::Version
            } else {
                Error::Protocol(alert::ILLEGAL_PARAMETER)
            });
        }
        let suite =
            Suite::from_code(suite_code).ok_or(Error::Protocol(alert::ILLEGAL_PARAMETER))?;
        if version != 0x0303 || session != self.session_id || compression != 0 {
            return Err(Error::Protocol(alert::ILLEGAL_PARAMETER));
        }
        if self.retried.is_some_and(|s| s != suite) {
            return Err(Error::Protocol(alert::ILLEGAL_PARAMETER));
        }
        if hrr {
            return self.hello_retry(suite, share.map(|(group, _)| group), cookie, whole);
        }
        let (group, key) = share.ok_or(Error::Protocol(alert::MISSING_EXTENSION))?;
        if !self.shares.iter().any(|(g, _)| *g == group) {
            return Err(illegal);
        }
        let shared = self.agree(group, key)?;
        self.suite = Some(suite);
        self.transcript.extend_from_slice(whole);
        let hs = keys::handshake_secret(suite, &shared);
        let h = self.hash();
        self.c_hs = keys::derive_secret(suite, &hs, b"c hs traffic", &h);
        self.s_hs = keys::derive_secret(suite, &hs, b"s hs traffic", &h);
        self.read = Some(protection(suite, &self.s_hs)?);
        self.write = Some(protection(suite, &self.c_hs)?);
        // The master secret is drawn after the server's Finished; the handshake secret is kept
        // as the client's handshake secret's parent only until then.
        self.c_ap = hs;
        self.x25519 = None;
        self.mlkem = None;
        self.p256 = None;
        self.shares = Vec::new();
        self.state = State::EncryptedExtensions;
        Ok(())
    }

    /// The shared secret for the server's key share.
    fn agree(&mut self, group: u16, key: &[u8]) -> Result<Secret, Error> {
        let bad = Error::Protocol(alert::ILLEGAL_PARAMETER);
        match group {
            X25519MLKEM768 => {
                let p = ml_kem::ML_KEM_768;
                if key.len() != p.ct_len() + 32 {
                    return Err(bad);
                }
                let (ct, x) = key.split_at(p.ct_len());
                let ss = self.mlkem.as_ref().and_then(|d| d.decapsulate(ct)).ok_or(bad)?;
                let x: [u8; 32] = x.try_into().map_err(|_| bad)?;
                let xs = self.x25519.as_ref().and_then(|k| k.agree(&x)).ok_or(bad)?;
                let mut out = Secret::zeros(64);
                out[..32].copy_from_slice(&ss);
                out[32..].copy_from_slice(&xs);
                Ok(out)
            }
            X25519 => {
                let x: [u8; 32] = key.try_into().map_err(|_| bad)?;
                self.x25519.as_ref().and_then(|k| k.agree(&x)).ok_or(bad)
            }
            SECP256R1 => self.p256.as_ref().and_then(|k| k.agree(key)).ok_or(bad),
            _ => Err(bad),
        }
    }

    /// A HelloRetryRequest: the server wants a share for `group`, or only its cookie back.
    /// Allowed once (4.1.4).
    fn hello_retry(
        &mut self,
        suite: Suite,
        group: Option<u16>,
        cookie: Option<Vec<u8>>,
        whole: &[u8],
    ) -> Result<(), Error> {
        if self.retried.is_some() {
            return Err(Error::Protocol(alert::UNEXPECTED_MESSAGE));
        }
        // It must ask for something new: a cookie, or a group we have and sent no share for.
        let shared = |g| self.shares.iter().any(|(s, _)| *s == g);
        if group.map_or(cookie.is_none(), |g| !GROUPS.contains(&g) || shared(g)) {
            return Err(Error::Protocol(alert::ILLEGAL_PARAMETER));
        }
        self.retried = Some(suite);
        self.suite = Some(suite);
        // The transcript's first ClientHello becomes a "message hash" of it (4.4.1).
        let ch1 = core::mem::take(&mut self.transcript);
        let digest = match suite.hash_len() {
            32 => Sha256::digest(&ch1).to_vec(),
            _ => Sha384::digest(&ch1).to_vec(),
        };
        self.transcript.extend_from_slice(&[msg::MESSAGE_HASH, 0, 0, digest.len() as u8]);
        self.transcript.extend_from_slice(&digest);
        self.transcript.extend_from_slice(whole);
        // Only P-256 can be asked for: we sent shares for the other two.
        if let Some(group) = group {
            // Bytes that aren't a key come once in 2^32 tries, so eight times running means
            // that the random numbers aren't.
            let mut d = Secret::zeros(32);
            let key = (0..8).find_map(|_| {
                (self.config.random)(&mut d);
                p256::SecretKey::from_bytes(d.first_chunk()?)
            });
            let key = key.ok_or(Error::Protocol(alert::INTERNAL_ERROR))?;
            self.shares = alloc::vec![(group, key.public_key().to_vec())];
            self.p256 = Some(key);
        }
        let hello = self.client_hello(cookie.as_deref());
        self.transcript.extend_from_slice(&hello);
        self.send_ccs();
        record::plain(content::HANDSHAKE, &hello, false, &mut self.outgoing);
        Ok(())
    }

    /// EncryptedExtensions (4.3.1): only extensions we offered.
    fn encrypted_extensions(&mut self, body: &[u8]) -> Result<(), Error> {
        let mut r = Reader::new(body);
        let exts = r.vec16().map_err(decode)?;
        r.finish().map_err(decode)?;
        let mut e = Reader::new(exts);
        let mut seen = Vec::new();
        while !e.is_empty() {
            let t = e.u16().map_err(decode)?;
            let v = e.vec16().map_err(decode)?;
            if seen.contains(&t) {
                return Err(Error::Protocol(alert::ILLEGAL_PARAMETER));
            }
            seen.push(t);
            match t {
                // The server acknowledges our server name with an empty one.
                ext::SERVER_NAME if v.is_empty() && matches!(self.name, Name::Dns(_)) => {}
                // What it would rather have next time: a list of groups, which we don't use.
                ext::SUPPORTED_GROUPS => {
                    let mut x = Reader::new(v);
                    let list = x.vec16().map_err(decode)?;
                    x.finish().map_err(decode)?;
                    if list.is_empty() || list.len() % 2 != 0 {
                        return Err(Error::Protocol(alert::DECODE_ERROR));
                    }
                }
                ext::RECORD_SIZE_LIMIT => {
                    let mut x = Reader::new(v);
                    let limit = usize::from(x.u16().map_err(decode)?);
                    x.finish().map_err(decode)?;
                    // 64 is the least allowed. The limit counts the content type's byte, which
                    // isn't data; our handshake messages are all smaller than any limit.
                    if limit < 64 {
                        return Err(Error::Protocol(alert::ILLEGAL_PARAMETER));
                    }
                    self.record_limit = (limit - 1).min(MAX_PLAINTEXT);
                }
                ext::ALPN if self.config.alpn.is_some() => {
                    let mut x = Reader::new(v);
                    let mut list = Reader::new(x.vec16().map_err(decode)?);
                    let chosen = list.vec8().map_err(decode)?;
                    list.finish().map_err(decode)?;
                    x.finish().map_err(decode)?;
                    if Some(chosen) != self.config.alpn {
                        return Err(Error::Protocol(alert::NO_APPLICATION_PROTOCOL));
                    }
                    self.alpn = Some(chosen.to_vec());
                }
                _ => return Err(Error::Protocol(alert::UNSUPPORTED_EXTENSION)),
            }
        }
        Ok(())
    }

    /// Certificate (4.4.2): the chain, checked by the verifier.
    fn certificate(&mut self, body: &[u8]) -> Result<(), Error> {
        let mut r = Reader::new(body);
        if !r.vec8().map_err(decode)?.is_empty() {
            return Err(Error::Protocol(alert::ILLEGAL_PARAMETER));
        }
        let mut list = Reader::new(r.vec24().map_err(decode)?);
        r.finish().map_err(decode)?;
        let mut chain: Vec<&[u8]> = Vec::new();
        while !list.is_empty() {
            let der = list.vec24().map_err(decode)?;
            // We asked for no per-certificate extensions (OCSP, timestamps).
            if !list.vec16().map_err(decode)?.is_empty() {
                return Err(Error::Protocol(alert::UNSUPPORTED_EXTENSION));
            }
            if chain.len() == path::MAX_CHAIN {
                return Err(Error::Protocol(alert::BAD_CERTIFICATE));
            }
            chain.push(der);
        }
        if chain.is_empty() {
            return Err(Error::Protocol(alert::DECODE_ERROR));
        }
        let name = match &self.name {
            Name::Dns(h) => ServerName::Dns(h),
            Name::Ip(a) => ServerName::Ip(a),
        };
        match self.config.verifier.verify(&chain, name) {
            Ok(()) => {}
            Err(path::Error::ClockNotSet) => return Err(Error::ClockNotSet),
            Err(e) => return Err(Error::Certificate(e)),
        }
        self.leaf = chain[0].to_vec();
        Ok(())
    }

    /// CertificateVerify (4.4.3): the server's signature over the handshake so far, by the
    /// certificate's key.
    fn certificate_verify(&mut self, body: &[u8]) -> Result<(), Error> {
        let mut r = Reader::new(body);
        let scheme = r.u16().map_err(decode)?;
        let signature = r.vec16().map_err(decode)?;
        r.finish().map_err(decode)?;
        let mut signed = alloc::vec![0x20u8; 64];
        signed.extend_from_slice(b"TLS 1.3, server CertificateVerify\0");
        signed.extend_from_slice(&self.hash());
        let leaf =
            Certificate::parse(&self.leaf).map_err(|_| Error::Protocol(alert::BAD_CERTIFICATE))?;
        let ok = match (scheme, leaf.key) {
            (ECDSA_P256_SHA256, PublicKey::P256(point)) => ecdsa(signature, 32)
                .is_some_and(|(r, s)| p256::verify(point, &Sha256::digest(&signed), &r, &s)),
            (ECDSA_P384_SHA384, PublicKey::P384(point)) => ecdsa(signature, 48)
                .is_some_and(|(r, s)| p384::verify(point, &Sha384::digest(&signed), &r, &s)),
            (RSA_PSS_SHA256 | RSA_PSS_SHA384 | RSA_PSS_SHA512, PublicKey::Rsa { n, e }) => {
                let Some(k) = rsa::PublicKey::new(n, e) else {
                    return Err(Error::Protocol(alert::BAD_CERTIFICATE));
                };
                match scheme {
                    RSA_PSS_SHA256 => {
                        k.verify_pss(rsa::HashKind::Sha256, &Sha256::digest(&signed), signature)
                    }
                    RSA_PSS_SHA384 => {
                        k.verify_pss(rsa::HashKind::Sha384, &Sha384::digest(&signed), signature)
                    }
                    _ => k.verify_pss(
                        rsa::HashKind::Sha512,
                        &pbr_crypto::sha2::Sha512::digest(&signed),
                        signature,
                    ),
                }
            }
            (ED25519, PublicKey::Ed25519(k)) => {
                match (<&[u8; 32]>::try_from(k), <&[u8; 64]>::try_from(signature)) {
                    (Ok(k), Ok(s)) => pbr_crypto::ed25519::verify(k, &signed, s),
                    _ => false,
                }
            }
            // A scheme we didn't offer for this (PKCS #1 v1.5), or one not matching the key.
            _ => return Err(Error::Protocol(alert::ILLEGAL_PARAMETER)),
        };
        if !ok {
            return Err(Error::Protocol(alert::DECRYPT_ERROR));
        }
        Ok(())
    }

    /// The server's Finished (4.4.4); then ours, and the application keys.
    fn finished(&mut self, body: &[u8], whole: &[u8]) -> Result<(), Error> {
        let suite = self.suite.ok_or(Error::Protocol(alert::INTERNAL_ERROR))?;
        let want = keys::finished(suite, &self.s_hs, &self.hash());
        if !pbr_crypto::poly1305::equal(&want, body) {
            return Err(Error::Protocol(alert::DECRYPT_ERROR));
        }
        self.transcript.extend_from_slice(whole);
        let through_finished = self.hash();
        // (`c_ap` has held the handshake secret since the ServerHello.)
        let master = keys::master_secret(suite, &self.c_ap);
        self.c_ap = keys::derive_secret(suite, &master, b"c ap traffic", &through_finished);
        self.s_ap = keys::derive_secret(suite, &master, b"s ap traffic", &through_finished);
        self.exporter = keys::derive_secret(suite, &master, b"exp master", &through_finished);
        self.read = Some(protection(suite, &self.s_ap)?);
        self.send_ccs();
        // An empty Certificate if the server asked for one: we have none to give.
        if self.certificate_requested {
            let mut m = alloc::vec![msg::CERTIFICATE];
            with_length(&mut m, 3, |b| {
                b.push(0);
                put_u24(b, 0);
            });
            self.transcript.extend_from_slice(&m);
            self.send_handshake(&m);
        }
        let verify = keys::finished(suite, &self.c_hs, &self.hash());
        let mut m = alloc::vec![msg::FINISHED];
        with_length(&mut m, 3, |b| b.extend_from_slice(&verify));
        self.send_handshake(&m);
        self.write = Some(protection(suite, &self.c_ap)?);
        self.c_hs = Secret::zeros(0);
        self.s_hs = Secret::zeros(0);
        self.transcript = Vec::new();
        self.state = State::Connected;
        Ok(())
    }

    /// KeyUpdate (4.6.3): new keys for what the server sends; and if it asks, for ours too, once
    /// we next have something to say (so however often it asks, a silent client answers once).
    fn key_update(&mut self, body: &[u8]) -> Result<(), Error> {
        let requested = match body {
            [0] => false,
            [1] => true,
            _ => return Err(Error::Protocol(alert::ILLEGAL_PARAMETER)),
        };
        let suite = self.suite.ok_or(Error::Protocol(alert::INTERNAL_ERROR))?;
        self.s_ap = keys::next_secret(suite, &self.s_ap);
        self.read = Some(protection(suite, &self.s_ap)?);
        self.update_owed |= requested;
        Ok(())
    }

    /// Sends a KeyUpdate and moves our sending to the next key.
    fn update_our_keys(&mut self, ask: bool) -> Result<(), Error> {
        let suite = self.suite.ok_or(Error::Protocol(alert::INTERNAL_ERROR))?;
        self.update_owed = false;
        self.send_handshake(&[msg::KEY_UPDATE, 0, 0, 1, u8::from(ask)]);
        self.c_ap = keys::next_secret(suite, &self.c_ap);
        self.write = Some(protection(suite, &self.c_ap)?);
        Ok(())
    }

    fn send_handshake(&mut self, m: &[u8]) {
        if let Some(w) = &mut self.write {
            w.seal(content::HANDSHAKE, m, &mut self.outgoing);
        }
    }

    /// The compatibility ChangeCipherSpec (appendix D.4), sent once.
    fn send_ccs(&mut self) {
        if !self.ccs_sent {
            self.ccs_sent = true;
            record::plain(content::CHANGE_CIPHER_SPEC, &[1], false, &mut self.outgoing);
        }
    }

    fn send_alert(&mut self, description: u8) {
        let level = if description == alert::CLOSE_NOTIFY { 1 } else { 2 };
        match &mut self.write {
            Some(w) => w.seal(content::ALERT, &[level, description], &mut self.outgoing),
            None => record::plain(content::ALERT, &[level, description], false, &mut self.outgoing),
        }
    }

    /// Sends application data (once connected).
    pub fn write(&mut self, data: &[u8]) -> Result<(), Error> {
        if self.state != State::Connected {
            return Err(Error::Closed);
        }
        for chunk in data.chunks(self.record_limit) {
            // (An answer never asks in its turn, even if ours is due as well: 4.6.3.)
            if self.update_owed {
                self.update_our_keys(false)?;
            } else if self.write.as_ref().is_some_and(|w| w.count() >= KEY_UPDATE_AFTER) {
                self.update_our_keys(true)?;
            }
            if let Some(w) = &mut self.write {
                w.seal(content::APPLICATION_DATA, chunk, &mut self.outgoing);
            }
        }
        Ok(())
    }

    /// Takes up to `out.len()` bytes of application data that arrived. 0 when none is waiting.
    pub fn read(&mut self, out: &mut [u8]) -> usize {
        let n = out.len().min(self.received.len());
        out[..n].copy_from_slice(&self.received[..n]);
        self.received.drain(..n);
        n
    }

    /// `len` secret bytes (at most 32) that only this connection's two ends can work out, for
    /// another protocol to use as keys (RFC 8446, section 7.5; NTS makes its keys so). `label`
    /// and `context` say what for: different ones give unrelated bytes. `None` until
    /// connected, and once closed.
    pub fn export(&self, label: &[u8], context: &[u8], len: usize) -> Option<Secret> {
        if self.exporter.is_empty() || len > 32 {
            return None;
        }
        Some(keys::export(self.suite?, &self.exporter, label, context, len))
    }

    /// Says we are closing (close_notify); nothing more can be written.
    pub fn close(&mut self) {
        if self.state == State::Connected {
            self.send_alert(alert::CLOSE_NOTIFY);
        }
        self.forget();
    }
}

/// Checks a CertificateRequest (4.3.2), which we answer with no certificate: an empty context
/// (only requests after the handshake have one), and extensions, of which the signature
/// algorithms must be one. The others don't matter to us, as RFC 8446 says of any we don't know.
fn certificate_request(body: &[u8]) -> Result<(), Error> {
    let mut r = Reader::new(body);
    if !r.vec8().map_err(decode)?.is_empty() {
        return Err(Error::Protocol(alert::ILLEGAL_PARAMETER));
    }
    let mut e = Reader::new(r.vec16().map_err(decode)?);
    r.finish().map_err(decode)?;
    let mut seen = Vec::new();
    while !e.is_empty() {
        let t = e.u16().map_err(decode)?;
        e.vec16().map_err(decode)?;
        if seen.contains(&t) {
            return Err(Error::Protocol(alert::ILLEGAL_PARAMETER));
        }
        seen.push(t);
    }
    if !seen.contains(&ext::SIGNATURE_ALGORITHMS) {
        return Err(Error::Protocol(alert::MISSING_EXTENSION));
    }
    Ok(())
}

/// Appends an extension: its type, then what `f` writes after a two-byte length.
fn extension(out: &mut Vec<u8>, kind: u16, f: impl FnOnce(&mut Vec<u8>)) {
    put_u16(out, kind);
    with_length(out, 2, f);
}

fn decode(_: DecodeError) -> Error {
    Error::Protocol(alert::DECODE_ERROR)
}

fn protection(suite: Suite, secret: &[u8]) -> Result<Protection, Error> {
    let (key, iv) = keys::traffic_keys(suite, secret);
    Protection::new(suite, &key, &iv).ok_or(Error::Protocol(alert::INTERNAL_ERROR))
}

/// The alert for a certificate refused for `e` (RFC 8446, 6.2).
fn certificate_alert(e: path::Error) -> u8 {
    match e {
        path::Error::Expired | path::Error::NotYetValid => alert::CERTIFICATE_EXPIRED,
        path::Error::UnknownIssuer => alert::UNKNOWN_CA,
        path::Error::BadSignature | path::Error::NameMismatch | path::Error::Certificate(_) => {
            alert::BAD_CERTIFICATE
        }
        _ => alert::CERTIFICATE_UNKNOWN,
    }
}

/// An ECDSA signature (DER: SEQUENCE of r and s) as r and s of `len` bytes each.
fn ecdsa(sig: &[u8], len: usize) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut outer = pbr_x509::der::Reader::new(sig);
    let mut seq = outer.sequence().ok()?;
    let (r, s) = (seq.unsigned().ok()?, seq.unsigned().ok()?);
    seq.finish().ok()?;
    outer.finish().ok()?;
    if r.len() > len || s.len() > len {
        return None;
    }
    let pad = |v: &[u8]| {
        let mut out = alloc::vec![0u8; len - v.len()];
        out.extend_from_slice(v);
        out
    };
    Some((pad(r), pad(s)))
}

/// An IPv4 address ("192.168.77.1") or IPv6 address ("fd77::1", "[fd77::1]") as bytes.
fn parse_ip(host: &str) -> Option<Vec<u8>> {
    let h = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    if let Ok(a) = h.parse::<core::net::Ipv4Addr>() {
        return Some(a.octets().to_vec());
    }
    h.parse::<core::net::Ipv6Addr>().ok().map(|a| a.octets().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Anyone;

    impl Verifier for Anyone {
        fn verify(&self, _: &[&[u8]], _: ServerName<'_>) -> Result<(), path::Error> {
            Ok(())
        }
    }

    /// The record limit after EncryptedExtensions holding this record_size_limit extension.
    /// (OpenSSL doesn't have the extension, so its server can't check this one for us.)
    fn limit(extension: &[u8]) -> Result<usize, Error> {
        let random = Box::new(|out: &mut [u8]| out.fill(1));
        let config = Config { verifier: Box::new(Anyone), aes_first: true, alpn: None, random };
        let mut c = Client::new(config, "a.example");
        let mut body = Vec::new();
        with_length(&mut body, 2, |e| {
            super::extension(e, ext::RECORD_SIZE_LIMIT, |x| x.extend_from_slice(extension));
        });
        c.encrypted_extensions(&body).map(|()| c.record_limit)
    }

    #[test]
    fn the_servers_record_limit_is_kept() {
        assert_eq!(limit(&[0, 64]), Ok(63), "one byte is the content type's");
        assert_eq!(limit(&[0x10, 1]), Ok(4096));
        assert_eq!(limit(&[0xff, 0xff]), Ok(MAX_PLAINTEXT), "never more than TLS's own");
        assert_eq!(limit(&[0, 63]), Err(Error::Protocol(alert::ILLEGAL_PARAMETER)));
        for bad in [&[][..], &[1], &[1, 0, 0]] {
            assert!(limit(bad).is_err(), "{bad:?}");
        }
    }
}
