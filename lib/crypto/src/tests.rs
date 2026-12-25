// SPDX-License-Identifier: MPL-2.0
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
use std::string::{String, ToString};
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

// ---- Ed25519 -----------------------------------------------------------------------------

use crate::ed25519;

#[test]
fn ed25519_rfc8032_vectors() {
    // RFC 8032, section 7.1, tests 1 to 3.
    let cases = [
        (
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            "",
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        ),
        (
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            "72",
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        ),
        (
            "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
            "af82",
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
        ),
    ];
    for (seed, public, msg, sig) in cases {
        let key = ed25519::SecretKey::from_seed(&unhex(seed).try_into().unwrap());
        let public: [u8; 32] = unhex(public).try_into().unwrap();
        assert_eq!(key.public(), public);
        let msg = unhex(msg);
        let made = key.sign(&msg);
        assert_eq!(hex(&made), sig);
        assert!(ed25519::verify(&public, &msg, &made));
    }
}

#[test]
fn ed25519_refuses_what_it_should() {
    let key = ed25519::SecretKey::from_seed(&[42; 32]);
    let public = key.public();
    let sig = key.sign(b"release 2.0.0-beta.1");
    assert!(ed25519::verify(&public, b"release 2.0.0-beta.1", &sig));
    assert!(!ed25519::verify(&public, b"release 2.0.0-beta.2", &sig), "another message");
    let mut flipped = sig;
    flipped[10] ^= 1;
    assert!(!ed25519::verify(&public, b"release 2.0.0-beta.1", &flipped), "a changed R");
    let mut flipped = sig;
    flipped[40] ^= 1;
    assert!(!ed25519::verify(&public, b"release 2.0.0-beta.1", &flipped), "a changed S");
    let other = ed25519::SecretKey::from_seed(&[43; 32]).public();
    assert!(!ed25519::verify(&other, b"release 2.0.0-beta.1", &sig), "another key");
    // S + L is the same scalar modulo L, but not the canonical one: refused, so a signature
    // can't be turned into a second valid one.
    const L_BYTES: [u8; 32] = [
        0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde,
        0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
    ];
    let mut malleable = sig;
    let mut carry = 0u16;
    for i in 0..32 {
        let v = u16::from(sig[32 + i]) + u16::from(L_BYTES[i]) + carry;
        malleable[32 + i] = v as u8;
        carry = v >> 8;
    }
    assert!(!ed25519::verify(&public, b"release 2.0.0-beta.1", &malleable), "S + L");
    // A public key that isn't a point on the curve, and a non-canonical encoding (y = p + 1,
    // which as a number is 1 more than p).
    let mut not_canonical = [0xffu8; 32];
    not_canonical[0] = 0xee;
    not_canonical[31] = 0x7f;
    assert!(!ed25519::verify(&not_canonical, b"x", &sig));
}

