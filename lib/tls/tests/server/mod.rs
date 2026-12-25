// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! A malicious TLS 1.3 server for the tests. It has the crate's own key schedule and record
//! protection, so it can get as far into a handshake as an honest server and then send anything
//! at all: every message is built by a test, and put into records by a test.

#![allow(dead_code)] // each test file uses its own part

use pbr_crypto::ecc::p256;
use pbr_crypto::{ed25519, ml_kem, sha2, x25519};
use pbr_tls::client::{Client, Config, Verifier};
use pbr_tls::codec::{Reader, put_u16, with_length};
use pbr_tls::keys;
use pbr_tls::record::{Protection, content};
use pbr_tls::suite::Suite;
use pbr_x509::path::{Error as PathError, ServerName};

pub const HYBRID: u16 = 0x11ec;
pub const X25519: u16 = 0x001d;
pub const P256: u16 = 0x0017;
pub const HRR: [u8; 32] = [
    0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91,
    0xc2, 0xa2, 0x11, 0x16, 0x7a, 0xbb, 0x8c, 0x5e, 0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
];

/// Trusts every chain: certificates are `lib/x509`'s tests' business.
pub struct Anyone;

impl Verifier for Anyone {
    fn verify(&self, _: &[&[u8]], _: ServerName<'_>) -> Result<(), PathError> {
        Ok(())
    }
}

pub fn config() -> Config {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    Config {
        verifier: Box::new(Anyone),
        aes_first: true,
        alpn: Some(b"http/1.1"),
        random: Box::new(move |out: &mut [u8]| {
            for b in out.iter_mut() {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                *b = state as u8;
            }
        }),
    }
}

/// A handshake message: its type, its length, its body.
pub fn message(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut m = vec![kind];
    with_length(&mut m, 3, |b| b.extend_from_slice(body));
    m
}

/// A record in the clear, however long (up to what its header can say).
pub fn plain(kind: u8, data: &[u8]) -> Vec<u8> {
    let len = u16::try_from(data.len()).unwrap().to_be_bytes();
    [&[kind, 3, 3], &len[..], data].concat()
}

pub fn ccs() -> Vec<u8> {
    plain(content::CHANGE_CIPHER_SPEC, &[1])
}

/// An extension.
pub fn ext(kind: u16, data: &[u8]) -> Vec<u8> {
    let mut e = Vec::new();
    put_u16(&mut e, kind);
    with_length(&mut e, 2, |b| b.extend_from_slice(data));
    e
}

/// The fields of a ServerHello or HelloRetryRequest, for a test to spoil.
#[derive(Clone)]
pub struct Hello {
    pub version: u16,
    pub random: [u8; 32],
    pub session: Vec<u8>,
    pub suite: u16,
    pub compression: u8,
    pub exts: Vec<Vec<u8>>,
}

impl Hello {
    pub fn message(&self) -> Vec<u8> {
        let mut b = Vec::new();
        put_u16(&mut b, self.version);
        b.extend_from_slice(&self.random);
        with_length(&mut b, 1, |s| s.extend_from_slice(&self.session));
        put_u16(&mut b, self.suite);
        b.push(self.compression);
        with_length(&mut b, 2, |e| self.exts.iter().for_each(|x| e.extend_from_slice(x)));
        message(2, &b)
    }
}

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let mut out = vec![tag];
    match body.len() {
        n @ 0..=127 => out.push(n as u8),
        n @ 128..=255 => out.extend([0x81, n as u8]),
        n => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend(body);
    out
}

/// A certificate for `spki` (whose signature is nonsense: the verifier here trusts anyone).
pub fn certificate(spki: &[u8]) -> Vec<u8> {
    let algorithm = der(0x30, &[&[6, 3, 0x2b, 0x65, 0x70]]);
    let name = der(0x30, &[&der(0x31, &[&der(0x30, &[&[6, 3, 0x55, 4, 3], &der(0x0c, &[b"x"])])])]);
    let dates = der(0x30, &[&der(0x17, &[b"250101000000Z"]), &der(0x17, &[b"450101000000Z"])]);
    let version = der(0xa0, &[&[2, 1, 2]]);
    let tbs = der(0x30, &[&version, &[2, 1, 9], &algorithm, &name, &dates, &name, spki]);
    der(0x30, &[&tbs, &algorithm, &der(3, &[&[0], &[0x11; 64]])])
}

