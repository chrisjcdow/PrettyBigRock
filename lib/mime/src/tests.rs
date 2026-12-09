// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Tests of the table of kinds (note 0041, Testing): its shape, every signature, decision 7's
//! order of precedence, the grammar checks, matching, and hostile first bytes.

use super::*;
use std::vec;
use std::vec::Vec;

/// A small file that matches `signature`: zeros, with each part written where it belongs.
fn sample(signature: &Signature) -> Vec<u8> {
    let len = signature.0.iter().map(|p| p.offset + p.bytes.len()).max().unwrap_or(0);
    let mut bytes = vec![0u8; len + 16];
    for part in signature.0 {
        bytes[part.offset..part.offset + part.bytes.len()].copy_from_slice(part.bytes);
    }
    bytes
}

// The extension lists of `lib/browse/src/kind.rs` (`TEXT`, `PICTURE`, `MUSIC`, `VIDEO`,
// `ARCHIVE`, `PROGRAM`), copied here, each with the group it must give.
const BROWSE: &[(&[&str], Group)] = &[
    (
        &[
            "txt", "md", "log", "ini", "cfg", "conf", "csv", "json", "toml", "rs", "c", "h", "py",
            "sh", "bat",
        ],
        Group::Text,
    ),
    (&["bmp", "png", "jpg", "jpeg", "gif"], Group::Picture),
    (&["wav", "mp3", "ogg", "flac", "mid", "midi"], Group::Music),
    (&["avi", "mp4", "mkv", "webm", "mov"], Group::Video),
    (&["zip", "tar", "gz", "tgz", "7z"], Group::Archive),
    (&["app", "elf", "drv"], Group::Program),
];

#[test]
fn the_table_has_about_sixty_kinds_and_ends_with_the_fallback() {
    assert!((55..=70).contains(&all().len()));
    assert_eq!(all().last().unwrap().media_type, OCTET_STREAM);
    assert_eq!(table::fallback().media_type, OCTET_STREAM);
    assert_eq!(table::plain_text().media_type, "text/plain");
}

#[test]
fn every_extension_belongs_to_exactly_one_kind_and_the_first_maps_back() {
    let mut seen: Vec<&str> = Vec::new();
    for kind in all() {
        assert!(!kind.extensions.is_empty(), "{}", kind.media_type);
        for ext in kind.extensions {
            assert!(!seen.contains(ext), "extension {ext} listed twice");
            seen.push(ext);
            assert_eq!(*ext, ext.to_ascii_lowercase());
            assert!(!ext.is_empty() && !ext.contains(['.', '/', ' ']));
            assert_eq!(by_extension(ext).unwrap().media_type, kind.media_type);
        }
        assert_eq!(by_extension(kind.extensions[0]).unwrap().media_type, kind.media_type);
        assert_eq!(extension(kind.media_type), Some(kind.extensions[0]));
        assert_eq!(kind.extension(), kind.extensions[0]);
    }
}

#[test]
fn every_media_type_and_alias_is_listed_once_valid_and_lower_case() {
    let mut seen: Vec<&str> = Vec::new();
    for kind in all() {
        for name in core::iter::once(&kind.media_type).chain(kind.aliases) {
            assert!(valid_type(name), "{name}");
            assert_eq!(*name, name.to_ascii_lowercase());
            assert!(!seen.contains(name), "{name} listed twice");
            seen.push(name);
        }
        assert_eq!(by_type(kind.media_type).unwrap().media_type, kind.media_type);
        for alias in kind.aliases {
            assert_eq!(by_type(alias).unwrap().media_type, kind.media_type);
        }
    }
}

#[test]
fn every_description_is_there_and_kinds_are_sensible() {
    for kind in all() {
        assert!(!kind.description.is_empty(), "{}", kind.media_type);
        assert_eq!(kind.description.trim(), kind.description);
        if kind.media_type.starts_with("text/") {
            assert!(kind.text, "{} is text/*", kind.media_type);
        }
        // A kind with a signature that is text would be sniffed ahead of plain text.
        if kind.text {
            assert!(kind.signatures.is_empty(), "{}", kind.media_type);
        }
        // Signatures must say something: at least two bytes in all (gzip's and an MP3 frame's are the shortest).
        for s in kind.signatures {
            assert!(s.0.iter().map(|p| p.bytes.len()).sum::<usize>() >= 2);
        }
    }
}

