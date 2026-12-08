// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The JPEG decoder on the host.
//!
//! What is compared, exactly: for the wallpaper photo and every picture in `tests/data/jpeg/`
//! (made by `make.py` with `cjpeg`), at the full size and at 1/2, 1/4 and 1/8, the decoder's
//! RGB bytes against the bytes `djpeg -dct int -scale 1/N` writes (libjpeg-turbo's defaults:
//! "fancy" upsampling, block smoothing which acts only on pictures with missing scans). They
//! must be **identical**. Two ways: against sums recorded in `expected.txt` (always), and,
//! when `djpeg` is installed, against `djpeg` itself, which also reports the largest
//! difference per sample (`skipped: no djpeg` otherwise). Then EXIF orientation, damaged and
//! hostile files, and the limits.

use super::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const ALL: [Scale; 4] = [Scale::Full, Scale::Half, Scale::Quarter, Scale::Eighth];
const BUDGET: u64 = 1 << 30;

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/jpeg")
}

fn photo_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../art/wallpapers/table-mountain-from-bloubergstrand.jpg")
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (!(crc & 1)).wrapping_add(1));
        }
    }
    !crc
}

fn rgb_of(p: &Picture) -> Vec<u8> {
    p.rgba().chunks(4).flat_map(|px| [px[0], px[1], px[2]]).collect()
}

/// Every test picture's name (without `.jpg`), in order.
fn names() -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(data_dir())
        .unwrap()
        .filter_map(|e| {
            let n = e.unwrap().file_name().into_string().unwrap();
            n.strip_suffix(".jpg").map(String::from)
        })
        .collect();
    v.sort();
    v
}

fn load(name: &str) -> Vec<u8> {
    fs::read(data_dir().join(format!("{name}.jpg"))).unwrap()
}

fn have_djpeg() -> bool {
    Command::new("djpeg").arg("-version").output().is_ok()
}

/// What `djpeg -dct int -scale 1/n` makes of `bytes`: (width, height, RGB bytes), or `None`
/// if it refuses the file.
fn djpeg(bytes: &[u8], n: usize, tag: &str) -> Option<(usize, usize, Vec<u8>)> {
    let tmp = std::env::temp_dir().join(format!("pbr-jpeg-{}-{tag}.jpg", std::process::id()));
    fs::write(&tmp, bytes).unwrap();
    let out = Command::new("djpeg")
        .args(["-dct", "int", "-scale", &format!("1/{n}"), "-ppm"])
        .arg(&tmp)
        .output()
        .unwrap();
    let _ = fs::remove_file(&tmp);
    if !out.status.success() {
        return None;
    }
    let d = out.stdout;
    // "P6\nW H\n255\n" (or P5 for grey).
    let mut fields = Vec::new();
    let mut at = 0;
    while fields.len() < 4 {
        while d[at].is_ascii_whitespace() {
            at += 1;
        }
        let s = at;
        while !d[at].is_ascii_whitespace() {
            at += 1;
        }
        fields.push(String::from_utf8(d[s..at].to_vec()).unwrap());
    }
    at += 1;
    let (w, h): (usize, usize) = (fields[1].parse().unwrap(), fields[2].parse().unwrap());
    let px = &d[at..];
    let rgb =
        if fields[0] == "P5" { px.iter().flat_map(|&v| [v, v, v]).collect() } else { px.to_vec() };
    assert_eq!(rgb.len(), w * h * 3);
    Some((w, h, rgb))
}

/// A row of `expected.txt`: name, scale denominator, and (width, height, crc) unless refused.
type Row = (String, usize, Option<(u32, u32, u32)>);

fn expected() -> Vec<Row> {
    let text = fs::read_to_string(data_dir().join("expected.txt")).unwrap();
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split(' ').collect();
            let scale: usize = f[1].parse().unwrap();
            if f[2] == "refused" {
                (f[0].to_string(), scale, None)
            } else {
                let w = f[2].parse().unwrap();
                let h = f[3].parse().unwrap();
                (f[0].to_string(), scale, Some((w, h, u32::from_str_radix(f[4], 16).unwrap())))
            }
        })
        .collect()
}

fn scale_of(n: usize) -> Scale {
    ALL.into_iter().find(|s| s.denominator() == n).unwrap()
}

