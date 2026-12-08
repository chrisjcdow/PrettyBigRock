// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Deflate on the host: streams made by hand, the standards' known answers, hostile streams
//! (every kind of damage a reader must refuse), and Python's `zlib` and `gzip` modules both
//! ways on random and real data at every level and many sizes (note 0040, Testing). A
//! cross-check whose tool isn't installed says so and is skipped.

use super::*;
use std::format;
use std::process::{Command, Stdio};
use std::string::String;
use std::vec;
use std::vec::Vec;

const ALL_LEVELS: [Level; 4] = [Level::Store, Level::Fast, Level::Default, Level::Best];

/// A small, fixed-seed generator for test inputs (not for anything secret).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Test inputs of `n` bytes, of several kinds: random, few symbols, runs, text-like, zeros.
fn make_data(kind: usize, n: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ seed.wrapping_mul(0x1234_5678_9ABC_DEF1) | 1);
    match kind {
        0 => (0..n).map(|_| rng.next() as u8).collect(),
        1 => (0..n).map(|_| b"abcd"[rng.below(4)]).collect(),
        2 => {
            let mut v = Vec::with_capacity(n);
            while v.len() < n {
                let b = rng.next() as u8;
                let run = 1 + rng.below(300);
                v.extend(std::iter::repeat_n(b, run.min(n - v.len())));
            }
            v
        }
        3 => {
            let words: [&[u8]; 12] = [
                b"the ",
                b"rock ",
                b"pretty ",
                b"big ",
                b"capability ",
                b"kernel ",
                b"and ",
                b"of ",
                b"a ",
                b"system.\n",
                b"picture ",
                b"window ",
            ];
            let mut v = Vec::with_capacity(n + 16);
            while v.len() < n {
                v.extend_from_slice(words[rng.below(words.len())]);
            }
            v.truncate(n);
            v
        }
        _ => vec![0; n],
    }
}

/// Real files from this repository: source text and a bitmap.
fn real_files() -> Vec<&'static [u8]> {
    vec![
        include_bytes!("decode.rs"),
        include_bytes!("encode.rs"),
        include_bytes!("../../../tests/data/classic-1.3-rock.bmp"),
        include_bytes!("../../../Cargo.toml"),
    ]
}

const SIZES: [usize; 24] = [
    0, 1, 2, 3, 4, 5, 10, 100, 257, 258, 259, 1000, 4096, 32767, 32768, 32769, 65534, 65535, 65536,
    65537, 70000, 100_000, 140_000, 300_000,
];

// ---- Python's zlib, in batches ---------------------------------------------------------

/// Runs `python3 -I -c script`, giving it `input`; its output, or `None` if Python isn't
/// installed. (-I: Python's isolated mode, which ignores the folder and environment.)
fn run(script: &str, input: &[u8]) -> Option<Vec<u8>> {
    use std::io::Write;
    let mut child = Command::new("python3")
        .args(["-I", "-c", script])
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
    assert!(out.status.success(), "python3 failed");
    Some(out.stdout)
}

/// Frames: a request is a list of `[mode u8][level u8][length u32 le][bytes]`, an answer a
/// list of `[length u32 le][bytes]` (length 0xFFFFFFFF: Python refused the input).
fn frame(mode: u8, level: u8, data: &[u8]) -> Vec<u8> {
    let mut f = vec![mode, level];
    f.extend_from_slice(&(data.len() as u32).to_le_bytes());
    f.extend_from_slice(data);
    f
}

fn unframe(mut out: &[u8]) -> Vec<Option<Vec<u8>>> {
    let mut v = Vec::new();
    while !out.is_empty() {
        let n = u32::from_le_bytes(out[..4].try_into().unwrap());
        out = &out[4..];
        if n == u32::MAX {
            v.push(None);
        } else {
            v.push(Some(out[..n as usize].to_vec()));
            out = &out[n as usize..];
        }
    }
    v
}

