// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! PrettyBigRock's own cryptography (docs/design/0039-cryptography-tls-http.md, section 1).
//!
//! Cryptography is the mathematics that keeps secrets secret and proves who wrote what. A
//! **hash** turns any amount of data into a short fingerprint that nobody can find a second
//! input for; a **cipher** scrambles data so only the holder of a key can read it; a
//! **signature** proves a message came from the holder of a private key and wasn't changed.
//!
//! Every algorithm here is written from its published standard and checked against that
//! standard's own test vectors, then against an independent implementation (Python's
//! `hashlib`, OpenSSL) on many random inputs. Each is a small module with a plain interface;
//! the pieces they're made of stay private.
//!
//! Secrets are handled with two rules (note 0039, section 2): nothing that takes longer or
//! shorter depending on a secret's value (no branches or table look-ups on secret data), and
//! keys wiped from memory when they are dropped ([`wipe`]).
//!
//! `#![no_std]` means this library uses only Rust's `core` library, not the standard library
//! (which needs an operating system underneath), so the kernel, programs and the host can all
//! use it: the kernel's random-number generator (note 0036) is built on [`chacha20`] and
//! [`sha2`].

#![no_std]

extern crate alloc;

pub mod aes;
// (Only where the compiler may use the vector registers at all: the kernel, which mustn't touch a
// program's, is built without them, and uses the software.)
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
mod aes_arm;
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod aes_x86;
pub mod argon2;
pub mod blake2b;
pub mod chacha20;
pub mod ecc;
pub mod ed25519;
mod fiat;
mod field25519;
mod hide;
pub mod hmac;
pub mod ml_kem;
pub mod poly1305;
pub mod rsa;
pub mod rsa_key;
pub mod sha2;
pub mod sha3;
pub mod slhdsa;
pub mod wipe;
pub mod x25519;

#[cfg(test)]
extern crate std;
#[cfg(test)]
mod tests;
