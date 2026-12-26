// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! The timing tests (note 0039, section 6): does how long our cryptography takes depend on the
//! secret it is given?
//!
//! If it did, someone who could time it (another program on the same machine, or a server at the
//! other end of a connection) could learn the secret a little at a time. The code is written so
//! that it shouldn't; this measures whether that is true of the machine code the compiler made.
//!
//! The method is "dudect"'s (Reparaz, Balasch and Verbauwhede, "Dude, is my code constant
//! time?", 2017). Each function is timed many thousands of times, on two **classes** of secret
//! mixed at random: one always the same (and as odd as possible, such as all zeros), the other
//! different every time. If the time doesn't depend on the secret, both classes' times come from
//! one distribution. **Welch's t-test** says how sure we can be that they don't: it divides the
//! difference between the two averages by how far chance alone would move it. That number, `t`,
//! stays near 0 when there is nothing to find, however long we measure, and grows and grows
//! when there is a difference, however small.
//!
//! What this can't show: that there is no leak, only that there is none this many measurements
//! can see on this processor. And two **controls** leak on purpose: if the test doesn't catch
//! them, it isn't measuring anything, and fails.
//!
//! Left out: checking signatures and certificates (everything there is public), Argon2id (its
//! second half reads memory by the password's hash, by design: RFC 9106), and signing with
//! SLH-DSA (seconds for each signature, and what it branches on ends up in the signature).
//!
//! Run with `cargo xtask timing`, on a machine doing nothing else.
//! - `PBR_TIMING_SECONDS` (6): how long to measure each function.
//! - `PBR_TIMING_ONLY`: only those whose name contains this.
//! - `PBR_TIMING_SETTLE`: wait for the secret's copy to reach the cache before the clock starts.

use pbr_crypto::aes::{AesGcm, AesSiv};
use pbr_crypto::hmac::Hmac;
use pbr_crypto::ml_kem::{self, DecapsulationKey, ML_KEM_768, ML_KEM_1024};
use pbr_crypto::sha2::Sha256;
use pbr_crypto::{chacha20, ecc, ed25519, poly1305, x25519};
use std::hint::black_box;
use std::time::{Duration, Instant};

/// How large `t` must be, in every round, to call it a leak. Chance alone passes 5 about once
/// in two million tries.
const SURE: f64 = 5.0;
/// Each function is measured this many times over, separately, and must fail every time: a
/// disturbance, such as the machine starting something else, comes and goes, and a leak stays.
const ROUNDS: usize = 3;
/// Secrets are made ready this many at a time, so that making them isn't timed.
const BATCH: usize = 500;
/// The largest secret used here, in bytes (ML-KEM-1024's decapsulation key is 3168).
const LARGEST: usize = 4096;

/// A small random-number generator (xorshift64*), so that a run can be repeated. Not for keys.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| (self.next() >> 56) as u8).collect()
    }

    fn array<const N: usize>(&mut self) -> [u8; N] {
        core::array::from_fn(|_| (self.next() >> 56) as u8)
    }
}

/// The processor's finest clock. The fences around it stop the processor, which runs
/// instructions out of order, from moving the work being timed past the reading.
#[cfg(target_arch = "x86_64")]
fn ticks() -> u64 {
    use core::arch::x86_64::{_mm_lfence, _rdtsc};
    // SAFETY: both instructions only read a counter and wait, and every x86-64 has them.
    unsafe {
        _mm_lfence();
        let t = _rdtsc();
        _mm_lfence();
        t
    }
}

/// See above.
#[cfg(target_arch = "aarch64")]
fn ticks() -> u64 {
    let t: u64;
    // SAFETY: reads the generic timer's counter, which host systems let programs do.
    unsafe {
        core::arch::asm!("isb", "mrs {}, cntvct_el0", "isb", out(reg) t, options(nomem, nostack))
    };
    t
}

/// Waits until everything written so far has reached the cache. The fences in [`ticks`] stop later
/// instructions from starting early, but a processor counts a write as done once it is in a queue
/// on its way out, and goes on emptying the queue while the next work runs.
fn settle() {
    // SAFETY: these only wait.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::x86_64::_mm_mfence();
    }
    // SAFETY: as above.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// The average and spread of one class's times, kept up to date a time at a time (Welford's
/// method), so that millions needn't be stored.
#[derive(Clone, Copy, Default)]
struct Times {
    count: f64,
    average: f64,
    squares: f64,
}

