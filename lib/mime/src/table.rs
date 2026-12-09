// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! The table of kinds (note 0041, decision 6): one entry per kind, written by us.
//!
//! **Which name each kind gets.** A media type is `type/subtype`, and the IANA register
//! (iana.org/assignments/media-types) is where names are officially kept. The rules here:
//!
//! - Where a kind is **registered**, we use that name: `text/markdown` (RFC 7763),
//!   `text/javascript` (RFC 9239, which made it the name of JavaScript, over the old
//!   `application/javascript`), `application/yaml` (RFC 9512, over `application/x-yaml` and
//!   `text/yaml`), `application/toml`, `application/gzip` (RFC 6713),
//!   `application/zstd` (RFC 8878), `audio/flac` (RFC 9639), `audio/ogg`, `audio/mpeg`,
//!   `image/svg+xml`, `image/vnd.microsoft.icon` (not the common but unregistered
//!   `image/x-icon`), `font/woff2` and `font/ttf` (RFC 8081, over `application/font-woff` and
//!   `application/x-font-ttf`), `video/mp4`, `video/quicktime`, `video/matroska` (RFC 9559,
//!   over the older `video/x-matroska`), `application/xml` (RFC 7303, which says to prefer it
//!   to `text/xml` for anything that isn't meant to be read as text).
//! - Where there is **no registered name but the web has settled on one**, we use that one, so
//!   that what servers send and what we write agree: `application/x-tar`, `application/x-xz`,
//!   `application/x-bzip2`, `application/x-7z-compressed`,
//!   `video/x-msvideo`, `audio/wav` (the registered one is `audio/vnd.wave`, which is an alias
//!   here, as is `audio/x-wav`) and `application/x-iso9660-image`. Their `x-` is the old
//!   unregistered form, deprecated by RFC 6648 but still what is sent.
//! - Where a kind is **ours or has no common name**, we use RFC 6838 section 3.4's
//!   **unregistered tree**, whose subtypes start with `x.` (a dot, not the old hyphen): the
//!   `application/x.pbr-archive`, `application/x.pbr-program` of PrettyBigRock's own files,
//!   `text/x.rust` and `text/x.c` for Rust and C source (which has no registered name; `text/x-csrc` is only one
//!   project's habit), `text/x.shellscript`, `text/x.batch`, `application/x.disk-image` and so
//!   on. The tree is for names used inside one organisation or a closed group, which is what
//!   these are; they stay valid if the kind is registered later, because the table is the only
//!   place they are written.
//! - Where there are **several common names for one kind**, the first is the media type and the
//!   rest are `aliases` that [`crate::by_type`] also finds: `image/jpg`, `audio/mp3`,
//!   `text/xml`, `application/javascript`, `application/x-yaml`, `text/x-markdown`,
//!   `application/x-gzip`, `audio/x-midi`, `image/x-icon`, `application/x-zip-compressed`,
//!   `application/x-font-woff`. Only the aliases a real server or program sends are here.
//!
//! **Plain text.** A kind is `text: true` when Notepad can sensibly open it: every `text/*`
//! kind, and JSON, XML, SVG (which is XML), TOML, YAML, and PrettyBigRock's manifests.
//!
//! **Order matters in one place**: [`crate::of`] tries signatures in table order, so two kinds
//! whose signatures could both match would be decided by it. The tests check that no sample
//! file matches another kind's signature, so there are none such today.
//!
//! The last entry is the fallback, `application/octet-stream` ("some bytes").

use crate::{Group, Kind, Part, Signature};

/// A part of a signature (shorter to write in the table).
const fn at(offset: usize, bytes: &'static [u8]) -> Part {
    Part { offset, bytes }
}

/// A signature of one part, at the start of the file. (A macro rather than a function: the
/// table is built while the library is compiled, and only a macro's text, not a function's
/// result, can be borrowed for as long as the program runs.)
macro_rules! start {
    ($bytes:expr) => {
        Signature(&[Part { offset: 0, bytes: $bytes }])
    };
}