fn bytes_of(name: &str) -> Vec<u8> {
    if name == "PHOTO" { fs::read(photo_path()).unwrap() } else { load(name) }
}

#[test]
fn every_picture_matches_the_recorded_djpeg_sums() {
    let rows = expected();
    assert!(rows.len() > 150, "expected.txt is missing rows");
    for (name, n, want) in rows {
        let bytes = bytes_of(&name);
        let got = decode(&bytes, Options::new(scale_of(n), BUDGET));
        match want {
            None => {
                // djpeg refuses these (sampling that is not a whole-number ratio, which
                // only this decoder reads); either answer is fine here, a panic is not.
                let _ = got;
            }
            Some((w, h, crc)) => {
                let p = got.unwrap_or_else(|e| panic!("{name} 1/{n}: {e}"));
                assert_eq!((p.width(), p.height()), (w, h), "{name} 1/{n}: size");
                assert_eq!(crc32(&rgb_of(&p)), crc, "{name} 1/{n}: pixels differ from djpeg's");
            }
        }
    }
}

#[test]
fn every_picture_matches_djpeg_itself() {
    if !have_djpeg() {
        println!("skipped: no djpeg");
        return;
    }
    let mut names = names();
    names.push("PHOTO".to_string());
    let mut worst = [0u8; 4];
    for name in names {
        let bytes = bytes_of(&name);
        for (si, &s) in ALL.iter().enumerate() {
            let Some((w, h, want)) = djpeg(&bytes, s.denominator(), &name.replace('/', "_")) else {
                continue;
            };
            let p = decode(&bytes, Options::new(s, BUDGET))
                .unwrap_or_else(|e| panic!("{name} 1/{}: {e}", s.denominator()));
            assert_eq!((p.width() as usize, p.height() as usize), (w, h), "{name}: size");
            let got = rgb_of(&p);
            let diff = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
            worst[si] = worst[si].max(diff);
            assert_eq!(diff, 0, "{name} 1/{}: largest difference from djpeg", s.denominator());
        }
    }
    println!("largest difference from djpeg per sample, full/half/quarter/eighth: {worst:?}");
}

#[test]
fn the_photo_decodes_and_times() {
    let bytes = fs::read(photo_path()).unwrap();
    let i = info(&bytes).unwrap();
    assert_eq!((i.width, i.height, i.components), (4000, 2252, 3));
    for s in [Scale::Full, Scale::Half] {
        let t = std::time::Instant::now();
        let p = decode(&bytes, Options::new(s, BUDGET)).unwrap();
        println!("photo at 1/{}: {:?}, {}x{}", s.denominator(), t.elapsed(), p.width(), p.height());
        assert_eq!((p.width(), p.height()), i.output_size(s));
    }
}

/// A small baseline picture and its decode, for the tests that change the file.
fn small() -> (Vec<u8>, Picture) {
    let b = load("s420");
    let p = decode(&b, Options::new(Scale::Full, BUDGET)).unwrap();
    (b, p)
}

/// The file with an EXIF segment holding `orientation` (little- or big-endian) after SOI.
fn with_exif(jpeg: &[u8], orientation: u16, big: bool) -> Vec<u8> {
    let mut t = Vec::new();
    t.extend_from_slice(b"Exif\0\0");
    let e16 = |v: u16| if big { v.to_be_bytes() } else { v.to_le_bytes() };
    let e32 = |v: u32| if big { v.to_be_bytes() } else { v.to_le_bytes() };
    t.extend_from_slice(if big { b"MM\0*" } else { b"II*\0" });
    t.extend_from_slice(&e32(8));
    t.extend_from_slice(&e16(1));
    t.extend_from_slice(&e16(0x0112));
    t.extend_from_slice(&e16(3));
    t.extend_from_slice(&e32(1));
    t.extend_from_slice(&e16(orientation));
    t.extend_from_slice(&[0, 0]);
    t.extend_from_slice(&e32(0));
    segment_after_soi(jpeg, 0xE1, &t)
}

fn segment_after_soi(jpeg: &[u8], marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = jpeg[..2].to_vec();
    v.extend_from_slice(&[0xFF, marker]);
    v.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    v.extend_from_slice(payload);
    v.extend_from_slice(&jpeg[2..]);
    v
}