/// Mode 0 zlib, 1 raw deflate, 2 gzip. Decompression ignores the level byte.
const PY_COMPRESS: &str = r#"
import sys, zlib, gzip, struct
data = sys.stdin.buffer.read(); i = 0; out = sys.stdout.buffer
while i < len(data):
    mode, level, n = struct.unpack_from('<BBI', data, i); i += 6
    body = data[i:i+n]; i += n
    if mode == 0:
        r = zlib.compress(body, level)
    elif mode == 1:
        c = zlib.compressobj(level, zlib.DEFLATED, -15); r = c.compress(body) + c.flush()
    elif mode == 2:
        r = gzip.compress(body, level)
    elif mode == 3:
        try: r = zlib.decompress(body)
        except zlib.error: r = None
    elif mode == 4:
        try: r = zlib.decompress(body, -15)
        except zlib.error: r = None
    else:
        try: r = gzip.decompress(body)
        except Exception: r = None
    out.write(struct.pack('<I', 0xFFFFFFFF if r is None else len(r)))
    if r is not None: out.write(r)
"#;

/// Everything Python's zlib and gzip can be asked, one process for all.
fn python(requests: &[(u8, u8, &[u8])]) -> Option<Vec<Option<Vec<u8>>>> {
    let mut input = Vec::new();
    for &(mode, level, data) in requests {
        input.extend(frame(mode, level, data));
    }
    let out = run(PY_COMPRESS, &input);
    if out.is_none() {
        std::eprintln!("python3 not installed: cross-check skipped");
    }
    out.map(|o| unframe(&o))
}

fn corpus() -> Vec<Vec<u8>> {
    let mut v = Vec::new();
    for (k, &n) in SIZES.iter().enumerate() {
        for kind in 0..5 {
            // Big zero files and big random files are made once, not for every kind of size.
            if n > 140_000 && kind != k % 5 {
                continue;
            }
            v.push(make_data(kind, n, (k * 7 + kind) as u64));
        }
    }
    for f in real_files() {
        v.push(f.to_vec());
        v.push(f[..f.len() / 3].to_vec());
    }
    v
}

#[test]
fn we_read_what_python_writes_at_every_level() {
    let data = corpus();
    let mut requests = Vec::new();
    for d in &data {
        for level in [0u8, 1, 2, 4, 6, 9] {
            for mode in 0..3 {
                requests.push((mode, level, d.as_slice()));
            }
        }
    }
    let Some(answers) = python(&requests) else { return };
    for (req, ans) in requests.iter().zip(&answers) {
        let (mode, level, d) = *req;
        let packed = ans.as_ref().expect("python compresses");
        let max = d.len();
        let got = match mode {
            0 => zlib_decompress(packed, max),
            1 => inflate(packed, max),
            _ => gzip_decompress(packed, max),
        };
        assert_eq!(got.as_deref(), Ok(d), "mode {mode} level {level} size {}", d.len());
        // One byte short of room is refused, never truncated (if there is any output).
        if !d.is_empty() {
            let short = match mode {
                0 => zlib_decompress(packed, max - 1),
                1 => inflate(packed, max - 1),
                _ => gzip_decompress(packed, max - 1),
            };
            assert_eq!(short, Err(InflateError::TooBig));
        }
    }
}

#[test]
fn python_reads_what_we_write_at_every_level() {
    let data = corpus();
    let mut packed = Vec::new();
    let mut requests: Vec<(u8, u8, Vec<u8>)> = Vec::new();
    for d in &data {
        for level in ALL_LEVELS {
            let (z, raw, gz) =
                (zlib_compress(d, level), deflate(d, level), gzip_compress(d, level));
            // Our own reader agrees first.
            assert_eq!(zlib_decompress(&z, d.len()).as_deref(), Ok(d.as_slice()));
            assert_eq!(inflate(&raw, d.len()).as_deref(), Ok(d.as_slice()));
            assert_eq!(gzip_decompress(&gz, d.len()).as_deref(), Ok(d.as_slice()));
            packed.push((d.as_slice(), z, raw, gz));
        }
    }
    for (_, z, raw, gz) in &packed {
        requests.push((3, 0, z.clone()));
        requests.push((4, 0, raw.clone()));
        requests.push((5, 0, gz.clone()));
    }
    let refs: Vec<(u8, u8, &[u8])> =
        requests.iter().map(|(m, l, d)| (*m, *l, d.as_slice())).collect();
    let Some(answers) = python(&refs) else { return };
    for (i, (orig, ..)) in packed.iter().enumerate() {
        for k in 0..3 {
            assert_eq!(answers[i * 3 + k].as_deref(), Some(*orig), "case {i} form {k}");
        }
    }
}