/// An MP4-family file starts with a box: four bytes of length, `ftyp`, then the *brand*, four
/// letters saying which sort it is.
macro_rules! brand {
    ($brand:expr) => {
        Signature(&[at(4, b"ftyp"), at(8, $brand)])
    };
}

/// An entry of the table, in the order of [`Kind`]'s fields.
const fn kind(
    media_type: &'static str,
    aliases: &'static [&'static str],
    extensions: &'static [&'static str],
    description: &'static str,
    group: Group,
    text: bool,
    signatures: &'static [Signature],
) -> Kind {
    Kind { media_type, aliases, extensions, description, group, text, signatures }
}

use Group::{Archive, Music, Other, Picture, Program, Text, Video};

/// The number of kinds, so that the table is an array whose last entry is known at compile time.
const COUNT: usize = 61;

static KINDS: [Kind; COUNT] = [
    // Plain text: its index is used by `plain_text`, so keep it first.
    kind("text/plain", &[], &["txt", "text"], "Plain text", Text, true, &[]),
    kind(
        "text/markdown",
        &["text/x-markdown"],
        &["md", "markdown"],
        "Markdown document",
        Text,
        true,
        &[],
    ),
    kind("text/html", &[], &["html", "htm"], "Web page", Text, true, &[]),
    kind("text/css", &[], &["css"], "Style sheet", Text, true, &[]),
    kind(
        "text/javascript",
        &["application/javascript"],
        &["js", "mjs"],
        "JavaScript program",
        Text,
        true,
        &[],
    ),
    kind("application/json", &[], &["json"], "JSON data", Text, true, &[]),
    kind("application/xml", &["text/xml"], &["xml"], "XML document", Text, true, &[]),
    kind("text/csv", &[], &["csv"], "Table of values (CSV)", Text, true, &[]),
    kind("application/toml", &[], &["toml"], "TOML settings", Text, true, &[]),
    kind(
        "application/yaml",
        &["application/x-yaml"],
        &["yaml", "yml"],
        "YAML document",
        Text,
        true,
        &[],
    ),
    kind("text/calendar", &[], &["ics"], "Calendar", Text, true, &[]),
    kind("text/x.rust", &[], &["rs"], "Rust source code", Text, true, &[]),
    kind("text/x.c", &["text/x-csrc"], &["c"], "C source code", Text, true, &[]),
    kind("text/x.c-header", &["text/x-chdr"], &["h"], "C header", Text, true, &[]),
    kind("text/x.python", &["text/x-python"], &["py"], "Python source code", Text, true, &[]),
    kind("text/x.shellscript", &["application/x-sh"], &["sh"], "Shell script", Text, true, &[]),
    kind("text/x.batch", &[], &["bat", "cmd"], "Batch file", Text, true, &[]),
    kind("text/x.diff", &["text/x-diff"], &["diff", "patch"], "Patch", Text, true, &[]),
    kind("text/x.log", &[], &["log"], "Log", Text, true, &[]),
    kind("text/x.ini", &[], &["ini", "cfg", "conf"], "Settings file", Text, true, &[]),
    // Pictures.
    kind(
        "image/png",
        &[],
        &["png"],
        "PNG picture",
        Picture,
        false,
        &[start!(b"\x89PNG\r\n\x1a\n")],
    ),
    kind(
        "image/jpeg",
        &["image/jpg"],
        &["jpg", "jpeg", "jpe"],
        "JPEG picture",
        Picture,
        false,
        &[start!(b"\xff\xd8\xff")],
    ),
    kind(
        // "BM" alone is too short to trust (any text starting "BM" would match), so the
        // reserved bytes at offset 6 must also be zero, as the format says.
        "image/bmp",
        &["image/x-ms-bmp"],
        &["bmp"],
        "BMP picture",
        Picture,
        false,
        &[Signature(&[at(0, b"BM"), at(6, &[0, 0, 0, 0])])],
    ),
    kind(
        "image/gif",
        &[],
        &["gif"],
        "GIF picture",
        Picture,
        false,
        &[start!(b"GIF87a"), start!(b"GIF89a")],
    ),
    kind(
        "image/webp",
        &[],
        &["webp"],
        "WebP picture",
        Picture,
        false,
        &[Signature(&[at(0, b"RIFF"), at(8, b"WEBP")])],
    ),
    // SVG is XML, so it is text, and has no signature of its own: sniffing "<svg" would be the
    // contents deciding, and a text file naming itself `.svg` is the name's business.
    kind("image/svg+xml", &[], &["svg"], "SVG drawing", Picture, true, &[]),
    kind(
        "image/vnd.microsoft.icon",
        &["image/x-icon"],
        &["ico"],
        "Icon",
        Picture,
        false,
        &[start!(&[0, 0, 1, 0])],
    ),
    kind(
        "image/tiff",
        &[],
        &["tif", "tiff"],
        "TIFF picture",
        Picture,
        false,
        &[start!(b"II*\0"), start!(b"MM\0*")],
    ),
    kind("image/avif", &[], &["avif"], "AVIF picture", Picture, false, &[brand!(b"avif")]),
    // Documents and archives.
    kind("application/pdf", &[], &["pdf"], "PDF document", Other, false, &[start!(b"%PDF-")]),
    kind(
        "application/zip",
        &["application/x-zip-compressed"],
        &["zip"],
        "ZIP archive",
        Archive,
        false,
        &[start!(b"PK\x03\x04"), start!(b"PK\x05\x06")],
    ),
    kind(
        // `tgz` is a tarball squeezed with gzip: it is gzip to everything that opens it.
        "application/gzip",
        &["application/x-gzip"],
        &["gz", "tgz"],
        "gzip archive",
        Archive,
        false,
        &[start!(&[0x1f, 0x8b])],
    ),
    kind(
        "application/x-tar",
        &[],
        &["tar"],
        "Tar archive",
        Archive,
        false,
        &[Signature(&[at(257, b"ustar")])],
    ),
    kind(
        "application/x-xz",
        &[],
        &["xz"],
        "xz archive",
        Archive,
        false,
        &[start!(&[0xfd, b'7', b'z', b'X', b'Z', 0])],
    ),
    kind("application/x-bzip2", &[], &["bz2"], "bzip2 archive", Archive, false, &[start!(b"BZh")]),
    kind(
        "application/x-7z-compressed",
        &[],
        &["7z"],
        "7-Zip archive",
        Archive,
        false,
        &[start!(&[b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c])],
    ),
    kind(
        "application/zstd",
        &[],
        &["zst"],
        "Zstandard archive",
        Archive,
        false,
        &[start!(&[0x28, 0xb5, 0x2f, 0xfd])],
    ),
    // PrettyBigRock's own. The archive is `lib/archive`'s start-up archive (note 0001); a
    // program is an ELF file; an app's manifest (`notepad.app`) and a driver's (`virtio-blk.drv`)
    // are text, in the Program group because Files shows them beside what they describe.
    kind(
        "application/x.pbr-archive",
        &[],
        &["pba"],
        "PrettyBigRock archive",
        Archive,
        false,
        &[start!(b"PBRARCHV")],
    ),
    kind(
        "application/x.pbr-program",
        &[],
        &["elf"],
        "Program",
        Program,
        false,
        &[start!(b"\x7fELF")],
    ),
    kind("application/x.pbr-app", &[], &["app"], "App description", Program, true, &[]),
    kind("application/x.pbr-driver", &[], &["drv"], "Driver description", Program, true, &[]),
    kind(
        "application/wasm",
        &[],
        &["wasm"],
        "WebAssembly program",
        Program,
        false,
        &[start!(b"\0asm")],
    ),
    // Sound.
    kind(
        "audio/wav",
        &["audio/x-wav", "audio/vnd.wave", "audio/wave"],
        &["wav"],
        "WAV sound",
        Music,
        false,
        &[Signature(&[at(0, b"RIFF"), at(8, b"WAVE")])],
    ),
    kind(
        "audio/mpeg",
        &["audio/mp3"],
        &["mp3"],
        "MP3 music",
        Music,
        false,
        &[start!(b"ID3"), start!(&[0xff, 0xfb])],
    ),
    kind(
        "audio/ogg",
        &["application/ogg"],
        &["ogg", "oga"],
        "Ogg sound",
        Music,
        false,
        &[start!(b"OggS")],
    ),
    kind(
        "audio/flac",
        &["audio/x-flac"],
        &["flac"],
        "FLAC music",
        Music,
        false,
        &[start!(b"fLaC")],
    ),
    kind(
        "audio/midi",
        &["audio/mid", "audio/x-midi"],
        &["mid", "midi"],
        "MIDI music",
        Music,
        false,
        &[start!(b"MThd")],
    ),
    kind("audio/aac", &["audio/x-aac"], &["aac"], "AAC music", Music, false, &[]),
    kind("audio/mp4", &["audio/x-m4a"], &["m4a"], "MPEG-4 audio", Music, false, &[brand!(b"M4A ")]),
    // Films.
    kind(
        "video/mp4",
        &[],
        &["mp4", "m4v"],
        "MP4 video",
        Video,
        false,
        &[
            brand!(b"isom"),
            brand!(b"iso2"),
            brand!(b"mp41"),
            brand!(b"mp42"),
            brand!(b"avc1"),
            brand!(b"M4V "),
            brand!(b"dash"),
            brand!(b"mmp4"),
        ],
    ),
    kind(
        // Matroska and WebM share one header (EBML); telling them apart means reading further
        // in, so Matroska takes the signature and WebM is told by its name only.
        "video/matroska",
        &["video/x-matroska"],
        &["mkv"],
        "Matroska video",
        Video,
        false,
        &[start!(&[0x1a, 0x45, 0xdf, 0xa3])],
    ),
    kind("video/webm", &[], &["webm"], "WebM video", Video, false, &[]),
    kind(
        "video/x-msvideo",
        &["video/avi", "video/msvideo"],
        &["avi"],
        "AVI video",
        Video,
        false,
        &[Signature(&[at(0, b"RIFF"), at(8, b"AVI ")])],
    ),
    kind(
        "video/quicktime",
        &[],
        &["mov", "qt"],
        "QuickTime video",
        Video,
        false,
        &[brand!(b"qt  ")],
    ),
    // Fonts.
    kind(
        "font/ttf",
        &["application/x-font-ttf"],
        &["ttf"],
        "TrueType font",
        Other,
        false,
        &[start!(&[0, 1, 0, 0])],
    ),
    kind("font/otf", &[], &["otf"], "OpenType font", Other, false, &[start!(b"OTTO")]),
    kind("font/woff2", &[], &["woff2"], "Web font (WOFF2)", Other, false, &[start!(b"wOF2")]),
    kind(
        "font/woff",
        &["application/x-font-woff"],
        &["woff"],
        "Web font (WOFF)",
        Other,
        false,
        &[start!(b"wOFF")],
    ),
    // Disks. An ISO image's signature `CD001` is 32 769 bytes in, so it is only recognised if
    // the caller read that far.
    kind(
        "application/x-iso9660-image",
        &[],
        &["iso"],
        "Disc image",
        Other,
        false,
        &[Signature(&[at(0x8001, b"CD001")])],
    ),
    kind(
        "application/x.disk-image",
        &[],
        &["img", "vhd", "vmdk", "qcow2"],
        "Disk image",
        Other,
        false,
        &[start!(b"QFI\xfb")],
    ),
    // The fallback, which must stay last.
    kind(crate::OCTET_STREAM, &[], &["bin"], "File", Other, false, &[]),
];

/// Every kind, in table order. The last is `application/octet-stream`.
pub fn all() -> &'static [Kind] {
    &KINDS
}

/// Plain text: the first entry of the table.
pub(crate) fn plain_text() -> &'static Kind {
    // A constant index into an array is checked when the program is *compiled*, so this cannot
    // panic when it runs.
    &KINDS[0]
}

/// `application/octet-stream`: the last entry of the table.
pub(crate) fn fallback() -> &'static Kind {
    &KINDS[COUNT - 1]
}
