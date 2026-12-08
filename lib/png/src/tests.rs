// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The PNG reader and writer on the host: pictures made by hand with known pixels, the PngSuite
//! (the official set of test pictures), `tools/png.py`'s independent reader and picture maker,
//! round trips on random pictures, and every kind of damaged file (note 0040, Testing). A
//! cross-check whose tool isn't installed says so and is skipped.

use super::*;
use pbr_deflate::{Level, zlib_compress};
use std::format;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::string::{String, ToString};
use std::vec;
use std::vec::Vec;

const BIG: usize = 1 << 30;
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

fn repo(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(path)
}

// ---- tools/png.py -------------------------------------------------------------------------

/// Runs `python3 -I tools/png.py args`: its output (or its refusal, as `Err`), or `None` if
/// Python isn't installed.
fn png_py(args: &[&str]) -> Option<Result<Vec<u8>, ()>> {
    let out = Command::new("python3")
        .arg("-I")
        .arg(repo("tools/png.py"))
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    Some(if out.status.success() { Ok(out.stdout) } else { Err(()) })
}

/// What `png.py rgba` and `make` write: width, height, then RGBA bytes; as a `Picture`.
fn from_py(out: &[u8]) -> Picture {
    let w = u32::from_le_bytes(out[0..4].try_into().unwrap());
    let h = u32::from_le_bytes(out[4..8].try_into().unwrap());
    let pixels = out[8..]
        .chunks_exact(4)
        .map(|p| {
            u32::from(p[3]) << 24 | u32::from(p[0]) << 16 | u32::from(p[1]) << 8 | u32::from(p[2])
        })
        .collect();
    Picture::new(w, h, pixels).expect("python's picture")
}

/// Splits a `read-many` or `make-many` answer into one picture (or refusal) for each file.
fn many(out: &[u8]) -> Vec<Option<Picture>> {
    let mut v = Vec::new();
    let mut at = 0;
    while at < out.len() {
        let word = |i: usize| u32::from_le_bytes(out[at + i..at + i + 4].try_into().unwrap());
        if word(0) != 0 {
            v.push(None);
            at += 4;
            continue;
        }
        let n = word(4) as usize * word(8) as usize * 4;
        v.push(Some(from_py(&out[at + 4..at + 12 + n])));
        at += 12 + n;
    }
    v
}

/// `tools/png.py read-many` on files: `None` if Python isn't installed.
fn py_read_many(paths: &[PathBuf]) -> Option<Vec<Option<Picture>>> {
    let args: Vec<&str> =
        core::iter::once("read-many").chain(paths.iter().map(|p| p.to_str().unwrap())).collect();
    Some(many(&png_py(&args)?.expect("png.py read-many")))
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pbr-png-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

// ---- Building files by hand ---------------------------------------------------------------

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out.extend_from_slice(&pbr_crc::update(pbr_crc::crc32(kind), body).to_be_bytes());
}

fn ihdr(w: u32, h: u32, depth: u8, colour: u8, interlace: u8) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&[depth, colour, 0, 0, interlace]);
    b
}

/// A file from a list of chunks, with their CRCs worked out.
fn build(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut out = SIGNATURE.to_vec();
    for (kind, body) in chunks {
        chunk(&mut out, kind, body);
    }
    out
}

/// A complete small file: `data` is the filtered rows, squeezed into `IDAT`.
fn file(
    w: u32,
    h: u32,
    depth: u8,
    colour: u8,
    interlace: u8,
    extra: &[(&[u8; 4], Vec<u8>)],
    data: &[u8],
) -> Vec<u8> {
    let mut chunks: Vec<(&[u8; 4], Vec<u8>)> =
        vec![(b"IHDR", ihdr(w, h, depth, colour, interlace))];
    chunks.extend(extra.iter().cloned());
    chunks.push((b"IDAT", zlib_compress(data, Level::Default)));
    chunks.push((b"IEND", vec![]));
    build(&chunks)
}

/// A file's chunks, split apart.
fn split(png: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut pos = 8;
    let mut v = Vec::new();
    while pos < png.len() {
        let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
        v.push((png[pos + 4..pos + 8].try_into().unwrap(), png[pos + 8..pos + 8 + len].to_vec()));
        pos += 12 + len;
    }
    v
}

fn join(chunks: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut out = SIGNATURE.to_vec();
    for (k, b) in chunks {
        chunk(&mut out, k, b);
    }
    out
}

fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    u32::from(a) << 24 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
}

fn pixels(png: &[u8]) -> Vec<u32> {
    decode(png, BIG).expect("a valid file").into_pixels()
}

/// A random picture: `kind` 0 noise, 1 flat colour with a few patches, 2 gradient, 3 noise
/// with random alpha.
fn random_picture(w: u32, h: u32, kind: usize, rng: &mut Rng) -> Picture {
    let mut px = Vec::with_capacity((w * h) as usize);
    for i in 0..w * h {
        let (x, y) = (i % w, i / w);
        let p = match kind {
            0 => rng.next() as u32 | 0xFF00_0000,
            1 => {
                if (x / 5 + y / 7) % 3 == 0 {
                    0xFF20_4060
                } else {
                    0xFFF0_F0E0
                }
            }
            2 => argb(
                255,
                (x * 255 / w.max(1)) as u8,
                (y * 255 / h.max(1)) as u8,
                ((x + y) * 3) as u8,
            ),
            _ => rng.next() as u32,
        };
        px.push(p);
    }
    Picture::new(w, h, px).unwrap()
}

