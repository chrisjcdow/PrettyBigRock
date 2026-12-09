// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Kinds of file as media types (MIME types), from names and first bytes (note 0041, section 4).
//!
//! A *media type* is a short label for the kind of a thing: `image/png`, `text/plain`. It is
//! `type/subtype`, defined by RFC 6838, and is what a web server tells a browser (the
//! `Content-Type` header), what an app's manifest says it `opens`, and what Files uses to choose
//! an icon and a description such as "PNG picture". Before this library each part of the system
//! had its own list of file extensions; now there is one table ([`all`]) that all of them share.
//!
//! - **The table is ours**: about 60 kinds that PrettyBigRock meets, each with its media type,
//!   its extensions (the first is the one used when naming a new file), a description, an icon
//!   group, whether it is plain text (so Notepad can open it), and optionally the bytes a file of
//!   that kind starts with. It is not the whole IANA register, nor freedesktop.org's database
//!   (note 0041, "Alternatives considered"). Adding a kind is one entry in `table.rs` and the
//!   tests that check it.
//! - **[`of`] tells a file's kind by decision 7 of note 0041**: a known extension decides,
//!   whatever the contents. Only a name with no extension, or an unknown one, has its first
//!   bytes looked at. See [`of`] for why the contents never overrule the name.
//! - **Media types are matched without regard to case, and parameters are ignored**:
//!   `Text/HTML; charset=utf-8` is `text/html` ([`by_type`], [`matches`]). Nothing here makes a
//!   new string, so the library needs no memory to be asked for: it is `#![no_std]` (it uses
//!   only Rust's `core` library, not the operating system's, so PrettyBigRock programs can use
//!   it) and does not even use `alloc`. The tests use the standard library.
//!
//! **Names and first bytes are hostile input** (note 0002): a file's name is whatever its maker
//! chose, and its first bytes whatever they put there. Nothing here panics, whatever the
//! arguments; the tests feed it thousands of random ones.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

mod table;

#[cfg(test)]
mod tests;

pub use table::all;

/// The media type of "bytes of no known kind": what [`of`] answers when nothing else fits.
pub const OCTET_STREAM: &str = "application/octet-stream";

/// The group a kind belongs to, which decides its icon. These are, one to one, the groups of
/// `lib/browse`'s `Kind` (apart from `Folder`, which is not a file), so Files can map one to the
/// other directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    /// Text a person can read: notes, settings, source code.
    Text,
    /// A picture.
    Picture,
    /// Sound or music.
    Music,
    /// A film.
    Video,
    /// Files packed together.
    Archive,
    /// Something to run (or the manifest that describes it).
    Program,
    /// Anything else.
    Other,
}

/// One part of a signature: these `bytes` must be found exactly `offset` bytes from the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    /// How many bytes in from the start of the file the `bytes` begin.
    pub offset: usize,
    /// The bytes themselves.
    pub bytes: &'static [u8],
}

/// A *signature* (some people say "magic number"): bytes that a file of a kind starts with. A
/// file matches when **every** part is found where it should be (WebP is `RIFF`, four bytes of
/// length, then `WEBP`: two parts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Signature(pub &'static [Part]);

impl Signature {
    /// Does `first_bytes` match? Too few bytes to hold a part means no, never a panic.
    pub fn matches(&self, first_bytes: &[u8]) -> bool {
        // `get(range)` gives `None` (instead of panicking) when the range is out of bounds, and
        // `checked_add` is `None` instead of wrapping round when the sum is too big.
        self.0.iter().all(|part| {
            part.offset
                .checked_add(part.bytes.len())
                .and_then(|end| first_bytes.get(part.offset..end))
                == Some(part.bytes)
        })
    }
}

/// A kind of file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    /// Its media type, in lower case: `image/png`.
    pub media_type: &'static str,
    /// Other names the same kind is known by on the web (`image/jpg`), which [`by_type`]
    /// recognises. Never what a file is saved or described as: that is `media_type`.
    pub aliases: &'static [&'static str],
    /// Its file extensions in lower case, without the dot. The first is the one used for a new
    /// file of this kind ([`extension`]); the rest are also recognised ([`by_extension`]).
    pub extensions: &'static [&'static str],
    /// What to call it for people: "PNG picture".
    pub description: &'static str,
    /// Which icon it gets.
    pub group: Group,
    /// Is it plain text, which Notepad can open? (JSON, XML, source code and so on are; a
    /// `text/*` type always is.)
    pub text: bool,
    /// Bytes a file of this kind starts with; a file matching **any** of them is of this kind.
    /// Empty for a kind with no reliable signature (plain text, JSON, SVG and so on).
    pub signatures: &'static [Signature],
}

