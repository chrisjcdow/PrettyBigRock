// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! A hash used again after `finish`, and copies taken at any moment, are right.

use pbr_crypto::{blake2b::Blake2b, hmac::Hmac, sha2::*, sha3::*};

macro_rules! reuse {
    ($t:ty, $r:expr) => {{
        let mut h = <$t>::new();
        for i in 0..3000usize {
            let len = $r(400);
            let data: Vec<u8> = (0..len).map(|j| (i * 31 + j * 7) as u8).collect();
            let cut = $r(len + 1);
            h.update(&data[..cut]);
            let mut copy = h.clone();
            if $r(2) == 0 {
                assert_eq!(copy.finish(), <$t>::digest(&data[..cut]));
                copy.update(&data);
                assert_eq!(copy.finish(), <$t>::digest(&data));
            }
            h.update(&data[cut..]);
            assert_eq!(h.finish(), <$t>::digest(&data));
        }
    }};
}

#[test]
fn hashes_are_fresh_after_finishing() {
    let mut s = 88172645463325252u64;
    let mut r = |n: usize| {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 11) as usize % n
    };
    reuse!(Sha256, r);
    reuse!(Sha384, r);
    reuse!(Sha512, r);
    reuse!(Sha3_256, r);
    reuse!(Sha3_512, r);
    for out in [1, 31, 32, 48, 64] {
        let mut h = Blake2b::new(out);
        for n in [0, 1, 127, 128, 129, 256, 300] {
            let data = vec![n as u8; n];
            let (mut a, mut b) = ([0; 64], vec![0; out]);
            h.update(&data);
            h.finish_into(&mut a);
            Blake2b::digest(&data, &mut b);
            assert_eq!(a[..out], b[..]);
        }
    }
    let mut m = Hmac::<Sha256>::new(b"key");
    m.update(b"da");
    let mut n = m.clone();
    m.update(b"ta");
    n.update(b"ta");
    assert_eq!(m.finish(), n.finish());
}