// ---- Known pixels -------------------------------------------------------------------------

#[test]
fn small_pictures_by_hand() {
    // 1-bit grey, 3 wide, 2 high: rows 101 and 010, one filter byte (0) each. 1 is white.
    let g1 = file(3, 2, 1, 0, 0, &[], &[0, 0b1010_0000, 0, 0b0100_0000]);
    assert_eq!(
        pixels(&g1),
        [0xFFFF_FFFF, 0xFF00_0000, 0xFFFF_FFFF, 0xFF00_0000, 0xFFFF_FFFF, 0xFF00_0000]
    );
    // 2-bit grey: values 0 to 3 are 0, 85, 170, 255.
    let g2 = file(4, 1, 2, 0, 0, &[], &[0, 0b00_01_10_11]);
    assert_eq!(
        pixels(&g2),
        [
            argb(255, 0, 0, 0),
            argb(255, 85, 85, 85),
            argb(255, 170, 170, 170),
            argb(255, 255, 255, 255)
        ]
    );
    // 4-bit grey: multiples of 17.
    let g4 = file(3, 1, 4, 0, 0, &[], &[0, 0x1A, 0xF0]);
    assert_eq!(
        pixels(&g4),
        [argb(255, 17, 17, 17), argb(255, 170, 170, 170), argb(255, 255, 255, 255)]
    );
    // 16-bit RGBA, one pixel: 0xFFFF -> 255, 0x8000 -> 128 (127.50 rounds up), 0x0001 -> 0,
    // 0x1234 -> 18 (18.2).
    let c16 = file(1, 1, 16, 6, 0, &[], &[0, 0xFF, 0xFF, 0x80, 0x00, 0x00, 0x01, 0x12, 0x34]);
    assert_eq!(pixels(&c16), [argb(18, 255, 128, 0)]);
    // 16-bit grey with alpha.
    let ga16 = file(1, 1, 16, 4, 0, &[], &[0, 0x40, 0x00, 0xFF, 0xFF]);
    assert_eq!(pixels(&ga16), [argb(255, 64, 64, 64)]);
    // 8-bit grey with alpha, RGB, RGBA.
    let ga8 = file(2, 1, 8, 4, 0, &[], &[0, 10, 20, 30, 40]);
    assert_eq!(pixels(&ga8), [argb(20, 10, 10, 10), argb(40, 30, 30, 30)]);
    let rgb = file(2, 1, 8, 2, 0, &[], &[0, 1, 2, 3, 4, 5, 6]);
    assert_eq!(pixels(&rgb), [argb(255, 1, 2, 3), argb(255, 4, 5, 6)]);
    let rgba = file(1, 1, 8, 6, 0, &[], &[0, 1, 2, 3, 4]);
    assert_eq!(pixels(&rgba), [argb(4, 1, 2, 3)]);
    // Palette, 2 bits, with tRNS giving the first entry alpha 7 (the others stay opaque).
    let pal = vec![(b"PLTE", vec![10, 11, 12, 20, 21, 22, 30, 31, 32]), (b"tRNS", vec![7])];
    let p2 = file(4, 1, 2, 3, 0, &pal, &[0, 0b00_01_10_01]);
    assert_eq!(
        pixels(&p2),
        [argb(7, 10, 11, 12), argb(255, 20, 21, 22), argb(255, 30, 31, 32), argb(255, 20, 21, 22)]
    );
    // Grey tRNS: the grey value 0 is see-through (8 bits).
    let gt = file(2, 1, 8, 0, 0, &[(b"tRNS", vec![0, 0])], &[0, 0, 9]);
    assert_eq!(pixels(&gt), [argb(0, 0, 0, 0), argb(255, 9, 9, 9)]);
    // RGB tRNS, 16 bits: one colour clear.
    let rt = file(
        2,
        1,
        16,
        2,
        0,
        &[(b"tRNS", vec![0, 1, 0, 2, 0, 3])],
        &[0, 0, 1, 0, 2, 0, 3, 0, 1, 0, 2, 0, 4],
    );
    assert_eq!(pixels(&rt), [argb(0, 0, 0, 0), argb(255, 0, 0, 0)]);
}

#[test]
fn every_filter_by_hand() {
    // 3x5 RGB, each row with a different filter (0 to 4), made the long way.
    let (w, bpp) = (3usize, 3usize);
    let rows: [[u8; 9]; 5] = [
        [10, 20, 30, 40, 50, 60, 70, 80, 90],
        [15, 25, 35, 45, 55, 65, 75, 85, 95],
        [200, 100, 50, 10, 250, 125, 60, 30, 15],
        [1, 2, 3, 4, 5, 6, 7, 8, 9],
        [90, 80, 70, 60, 50, 40, 30, 20, 10],
    ];
    let mut data = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        data.push(r as u8);
        for i in 0..w * bpp {
            let left = if i >= bpp { row[i - bpp] } else { 0 };
            let up = if r > 0 { rows[r - 1][i] } else { 0 };
            let up_left = if r > 0 && i >= bpp { rows[r - 1][i - bpp] } else { 0 };
            let pred = match r {
                0 => 0,
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                _ => {
                    // The Paeth predictor, written out again here.
                    let (a, b, c) = (i32::from(left), i32::from(up), i32::from(up_left));
                    let p = a + b - c;
                    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                    (if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    }) as u8
                }
            };
            data.push(row[i].wrapping_sub(pred));
        }
    }
    let png = file(3, 5, 8, 2, 0, &[], &data);
    let want: Vec<u32> =
        rows.iter().flat_map(|r| r.chunks(3).map(|p| argb(255, p[0], p[1], p[2]))).collect();
    assert_eq!(pixels(&png), want);
}