impl Times {
    fn add(&mut self, time: f64) {
        self.count += 1.0;
        let off = time - self.average;
        self.average += off / self.count;
        self.squares += off * (time - self.average);
    }
}

/// Welch's t for two classes.
fn t_value([a, b]: [Times; 2]) -> f64 {
    if a.count < 100.0 || b.count < 100.0 {
        return 0.0;
    }
    let chance = |s: Times| s.squares / (s.count - 1.0) / s.count;
    let spread = (chance(a) + chance(b)).sqrt();
    if spread == 0.0 { 0.0 } else { (a.average - b.average) / spread }
}

/// Makes a secret: of the random class if given `true`, else of the fixed one.
type MakeSecret = dyn FnMut(&mut Rng, bool) -> Vec<u8>;
/// Uses a secret: what is timed.
type Work = dyn Fn(&[u8]);

/// How much of the slow end is left out, as fractions kept. An interrupt in the middle makes a
/// time enormous and drowns small differences, so `t` is worked out several times, leaving out
/// the slowest 0%, 1%, 10%, 25% and 50%. The cuts are the same for both classes.
const KEPT: [f64; 5] = [1.0, 0.99, 0.9, 0.75, 0.5];

/// Which of [`KEPT`] the size of a difference is given for: without the slowest tenth.
const SIZE_OF: usize = 2;

/// One round of measuring: `t` for each of [`KEPT`], how much longer the fixed secret took than the
/// random ones (in the clock's ticks), and how many times were taken.
fn round(
    rng: &mut Rng,
    length: Duration,
    secret: &mut MakeSecret,
    work: &Work,
) -> ([f64; KEPT.len()], f64, usize) {
    let mut classes = [[Times::default(); 2]; KEPT.len()];
    let mut cuts: Option<[u64; KEPT.len()]> = None;
    let mut count = 0;
    // Every secret is copied here before it is used, so that both classes are read from the
    // same memory, already in the processor's cache.
    let mut buffer = [0u8; LARGEST];
    let drain = std::env::var_os("PBR_TIMING_SETTLE").is_some();
    let until = Instant::now() + length;
    while Instant::now() < until {
        // The secrets wait side by side in one list. If each were left where `secret` made it, a
        // class made in more steps than the other would lie elsewhere in memory, and how long the
        // copy above takes to finish, which runs on into what is timed, would tell them apart.
        let mut secrets = Vec::new();
        let randoms: Vec<bool> = (0..BATCH)
            .map(|_| {
                let random = rng.next() >> 63 == 1;
                secrets.extend_from_slice(&secret(rng, random));
                random
            })
            .collect();
        let len = secrets.len() / BATCH;
        let times: Vec<u64> = secrets
            .chunks_exact(len)
            .map(|s| {
                buffer[..len].copy_from_slice(s);
                let s = black_box(&buffer[..len]);
                if drain {
                    settle();
                }
                let start = ticks();
                work(s);
                ticks().wrapping_sub(start)
            })
            .collect();
        // The first batch only warms up the caches and says where to cut.
        let Some(cuts) = cuts else {
            let mut sorted = times;
            sorted.sort_unstable();
            cuts = Some(KEPT.map(|k| match k {
                1.0 => u64::MAX,
                _ => sorted[(k * BATCH as f64) as usize],
            }));
            continue;
        };
        for (random, time) in randoms.iter().zip(times) {
            for (class, cut) in classes.iter_mut().zip(cuts) {
                if time <= cut {
                    class[usize::from(*random)].add(time as f64);
                }
            }
        }
        count += BATCH;
    }
    let [fixed, random] = classes[SIZE_OF];
    (classes.map(t_value), fixed.average - random.average, count)
}

/// Whether one place in every round's results is over [`SURE`], always in the same direction.
fn leaks(rounds: &[[f64; KEPT.len()]]) -> bool {
    (0..KEPT.len())
        .any(|i| rounds.iter().all(|t| t[i] > SURE) || rounds.iter().all(|t| t[i] < -SURE))
}

/// One function to measure.
struct Subject {
    name: &'static str,
    /// Whether it leaks on purpose.
    control: bool,
    /// Makes a secret: of the random class if `true`, else of the fixed one.
    secret: Box<MakeSecret>,
    /// Uses it. (Nothing is returned: results go to `black_box`, which the compiler must
    /// suppose reads them, so that it can't leave the work out.)
    work: Box<Work>,
}

