// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! A stranger's RSA key can't choose to make checking its signatures slow.

use pbr_crypto::rsa::PublicKey;

#[test]
fn long_exponents_are_refused() {
    let mut n = [0u8; 256];
    (n[0], n[255]) = (0x80, 1);
    for good in [&[3u8][..], &[1, 0, 1], &[0, 0, 0, 1, 0, 1], &[0xff; 4]] {
        assert!(PublicKey::new(&n, good).is_some(), "{good:x?}");
    }
    // One byte more; n itself; and as many ones as n has bits, which is above it.
    for long in [&[1, 0, 0, 0, 1][..], &n, &[0xff; 256]] {
        assert!(PublicKey::new(&n, long).is_none(), "{} bytes", long.len());
    }
}
