// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Each algorithm against its standard's own test vectors, then against an independent
//! implementation on many random inputs: Python's `hashlib` for hashes, OpenSSL for ciphers
//! (note 0039, section 6). A cross-check whose tool isn't installed says so and is skipped.

use crate::chacha20;
use crate::poly1305;
use crate::sha2::{Sha256, Sha384, Sha512};
use crate::sha3::{Sha3_256, Sha3_512, Shake128, Shake256};
use std::format;
use std::process::{Command, Stdio};
use std::string::String;
use std::vec::Vec;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    let s: String = s.split_whitespace().collect();
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

/// A small, fixed-seed generator for test inputs (not for anything secret).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

/// Runs `program` with `args`, giving it `input`; its output, or `None` if it isn't installed.
fn run(program: &str, args: &[&str], input: &[u8]) -> Option<Vec<u8>> {
    use std::io::Write;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .ok()?;
    // The input is written from a thread of its own: a program that answers as it reads would
    // otherwise fill its output pipe while this side is still writing, and both would wait.
    let mut stdin = child.stdin.take()?;
    let input = input.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let out = child.wait_with_output().ok()?;
    writer.join().ok()?;
    assert!(out.status.success(), "{program} {args:?} failed");
    Some(out.stdout)
}

// ---- SHA-256 -----------------------------------------------------------------------------