#[test]
fn compression_actually_compresses() {
    // The ratios the levels should reach on text, with a margin: a regression in matching or
    // in the codes shows up here, where the round trips still pass.
    let text = make_data(3, 200_000, 1);
    let fast = deflate(&text, Level::Fast).len();
    let default = deflate(&text, Level::Default).len();
    let best = deflate(&text, Level::Best).len();
    assert!(best <= default && default <= fast + fast / 50, "{fast} {default} {best}");
    assert!(default < text.len() / 3, "{default} of {}", text.len());
    let zeros = vec![0u8; 1 << 20];
    assert!(deflate(&zeros, Level::Default).len() < 2000);
    // Random data is stored, with a few bytes of overhead per 65535.
    let random = make_data(0, 100_000, 2);
    assert!(deflate(&random, Level::Best).len() <= random.len() + 20);
    // Against zlib itself, when Python is there: within 15 percent of its level 6 on text.
    if let Some(a) = python(&[(0, 6, &text)]) {
        let theirs = a[0].as_ref().unwrap().len();
        assert!(default * 100 <= theirs * 115 + 200, "ours {default}, zlib {theirs}");
    }
}

// ---- Known answers ------------------------------------------------------------------------

#[test]
fn checksums_known_answers() {
    // From Wikipedia's Adler-32 article.
    assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    assert_eq!(adler32(b""), 1);
    let big = vec![0xFFu8; 100_000];
    let mut a = adler32(&big[..12345]);
    a = adler32_update(a, &big[12345..]);
    assert_eq!(a, adler32(&big));
    // 100,000 bytes of 0xFF: worked out with Python's zlib.adler32.
    if let Some(out) = run("import sys,zlib;print(zlib.adler32(b'\\xff'*100000))", b"") {
        assert_eq!(String::from_utf8(out).unwrap().trim(), format!("{}", adler32(&big)));
    }
}

#[test]
fn zlib_known_streams() {
    // What zlib itself writes for "abc", "hello world" and nothing.
    let abc = [0x78, 0x9c, 0x4b, 0x4c, 0x4a, 0x06, 0x00, 0x02, 0x4d, 0x01, 0x27];
    assert_eq!(zlib_decompress(&abc, 10).unwrap(), b"abc");
    let hello = [
        0x78, 0x9c, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0x28, 0xcf, 0x2f, 0xca, 0x49, 0x01, 0x00,
        0x1a, 0x0b, 0x04, 0x5d,
    ];
    assert_eq!(zlib_decompress(&hello, 11).unwrap(), b"hello world");
    let empty = [0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01];
    assert_eq!(zlib_decompress(&empty, 0).unwrap(), b"");
    // And our writer's output for those is the same bytes zlib's level 6 gives.
    assert_eq!(zlib_compress(b"abc", Level::Default), abc);
    assert_eq!(zlib_compress(b"hello world", Level::Default), hello);
    assert_eq!(zlib_compress(b"", Level::Default), empty);
}

/// A tiny bit packer for building streams by hand.
struct Bw {
    bytes: Vec<u8>,
    n: u32,
}
impl Bw {
    fn new() -> Bw {
        Bw { bytes: Vec::new(), n: 0 }
    }
    /// `bits` bits of `v`, least significant first (extra bits, header fields).
    fn bits(&mut self, v: u32, bits: u32) -> &mut Bw {
        for k in 0..bits {
            if self.n.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |=
                (((v.checked_shr(k).unwrap_or(0)) & 1) as u8) << (self.n % 8);
            self.n += 1;
        }
        self
    }
    /// A Huffman code, most significant bit first.
    fn code(&mut self, v: u32, bits: u32) -> &mut Bw {
        for k in (0..bits).rev() {
            self.bits((v >> k) & 1, 1);
        }
        self
    }
    /// A literal/length symbol of the fixed code.
    fn fixed(&mut self, sym: u32) -> &mut Bw {
        match sym {
            0..=143 => self.code(0x30 + sym, 8),
            144..=255 => self.code(0x190 + sym - 144, 9),
            256..=279 => self.code(sym - 256, 7),
            _ => self.code(0xC0 + sym - 280, 8),
        }
    }
}

/// A fixed block: the bytes `lits`, then a match (length `len`, distance `dist`, taken as the
/// codes `len_sym`, `dist_sym` with no extra bits), then end of block.
fn fixed_stream(lits: &[u8], matched: Option<(u32, u32)>) -> Vec<u8> {
    let mut w = Bw::new();
    w.bits(1, 1).bits(1, 2);
    for &b in lits {
        w.fixed(u32::from(b));
    }
    if let Some((len_sym, dist_sym)) = matched {
        w.fixed(len_sym).code(dist_sym, 5);
    }
    w.fixed(256);
    w.bytes
}

