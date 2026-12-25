// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Whether secrets are left in memory after ML-KEM and SLH-DSA have finished with them. FIPS 203
//! (section 3.3) and FIPS 205 (section 3.1) say intermediate values shall be destroyed, and note
//! 0039, section 1, that keys wipe themselves in a way the compiler can't remove.
//!
//! The heap is watched by an allocator that looks through every block as it is freed. The stack
//! is read below this function's own frame, just after the call, where the callee's variables were.

use pbr_crypto::ml_kem::{self, DecapsulationKey, ML_KEM_768};
use pbr_crypto::sha3::{Sha3_256, Sha3_512, Shake256};
use pbr_crypto::slhdsa;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    /// The bytes looked for in freed blocks (32 of them, or none), and how often they were seen.
    static NEEDLE: Cell<Option<[u8; 32]>> = const { Cell::new(None) };
    static SEEN: Cell<usize> = const { Cell::new(0) };
}

struct Watching;

// SAFETY: everything is the system allocator's; `dealloc` only reads the block first, which is
// still wholly the caller's. (`realloc` is the trait's own: allocate, copy, free.)
unsafe impl GlobalAlloc for Watching {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // SAFETY: the caller's promises, passed on. Zeroed, so every byte can be read later.
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if let Ok(Some(needle)) = NEEDLE.try_with(Cell::get)
            && l.size() >= 32
        {
            for at in 0..=l.size() - 32 {
                // SAFETY: within the block, which `alloc` zeroed, so every byte has a value.
                if (0..32).all(|i| unsafe { p.add(at + i).read_volatile() } == needle[i]) {
                    let _ = SEEN.try_with(|s| s.set(s.get() + 1));
                }
            }
        }
        // SAFETY: the caller's promises, passed on.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Watching = Watching;

/// How many blocks freed while `f` ran (and its answer was dropped) held `needle`.
fn freed_with<T>(needle: [u8; 32], f: impl FnOnce() -> T) -> usize {
    SEEN.set(0);
    NEEDLE.set(Some(needle));
    drop(f());
    NEEDLE.set(None);
    SEEN.get()
}

const DEPTH: usize = 200 * 1024;

/// Zeros the stack below the caller, so that what is found there later is only the callee's.
#[inline(never)]
fn clean() {
    let mut space = [1u8; DEPTH + 8192];
    for b in space.iter_mut() {
        // SAFETY: an exclusive reference; volatile only keeps the write.
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    std::hint::black_box(&space);
}

/// Copies the stack below this function into `out`.
#[inline(never)]
fn copy_below(out: &mut [u8]) {
    let here = 0u8;
    let start = (std::hint::black_box(&raw const here).addr() & !7) - out.len();
    let mut i = 0;
    while i < out.len() {
        let p = std::ptr::with_exposed_provenance::<u8>(start + i);
        // SAFETY: `clean` has just had this part of the thread's stack mapped and written.
        out[i] = unsafe { p.read_volatile() };
        i += 1;
    }
}

/// What the stack held after `f`.
fn stack_after<T>(f: impl FnOnce() -> T) -> Vec<u8> {
    let mut out = vec![0u8; DEPTH];
    clean();
    let answer = f();
    copy_below(&mut out);
    drop(answer);
    out
}

/// The 200 bytes that start with `needle`, if it is there.
fn find(stack: &[u8], needle: &[u8]) -> Option<[u8; 200]> {
    let at = stack.windows(needle.len()).position(|w| w == needle)?;
    stack.get(at..at + 200)?.try_into().ok()
}

/// Keccak-f[1600] run backwards (every step of it can be undone): the state it started from.
fn keccak_back(state: &[u8; 200]) -> [u8; 200] {
    const ROT: [u32; 25] = [
        0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56,
        14,
    ];
    // The round constants, from FIPS 202's algorithm 5 (an 8-bit shift register).
    let mut rc = [0u64; 24];
    let mut r = 1u16;
    for c in &mut rc {
        for j in 0..7 {
            if r & 1 == 1 {
                *c |= 1 << ((1u32 << j) - 1);
            }
            r <<= 1;
            if r & 0x100 != 0 {
                r ^= 0x171;
            }
        }
    }
    let mut a: [u64; 25] =
        core::array::from_fn(|i| u64::from_le_bytes(state[8 * i..8 * i + 8].try_into().unwrap()));
    for c in rc.iter().rev() {
        a[0] ^= c;
        // χ four times over changes nothing, so three times undoes one.
        for _ in 0..3 {
            let b = a;
            for y in 0..5 {
                for x in 0..5 {
                    a[x + 5 * y] =
                        b[x + 5 * y] ^ (!b[(x + 1) % 5 + 5 * y] & b[(x + 2) % 5 + 5 * y]);
                }
            }
        }
        let b = a;
        for x in 0..5 {
            for y in 0..5 {
                a[x + 5 * y] = b[y + 5 * ((2 * x + 3 * y) % 5)].rotate_right(ROT[x + 5 * y]);
            }
        }
        // θ 192 times over changes nothing, so 191 times undoes one.
        for _ in 0..191 {
            let c: [u64; 5] =
                core::array::from_fn(|x| a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20]);
            for x in 0..5 {
                for y in 0..5 {
                    a[x + 5 * y] ^= c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
                }
            }
        }
    }
    let mut out = [0u8; 200];
    for (o, w) in out.chunks_mut(8).zip(a) {
        o.copy_from_slice(&w.to_le_bytes());
    }
    out
}

#[test]
fn keccak_runs_backwards() {
    let mut zero_permuted = [0u8; 200];
    // SHAKE256 of nothing starts from 0x1f, then zeros, then 0x80 at byte 135.
    let mut s = Shake256::new();
    s.squeeze(&mut zero_permuted[..136]);
    // Only 136 bytes come out this way; read the whole state instead.
    // SAFETY: a `Shake256` begins with its 200-byte state or holds it whole somewhere inside.
    let raw = unsafe { core::slice::from_raw_parts((&raw const s).cast::<u8>(), 200) };
    let before = keccak_back(raw.try_into().unwrap());
    let mut want = [0u8; 200];
    want[0] = 0x1f;
    want[135] = 0x80;
    assert_eq!(before, want, "this test's own inverse is wrong (or the state isn't first)");
}

const Q: u32 = 3329;

fn power(mut a: u32, mut e: u32) -> u32 {
    let mut r = 1;
    while e > 0 {
        if e & 1 == 1 {
            r = r * a % Q;
        }
        a = a * a % Q;
        e >>= 1;
    }
    r
}

/// Secret polynomial number `n` made from `seed`, in the NTT domain (FIPS 203, algorithms 8, 9).
fn secret_poly(seed: &[u8], n: u8) -> [u32; 256] {
    let mut input = seed.to_vec();
    input.push(n);
    let mut b = [0u8; 128];
    Shake256::digest(&input, &mut b);
    let bit = |i: usize| u32::from(b[i / 8] >> (i % 8) & 1);
    let mut f: [u32; 256] = core::array::from_fn(|i| {
        (bit(4 * i) + bit(4 * i + 1) + Q - bit(4 * i + 2) - bit(4 * i + 3)) % Q
    });
    let (mut i, mut len) = (1u32, 128);
    while len >= 2 {
        for start in (0..256).step_by(2 * len) {
            let zeta = power(17, i.reverse_bits() >> 25);
            i += 1;
            for j in start..start + len {
                let t = zeta * f[j + len] % Q;
                f[j + len] = (f[j] + Q - t) % Q;
                f[j] = (f[j] + t) % Q;
            }
        }
        len /= 2;
    }
    f
}

fn first_words(f: &[u32; 256]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (o, w) in out.chunks_mut(4).zip(f) {
        o.copy_from_slice(&w.to_ne_bytes());
    }
    out
}

fn hash_512(a: &[u8], b: &[u8]) -> [u8; 64] {
    let mut h = Sha3_512::new();
    h.update(a);
    h.update(b);
    h.finish()
}

const D: [u8; 32] = [0x5a; 32];
const Z: [u8; 32] = [0xc3; 32];

#[test]
fn ml_kem_keygen_frees_no_copy_of_the_key() {
    let (_, dk) = ml_kem::keygen(ML_KEM_768, &D, &Z);
    let key: [u8; 32] = dk.as_bytes()[..32].try_into().unwrap();
    // The control: a key only made from its bytes and dropped leaves nothing.
    let bytes = dk.as_bytes().to_vec();
    assert_eq!(freed_with(key, || DecapsulationKey::from_bytes(ML_KEM_768, &bytes)), 0);
    let n = freed_with(key, || ml_kem::keygen(ML_KEM_768, &D, &Z));
    assert_eq!(n, 0, "{n} freed blocks held the decapsulation key, unwiped");
}

#[test]
fn ml_kem_keygen_frees_no_secret_vector() {
    let s = first_words(&secret_poly(&hash_512(&D, &[3])[32..], 0));
    let n = freed_with(s, || ml_kem::keygen(ML_KEM_768, &D, &Z));
    assert_eq!(n, 0, "{n} freed blocks held the secret vector s, unwiped");
}

#[test]
fn ml_kem_encapsulate_frees_no_secret_vector() {
    let (ek, dk) = ml_kem::keygen(ML_KEM_768, &D, &Z);
    let m = [0x77u8; 32];
    let y = first_words(&secret_poly(&hash_512(&m, &Sha3_256::digest(&ek))[32..], 0));
    let (c, _) = ml_kem::encapsulate(ML_KEM_768, &ek, &m).unwrap();
    let n = freed_with(y, || ml_kem::encapsulate(ML_KEM_768, &ek, &m));
    let also = freed_with(y, || dk.decapsulate(&c));
    assert_eq!((n, also), (0, 0), "freed blocks held y (encapsulating, decapsulating), unwiped");
}

#[test]
fn ml_kem_keygen_leaves_no_seed_on_the_stack() {
    let sigma: [u8; 32] = hash_512(&D, &[3])[32..].try_into().unwrap();
    let stack = stack_after(|| ml_kem::keygen(ML_KEM_768, &D, &Z));
    for n in 0..6u8 {
        let mut out = [0u8; 128];
        Shake256::digest(&[&sigma[..], &[n]].concat(), &mut out);
        if let Some(state) = find(&stack, &out) {
            let back = keccak_back(&state)[..32] == sigma;
            panic!("SHAKE256's state for noise {n} is left; the secret seed comes back: {back}");
        }
    }
}

#[test]
fn ml_kem_leaves_no_secret_vector_on_the_stack() {
    let sigma = &hash_512(&D, &[3])[32..];
    let (ek, dk) = ml_kem::keygen(ML_KEM_768, &D, &Z);
    let (c, _) = ml_kem::encapsulate(ML_KEM_768, &ek, &[9; 32]).unwrap();
    let making = stack_after(|| ml_kem::keygen(ML_KEM_768, &D, &Z));
    let using = stack_after(|| dk.decapsulate(&c));
    // Polynomials 0 to 2 are the secret s; 3 to 5 the error e, which gives s away.
    let left = |stack: &[u8]| -> Vec<u8> {
        (0..6).filter(|n| find(stack, &first_words(&secret_poly(sigma, *n))).is_some()).collect()
    };
    assert_eq!((left(&making), left(&using)), (vec![], vec![]), "left by keygen, by decapsulate");
}

#[test]
fn ml_kem_decapsulate_leaves_no_rejection_secret_on_the_stack() {
    let (ek, dk) = ml_kem::keygen(ML_KEM_768, &D, &Z);
    let (c, k) = ml_kem::encapsulate(ML_KEM_768, &ek, &[9; 32]).unwrap();
    // The answer a rejection would have given, which tells a rejection from an acceptance.
    let mut would = [0u8; 136];
    Shake256::digest(&[&Z[..], &c].concat(), &mut would);
    assert_ne!(k[..], would[..32]);
    let stack = stack_after(|| dk.decapsulate(&c));
    assert!(find(&stack, &would).is_none(), "SHAKE256(z, c)'s state is left");
}

#[test]
fn slhdsa_leaves_no_seed_on_the_stack() {
    let (seed, prf, public) = ([0x11u8; 32], [0x22u8; 32], [0x33u8; 32]);
    let key = slhdsa::SecretKey::from_seeds(&seed, &prf, &public);
    let bytes = Box::new(*key.to_bytes());
    let mut found = Vec::new();
    let loading = stack_after(|| slhdsa::SecretKey::from_bytes(&bytes).is_some());
    if find(&loading, &seed).is_some() {
        found.push("from_bytes leaves SK.seed");
    }
    let signing = stack_after(|| key.sign(b"manifest", &[]));
    for (what, stack) in [("from_bytes", &loading), ("sign", &signing)] {
        for at in (0..stack.len() - 200).step_by(8) {
            if stack[at..at + 8] == [0; 8] || stack[at + 192..at + 200] == [0; 8] {
                continue;
            }
            let before = keccak_back(stack[at..at + 200].try_into().unwrap());
            if before[64..96] == seed {
                found.push(what);
            }
            if before[..32] == prf {
                found.push("PRF_msg");
            }
        }
    }
    assert!(found.is_empty(), "{found:?}");
}