impl Kind {
    /// The extension to give a new file of this kind (`png`).
    pub fn extension(&self) -> &'static str {
        // The tests check that every kind has at least one extension.
        self.extensions.first().copied().unwrap_or("")
    }
}

/// The kind of the file called `name` whose first bytes are `first_bytes` (any length, even
/// none; only as many as a kind's signature reaches are looked at, up to 32 KiB for ISO images).
///
/// This follows decision 7 of note 0041 exactly:
///
/// 1. **A known extension decides**, whatever the contents. `picture.png` holding a ZIP file is
///    still a PNG, and `notes.txt` holding a PNG is still text.
/// 2. Only when the name has **no extension**, or one the table doesn't know, are the first
///    bytes looked at: first for a signature, then, failing that, for plain text (non-empty,
///    valid UTF-8, with no control characters but tab, newline, carriage return and form feed).
/// 3. Otherwise it is `application/octet-stream`.
///
/// **Why the contents never overrule the name.** Browsers once "sniffed" what a download really
/// was, ignoring what the server and the name said, and for years that was a source of security
/// holes: a file uploaded as a harmless "picture" that the browser decided was HTML, and ran as
/// a page with the site's privileges. If the name says what a file is, then what a program does
/// with it can be decided from the name alone, and a hostile file cannot choose its own
/// treatment. The first bytes are a help for files that have no name to go by, not a verdict.
///
/// The extension is the last one (`archive.tar.gz` is gzip), a name that only starts with a dot
/// (`.profile`) has none, and neither has one that ends with a dot (`file.`).
pub fn of(name: &str, first_bytes: &[u8]) -> &'static Kind {
    if let Some(ext) = file_extension(name)
        && let Some(kind) = by_extension(ext)
    {
        return kind;
    }
    for kind in all() {
        if kind.signatures.iter().any(|s| s.matches(first_bytes)) {
            return kind;
        }
    }
    if looks_like_text(first_bytes) {
        return table::plain_text();
    }
    table::fallback()
}

/// The extension of a file name: what follows the last dot, unless the dot starts the name or
/// ends it. (The same rule as `lib/browse`'s `path::extension`.)
fn file_extension(name: &str) -> Option<&str> {
    let dot = name.rfind('.')?;
    if dot == 0 || dot + 1 >= name.len() {
        return None;
    }
    name.get(dot + 1..)
}

/// Is this plain text: not empty, UTF-8 with no control characters except tab, newline,
/// carriage return and form feed? `first_bytes` may stop in the middle of a character (it is
/// only the start of a file), which is allowed; a byte that can't start any character is not.
fn looks_like_text(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let text = match core::str::from_utf8(bytes) {
        Ok(text) => text,
        // `error_len()` is `None` when the bytes were fine but stop in the middle of a
        // character, and `valid_up_to` is how much of the start was whole characters.
        Err(e) if e.error_len().is_none() => {
            match bytes.get(..e.valid_up_to()).map(core::str::from_utf8) {
                Some(Ok(text)) => text,
                _ => return false,
            }
        }
        Err(_) => return false,
    };
    // `char::is_control` is true for U+0000 to U+001F, U+007F and U+0080 to U+009F.
    !text.is_empty()
        && !text.chars().any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r' | '\u{c}'))
}

/// The kind with this media type, ignoring case and parameters (`Text/HTML; charset=utf-8` is
/// `text/html`), or `None` if the table has no such kind. A kind's aliases (`image/jpg`) also
/// find it.
pub fn by_type(media_type: &str) -> Option<&'static Kind> {
    let (kind, sub) = essence(media_type)?;
    all().iter().find(|k| {
        std_matches(k.media_type, kind, sub)
            || k.aliases.iter().any(|alias| std_matches(alias, kind, sub))
    })
}