/// The picture turned as EXIF value `o` says, written the other way round from the
/// decoder's: for each output pixel, which source pixel it is.
fn turned(p: &Picture, o: u8) -> (u32, u32, Vec<u8>) {
    let (w, h) = (p.width() as usize, p.height() as usize);
    let (ow, oh) = if o >= 5 { (h, w) } else { (w, h) };
    let mut out = vec![0u8; ow * oh * 4];
    for y in 0..oh {
        for x in 0..ow {
            let (sx, sy) = match o {
                1 => (x, y),
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            out[(y * ow + x) * 4..][..4].copy_from_slice(&p.rgba()[(sy * w + sx) * 4..][..4]);
        }
    }
    (ow as u32, oh as u32, out)
}

#[test]
fn exif_orientation_turns_the_picture() {
    let (b, plain) = small();
    assert_eq!(info(&b).unwrap().orientation, 1);
    for o in 1..=8u16 {
        for big in [false, true] {
            let f = with_exif(&b, o, big);
            let i = info(&f).unwrap();
            assert_eq!(i.orientation, o as u8);
            for s in ALL {
                let p = decode(&f, Options::new(s, BUDGET)).unwrap();
                assert_eq!((p.width(), p.height()), i.output_size(s));
                if s == Scale::Full {
                    let (w, h, px) = turned(&plain, o as u8);
                    assert_eq!((p.width(), p.height()), (w, h));
                    assert_eq!(p.rgba(), &px[..], "orientation {o}");
                }
            }
        }
    }
}

#[test]
fn bad_exif_is_ignored() {
    let (b, plain) = small();
    let good = {
        let f = with_exif(&b, 6, false);
        f[4 + 2..4 + 2 + 6 + 8 + 2 + 12 + 4 + 2].to_vec() // the payload up to its end
    };
    let mut cases: Vec<Vec<u8>> = vec![
        b"Exif\0\0".to_vec(),
        b"Exif\0\0II*\0".to_vec(),
        b"Exif\0\0II*\0\xFF\xFF\xFF\xFF".to_vec(),
        b"Exif\0\0MM\0*\0\0\0\x08\xFF\xFF".to_vec(),
        b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x09\0\0\0\0\0\0".to_vec(),
        b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x04\0\x01\0\0\0\x06\0\0\0\0\0\0".to_vec(),
        b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x02\0\0\0\x06\0\0\0\0\0\0".to_vec(),
        b"Exif\0\0QQ*\0\x08\0\0\0".to_vec(),
        b"NotExif".to_vec(),
        Vec::new(),
    ];
    // Every cut before the value itself (byte 26) is complete.
    for cut in 0..26 {
        cases.push(good[..cut].to_vec());
    }
    for payload in cases {
        let f = segment_after_soi(&b, 0xE1, &payload);
        let p = decode(&f, Options::new(Scale::Full, BUDGET)).unwrap();
        assert_eq!(p, plain, "payload {payload:?}");
    }
}

#[test]
fn scaled_sizes_round_up() {
    for name in ["size-1x1", "size-7x9", "size-17x33", "size-3x100"] {
        let b = load(name);
        let i = info(&b).unwrap();
        for s in ALL {
            let d = s.denominator() as u32;
            let p = decode(&b, Options::new(s, BUDGET)).unwrap();
            assert_eq!((p.width(), p.height()), (i.width.div_ceil(d), i.height.div_ceil(d)));
        }
    }
}

/// A frame header (SOF) with the given kind of marker, precision, size and components.
fn sof(marker: u8, precision: u8, w: u16, h: u16, comps: &[(u8, u8, u8)]) -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8, 0xFF, marker];
    v.extend_from_slice(&((8 + 3 * comps.len()) as u16).to_be_bytes());
    v.push(precision);
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&w.to_be_bytes());
    v.push(comps.len() as u8);
    for &(id, hv, tq) in comps {
        v.extend_from_slice(&[id, hv, tq]);
    }
    v
}

fn refused(bytes: &[u8]) -> Error {
    decode(bytes, Options::new(Scale::Full, BUDGET)).unwrap_err()
}