#[test]
fn every_extension_browse_knows_is_known_here_with_the_same_group() {
    for (list, group) in BROWSE {
        for ext in *list {
            let kind = by_extension(ext).unwrap_or_else(|| panic!("{ext} unknown"));
            assert_eq!(kind.group, *group, "{ext}");
        }
    }
}

#[test]
fn every_signature_recognises_its_own_kind_and_no_other() {
    let mut tried = 0;
    for kind in all() {
        for signature in kind.signatures {
            let bytes = sample(signature);
            // Without a name, the signature decides.
            assert_eq!(of("", &bytes).media_type, kind.media_type, "{kind:?}");
            assert_eq!(of("noextension", &bytes).media_type, kind.media_type);
            assert_eq!(of("odd.zzz", &bytes).media_type, kind.media_type);
            // No other kind's signature matches it.
            for other in all().iter().filter(|o| o.media_type != kind.media_type) {
                assert!(
                    !other.signatures.iter().any(|s| s.matches(&bytes)),
                    "{} sample matches {}",
                    kind.media_type,
                    other.media_type
                );
            }
            // And a shorter file than the signature reaches does not match it.
            let short = &bytes[..bytes.len() - 17];
            assert!(!signature.matches(short));
            tried += 1;
        }
    }
    assert!(tried > 40);
}

#[test]
fn some_real_headers_are_recognised() {
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    assert_eq!(of("x", png).media_type, "image/png");
    let webp = b"RIFF\x24\0\0\0WEBPVP8 ";
    assert_eq!(of("x", webp).media_type, "image/webp");
    let wav = b"RIFF\x24\0\0\0WAVEfmt ";
    assert_eq!(of("x", wav).media_type, "audio/wav");
    let mp4 = b"\0\0\0\x20ftypisom\0\0\x02\0";
    assert_eq!(of("x", mp4).media_type, "video/mp4");
    let mov = b"\0\0\0\x14ftypqt  \0\0\0\0";
    assert_eq!(of("x", mov).media_type, "video/quicktime");
    assert_eq!(of("x", b"%PDF-1.7\n").media_type, "application/pdf");
    assert_eq!(of("x", b"PBRARCHV\0\0\0\0").media_type, "application/x.pbr-archive");
    assert_eq!(of("x", b"\x1f\x8b\x08\0").media_type, "application/gzip");
    // Text starting like a BMP is still text.
    assert_eq!(of("x", b"BM is a company").media_type, "text/plain");
}

#[test]
fn a_known_extension_is_never_overruled_by_the_contents() {
    let zip = b"PK\x03\x04\0\0\0\0";
    let png = b"\x89PNG\r\n\x1a\n";
    assert_eq!(of("picture.png", zip).media_type, "image/png");
    assert_eq!(of("PICTURE.PNG", zip).media_type, "image/png");
    assert_eq!(of("notes.txt", png).media_type, "text/plain");
    assert_eq!(of("page.html", png).media_type, "text/html");
    assert_eq!(of("a.bin", b"hello").media_type, OCTET_STREAM);
    assert_eq!(of("a.png", b"").media_type, "image/png");
    // Every known extension, whatever the contents.
    for kind in all() {
        for ext in kind.extensions {
            for contents in [&b""[..], zip, png, b"plain words", &[0xff, 0xfe, 0, 1]] {
                let name = std::format!("file.{ext}");
                assert_eq!(of(&name, contents).media_type, kind.media_type);
            }
        }
    }
}

#[test]
fn extensions_are_the_last_one_and_dot_names_have_none() {
    assert_eq!(of("archive.tar.gz", b"").media_type, "application/gzip");
    assert_eq!(of("archive.gz.txt", b"").media_type, "text/plain");
    assert_eq!(of("photo.JPE", b"").media_type, "image/jpeg");
    assert_eq!(of("dir.v2/readme", b"").media_type, OCTET_STREAM);
    // No extension: .profile, trailing dot, nothing, only a dot.
    for name in [".profile", ".png", "file.", "file", "", ".", "..", "a.b."] {
        assert_eq!(of(name, b"").media_type, OCTET_STREAM, "{name:?}");
        assert_eq!(of(name, b"hello").media_type, "text/plain", "{name:?}");
    }
    // An unknown extension looks at the contents.
    assert_eq!(of("a.unknown", b"hello").media_type, "text/plain");
    assert_eq!(of("a.unknown", &[1, 2, 3]).media_type, OCTET_STREAM);
}