#[test]
fn adam7_by_hand() {
    // A 3x3 picture has passes of 1x1 (pixel 0,0), none (x from 4), none (y from 4), then
    // pass 4 (x 2, y 0): 1x2 -> hmm: pass 4 covers columns 2 and rows 0 and 4: one pixel;
    // worked out below by position.
    let (w, h) = (3u32, 3u32);
    let mut want = vec![0u32; 9];
    let passes = [
        (0, 0, 8, 8),
        (4, 0, 8, 8),
        (0, 4, 4, 8),
        (2, 0, 4, 4),
        (0, 2, 2, 4),
        (1, 0, 2, 2),
        (0, 1, 1, 2),
    ];
    let mut data = Vec::new();
    let mut n = 0u8;
    for (x0, y0, dx, dy) in passes {
        let mut ys = Vec::new();
        let mut y = y0;
        while y < h {
            ys.push(y);
            y += dy;
        }
        let mut xs = Vec::new();
        let mut x = x0;
        while x < w {
            xs.push(x);
            x += dx;
        }
        if xs.is_empty() || ys.is_empty() {
            continue;
        }
        for &y in &ys {
            data.push(0);
            for &x in &xs {
                n += 1;
                data.push(n);
                want[(y * w + x) as usize] = argb(255, n, n, n);
            }
        }
    }
    let png = file(w, h, 8, 0, 1, &[], &data);
    assert_eq!(pixels(&png), want);
    // Nine pixels, each in a pass of its own order: all different, so none was misplaced.
    let mut sorted = want.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), 9);
}

#[test]
fn unknown_chunks() {
    let base = encode_rgba(&random_picture(4, 4, 0, &mut Rng(1)));
    let mut chunks = split(&base);
    // An unknown ancillary chunk (and one with the reserved bit set) is skipped, anywhere.
    chunks.insert(1, (*b"abCD", vec![1, 2, 3]));
    chunks.insert(2, (*b"zzzz", vec![]));
    let n = chunks.len();
    chunks.insert(n - 1, (*b"tEXt", b"k\0v".to_vec()));
    assert_eq!(decode(&join(&chunks), BIG).unwrap(), decode(&base, BIG).unwrap());
    // An unknown critical chunk is refused.
    let mut chunks = split(&base);
    chunks.insert(1, (*b"ABCD", vec![]));
    assert_eq!(decode(&join(&chunks), BIG), Err(PngError::UnknownCritical));
    // Data after IEND is ignored.
    let mut longer = base.clone();
    longer.extend_from_slice(b"trailing junk that is not a chunk");
    assert_eq!(decode(&longer, BIG).unwrap(), decode(&base, BIG).unwrap());
}

// ---- PngSuite ----------------------------------------------------------------------------

fn suite() -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(repo("tests/data/pngsuite"))
        .expect("tests/data/pngsuite")
        .filter_map(|e| {
            let e = e.ok()?;
            let name = e.file_name().to_string_lossy().to_string();
            name.ends_with(".png").then(|| (name, std::fs::read(e.path()).unwrap()))
        })
        .collect();
    v.sort();
    assert!(v.len() > 150, "the PngSuite's files are missing");
    v
}

#[test]
fn pngsuite_corrupt_files_are_refused_and_the_rest_read() {
    let all = suite();
    let paths: Vec<PathBuf> =
        all.iter().map(|(n, _)| repo("tests/data/pngsuite").join(n)).collect();
    let theirs = py_read_many(&paths);
    if theirs.is_none() {
        std::eprintln!("python3 not installed: the PngSuite was read but not cross-checked");
    }
    for (i, (name, data)) in all.iter().enumerate() {
        let ours = decode(data, BIG);
        if name.starts_with('x') {
            assert!(ours.is_err(), "{name} must be refused");
            assert!(info(data).is_err() || ours.is_err());
            if let Some(t) = &theirs {
                assert!(t[i].is_none(), "{name}: png.py must refuse it too");
            }
            continue;
        }
        let ours = ours.unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(info(data), Ok((ours.width(), ours.height())), "{name}");
        if let Some(t) = &theirs {
            let them = t[i].as_ref().unwrap_or_else(|| panic!("{name}: png.py refused it"));
            assert!(&ours == them, "{name}: differs from tools/png.py");
        }
    }
}

