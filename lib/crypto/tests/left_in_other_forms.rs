// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Secrets left on the stack in forms `residue.rs` and `leftovers.rs` don't look for: in the
//! hashes that `finish` by value (which moves them, leaving the old state behind), a passphrase in
//! Argon2id, and the curves' answers as the field elements and projective points they were
//! worked out in (note 0039, section 1).

use pbr_crypto::argon2::{Params, argon2id};
use pbr_crypto::blake2b::Blake2b;
use pbr_crypto::ml_kem::{self, ML_KEM_768, ML_KEM_1024};
use pbr_crypto::{ecc, x25519};
use std::hint::black_box;

const DEPTH: usize = 128 * 1024;

#[inline(never)]
fn clean() {
    let mut a = [0u8; DEPTH + 8192];
    pbr_crypto::wipe::wipe(&mut a);
    black_box(&a);
}

#[inline(never)]
fn copy_below(out: &mut [u8]) {
    let here = 0u8;
    let start = (black_box(&raw const here).addr() & !15) - out.len();
    let mut i = 0;
    while i < out.len() {
        // SAFETY: this thread's own stack, which `clean` has just had mapped and written.
        out[i] = unsafe { std::ptr::with_exposed_provenance::<u8>(start + i).read_volatile() };
        i += 1;
    }
}

#[inline(never)]
fn below(f: impl FnOnce()) {
    let mut gap = [0u8; 2048];
    black_box(&mut gap);
    f();
    black_box(&mut gap);
}

/// What the stack holds after `f`.
fn after(f: impl FnOnce()) -> Vec<u8> {
    let mut out = vec![0; DEPTH];
    clean();
    below(f);
    copy_below(&mut out);
    out
}