#[test]
fn plain_text_by_contents() {
    let text = |bytes: &[u8]| of("x", bytes).media_type == "text/plain";
    assert!(text(b"hello\r\n\tworld\x0c"));
    assert!(text("caf\u{e9} \u{1f600}".as_bytes()));
    assert!(!text(b""));
    assert!(!text(b"nul\0inside"));
    assert!(!text(b"bell\x07"));
    assert!(!text(b"escape\x1b[0m"));
    assert!(!text(b"del\x7f"));
    assert!(!text("c1\u{85}".as_bytes()));
    assert!(!text(&[0xff, 0xfe]));
    assert!(!text(b"ok then \xc3(")); // invalid, not merely cut off
    // Cut off in the middle of a character, as the start of a longer file may be.
    let cut = &"h\u{e9}llo \u{1f600}".as_bytes()[..9];
    assert!(text(cut));
    assert!(!text(&[0xf0, 0x9f])); // only half a character
}

#[test]
fn valid_type_and_pattern() {
    for ok in [
        "image/png",
        "application/vnd.ms-excel",
        "image/svg+xml",
        "text/x.c",
        "a/b",
        "0/9",
        "application/x.pbr-archive",
    ] {
        assert!(valid_type(ok), "{ok}");
        assert!(valid_pattern(ok), "{ok}");
    }
    for ok in ["image/*", "text/*", "application/*"] {
        assert!(!valid_type(ok), "{ok}");
        assert!(valid_pattern(ok), "{ok}");
    }
    let long127 = "a".repeat(127);
    let long128 = "a".repeat(128);
    assert!(valid_type(&std::format!("{long127}/{long127}")));
    for bad in [
        "",
        "/",
        "image",
        "image/",
        "/png",
        "*/png",
        "*/*",
        "image/ png",
        " image/png",
        "image/png ",
        "image/png; charset=x",
        "image/png/x",
        "image//png",
        "im age/png",
        "image/pn\u{e9}g",
        "\u{e9}/png",
        "-a/b",
        "a/.b",
        "a/b\n",
        "a/b,c",
        "a/b*",
    ] {
        assert!(!valid_pattern(bad), "{bad:?}");
        assert!(!valid_type(bad), "{bad:?}");
    }
    for bad in ["*/png", "*/*", "image/**", "image/*x", "/*", "*", "image/* ", "image/*/x"] {
        assert!(!valid_pattern(bad), "{bad:?}");
    }
    assert!(!valid_type(&std::format!("{long128}/png")));
    assert!(!valid_type(&std::format!("image/{long128}")));
    assert!(!valid_pattern(&std::format!("{long128}/*")));
}

#[test]
fn matching() {
    assert!(matches("image/*", "image/png"));
    assert!(matches("IMAGE/*", "image/PNG; x=y"));
    assert!(matches("image/png", "Image/PNG"));
    assert!(matches("image/png", "image/png ; charset=x"));
    assert!(matches("text/*", "text/x.unknown-kind"));
    assert!(!matches("image/png", "image/jpeg"));
    assert!(!matches("image/*", "text/png"));
    assert!(!matches("image/png", "image/*"));
    assert!(!matches("*/*", "image/png"));
    assert!(!matches("*/png", "image/png"));
    assert!(!matches("image", "image/png"));
    assert!(!matches("image/*", "image"));
    assert!(!matches("", ""));
}

