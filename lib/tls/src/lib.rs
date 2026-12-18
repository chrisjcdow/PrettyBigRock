// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! A TLS 1.3 client (RFC 8446; docs/design/0039-cryptography-tls-http.md, section 4).
//!
//! **TLS** is what puts the "s" in https: it gives a connection privacy (nobody watching can read
//! it), integrity (nobody can change it unnoticed) and authentication (the client knows it is
//! talking to the site it asked for, through the site's certificate, which `lib/x509` checks).
//! A connection starts with a **handshake**: the client offers what it supports and a key share;
//! the server answers with its choice, its own key share, its certificate and a signature
//! proving it holds the certificate's key; both work out the same keys (`keys`), and from then
//! on everything travels encrypted in records (`record`).
//!
//! The client is **sans-I/O**, as `lib/net` is (note 0038): it never touches a network itself.
//! It is given the bytes that arrived and asked for the bytes to send, so the same code runs in
//! an app over `lib/socket`, in tests over a TCP connection to OpenSSL on the host, and under
//! the fuzzer over made-up bytes.
//!
//! - [`codec`]: TLS's encoding of numbers and lists.
//! - [`suite`]: the three cipher suites and their ciphers.
//! - [`keys`]: the key schedule.
//! - [`record`]: records, in the clear and encrypted.
//! - [`client`]: the client's state machine, the handshake and after.
//! - `stream` (programs only): a TLS connection over a TCP connection.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

pub mod client;
pub mod codec;
pub mod keys;
pub mod record;
#[cfg(target_os = "prettybigrock")]
pub mod stream;
pub mod suite;

#[cfg(test)]
mod tests;
