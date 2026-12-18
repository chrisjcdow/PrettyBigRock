// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Certificates for TLS (docs/design/0039-cryptography-tls-http.md, section 3).
//!
//! A **certificate** is a statement signed by a certificate authority: "this public key belongs
//! to www.example.com, from this date to that one". A TLS server sends its certificate and the
//! chain of authorities above it; the client checks each signature up to a **root**, an
//! authority it already trusts (Mozilla's list, built in), and that the name it asked for is
//! one the certificate names. Then it knows the key it is talking to is really that site's.
//!
//! - [`der`]: the strict reading of DER, the encoding certificates are written in.
//! - [`cert`]: a certificate, read into its parts.
//! - [`verify`]: checking an issuer's signature, with `lib/crypto`.
//! - [`path`]: deciding whether to trust a server's chain for a name.
//! - [`roots`]: the built-in root store, Mozilla's roots for websites.
//!
//! `#![no_std]`: like `lib/crypto`, this uses only Rust's `core` and `alloc`, so programs and
//! the host can both use it.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

pub mod cert;
pub mod der;
pub mod path;
pub mod roots;
pub mod verify;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod wycheproof;
