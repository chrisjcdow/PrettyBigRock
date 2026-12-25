// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! What a dropped key leaves behind (note 0039, section 1: "keys are types of their own that
//! wipe themselves when dropped").

use pbr_crypto::aes::{Aes, AesGcm, AesSiv};
use pbr_crypto::hmac::Hmac;
use pbr_crypto::sha2::{Sha256, Sha384};
use std::mem::MaybeUninit;

/// The bytes where `x` was, once it has been dropped there.
fn after_drop<T>(x: T) -> Vec<u8> {
    let mut place = Box::new(MaybeUninit::<T>::zeroed());
    place.write(x);
    // SAFETY: written just above, and never used as a `T` again.
    unsafe { place.assume_init_drop() };
    let p = place.as_ptr().cast::<u8>();
    // SAFETY: inside the box, which was zeroed whole before `x` was put there.
    (0..size_of::<T>()).map(|i| unsafe { p.add(i).read_volatile() }).collect()
}

fn holds(memory: &[u8], secret: &[u8]) -> bool {
    memory.windows(secret.len()).any(|w| w == secret)
}

#[test]
fn a_dropped_gcm_key_leaves_nothing() {
    // The hash key H, E(K, 0): with it and one message's tag, anyone can forge others' tags.
    let h = Aes::new(&[7; 16]).unwrap().encrypt_block(&[0; 16]);
    let left = after_drop(AesGcm::new(&[7; 16]).unwrap());
    assert!(!holds(&left, &[7; 16]), "the key itself");
    assert!(!holds(&left, &u128::from_be_bytes(h).to_le_bytes()), "GHASH's key is still there");
}

#[test]
fn a_dropped_siv_key_leaves_nothing() {
    let left = after_drop(AesSiv::new(&[7; 32]).unwrap());
    assert!(!holds(&left, &[7; 16]));
}

#[test]
fn a_dropped_hmac_leaves_nothing() {
    // The state after the key's block is as good as the key for making MACs. So an HMAC of the
    // same key, before and after dropping, must have nothing in common but its length (zeros but
    // for a byte or two).
    fn check<T: Clone>(live: T) {
        let p = (&raw const live).cast::<u8>();
        // SAFETY: inside `live`; these types' fields leave no padding between them.
        let state: Vec<u8> =
            (0..size_of::<T>()).map(|i| unsafe { p.add(i).read_volatile() }).collect();
        let left = after_drop(live.clone());
        let common = state
            .windows(16)
            .filter(|w| w.iter().filter(|b| **b != 0).count() > 4 && holds(&left, w));
        assert_eq!(common.count(), 0, "a dropped HMAC's keyed state is still there");
    }
    check(Hmac::<Sha256>::new(b"a secret key"));
    check(Hmac::<Sha384>::new(b"a secret key"));
}