#[test]
fn hand_made_streams() {
    // A stored block: "hi".
    assert_eq!(inflate(&[1, 2, 0, 0xFD, 0xFF, b'h', b'i'], 10).unwrap(), b"hi");
    // Fixed codes: "a", then length 3 (symbol 257) distance 1 (code 0): "aaaa".
    assert_eq!(inflate(&fixed_stream(b"a", Some((257, 0))), 10).unwrap(), b"aaaa");
    // "ab", length 4 (258), distance 2 (code 1): "ababab".
    assert_eq!(inflate(&fixed_stream(b"ab", Some((258, 1))), 10).unwrap(), b"ababab");
    // Several blocks: stored (not last), fixed (last).
    let mut s = vec![0, 1, 0, 0xFE, 0xFF, b'x'];
    s.extend(fixed_stream(b"yz", None));
    assert_eq!(inflate(&s, 10).unwrap(), b"xyz");
    // Length 258 (symbol 285, no extra bits) at distance 1: 259 bytes from one.
    let out = inflate(&fixed_stream(b"q", Some((285, 0))), 300).unwrap();
    assert_eq!(out, vec![b'q'; 259]);
}

#[test]
fn rfc_code_example() {
    // RFC 1951, section 3.2.2: lengths (3,3,3,3,3,2,4,4) give A=010 B=011 C=100 D=101 E=110
    // F=00 G=1110 H=1111.
    let h = Huffman::new(&[3, 3, 3, 3, 3, 2, 4, 4], false).unwrap();
    let codes: [(&str, u16); 8] = [
        ("010", 0),
        ("011", 1),
        ("100", 2),
        ("101", 3),
        ("110", 4),
        ("00", 5),
        ("1110", 6),
        ("1111", 7),
    ];
    for (code, sym) in codes {
        let mut w = Bw::new();
        for c in code.chars() {
            w.bits(u32::from(c == '1'), 1);
        }
        w.bits(0, 24);
        let mut bits = Bits::new(&w.bytes);
        bits.refill();
        assert_eq!(h.decode(&mut bits), Ok(sym), "{code}");
        assert_eq!(bits.count as usize, 8 * w.bytes.len() - code.len(), "{code}");
    }
}

use crate::decode::{Bits, Huffman};

#[test]
fn long_codes_decode() {
    // A code with lengths 1, 2, ..., 14, 15, 15: the longest codes (beyond the quick table)
    // go the slow way.
    let mut lens: Vec<u8> = (1..=15).collect();
    lens.push(15);
    let h = Huffman::new(&lens, false).unwrap();
    // The code for symbol k (k < 15) is k ones then a zero... canonical: 0, 10, 110, ...
    for sym in 0..16usize {
        let mut w = Bw::new();
        let ones = if sym == 15 { 15 } else { sym };
        for _ in 0..ones {
            w.bits(1, 1);
        }
        if sym < 15 {
            w.bits(0, 1);
        }
        w.bits(0, 32);
        let mut bits = Bits::new(&w.bytes);
        bits.refill();
        let got = h.decode(&mut bits).unwrap();
        // Symbols 14 and 15 both have length 15: all ones then 0 or 1 at the last place.
        assert!(got as usize == sym || (sym >= 14 && got >= 14), "{sym} {got}");
    }
}

// ---- Hostile streams ----------------------------------------------------------------------

#[test]
fn bad_blocks_are_refused() {
    assert_eq!(inflate(&[], 10), Err(InflateError::Truncated));
    assert_eq!(inflate(&[0x07], 10), Err(InflateError::BadBlockType));
    // A stored block whose length and check copy disagree.
    assert_eq!(inflate(&[1, 2, 0, 0xFD, 0xFE, 1, 2], 10), Err(InflateError::StoredLengthMismatch));
    // A stored block that runs past the data.
    assert_eq!(inflate(&[1, 5, 0, 0xFA, 0xFF, 1, 2], 10), Err(InflateError::Truncated));
    // Not the last block, and nothing follows.
    assert_eq!(inflate(&[0, 0, 0, 0xFF, 0xFF], 10), Err(InflateError::Truncated));
    // Bytes after the final block.
    let mut s = fixed_stream(b"a", None);
    s.push(0);
    assert_eq!(inflate(&s, 10), Err(InflateError::TrailingData));
    // The stream's missing end-of-block.
    let mut w = Bw::new();
    w.bits(1, 1).bits(1, 2).fixed(97);
    assert_eq!(inflate(&w.bytes, 10), Err(InflateError::Truncated));
}

