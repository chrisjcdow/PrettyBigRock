// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The tests of kernel interface 1.8, which tells programs what the processor has
//! (docs/design/0007-system-calls.md, section 1), run by the root program as part of the program
//! self-test: that the word says nothing it shouldn't, and that AES with the processor's
//! instructions, where there are any, gives what AES in software gives. The host tests can only
//! compare the two on the host's own kind of processor.

use crate::selftest::Outcome;
use alloc::format;
use alloc::vec;
use granite::sys::{self, feature};
use pbr_crypto::aes::{self, AesGcm};

/// Runs every kernel 1.8 test.
pub fn run() -> Outcome {
    match sys::version() {
        (1, minor) if minor >= 8 => {}
        (a, b) => return Err(format!("the kernel says it is interface {a}.{b}, not 1.8")),
    }
    let told = sys::processor_features();
    let known =
        if cfg!(target_arch = "aarch64") { feature::ARM64_AES | feature::ARM64_PMULL } else { 0 };
    if told & !known != 0 {
        return Err(format!("the kernel told us of features nobody has defined: {told:#x}"));
    }
    // Every length up to a few groups of blocks, so whole groups, single blocks and part of one
    // all happen; both sizes of key. An instruction the processor lacks would end this program.
    for len in 0..300usize {
        let mut random = vec![0u8; 32 + 12 + len];
        sys::random(&mut random).map_err(|e| format!("random bytes: {e}"))?;
        let (key, rest) = random.split_at(32);
        let (nonce, plain) = rest.split_at(12);
        let nonce: &[u8; 12] = nonce.try_into().expect("split at 12");
        let key = if len % 2 == 0 { &key[..16] } else { key };
        let (Some(fast), Some(soft)) = (AesGcm::new(key), AesGcm::software(key)) else {
            return Err("AES refused a key of the right length".into());
        };
        let (mut a, mut b) = (plain.to_vec(), plain.to_vec());
        let tags = (fast.seal(nonce, b"both", &mut a), soft.seal(nonce, b"both", &mut b));
        if tags.0 != tags.1 || a != b {
            return Err(format!("AES-GCM's two versions disagree on {len} bytes"));
        }
        if !fast.open(nonce, b"both", &mut a, &tags.1) || a != plain {
            return Err(format!("AES-GCM couldn't open its own {len} bytes"));
        }
    }
    let how = if aes::fast() { "the processor's own instructions" } else { "software" };
    granite::println!("AES: {how}, the same as software on 300 messages");
    Ok(())
}
