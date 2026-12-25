// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Argon2id, from RFC 9106: turning a passphrase into a key, slowly on purpose.
//!
//! A passphrase is far easier to guess than a random key, so an attacker who steals a locked
//! file tries passphrases by the billion. Argon2 makes each try expensive in both time and
//! **memory**: it fills a large area of memory with blocks, each made from earlier ones chosen
//! all over the area, so a try can't be done without that much memory, and specialised
//! hardware gains little. PrettyBigRock's release keys are locked with a key made this way
//! (note 0042, section 3).
//!
//! - The memory is `m` KiB of 1 KiB blocks, in `p` *lanes* (rows) of 4 *slices*; `t` passes over
//!   all of it.
//! - Argon2**id** chooses the earlier blocks independently of the passphrase in the first half of
//!   the first pass (so timing tells nothing about it), and from the data after that (which is
//!   what makes cutting down the memory expensive).
//!
//! The lanes are worked through one after another here (the result is the same as working them
//! side by side, which the standard allows but doesn't need).

use crate::blake2b::Blake2b;
use alloc::vec;
use alloc::vec::Vec;

/// Argon2's version, 1.3.
const VERSION: u32 = 0x13;
/// The type: 2 is Argon2id.
const TYPE_ID: u32 = 2;
/// Slices in a lane (sync points).
const SLICES: usize = 4;
/// Words in a 1 KiB block.
const WORDS: usize = 128;

type Block = [u64; WORDS];

/// The settings, and what is hashed with the passphrase.
pub struct Params<'a> {
    /// Passes over the memory (t, at least 1).
    pub passes: u32,
    /// Memory in KiB (m, at least 8 per lane).
    pub memory_kib: u32,
    /// Lanes (p, 1 to 2^24 - 1).
    pub lanes: u32,
    /// The salt: random, stored beside what is locked (at least 8 bytes; 16 is usual).
    pub salt: &'a [u8],
    /// An optional secret key (K), usually empty.
    pub secret: &'a [u8],
    /// Optional associated data (X), usually empty.
    pub associated: &'a [u8],
}

/// H', the variable-length hash (RFC 9106, section 3.3): `out.len()` bytes of `input`.
fn h_prime(input: &[&[u8]], out: &mut [u8]) {
    let len = out.len() as u32;
    if out.len() <= 64 {
        let mut h = Blake2b::new(out.len());
        h.update(&len.to_le_bytes());
        for p in input {
            h.update(p);
        }
        h.finish_into(out);
        return;
    }
    let r = out.len().div_ceil(32) - 2;
    let mut v = [0u8; 64];
    let mut h = Blake2b::new(64);
    h.update(&len.to_le_bytes());
    for p in input {
        h.update(p);
    }
    h.finish_into(&mut v);
    out[..32].copy_from_slice(&v[..32]);
    for i in 1..r {
        let prev = v;
        Blake2b::digest(&prev, &mut v);
        out[i * 32..i * 32 + 32].copy_from_slice(&v[..32]);
    }
    let last = out.len() - 32 * r;
    let prev = v;
    Blake2b::digest(&prev, &mut out[32 * r..32 * r + last]);
    crate::wipe::wipe(&mut v);
}

/// BLAKE2b's G with Argon2's multiplications (RFC 9106, section 3.6), on four words.
#[inline(always)]
fn gb(v: &mut Block, a: usize, b: usize, c: usize, d: usize) {
    let mul = |x: u64, y: u64| 2u64.wrapping_mul(x & 0xffff_ffff).wrapping_mul(y & 0xffff_ffff);
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(mul(v[a], v[b]));
    v[d] = (v[d] ^ v[a]).rotate_right(32);
    v[c] = v[c].wrapping_add(v[d]).wrapping_add(mul(v[c], v[d]));
    v[b] = (v[b] ^ v[c]).rotate_right(24);
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(mul(v[a], v[b]));
    v[d] = (v[d] ^ v[a]).rotate_right(16);
    v[c] = v[c].wrapping_add(v[d]).wrapping_add(mul(v[c], v[d]));
    v[b] = (v[b] ^ v[c]).rotate_right(63);
}

/// The permutation P on sixteen words, given by their positions in the block.
fn permute(v: &mut Block, i: [usize; 16]) {
    gb(v, i[0], i[4], i[8], i[12]);
    gb(v, i[1], i[5], i[9], i[13]);
    gb(v, i[2], i[6], i[10], i[14]);
    gb(v, i[3], i[7], i[11], i[15]);
    gb(v, i[0], i[5], i[10], i[15]);
    gb(v, i[1], i[6], i[11], i[12]);
    gb(v, i[2], i[7], i[8], i[13]);
    gb(v, i[3], i[4], i[9], i[14]);
}

/// The compression function G (RFC 9106, section 3.5): from blocks `x` and `y`, a new block:
/// R = X ^ Y, then P over each row of 16 words and each column of 2-word pairs, XORed with R.
fn compress(x: &Block, y: &Block) -> Block {
    let mut r = [0u64; WORDS];
    for i in 0..WORDS {
        r[i] = x[i] ^ y[i];
    }
    let mut q = r;
    for row in 0..8 {
        let b = row * 16;
        permute(&mut q, core::array::from_fn(|k| b + k));
    }
    for col in 0..8 {
        let b = col * 2;
        permute(&mut q, core::array::from_fn(|k| b + (k / 2) * 16 + (k % 2)));
    }
    for i in 0..WORDS {
        q[i] ^= r[i];
    }
    q
}