#[test]
fn bad_matches_are_refused() {
    // A copy from before the start: no byte yet, distance 1.
    assert_eq!(inflate(&fixed_stream(b"", Some((257, 0))), 10), Err(InflateError::DistanceTooFar));
    // One byte written, distance 2.
    assert_eq!(inflate(&fixed_stream(b"a", Some((257, 1))), 10), Err(InflateError::DistanceTooFar));
    // Length symbols 286 and 287, which are never used.
    assert_eq!(inflate(&fixed_stream(b"a", Some((286, 0))), 10), Err(InflateError::BadSymbol));
    assert_eq!(inflate(&fixed_stream(b"a", Some((287, 0))), 10), Err(InflateError::BadSymbol));
    // Distance codes 30 and 31.
    assert_eq!(inflate(&fixed_stream(b"a", Some((257, 30))), 10), Err(InflateError::BadSymbol));
    assert_eq!(inflate(&fixed_stream(b"a", Some((257, 31))), 10), Err(InflateError::BadSymbol));
}

/// A dynamic block's header with the given `hlit`, `hdist`, and code length code lengths
/// (in the order of CL_ORDER), followed by `rest`.
fn dynamic(hlit: u32, hdist: u32, cl: &[u32], rest: impl FnOnce(&mut Bw)) -> Vec<u8> {
    let mut w = Bw::new();
    w.bits(1, 1).bits(2, 2).bits(hlit - 257, 5).bits(hdist - 1, 5).bits(cl.len() as u32 - 4, 4);
    for &c in cl {
        w.bits(c, 3);
    }
    rest(&mut w);
    w.bytes
}

#[test]
fn bad_tables_are_refused() {
    // Too many literal/length or distance codes.
    assert_eq!(inflate(&dynamic(287, 1, &[0; 4], |_| {}), 10), Err(InflateError::TooManyCodes));
    assert_eq!(inflate(&dynamic(257, 31, &[0; 4], |_| {}), 10), Err(InflateError::TooManyCodes));
    // The code length code itself: three codes of length 1 (oversubscribed).
    assert_eq!(
        inflate(&dynamic(257, 1, &[1, 1, 1, 0], |_| {}), 10),
        Err(InflateError::OversubscribedCode)
    );
    // ... and one code of length 2 (incomplete).
    assert_eq!(
        inflate(&dynamic(257, 1, &[2, 0, 0, 0], |_| {}), 10),
        Err(InflateError::IncompleteCode)
    );
    // A code length code of two 1-bit codes (symbols 16 and 17: CL_ORDER's first two). The first
    // symbol written is 16 (a repeat) with nothing before it to repeat.
    assert_eq!(
        inflate(
            &dynamic(257, 1, &[1, 1, 0, 0], |w| {
                w.code(0, 1).bits(0, 2);
            }),
            10
        ),
        Err(InflateError::BadCodeLengths)
    );
    // Symbols 0 and 17 as the two codes (lengths at CL_ORDER positions 1 for 17 and 3 for 0):
    // CL_ORDER = 16,17,18,0 so cl = [0,1,0,1]: 17 -> code 0, 0 -> code 1.
    // 17 with 7 (10 zeros) 26 times is more than 258 lengths: 258 = hlit + hdist.
    let overflow = dynamic(257, 1, &[0, 1, 0, 1], |w| {
        for _ in 0..30 {
            w.code(1, 1).bits(7, 3);
        }
    });
    assert_eq!(inflate(&overflow, 10), Err(InflateError::BadCodeLengths));
    // All 258 lengths zero: the block has no end-of-block code. (25 runs of 10 and one of 8.)
    let no_eob = dynamic(257, 1, &[0, 1, 0, 1], |w| {
        for _ in 0..25 {
            w.code(1, 1).bits(7, 3);
        }
        w.code(1, 1).bits(5, 3);
    });
    assert_eq!(inflate(&no_eob, 10), Err(InflateError::NoEndOfBlock));
}

