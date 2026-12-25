// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! NTS, Network Time Security (RFC 8915): NTP whose answers can be proved to come from the
//! server that was asked.
//!
//! Plain NTP's answers are believed on sight, so anyone between us and the server can set our
//! clock, and a wrong clock makes expired certificates good again. NTS works in two steps:
//!
//! 1. **Key establishment** (NTS-KE): a TLS connection to the server, whose certificate proves
//!    who it is. The two ends agree on a cipher, draw two keys from the connection (one for each
//!    direction), and the server hands over eight **cookies**. A cookie is those same keys,
//!    encrypted with a key only the server knows: we can't read it, and the server needn't
//!    remember us. This module writes and reads the *records* of that conversation.
//! 2. **NTP as before**, over UDP, with *extension fields* after its 48 bytes: a random number
//!    the answer must repeat, one cookie, and an authenticator (AES-SIV over everything before
//!    it). Each answer carries a new cookie, encrypted, for the next question, so that no two
//!    questions can be tied together by someone watching us move between networks.
//!
//! [`Association`] is what step 1 gives and step 2 uses. Everything here is computation on
//! bytes; `crate::nts` talks to the servers.

use crate::{Discard, be16};
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use pbr_crypto::aes::AesSiv;

/// The TCP port of key establishment.
pub const KE_PORT: u16 = 4460;
/// What key establishment is called in TLS's protocol negotiation (ALPN).
pub const ALPN: &[u8] = b"ntske/1";
/// The label the keys are drawn from the TLS connection with (section 5.1).
pub const EXPORT_LABEL: &[u8] = b"EXPORTER-network-time-security";
/// The most a server's side of key establishment may be: eight cookies need about 1 KiB.
pub const MAX_AGREEMENT: usize = 16 * 1024;

/// The one protocol and the one cipher we ask for: NTP version 4, and AEAD_AES_SIV_CMAC_256,
/// which every NTS server must have (section 5.1).
const NTPV4: u16 = 0;
const AES_SIV_CMAC_256: u16 = 15;

/// The context the key for one direction is drawn with (section 5.1).
pub const fn export_context(server_to_client: bool) -> [u8; 5] {
    let [p1, p0] = NTPV4.to_be_bytes();
    let [a1, a0] = AES_SIV_CMAC_256.to_be_bytes();
    [p1, p0, a1, a0, server_to_client as u8]
}

/// Record types (section 4.1). The top bit of a record's type marks it *critical*: a receiver
/// that doesn't know it must give up rather than skip it.
mod record {
    pub const CRITICAL: u16 = 0x8000;
    pub const END: u16 = 0;
    pub const NEXT_PROTOCOL: u16 = 1;
    pub const ERROR: u16 = 2;
    pub const WARNING: u16 = 3;
    pub const AEAD: u16 = 4;
    pub const COOKIE: u16 = 5;
    pub const SERVER: u16 = 6;
    pub const PORT: u16 = 7;
}

/// Our side of key establishment: NTP version 4, AES-SIV-CMAC-256, and the end.
pub fn agreement_request() -> Vec<u8> {
    let mut out = Vec::new();
    let mut put = |kind: u16, body: &[u8]| {
        out.extend_from_slice(&(kind | record::CRITICAL).to_be_bytes());
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        out.extend_from_slice(body);
    };
    put(record::NEXT_PROTOCOL, &NTPV4.to_be_bytes());
    put(record::AEAD, &AES_SIV_CMAC_256.to_be_bytes());
    put(record::END, &[]);
    out
}

/// What a server agreed to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agreement {
    /// The cookies: at least one, at most [`COOKIES`].
    pub cookies: Vec<Vec<u8>>,
    /// The NTP server to ask, a name or an address as text, if it isn't the same machine.
    pub server: Option<String>,
    /// The UDP port to ask it on.
    pub port: u16,
}

