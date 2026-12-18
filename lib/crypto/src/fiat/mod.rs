// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! fiat-crypto's proven field arithmetic (note 0039, Changes, 18 December 2026; `ORIGIN.md`
//! says where it came from).
//!
//! A **field** here is the numbers modulo a prime, where adding, subtracting, multiplying and
//! dividing (except by zero) all work as with ordinary fractions. Elliptic-curve cryptography
//! is built on such arithmetic with numbers of 255 to 384 bits, and getting it exactly right,
//! and taking the same time whatever the numbers are, is the hardest part of it. fiat-crypto
//! generates this code from the field's definition, with a machine-checked proof that it is
//! right and branches on nothing secret; it is used unchanged.
//!
//! The files are fiat-crypto's own, so they keep its naming and style. `#[allow]` turns off,
//! for them alone, the lints (Rust's warnings about style, and Clippy's) that generated code
//! trips; `#[rustfmt::skip]` leaves their layout alone, so they stay byte for byte what was
//! published. `#[path]` names each file, as the module names below are shorter than theirs.
//! Nothing outside `lib/crypto` sees these modules: the curves built on them are the interface.

#![allow(
    missing_docs,
    dead_code,
    unused_parens,
    non_camel_case_types,
    clippy::all,
    clippy::pedantic,
    clippy::nursery
)]

/// Arithmetic modulo 2^255 − 19 (X25519 and Ed25519).
#[rustfmt::skip]
#[path = "curve25519_64.rs"]
pub(crate) mod curve25519;

/// Arithmetic modulo the order of Ed25519's group (2^252 + 27742317777372353535851937790883648493).
#[rustfmt::skip]
#[path = "curve25519_scalar_64.rs"]
pub(crate) mod curve25519_scalar;

/// P-256's field (modulo 2^256 − 2^224 + 2^192 + 2^96 − 1), in Montgomery form.
#[rustfmt::skip]
#[path = "p256_64.rs"]
pub(crate) mod p256;

/// Modulo the order of P-256's group, in Montgomery form.
#[rustfmt::skip]
#[path = "p256_scalar_64.rs"]
pub(crate) mod p256_scalar;

/// P-384's field (modulo 2^384 − 2^128 − 2^96 + 2^32 − 1), in Montgomery form.
#[rustfmt::skip]
#[path = "p384_64.rs"]
pub(crate) mod p384;

/// Modulo the order of P-384's group, in Montgomery form.
#[rustfmt::skip]
#[path = "p384_scalar_64.rs"]
pub(crate) mod p384_scalar;