pub fn ed25519_spki(public: &[u8; 32]) -> Vec<u8> {
    der(0x30, &[&der(0x30, &[&[6, 3, 0x2b, 0x65, 0x70]]), &der(3, &[&[0], public])])
}

/// An EC key: `curve` is the curve's object identifier, whole.
pub fn ec_spki(curve: &[u8], point: &[u8]) -> Vec<u8> {
    let kind: &[u8] = &[6, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1];
    der(0x30, &[&der(0x30, &[kind, curve]), &der(3, &[&[0], point])])
}

pub fn rsa_spki(n: &[u8], e: &[u8]) -> Vec<u8> {
    let kind: &[u8] = &[6, 9, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 1];
    let key = der(0x30, &[&der(2, &[&[0], n]), &der(2, &[e])]);
    der(0x30, &[&der(0x30, &[kind, &[5, 0]]), &der(3, &[&[0], &key])])
}

/// The server's side of one connection.
pub struct Server {
    pub suite: Suite,
    pub group: u16,
    pub transcript: Vec<u8>,
    pub session: Vec<u8>,
    /// The client's key shares.
    pub shares: Vec<(u16, Vec<u8>)>,
    /// The ClientHello's extensions.
    pub exts: Vec<(u16, Vec<u8>)>,
    pub sign: ed25519::SecretKey,
    pub shared: Vec<u8>,
    pub s_hs: Vec<u8>,
    pub c_hs: Vec<u8>,
    pub s_ap: Vec<u8>,
    pub c_ap: Vec<u8>,
    /// What we send with, and what we read the client with.
    pub write: Option<Protection>,
    pub read: Option<Protection>,
}

impl Server {
    pub fn new(suite: Suite, group: u16) -> Server {
        Server {
            suite,
            group,
            transcript: Vec::new(),
            session: Vec::new(),
            shares: Vec::new(),
            exts: Vec::new(),
            sign: ed25519::SecretKey::from_seed(&[7; 32]),
            shared: Vec::new(),
            s_hs: Vec::new(),
            c_hs: Vec::new(),
            s_ap: Vec::new(),
            c_ap: Vec::new(),
            write: None,
            read: None,
        }
    }

    /// Reads the client's first record (or, after a retry, its next), a ClientHello.
    pub fn client_hello(&mut self, record: &[u8]) {
        let record = if record[0] == 20 { &record[6..] } else { record };
        assert_eq!(record[0], content::HANDSHAKE);
        let hello = &record[5..];
        self.transcript.extend_from_slice(hello);
        let mut r = Reader::new(&hello[4..]);
        r.bytes(34).unwrap();
        self.session = r.vec8().unwrap().to_vec();
        r.vec16().unwrap();
        r.vec8().unwrap();
        let mut e = Reader::new(r.vec16().unwrap());
        self.exts.clear();
        self.shares.clear();
        while !e.is_empty() {
            let (kind, v) = (e.u16().unwrap(), e.vec16().unwrap());
            self.exts.push((kind, v.to_vec()));
            if kind == 51 {
                let mut k = Reader::new(Reader::new(v).vec16().unwrap());
                while !k.is_empty() {
                    self.shares.push((k.u16().unwrap(), k.vec16().unwrap().to_vec()));
                }
            }
        }
    }