fn block_from_bytes(b: &[u8]) -> Block {
    let mut out = [0u64; WORDS];
    for (i, w) in b.chunks_exact(8).enumerate() {
        let mut x = [0u8; 8];
        x.copy_from_slice(w);
        out[i] = u64::from_le_bytes(x);
    }
    out
}

/// Argon2id of `password` with `params`, `out.len()` bytes (at least 4) into `out`. `None`
/// if the parameters are outside what RFC 9106 allows.
pub fn argon2id(password: &[u8], params: &Params<'_>, out: &mut [u8]) -> Option<()> {
    crate::wipe::clearing_stack::<{ 32 * 1024 }, _>(|| argon2id_with(password, params, out))
}

fn argon2id_with(password: &[u8], params: &Params<'_>, out: &mut [u8]) -> Option<()> {
    let p = params.lanes as usize;
    if params.passes == 0 || p == 0 || p >= 1 << 24 || out.len() < 4 || params.salt.len() < 8 {
        return None;
    }
    if (params.memory_kib as usize) < 8 * p {
        return None;
    }
    // H0: everything that goes in, hashed once (section 3.2, step 1).
    let mut h0 = [0u8; 64];
    let mut h = Blake2b::new(64);
    for v in [params.lanes, out.len() as u32, params.memory_kib, params.passes, VERSION, TYPE_ID] {
        h.update(&v.to_le_bytes());
    }
    for piece in [password, params.salt, params.secret, params.associated] {
        h.update(&(piece.len() as u32).to_le_bytes());
        h.update(piece);
    }
    h.finish_into(&mut h0);

    // The memory: m' blocks, a multiple of 4p, in p lanes of q columns.
    let q = (params.memory_kib as usize / (SLICES * p)) * SLICES;
    let segment = q / SLICES;
    let mut mem: Vec<Block> = vec![[0u64; WORDS]; p * q];
    let mut bytes = [0u8; 1024];
    for lane in 0..p {
        for col in 0..2u32 {
            h_prime(&[&h0, &col.to_le_bytes(), &(lane as u32).to_le_bytes()], &mut bytes);
            mem[lane * q + col as usize] = block_from_bytes(&bytes);
        }
    }

    let zero = [0u64; WORDS];
    for pass in 0..params.passes as usize {
        for slice in 0..SLICES {
            for lane in 0..p {
                // In the first half of the first pass, the earlier blocks are chosen from a
                // stream of addresses that doesn't depend on the passphrase (Argon2i's way).
                let independent = pass == 0 && slice < 2;
                let mut input = [0u64; WORDS];
                let mut addresses = [0u64; WORDS];
                if independent {
                    input[0] = pass as u64;
                    input[1] = lane as u64;
                    input[2] = slice as u64;
                    input[3] = (p * q) as u64;
                    input[4] = u64::from(params.passes);
                    input[5] = u64::from(TYPE_ID);
                }
                let first = if pass == 0 && slice == 0 { 2 } else { 0 };
                if independent && first == 2 {
                    input[6] += 1;
                    addresses = compress(&zero, &compress(&zero, &input));
                }
                for index in first..segment {
                    let col = slice * segment + index;
                    let prev_col = if col == 0 { q - 1 } else { col - 1 };
                    let pseudo = if independent {
                        if index % WORDS == 0 {
                            input[6] += 1;
                            addresses = compress(&zero, &compress(&zero, &input));
                        }
                        addresses[index % WORDS]
                    } else {
                        mem[lane * q + prev_col][0]
                    };
                    let (j1, j2) = (pseudo & 0xffff_ffff, pseudo >> 32);
                    let ref_lane = if pass == 0 && slice == 0 { lane } else { (j2 as usize) % p };
                    let same = ref_lane == lane;
                    // How many blocks may be referred to, by the reference implementation's rule.
                    let area = if pass == 0 {
                        if slice == 0 {
                            index - 1
                        } else if same {
                            slice * segment + index - 1
                        } else {
                            slice * segment - usize::from(index == 0)
                        }
                    } else if same {
                        q - segment + index - 1
                    } else {
                        q - segment - usize::from(index == 0)
                    };
                    let rel = (j1 * j1) >> 32;
                    let rel = area as u64 - 1 - ((area as u64 * rel) >> 32);
                    let start =
                        if pass != 0 && slice != SLICES - 1 { (slice + 1) * segment } else { 0 };
                    let ref_col = (start + rel as usize) % q;
                    let new = compress(&mem[lane * q + prev_col], &mem[ref_lane * q + ref_col]);
                    let slot = &mut mem[lane * q + col];
                    if pass == 0 {
                        *slot = new;
                    } else {
                        // Version 1.3: later passes XOR into what was there.
                        for (s, n) in slot.iter_mut().zip(new.iter()) {
                            *s ^= n;
                        }
                    }
                }
            }
        }
    }
    // The final block: the last column of every lane XORed together, then H'.
    let mut c = [0u64; WORDS];
    for lane in 0..p {
        for (x, y) in c.iter_mut().zip(mem[lane * q + q - 1].iter()) {
            *x ^= y;
        }
    }
    for (i, w) in c.iter().enumerate() {
        bytes[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
    }
    h_prime(&[&bytes], out);
    crate::wipe::wipe(&mut bytes);
    crate::wipe::wipe(&mut h0);
    for block in mem.iter_mut() {
        for w in block.iter_mut() {
            // SAFETY: a valid, aligned, exclusive reference to one `u64`; volatile only stops the
            // compiler leaving the write out (see `wipe`).
            unsafe { core::ptr::write_volatile(w, 0) };
        }
    }
    Some(())
}