/// A dynamic block, written by hand, whose literal code is `lit_lengths` for symbols 0.. and
/// whose distance code is `dist_lengths`, using the code length code {0..=15 as 4-bit codes}.
fn dynamic_with(lit_lengths: &[u8], dist_lengths: &[u8], body: impl FnOnce(&mut Bw)) -> Vec<u8> {
    // The code length code: symbols 0 to 15 each 4 bits long (a complete code of 16). The
    // symbols 16, 17 and 18 are unused. In CL_ORDER (16 17 18 0 8 7 9 6 10 5 11 4 12 3 13 2 14
    // 1 15) the lengths are 0 0 0 4 4 4 ... 4, all 19 given.
    let mut cl = [0u32; 19];
    for (i, &slot) in tables::CL_ORDER.iter().enumerate() {
        cl[i] = if slot < 16 { 4 } else { 0 };
    }
    dynamic(lit_lengths.len() as u32, dist_lengths.len() as u32, &cl, |w| {
        for &l in lit_lengths.iter().chain(dist_lengths) {
            w.code(u32::from(l), 4);
        }
        body(w);
    })
}

#[test]
fn dynamic_blocks_by_hand() {
    // Literal code: 'a' (97), 'b' (98), end of block (256) each 2 bits... that is three codes
    // in a 2-bit code (incomplete); give 'a' and 256 1 bit each instead.
    let mut lit = vec![0u8; 257];
    lit[97] = 1;
    lit[256] = 1;
    let ok = dynamic_with(&lit, &[1], |w| {
        w.code(0, 1).code(0, 1).code(1, 1);
    });
    assert_eq!(inflate(&ok, 10).unwrap(), b"aa");
    // Incomplete literal code: only 'a', 1 bit.
    let mut only = vec![0u8; 257];
    only[97] = 1;
    assert_eq!(inflate(&dynamic_with(&only, &[1], |_| {}), 10), Err(InflateError::NoEndOfBlock));
    // Literal code of 'a' (2 bits) and 256 (2 bits): incomplete.
    let mut inc = vec![0u8; 257];
    inc[97] = 2;
    inc[256] = 2;
    assert_eq!(inflate(&dynamic_with(&inc, &[1], |_| {}), 10), Err(InflateError::IncompleteCode));
    // Oversubscribed: three 1-bit codes.
    let mut over = vec![0u8; 258];
    over[97] = 1;
    over[98] = 1;
    over[256] = 1;
    assert_eq!(
        inflate(&dynamic_with(&over, &[1], |_| {}), 10),
        Err(InflateError::OversubscribedCode)
    );
    // The one-distance exception: a single 1-bit distance code is allowed; using the unused
    // pattern (a 1 bit) is not.
    let mut lit2 = vec![0u8; 258];
    lit2[97] = 2;
    lit2[256] = 2;
    lit2[257] = 1;
    // Codes: 257 -> 0, 97 -> 10, 256 -> 11.
    let good = dynamic_with(&lit2, &[1], |w| {
        w.code(0b10, 2).code(0, 1).code(0, 1).code(0b11, 2); // 'a', copy len 3 dist 1, end
    });
    assert_eq!(inflate(&good, 10).unwrap(), b"aaaa");
    let bad = dynamic_with(&lit2, &[1], |w| {
        w.code(0b10, 2).code(0, 1).code(1, 1).code(0b11, 2);
    });
    assert_eq!(inflate(&bad, 10), Err(InflateError::BadCode));
    // No distance codes at all is allowed too, until a copy needs one.
    let none = dynamic_with(&lit2, &[0], |w| {
        w.code(0b10, 2).code(0b11, 2);
    });
    assert_eq!(inflate(&none, 10).unwrap(), b"a");
    let needs = dynamic_with(&lit2, &[0], |w| {
        w.code(0b10, 2).code(0, 1).code(0, 1).code(0b11, 2);
    });
    assert_eq!(inflate(&needs, 10), Err(InflateError::BadCode));
}

#[test]
fn bombs_are_errors_not_allocations() {
    let zeros = vec![0u8; 20 << 20];
    let packed = deflate(&zeros, Level::Default);
    assert!(packed.len() < 30_000);
    assert_eq!(inflate(&packed, 1 << 20), Err(InflateError::TooBig));
    assert_eq!(inflate(&packed, 0), Err(InflateError::TooBig));
    assert_eq!(inflate(&packed, zeros.len()).unwrap().len(), zeros.len());
    // The same through the wrappers.
    let z = zlib_compress(&zeros, Level::Fast);
    assert_eq!(zlib_decompress(&z, 1000), Err(InflateError::TooBig));
    let g = gzip_compress(&zeros, Level::Fast);
    assert_eq!(gzip_decompress(&g, 1000), Err(InflateError::TooBig));
    // A bound of usize::MAX asks for nothing up front, and still stops at the data's end.
    assert_eq!(inflate(&fixed_stream(b"hi", None), usize::MAX).unwrap(), b"hi");
}