fn subject(
    name: &'static str,
    secret: impl FnMut(&mut Rng, bool) -> Vec<u8> + 'static,
    work: impl Fn(&[u8]) + 'static,
) -> Subject {
    Subject { name, control: false, secret: Box::new(secret), work: Box::new(work) }
}

/// A secret of `N` bytes: all zeros, or random.
fn zeros_or_random<const N: usize>(rng: &mut Rng, random: bool) -> Vec<u8> {
    if random { rng.bytes(N) } else { vec![0; N] }
}

/// A private key for a curve: the number 1, or a random one. (A random one below 2^(8N − 1) is
/// always less than the curve's order.)
fn one_or_random<const N: usize>(rng: &mut Rng, random: bool) -> Vec<u8> {
    let mut key = zeros_or_random::<N>(rng, random);
    key[0] &= 0x7f;
    key[N - 1] |= 1;
    key
}

/// The first `N` bytes of a secret.
fn first<const N: usize>(s: &[u8]) -> [u8; N] {
    s[..N].try_into().expect("the secret is long enough")
}

/// P-256's largest private key: the curve's order, less 1.
const P256_LARGEST_KEY: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, //
    0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63, 0x25, 0x50,
];

/// The two controls: what everything else here must not do.
fn controls() -> [Subject; 2] {
    // Compares a tag as `==` might, stopping at the first difference: random guesses stop at
    // once, right ones at the end.
    let mut early = subject("control: comparing until a difference", zeros_or_random::<16>, |s| {
        for _ in 0..16 {
            let mut same = true;
            for byte in s {
                if black_box(*byte) != 0 {
                    same = false;
                    break;
                }
            }
            black_box(same);
        }
    });
    // Raises to a secret power, multiplying only where the exponent has a 1.
    let mut power = subject("control: multiplying where a bit is 1", zeros_or_random::<32>, |s| {
        let mut x = 3u64;
        for byte in s {
            for bit in 0..8 {
                x = black_box(x.wrapping_mul(x));
                if black_box(byte >> bit) & 1 == 1 {
                    x = black_box(x.wrapping_mul(3) % 0xffff_fffb);
                }
            }
        }
        black_box(x);
    });
    early.control = true;
    power.control = true;
    [early, power]
}

