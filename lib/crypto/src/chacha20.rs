// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! ChaCha20, from RFC 8439, section 2.
//!
//! ChaCha20 turns a 32-byte key, a 12-byte *nonce* ("number used once") and a block counter into
//! an endless stream of bytes that look random to anyone without the key. XORed with a message
//! it encrypts it, and XORing again decrypts it. The same stream, with no message, is a random
//! number generator: the kernel's (note 0036) is built on [`block`].
//!
//! Each 64-byte block comes from 20 rounds of additions, XORs and rotations of a 16-word state
//! holding the constants, the key, the counter and the nonce. Only those operations are used,
//! with no branches or table look-ups on the key, so its timing gives nothing away.

/// "expand 32-byte k", the constant that fills the state's first four words.
const SIGMA: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

/// The quarter round: mixes four of the state's words (RFC 8439, section 2.1).
#[inline(always)]
fn quarter(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(7);
}

/// Block number `counter` of the stream for `key` and `nonce` (RFC 8439, section 2.3).
pub fn block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut start = [0u32; 16];
    start[..4].copy_from_slice(&SIGMA);
    for (i, word) in key.chunks_exact(4).enumerate() {
        start[4 + i] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
    }
    start[12] = counter;
    for (i, word) in nonce.chunks_exact(4).enumerate() {
        start[13 + i] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
    }
    let mut s = start;
    // Ten "double rounds": four column rounds, then four diagonal ones.
    for _ in 0..10 {
        quarter(&mut s, 0, 4, 8, 12);
        quarter(&mut s, 1, 5, 9, 13);
        quarter(&mut s, 2, 6, 10, 14);
        quarter(&mut s, 3, 7, 11, 15);
        quarter(&mut s, 0, 5, 10, 15);
        quarter(&mut s, 1, 6, 11, 12);
        quarter(&mut s, 2, 7, 8, 13);
        quarter(&mut s, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for (i, chunk) in out.chunks_exact_mut(4).enumerate() {
        chunk.copy_from_slice(&s[i].wrapping_add(start[i]).to_le_bytes());
    }
    crate::wipe::wipe_u32(&mut s);
    crate::wipe::wipe_u32(&mut start);
    out
}

/// XORs `data` with the stream for `key` and `nonce`, starting at block `counter`: encrypts
/// it, or decrypts what was encrypted the same way (RFC 8439, section 2.4). Panics if the
/// 32-bit block counter would run out (256 GiB from one nonce), which no caller here comes near.
pub fn xor(key: &[u8; 32], counter: u32, nonce: &[u8; 12], data: &mut [u8]) {
    for (i, chunk) in data.chunks_mut(64).enumerate() {
        let n = u32::try_from(i)
            .ok()
            .and_then(|i| counter.checked_add(i))
            .expect("ChaCha20's block counter ran out");
        let mut stream = block(key, n, nonce);
        for (d, s) in chunk.iter_mut().zip(stream.iter()) {
            *d ^= s;
        }
        crate::wipe::wipe(&mut stream);
    }
}

/// The most a run of [`fast_key_erasure`]'s output can be: 4 KiB of stream, less the 32 bytes
/// that become the next key.
pub const RUN: usize = 4096 - 32;

/// A random-number generator's step, with **fast key erasure** (Bernstein, 2017): fills `out`
/// from ChaCha20 under `key`, in runs of at most [`RUN`] bytes, each run's first 32 bytes
/// replacing `key` before anything is given out. Someone who later learns `key` can't work out
/// anything this gave out before, since the key that made it is gone. The kernel's generator
/// (note 0036) is this, per core.
pub fn fast_key_erasure(key: &mut [u8; 32], out: &mut [u8]) {
    for run in out.chunks_mut(RUN) {
        let blocks = (32 + run.len()).div_ceil(64);
        let mut next_key = [0u8; 32];
        let mut filled = 0usize;
        for b in 0..blocks {
            let mut stream = block(key, b as u32, &[0; 12]);
            for (i, byte) in stream.iter().enumerate() {
                let at = b * 64 + i;
                if at < 32 {
                    next_key[at] = *byte;
                } else if filled < run.len() {
                    run[filled] = *byte;
                    filled += 1;
                }
            }
            crate::wipe::wipe(&mut stream);
        }
        key.copy_from_slice(&next_key);
        crate::wipe::wipe(&mut next_key);
    }
}