#[test]
fn every_cut_short_stream_is_refused() {
    let data = make_data(3, 3000, 5);
    for level in ALL_LEVELS {
        // Raw, zlib and gzip: any proper prefix is refused (a raw prefix that ends exactly
        // at a block's end can't be a whole stream either, as the last block is flagged).
        let raw = deflate(&data, level);
        for cut in 0..raw.len() {
            assert!(inflate(&raw[..cut], 1 << 20).is_err(), "raw cut {cut}");
        }
        let z = zlib_compress(&data, level);
        for cut in 0..z.len() {
            assert!(zlib_decompress(&z[..cut], 1 << 20).is_err(), "zlib cut {cut}");
        }
        let g = gzip_compress(&data, level);
        for cut in 0..g.len() {
            assert!(gzip_decompress(&g[..cut], 1 << 20).is_err(), "gzip cut {cut}");
        }
    }
}

#[test]
fn damaged_streams_never_panic() {
    let data = make_data(3, 5000, 9);
    let mut rng = Rng(77);
    for level in ALL_LEVELS {
        let packed = deflate(&data, level);
        let z = zlib_compress(&data, level);
        let g = gzip_compress(&data, level);
        for _ in 0..1500 {
            for src in [&packed, &z, &g] {
                let mut bad = src.clone();
                for _ in 0..1 + rng.below(3) {
                    let at = rng.below(bad.len());
                    bad[at] ^= 1 << rng.below(8);
                }
                let _ = inflate(&bad, 1 << 16);
                let _ = zlib_decompress(&bad, 1 << 16);
                let _ = gzip_decompress(&bad, 1 << 16);
            }
        }
    }
    // Wholly random bytes, too.
    for _ in 0..3000 {
        let n = rng.below(200);
        let junk: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
        let _ = inflate(&junk, 1 << 16);
        let _ = zlib_decompress(&junk, 1 << 16);
        let _ = gzip_decompress(&junk, 1 << 16);
    }
}

#[test]
fn zlib_wrapper_errors() {
    let good = zlib_compress(b"some data to wrap", Level::Default);
    assert!(zlib_decompress(&good, 100).is_ok());
    // Wrong method, wrong window, damaged check bits, a preset dictionary.
    let mut bad = good.clone();
    bad[0] = 0x79;
    assert_eq!(zlib_decompress(&bad, 100), Err(InflateError::BadHeader));
    bad[0] = 0x88;
    assert_eq!(zlib_decompress(&bad, 100), Err(InflateError::BadHeader));
    let mut bad = good.clone();
    bad[1] ^= 1;
    assert_eq!(zlib_decompress(&bad, 100), Err(InflateError::BadHeader));
    let mut bad = good.clone();
    bad[1] = 0xBB; // 0x78BB: divisible by 31, with the dictionary flag set.
    assert_eq!((0x78 * 256 + 0xBB) % 31, 0);
    assert_eq!(zlib_decompress(&bad, 100), Err(InflateError::PresetDictionary));
    // A wrong checksum, a cut checksum, data after.
    let mut bad = good.clone();
    *bad.last_mut().unwrap() ^= 1;
    assert_eq!(zlib_decompress(&bad, 100), Err(InflateError::BadChecksum));
    assert_eq!(zlib_decompress(&good[..good.len() - 1], 100), Err(InflateError::Truncated));
    let mut long = good.clone();
    long.push(0);
    assert_eq!(zlib_decompress(&long, 100), Err(InflateError::TrailingData));
    // The prefix form reports how much it used and leaves the rest.
    assert_eq!(zlib_decompress_prefix(&long, 100).unwrap().1, good.len());
    assert_eq!(zlib_decompress(&[0x78], 10), Err(InflateError::Truncated));
}