/// Reads the server's side of key establishment from everything received so far. `Ok(None)`:
/// there is more to come.
pub fn parse_agreement(all: &[u8]) -> Result<Option<Agreement>, Discard> {
    let mut rest = all;
    let (mut protocol, mut aead, mut server, mut port) = (false, false, None, None);
    let mut cookies = Vec::new();
    loop {
        if rest.len() < 4 {
            break;
        }
        let (kind, len) = (be16(rest, 0), usize::from(be16(rest, 2)));
        let Some(body) = rest.get(4..4 + len) else { break };
        rest = &rest[4 + len..];
        match kind & !record::CRITICAL {
            record::END => {
                if !body.is_empty() || !protocol || !aead || cookies.is_empty() {
                    return Err(Discard::Malformed);
                }
                let port = port.unwrap_or(super::ntp::PORT);
                return Ok(Some(Agreement { cookies, server, port }));
            }
            // Exactly what we asked for, once: an empty list means "none of those", and
            // anything else is something we never offered.
            record::NEXT_PROTOCOL if !protocol && body == NTPV4.to_be_bytes() => protocol = true,
            record::AEAD if !aead && body == AES_SIV_CMAC_256.to_be_bytes() => aead = true,
            record::NEXT_PROTOCOL | record::AEAD | record::ERROR | record::WARNING => {
                return Err(Discard::Unsupported);
            }
            record::COOKIE => {
                if body.is_empty() || body.len() > MAX_COOKIE {
                    return Err(Discard::Malformed);
                }
                if cookies.len() < COOKIES {
                    cookies.push(body.to_vec());
                }
            }
            record::SERVER if server.is_none() => {
                // A name or an address in ASCII; what isn't one is refused when it's looked up.
                let text = core::str::from_utf8(body).map_err(|_| Discard::Malformed)?;
                if text.is_empty()
                    || text.len() > 253
                    || !text.bytes().all(|b| b.is_ascii_graphic())
                {
                    return Err(Discard::Malformed);
                }
                server = Some(String::from(text));
            }
            record::PORT if port.is_none() && body.len() == 2 && be16(body, 0) != 0 => {
                port = Some(be16(body, 0));
            }
            record::SERVER | record::PORT => return Err(Discard::Malformed),
            // Something newer than us: skipped, unless the server says it mustn't be.
            _ if kind & record::CRITICAL != 0 => return Err(Discard::Unsupported),
            _ => {}
        }
    }
    if all.len() > MAX_AGREEMENT { Err(Discard::Limit) } else { Ok(None) }
}

/// NTP extension fields' types (section 7.5).
mod field {
    pub const UNIQUE_ID: u16 = 0x0104;
    pub const COOKIE: u16 = 0x0204;
    pub const COOKIE_PLACEHOLDER: u16 = 0x0304;
    pub const AUTHENTICATOR: u16 = 0x0404;
}

/// How many cookies to keep (section 5.7: eight, so that several lost packets don't run us out).
pub const COOKIES: usize = 8;
/// The largest cookie taken. Servers' are about 100 bytes; a question must fit in one packet.
const MAX_COOKIE: usize = 512;
/// A question stays under this, so that it needs no fragments even over IPv6's smallest links
/// (1280 bytes, less the IP and UDP headers).
const MAX_QUESTION: usize = 1200;
/// The random number that ties an answer to its question.
pub const UNIQUE_ID_LEN: usize = 32;
/// The nonce we encrypt with: as long as a server may ask for, so no padding is needed (section
/// 5.6).
pub const NONCE_LEN: usize = 16;

/// Appends an extension field: its type, its whole length, and `body`, padded to four bytes.
fn put_field(out: &mut Vec<u8>, kind: u16, body: &[u8]) {
    let padded = body.len().next_multiple_of(4);
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&(4 + padded as u16).to_be_bytes());
    out.extend_from_slice(body);
    out.resize(out.len() + padded - body.len(), 0);
}

/// What an answer turned out to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Proved to be the server's: its 48 bytes may be believed.
    Genuine,
    /// "NTS NAK": the server can't read our cookie (it has changed its key since), and we must
    /// agree on new ones. Nothing proves who said so, so it is only a hint.
    Refused,
}

/// The keys and cookies shared with one server.
pub struct Association {
    /// Client to server, and server to client.
    ours: AesSiv,
    theirs: AesSiv,
    cookies: VecDeque<Vec<u8>>,
}

impl Association {
    /// From the two 32-byte keys drawn from the TLS connection and the server's first cookies.
    /// `None` if a key is of another length or there is no cookie.
    pub fn new(ours: &[u8], theirs: &[u8], cookies: Vec<Vec<u8>>) -> Option<Association> {
        if cookies.is_empty() {
            return None;
        }
        let (ours, theirs) = (AesSiv::new(ours)?, AesSiv::new(theirs)?);
        Some(Association { ours, theirs, cookies: cookies.into() })
    }

    /// How many questions can still be asked.
    pub fn cookies(&self) -> usize {
        self.cookies.len()
    }