    /// An honest key share for the group, and the shared secret that goes with it.
    pub fn share(&mut self) -> Vec<u8> {
        let theirs = self.shares.iter().find(|(g, _)| *g == self.group).unwrap().1.clone();
        let x = x25519::SecretKey::from_bytes(&[0x42; 32]);
        match self.group {
            X25519 => {
                self.shared = x.agree(&theirs.try_into().unwrap()).unwrap().to_vec();
                x.public_key().to_vec()
            }
            HYBRID => {
                let (ek, xk) = theirs.split_at(1184);
                let (mut ct, ss) = ml_kem::encapsulate(ml_kem::ML_KEM_768, ek, &[9; 32]).unwrap();
                self.shared = ss.to_vec();
                self.shared.extend_from_slice(&x.agree(xk.try_into().unwrap()).unwrap());
                ct.extend(x.public_key());
                ct
            }
            _ => {
                let k = p256::SecretKey::from_bytes(&[5; 32]).unwrap();
                self.shared = k.agree(&theirs).unwrap().to_vec();
                k.public_key().to_vec()
            }
        }
    }

    pub fn key_share(&self, group: u16, share: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        put_u16(&mut v, group);
        with_length(&mut v, 2, |b| b.extend_from_slice(share));
        ext(51, &v)
    }

    /// An honest ServerHello.
    pub fn hello(&mut self) -> Hello {
        let share = self.share();
        Hello {
            version: 0x0303,
            random: [3; 32],
            session: self.session.clone(),
            suite: self.suite.code(),
            compression: 0,
            exts: vec![ext(43, &[3, 4]), self.key_share(self.group, &share)],
        }
    }

    /// An honest HelloRetryRequest asking for the group, with `cookie`.
    pub fn retry(&self, cookie: Option<&[u8]>) -> Hello {
        let mut exts = vec![ext(43, &[3, 4]), ext(51, &self.group.to_be_bytes())];
        if let Some(c) = cookie {
            let mut v = Vec::new();
            with_length(&mut v, 2, |b| b.extend_from_slice(c));
            exts.push(ext(44, &v));
        }
        Hello {
            version: 0x0303,
            random: HRR,
            session: self.session.clone(),
            suite: self.suite.code(),
            compression: 0,
            exts,
        }
    }

    /// Notes a HelloRetryRequest sent: the first ClientHello becomes its hash.
    pub fn retried(&mut self, message: &[u8]) {
        let digest = self.hash();
        self.transcript = vec![254, 0, 0, digest.len() as u8];
        self.transcript.extend(digest);
        self.transcript.extend_from_slice(message);
    }

    pub fn hash(&self) -> Vec<u8> {
        match self.suite.hash_len() {
            32 => sha2::Sha256::digest(&self.transcript).to_vec(),
            _ => sha2::Sha384::digest(&self.transcript).to_vec(),
        }
    }

    pub fn protection(&self, secret: &[u8]) -> Protection {
        let (k, iv) = keys::traffic_keys(self.suite, secret);
        Protection::new(self.suite, &k, &iv).unwrap()
    }

    /// Notes the ServerHello sent, and works out the handshake keys.
    pub fn said_hello(&mut self, message: &[u8]) {
        self.transcript.extend_from_slice(message);
        let hs = keys::handshake_secret(self.suite, &self.shared);
        let h = self.hash();
        self.s_hs = keys::derive_secret(self.suite, &hs, b"s hs traffic", &h).to_vec();
        self.c_hs = keys::derive_secret(self.suite, &hs, b"c hs traffic", &h).to_vec();
        self.write = Some(self.protection(&self.s_hs));
        self.read = Some(self.protection(&self.c_hs));
    }

    /// Notes a message as said, and gives it back.
    pub fn say(&mut self, message: Vec<u8>) -> Vec<u8> {
        self.transcript.extend_from_slice(&message);
        message
    }

    pub fn encrypted_extensions(&mut self, exts: &[Vec<u8>]) -> Vec<u8> {
        let mut b = Vec::new();
        with_length(&mut b, 2, |e| exts.iter().for_each(|x| e.extend_from_slice(x)));
        self.say(message(8, &b))
    }

    pub fn certificate(&mut self) -> Vec<u8> {
        let c = certificate(&ed25519_spki(&self.sign.public()));
        self.certificate_of(&[&c])
    }

    pub fn certificate_of(&mut self, chain: &[&[u8]]) -> Vec<u8> {
        let mut b = vec![0];
        with_length(&mut b, 3, |l| {
            for c in chain {
                with_length(l, 3, |x| x.extend_from_slice(c));
                put_u16(l, 0);
            }
        });
        self.say(message(11, &b))
    }