#[test]
fn lookups_ignore_case_and_parameters() {
    assert_eq!(by_type("Text/HTML; charset=utf-8").unwrap().media_type, "text/html");
    assert_eq!(by_type("  text/html ;x").unwrap().media_type, "text/html");
    assert_eq!(by_type("IMAGE/JPG").unwrap().media_type, "image/jpeg");
    assert_eq!(by_type("text/xml").unwrap().media_type, "application/xml");
    assert!(by_type("image/nonesuch").is_none());
    assert!(by_type("image").is_none());
    assert!(by_type("").is_none());
    assert!(by_type("image/*").is_none());
    assert_eq!(by_extension("JPG").unwrap().media_type, "image/jpeg");
    assert!(by_extension("").is_none());
    assert!(by_extension("nonesuch").is_none());
    assert!(by_extension(".png").is_none());
    assert_eq!(extension("TEXT/HTML; charset=x"), Some("html"));
    assert_eq!(extension("image/jpeg"), Some("jpg"));
    assert_eq!(extension("text/markdown"), Some("md"));
    assert_eq!(extension(OCTET_STREAM), Some("bin"));
    assert_eq!(extension("nonesuch/kind"), None);
    assert_eq!(essence("Text/HTML; charset=utf-8"), Some(("Text", "HTML")));
    assert_eq!(essence("a/b"), Some(("a", "b")));
    for bad in ["", "a", "a/", "/b", "a b/c", "a/b/c", ";", "/;x"] {
        assert_eq!(essence(bad), None, "{bad:?}");
    }
}

#[test]
fn is_text_covers_text_kinds_and_suffixes() {
    for yes in [
        "text/plain",
        "TEXT/whatever",
        "text/x.new; charset=x",
        "application/json",
        "application/xml",
        "image/svg+xml",
        "application/toml",
        "application/yaml",
        "text/x.shellscript",
        "application/x.pbr-app",
        "application/atom+xml",
        "application/ld+JSON",
    ] {
        assert!(is_text(yes), "{yes}");
    }
    for no in [
        "image/png",
        "application/pdf",
        OCTET_STREAM,
        "",
        "text",
        "+xml",
        "application/+xml",
        "application/xml2",
        "audio/mpeg",
    ] {
        assert!(!is_text(no), "{no:?}");
    }
}

/// A fixed-seed pseudo-random generator (xorshift), so the tests are repeatable.
struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn hostile_first_bytes_never_panic() {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let names = ["", "a", "a.png", "a.unknown", ".x", "x.", "tar.gz", "\u{e9}.\u{e9}"];
    let mut buffer = vec![0u8; 40_000];
    for round in 0..4000 {
        let len = match round % 5 {
            0 => (random.next() % 8) as usize,
            1 => (random.next() % 40) as usize,
            2 => (random.next() % 300) as usize,
            3 => 32_760 + (random.next() % 20) as usize,
            _ => (random.next() % 40_000) as usize,
        };
        for byte in &mut buffer[..len] {
            // Mostly small or high bytes, which is what headers are made of.
            *byte = match random.next() % 4 {
                0 => 0,
                1 => (random.next() % 128) as u8,
                _ => random.next() as u8,
            };
        }
        // Sometimes start from a real signature, then damage the rest.
        if round % 3 == 0 && len > 0 {
            let kinds = all();
            let kind = &kinds[(random.next() as usize) % kinds.len()];
            if let Some(signature) = kind.signatures.first() {
                for part in signature.0 {
                    if let Some(slot) = buffer.get_mut(part.offset..part.offset + part.bytes.len())
                    {
                        slot.copy_from_slice(part.bytes);
                    }
                }
            }
        }
        let bytes = &buffer[..len];
        for name in names {
            let kind = of(name, bytes);
            assert!(by_type(kind.media_type).is_some());
        }
    }
    // Hostile strings, too.
    for _ in 0..2000 {
        let len = (random.next() % 12) as usize;
        let pieces = ["/", ";", "*", " ", "a", "image", "+", "\u{e9}", "\0", "xml", "text"];
        let mut s = std::string::String::new();
        for _ in 0..len {
            s.push_str(pieces[(random.next() as usize) % pieces.len()]);
        }
        let _ = (by_type(&s), by_extension(&s), extension(&s), essence(&s));
        let _ = (is_text(&s), valid_type(&s), valid_pattern(&s), of(&s, b"x"));
        let _ = matches(&s, "image/png");
        let _ = matches("image/*", &s);
    }
}