#[test]
fn pngsuite_twins_agree() {
    // Each basic format comes interlaced (`basi`) and not (`basn`): the same picture.
    let all = suite();
    let get = |n: &str| {
        let file = if n.ends_with(".png") { n.to_string() } else { format!("{n}.png") };
        all.iter().find(|(name, _)| *name == file).map(|(_, d)| decode(d, BIG).unwrap())
    };
    let mut pairs = 0;
    for (name, _) in &all {
        if let Some(rest) = name.strip_prefix("basn") {
            let twin = format!("basi{rest}");
            if let Some(i) = get(&twin) {
                assert_eq!(get(name).unwrap(), i, "{name} and {twin}");
                pairs += 1;
            }
        }
    }
    assert!(pairs >= 12, "{pairs}");
    // The same picture at every compression level.
    // (The `f` files, one for each filter type, are different pictures.)
    let first = get("z00n2c08").unwrap();
    for n in ["z03n2c08", "z06n2c08", "z09n2c08"] {
        assert!(get(n).unwrap() == first, "{n}");
    }
    // Transparency: tbrn2c08's background colour is see-through in some pixels.
    let t = get("tbrn2c08").unwrap();
    assert!(t.pixels().iter().any(|&p| p >> 24 == 0) && !t.is_opaque());
    assert!(get("basn2c08").unwrap().is_opaque());
    assert!(!get("basn6a08").unwrap().is_opaque());
}

// ---- tools/png.py makes pictures of every kind --------------------------------------------