#[test]
fn sha256_known_answers() {
    // FIPS 180-4's examples (from NIST's "Cryptographic Standards and Guidelines" pages).
    let cases: [(&[u8], &str); 3] = [
        (b"abc", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
        (b"", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
        (
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
    ];
    for (msg, want) in cases {
        assert_eq!(hex(&Sha256::digest(msg)), want);
    }
    // A million "a"s, given in uneven pieces.
    let mut h = Sha256::new();
    let piece = [b'a'; 997];
    let mut left = 1_000_000;
    while left > 0 {
        let n = left.min(piece.len());
        h.update(&piece[..n]);
        left -= n;
    }
    assert_eq!(
        hex(&h.finish()),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
}

#[test]
fn sha256_every_length_around_the_padding_and_in_pieces() {
    let mut rng = Rng(0x5eed_51a2);
    let data = rng.bytes(300);
    for len in 0..=200 {
        let whole = Sha256::digest(&data[..len]);
        let mut h = Sha256::new();
        for chunk in data[..len].chunks(1 + len % 7) {
            h.update(chunk);
        }
        assert_eq!(h.finish(), whole, "length {len} in pieces");
    }
}

#[test]
fn sha256_against_python() {
    let mut rng = Rng(0xc0ff_ee11);
    let inputs: Vec<Vec<u8>> = (0..200).map(|i| rng.bytes((i * 37) % 2000)).collect();
    // One Python run hashes them all: each input as a hex line, each answer a hex line.
    let script = "import sys,hashlib\nfor l in sys.stdin:\n print(hashlib.sha256(bytes.fromhex(l.strip())).hexdigest())";
    let lines: String = inputs.iter().map(|i| hex(i) + "\n").collect();
    let Some(out) = run("python3", &["-I", "-c", script], lines.as_bytes()) else {
        std::eprintln!("skipped: no python3");
        return;
    };
    let answers = String::from_utf8(out).unwrap();
    for (input, want) in inputs.iter().zip(answers.lines()) {
        assert_eq!(hex(&Sha256::digest(input)), want);
    }
    assert_eq!(answers.lines().count(), inputs.len());
}

// ---- ChaCha20 ----------------------------------------------------------------------------

#[test]
fn chacha20_known_answers() {
    // RFC 8439, section 2.3.2: the block function.
    let key: [u8; 32] = core::array::from_fn(|i| i as u8);
    let nonce = [0, 0, 0, 9, 0, 0, 0, 0x4a, 0, 0, 0, 0];
    let want = unhex(
        "10f1e7e4d13b5915500fdd1fa32071c4c7d1f4c733c068030422aa9ac3d46c4e
         d2826446079faa0914c2d705d98b02a2b5129cd1de164eb9cbd083e8a2503c4e",
    );
    assert_eq!(&chacha20::block(&key, 1, &nonce)[..], &want[..]);
    // Section 2.4.2: encrypting the "sunscreen" text, from block 1.
    let nonce = [0, 0, 0, 0, 0, 0, 0, 0x4a, 0, 0, 0, 0];
    let mut text = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.".to_vec();
    chacha20::xor(&key, 1, &nonce, &mut text);
    let want = unhex(
        "6e2e359a2568f98041ba0728dd0d6981e97e7aec1d4360c20a27afccfd9fae0b
         f91b65c5524733ab8f593dabcd62b3571639d624e65152ab8f530c359f0861d8
         07ca0dbf500d6a6156a38e088a22b65e52bc514d16ccf806818ce91ab7793736
         5af90bbf74a35be6b40b8eedf2785e42874d",
    );
    assert_eq!(text, want);
}

#[test]
fn chacha20_against_openssl() {
    let mut rng = Rng(0x0dd_ba11);
    for round in 0..40 {
        let key: [u8; 32] = rng.bytes(32).try_into().unwrap();
        let nonce: [u8; 12] = rng.bytes(12).try_into().unwrap();
        let counter = (rng.next() as u32) % 1000;
        let data = rng.bytes((round * 53) % 1500 + 1);
        // OpenSSL's ChaCha20 takes a 16-byte "IV": the 32-bit counter (little-endian), then the
        // nonce.
        let mut iv = counter.to_le_bytes().to_vec();
        iv.extend_from_slice(&nonce);
        let args = ["enc", "-chacha20", "-K", &hex(&key), "-iv", &hex(&iv)];
        let Some(want) = run("openssl", &args, &data) else {
            std::eprintln!("skipped: no openssl");
            return;
        };
        let mut got = data.clone();
        chacha20::xor(&key, counter, &nonce, &mut got);
        assert_eq!(got, want, "round {round}");
    }
}

#[test]
fn fast_key_erasure_gives_the_stream_after_the_next_key_and_forgets_the_old() {
    let start = [7u8; 32];
    let mut key = start;
    let mut out = [0u8; 100];
    chacha20::fast_key_erasure(&mut key, &mut out);
    // The output is the stream under the old key, after the 32 bytes that became the new key.
    let mut stream = std::vec::Vec::new();
    for b in 0..3 {
        stream.extend_from_slice(&chacha20::block(&start, b, &[0; 12]));
    }
    assert_eq!(&key[..], &stream[..32]);
    assert_eq!(&out[..], &stream[32..132]);
    // The next call uses the new key: nothing repeats.
    let mut again = [0u8; 100];
    chacha20::fast_key_erasure(&mut key, &mut again);
    assert_ne!(out, again);
    assert_ne!(&key[..], &stream[..32]);
}

#[test]
fn fast_key_erasure_rekeys_every_run_and_never_repeats_a_block() {
    let mut key = [1u8; 32];
    let mut out = std::vec![0u8; chacha20::RUN * 3 + 10];
    chacha20::fast_key_erasure(&mut key, &mut out);
    // Each run is the stream of a different key, so no 16-byte piece of the output repeats.
    let mut seen = std::collections::BTreeSet::new();
    for piece in out.chunks_exact(16) {
        assert!(seen.insert(piece.to_vec()), "a 16-byte piece repeated");
    }
    // The first run is the same however much more was asked for.
    let mut key2 = [1u8; 32];
    let mut first = std::vec![0u8; chacha20::RUN];
    chacha20::fast_key_erasure(&mut key2, &mut first);
    assert_eq!(first, out[..chacha20::RUN]);
}

#[test]
fn sha512_and_sha384_known_answers() {
    assert_eq!(
        hex(&Sha512::digest(b"abc")),
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
    );
    assert_eq!(
        hex(&Sha384::digest(b"abc")),
        "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
    );
    assert_eq!(
        hex(&Sha512::digest(b"")),
        "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
    );
}

#[test]
fn sha512_and_sha384_against_python_at_every_length_near_the_padding() {
    let mut rng = Rng(0x5512_384a);
    let data = rng.bytes(400);
    let inputs: Vec<Vec<u8>> = (0..=260).map(|n| data[..n].to_vec()).collect();
    let script = "import sys,hashlib\nfor l in sys.stdin:\n b=bytes.fromhex(l.strip()); print(hashlib.sha512(b).hexdigest(), hashlib.sha384(b).hexdigest())";
    let lines: String = inputs.iter().map(|i| hex(i) + "\n").collect();
    let Some(out) = run("python3", &["-I", "-c", script], lines.as_bytes()) else {
        std::eprintln!("skipped: no python3");
        return;
    };
    let answers = String::from_utf8(out).unwrap();
    for (input, line) in inputs.iter().zip(answers.lines()) {
        let (w512, w384) = line.split_once(' ').unwrap();
        // Given in pieces, as a hash of a large file is.
        let mut h = Sha512::new();
        for piece in input.chunks(1 + input.len() % 13) {
            h.update(piece);
        }
        assert_eq!(hex(&h.finish()), w512, "SHA-512 of {} bytes", input.len());
        assert_eq!(hex(&Sha384::digest(input)), w384, "SHA-384 of {} bytes", input.len());
    }
    assert_eq!(answers.lines().count(), inputs.len());
}

#[test]
fn sha3_and_shake_known_answers() {
    // FIPS 202's examples (NIST's "SHA-3 example values").
    assert_eq!(
        hex(&Sha3_256::digest(b"")),
        "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a"
    );
    assert_eq!(
        hex(&Sha3_256::digest(b"abc")),
        "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"
    );
    assert_eq!(
        hex(&Sha3_512::digest(b"abc")),
        "b751850b1a57168a5693cd924b6b096e08f621827444f70d884f5d0240d2712e10e116e9192af3c91a7ec57647e3934057340b4cf408d5a56592f8274eec53f0"
    );
    let mut out = [0u8; 32];
    Shake128::digest(b"", &mut out);
    assert_eq!(hex(&out), "7f9c2ba4e88f827d616045507605853ed73b8093f6efbc88eb1a6eacfa66ef26");
    let mut out = [0u8; 64];
    Shake256::digest(b"", &mut out);
    assert_eq!(
        hex(&out),
        "46b9dd2b0ba88d13233b3feb743eeb243fcd52ea62b81b82b50c27646ed5762fd75dc4ddd8c0f200cb05019d67b592f6fc821c49479ab48640292eacb3b7c4be"
    );
}

#[test]
fn sha3_and_shake_against_python() {
    let mut rng = Rng(0x53a3_0001);
    let data = rng.bytes(700);
    // Lengths around every rate (72, 136, 168) and their multiples.
    let inputs: Vec<Vec<u8>> = (0..=350).step_by(1).map(|n| data[..n].to_vec()).collect();
    let script = "import sys,hashlib\nfor l in sys.stdin:\n b=bytes.fromhex(l.strip()); print(hashlib.sha3_256(b).hexdigest(), hashlib.sha3_512(b).hexdigest(), hashlib.shake_128(b).hexdigest(200), hashlib.shake_256(b).hexdigest(300))";
    let lines: String = inputs.iter().map(|i| hex(i) + "\n").collect();
    let Some(out) = run("python3", &["-I", "-c", script], lines.as_bytes()) else {
        std::eprintln!("skipped: no python3");
        return;
    };
    let answers = String::from_utf8(out).unwrap();
    for (input, line) in inputs.iter().zip(answers.lines()) {
        let w: Vec<&str> = line.split(' ').collect();
        assert_eq!(hex(&Sha3_256::digest(input)), w[0], "SHA3-256 of {}", input.len());
        assert_eq!(hex(&Sha3_512::digest(input)), w[1], "SHA3-512 of {}", input.len());
        // SHAKE squeezed in uneven pieces, which must join up into the same stream.
        let mut s = Shake128::new();
        for piece in input.chunks(1 + input.len() % 11) {
            s.update(piece);
        }
        let mut got = std::vec![0u8; 200];
        let (a, b) = got.split_at_mut(77);
        s.squeeze(a);
        s.squeeze(b);
        assert_eq!(hex(&got), w[2], "SHAKE128 of {}", input.len());
        let mut got = std::vec![0u8; 300];
        Shake256::digest(input, &mut got);
        assert_eq!(hex(&got), w[3], "SHAKE256 of {}", input.len());
    }
    assert_eq!(answers.lines().count(), inputs.len());
}

// ---- Poly1305 and ChaCha20-Poly1305 ------------------------------------------------------

#[test]
fn poly1305_known_answer() {
    // RFC 8439, section 2.5.2.
    let key: [u8; 32] = unhex("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b")
        .try_into()
        .unwrap();
    let tag = poly1305::poly1305(&key, b"Cryptographic Forum Research Group");
    assert_eq!(hex(&tag), "a8061dc1305136c6c22b8baf0c0127a9");
}

#[test]
fn poly1305_against_openssl() {
    let mut rng = Rng(0x9017_1305);
    for round in 0..60 {
        let key: [u8; 32] = rng.bytes(32).try_into().unwrap();
        // Every length near a block's, including 0.
        let msg = rng.bytes(round * 3 % 70 + if round > 50 { 300 } else { 0 });
        let macopt = format!("hexkey:{}", hex(&key));
        let Some(out) = run("openssl", &["mac", "-macopt", &macopt, "Poly1305"], &msg) else {
            std::eprintln!("skipped: no openssl");
            return;
        };
        let want = String::from_utf8(out).unwrap().trim().to_lowercase();
        assert_eq!(hex(&poly1305::poly1305(&key, &msg)), want, "round {round}");
    }
}

/// An independent ChaCha20-Poly1305, written in Python straight from RFC 8439 with whole
/// numbers (nothing shared with the Rust code): answers the ciphertext and tag for each
/// "key nonce aad plaintext" line, all in hex.
const PY_AEAD: &str = r#"
import sys
def rotl(v, c): return ((v << c) & 0xffffffff) | (v >> (32 - c))
def qr(s, a, b, c, d):
    s[a] = (s[a] + s[b]) & 0xffffffff; s[d] = rotl(s[d] ^ s[a], 16)
    s[c] = (s[c] + s[d]) & 0xffffffff; s[b] = rotl(s[b] ^ s[c], 12)
    s[a] = (s[a] + s[b]) & 0xffffffff; s[d] = rotl(s[d] ^ s[a], 8)
    s[c] = (s[c] + s[d]) & 0xffffffff; s[b] = rotl(s[b] ^ s[c], 7)
def block(key, counter, nonce):
    w = lambda b: [int.from_bytes(b[i:i+4], 'little') for i in range(0, len(b), 4)]
    st = [0x61707865, 0x3320646e, 0x79622d32, 0x6b206574] + w(key) + [counter] + w(nonce)
    s = list(st)
    for _ in range(10):
        qr(s,0,4,8,12); qr(s,1,5,9,13); qr(s,2,6,10,14); qr(s,3,7,11,15)
        qr(s,0,5,10,15); qr(s,1,6,11,12); qr(s,2,7,8,13); qr(s,3,4,9,14)
    return b''.join(((s[i] + st[i]) & 0xffffffff).to_bytes(4, 'little') for i in range(16))
def poly(key, msg):
    r = int.from_bytes(key[:16], 'little') & 0x0ffffffc0ffffffc0ffffffc0fffffff
    s = int.from_bytes(key[16:], 'little'); p = (1 << 130) - 5; acc = 0
    for i in range(0, len(msg), 16):
        n = int.from_bytes(msg[i:i+16] + b'\x01', 'little')
        acc = (acc + n) * r % p
    return ((acc + s) % (1 << 128)).to_bytes(16, 'little')
pad = lambda b: b'\x00' * ((16 - len(b) % 16) % 16)
for line in sys.stdin:
    key, nonce, aad, pt = [bytes.fromhex(x) for x in line.split(',')]
    stream = b''.join(block(key, 1 + i, nonce) for i in range(len(pt) // 64 + 1))
    ct = bytes(a ^ b for a, b in zip(pt, stream))
    mac = poly(block(key, 0, nonce)[:32], aad + pad(aad) + ct + pad(ct) + len(aad).to_bytes(8, 'little') + len(ct).to_bytes(8, 'little'))
    print(ct.hex() + ',' + mac.hex())
"#;

#[test]
fn chacha20_poly1305_against_python_and_refusing_any_change() {
    let mut rng = Rng(0xaead_8439);
    // (key, nonce, associated data, plaintext)
    type Case = (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>);
    let cases: Vec<Case> = (0..40)
        .map(|i| (rng.bytes(32), rng.bytes(12), rng.bytes(i % 20), rng.bytes(i * 7 % 150)))
        .collect();
    let lines: String = cases
        .iter()
        .map(|(k, n, a, p)| format!("{},{},{},{}\n", hex(k), hex(n), hex(a), hex(p)))
        .collect();
    let Some(out) = run("python3", &["-I", "-c", PY_AEAD], lines.as_bytes()) else {
        std::eprintln!("skipped: no python3");
        return;
    };
    let answers = String::from_utf8(out).unwrap();
    assert_eq!(answers.lines().count(), cases.len());
    for ((k, n, a, p), line) in cases.iter().zip(answers.lines()) {
        let key: [u8; 32] = k.as_slice().try_into().unwrap();
        let nonce: [u8; 12] = n.as_slice().try_into().unwrap();
        let mut data = p.clone();
        let tag = poly1305::seal(&key, &nonce, a, &mut data);
        let (want_ct, want_tag) = line.split_once(',').unwrap();
        assert_eq!(hex(&data), want_ct);
        assert_eq!(hex(&tag), want_tag);
        // Opening gives the plaintext back.
        let mut back = data.clone();
        assert!(poly1305::open(&key, &nonce, a, &mut back, &tag));
        assert_eq!(&back, p);
        // Any one bit changed, in the ciphertext, the tag or the associated data: refused,
        // and nothing decrypted.
        if !data.is_empty() {
            let mut bad = data.clone();
            bad[data.len() / 2] ^= 1;
            let before = bad.clone();
            assert!(!poly1305::open(&key, &nonce, a, &mut bad, &tag));
            assert_eq!(bad, before, "a refused message was still decrypted");
        }
        let mut bad_tag = tag;
        bad_tag[15] ^= 0x80;
        assert!(!poly1305::open(&key, &nonce, a, &mut data.clone(), &bad_tag));
        if !a.is_empty() {
            let mut bad_aad = a.clone();
            bad_aad[0] ^= 1;
            assert!(!poly1305::open(&key, &nonce, &bad_aad, &mut data.clone(), &tag));
        }
    }
}
