// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Whether the curves leave secrets behind on the stack (note 0039, section 1: keys "wipe
//! themselves when dropped"). The stack below a call is painted, the call made, and what it left
//! there searched for secrets worked out beforehand and kept on the heap. Meant for `--release`:
//! a debug build leaves many more copies.

use pbr_crypto::aes::{AesGcm, AesSiv};
use pbr_crypto::sha2::Sha512;
use pbr_crypto::{ecc::p256, ed25519, x25519};
use std::hint::black_box;

const DEPTH: usize = 48 * 1024;

#[inline(never)]
fn paint() {
    let mut a = [0xa5u8; DEPTH];
    black_box(&mut a);
}

/// How far below this frame `needle` first lies, if it does.
#[inline(never)]
fn find(needle: &[u8]) -> Option<usize> {
    let here = 0u8;
    let top = black_box(&raw const here) as usize;
    let at = |d: usize| {
        // SAFETY: test only: the thread's own stack, all of it mapped by `paint`, read as bytes.
        unsafe { core::ptr::read_volatile((top - d) as *const u8) }
    };
    // From 256 bytes down, past this function's own frame.
    (256 + needle.len()..DEPTH - 1024).find(|&d| (0..needle.len()).all(|i| at(d - i) == needle[i]))
}

/// `f` in a frame of its own, below its caller's, where [`find`] looks.
#[inline(never)]
fn below(f: &impl Fn()) {
    // Lower than `find` starts looking, so that all of `f`'s frame is searched.
    let mut gap = [0u8; 1024];
    black_box(&mut gap);
    f();
    black_box(&mut gap);
}

/// What of `secrets` is left after `f`.
fn left(secrets: &[(&'static str, Vec<u8>)], f: impl Fn()) -> Vec<&'static str> {
    let mut found = Vec::with_capacity(16);
    for (name, s) in secrets {
        paint();
        below(&f);
        if find(s).is_some() {
            found.push(*name);
        }
    }
    found
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn reversed(b: &[u8]) -> Vec<u8> {
    b.iter().rev().copied().collect()
}

#[test]
fn ed25519_signing_leaves_nothing() {
    let key = Box::new(ed25519::SecretKey::from_seed(&[0x5a; 32]));
    let h = Sha512::digest(&[0x5a; 32]).to_vec();
    let mut a = h[..32].to_vec();
    a[0] &= 248;
    a[31] = a[31] & 127 | 64;
    let mut m = h[32..].to_vec();
    m.extend_from_slice(b"message");
    let nonce = Sha512::digest(&m).to_vec();
    let secrets = [
        ("scalar a", a),
        ("prefix", h[32..].to_vec()),
        ("one-time secret r, unreduced", nonce),
        // Worked out with Python: r and k * a + r (which gives a away: k is public, and r is small).
        (
            "one-time secret r",
            unhex("36306fde88298f002d9ea6cc21cf79afa1c90a8af3ed77271fca06f187b8e904"),
        ),
        (
            "k * a + r, unreduced",
            unhex(
                "56666d90a7f3239f16e40e15423b8c0290a6318de5273dc5f8925c51606c3d05512e68543289a784b779c9d3aa9876b42a02274b050a1e1e2b218726a7ec3404",
            ),
        ),
    ];
    let found = left(&secrets, || {
        black_box(key.sign(black_box(b"message")));
    });
    assert!(found.is_empty(), "left on the stack by sign: {found:?}");
}

#[test]
fn ed25519_public_leaves_nothing() {
    let key = Box::new(ed25519::SecretKey::from_seed(&[0x5a; 32]));
    let h = Sha512::digest(&[0x5a; 32]).to_vec();
    let mut a = h[..32].to_vec();
    a[0] &= 248;
    a[31] = a[31] & 127 | 64;
    let secrets = [("scalar a", a), ("prefix", h[32..].to_vec())];
    let found = left(&secrets, || {
        black_box(key.public());
    });
    assert!(found.is_empty(), "left on the stack by public: {found:?}");
}

#[test]
fn p256_agreement_leaves_nothing() {
    let key = Box::new(p256::SecretKey::from_bytes(&[0x37; 32]).unwrap());
    let theirs = p256::SecretKey::from_bytes(&[0x21; 32]).unwrap().public_key().to_vec();
    let shared = key.agree(&theirs).unwrap().to_vec();
    let d = vec![0x37; 32]; // (The same bytes either way round.)
    let secrets = [
        ("private key", d),
        ("shared secret", shared.clone()),
        ("shared secret, words", reversed(&shared)),
    ];
    let found = left(&secrets, || {
        black_box(&*key.agree(black_box(&theirs)).unwrap());
    });
    assert!(found.is_empty(), "left on the stack by agree: {found:?}");
}

#[test]
fn x25519_agreement_leaves_nothing() {
    let key = Box::new(x25519::SecretKey::from_bytes(&[0x37; 32]));
    let theirs = Box::new(x25519::SecretKey::from_bytes(&[0x21; 32]).public_key());
    let shared = key.agree(&theirs).unwrap().to_vec();
    let mut k = vec![0x37u8; 32];
    k[0] &= 248;
    k[31] = k[31] & 127 | 64;
    let secrets = [("private key, clamped", k), ("shared secret", shared)];
    let found = left(&secrets, || {
        black_box(&*key.agree(black_box(&theirs)).unwrap());
    });
    assert!(found.is_empty(), "left on the stack by agree: {found:?}");
}

#[test]
fn aes_leaves_no_key() {
    let key: Vec<u8> = (100..132).collect();
    let halves =
        || vec![("the first half", key[..16].to_vec()), ("the second half", key[16..].to_vec())];
    let gcm = left(&halves(), || {
        let aes = Box::new(AesGcm::new(black_box(&key)).unwrap());
        black_box(aes.seal(&[1; 12], b"", &mut [0; 16]));
    });
    let siv = left(&halves(), || {
        let aes = Box::new(AesSiv::new(black_box(&key)).unwrap());
        black_box(aes.seal(&[b"nonce"], &mut [0; 16]));
    });
    assert!(gcm.is_empty() && siv.is_empty(), "left by GCM: {gcm:?}, by SIV: {siv:?}");
}

/// The search itself works: a secret left on purpose is found, and one wiped isn't.
#[test]
fn control() {
    let secret = [("secret", (1u8..=32).collect::<Vec<u8>>())];
    let put = |wiped: bool| {
        let mut a = [0u8; 2048];
        for (i, b) in a[1000..1032].iter_mut().enumerate() {
            *b = black_box(i as u8 + 1);
        }
        black_box(&mut a);
        if wiped {
            pbr_crypto::wipe::wipe(&mut a);
        }
    };
    assert_eq!(left(&secret, || put(false)).len(), 1);
    assert_eq!(left(&secret, || put(true)).len(), 0);
}