fn subjects(rng: &mut Rng) -> Vec<Subject> {
    let mut all = Vec::from(controls());

    // Comparing tags: the right one, or a random one.
    let tag = rng.array::<16>();
    all.push(subject(
        "equal, a right tag or a wrong one",
        move |rng, random| if random { rng.bytes(16) } else { tag.to_vec() },
        move |s| {
            for _ in 0..64 {
                black_box(poly1305::equal(black_box(s), black_box(&tag)));
            }
        },
    ));

    // Ciphers and keyed hashes, over 256 bytes of message.
    all.push(subject("ChaCha20-Poly1305, the key", zeros_or_random::<32>, |s| {
        let mut data = [0x5a; 256];
        black_box(poly1305::seal(&first(s), &[1; 12], b"header", &mut data));
    }));
    // The same with an ordinary fixed key, and with a secret it never uses: see Poly1305, below.
    all.push(subject(
        "ChaCha20-Poly1305, one ordinary key",
        |rng, random| {
            if random { rng.bytes(32) } else { (1..=32u8).map(|i| i.wrapping_mul(0x9d)).collect() }
        },
        |s| {
            let mut data = [0x5a; 256];
            black_box(poly1305::seal(&first(s), &[1; 12], b"header", &mut data));
        },
    ));
    all.push(subject("ChaCha20-Poly1305, a secret it doesn't use", zeros_or_random::<32>, |s| {
        black_box(s);
        let mut data = [0x5a; 256];
        let key = black_box(&[0x9d; 32]);
        black_box(poly1305::seal(key, &[1; 12], b"header", &mut data));
    }));
    all.push(subject("ChaCha20, the key", zeros_or_random::<32>, |s| {
        let mut data = [0x5a; 256];
        chacha20::xor(&first(s), 1, &[1; 12], &mut data);
        black_box(data);
    }));
    all.push(subject("Poly1305, the key", zeros_or_random::<32>, |s| {
        black_box(poly1305::poly1305(&first(s), &[0xff; 256]));
    }));
    // The same with an ordinary key as the fixed one. A processor may treat zeros in a way of its
    // own (some don't write out a line of zeros over zeros): if only the subject above shows a
    // difference, it is that, and says nothing of real keys.
    all.push(subject(
        "Poly1305, one ordinary key or others",
        |rng, random| {
            if random { rng.bytes(32) } else { (1..=32u8).map(|i| i.wrapping_mul(0x9d)).collect() }
        },
        |s| {
            black_box(poly1305::poly1305(&first(s), &[0xff; 256]));
        },
    ));
    // And with the secret handed over but never used: Poly1305 with a key of its own. Nothing in
    // what is timed can depend on the secret, so a difference here is the measuring's own.
    all.push(subject("Poly1305, a secret it doesn't use", zeros_or_random::<32>, |s| {
        black_box(s);
        black_box(poly1305::poly1305(black_box(&[0x9d; 32]), &[0xff; 256]));
    }));
    all.push(subject("HMAC-SHA-256, the key", zeros_or_random::<32>, |s| {
        black_box(Hmac::<Sha256>::mac(s, &[0x5a; 256]));
    }));
    if pbr_crypto::aes::fast() {
        all.push(subject("AES-256-GCM, instructions, the key", zeros_or_random::<32>, |s| {
            let mut data = [0x5a; 256];
            let aes = AesGcm::new(s).expect("a 32-byte key");
            black_box(aes.seal(&[1; 12], b"header", &mut data));
        }));
    } else {
        println!("AES's instructions aren't measured: this processor has none we use");
    }
    all.push(subject("AES-128-GCM, software, the key", zeros_or_random::<16>, |s| {
        let mut data = [0x5a; 64];
        let aes = AesGcm::software(s).expect("a 16-byte key");
        black_box(aes.seal(&[1; 12], b"header", &mut data));
    }));
    all.push(subject("AES-SIV, software, the key", zeros_or_random::<32>, |s| {
        let mut data = [0x5a; 32];
        let aes = AesSiv::software(s).expect("a 32-byte key");
        black_box(aes.seal(&[b"header"], &mut data));
    }));

    // Whether a private key is below the curve's order: n - 1, which is equal to n for 31 bytes,
    // or a random key, which differs in the first.
    all.push(subject(
        "P-256, checking the private key's range",
        |rng, random| {
            let mut key = rng.bytes(32);
            if !random {
                key.copy_from_slice(&P256_LARGEST_KEY);
            }
            key
        },
        |s| {
            for _ in 0..16 {
                black_box(ecc::p256::SecretKey::from_bytes(&first(black_box(s))));
            }
        },
    ));

    // Key exchange on the curves, with one other side.
    let theirs = x25519::SecretKey::from_bytes(&rng.array()).public_key();
    all.push(subject("X25519, the private key", zeros_or_random::<32>, move |s| {
        black_box(x25519::SecretKey::from_bytes(&first(s)).agree(&theirs));
    }));
    let key = ecc::p256::SecretKey::from_bytes(&first(&one_or_random::<32>(rng, true)));
    let theirs = key.expect("in range").public_key();
    all.push(subject("P-256, the private key", one_or_random::<32>, move |s| {
        let key = ecc::p256::SecretKey::from_bytes(&first(s)).expect("in range");
        black_box(key.agree(&theirs));
    }));
    let key = ecc::p384::SecretKey::from_bytes(&first(&one_or_random::<48>(rng, true)));
    let theirs = key.expect("in range").public_key();
    all.push(subject("P-384, the private key", one_or_random::<48>, move |s| {
        let key = ecc::p384::SecretKey::from_bytes(&first(s)).expect("in range");
        black_box(key.agree(&theirs));
    }));
    all.push(subject("Ed25519 signing, the private key", zeros_or_random::<32>, |s| {
        black_box(ed25519::SecretKey::from_seed(&first(s)).sign(b"a message"));
    }));

    // ML-KEM, always with one public key: its matrix is made by throwing away numbers that are
    // too large, which takes longer for some keys than others, and is public.
    let (ek, dk) = ml_kem::keygen(ML_KEM_768, &rng.array(), &rng.array());
    let dk = dk.as_bytes().to_vec();
    let to = ek.clone();
    all.push(subject("ML-KEM-768 encapsulating, the message", zeros_or_random::<32>, move |s| {
        black_box(ml_kem::encapsulate(ML_KEM_768, &to, &first(s)));
    }));
    // Real ciphertexts, or the same with one bit changed. If these could be told apart, an
    // attacker could find the key by sending changed ones.
    let (to, key) = (ek.clone(), dk.clone());
    all.push(subject(
        "ML-KEM-768 decapsulating, real or forged",
        move |rng, forged| {
            let (mut c, _) = ml_kem::encapsulate(ML_KEM_768, &to, &rng.array()).expect("our key");
            let (at, bit) = (rng.next() as usize % c.len(), rng.next() % 8);
            c[at] ^= u8::from(forged) << bit;
            c
        },
        move |s| {
            let key = DecapsulationKey::from_bytes(ML_KEM_768, &key).expect("our key");
            black_box(key.decapsulate(s));
        },
    ));
    // The key's secret vector: all zeros, or random numbers below q (3329), two to three bytes.
    let (c, _) = ml_kem::encapsulate(ML_KEM_768, &ek, &rng.array()).expect("our key");
    all.push(subject(
        "ML-KEM-768 decapsulating, the private key",
        move |rng, random| {
            let mut key = dk.clone();
            for three in key[..384 * 3].chunks_exact_mut(3) {
                let mut number = || if random { (rng.next() >> 32) as u32 % 3329 } else { 0 };
                let two = number() | number() << 12;
                three.copy_from_slice(&two.to_le_bytes()[..3]);
            }
            key
        },
        move |s| {
            let key = DecapsulationKey::from_bytes(ML_KEM_768, s).expect("only its secret changed");
            black_box(key.decapsulate(&c));
        },
    ));
    let (to, _) = ml_kem::keygen(ML_KEM_1024, &rng.array(), &rng.array());
    all.push(subject("ML-KEM-1024 encapsulating, the message", zeros_or_random::<32>, move |s| {
        black_box(ml_kem::encapsulate(ML_KEM_1024, &to, &first(s)));
    }));
    all
}