fn holds(stack: &[u8], needle: &[u8]) -> bool {
    stack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn ml_kem_leaves_no_seed_nor_message() {
    let d: Box<[u8; 32]> = Box::new(core::array::from_fn(|i| i as u8 + 90));
    let m: Box<[u8; 32]> = Box::new(core::array::from_fn(|i| i as u8 + 130));
    let mut found = Vec::new();
    for (name, p) in [("768", ML_KEM_768), ("1024", ML_KEM_1024)] {
        let (ek, dk) = ml_kem::keygen(p, &d, &[7; 32]);
        let (c, _) = ml_kem::encapsulate(p, &ek, &m).unwrap();
        // With d, anyone can make the decapsulation key again.
        if holds(&after(|| drop(black_box(ml_kem::keygen(p, &d, &[7; 32])))), &*d) {
            found.push(format!("keygen {name}: the seed d"));
        }
        // With m, anyone can make the shared secret again (from the public ek).
        if holds(&after(|| drop(black_box(ml_kem::encapsulate(p, &ek, &m)))), &*m) {
            found.push(format!("encapsulate {name}: the message m"));
        }
        if holds(&after(|| drop(black_box(dk.decapsulate(&c)))), &*m) {
            found.push(format!("decapsulate {name}: the message m"));
        }
    }
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn argon2id_leaves_no_passphrase_nor_key() {
    let passphrase = Box::new(*b"correct horse battery staple");
    let params = Params {
        passes: 1,
        memory_kib: 64,
        lanes: 1,
        salt: b"sixteen bytes ok",
        secret: &[],
        associated: &[],
    };
    let mut key = Box::new([0u8; 32]);
    let stack = after(|| argon2id(&passphrase[..], &params, &mut key[..]).unwrap());
    let mut found = Vec::new();
    if holds(&stack, &passphrase[..]) {
        found.push("the passphrase");
    }
    // The key is one unsalted hash of the last block.
    let last = stack.windows(1024).step_by(8).any(|w| {
        let mut k = [0u8; 32];
        Blake2b::digest(&[&32u32.to_le_bytes()[..], w].concat(), &mut k);
        k == *key
    });
    if last {
        found.push("the last block, from which the key is one hash away");
    }
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn x25519_leaves_no_shared_secret_as_limbs() {
    let key = x25519::SecretKey::from_bytes(&[0x37; 32]);
    let theirs = x25519::SecretKey::from_bytes(&[0x21; 32]).public_key();
    let shared = key.agree(&theirs).unwrap();
    // Five numbers of 51 bits, as fiat-crypto has them. (Its "tight" form may hold a limb of
    // exactly 2^51 instead of a carry, which this secret's doesn't.)
    let bit = |i: usize| u64::from(shared[i / 8] >> (i % 8) & 1);
    let mut limbs = Vec::new();
    for l in 0..5 {
        limbs.extend((0..51).fold(0, |a, i| a | bit(51 * l + i) << i).to_le_bytes());
    }
    let stack = after(|| drop(black_box(key.agree(&theirs))));
    assert!(!holds(&stack, &limbs), "the shared secret, as a field element");
}

/// a × b modulo p, all least significant word first, a bit at a time.
#[allow(clippy::needless_range_loop)] // two numbers of different lengths, word by word
fn mul_mod(a: &[u64], b: &[u64], p: &[u64]) -> Vec<u64> {
    let n = p.len();
    let mut r = vec![0u64; n + 1];
    let less =
        |r: &[u64]| r[n] == 0 && (0..n).rev().find(|i| r[*i] != p[*i]).is_some_and(|i| r[i] < p[i]);
    let take = |r: &mut [u64]| {
        if !less(r) {
            let mut borrow = false;
            for i in 0..=n {
                let (d, x) = r[i].overflowing_sub(*p.get(i).unwrap_or(&0));
                let (d, y) = d.overflowing_sub(u64::from(borrow));
                (r[i], borrow) = (d, x | y);
            }
        }
    };
    for bit in (0..64 * n).rev() {
        for i in (0..=n).rev() {
            r[i] = r[i] << 1 | if i > 0 { r[i - 1] >> 63 } else { 0 };
        }
        take(&mut r);
        if a[bit / 64] >> (bit % 64) & 1 == 1 {
            let mut carry = false;
            for i in 0..=n {
                let (s, x) = r[i].overflowing_add(*b.get(i).unwrap_or(&0));
                let (s, y) = s.overflowing_add(u64::from(carry));
                (r[i], carry) = (s, x | y);
            }
            take(&mut r);
        }
    }
    r.truncate(n);
    r
}

fn words_be(b: &[u8]) -> Vec<u64> {
    b.rchunks(8).map(|c| u64::from_be_bytes(c.try_into().unwrap())).collect()
}

/// Whether `stack` holds an x and a z with x / z = `shared`: the point before its division.
fn holds_point(stack: &[u8], shared: &[u8], p: &[u64]) -> bool {
    let n = p.len();
    let shared = words_be(shared);
    let words: Vec<u64> =
        stack.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
    let mut all: Vec<&[u64]> = words
        .windows(n)
        .filter(|w| w.iter().filter(|x| **x > 1 << 40).count() == n && w[n - 1] < p[n - 1])
        .collect();
    all.sort();
    all.dedup();
    all.iter().any(|z| all.binary_search(&&mul_mod(&shared, z, p)[..]).is_ok())
}

#[test]
fn p256_and_p384_leave_no_point_that_gives_the_shared_secret() {
    let mut found = Vec::new();
    let p = [u64::MAX, 0xffff_ffff, 0, 0xffff_ffff_0000_0001];
    let key = ecc::p256::SecretKey::from_bytes(&[0x37; 32]).unwrap();
    let theirs = ecc::p256::SecretKey::from_bytes(&[0x21; 32]).unwrap().public_key();
    let shared = key.agree(&theirs).unwrap();
    if holds_point(&after(|| drop(black_box(key.agree(&theirs)))), &shared, &p) {
        found.push("P-256");
    }
    let m = u64::MAX;
    let p = [0xffff_ffff, 0xffff_ffff_0000_0000, m - 1, m, m, m];
    let key = ecc::p384::SecretKey::from_bytes(&[0x37; 48]).unwrap();
    let theirs = ecc::p384::SecretKey::from_bytes(&[0x21; 48]).unwrap().public_key();
    let shared = key.agree(&theirs).unwrap();
    if holds_point(&after(|| drop(black_box(key.agree(&theirs)))), &shared, &p) {
        found.push("P-384");
    }
    assert!(found.is_empty(), "shared secrets left as projective points: {found:?}");
}

/// Whether all of `secret` is there, as 64-bit words wherever they are.
fn holds_words(stack: &[u8], secret: &[u8]) -> bool {
    secret.chunks_exact(8).all(|w| stack.chunks_exact(8).any(|s| s == w))
}

#[test]
fn no_key_is_left_a_word_at_a_time() {
    let mut found = Vec::new();
    let mut a = pbr_crypto::sha2::Sha512::digest(&[0x5a; 32])[..32].to_vec();
    a[0] &= 248;
    a[31] = a[31] & 127 | 64;
    let key = pbr_crypto::ed25519::SecretKey::from_seed(&[0x5a; 32]);
    if holds_words(&after(|| _ = black_box(key.sign(b"message"))), &a) {
        found.push("Ed25519's private scalar");
    }
    let (ek, dk) = ml_kem::keygen(ML_KEM_768, &[1; 32], &[2; 32]);
    let (c, k) = ml_kem::encapsulate(ML_KEM_768, &ek, &[9; 32]).unwrap();
    if holds_words(&after(|| drop(black_box(dk.decapsulate(&c)))), &k) {
        found.push("ML-KEM's shared secret");
    }
    let key: Vec<u8> = (100..116).collect();
    let soft = after(|| {
        let a = pbr_crypto::aes::AesGcm::software(&key).unwrap();
        black_box(a.seal(&[1; 12], b"", &mut [0; 40]));
    });
    if holds_words(&soft, &key) {
        found.push("the software AES-128 key");
    }
    assert!(found.is_empty(), "{found:?}");
}