/// Is `full` (`"image/png"`) the same as `kind` and `sub`, ignoring case?
fn std_matches(full: &str, kind: &str, sub: &str) -> bool {
    match full.split_once('/') {
        Some((k, s)) => k.eq_ignore_ascii_case(kind) && s.eq_ignore_ascii_case(sub),
        None => false,
    }
}

/// The kind with this extension (without the dot), ignoring case, or `None`.
pub fn by_extension(ext: &str) -> Option<&'static Kind> {
    all().iter().find(|k| k.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)))
}

/// The extension to give a new file of this media type (`text/html` gives `html`), or `None` if
/// the table doesn't know the type.
pub fn extension(media_type: &str) -> Option<&'static str> {
    by_type(media_type).map(Kind::extension)
}

/// A media type split into its type and subtype, with any parameters (`; charset=utf-8`) and
/// the spaces around it cut off, **not** changed to lower case (nothing here can make a new
/// string; compare with `eq_ignore_ascii_case`). `None` if there is no `/` or either side is
/// empty or holds a space.
///
/// This is deliberately lenient (it is for reading what a server said); [`valid_type`] is the
/// strict check.
pub fn essence(media_type: &str) -> Option<(&str, &str)> {
    // `split(';').next()` is the part before the first semicolon (`split` always has a first
    // part), and `trim` cuts the spaces and tabs round it.
    let main = media_type.split(';').next()?.trim_matches([' ', '\t']);
    let (kind, sub) = main.split_once('/')?;
    let bad = |s: &str| s.is_empty() || s.contains(['/', ' ', '\t']);
    if bad(kind) || bad(sub) {
        return None;
    }
    Some((kind, sub))
}

/// Does `media_type` fit `pattern`? A pattern is a media type (`image/png`) or `type/*` for
/// every kind of that type (`image/*`). Case and parameters are ignored on both sides. A
/// pattern whose type is `*` (`*/*`) matches nothing: it is not a valid pattern
/// ([`valid_pattern`]).
pub fn matches(pattern: &str, media_type: &str) -> bool {
    let (Some((pk, ps)), Some((mk, ms))) = (essence(pattern), essence(media_type)) else {
        return false;
    };
    if pk == "*" || !pk.eq_ignore_ascii_case(mk) {
        return false;
    }
    ps == "*" || ps.eq_ignore_ascii_case(ms)
}

/// Is `s` exactly a media type by RFC 6838 section 4.2: `type/subtype`, each a "restricted
/// name" of 1 to 127 characters, the first a letter or digit and the rest letters, digits or
/// `! # $ & - ^ _ . +`? No parameters, no spaces, no wildcards, nothing but ASCII. For checking
/// what a manifest says it `opens` and what an app is asked to open.
pub fn valid_type(s: &str) -> bool {
    match s.split_once('/') {
        Some((kind, sub)) => restricted_name(kind) && restricted_name(sub),
        None => false,
    }
}

/// Is `s` a valid media type ([`valid_type`]) or `type/*` with a valid type? Never `*/png` or
/// `*/*`: an app that said it opens everything would defeat the point of saying.
pub fn valid_pattern(s: &str) -> bool {
    match s.split_once('/') {
        Some((kind, "*")) => restricted_name(kind),
        _ => valid_type(s),
    }
}

/// RFC 6838 section 4.2's `restricted-name`.
fn restricted_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    let Some((first, rest)) = bytes.split_first() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && rest.len() <= 126
        && rest.iter().all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(b))
}

/// Is a file of this media type plain text that Notepad can open? Every `text/*` type is, so is
/// every kind the table marks as text (JSON, XML, TOML, scripts), and so is any type with a
/// `+xml` or `+json` suffix (`application/atom+xml`: RFC 6839 says what is after the `+` is
/// the structure), even one the table has never heard of. Case and parameters are ignored.
pub fn is_text(media_type: &str) -> bool {
    let Some((kind, sub)) = essence(media_type) else {
        return false;
    };
    if kind.eq_ignore_ascii_case("text") {
        return true;
    }
    if let Some(found) = by_type(media_type) {
        return found.text;
    }
    let ends = |suffix: &str| {
        sub.len() > suffix.len()
            && sub
                .get(sub.len() - suffix.len()..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
    };
    ends("+xml") || ends("+json")
}