/// Ed25519 against OpenSSL both ways: OpenSSL's signatures (made from the same seeds) are the
/// same bytes as ours, since Ed25519 signing is deterministic, and ours check out in OpenSSL.
#[test]
fn ed25519_against_openssl() {
    let dir = std::env::temp_dir().join(format!("pbr-ed25519-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut rng = Rng(0xed25_5190);
    for round in 0..12 {
        let seed: [u8; 32] = rng.bytes(32).try_into().unwrap();
        // At least one byte: OpenSSL can't sign an empty file this way (the empty message is
        // RFC 8032's first vector, above).
        let msg = rng.bytes(round * 37 % 300 + 1);
        // A private key file OpenSSL reads: the PKCS #8 wrapping of an Ed25519 seed, in DER.
        let mut der = unhex("302e020100300506032b657004220420");
        der.extend_from_slice(&seed);
        let key_path = dir.join("key.der");
        let msg_path = dir.join("msg");
        let sig_path = dir.join("sig");
        std::fs::write(&key_path, &der).unwrap();
        std::fs::write(&msg_path, &msg).unwrap();
        let sign = Command::new("openssl")
            .args(["pkeyutl", "-sign", "-rawin", "-keyform", "DER", "-inkey"])
            .arg(&key_path)
            .arg("-in")
            .arg(&msg_path)
            .arg("-out")
            .arg(&sig_path)
            .status();
        let Ok(status) = sign else {
            std::eprintln!("skipped: no openssl");
            return;
        };
        assert!(status.success(), "openssl couldn't sign");
        let theirs = std::fs::read(&sig_path).unwrap();
        let key = ed25519::SecretKey::from_seed(&seed);
        let ours = key.sign(&msg);
        assert_eq!(hex(&ours), hex(&theirs), "round {round}");
        // And OpenSSL checks ours.
        std::fs::write(&sig_path, ours).unwrap();
        let ok = Command::new("openssl")
            .args(["pkeyutl", "-verify", "-rawin", "-keyform", "DER", "-inkey"])
            .arg(&key_path)
            .arg("-in")
            .arg(&msg_path)
            .arg("-sigfile")
            .arg(&sig_path)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(ok.success(), "OpenSSL refused our signature in round {round}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- HMAC and HKDF ------------------------------------------------------------------------

use crate::hmac::{Hmac, hkdf_expand, hkdf_extract};

// RFC 4231, section 4: (key, data, HMAC-SHA-256, HMAC-SHA-384, HMAC-SHA-512); test case 5,
// whose output is cut short, left out.
const RFC4231: &[(&str, &str, &str, &str, &str)] = &[
    (
        "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b",
        "4869205468657265",
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
        "afd03944d84895626b0825f4ab46907f15f9dadbe4101ec682aa034c7cebc59cfaea9ea9076ede7f4af152e8b2fa9cb6",
        "87aa7cdea5ef619d4ff0b4241a1d6cb02379f4e2ce4ec2787ad0b30545e17cdedaa833b7d6b8a702038b274eaea3f4e4be9d914eeb61f1702e696c203a126854",
    ),
    (
        "4a656665",
        "7768617420646f2079612077616e7420666f72206e6f7468696e673f",
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
        "af45d2e376484031617f78d2b58a6b1b9c7ef464f5a01b47e42ec3736322445e8e2240ca5e69e2c78b3239ecfab21649",
        "164b7a7bfcf819e2e395fbe73b56e0a387bd64222e831fd610270cd7ea2505549758bf75c05a994a6d034f65f8f0e6fdcaeab1a34d4a6b4b636e070a38bce737",
    ),
    (
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
        "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
        "88062608d3e6ad8a0aa2ace014c8a86f0aa635d947ac9febe83ef4e55966144b2a5ab39dc13814b94e3ab6e101a34f27",
        "fa73b0089d56a284efb0f0756c890be9b1b5dbdd8ee81a3655f83e33b2279d39bf3e848279a722c806b485a47e67c807b946a337bee8942674278859e13292fb",
    ),
    (
        "0102030405060708090a0b0c0d0e0f10111213141516171819",
        "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd",
        "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b",
        "3e8a69b7783c25851933ab6290af6ca77a9981480850009cc5577c6e1f573b4e6801dd23c4a7d679ccf8a386c674cffb",
        "b0ba465637458c6990e5a8c5f61d4af7e576d97ff94b872de76f8050361ee3dba91ca5c11aa25eb4d679275cc5788063a5f19741120c4f2de2adebeb10a298dd",
    ),
    (
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "54657374205573696e67204c6172676572205468616e20426c6f636b2d53697a65204b6579202d2048617368204b6579204669727374",
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
        "4ece084485813e9088d2c63a041bc5b44f9ef1012a2b588f3cd11f05033ac4c60c2ef6ab4030fe8296248df163f44952",
        "80b24263c7c1a3ebb71493c1dd7be8b49b46d1f41b4aeec1121b013783f8f3526b56d037e05f2598bd0fd2215d6a1e5295e64f73f63f0aec8b915a985d786598",
    ),
    (
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "5468697320697320612074657374207573696e672061206c6172676572207468616e20626c6f636b2d73697a65206b657920616e642061206c6172676572207468616e20626c6f636b2d73697a6520646174612e20546865206b6579206e6565647320746f20626520686173686564206265666f7265206265696e6720757365642062792074686520484d414320616c676f726974686d2e",
        "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
        "6617178e941f020d351e2f254e8fd32c602420feb0b8fb9adccebb82461e99c5a678cc31e799176d3860e6110c46523e",
        "e37b6a775dc87dbaa4dfa9f96e5e3ffddebd71f8867289865df5a32d20cdc944b6022cac3c4982b10d5eeb55c3e4de15134676fb6de0446065c97440fa8c6a58",
    ),
];

#[test]
fn hmac_rfc4231_vectors() {
    for (key, data, h256, h384, h512) in RFC4231 {
        let (key, data) = (unhex(key), unhex(data));
        assert_eq!(hex(&Hmac::<Sha256>::mac(&key, &data)), *h256);
        assert_eq!(hex(&Hmac::<Sha384>::mac(&key, &data)), *h384);
        assert_eq!(hex(&Hmac::<Sha512>::mac(&key, &data)), *h512);
        // In pieces, the same.
        let mut h = Hmac::<Sha256>::new(&key);
        for piece in data.chunks(7) {
            h.update(piece);
        }
        assert_eq!(hex(&h.finish()), *h256);
    }
}

#[test]
fn hmac_against_openssl() {
    let mut rng = Rng(0x4d4a_c000);
    for round in 0..20 {
        let key = rng.bytes(round * 13 % 200);
        let data = rng.bytes(round * 71 % 500);
        for (digest, ours) in [
            ("SHA256", hex(&Hmac::<Sha256>::mac(&key, &data))),
            ("SHA384", hex(&Hmac::<Sha384>::mac(&key, &data))),
        ] {
            let args =
                ["mac", "-digest", digest, "-macopt", &format!("hexkey:{}", hex(&key)), "HMAC"];
            let Some(out) = run("openssl", &args, &data) else {
                std::eprintln!("skipped: no openssl");
                return;
            };
            let theirs = String::from_utf8(out).unwrap().trim().to_lowercase();
            assert_eq!(ours, theirs, "{digest}, round {round}");
        }
    }
}

// RFC 5869, appendix A, test cases 1 to 3 (SHA-256): (IKM, salt, info, PRK, OKM).
const RFC5869: &[(&str, &str, &str, &str, &str)] = &[
    (
        "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b",
        "000102030405060708090a0b0c",
        "f0f1f2f3f4f5f6f7f8f9",
        "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5",
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865",
    ),
    (
        "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f",
        "606162636465666768696a6b6c6d6e6f707172737475767778797a7b7c7d7e7f808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9fa0a1a2a3a4a5a6a7a8a9aaabacadaeaf",
        "b0b1b2b3b4b5b6b7b8b9babbbcbdbebfc0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedfe0e1e2e3e4e5e6e7e8e9eaebecedeeeff0f1f2f3f4f5f6f7f8f9fafbfcfdfeff",
        "06a6b88c5853361a06104c9ceb35b45cef760014904671014a193f40c15fc244",
        "b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71cc30c58179ec3e87c14c01d5c1f3434f1d87",
    ),
    (
        "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b",
        "",
        "",
        "19ef24a32c717b167f33a91d6f648bdf96596776afdb6377ac434c1c293ccb04",
        "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8",
    ),
];

#[test]
fn hkdf_rfc5869_vectors() {
    for (ikm, salt, info, prk, okm) in RFC5869 {
        let got = hkdf_extract::<Sha256>(&unhex(salt), &unhex(ikm));
        assert_eq!(hex(&got), *prk);
        let mut out = std::vec![0u8; okm.len() / 2];
        assert!(hkdf_expand::<Sha256>(&got, &unhex(info), &mut out));
        assert_eq!(hex(&out), *okm);
    }
    // At most 255 hashes' worth.
    let mut too_long = std::vec![1u8; 255 * 32 + 1];
    assert!(!hkdf_expand::<Sha256>(&[0; 32], b"", &mut too_long));
    assert!(too_long.iter().all(|b| *b == 0));
    let mut most = std::vec![0u8; 255 * 32];
    assert!(hkdf_expand::<Sha256>(&[0; 32], b"", &mut most));
}

// ---- P-256 and P-384 ----------------------------------------------------------------------

use crate::ecc::{p256, p384};

/// RFC 5903, section 8: (i, g^i x, g^i y, r, g^r x, g^r y, shared x) for P-256 and P-384.
const RFC5903: &[(&str, &str, &str, &str, &str, &str, &str)] = &[
    (
        "c88f01f510d9ac3f70a292daa2316de544e9aab8afe84049c62a9c57862d1433",
        "dad0b65394221cf9b051e1feca5787d098dfe637fc90b9ef945d0c3772581180",
        "5271a0461cdb8252d61f1c456fa3e59ab1f45b33accf5f58389e0577b8990bb3",
        "c6ef9c5d78ae012a011164acb397ce2088685d8f06bf9be0b283ab46476bee53",
        "d12dfb5289c8d4f81208b70270398c342296970a0bccb74c736fc7554494bf63",
        "56fbf3ca366cc23e8157854c13c58d6aac23f046ada30f8353e74f33039872ab",
        "d6840f6b42f6edafd13116e0e12565202fef8e9ece7dce03812464d04b9442de",
    ),
    (
        "099f3c7034d4a2c699884d73a375a67f7624ef7c6b3c0f160647b67414dce655e35b538041e649ee3faef896783ab194",
        "667842d7d180ac2cde6f74f37551f55755c7645c20ef73e31634fe72b4c55ee6de3ac808acb4bdb4c88732aee95f41aa",
        "9482ed1fc0eeb9cafc4984625ccfc23f65032149e0e144ada024181535a0f38eeb9fcff3c2c947dae69b4c634573a81c",
        "41cb0779b4bdb85d47846725fbec3c9430fab46cc8dc5060855cc9bda0aa2942e0308312916b8ed2960e4bd55a7448fc",
        "e558dbef53eecde3d3fccfc1aea08a89a987475d12fd950d83cfa41732bc509d0d1ac43a0336def96fda41d0774a3571",
        "dcfbec7aacf3196472169e838430367f66eebe3c6e70c416dd5f0c68759dd1fff83fa40142209dff5eaad96db9e6386c",
        "11187331c279962d93d604243fd592cb9d0a926f422e47187521287e7156c5c4d603135569b9e9d09cf5d4a270f59746",
    ),
];
/// RFC 6979, appendix A.2.5 and A.2.6: (public x, public y, hash, message, r, s) for P-256 and
/// P-384, with SHA-256 and SHA-384 over "sample" and "test".
const RFC6979: &[(&str, &str, &str, &str, &str, &str)] = &[
    (
        "60fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6",
        "7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299",
        "SHA-256",
        "sample",
        "efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716",
        "f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8",
    ),
    (
        "60fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6",
        "7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299",
        "SHA-256",
        "test",
        "f1abb023518351cd71d881567b1ea663ed3efcf6c5132b354f28d3b0b7d38367",
        "019f4113742a2b14bd25926b49c649155f267e60d3814b4c0cc84250e46f0083",
    ),
    (
        "60fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6",
        "7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299",
        "SHA-384",
        "sample",
        "0eafea039b20e9b42309fb1d89e213057cbf973dc0cfc8f129edddc800ef7719",
        "4861f0491e6998b9455193e34e7b0d284ddd7149a74b95b9261f13abde940954",
    ),
    (
        "60fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6",
        "7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299",
        "SHA-384",
        "test",
        "83910e8b48bb0c74244ebdf7f07a1c5413d61472bd941ef3920e623fbccebeb6",
        "8ddbec54cf8cd5874883841d712142a56a8d0f218f5003cb0296b6b509619f2c",
    ),
    (
        "ec3a4e415b4e19a4568618029f427fa5da9a8bc4ae92e02e06aae5286b300c64def8f0ea9055866064a254515480bc13",
        "8015d9b72d7d57244ea8ef9ac0c621896708a59367f9dfb9f54ca84b3f1c9db1288b231c3ae0d4fe7344fd2533264720",
        "SHA-256",
        "sample",
        "21b13d1e013c7fa1392d03c5f99af8b30c570c6f98d4ea8e354b63a21d3daa33bde1e888e63355d92fa2b3c36d8fb2cd",
        "f3aa443fb107745bf4bd77cb3891674632068a10ca67e3d45db2266fa7d1feebefdc63eccd1ac42ec0cb8668a4fa0ab0",
    ),
    (
        "ec3a4e415b4e19a4568618029f427fa5da9a8bc4ae92e02e06aae5286b300c64def8f0ea9055866064a254515480bc13",
        "8015d9b72d7d57244ea8ef9ac0c621896708a59367f9dfb9f54ca84b3f1c9db1288b231c3ae0d4fe7344fd2533264720",
        "SHA-256",
        "test",
        "6d6defac9ab64dabafe36c6bf510352a4cc27001263638e5b16d9bb51d451559f918eedaf2293be5b475cc8f0188636b",
        "2d46f3becbcc523d5f1a1256bf0c9b024d879ba9e838144c8ba6baeb4b53b47d51ab373f9845c0514eefb14024787265",
    ),
    (
        "ec3a4e415b4e19a4568618029f427fa5da9a8bc4ae92e02e06aae5286b300c64def8f0ea9055866064a254515480bc13",
        "8015d9b72d7d57244ea8ef9ac0c621896708a59367f9dfb9f54ca84b3f1c9db1288b231c3ae0d4fe7344fd2533264720",
        "SHA-384",
        "sample",
        "94edbb92a5ecb8aad4736e56c691916b3f88140666ce9fa73d64c4ea95ad133c81a648152e44acf96e36dd1e80fabe46",
        "99ef4aeb15f178cea1fe40db2603138f130e740a19624526203b6351d0a3a94fa329c145786e679e7b82c71a38628ac8",
    ),
    (
        "ec3a4e415b4e19a4568618029f427fa5da9a8bc4ae92e02e06aae5286b300c64def8f0ea9055866064a254515480bc13",
        "8015d9b72d7d57244ea8ef9ac0c621896708a59367f9dfb9f54ca84b3f1c9db1288b231c3ae0d4fe7344fd2533264720",
        "SHA-384",
        "test",
        "8203b63d3c853e8d77227fb377bcf7b7b772e97892a80f36ab775d509d7a5feb0542a7f0812998da8f1dd3ca3cf023db",
        "ddd0760448d42d8a43af45af836fce4de8be06b485e9b61b827c2f13173923e06a739f040649a667bf3b828246baa5a5",
    ),
];

/// An uncompressed point from its coordinates in hexadecimal.
fn point(x: &str, y: &str) -> Vec<u8> {
    let mut p = std::vec![4u8];
    p.extend(unhex(x));
    p.extend(unhex(y));
    p
}

#[test]
fn ecdh_rfc5903_vectors() {
    for (i, gix, giy, r, grx, gry, shared) in RFC5903 {
        let (gi, gr) = (point(gix, giy), point(grx, gry));
        if i.len() == 64 {
            let a = p256::SecretKey::from_bytes(&unhex(i).try_into().unwrap()).unwrap();
            let b = p256::SecretKey::from_bytes(&unhex(r).try_into().unwrap()).unwrap();
            assert_eq!(a.public_key().to_vec(), gi);
            assert_eq!(b.public_key().to_vec(), gr);
            assert_eq!(hex(&a.agree(&gr).unwrap()), *shared);
            assert_eq!(hex(&b.agree(&gi).unwrap()), *shared);
        } else {
            let a = p384::SecretKey::from_bytes(&unhex(i).try_into().unwrap()).unwrap();
            let b = p384::SecretKey::from_bytes(&unhex(r).try_into().unwrap()).unwrap();
            assert_eq!(a.public_key().to_vec(), gi);
            assert_eq!(b.public_key().to_vec(), gr);
            assert_eq!(hex(&a.agree(&gr).unwrap()), *shared);
            assert_eq!(hex(&b.agree(&gi).unwrap()), *shared);
        }
    }
}

#[test]
fn ecdsa_rfc6979_vectors() {
    for (ux, uy, hash, msg, r, s) in RFC6979 {
        let public = point(ux, uy);
        let digest = match *hash {
            "SHA-256" => Sha256::digest(msg.as_bytes()).to_vec(),
            _ => Sha384::digest(msg.as_bytes()).to_vec(),
        };
        let verify = if ux.len() == 64 { p256::verify } else { p384::verify };
        let (r, s) = (unhex(r), unhex(s));
        assert!(verify(&public, &digest, &r, &s), "{hash} {msg}");
        // Any one bit changed, in the hash, r or s, and it fails: the first bits, one in the
        // middle, and each one's last.
        let flip = |v: &[u8], bit: usize| {
            let mut v = v.to_vec();
            let bit = bit.min(8 * v.len() - 1);
            v[bit / 8] ^= 1 << (bit % 8);
            v
        };
        // (Only the hash's leftmost bits, as many as the group order has, are used: FIPS 186-5,
        // section 6.4.2. A longer hash's last bits are ignored, so a flip there changes nothing.)
        let used = 8 * digest.len().min(r.len()) - 1;
        for bit in [0, 7, 100, usize::MAX] {
            assert!(!verify(&public, &flip(&digest, bit.min(used)), &r, &s));
            assert!(!verify(&public, &digest, &flip(&r, bit), &s));
            assert!(!verify(&public, &digest, &r, &flip(&s, bit)));
        }
    }
}

#[test]
fn ecc_refuses_what_it_should() {
    let (gx, gy) = (
        "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
        "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5",
    );
    let key = p256::SecretKey::from_bytes(&[7; 32]).unwrap();
    assert!(key.agree(&point(gx, gy)).is_some(), "the generator is a point");
    // Off the curve: y changed by one.
    let mut off = point(gx, gy);
    off[64] ^= 1;
    assert!(key.agree(&off).is_none());
    // A coordinate at or above p.
    let p = "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff";
    assert!(key.agree(&point(p, gy)).is_none());
    // The wrong length, the wrong first byte (compressed points aren't taken), and infinity.
    assert!(key.agree(&point(gx, gy)[..64]).is_none());
    let mut compressed = point(gx, gy);
    compressed[0] = 2;
    assert!(key.agree(&compressed).is_none());
    assert!(key.agree(&[0]).is_none());
    // Private keys: 0 and n are refused, n - 1 taken.
    assert!(p256::SecretKey::from_bytes(&[0; 32]).is_none());
    let n = unhex("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551");
    assert!(p256::SecretKey::from_bytes(&n.clone().try_into().unwrap()).is_none());
    let mut n1 = n.clone();
    n1[31] -= 1;
    assert!(p256::SecretKey::from_bytes(&n1.try_into().unwrap()).is_some());
    // Signatures with r or s of 0 or n.
    let public = key.public_key();
    let h = Sha256::digest(b"m");
    assert!(!p256::verify(&public, &h, &[0; 32], &[1; 32]));
    assert!(!p256::verify(&public, &h, &[1; 32], &n));
}

/// An ECDSA checking function: (public key, hash, r, s).
type Verify = fn(&[u8], &[u8], &[u8], &[u8]) -> bool;

/// Reads `openssl ec -text`'s "priv:" or "pub:" block as bytes.
fn openssl_hex_block(text: &str, label: &str) -> Vec<u8> {
    let after = text.split(label).nth(1).unwrap();
    let block: String = after
        .lines()
        .skip(1)
        .take_while(|l| l.starts_with(' '))
        .collect::<String>()
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect();
    unhex(&block)
}

/// r and s from a DER ECDSA signature (SEQUENCE of two INTEGERs), each `len` bytes.
fn der_signature(der: &[u8], len: usize) -> (Vec<u8>, Vec<u8>) {
    // SEQUENCE, its length (one byte, or 0x81 and one byte), then the two INTEGERs.
    let mut at = if der[1] == 0x81 { 3 } else { 2 };
    let mut ints = Vec::new();
    for _ in 0..2 {
        assert_eq!(der[at], 2);
        let n = der[at + 1] as usize;
        let mut v = der[at + 2..at + 2 + n].to_vec();
        while v.len() > len {
            assert_eq!(v.remove(0), 0);
        }
        let mut padded = std::vec![0u8; len - v.len()];
        padded.extend(v);
        ints.push(padded);
        at += 2 + n;
    }
    (ints.remove(0), ints.remove(0))
}

#[test]
fn ecc_against_openssl() {
    let dir = std::env::temp_dir().join(format!("pbr-ecc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut rng = Rng(0xecc0_ecc0);
    // (curve name, coordinate bytes, digest, SubjectPublicKeyInfo prefix before the point)
    let curves = [
        ("prime256v1", 32, "-sha256", "3059301306072a8648ce3d020106082a8648ce3d030107034200"),
        ("secp384r1", 48, "-sha384", "3076301006072a8648ce3d020106052b81040022036200"),
    ];
    for (name, len, digest, spki) in curves {
        for round in 0..6 {
            let key_path = dir.join("key.pem");
            let made = Command::new("openssl")
                .args(["ecparam", "-name", name, "-genkey", "-noout", "-out"])
                .arg(&key_path)
                .status();
            let Ok(made) = made else {
                std::eprintln!("skipped: no openssl");
                return;
            };
            assert!(made.success());
            let text = Command::new("openssl")
                .args(["ec", "-text", "-noout", "-in"])
                .arg(&key_path)
                .stderr(Stdio::null())
                .output()
                .unwrap();
            let text = String::from_utf8(text.stdout).unwrap();
            let public = openssl_hex_block(&text, "pub:");
            // OpenSSL signs a random message; ours checks it.
            let msg = rng.bytes(round * 41 + 1);
            let (msg_path, sig_path) = (dir.join("msg"), dir.join("sig"));
            std::fs::write(&msg_path, &msg).unwrap();
            let signed = Command::new("openssl")
                .args(["dgst", digest, "-sign"])
                .arg(&key_path)
                .arg("-out")
                .arg(&sig_path)
                .arg(&msg_path)
                .status()
                .unwrap();
            assert!(signed.success());
            let (r, s) = der_signature(&std::fs::read(&sig_path).unwrap(), len);
            let (hash, verify): (Vec<u8>, Verify) = if len == 32 {
                (Sha256::digest(&msg).to_vec(), p256::verify)
            } else {
                (Sha384::digest(&msg).to_vec(), p384::verify)
            };
            assert!(verify(&public, &hash, &r, &s), "{name}, round {round}");
            // ECDH: OpenSSL's key with ours; both get the same.
            let ours_secret = rng.bytes(len);
            let (ours_public, ours_shared) = if len == 32 {
                let k = p256::SecretKey::from_bytes(&ours_secret.try_into().unwrap()).unwrap();
                (k.public_key().to_vec(), k.agree(&public).unwrap().to_vec())
            } else {
                let k = p384::SecretKey::from_bytes(&ours_secret.try_into().unwrap()).unwrap();
                (k.public_key().to_vec(), k.agree(&public).unwrap().to_vec())
            };
            let mut peer = unhex(spki);
            peer.extend(&ours_public);
            let peer_path = dir.join("peer.der");
            std::fs::write(&peer_path, &peer).unwrap();
            let derived = Command::new("openssl")
                .args(["pkeyutl", "-derive", "-inkey"])
                .arg(&key_path)
                .args(["-peerform", "DER", "-peerkey"])
                .arg(&peer_path)
                .output()
                .unwrap();
            assert!(derived.status.success(), "openssl couldn't derive");
            assert_eq!(hex(&ours_shared), hex(&derived.stdout), "{name}, round {round}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- RSA ---------------------------------------------------------------------------------

use crate::rsa;

/// A way of checking an RSA signature: PKCS #1 v1.5 or PSS.
type RsaVerify = fn(&rsa::PublicKey, rsa::HashKind, &[u8], &[u8]) -> bool;

/// Runs `openssl` with `args`, answering whether it succeeded, or `None` if it isn't installed.
fn openssl(args: &[&std::ffi::OsStr]) -> Option<bool> {
    Command::new("openssl").args(args).stderr(Stdio::null()).status().ok().map(|s| s.success())
}

#[test]
fn rsa_against_openssl() {
    use std::ffi::OsStr;
    let dir = std::env::temp_dir().join(format!("pbr-rsa-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (key, msg, sig) = (dir.join("key.pem"), dir.join("msg"), dir.join("sig"));
    let mut rng = Rng(0x0005_a5a5);
    for bits in ["2048", "3072", "4096"] {
        let made = openssl(&[
            OsStr::new("genpkey"),
            OsStr::new("-algorithm"),
            OsStr::new("RSA"),
            OsStr::new("-pkeyopt"),
            OsStr::new(&format!("rsa_keygen_bits:{bits}")),
            OsStr::new("-out"),
            key.as_os_str(),
        ]);
        let Some(made) = made else {
            std::eprintln!("skipped: no openssl");
            return;
        };
        assert!(made);
        let modulus = Command::new("openssl")
            .args(["rsa", "-noout", "-modulus", "-in"])
            .arg(&key)
            .output()
            .unwrap();
        let modulus = String::from_utf8(modulus.stdout).unwrap();
        let n = unhex(modulus.trim().trim_start_matches("Modulus=").to_lowercase().as_str());
        let public = rsa::PublicKey::new(&n, &[1, 0, 1]).expect("the key");
        assert_eq!(public.bits().to_string(), bits);
        for (digest, kind) in [
            ("-sha256", rsa::HashKind::Sha256),
            ("-sha384", rsa::HashKind::Sha384),
            ("-sha512", rsa::HashKind::Sha512),
        ] {
            let m = rng.bytes(77);
            std::fs::write(&msg, &m).unwrap();
            let hash = match kind {
                rsa::HashKind::Sha256 => Sha256::digest(&m).to_vec(),
                rsa::HashKind::Sha384 => Sha384::digest(&m).to_vec(),
                rsa::HashKind::Sha512 => Sha512::digest(&m).to_vec(),
            };
            for pss in [false, true] {
                let mut args: Vec<&OsStr> =
                    std::vec![OsStr::new("dgst"), OsStr::new(digest), OsStr::new("-sign")];
                args.push(key.as_os_str());
                if pss {
                    for o in
                        ["-sigopt", "rsa_padding_mode:pss", "-sigopt", "rsa_pss_saltlen:digest"]
                    {
                        args.push(OsStr::new(o));
                    }
                }
                args.extend([OsStr::new("-out"), sig.as_os_str(), msg.as_os_str()]);
                assert_eq!(openssl(&args), Some(true));
                let signature = std::fs::read(&sig).unwrap();
                let (right, wrong): (RsaVerify, RsaVerify) = if pss {
                    (rsa::PublicKey::verify_pss, rsa::PublicKey::verify_pkcs1)
                } else {
                    (rsa::PublicKey::verify_pkcs1, rsa::PublicKey::verify_pss)
                };
                assert!(right(&public, kind, &hash, &signature), "{bits} {digest} pss={pss}");
                // The other padding, another hash, a changed bit, a short signature: refused.
                assert!(!wrong(&public, kind, &hash, &signature));
                let mut other = hash.clone();
                other[0] ^= 1;
                assert!(!right(&public, kind, &other, &signature));
                let mut bent = signature.clone();
                bent[signature.len() / 2] ^= 0x10;
                assert!(!right(&public, kind, &hash, &bent));
                assert!(!right(&public, kind, &hash, &signature[1..]));
                // A signature equal to n (so not below it) is refused before any arithmetic.
                assert!(!right(&public, kind, &hash, &n));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rsa_keys_refused() {
    // Too small (1024 bits), even, and exponents of 1, an even one, or none.
    let mut n = std::vec![0xffu8; 256];
    assert!(rsa::PublicKey::new(&n, &[1, 0, 1]).is_some());
    assert!(rsa::PublicKey::new(&n[..128], &[1, 0, 1]).is_none());
    n[255] = 0xfe;
    assert!(rsa::PublicKey::new(&n, &[1, 0, 1]).is_none());
    n[255] = 0xff;
    assert!(rsa::PublicKey::new(&n, &[1]).is_none());
    assert!(rsa::PublicKey::new(&n, &[2]).is_none());
    assert!(rsa::PublicKey::new(&n, &[0]).is_none());
    assert!(rsa::PublicKey::new(&std::vec![0xffu8; 1025], &[1, 0, 1]).is_none(), "8200 bits");
}

// ---- ML-KEM ------------------------------------------------------------------------------

use crate::ml_kem;

#[test]
fn ml_kem_division_free() {
    use ml_kem::internals::{Q, compress, div_q, reduce};
    // ⌊num / q⌋ by multiplication, exact for every numerator compression can make.
    for num in 0..((Q - 1) << 11) + Q / 2 + 1 {
        assert_eq!(div_q(num), num / Q, "{num}");
    }
    // Barrett reduction, for every product of two coefficients and a spread of larger values.
    for x in (0..Q * Q).chain((0..1u64 << 32).step_by(65_521).map(|x| x as u32)) {
        assert_eq!(reduce(x), x % Q, "{x}");
    }
    assert_eq!(reduce(u32::MAX), u32::MAX % Q);
    // Compression as FIPS 203 defines it: ⌈(2^d / q) · x⌋ mod 2^d, rounding halves up.
    for d in [1, 4, 5, 10, 11] {
        for x in 0..Q {
            let want = ((((x as u64) << d) * 2 + Q as u64) / (2 * Q as u64)) % (1 << d);
            assert_eq!(u64::from(compress(x, d)), want, "x {x}, d {d}");
        }
    }
}

/// Whether this computer's OpenSSL has ML-KEM (3.5 and later; GitHub's runners have 3.0).
fn openssl_has_ml_kem() -> bool {
    Command::new("openssl")
        .args(["list", "-kem-algorithms"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("ML-KEM-768"))
}

/// Runs openssl, answering its success, or `None` if it isn't installed or lacks ML-KEM.
fn openssl_status(args: &[&std::ffi::OsStr]) -> Option<bool> {
    let out = Command::new("openssl").args(args).output().ok()?;
    if String::from_utf8_lossy(&out.stderr).contains("unsupported") {
        return None;
    }
    Some(out.status.success())
}

#[test]
fn ml_kem_against_openssl() {
    use std::ffi::OsStr;
    if !openssl_has_ml_kem() {
        std::eprintln!("skipped: this OpenSSL has no ML-KEM");
        return;
    }
    let dir = std::env::temp_dir().join(format!("pbr-mlkem-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (key, public, ct_path, ss_path) =
        (dir.join("key.pem"), dir.join("pub.der"), dir.join("ct"), dir.join("ss"));
    let mut rng = Rng(0x00ca_fe01);
    for (name, p) in [("ML-KEM-768", ml_kem::ML_KEM_768), ("ML-KEM-1024", ml_kem::ML_KEM_1024)] {
        for round in 0..4 {
            let (d, z): ([u8; 32], [u8; 32]) =
                (rng.bytes(32).try_into().unwrap(), rng.bytes(32).try_into().unwrap());
            // The same seed (d, then z) gives OpenSSL's key and ours.
            let seed = format!("hexseed:{}{}", hex(&d), hex(&z));
            let made = openssl_status(&[
                OsStr::new("genpkey"),
                OsStr::new("-algorithm"),
                OsStr::new(name),
                OsStr::new("-pkeyopt"),
                OsStr::new(&seed),
                OsStr::new("-out"),
                key.as_os_str(),
            ]);
            let Some(made) = made else {
                std::eprintln!("skipped: no openssl with ML-KEM");
                return;
            };
            assert!(made);
            let spki = openssl_status(&[
                OsStr::new("pkey"),
                OsStr::new("-in"),
                key.as_os_str(),
                OsStr::new("-pubout"),
                OsStr::new("-outform"),
                OsStr::new("DER"),
                OsStr::new("-out"),
                public.as_os_str(),
            ]);
            assert_eq!(spki, Some(true));
            let spki = std::fs::read(&public).unwrap();
            let (ek, dk) = ml_kem::keygen(p, &d, &z);
            assert_eq!(
                hex(&spki[spki.len() - p.ek_len()..]),
                hex(&ek),
                "{name} key, round {round}"
            );

            // OpenSSL encapsulates to the key; ours decapsulates.
            let encapsulated = openssl_status(&[
                OsStr::new("pkeyutl"),
                OsStr::new("-encap"),
                OsStr::new("-pubin"),
                OsStr::new("-inkey"),
                public.as_os_str(),
                OsStr::new("-keyform"),
                OsStr::new("DER"),
                OsStr::new("-out"),
                ct_path.as_os_str(),
                OsStr::new("-secret"),
                ss_path.as_os_str(),
            ]);
            assert_eq!(encapsulated, Some(true));
            let (ct, ss) = (std::fs::read(&ct_path).unwrap(), std::fs::read(&ss_path).unwrap());
            assert_eq!(hex(&dk.decapsulate(&ct).unwrap()), hex(&ss), "{name}, round {round}");

            // Ours encapsulates; OpenSSL decapsulates. Then the same ciphertext with one byte
            // changed: both must give the same rejection secret (FIPS 203's implicit rejection).
            let m: [u8; 32] = rng.bytes(32).try_into().unwrap();
            let (ours_ct, ours_k) = ml_kem::encapsulate(p, &ek, &m).unwrap();
            for (ciphertext, tampered) in [(ours_ct.clone(), false), (ours_ct.clone(), true)] {
                let mut ciphertext = ciphertext;
                if tampered {
                    ciphertext[round * 31 + 5] ^= 0x40;
                }
                std::fs::write(&ct_path, &ciphertext).unwrap();
                let decapsulated = openssl_status(&[
                    OsStr::new("pkeyutl"),
                    OsStr::new("-decap"),
                    OsStr::new("-inkey"),
                    key.as_os_str(),
                    OsStr::new("-in"),
                    ct_path.as_os_str(),
                    OsStr::new("-secret"),
                    ss_path.as_os_str(),
                ]);
                assert_eq!(decapsulated, Some(true));
                let theirs = std::fs::read(&ss_path).unwrap();
                let mine = dk.decapsulate(&ciphertext).unwrap();
                assert_eq!(hex(&mine), hex(&theirs), "{name}, tampered {tampered}");
                assert_eq!(*mine == *ours_k, !tampered);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ml_kem_checks_its_inputs() {
    let p = ml_kem::ML_KEM_768;
    let (ek, dk) = ml_kem::keygen(p, &[1; 32], &[2; 32]);
    let m = [3u8; 32];
    let (ct, k) = ml_kem::encapsulate(p, &ek, &m).unwrap();
    assert_eq!(dk.decapsulate(&ct).unwrap()[..], k[..]);
    // An encapsulation key with a coefficient of q or more (here 4095) is refused.
    let mut bad = ek.clone();
    bad[0] = 0xff;
    bad[1] |= 0x0f;
    assert!(ml_kem::encapsulate(p, &bad, &m).is_none());
    assert!(ml_kem::encapsulate(p, &ek[1..], &m).is_none());
    // A ciphertext of the wrong length; a decapsulation key whose hash doesn't match.
    assert!(dk.decapsulate(&ct[1..]).is_none());
    let mut dk_bytes = dk.as_bytes().to_vec();
    assert!(ml_kem::DecapsulationKey::from_bytes(p, &dk_bytes).is_some());
    dk_bytes[768 * 3 + 40] ^= 1;
    assert!(ml_kem::DecapsulationKey::from_bytes(p, &dk_bytes).is_none());
    // The sizes FIPS 203 gives (table 3).
    assert_eq!((p.ek_len(), p.dk_len(), p.ct_len()), (1184, 2400, 1088));
    let p = ml_kem::ML_KEM_1024;
    assert_eq!((p.ek_len(), p.dk_len(), p.ct_len()), (1568, 3168, 1568));
}

// ---- AES and AES-GCM ----------------------------------------------------------------------

use crate::aes::{Aes, AesGcm};

#[test]
fn aes_sbox_is_fips197s() {
    // The S-box worked out the slow, obvious way (each byte's inverse by trying every byte,
    // then the affine map bit by bit), independently of the code under test.
    let mul = |mut a: u8, mut b: u8| {
        let mut r = 0u8;
        while b != 0 {
            if b & 1 == 1 {
                r ^= a;
            }
            a = (a << 1) ^ if a & 0x80 != 0 { 0x1b } else { 0 };
            b >>= 1;
        }
        r
    };
    for x in 0..=255u8 {
        let inv = (0..=255u8).find(|y| mul(x, *y) == 1).unwrap_or(0);
        let mut s = 0x63u8;
        for i in 0..8 {
            let bit = (inv >> i)
                ^ (inv >> ((i + 4) % 8))
                ^ (inv >> ((i + 5) % 8))
                ^ (inv >> ((i + 6) % 8))
                ^ (inv >> ((i + 7) % 8));
            s ^= (bit & 1) << i;
        }
        let packed = crate::aes::internals::sub_bytes(u128::from(x) << 40);
        assert_eq!((packed >> 40) as u8, s, "S-box of {x:#04x}");
    }
}

#[test]
fn aes_fips197_vectors() {
    // FIPS 197, appendix C.1 and C.3.
    let pt: [u8; 16] = unhex("00112233445566778899aabbccddeeff").try_into().unwrap();
    let k128 = unhex("000102030405060708090a0b0c0d0e0f");
    let k256 = unhex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
    for new in [Aes::new, Aes::software] {
        assert_eq!(
            hex(&new(&k128).unwrap().encrypt_block(&pt)),
            "69c4e0d86a7b0430d8cdb78070b4c55a"
        );
        assert_eq!(
            hex(&new(&k256).unwrap().encrypt_block(&pt)),
            "8ea2b7ca516745bfeafc49904b496089"
        );
    }
    assert!(Aes::new(&[0; 24]).is_none(), "AES-192 isn't offered");
}

#[test]
fn aes_instructions_and_software_agree() {
    if !crate::aes::fast() {
        std::eprintln!("skipped: this processor has no AES instructions we use");
        return;
    }
    let mut rng = Rng(0x0fa5_7ae5);
    let block = |rng: &mut Rng| u128::from_le_bytes(rng.bytes(16).try_into().unwrap());
    // GF(2^128)'s product: single bits (every pair of places), then random numbers.
    let mul = |x, y| {
        // SAFETY: `fast` said the processor has the instruction.
        let fast = unsafe { crate::aes::internals::gf128_mul_fast(x, y) };
        assert_eq!(fast, crate::aes::internals::gf128_mul(x, y), "{x:#x} times {y:#x}");
    };
    for i in 0..128 {
        for j in 0..128 {
            mul(1 << i, 1 << j);
        }
    }
    mul(u128::MAX, u128::MAX);
    for _ in 0..2_000 {
        mul(block(&mut rng), block(&mut rng));
    }
    // Whole messages of every length up to a few groups of blocks, in both modes.
    for len in 0..300 {
        let key = rng.bytes(if len % 2 == 0 { 16 } else { 32 });
        let nonce: [u8; 12] = rng.bytes(12).try_into().unwrap();
        let aad = rng.bytes(len % 37);
        let plain = rng.bytes(len);
        let (fast, soft) = (AesGcm::new(&key).unwrap(), AesGcm::software(&key).unwrap());
        let (mut a, mut b) = (plain.clone(), plain.clone());
        let (tag_a, tag_b) = (fast.seal(&nonce, &aad, &mut a), soft.seal(&nonce, &aad, &mut b));
        assert_eq!((&a, tag_a), (&b, tag_b), "GCM, {len} bytes");
        assert!(fast.open(&nonce, &aad, &mut b, &tag_b) && b == plain);
        let key = rng.bytes(32);
        let (fast, soft) = (AesSiv::new(&key).unwrap(), AesSiv::software(&key).unwrap());
        let (mut a, mut b) = (plain.clone(), plain.clone());
        assert_eq!(fast.seal(&[&aad], &mut a), soft.seal(&[&aad], &mut b));
        assert_eq!(a, b, "SIV, {len} bytes");
    }
}

#[test]
fn aes_gcm_against_python() {
    // Random cases, checked by Python's `cryptography` (OpenSSL underneath, but reached through
    // its own AEAD interface): (key, nonce, aad, plaintext) in, ciphertext and tag out.
    let mut rng = Rng(0x0ae5_9c11);
    let mut cases = Vec::new();
    for round in 0..40 {
        let key = rng.bytes(if round % 2 == 0 { 16 } else { 32 });
        let nonce = rng.bytes(12);
        let aad = rng.bytes(round * 7 % 40);
        let pt = rng.bytes(round * 37 % 300);
        cases.push((key, nonce, aad, pt));
    }
    let input: String = cases
        .iter()
        .map(|(k, n, a, p)| format!("{} {} {} {}\n", hex(k), hex(n), hex(a), hex(p)))
        .collect();
    let script = "import sys\n\
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM\n\
        for line in sys.stdin:\n\
        \x20   k, n, a, p = (bytes.fromhex(x) for x in line.split(' '))\n\
        \x20   print(AESGCM(k).encrypt(n, p, a).hex())\n";
    let Some(out) = run("python3", &["-I", "-c", script], input.as_bytes()) else {
        std::eprintln!("skipped: no python3");
        return;
    };
    let out = String::from_utf8(out).unwrap();
    let both = [AesGcm::new, AesGcm::software];
    let answers = cases.iter().zip(out.lines()).flat_map(|c| both.map(|new| (c, new)));
    for (((key, nonce, aad, pt), want), new) in answers {
        let gcm = new(key).unwrap();
        let nonce: [u8; 12] = nonce.clone().try_into().unwrap();
        let mut data = pt.clone();
        let tag = gcm.seal(&nonce, aad, &mut data);
        assert_eq!(format!("{}{}", hex(&data), hex(&tag)), want, "key of {} bytes", key.len());
        // And back, refusing any change.
        let mut back = data.clone();
        assert!(gcm.open(&nonce, aad, &mut back, &tag));
        assert_eq!(back, *pt);
        let mut bad_tag = tag;
        bad_tag[0] ^= 1;
        let mut untouched = data.clone();
        assert!(!gcm.open(&nonce, aad, &mut untouched, &bad_tag));
        assert_eq!(untouched, data, "a refused message is left as it was");
        if !data.is_empty() {
            let mut bent = data.clone();
            bent[0] ^= 0x80;
            assert!(!gcm.open(&nonce, aad, &mut bent, &tag));
        }
        let mut more_aad = aad.clone();
        more_aad.push(0);
        assert!(!gcm.open(&nonce, &more_aad, &mut data.clone(), &tag));
    }
    assert_eq!(out.lines().count(), cases.len());
}

// ---- AES-SIV ------------------------------------------------------------------------------

use crate::aes::AesSiv;

const RFC5297: &[(&str, &[&str], &str, &str)] = &[
    (
        "fffefdfcfbfaf9f8f7f6f5f4f3f2f1f0f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff",
        &["101112131415161718191a1b1c1d1e1f2021222324252627"],
        "112233445566778899aabbccddee",
        "85632d07c6e8f37f950acd320a2ecc9340c02b9690c4dc04daef7f6afe5c",
    ),
    (
        "7f7e7d7c7b7a79787776757473727170404142434445464748494a4b4c4d4e4f",
        &[
            "00112233445566778899aabbccddeeffdeaddadadeaddadaffeeddccbbaa99887766554433221100",
            "102030405060708090a0",
            "09f911029d74e35bd84156c5635688c0",
        ],
        "7468697320697320736f6d6520706c61696e7465787420746f20656e6372797074207573696e67205349562d414553",
        "7bdb6e3b432667eb06f4d14bff2fbd0fcb900f2fddbe404326601965c889bf17dba77ceb094fa663b7a3f748ba8af829ea64ad544a272e9c485b62a3fd5c0d",
    ),
];

#[test]
fn aes_siv_rfc5297_vectors() {
    let both = [AesSiv::new, AesSiv::software];
    for ((key, ad, pt, want), new) in RFC5297.iter().flat_map(|c| both.map(|new| (c, new))) {
        let siv = new(&unhex(key)).unwrap();
        let ad: Vec<Vec<u8>> = ad.iter().map(|a| unhex(a)).collect();
        let ad: Vec<&[u8]> = ad.iter().map(|a| a.as_slice()).collect();
        let mut data = unhex(pt);
        let iv = siv.seal(&ad, &mut data);
        assert_eq!(format!("{}{}", hex(&iv), hex(&data)), *want);
        let mut back = data.clone();
        assert!(siv.open(&ad, &mut back, &iv));
        assert_eq!(back, unhex(pt));
        // Any change: refused, and what was decrypted is zeroed.
        let mut bent = data.clone();
        bent[3] ^= 1;
        assert!(!siv.open(&ad, &mut bent, &iv));
        assert!(bent.iter().all(|b| *b == 0));
        assert!(!siv.open(&ad[..ad.len() - 1], &mut data.clone(), &iv));
    }
}

#[test]
fn aes_siv_against_python() {
    let mut rng = Rng(0x0005_1f51);
    let mut cases = Vec::new();
    for round in 0..30 {
        // (At least a byte of each: older versions of `cryptography`, as on GitHub's runners,
        // refuse empty ones.)
        let (key, ad, nonce, pt) = (
            rng.bytes(32),
            rng.bytes(round * 5 % 30 + 1),
            rng.bytes(16),
            rng.bytes(round * 23 % 100 + 1),
        );
        cases.push((key, ad, nonce, pt));
    }
    let input: String = cases
        .iter()
        .map(|(k, a, n, p)| format!("{} {} {} {}\n", hex(k), hex(a), hex(n), hex(p)))
        .collect();
    // `cryptography`'s AESSIV takes the associated data as a list (here the data, then the
    // nonce, as NTS gives them) and answers IV ‖ C, as RFC 5297 writes it.
    let script = "import sys\n\
        from cryptography.hazmat.primitives.ciphers.aead import AESSIV\n\
        for line in sys.stdin:\n\
        \x20   k, a, n, p = (bytes.fromhex(x) for x in line.split(' '))\n\
        \x20   print(AESSIV(k).encrypt(p, [a, n]).hex())\n";
    let Some(out) = run("python3", &["-I", "-c", script], input.as_bytes()) else {
        std::eprintln!("skipped: no python3");
        return;
    };
    let out = String::from_utf8(out).unwrap();
    for ((key, ad, nonce, pt), want) in cases.iter().zip(out.lines()) {
        let siv = AesSiv::new(key).unwrap();
        let mut data = pt.clone();
        let iv = siv.seal(&[ad, nonce], &mut data);
        assert_eq!(format!("{}{}", hex(&iv), hex(&data)), want);
    }
    assert_eq!(out.lines().count(), cases.len());
}

// ---- X25519 ------------------------------------------------------------------------------

use crate::x25519;

#[test]
fn x25519_rfc7748_vectors() {
    // Section 5.2: two scalar and u-coordinate pairs.
    for (k, u, want) in [
        (
            "a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4",
            "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c",
            "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552",
        ),
        (
            "4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d",
            "e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493",
            "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957",
        ),
    ] {
        let k: [u8; 32] = unhex(k).try_into().unwrap();
        let u: [u8; 32] = unhex(u).try_into().unwrap();
        assert_eq!(hex(&x25519::x25519(&k, &u)), want);
    }
    // Section 5.2's iteration: k and u start as the base point's 9, and each round k becomes
    // X25519(k, u) and u the old k; after 1 and 1000 rounds k is given. (The million-round one
    // takes minutes, so it isn't here.)
    let mut k = [0u8; 32];
    k[0] = 9;
    let mut u = k;
    for round in 1..=1000 {
        let next = x25519::x25519(&k, &u);
        u = k;
        k = next;
        if round == 1 {
            assert_eq!(hex(&k), "422c8e7a6227d7bca1350b3e2bb7279f7897b87bb6854b783c60e80311ae3079");
        }
    }
    assert_eq!(hex(&k), "684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51");
}

#[test]
fn x25519_agreement_and_refusal() {
    // Section 6.1: Alice and Bob.
    let alice = x25519::SecretKey::from_bytes(
        &unhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
            .try_into()
            .unwrap(),
    );
    let bob = x25519::SecretKey::from_bytes(
        &unhex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
            .try_into()
            .unwrap(),
    );
    let (a, b) = (alice.public_key(), bob.public_key());
    assert_eq!(hex(&a), "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
    assert_eq!(hex(&b), "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
    let shared = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";
    assert_eq!(hex(&alice.agree(&b).unwrap()), shared);
    assert_eq!(hex(&bob.agree(&a).unwrap()), shared);
    // A point of small order (here u = 0, and u = 1) makes the result all zeros: refused.
    assert!(alice.agree(&[0; 32]).is_none());
    let mut one = [0u8; 32];
    one[0] = 1;
    assert!(alice.agree(&one).is_none());
}

#[test]
fn x25519_against_openssl() {
    let dir = std::env::temp_dir().join(format!("pbr-x25519-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut rng = Rng(0x2551_9255);
    for round in 0..12 {
        let (ours, theirs): ([u8; 32], [u8; 32]) =
            (rng.bytes(32).try_into().unwrap(), rng.bytes(32).try_into().unwrap());
        let their_public = x25519::SecretKey::from_bytes(&theirs).public_key();
        // OpenSSL's files: our private key wrapped in PKCS #8, their public key in
        // SubjectPublicKeyInfo, both DER, with X25519's OID 1.3.101.110.
        let mut key = unhex("302e020100300506032b656e04220420");
        key.extend_from_slice(&ours);
        let mut peer = unhex("302a300506032b656e032100");
        peer.extend_from_slice(&their_public);
        let (key_path, peer_path) = (dir.join("key.der"), dir.join("peer.der"));
        std::fs::write(&key_path, &key).unwrap();
        std::fs::write(&peer_path, &peer).unwrap();
        let out = Command::new("openssl")
            .args(["pkeyutl", "-derive", "-keyform", "DER", "-inkey"])
            .arg(&key_path)
            .args(["-peerform", "DER", "-peerkey"])
            .arg(&peer_path)
            .output();
        let Ok(out) = out else {
            std::eprintln!("skipped: no openssl");
            return;
        };
        assert!(out.status.success(), "openssl couldn't derive");
        let mine = x25519::SecretKey::from_bytes(&ours).agree(&their_public).unwrap();
        assert_eq!(hex(&mine), hex(&out.stdout), "round {round}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- SLH-DSA-SHAKE-256s ------------------------------------------------------------------

use crate::slhdsa;

/// The PKCS #8 wrapping OpenSSL uses for an SLH-DSA-SHAKE-256s private key (OID
/// 2.16.840.1.101.3.4.3.30), before the 128 raw bytes.
const SLH_PKCS8: &str = "308193020100300b060960864801650304031e048180";

/// OpenSSL makes a key; ours, from the same seeds, must find the same PK.root; signing is
/// deterministic in both, so the signatures must be the same bytes; each checks the other's;
/// and any change is refused.
#[test]
fn slhdsa_against_openssl() {
    let dir = std::env::temp_dir().join(format!("pbr-slhdsa-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key_path = dir.join("key.der");
    let made = Command::new("openssl")
        .args(["genpkey", "-algorithm", "SLH-DSA-SHAKE-256s", "-outform", "DER", "-out"])
        .arg(&key_path)
        .status();
    match made {
        Ok(s) if s.success() => {}
        _ => {
            std::eprintln!("skipped: no openssl with SLH-DSA (3.5 or later)");
            return;
        }
    }
    let der = std::fs::read(&key_path).unwrap();
    assert_eq!(hex(&der[..22]), SLH_PKCS8);
    let raw: [u8; slhdsa::SECRET_KEY_BYTES] = der[22..].try_into().unwrap();
    let key = slhdsa::SecretKey::from_bytes(&raw).expect("our PK.root differs from OpenSSL's");
    let public = key.public();

    let msg = b"PrettyBigRock 2.0.0-beta.1 release manifest";
    let msg_path = dir.join("msg");
    let sig_path = dir.join("sig");
    std::fs::write(&msg_path, msg).unwrap();
    let ok = Command::new("openssl")
        .args([
            "pkeyutl",
            "-sign",
            "-rawin",
            "-keyform",
            "DER",
            "-pkeyopt",
            "deterministic:1",
            "-inkey",
        ])
        .arg(&key_path)
        .arg("-in")
        .arg(&msg_path)
        .arg("-out")
        .arg(&sig_path)
        .status()
        .unwrap();
    assert!(ok.success(), "openssl couldn't sign");
    let theirs = std::fs::read(&sig_path).unwrap();
    assert_eq!(theirs.len(), slhdsa::SIGNATURE_BYTES);
    let ours = key.sign(msg, &[]).unwrap();
    assert!(ours == theirs, "our signature differs from OpenSSL's");
    assert!(slhdsa::verify(&public, msg, &[], &theirs));

    // OpenSSL checks ours, with a context too.
    let with_context = key.sign(msg, b"pbr").unwrap();
    assert!(slhdsa::verify(&public, msg, b"pbr", &with_context));
    assert!(!slhdsa::verify(&public, msg, &[], &with_context), "context ignored");
    std::fs::write(&sig_path, &ours).unwrap();
    let ok = Command::new("openssl")
        .args(["pkeyutl", "-verify", "-rawin", "-keyform", "DER", "-inkey"])
        .arg(&key_path)
        .arg("-in")
        .arg(&msg_path)
        .arg("-sigfile")
        .arg(&sig_path)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(ok.success(), "OpenSSL refused our signature");

    // One bit changed anywhere is refused: in R, in the FORS signature, in each layer of the
    // hypertree's.
    assert!(!slhdsa::verify(&public, b"another message", &[], &ours));
    for at in [0, 32 + 100, 32 + 22 * 15 * 32 + 5, slhdsa::SIGNATURE_BYTES - 1] {
        let mut bad = ours.clone();
        bad[at] ^= 1;
        assert!(!slhdsa::verify(&public, msg, &[], &bad), "a change at byte {at} was accepted");
    }
    assert!(!slhdsa::verify(&public, msg, &[], &ours[..ours.len() - 1]), "a short signature");
    let mut other = public;
    other[40] ^= 1;
    assert!(!slhdsa::verify(&other, msg, &[], &ours), "another key");
    // A key file whose PK.root doesn't match its seeds is refused.
    let mut damaged = raw;
    damaged[100] ^= 1;
    assert!(slhdsa::SecretKey::from_bytes(&damaged).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- BLAKE2b and Argon2id ----------------------------------------------------------------

use crate::argon2;
use crate::blake2b::Blake2b;

#[test]
fn blake2b_against_python_at_every_length() {
    let mut rng = Rng(0xb1a2_2b00);
    let data = rng.bytes(400);
    let cases: Vec<(usize, usize)> = (0..=300).map(|n| (n, 1 + n % 64)).collect();
    let script = "import sys,hashlib\nfor l in sys.stdin:\n n,h=l.split(); print(hashlib.blake2b(bytes.fromhex(h[1:]),digest_size=int(n)).hexdigest())";
    let lines: String = cases.iter().map(|(n, o)| format!("{o} x{}\n", hex(&data[..*n]))).collect();
    let Some(out) = run("python3", &["-I", "-c", script], lines.as_bytes()) else {
        std::eprintln!("skipped: no python3");
        return;
    };
    let answers = String::from_utf8(out).unwrap();
    for ((n, o), want) in cases.iter().zip(answers.lines()) {
        let mut h = Blake2b::new(*o);
        for piece in data[..*n].chunks(1 + n % 9) {
            h.update(piece);
        }
        let mut got = std::vec![0u8; *o];
        h.finish_into(&mut got);
        assert_eq!(hex(&got), want, "{n} bytes, {o} out");
    }
    assert_eq!(answers.lines().count(), cases.len());
}

#[test]
fn argon2id_rfc9106_vector() {
    // RFC 9106, section 5.3.
    let params = argon2::Params {
        passes: 3,
        memory_kib: 32,
        lanes: 4,
        salt: &[2; 16],
        secret: &[3; 8],
        associated: &[4; 12],
    };
    let mut tag = [0u8; 32];
    argon2::argon2id(&[1; 32], &params, &mut tag).unwrap();
    assert_eq!(hex(&tag), "0d640df58d78766c08c037a34a8b53c9d01ef0452d75b65eb52520e96b01e659");
}

#[test]
fn argon2id_against_openssl() {
    // Argon2id came to OpenSSL in 3.2; GitHub's Ubuntu 24.04 has 3.0 (note 0043, section 1).
    let has = Command::new("openssl").args(["list", "-kdf-algorithms"]).output();
    if !has.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("ARGON2ID")) {
        std::eprintln!("skipped: no openssl with Argon2id (3.2 or later)");
        return;
    }
    let cases = [
        ("correct horse battery staple", "saltsaltsalt", 1u32, 8u32, 1u32, 32usize),
        ("a passphrase", "0123456789abcdef", 2, 64, 2, 32),
        ("another", "pepper and salt!", 3, 256, 4, 64),
        ("short tag", "sixteen bytes!!!", 1, 100, 3, 16),
        ("long tag", "salt salt salt s", 2, 32, 1, 100),
    ];
    for (pass, salt, iter, mem, lanes, len) in cases {
        let args = [
            "kdf".to_string(),
            "-keylen".into(),
            len.to_string(),
            "-kdfopt".into(),
            format!("pass:{pass}"),
            "-kdfopt".into(),
            format!("salt:{salt}"),
            "-kdfopt".into(),
            format!("iter:{iter}"),
            "-kdfopt".into(),
            format!("memcost:{mem}"),
            "-kdfopt".into(),
            format!("lanes:{lanes}"),
            "ARGON2ID".into(),
        ];
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let Some(out) = run("openssl", &args, &[]) else {
            std::eprintln!("skipped: no openssl");
            return;
        };
        let want: String =
            String::from_utf8(out).unwrap().trim().split(':').collect::<String>().to_lowercase();
        let params = argon2::Params {
            passes: iter,
            memory_kib: mem,
            lanes,
            salt: salt.as_bytes(),
            secret: &[],
            associated: &[],
        };
        let mut tag = std::vec![0u8; len];
        argon2::argon2id(pass.as_bytes(), &params, &mut tag).unwrap();
        assert_eq!(hex(&tag), want, "{pass:?} t={iter} m={mem} p={lanes} len={len}");
    }
}

/// Both ways of multiplying in GF(2^128) are *bilinear*: only shifts, XORs and carry-less
/// products. So if they agree on every pair of single bits, they agree on every pair of numbers.
#[test]
fn both_ghash_multiplications_agree_on_every_pair_of_bits() {
    if !crate::aes::fast() {
        std::println!("no AES instructions here: skipped");
        return;
    }
    for i in 0..128 {
        for j in 0..128 {
            let (x, y) = (1u128 << i, 1u128 << j);
            // SAFETY: `fast` says the processor has the instructions.
            let fast = unsafe { crate::aes::internals::gf128_mul_fast(x, y) };
            assert_eq!(fast, crate::aes::internals::gf128_mul(x, y), "bits {i} and {j}");
        }
    }
}
