// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! TLS's record layer (RFC 8446, section 5): everything travels in records of at most 16 KiB,
//! each with a five-byte header (content type, a legacy version, the length). Before the keys
//! are agreed, handshake records go in the clear; after, each record is encrypted with the
//! direction's current key, its real content type hidden inside, and a nonce made from the IV
//! and a count of records so far, so that no nonce is ever used twice with one key.

use crate::client::alert;
use crate::suite::{Aead, Suite};
use alloc::vec::Vec;

/// Content types (section 5.1).
pub mod content {
    /// ChangeCipherSpec: only the one-byte compatibility record of appendix D.4.
    pub const CHANGE_CIPHER_SPEC: u8 = 20;
    /// An alert.
    pub const ALERT: u8 = 21;
    /// Handshake messages.
    pub const HANDSHAKE: u8 = 22;
    /// Application data (and, on the wire, every encrypted record).
    pub const APPLICATION_DATA: u8 = 23;
}

/// The most plaintext a record may carry.
pub const MAX_PLAINTEXT: usize = 1 << 14;
/// The most an encrypted record's body may be (plaintext, content type, padding, tag).
pub const MAX_CIPHERTEXT: usize = MAX_PLAINTEXT + 256;

/// One direction's protection: the cipher, its IV, and how many records it has protected.
pub struct Protection {
    aead: Aead,
    iv: [u8; 12],
    seq: u64,
}

impl Drop for Protection {
    fn drop(&mut self) {
        pbr_crypto::wipe::wipe(&mut self.iv);
    }
}

impl Protection {
    /// From a suite's key and IV, if they are the right lengths.
    pub fn new(suite: Suite, key: &[u8], iv: &[u8]) -> Option<Protection> {
        let iv: [u8; 12] = iv.try_into().ok()?;
        Some(Protection { aead: Aead::new(suite, key)?, iv, seq: 0 })
    }

    /// How many records it has protected.
    pub fn count(&self) -> u64 {
        self.seq
    }

    /// The next record's nonce: the IV with the count XORed into its last 8 bytes (section
    /// 5.3).
    fn nonce(&self) -> [u8; 12] {
        let mut n = self.iv;
        for (b, s) in n[4..].iter_mut().zip(self.seq.to_be_bytes()) {
            *b ^= s;
        }
        n
    }

    /// One encrypted record carrying `data` of type `kind`, appended to `out`.
    pub fn seal(&mut self, kind: u8, data: &[u8], out: &mut Vec<u8>) {
        let len = data.len() + 1 + 16;
        let header = [content::APPLICATION_DATA, 3, 3, (len >> 8) as u8, len as u8];
        out.extend_from_slice(&header);
        let at = out.len();
        out.extend_from_slice(data);
        out.push(kind);
        let nonce = self.nonce();
        let tag = self.aead.seal(&nonce, &header, &mut out[at..]);
        out.extend_from_slice(&tag);
        self.seq += 1;
    }

    /// Decrypts the body of an encrypted record whose header is `header`, in place: answers the
    /// real content type and the plaintext's length (the padding of zeros removed), or the alert
    /// to send if the record doesn't authenticate, is too long, or holds no content type.
    pub fn open(&mut self, header: &[u8; 5], body: &mut [u8]) -> Result<(u8, usize), u8> {
        let Some((data, tag)) = body.split_last_chunk_mut::<16>() else {
            return Err(alert::BAD_RECORD_MAC);
        };
        if data.is_empty() || !self.aead.open(&self.nonce(), header, data, tag) {
            return Err(alert::BAD_RECORD_MAC);
        }
        self.seq += 1;
        // The limit is for the data, the type and the padding together (section 5.4), and is
        // the one our record_size_limit gives (RFC 8449).
        if data.len() > MAX_PLAINTEXT + 1 {
            return Err(alert::RECORD_OVERFLOW);
        }
        // The content type is the last byte that isn't zero.
        let end = data.iter().rposition(|b| *b != 0).ok_or(alert::UNEXPECTED_MESSAGE)?;
        Ok((data[end], end))
    }
}

/// A record in the clear, appended to `out` (the legacy version 0x0303; 0x0301 for the very
/// first ClientHello, as section 5.1 allows for middleboxes). `data` must fit in one.
pub fn plain(kind: u8, data: &[u8], first: bool, out: &mut Vec<u8>) {
    assert!(data.len() <= MAX_PLAINTEXT, "too much for a record");
    out.extend_from_slice(&[kind, 3, if first { 1 } else { 3 }]);
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
}