    /// A CertificateVerify over the transcript, for this context string.
    pub fn verify_with(&mut self, context: &[u8], scheme: u16) -> Vec<u8> {
        let mut signed = vec![0x20; 64];
        signed.extend_from_slice(context);
        signed.push(0);
        signed.extend(self.hash());
        let mut b = Vec::new();
        put_u16(&mut b, scheme);
        with_length(&mut b, 2, |s| s.extend_from_slice(&self.sign.sign(&signed)));
        self.say(message(15, &b))
    }

    pub fn verify(&mut self) -> Vec<u8> {
        self.verify_with(b"TLS 1.3, server CertificateVerify", 0x0807)
    }

    pub fn finished(&mut self) -> Vec<u8> {
        let mac = keys::finished(self.suite, &self.s_hs, &self.hash());
        self.say(message(20, &mac))
    }

    /// After our Finished: the application secrets. (`write` stays as it was until
    /// [`Server::switch`], so that a test can send late messages under the old keys.)
    pub fn application_keys(&mut self) {
        let master =
            keys::master_secret(self.suite, &keys::handshake_secret(self.suite, &self.shared));
        let h = self.hash();
        self.s_ap = keys::derive_secret(self.suite, &master, b"s ap traffic", &h).to_vec();
        self.c_ap = keys::derive_secret(self.suite, &master, b"c ap traffic", &h).to_vec();
    }

    pub fn switch(&mut self) {
        self.write = Some(self.protection(&self.s_ap));
        self.read = Some(self.protection(&self.c_ap));
    }

    /// The next sending key, after a KeyUpdate.
    pub fn update(&mut self) {
        self.s_ap = keys::next_secret(self.suite, &self.s_ap).to_vec();
        self.write = Some(self.protection(&self.s_ap));
    }

    /// An encrypted record.
    pub fn seal(&mut self, kind: u8, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        self.write.as_mut().unwrap().seal(kind, data, &mut out);
        out
    }

    /// An encrypted record whose inner plaintext is exactly `inner` (content, type, padding).
    pub fn seal_inner(&mut self, inner: &[u8]) -> Vec<u8> {
        let (last, rest) = inner.split_last().unwrap();
        self.seal(*last, rest)
    }

    pub fn seal_handshake(&mut self, data: &[u8]) -> Vec<u8> {
        self.seal(content::HANDSHAKE, data)
    }

    /// The whole honest flight after the ServerHello, one message a record.
    pub fn flight(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        for m in
            [self.encrypted_extensions(&[]), self.certificate(), self.verify(), self.finished()]
        {
            out.extend(self.seal_handshake(&m));
        }
        self.application_keys();
        self.switch();
        out
    }
}

/// A client and a server that has read its ClientHello.
pub fn begin(suite: Suite, group: u16) -> (Client, Server) {
    let mut c = Client::new(config(), "www.test.pbr");
    let mut s = Server::new(suite, group);
    s.client_hello(&c.take_outgoing());
    (c, s)
}

/// The same, once the ServerHello has been taken.
pub fn greeted() -> (Client, Server) {
    let (mut c, mut s) = begin(Suite::Aes128GcmSha256, X25519);
    let m = s.hello().message();
    c.receive(&plain(content::HANDSHAKE, &m)).unwrap();
    s.said_hello(&m);
    (c, s)
}

/// The same, once connected.
pub fn connected() -> (Client, Server) {
    let (mut c, mut s) = greeted();
    let flight = s.flight();
    c.receive(&flight).unwrap();
    assert!(c.is_connected());
    c.take_outgoing();
    (c, s)
}

/// Everything the client has for the application.
pub fn read_all(c: &mut Client) -> Vec<u8> {
    let mut all = Vec::new();
    let mut buf = [0; 1000];
    loop {
        match c.read(&mut buf) {
            0 => return all,
            n => all.extend_from_slice(&buf[..n]),
        }
    }
}