#[test]
fn gzip_wrapper_and_header_fields() {
    let data = b"gzip body, gzip body, gzip body";
    let good = gzip_compress(data, Level::Default);
    assert_eq!(gzip_decompress(&good, 100).unwrap(), data);
    for (at, what) in [(0, 0x1E), (1, 0x8C), (2, 7)] {
        let mut bad = good.clone();
        bad[at] = what;
        assert_eq!(gzip_decompress(&bad, 100), Err(InflateError::BadHeader));
    }
    let mut bad = good.clone();
    bad[3] = 0x20; // a reserved flag
    assert_eq!(gzip_decompress(&bad, 100), Err(InflateError::BadHeader));
    let n = good.len();
    let mut bad = good.clone();
    bad[n - 8] ^= 1;
    assert_eq!(gzip_decompress(&bad, 100), Err(InflateError::BadChecksum));
    let mut bad = good.clone();
    bad[n - 1] ^= 1;
    assert_eq!(gzip_decompress(&bad, 100), Err(InflateError::BadSize));
    let mut long = good.clone();
    long.push(0);
    assert_eq!(gzip_decompress(&long, 100), Err(InflateError::TrailingData));
    assert_eq!(gzip_decompress(&good[..n - 3], 100), Err(InflateError::Truncated));

    // A header with every optional field: extra data, a name, a comment, a header check.
    let body = deflate(data, Level::Default);
    let mut head = vec![0x1F, 0x8B, 8, 4 | 8 | 16 | 2, 1, 2, 3, 4, 0, 3];
    head.extend_from_slice(&[3, 0, 9, 9, 9]); // extra: 3 bytes
    head.extend_from_slice(b"name.txt\0");
    head.extend_from_slice(b"a comment\0");
    let check = pbr_crc::crc32(&head) as u16;
    let mut full = head.clone();
    full.extend_from_slice(&check.to_le_bytes());
    full.extend_from_slice(&body);
    full.extend_from_slice(&pbr_crc::crc32(data).to_le_bytes());
    full.extend_from_slice(&(data.len() as u32).to_le_bytes());
    assert_eq!(gzip_decompress(&full, 100).unwrap(), data);
    // A damaged name (no terminator), a wrong header check.
    let mut bad = full.clone();
    bad[(head.len() - 10)..head.len()].fill(1);
    assert!(gzip_decompress(&bad, 100).is_err());
    let mut bad = full.clone();
    bad[head.len()] ^= 1;
    assert_eq!(gzip_decompress(&bad, 100), Err(InflateError::BadChecksum));
    // A claimed extra field longer than the file.
    let cut = vec![0x1F, 0x8B, 8, 4, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 1];
    assert_eq!(gzip_decompress(&cut, 100), Err(InflateError::Truncated));
    // Python reads our gzip and checks the same fields.
}

#[test]
fn writer_edge_cases() {
    // Every length of every kind of data under a few hundred bytes, at every level.
    for n in 0..300 {
        for kind in 0..5 {
            let d = make_data(kind, n, n as u64);
            for level in ALL_LEVELS {
                let p = deflate(&d, level);
                assert_eq!(inflate(&p, d.len()).as_deref(), Ok(d.as_slice()), "kind {kind} n {n}");
            }
        }
    }
    // Matches of the longest length and the farthest distance.
    let mut d = make_data(0, 32768, 1);
    d.extend_from_slice(&d.clone()[..300]);
    d.extend(vec![7u8; 600]);
    for level in ALL_LEVELS {
        let p = deflate(&d, level);
        assert_eq!(inflate(&p, d.len()).unwrap(), d);
    }
    // More tokens than a block holds, with the symbol mix changing between blocks.
    let mut d = make_data(0, 50_000, 3);
    d.extend(make_data(3, 80_000, 3));
    d.extend(make_data(2, 80_000, 3));
    for level in ALL_LEVELS {
        let p = deflate(&d, level);
        assert_eq!(inflate(&p, d.len()).unwrap(), d);
    }
}

#[test]
fn matches_across_the_window_edge() {
    // The same 5000-byte phrase repeated at distances around 32768.
    let phrase = make_data(0, 5000, 11);
    for gap in [32768 - 5000 - 1, 32768 - 5000, 32768 - 5000 + 1, 32768 - 5000 + 200] {
        let mut d = phrase.clone();
        d.extend(make_data(0, gap, gap as u64));
        d.extend_from_slice(&phrase);
        for level in [Level::Fast, Level::Default, Level::Best] {
            let p = deflate(&d, level);
            assert_eq!(inflate(&p, d.len()).unwrap(), d);
        }
    }
}