#[test]
#[ignore = "takes minutes, on a quiet machine: cargo xtask timing"]
fn times_do_not_depend_on_secrets() {
    let seconds: f64 = std::env::var("PBR_TIMING_SECONDS")
        .map_or(6.0, |s| s.parse().expect("PBR_TIMING_SECONDS is a number"));
    let only = std::env::var("PBR_TIMING_ONLY").unwrap_or_default();
    // A new seed each run, printed so that a run can be looked into.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let seed = now.expect("the clock is set").as_nanos() as u64 | 1;
    println!("seed {seed}; {seconds} s each; a leak is |t| over {SURE} in every round");
    let mut rng = Rng(seed);
    let mut wrong = Vec::new();
    for mut s in subjects(&mut rng) {
        if !s.control && !s.name.contains(&only) {
            continue;
        }
        // (A control's leak shows within a fraction of a second.)
        let seconds = if s.control { seconds.min(1.0) } else { seconds };
        let length = Duration::from_secs_f64(seconds / ROUNDS as f64);
        let (mut rounds, mut sizes) = (Vec::new(), Vec::new());
        let mut count = 0;
        for _ in 0..ROUNDS {
            let (t, size, n) = round(&mut rng, length, &mut *s.secret, &*s.work);
            rounds.push(t);
            sizes.push(size);
            count += n;
        }
        let leaking = leaks(&rounds);
        // The largest of each round.
        let largest = |t: &[f64; KEPT.len()]| t.iter().fold(0f64, |a, b| a.max(b.abs()));
        // And the rounds together, with their sign, at the cut where that is largest: a difference
        // too small to pass in every round adds up here if it is always the same way, and chance
        // cancels out. (Each round's `t` varies by 1 by chance, so their sum does by the square
        // root of how many there are.)
        let together = (0..KEPT.len())
            .map(|i| rounds.iter().map(|t| t[i]).sum::<f64>() / (ROUNDS as f64).sqrt())
            .fold(0f64, |a, b| if b.abs() > a.abs() { b } else { a });
        let worst: Vec<String> = rounds.iter().map(|t| format!("{:.1}", largest(t))).collect();
        println!(
            "{:<43} {:>9} times, largest t {:>14}, together {together:+.1}: {}",
            s.name,
            count,
            worst.join(" "),
            if leaking { "LEAKS" } else { "nothing found" }
        );
        if leaking != s.control {
            wrong.push(s.name);
        }
        // Everything there is to know about a round over the line, even if the others weren't: it
        // may be chance, or a leak almost too small to see.
        if !s.control && rounds.iter().any(|t| largest(t) > SURE) {
            for (t, size) in rounds.iter().zip(&sizes) {
                println!("    t, keeping {KEPT:?}: {t:.1?}; fixed - random: {size:+.4} ticks");
            }
        }
    }
    assert!(wrong.is_empty(), "leaks found (or controls missed): {wrong:?}");
}
