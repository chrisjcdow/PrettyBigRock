// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! An HTTP/1.1 client's side of the conversation (RFC 9110 and 9112; note 0039, section 5).
//!
//! **HTTP** is how a web page is asked for: the client sends a request (`GET /page HTTP/1.1`,
//! then headers such as `Host`), and the server answers with a status line (`HTTP/1.1 200 OK`),
//! headers, and the page itself, the *body*. How the body's end is known is the subtle part:
//! by a `Content-Length` header, by **chunked** transfer coding (the body sent in pieces, each
//! after its length in hexadecimal, ending with a piece of length 0), or by the server closing
//! the connection.
//!
//! Like `lib/net` and `lib/tls`, this is **sans-I/O**: [`request`] writes a request's bytes,
//! and a [`Response`] is given the bytes that arrive and hands back the body as it goes, so a
//! download of any size uses fixed memory and the code is tested without a network. Limits
//! (headers at most 64 KiB and 100 lines) keep a hostile server from making it use more.
//! [`redirect`] works out where a 3xx answer points, refusing to go from https to http.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// The most the status line and headers together may be.
pub const MAX_HEAD: usize = 64 * 1024;
/// The most header lines.
pub const MAX_HEADERS: usize = 100;
/// The most redirects followed for one fetch.
pub const MAX_REDIRECTS: usize = 10;
/// The longest chunk-size line (the size in hexadecimal, and any extensions).
const MAX_CHUNK_LINE: usize = 1024;

/// What can be wrong with a response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The status line and headers are longer than [`MAX_HEAD`] or [`MAX_HEADERS`].
    HeadTooLarge,
    /// The status line or a header can't be read.
    BadHead,
    /// `Content-Length` and chunked coding both, two different lengths, an unknown transfer
    /// coding, or a chunk that can't be read (RFC 9112, 6.3, says to refuse each).
    BadFraming,
    /// The connection ended before the body did.
    Truncated,
}

/// A URL this client can follow: `http://` or `https://`, a host, a port and a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    /// Over TLS.
    pub secure: bool,
    /// A name, or an address (an IPv6 address without its brackets).
    pub host: String,
    /// The port (80 or 443 when the URL doesn't say).
    pub port: u16,
    /// From the first `/` (with any query), `/` if there was none; never the `#fragment`.
    pub path: String,
}

impl Url {
    /// Reads an absolute URL (`http://host[:port][/path]`, or `https://`).
    pub fn parse(text: &str) -> Option<Url> {
        let (scheme, rest) = text.split_once("://")?;
        let secure = match scheme.to_ascii_lowercase().as_str() {
            "http" => false,
            "https" => true,
            _ => return None,
        };
        let rest = rest.split('#').next().unwrap_or("");
        let (authority, path) = match rest.find(['/', '?']) {
            Some(i) if rest.as_bytes()[i] == b'?' => {
                (&rest[..i], alloc::format!("/{}", &rest[i..]))
            }
            Some(i) => (&rest[..i], rest[i..].to_string()),
            None => (rest, String::from("/")),
        };
        if authority.contains('@') || path.bytes().any(|b| b <= b' ' || b == 0x7f) {
            return None;
        }
        let (host, port) = if let Some(inside) = authority.strip_prefix('[') {
            let (h, after) = inside.split_once(']')?;
            h.parse::<core::net::Ipv6Addr>().ok()?;
            // Only a port may follow the bracket.
            (h, if after.is_empty() { None } else { Some(after.strip_prefix(':')?) })
        } else {
            let (h, port) = match authority.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (authority, None),
            };
            // What a host name or an IPv4 address is made of. The host is written into the
            // request, where anything else (a line break above all) could change its meaning.
            if !h.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_')) {
                return None;
            }
            (h, port)
        };
        if host.is_empty() || host.len() > 253 {
            return None;
        }
        let port = match port {
            None | Some("") => {
                if secure {
                    443
                } else {
                    80
                }
            }
            Some(p) if p.bytes().all(|b| b.is_ascii_digit()) => {
                p.parse::<u16>().ok().filter(|n| *n != 0)?
            }
            Some(_) => return None,
        };
        Some(Url { secure, host: host.to_ascii_lowercase(), port, path })
    }

    /// The `Host` header's value: the host (bracketed if IPv6), and the port unless it is the
    /// scheme's own.
    pub fn authority(&self) -> String {
        let host = if self.host.contains(':') {
            alloc::format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let default = if self.secure { 443 } else { 80 };
        if self.port == default { host } else { alloc::format!("{host}:{}", self.port) }
    }

    /// The URL written out again.
    pub fn text(&self) -> String {
        alloc::format!(
            "{}://{}{}",
            if self.secure { "https" } else { "http" },
            self.authority(),
            self.path
        )
    }
}