#[test]
fn kinds_it_does_not_read_are_refused_clearly() {
    let one = [(1, 0x11, 0)];
    let three = [(1, 0x22, 0), (2, 0x11, 1), (3, 0x11, 1)];
    let four = [(1, 0x11, 0), (2, 0x11, 0), (3, 0x11, 0), (4, 0x11, 0)];
    let unsupported = |bytes: Vec<u8>, text: &str| match refused(&bytes) {
        Error::Unsupported(t) => assert!(t.contains(text), "{t}"),
        e => panic!("{e:?}"),
    };
    unsupported(sof(0xC9, 8, 10, 10, &three), "arithmetic");
    unsupported(sof(0xCA, 8, 10, 10, &three), "arithmetic");
    unsupported(sof(0xCB, 8, 10, 10, &one), "arithmetic");
    unsupported(sof(0xC3, 8, 10, 10, &one), "lossless");
    unsupported(sof(0xC5, 8, 10, 10, &one), "hierarchical");
    unsupported(sof(0xC2, 12, 10, 10, &three), "12-bit");
    unsupported(sof(0xC0, 16, 10, 10, &three), "not 8 bits");
    unsupported(sof(0xC0, 8, 10, 10, &four), "CMYK");
    unsupported(sof(0xC0, 8, 10, 10, &[(1, 0x11, 0), (2, 0x11, 0)]), "grey or colour");
    // An arithmetic-coding table marker alone.
    let mut dac = vec![0xFF, 0xD8, 0xFF, 0xCC, 0, 4, 0, 0];
    dac.extend_from_slice(&[0xFF, 0xD9]);
    unsupported(dac, "arithmetic");
    // A real file turned into an arithmetic one.
    let mut b = load("s420");
    let at = b.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    b[at + 1] = 0xC9;
    unsupported(b, "arithmetic");
}

#[test]
fn bad_headers_and_limits() {
    let three = [(1, 0x22, 0), (2, 0x11, 1), (3, 0x11, 1)];
    assert_eq!(refused(b""), Error::NotAJpeg);
    assert_eq!(refused(b"\xFF"), Error::NotAJpeg);
    assert_eq!(refused(b"GIF89a"), Error::NotAJpeg);
    assert_eq!(refused(&[0xFF, 0xD8]), Error::CutShort);
    assert_eq!(refused(&[0xFF, 0xD8, 0xFF, 0xD9]), Error::Corrupt("the picture has no data"));
    assert_eq!(refused(&sof(0xC0, 8, 0, 10, &three)), Error::Corrupt("the picture has no size"));
    assert_eq!(refused(&sof(0xC0, 8, 10, 0, &three)), Error::Corrupt("the picture has no size"));
    assert_eq!(refused(&sof(0xC0, 8, 65535, 65535, &three)), Error::TooBig);
    assert_eq!(refused(&sof(0xC2, 8, 16385, 1, &three)), Error::TooBig);
    assert_eq!(refused(&sof(0xC0, 8, 16384, 16384, &three)), Error::TooBig);
    // 8192 x 8192 is exactly 64 Mi pixels: allowed, but not within a small budget.
    let e = decode(&sof(0xC0, 8, 8192, 8192, &three), Options::new(Scale::Full, 1 << 20));
    assert!(matches!(e, Err(Error::OverBudget { .. })), "{e:?}");
    // Bad sampling and table numbers, duplicate ids.
    assert!(matches!(refused(&sof(0xC0, 8, 10, 10, &[(1, 0x51, 0)])), Error::Corrupt(_)));
    assert!(matches!(refused(&sof(0xC0, 8, 10, 10, &[(1, 0x11, 4)])), Error::Corrupt(_)));
    assert!(matches!(refused(&sof(0xC0, 8, 10, 10, &[(1, 0x00, 0)])), Error::Corrupt(_)));
    assert!(matches!(
        refused(&sof(0xC0, 8, 10, 10, &[(1, 0x11, 0), (1, 0x11, 0), (3, 0x11, 0)])),
        Error::Corrupt(_)
    ));
    // The header's length lies.
    let mut b = load("s420");
    let at = b.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    b[at + 3] = 200;
    assert!(decode(&b, Options::new(Scale::Full, BUDGET)).is_err());
    b[at + 2] = 0xFF;
    assert!(decode(&b, Options::new(Scale::Full, BUDGET)).is_err());
    // A second frame header.
    let b = load("s420");
    let at = b.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    let mut dup = b[..at + 19].to_vec();
    dup.extend_from_slice(&b[at..at + 19]);
    dup.extend_from_slice(&b[at + 19..]);
    assert!(matches!(refused(&dup), Error::Corrupt(_)));
}