#[test]
fn every_format_against_the_python_maker_and_reader() {
    let dir = scratch_dir("make");
    let mut specs: Vec<String> = Vec::new();
    for (colour, depths) in [
        (0u8, &[1u8, 2, 4, 8, 16][..]),
        (2, &[8, 16]),
        (3, &[1, 2, 4, 8]),
        (4, &[8, 16]),
        (6, &[8, 16]),
    ] {
        for &depth in depths {
            for interlace in 0..2 {
                for (i, &(w, h)) in
                    [(1u32, 1u32), (1, 9), (9, 1), (7, 5), (13, 9), (33, 17)].iter().enumerate()
                {
                    for trns in [false, true] {
                        if trns && (![0, 2, 3].contains(&colour) || i % 2 == 1) {
                            continue;
                        }
                        let seed = u64::from(colour) * 1000
                            + u64::from(depth) * 10
                            + i as u64
                            + interlace * 7;
                        let t = if trns { ",trns" } else { "" };
                        specs.push(format!("{colour},{depth},{interlace},{w},{h},{seed}{t}"));
                    }
                }
            }
        }
    }
    let mut args = vec!["make-many", dir.to_str().unwrap()];
    args.extend(specs.iter().map(String::as_str));
    let Some(made) = png_py(&args) else {
        std::eprintln!("python3 not installed: cross-check skipped");
        return;
    };
    let expected = many(&made.unwrap());
    assert_eq!(expected.len(), specs.len());
    assert!(specs.len() > 200, "{}", specs.len());
    let paths: Vec<PathBuf> = (0..specs.len()).map(|n| dir.join(format!("{n}.png"))).collect();
    let theirs = py_read_many(&paths).unwrap();
    for (n, spec) in specs.iter().enumerate() {
        let want = expected[n].as_ref().unwrap();
        let ours = decode(&std::fs::read(&paths[n]).unwrap(), BIG)
            .unwrap_or_else(|e| panic!("{spec}: {e}"));
        assert!(&ours == want, "{spec}");
        // And the reader written separately agrees with the maker.
        assert!(theirs[n].as_ref() == Some(want), "{spec} (png.py's own reader)");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bigger_python_made_pictures() {
    let dir = scratch_dir("big");
    let specs = [
        "2,8,1,200,150,5",
        "6,16,1,64,64,6",
        "3,4,1,129,77,7,trns",
        "0,2,0,250,3,8",
        "4,8,1,31,300,9",
    ];
    let mut args = vec!["make-many", dir.to_str().unwrap()];
    args.extend(specs);
    let Some(made) = png_py(&args) else { return };
    let expected = many(&made.unwrap());
    for (n, spec) in specs.iter().enumerate() {
        let bytes = std::fs::read(dir.join(format!("{n}.png"))).unwrap();
        assert!(decode(&bytes, BIG).unwrap() == *expected[n].as_ref().unwrap(), "{spec}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- Round trips -------------------------------------------------------------------------

#[test]
fn round_trips_on_random_pictures() {
    let mut rng = Rng(0xC0FFEE);
    let sizes = [
        (1, 1),
        (1, 2),
        (2, 1),
        (3, 3),
        (7, 5),
        (8, 8),
        (9, 9),
        (16, 4),
        (17, 33),
        (31, 2),
        (100, 3),
        (257, 11),
        (64, 64),
        (300, 200),
    ];
    for &(w, h) in &sizes {
        for kind in 0..4 {
            let p = random_picture(w, h, kind, &mut rng);
            for level in ALL_LEVELS {
                let rgba = encode(&p, Colour::Rgba, level);
                assert_eq!(decode(&rgba, BIG).unwrap(), p, "{w}x{h} kind {kind} {level:?}");
                let rgb = encode(&p, Colour::Rgb, level);
                let flat: Vec<u32> = p.pixels().iter().map(|&px| px | 0xFF00_0000).collect();
                assert_eq!(
                    decode(&rgb, BIG).unwrap().pixels(),
                    flat,
                    "{w}x{h} kind {kind} {level:?} rgb"
                );
            }
            assert_eq!(info(&encode_rgb(&p)), Ok((w, h)));
        }
    }
}

#[test]
fn python_reads_what_we_write() {
    let dir = scratch_dir("ours");
    let mut rng = Rng(99);
    let mut paths = Vec::new();
    let mut ours = Vec::new();
    for &(w, h) in &[(1, 1), (5, 3), (40, 30), (97, 61)] {
        for kind in [0, 1, 2, 3] {
            let p = random_picture(w, h, kind, &mut rng);
            for bytes in [encode_rgba(&p), encode_rgb(&p)] {
                let path = dir.join(format!("o{}.png", paths.len()));
                std::fs::write(&path, &bytes).unwrap();
                paths.push(path);
                ours.push(decode(&bytes, BIG).unwrap());
            }
        }
    }
    let Some(theirs) = py_read_many(&paths) else { return };
    for (i, (t, o)) in theirs.iter().zip(&ours).enumerate() {
        assert!(t.as_ref() == Some(o), "file {i}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_writer_chooses_filters_and_compresses() {
    // Rows that repeat the row above: filter 2 (Up) makes them all zero.
    let (w, h) = (64u32, 40u32);
    let px: Vec<u32> =
        (0..w * h).map(|i| argb(255, (i % w * 4) as u8, ((i % w) * 3) as u8, 77)).collect();
    let p = Picture::new(w, h, px).unwrap();
    let png = encode_rgb(&p);
    let idat: Vec<u8> =
        split(&png).into_iter().filter(|(k, _)| k == b"IDAT").flat_map(|(_, b)| b).collect();
    let raw = pbr_deflate::zlib_decompress(&idat, 1 << 20).unwrap();
    let stride = 64 * 3 + 1;
    assert_eq!(raw.len(), stride * 40);
    let filters: Vec<u8> = raw.chunks(stride).map(|r| r[0]).collect();
    assert!(filters.iter().all(|&f| f <= 4));
    assert!(filters[1..].iter().all(|&f| f == 2), "{filters:?}");
    assert!(raw[stride + 1..stride * 2].iter().all(|&b| b == 0));
    // A screen-like picture (flat colour, a few patches) is squeezed well.
    let screen = random_picture(640, 480, 1, &mut Rng(5));
    let packed = encode_rgb(&screen);
    assert!(packed.len() < 640 * 480 * 3 / 20, "{}", packed.len());
    // Better levels are no larger; the file starts and ends as PNG files do.
    let noisy = random_picture(120, 90, 2, &mut Rng(6));
    let sizes: Vec<usize> =
        ALL_LEVELS.iter().map(|&l| encode(&noisy, Colour::Rgba, l).len()).collect();
    // (Looking ahead for better matches can cost a byte or two on a small picture.)
    assert!(
        sizes[2] <= sizes[1] + 8 && sizes[3] <= sizes[2] + 8 && sizes[1] < sizes[0],
        "{sizes:?}"
    );
    assert_eq!(&packed[..8], &SIGNATURE);
    assert_eq!(
        &packed[packed.len() - 12..],
        &[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]
    );
}

#[test]
fn big_pictures_and_the_side_limit() {
    // As wide as allowed, and as high; then one more is refused by the header.
    let wide =
        Picture::new(16384, 1, (0..16384).map(|i| argb(255, i as u8, (i >> 8) as u8, 1)).collect())
            .unwrap();
    assert_eq!(decode(&encode_rgb(&wide), BIG).unwrap(), wide);
    let tall =
        Picture::new(1, 16384, (0..16384).map(|i| argb(255, i as u8, (i >> 8) as u8, 1)).collect())
            .unwrap();
    assert_eq!(decode(&encode_rgba(&tall), BIG).unwrap(), tall);
    assert!(Picture::new(16385, 1, vec![0; 16385]).is_none());
    assert!(Picture::new(0, 5, vec![]).is_none());
    assert!(Picture::new(2, 2, vec![0; 3]).is_none());
    for (w, h) in [(16385u32, 1u32), (1, 16385), (16384, 16384), (0x7FFF_FFFF, 1)] {
        let f = build(&[(b"IHDR", ihdr(w, h, 8, 2, 0)), (b"IDAT", vec![]), (b"IEND", vec![])]);
        assert_eq!(decode(&f, BIG), Err(PngError::TooBig), "{w}x{h}");
        assert_eq!(info(&f), Err(PngError::TooBig));
    }
    // 8000 x 8000 = 64 million pixels is allowed, but not with a 1 MiB budget: refused before
    // anything is set aside (the file is tiny, so reading it would otherwise ask for 300 MB).
    let f = build(&[
        (b"IHDR", ihdr(8000, 8000, 8, 6, 0)),
        (b"IDAT", zlib_compress(&[], Level::Fast)),
        (b"IEND", vec![]),
    ]);
    assert_eq!(decode(&f, 1 << 20), Err(PngError::OverBudget));
    assert!(matches!(decode(&f, BIG), Err(PngError::BadData(_))));
}

#[test]
fn the_budget_is_exact() {
    // One IDAT: the budget must cover the rows (with filter bytes) and the 4-byte pixels.
    let p = random_picture(20, 10, 0, &mut Rng(3));
    let png = encode_rgba(&p);
    let need = (20 * 4 + 1) * 10 + 20 * 10 * 4;
    assert!(decode(&png, need).is_ok());
    assert_eq!(decode(&png, need - 1), Err(PngError::OverBudget));
    assert_eq!(decode(&png, 0), Err(PngError::OverBudget));
}

// ---- Damaged files -----------------------------------------------------------------------

fn sample_png() -> Vec<u8> {
    encode_rgba(&random_picture(9, 7, 0, &mut Rng(8)))
}

#[test]
fn headers_that_lie() {
    let good = sample_png();
    assert!(decode(&good, BIG).is_ok());
    assert_eq!(decode(&[], BIG), Err(PngError::NotAPng));
    assert_eq!(decode(&good[..7], BIG), Err(PngError::NotAPng));
    for i in 0..8 {
        let mut bad = good.clone();
        bad[i] ^= 1;
        assert_eq!(decode(&bad, BIG), Err(PngError::NotAPng), "signature byte {i}");
    }
    // Each IHDR field wrong, the file otherwise fine (CRCs worked out again).
    let with_header = |h: Vec<u8>| {
        let mut c = split(&good);
        c[0].1 = h;
        join(&c)
    };
    let hdr = |w, h, d, c, comp, f, i| {
        let mut b = Vec::new();
        b.extend_from_slice(&(w as u32).to_be_bytes());
        b.extend_from_slice(&(h as u32).to_be_bytes());
        b.extend_from_slice(&[d, c, comp, f, i]);
        b
    };
    for (what, h) in [
        ("zero width", hdr(0, 7, 8, 6, 0, 0, 0)),
        ("zero height", hdr(9, 0, 8, 6, 0, 0, 0)),
        ("depth 0", hdr(9, 7, 0, 6, 0, 0, 0)),
        ("depth 3", hdr(9, 7, 3, 0, 0, 0, 0)),
        ("depth 32", hdr(9, 7, 32, 6, 0, 0, 0)),
        ("colour 1", hdr(9, 7, 8, 1, 0, 0, 0)),
        ("colour 5", hdr(9, 7, 8, 5, 0, 0, 0)),
        ("colour 7", hdr(9, 7, 8, 7, 0, 0, 0)),
        ("palette 16", hdr(9, 7, 16, 3, 0, 0, 0)),
        ("rgb 4", hdr(9, 7, 4, 2, 0, 0, 0)),
        ("alpha 1", hdr(9, 7, 1, 6, 0, 0, 0)),
        ("grey-alpha 2", hdr(9, 7, 2, 4, 0, 0, 0)),
        ("compression 1", hdr(9, 7, 8, 6, 1, 0, 0)),
        ("filter 1", hdr(9, 7, 8, 6, 0, 1, 0)),
        ("interlace 2", hdr(9, 7, 8, 6, 0, 0, 2)),
        ("short", hdr(9, 7, 8, 6, 0, 0, 0)[..12].to_vec()),
        ("long", [hdr(9, 7, 8, 6, 0, 0, 0), vec![0]].concat()),
    ] {
        assert_eq!(decode(&with_header(h), BIG), Err(PngError::BadHeader), "{what}");
    }
    // A header that is fine but doesn't match the data: the data is the wrong size.
    assert!(matches!(
        decode(&with_header(hdr(9, 8, 8, 6, 0, 0, 0)), BIG),
        Err(PngError::BadData(_))
    ));
    assert!(matches!(
        decode(&with_header(hdr(9, 7, 8, 2, 0, 0, 0)), BIG),
        Err(PngError::BadData(_))
    ));
    assert!(matches!(
        decode(&with_header(hdr(9, 7, 8, 6, 0, 0, 1)), BIG),
        Err(PngError::BadData(_))
    ));
}

#[test]
fn damaged_chunks() {
    let good = sample_png();
    let chunks = split(&good);
    // Every byte of every chunk (length, type, body, CRC) flipped: always refused.
    for at in 8..good.len() {
        let mut bad = good.clone();
        bad[at] ^= 0x10;
        assert!(decode(&bad, BIG).is_err(), "byte {at} flipped");
    }
    // A bad CRC is named as one, for each chunk.
    let mut pos = 8;
    for (_, body) in &chunks {
        let mut bad = good.clone();
        bad[pos + 8 + body.len()] ^= 1;
        assert_eq!(decode(&bad, BIG), Err(PngError::BadChecksum));
        pos += 12 + body.len();
    }
    // Every cut: refused. (Cutting at IEND's end is the whole file.)
    for cut in 0..good.len() {
        assert!(decode(&good[..cut], BIG).is_err(), "cut at {cut}");
    }
    // A chunk longer than the file, one longer than a chunk may be, odd chunk names.
    let mut bad = good.clone();
    bad[8..12].copy_from_slice(&0x0010_0000u32.to_be_bytes());
    assert_eq!(decode(&bad, BIG), Err(PngError::Truncated));
    bad[8..12].copy_from_slice(&0x8000_0000u32.to_be_bytes());
    assert_eq!(decode(&bad, BIG), Err(PngError::BadChunk));
    for name in [*b"I1DR", *b"ID T", *b"\0\0\0\0", *b"IH\xC4R"] {
        let mut c = split(&good);
        c[1].0 = name;
        assert_eq!(decode(&join(&c), BIG), Err(PngError::BadChunk), "{name:?}");
    }
}

#[test]
fn chunks_out_of_order() {
    let base = file(2, 2, 8, 3, 0, &[(b"PLTE", vec![1, 2, 3, 4, 5, 6])], &[0, 0, 1, 0, 1, 0]);
    assert!(decode(&base, BIG).is_ok());
    let chunks = split(&base); // IHDR PLTE IDAT IEND
    let try_order =
        |order: &[usize]| join(&order.iter().map(|&i| chunks[i].clone()).collect::<Vec<_>>());
    assert_eq!(decode(&try_order(&[1, 0, 2, 3]), BIG), Err(PngError::Misplaced)); // PLTE first
    assert_eq!(decode(&try_order(&[0, 2, 1, 3]), BIG), Err(PngError::Misplaced)); // PLTE after IDAT
    assert_eq!(decode(&try_order(&[0, 1, 1, 2, 3]), BIG), Err(PngError::Misplaced)); // two PLTE
    assert_eq!(decode(&try_order(&[0, 0, 1, 2, 3]), BIG), Err(PngError::Misplaced)); // two IHDR
    assert_eq!(decode(&try_order(&[0, 1, 3]), BIG), Err(PngError::MissingData));
    assert_eq!(decode(&try_order(&[0, 2, 3]), BIG), Err(PngError::MissingPalette));
    assert_eq!(decode(&try_order(&[0, 1, 2]), BIG), Err(PngError::Truncated)); // no IEND
    assert_eq!(decode(&try_order(&[0, 1]), BIG), Err(PngError::Truncated));
    assert_eq!(decode(&try_order(&[3]), BIG), Err(PngError::Misplaced));
    // IDAT in two pieces with another chunk between.
    let data = chunks[2].1.clone();
    let (a, b) = data.split_at(data.len() / 2);
    let mut parts = vec![chunks[0].clone(), chunks[1].clone(), (*b"IDAT", a.to_vec())];
    assert_eq!(
        decode(
            &join(&[parts.clone(), vec![(*b"IDAT", b.to_vec()), chunks[3].clone()]].concat()),
            BIG
        )
        .unwrap()
        .width(),
        2
    );
    parts.push((*b"tEXt", b"a\0b".to_vec()));
    parts.push((*b"IDAT", b.to_vec()));
    parts.push(chunks[3].clone());
    assert_eq!(decode(&join(&parts), BIG), Err(PngError::Misplaced));
    // A palette in a picture that has none; a colour palette entry count over 2^depth.
    let grey = file(2, 2, 8, 0, 0, &[(b"PLTE", vec![1, 2, 3])], &[0, 0, 1, 0, 1, 0]);
    assert_eq!(decode(&grey, BIG), Err(PngError::BadPalette));
    for plte in [vec![], vec![1, 2], vec![0; 12], vec![0; 3 * 257]] {
        let f = file(2, 2, 1, 3, 0, &[(b"PLTE", plte)], &[0, 0, 0, 0]);
        assert_eq!(decode(&f, BIG), Err(PngError::BadPalette));
    }
    // The same palette in a truecolour picture is only a suggestion: ignored.
    let rgb = file(1, 1, 8, 2, 0, &[(b"PLTE", vec![1, 2, 3])], &[0, 9, 8, 7]);
    assert_eq!(pixels(&rgb), [argb(255, 9, 8, 7)]);
}

#[test]
fn transparency_errors() {
    let data = [0, 0, 0, 0, 0, 0, 0, 0, 0];
    let t = |colour: u8, depth, trns: Vec<u8>, extra: Vec<(&'static [u8; 4], Vec<u8>)>| {
        let mut e = extra;
        e.push((b"tRNS", trns));
        // One pixel: a filter byte and the pixel's bytes (the 16-bit ones are all zero too).
        let len = 1 + match colour {
            0 | 3 => 1,
            2 => 3,
            4 => 2,
            _ => 4,
        } * usize::from(depth / 8).max(1);
        decode(&file(1, 1, depth, colour, 0, &e, &data[..len]), BIG)
    };
    let plte = || vec![(b"PLTE", vec![1, 2, 3, 4, 5, 6])];
    assert_eq!(t(0, 8, vec![0], vec![]).unwrap_err(), PngError::BadTransparency);
    assert_eq!(t(0, 8, vec![0, 0, 0], vec![]).unwrap_err(), PngError::BadTransparency);
    assert!(t(0, 8, vec![0, 0], vec![]).is_ok());
    assert_eq!(t(2, 8, vec![0, 0], vec![]).unwrap_err(), PngError::BadTransparency);
    assert_eq!(t(4, 8, vec![0, 0], vec![]).unwrap_err(), PngError::BadTransparency);
    assert_eq!(t(6, 8, vec![0, 0], vec![]).unwrap_err(), PngError::BadTransparency);
    // Palette: no more entries than the palette, and only after it.
    assert!(t(3, 8, vec![1, 2], plte()).is_ok());
    assert_eq!(t(3, 8, vec![1, 2, 3], plte()).unwrap_err(), PngError::BadTransparency);
    assert_eq!(t(3, 8, vec![1], vec![]).unwrap_err(), PngError::Misplaced);
    let both = vec![(b"tRNS", vec![1]), (b"PLTE", vec![1, 2, 3])];
    assert_eq!(decode(&file(1, 1, 8, 3, 0, &both, &data[..2]), BIG), Err(PngError::Misplaced));
    // Two tRNS chunks; one after the pixels.
    let twice = vec![(b"tRNS", vec![0, 0]), (b"tRNS", vec![0, 0])];
    assert_eq!(decode(&file(1, 1, 8, 0, 0, &twice, &data[..2]), BIG), Err(PngError::Misplaced));
    let mut c = split(&file(1, 1, 8, 0, 0, &[(b"tRNS", vec![0, 0])], &data[..2]));
    c.swap(1, 2);
    assert_eq!(decode(&join(&c), BIG), Err(PngError::Misplaced));
}

#[test]
fn bad_pixel_data() {
    // Too little data, too much, filter type 5, an index past the palette, damaged squeezing.
    let rows = [0u8, 1, 2, 3, 4, 5, 6, 0, 7, 8, 9, 10, 11, 12];
    assert!(decode(&file(2, 2, 8, 2, 0, &[], &rows), BIG).is_ok());
    assert!(matches!(
        decode(&file(2, 2, 8, 2, 0, &[], &rows[..13]), BIG),
        Err(PngError::BadData(_))
    ));
    let mut more = rows.to_vec();
    more.push(0);
    assert!(matches!(decode(&file(2, 2, 8, 2, 0, &[], &more), BIG), Err(PngError::BadData(_))));
    let mut f5 = rows.to_vec();
    f5[7] = 5;
    assert_eq!(decode(&file(2, 2, 8, 2, 0, &[], &f5), BIG), Err(PngError::BadFilter));
    f5[7] = 255;
    assert_eq!(decode(&file(2, 2, 8, 2, 0, &[], &f5), BIG), Err(PngError::BadFilter));
    let pal = [(b"PLTE", vec![1, 2, 3, 4, 5, 6])];
    assert_eq!(decode(&file(2, 1, 8, 3, 0, &pal, &[0, 0, 2]), BIG), Err(PngError::BadPaletteIndex));
    assert_eq!(decode(&file(2, 1, 8, 3, 0, &pal, &[0, 0, 1]), BIG).unwrap().width(), 2);
    // A palette picture of 2 bits whose palette has 3 entries: index 3 is out.
    let pal3 = [(b"PLTE", vec![1, 2, 3, 4, 5, 6, 7, 8, 9])];
    assert_eq!(
        decode(&file(1, 1, 2, 3, 0, &pal3, &[0, 0b1100_0000]), BIG),
        Err(PngError::BadPaletteIndex)
    );
    // Squeezed data that isn't zlib, or whose checksum is wrong, or that stops early.
    let mut c = split(&file(2, 2, 8, 2, 0, &[], &rows));
    c[1].1 = vec![1, 2, 3, 4, 5];
    assert!(matches!(decode(&join(&c), BIG), Err(PngError::BadData(_))));
    let mut c = split(&file(2, 2, 8, 2, 0, &[], &rows));
    let n = c[1].1.len();
    c[1].1[n - 1] ^= 1;
    assert!(matches!(decode(&join(&c), BIG), Err(PngError::BadData(_))));
    let mut c = split(&file(2, 2, 8, 2, 0, &[], &rows));
    c[1].1.truncate(n - 3);
    assert!(matches!(decode(&join(&c), BIG), Err(PngError::BadData(_))));
    // A bomb: a few bytes that expand to far more than the header allows.
    let bomb = zlib_compress(&vec![0u8; 50 << 20], Level::Fast);
    let f = build(&[(b"IHDR", ihdr(10, 10, 8, 2, 0)), (b"IDAT", bomb), (b"IEND", vec![])]);
    assert_eq!(decode(&f, BIG), Err(PngError::BadData(pbr_deflate::InflateError::TooBig)));
}

#[test]
fn damaged_files_never_panic() {
    // Valid files of every kind, with bytes changed inside the chunks and the CRCs made right
    // again, so the damage gets past the checksums to the code behind them.
    let mut seeds: Vec<Vec<u8>> = Vec::new();
    let mut rng = Rng(4242);
    seeds.push(encode_rgba(&random_picture(13, 9, 3, &mut rng)));
    seeds.push(encode_rgb(&random_picture(40, 3, 2, &mut rng)));
    for (_, d) in suite().into_iter().filter(|(n, d)| !n.starts_with('x') && d.len() < 3000) {
        seeds.push(d);
    }
    for seed in &seeds {
        let chunks = split(seed);
        for _ in 0..300 {
            let mut c = chunks.clone();
            for _ in 0..1 + rng.below(3) {
                let k = rng.below(c.len());
                if c[k].1.is_empty() {
                    continue;
                }
                let at = rng.below(c[k].1.len());
                c[k].1[at] = rng.next() as u8;
            }
            let bytes = join(&c);
            // Small budget: a damaged header can claim a lot.
            let _ = decode(&bytes, 1 << 22);
            let _ = info(&bytes);
        }
    }
    // Wholly random bytes after a good signature.
    for _ in 0..2000 {
        let mut bytes = SIGNATURE.to_vec();
        for _ in 0..rng.below(100) {
            bytes.push(rng.next() as u8);
        }
        let _ = decode(&bytes, 1 << 20);
    }
}