/// A GET request (or HEAD, if `head`) for `url`, HTTP/1.1, asking the server to close the
/// connection when it has answered, and to send the body uncompressed.
pub fn request(url: &Url, head: bool) -> String {
    alloc::format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: PrettyBigRock\r\nAccept: */*\r\n\
         Accept-Encoding: identity\r\nConnection: close\r\n\r\n",
        if head { "HEAD" } else { "GET" },
        url.path,
        url.authority()
    )
}

/// Where a redirect from `from` to `location` (a Location header's value) goes, if it may be
/// followed: an absolute URL, or one relative to `from` (RFC 3986, 5.2: `//host/path`, `/path`,
/// a path relative to `from`'s folder, or only a `?query`). Never from https to plain http, nor
/// to plain http on another port than web servers use or `from`'s own (note 0039, section 5):
/// the things that listen there, on this machine or its network, trust whoever can reach them, and
/// a site mustn't be able to make us ask them for something.
pub fn redirect(from: &Url, location: &str) -> Option<Url> {
    // Spaces, which a URL can't have but sites send, are written as browsers write them. What
    // couldn't be read (see `parse_head`) can't be asked for.
    let location = location.trim().replace(' ', "%20");
    let location = location.as_str();
    if location.contains('\u{fffd}') {
        return None;
    }
    // Absolute if it starts with a scheme (RFC 3986, 3.1): `mailto:someone` is, and isn't a page
    // of this site; `/login?next=https://…` isn't, as its first colon comes later.
    let absolute = location.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    });
    let to = if absolute {
        Url::parse(location)?
    } else if let Some(rest) = location.strip_prefix("//") {
        Url::parse(&alloc::format!("{}://{rest}", if from.secure { "https" } else { "http" }))?
    } else {
        let location = location.split('#').next()?;
        // The page's own path, without its query, which may hold a `/` too.
        let page = from.path.split('?').next()?;
        let path = if location.is_empty() {
            from.path.clone()
        } else if location.starts_with('/') {
            without_dots(location)
        } else if location.starts_with('?') {
            alloc::format!("{page}{location}")
        } else {
            let folder = &page[..page.rfind('/').map_or(0, |i| i + 1)];
            without_dots(&alloc::format!("{folder}{location}"))
        };
        Url { path, ..from.clone() }
    };
    if to.path.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return None;
    }
    if !to.secure && (from.secure || to.port != 80 && to.port != from.port) {
        return None;
    }
    Some(to)
}

/// `path` (which starts with `/`, and may have a query) with its `.` and `..` segments worked
/// out (RFC 3986, 5.2.4): `/a/b/../c` is `/a/c`. A `..` at the top stays at the top.
fn without_dots(path: &str) -> String {
    let (path, query) = path.split_at(path.find('?').unwrap_or(path.len()));
    let mut kept: Vec<&str> = Vec::new();
    let mut segments = path.strip_prefix('/').unwrap_or(path).split('/').peekable();
    while let Some(segment) = segments.next() {
        let dots = matches!(segment, "." | "..");
        if segment == ".." {
            kept.pop();
        } else if !dots {
            kept.push(segment);
        }
        // `/a/.` and `/a/b/..` are the folder `/a/`, with its slash.
        if dots && segments.peek().is_none() {
            kept.push("");
        }
    }
    alloc::format!("/{}{query}", kept.join("/"))
}

/// How the body's end is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Framing {
    /// This many bytes still to come.
    Length(u64),
    /// Chunked: reading a chunk's size line, or `n` bytes of a chunk, or the CRLF after one,
    /// or the trailer lines after the last.
    ChunkSize,
    ChunkData(u64),
    ChunkEnd,
    Trailers,
    /// Until the connection ends.
    UntilClose,
    /// No body (HEAD, 204, 304), or the body has ended.
    Done,
}

/// The status line and headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    /// The status code (200, 301, 404…).
    pub status: u16,
    /// The reason phrase ("OK").
    pub reason: String,
    /// Each header's name (lower case) and value (trimmed).
    pub headers: Vec<(String, String)>,
}

impl Head {
    /// A header's value (the first, if there are several).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// A response being read.
pub struct Response {
    head_bytes: Vec<u8>,
    /// How many bytes of interim answers (1xx) came before this one.
    interim: usize,
    head: Option<Head>,
    framing: Framing,
    /// Bytes of a chunk-size or trailer line not yet complete.
    line: Vec<u8>,
    /// Trailer lines so far, and their bytes, which have the head's limits.
    trailers: (usize, usize),
    /// What was wrong, once something was: the answer to everything after.
    failed: Option<Error>,
    /// Whether the request was HEAD.
    asked_head: bool,
    /// The body's bytes so far.
    pub body_len: u64,
}

impl Response {
    /// A response to a request that was HEAD if `head`.
    pub fn new(head: bool) -> Response {
        Response {
            head_bytes: Vec::new(),
            interim: 0,
            head: None,
            framing: Framing::Done,
            line: Vec::new(),
            trailers: (0, 0),
            failed: None,
            asked_head: head,
            body_len: 0,
        }
    }

    /// The status line and headers, once they have arrived.
    pub fn head(&self) -> Option<&Head> {
        self.head.as_ref()
    }

    /// Whether the whole response has arrived (the body's end known and reached).
    pub fn done(&self) -> bool {
        self.head.is_some() && self.framing == Framing::Done
    }

    /// Takes bytes that arrived; the body's bytes among them go to `body`, in order. An error is
    /// final: what is left can't be told apart into head, body and rubbish.
    pub fn receive(&mut self, data: &[u8], body: &mut dyn FnMut(&[u8])) -> Result<(), Error> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        let answer = self.take(data, body);
        self.failed = answer.err();
        answer
    }

    fn take(&mut self, data: &[u8], body: &mut dyn FnMut(&[u8])) -> Result<(), Error> {
        if self.head.is_none() {
            let before = self.head_bytes.len();
            self.head_bytes.extend_from_slice(data);
            let mut from = before;
            let (head, old) = loop {
                let end = find_end(&self.head_bytes, from);
                // A line that ends with a newline alone: refused as soon as it is seen, or the
                // blank line looked for would never come. (Only within the limit, so that it
                // doesn't matter how the bytes arrive.)
                let left = MAX_HEAD.saturating_sub(self.interim);
                let upto = end.unwrap_or(self.head_bytes.len()).min(left);
                let lines = &self.head_bytes[from.saturating_sub(1).min(upto)..upto];
                if lines.first() == Some(&b'\n') && from == 0
                    || lines.windows(2).any(|w| w[1] == b'\n' && w[0] != b'\r')
                {
                    return Err(Error::BadHead);
                }
                if self.interim + end.unwrap_or(self.head_bytes.len()) > MAX_HEAD {
                    return Err(Error::HeadTooLarge);
                }
                let Some(end) = end else { return Ok(()) };
                let rest = self.head_bytes.split_off(end);
                let bytes = core::mem::replace(&mut self.head_bytes, rest);
                let head = parse_head(&bytes)?;
                // An interim answer (100 Continue, 103 Early Hints) is only news: the real one
                // follows (RFC 9110, 15.2). All of them together count towards the head's
                // limit, so a server can't send them for ever. (101 would change protocols,
                // which is never asked for.)
                if head.status / 100 != 1 || head.status == 101 {
                    break (head, bytes.starts_with(b"HTTP/1.0"));
                }
                self.interim += end;
                from = 0;
            };
            self.framing = framing(&head, old, self.asked_head)?;
            self.head = Some(head);
            // What came after the head is the start of the body.
            let after_head = core::mem::take(&mut self.head_bytes);
            return self.body(&after_head, body);
        }
        self.body(data, body)
    }

    /// The connection has ended: fine if the body was read to the end (or ends with it).
    pub fn end(&mut self) -> Result<(), Error> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        match (self.head.is_some(), self.framing) {
            (true, Framing::Done) => Ok(()),
            (true, Framing::UntilClose) => {
                self.framing = Framing::Done;
                Ok(())
            }
            _ => Err(Error::Truncated),
        }
    }

    fn body(&mut self, mut data: &[u8], out: &mut dyn FnMut(&[u8])) -> Result<(), Error> {
        while !data.is_empty() {
            match self.framing {
                Framing::Done => return Ok(()), // anything after the end is ignored
                Framing::UntilClose => {
                    self.give(data, out);
                    return Ok(());
                }
                Framing::Length(left) => {
                    let n = (left.min(data.len() as u64)) as usize;
                    self.give(&data[..n], out);
                    data = &data[n..];
                    self.framing = if left == n as u64 {
                        Framing::Done
                    } else {
                        Framing::Length(left - n as u64)
                    };
                }
                Framing::ChunkData(left) => {
                    let n = (left.min(data.len() as u64)) as usize;
                    self.give(&data[..n], out);
                    data = &data[n..];
                    self.framing = if left == n as u64 {
                        Framing::ChunkEnd
                    } else {
                        Framing::ChunkData(left - n as u64)
                    };
                }
                Framing::ChunkSize | Framing::ChunkEnd | Framing::Trailers => {
                    let Some(nl) = data.iter().position(|b| *b == b'\n') else {
                        self.line.extend_from_slice(data);
                        // After a chunk only its CRLF may come: anything else is wrong now,
                        // not when a newline finally arrives.
                        let bad_end = self.framing == Framing::ChunkEnd && self.line != b"\r";
                        if self.line.len() > MAX_CHUNK_LINE || bad_end {
                            return Err(Error::BadFraming);
                        }
                        return Ok(());
                    };
                    self.line.extend_from_slice(&data[..nl]);
                    data = &data[nl + 1..];
                    // (The same limit as above, so that it doesn't matter how a line arrives.)
                    if self.line.len() > MAX_CHUNK_LINE {
                        return Err(Error::BadFraming);
                    }
                    let line = core::mem::take(&mut self.line);
                    let line = line.strip_suffix(b"\r").unwrap_or(&line);
                    self.framing = match self.framing {
                        Framing::ChunkEnd if line.is_empty() => Framing::ChunkSize,
                        Framing::ChunkEnd => return Err(Error::BadFraming),
                        Framing::Trailers if line.is_empty() => Framing::Done,
                        Framing::Trailers => {
                            self.trailers.0 += 1;
                            self.trailers.1 += line.len();
                            if self.trailers.0 > MAX_HEADERS || self.trailers.1 > MAX_HEAD {
                                return Err(Error::HeadTooLarge);
                            }
                            Framing::Trailers
                        }
                        _ => match chunk_size(line)? {
                            0 => Framing::Trailers,
                            n => Framing::ChunkData(n),
                        },
                    };
                }
            }
        }
        Ok(())
    }

    fn give(&mut self, data: &[u8], out: &mut dyn FnMut(&[u8])) {
        if !data.is_empty() {
            self.body_len += data.len() as u64;
            out(data);
        }
    }
}

/// Where the head ends (just after its blank line), looking from a little before `from`.
fn find_end(b: &[u8], from: usize) -> Option<usize> {
    let start = from.saturating_sub(3);
    b[start..].windows(4).position(|w| w == b"\r\n\r\n").map(|i| start + i + 4)
}

/// The status line and headers (RFC 9112, sections 4 and 5).
fn parse_head(b: &[u8]) -> Result<Head, Error> {
    // Values and the status text may have bytes of no known encoding (RFC 9110, 5.5; old servers
    // write Latin-1): each that isn't UTF-8 becomes U+FFFD, the mark for "unreadable".
    let text = String::from_utf8_lossy(b);
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or(Error::BadHead)?;
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().ok_or(Error::BadHead)?;
    let code = parts.next().ok_or(Error::BadHead)?;
    let reason = parts.next().unwrap_or("");
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0")
        || code.len() != 3
        || !code.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(Error::BadHead);
    }
    // No control characters (a lone line break, an escape) in the status text or a value: they
    // have no meaning there (RFC 9110, 5.5), and both may be shown to a person in a terminal.
    let control = |s: &str| s.chars().any(|c| c.is_control() && c != '\t');
    if control(reason) {
        return Err(Error::BadHead);
    }
    let status: u16 = code.parse().map_err(|_| Error::BadHead)?;
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines.filter(|l| !l.is_empty()) {
        // A line that starts with white space goes on with the value before it: obsolete, but a
        // client must take it, as one space (RFC 9112, 5.2).
        if line.starts_with([' ', '\t']) {
            let (_, value) = headers.last_mut().ok_or(Error::BadHead)?;
            if control(line) {
                return Err(Error::BadHead);
            }
            value.push(' ');
            value.push_str(line.trim_matches([' ', '\t']));
            continue;
        }
        if headers.len() == MAX_HEADERS {
            return Err(Error::HeadTooLarge);
        }
        // White space before the colon is refused (5.1).
        let (name, value) = line.split_once(':').ok_or(Error::BadHead)?;
        if name.is_empty() || name.bytes().any(|b| b <= b' ' || b >= 0x7f) || control(value) {
            return Err(Error::BadHead);
        }
        headers.push((name.to_ascii_lowercase(), value.to_string()));
    }
    // (Trimmed last of all, as a fold may have put a space at either end.)
    for (_, value) in &mut headers {
        *value = value.trim_matches([' ', '\t']).to_string();
    }
    Ok(Head { status, reason: reason.to_string(), headers })
}

/// How the body's end will be known (RFC 9112, 6.3), in an answer that is HTTP/1.0 if `old`.
fn framing(head: &Head, old: bool, asked_head: bool) -> Result<Framing, Error> {
    if asked_head || head.status / 100 == 1 || head.status == 204 || head.status == 304 {
        return Ok(Framing::Done);
    }
    let lengths: Vec<&str> = head
        .headers
        .iter()
        .filter(|(n, _)| n == "content-length")
        .map(|(_, v)| v.as_str())
        .collect();
    let coding =
        head.headers.iter().filter(|(n, _)| n == "transfer-encoding").map(|(_, v)| v.as_str());
    let codings: Vec<String> =
        coding.flat_map(|v| v.split(',').map(|c| c.trim().to_ascii_lowercase())).collect();
    if !codings.is_empty() {
        // Only chunked, last (anything else would need decoding this client doesn't do), and
        // never with a Content-Length as well (a request-smuggling trick), nor in HTTP/1.0, which
        // doesn't have it (RFC 9112, 6.1).
        if codings.last().map(String::as_str) != Some("chunked")
            || codings.len() > 1
            || !lengths.is_empty()
            || old
        {
            return Err(Error::BadFraming);
        }
        return Ok(Framing::ChunkSize);
    }
    match lengths.as_slice() {
        [] => Ok(Framing::UntilClose),
        [first, rest @ ..] => {
            if rest.iter().any(|l| l != first)
                || first.is_empty()
                || !first.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(Error::BadFraming);
            }
            let n: u64 = first.parse().map_err(|_| Error::BadFraming)?;
            Ok(if n == 0 { Framing::Done } else { Framing::Length(n) })
        }
    }
}

/// A chunk-size line's size: hexadecimal, then optional extensions after `;` (ignored).
fn chunk_size(line: &[u8]) -> Result<u64, Error> {
    let hex = line.split(|b| *b == b';').next().unwrap_or(&[]);
    let hex = hex.trim_ascii();
    if hex.is_empty() || hex.len() > 15 || !hex.iter().all(u8::is_ascii_hexdigit) {
        return Err(Error::BadFraming);
    }
    let text = core::str::from_utf8(hex).map_err(|_| Error::BadFraming)?;
    u64::from_str_radix(text, 16).map_err(|_| Error::BadFraming)
}

#[cfg(test)]
mod tests;