#[test]
fn bad_tables_are_refused() {
    // Find the first DHT and change its counts so the code space is oversubscribed.
    let b = load("s444");
    let at = b.windows(2).position(|w| w == [0xFF, 0xC4]).unwrap();
    let mut over = b.clone();
    over[at + 5] = 200; // 200 codes of length 1
    assert!(decode(&over, Options::new(Scale::Full, BUDGET)).is_err());
    let mut wrong_total = b.clone();
    wrong_total[at + 5] += 1;
    assert!(decode(&wrong_total, Options::new(Scale::Full, BUDGET)).is_err());
    // A table number out of range, a missing table, a missing quantisation table.
    let mut num = b.clone();
    num[at + 4] = 0x07;
    assert!(decode(&num, Options::new(Scale::Full, BUDGET)).is_err());
    let mut noq = b.clone();
    let q = noq.windows(2).position(|w| w == [0xFF, 0xDB]).unwrap();
    noq[q + 1] = 0xFE; // no longer a DQT
    assert!(decode(&noq, Options::new(Scale::Full, BUDGET)).is_err());
    let mut noh = b.clone();
    noh[at + 1] = 0xFE;
    assert!(decode(&noh, Options::new(Scale::Full, BUDGET)).is_err());
    // A scan that names a component the frame doesn't have.
    let mut sos = b.clone();
    let s = sos.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    sos[s + 5] = 9;
    assert!(decode(&sos, Options::new(Scale::Full, BUDGET)).is_err());
}

#[test]
fn every_cut_short_file_is_refused_or_decoded_without_a_panic() {
    for name in ["s420", "progressive-420", "restart-1row-420", "grey", "size-8x8"] {
        let b = load(name);
        for cut in 0..b.len() {
            let r = decode(&b[..cut], Options::new(Scale::Full, BUDGET));
            let _ = info(&b[..cut]);
            // A baseline file cut anywhere before its last two bytes (the end marker) is
            // refused. A progressive one cut exactly between scans is a complete, coarser
            // picture, and is allowed (a cut inside a scan is refused).
            if cut + 2 < b.len() && !name.starts_with("progressive") {
                assert!(r.is_err(), "{name} cut at {cut}");
            }
        }
        // Without just its end marker it is still the whole picture.
        assert!(decode(&b[..b.len() - 2], Options::new(Scale::Full, BUDGET)).is_ok());
    }
}

/// A deterministic stream of numbers.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

#[test]
fn thousands_of_damaged_files_never_panic() {
    let mut rng = Lcg(7);
    let mut accepted = 0;
    for name in names() {
        let b = load(&name);
        for _ in 0..150 {
            let mut f = b.clone();
            for _ in 0..1 + rng.next() % 4 {
                let at = (rng.next() as usize) % f.len();
                match rng.next() % 3 {
                    0 => f[at] = rng.next() as u8,
                    1 => f[at] ^= 1 << (rng.next() % 8),
                    _ => {
                        f.remove(at);
                    }
                }
            }
            let _ = info(&f);
            for s in ALL {
                if let Ok(p) = decode(&f, Options::new(s, 64 << 20)) {
                    accepted += 1;
                    assert_eq!(p.rgba().len(), p.width() as usize * p.height() as usize * 4);
                }
            }
        }
    }
    println!("{accepted} damaged files still decoded");
}

#[test]
fn restart_markers_must_be_right() {
    let b = load("restart-1row-420");
    let rst: Vec<usize> = b
        .windows(2)
        .enumerate()
        .filter(|(_, w)| w[0] == 0xFF && w[1] == 0xD0)
        .map(|(i, _)| i)
        .collect();
    assert!(!rst.is_empty());
    // Wrong number.
    let mut f = b.clone();
    f[rst[0] + 1] = 0xD3;
    assert!(decode(&f, Options::new(Scale::Full, BUDGET)).is_err());
    // Missing: remove the marker.
    let mut f = b.clone();
    f.drain(rst[0]..rst[0] + 2);
    assert!(decode(&f, Options::new(Scale::Full, BUDGET)).is_err());
}