    /// Appends a question with transmit timestamp `stamp`, spending a cookie; `id` and `nonce`
    /// must be new random numbers. `false`, and nothing written, if there is no cookie left.
    pub fn question(
        &mut self,
        out: &mut Vec<u8>,
        stamp: u64,
        id: &[u8; UNIQUE_ID_LEN],
        nonce: &[u8; NONCE_LEN],
    ) -> bool {
        let Some(cookie) = self.cookies.pop_front() else { return false };
        let start = out.len();
        super::ntp::write_request(out, stamp);
        put_field(out, field::UNIQUE_ID, id);
        put_field(out, field::COOKIE, &cookie);
        // The answer brings one new cookie, and another for each placeholder as long as a
        // cookie: enough to have eight again. (Being that long, a question is never shorter
        // than its answer, so nobody can use the server to flood someone else.)
        let blank = alloc::vec![0u8; cookie.len()];
        let authenticator = 4 + 4 + NONCE_LEN + 16;
        for _ in self.cookies.len() + 1..COOKIES {
            if out.len() - start + 8 + cookie.len() + authenticator > MAX_QUESTION {
                break;
            }
            put_field(out, field::COOKIE_PLACEHOLDER, &blank);
        }
        // Nothing of ours needs hiding, so what is encrypted is empty: only its tag is sent.
        let tag = self.ours.seal(&[&out[start..], nonce], &mut []);
        let mut body = Vec::with_capacity(4 + NONCE_LEN + tag.len());
        body.extend_from_slice(&(NONCE_LEN as u16).to_be_bytes());
        body.extend_from_slice(&(tag.len() as u16).to_be_bytes());
        body.extend_from_slice(nonce);
        body.extend_from_slice(&tag);
        put_field(out, field::AUTHENTICATOR, &body);
        true
    }

    /// Checks an answer to the question sent with `id`, keeping the new cookies in it. An answer
    /// that can't be proved genuine is refused, and changes nothing.
    pub fn open(&mut self, packet: &[u8], id: &[u8; UNIQUE_ID_LEN]) -> Result<Answer, Discard> {
        let header = packet.get(..super::ntp::LEN).ok_or(Discard::Short)?;
        let mut at = super::ntp::LEN;
        let mut ours = false;
        while at < packet.len() {
            let (kind, body, next) = take_field(packet, at)?;
            match kind {
                field::UNIQUE_ID => {
                    if ours || body != id {
                        return Err(Discard::NotForUs);
                    }
                    ours = true;
                }
                field::AUTHENTICATOR => {
                    if !ours {
                        return Err(Discard::Malformed);
                    }
                    self.authenticate(&packet[..at], body)?;
                    // (What follows the authenticator is proved by nothing, and ignored.)
                    return Ok(Answer::Genuine);
                }
                _ => {}
            }
            at = next;
        }
        // No authenticator: only "I can't read your cookie" may come without one.
        if ours && header[1] == 0 && &header[12..16] == b"NTSN" {
            Ok(Answer::Refused)
        } else {
            Err(Discard::Forbidden)
        }
    }

    /// Checks the authenticator `body` over `before`, all that comes before it, and takes the
    /// cookies encrypted inside.
    fn authenticate(&mut self, before: &[u8], body: &[u8]) -> Result<(), Discard> {
        if body.len() < 4 {
            return Err(Discard::Short);
        }
        let (nonce_len, sealed_len) = (usize::from(be16(body, 0)), usize::from(be16(body, 2)));
        let sealed_at = 4 + nonce_len.next_multiple_of(4);
        let nonce = body.get(4..4 + nonce_len).ok_or(Discard::Short)?;
        let sealed = body.get(sealed_at..sealed_at + sealed_len).ok_or(Discard::Short)?;
        let (tag, hidden) = sealed.split_first_chunk::<16>().ok_or(Discard::Short)?;
        if nonce.is_empty() {
            return Err(Discard::Malformed);
        }
        let mut fields = hidden.to_vec();
        if !self.theirs.open(&[before, nonce], &mut fields, tag) {
            return Err(Discard::Checksum);
        }
        // From here on the bytes are the server's own; it may still have made a mistake.
        let mut at = 0;
        while at < fields.len() {
            let (kind, cookie, next) = take_field(&fields, at)?;
            let room = self.cookies.len() < COOKIES;
            if kind == field::COOKIE && room && !cookie.is_empty() && cookie.len() <= MAX_COOKIE {
                self.cookies.push_back(cookie.to_vec());
            }
            at = next;
        }
        Ok(())
    }
}

/// The extension field at `at`: its type, its body, and where the next one starts.
fn take_field(b: &[u8], at: usize) -> Result<(u16, &[u8], usize), Discard> {
    if b.len() < at + 4 {
        return Err(Discard::Short);
    }
    let (kind, len) = (be16(b, at), usize::from(be16(b, at + 2)));
    if len < 4 || !len.is_multiple_of(4) {
        return Err(Discard::Malformed);
    }
    let body = b.get(at + 4..at + len).ok_or(Discard::Short)?;
    Ok((kind, body, at + len))
}

#[cfg(test)]
#[path = "nts_tests.rs"]
pub(crate) mod tests;