#[test]
fn the_budget_is_counted_before_anything_is_made() {
    for name in ["progressive-420", "s420", "progressive-grey"] {
        let b = load(name);
        for s in ALL {
            let Err(Error::OverBudget { needed }) = decode(&b, Options::new(s, 0)) else {
                panic!("{name}: no budget should be refused");
            };
            assert!(decode(&b, Options::new(s, needed - 1)).is_err());
            assert!(decode(&b, Options::new(s, needed)).is_ok(), "{name} 1/{}", s.denominator());
        }
    }
    // A progressive picture needs more than the same picture sequential.
    let need = |n: &str| match decode(&load(n), Options::new(Scale::Full, 0)) {
        Err(Error::OverBudget { needed }) => needed,
        _ => panic!(),
    };
    assert!(need("progressive-420") > need("s420"));
    // Scaling down needs less.
    let full = need("size-100x75");
    let eighth = match decode(&load("size-100x75"), Options::new(Scale::Eighth, 0)) {
        Err(Error::OverBudget { needed }) => needed,
        _ => panic!(),
    };
    assert!(eighth < full);
}

#[test]
fn too_many_scans_are_refused() {
    // A progressive file's scans, repeated until over the limit.
    let b = load("progressive-grey");
    let sos = b.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    let mut f = b[..sos].to_vec();
    let scan = &b[sos..b.len() - 2];
    for _ in 0..300 {
        f.extend_from_slice(scan);
    }
    f.extend_from_slice(&[0xFF, 0xD9]);
    assert!(decode(&f, Options::new(Scale::Full, BUDGET)).is_err());
}

#[test]
fn pictures_with_odd_sampling_decode() {
    // Whole-number ratios match djpeg (above); this one is a whole-number ratio only after
    // the data is made to fit: a real file whose sampling is edited to a fraction (3 over
    // 2) can't be decoded meaningfully, but must not panic.
    let mut b = load("s444");
    let at = b.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    b[at + 11] = 0x31;
    b[at + 14] = 0x21;
    for s in ALL {
        let _ = decode(&b, Options::new(s, BUDGET));
    }
}

#[test]
fn flat_and_float_checks_of_the_transform() {
    // A block with just a DC value is flat at every size.
    let mut q = [1u16; 64];
    q[0] = 8;
    for size in [8usize, 4, 2, 1] {
        let mut c = [0i16; 64];
        c[0] = 5;
        let mut out = vec![0u8; 64];
        idct::idct(&c, &q, size, &mut out, 8);
        for r in 0..size {
            for k in 0..size {
                assert_eq!(out[r * 8 + k], 133, "size {size}");
            }
        }
    }
    // The 8x8 integer transform stays within one of the exact (floating-point) one.
    let mut rng = Lcg(3);
    for _ in 0..200 {
        let mut c = [0i16; 64];
        for v in c.iter_mut().take(20) {
            *v = (rng.next() % 200) as i16 - 100;
        }
        let q = [2u16; 64];
        let mut out = vec![0u8; 64];
        idct::idct(&c, &q, 8, &mut out, 8);
        for y in 0..8 {
            for x in 0..8 {
                let mut s = 0.0f64;
                for v in 0..8 {
                    for u in 0..8 {
                        let cu = if u == 0 { 0.5f64.sqrt() } else { 1.0 };
                        let cv = if v == 0 { 0.5f64.sqrt() } else { 1.0 };
                        s += cu
                            * cv
                            * f64::from(c[v * 8 + u])
                            * 2.0
                            * ((2 * x + 1) as f64 * u as f64 * core::f64::consts::PI / 16.0).cos()
                            * ((2 * y + 1) as f64 * v as f64 * core::f64::consts::PI / 16.0).cos();
                    }
                }
                let exact = (s / 4.0 + 128.0).round().clamp(0.0, 255.0);
                assert!((f64::from(out[y * 8 + x]) - exact).abs() <= 1.0);
            }
        }
    }
}
