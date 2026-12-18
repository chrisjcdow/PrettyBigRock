// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What the network commands print, and the parts of `fetch` that are plain computation
//! (docs/design/0038-network-stack.md, section 10).
//!
//! - `net` shows the cards, the machine's addresses, its routes and its DNS servers, as
//!   `pbr.sysinfo` reports them ([`net`]).
//! - `ping HOST [COUNT]` sends echo requests through the shell's grant of the network
//!   (`pbr.network`) and shows each answer ([`ping_line`], [`ping_summary`]).
//! - `lookup NAME` shows a name's addresses ([`lookup`]).
//! - `fetch URL` makes a plain TCP connection and sends an HTTP/1.0 request ([`Url`],
//!   [`request`], [`Head`]); note 0039's HTTP replaces it.
//!
//! An *address* names a machine on a network: IPv4's are four numbers (`10.0.2.15`), IPv6's
//! eight groups of hexadecimal (`fe80::5054:ff:fe12:3456`, where `::` stands for a run of
//! zeros). A *prefix length* (`/24`) says how many of the leading bits name the network rather
//! than the machine. A *route* says where packets for a network go: straight to the machine
//! (`direct`, when it is on the same network) or to a *router* that passes them on; the
//! *default* route (`0.0.0.0/0`, `::/0`) is for everywhere else. *DNS servers* turn names into
//! addresses.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use pbr_interfaces::pbr_sysinfo::{Address, NetworkAddress, NetworkCard, Route};

/// How many echo requests `ping` sends if not told.
pub const PING_COUNT: u32 = 4;
/// The most `ping` sends.
pub const MAX_PING_COUNT: u32 = 100;
/// The longest host name (DNS's limit).
pub const MAX_HOST: usize = 253;
/// The longest URL `fetch` takes.
pub const MAX_URL: usize = 2048;

/// An address as the interfaces carry it (`v6`, and 16 bytes of which IPv4 uses the first 4),
/// as Rust's.
pub fn ip(v6: bool, bytes: [u8; 16]) -> IpAddr {
    if v6 {
        IpAddr::V6(Ipv6Addr::from(bytes))
    } else {
        IpAddr::V4(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]))
    }
}

/// Rust's address as the interfaces carry it: whether it is IPv6, and its 16 bytes.
pub fn bytes(ip: IpAddr) -> (bool, [u8; 16]) {
    match ip {
        IpAddr::V4(v4) => {
            let mut b = [0u8; 16];
            b[..4].copy_from_slice(&v4.octets());
            (false, b)
        }
        IpAddr::V6(v6) => (true, v6.octets()),
    }
}

/// `pbr.sysinfo`'s address, as Rust's.
fn sys(a: &Address) -> IpAddr {
    ip(a.v6, a.bytes)
}

/// A hardware address as people write it: `52:54:00:12:34:56`.
fn mac(m: &[u8; 6]) -> String {
    let mut out = String::new();
    for (i, b) in m.iter().enumerate() {
        let _ = write!(out, "{}{b:02x}", if i == 0 { "" } else { ":" });
    }
    out
}

/// A card's line: its number, what it is, its hardware address and its link.
fn card_line(n: usize, c: &NetworkCard) -> String {
    let link = match (c.up, c.megabits) {
        (false, _) => String::from("no link"),
        (true, 0) => String::from("link up"),
        (true, m) if m >= 1000 && m % 1000 == 0 => format!("link up at {} Gbit/s", m / 1000),
        (true, m) => format!("link up at {m} Mbit/s"),
    };
    format!("Card {n}: {}, {}, {link}\n", c.model, mac(&c.mac))
}

/// What `net` prints.
pub fn net(
    cards: &[NetworkCard],
    addresses: &[NetworkAddress],
    routes: &[Route],
    dns: &[Address],
) -> String {
    if cards.is_empty() {
        return String::from("This computer has no network card that PrettyBigRock can use.\n");
    }
    let mut out = String::new();
    for (n, c) in cards.iter().enumerate() {
        out += &card_line(n, c);
        let mine: Vec<&NetworkAddress> =
            addresses.iter().filter(|a| usize::from(a.card) == n).collect();
        if mine.is_empty() {
            out += "  no addresses yet\n";
        }
        for a in mine {
            let mut notes = Vec::new();
            if a.tentative {
                notes.push("being checked");
            }
            if a.deprecated {
                notes.push("no longer used for new connections");
            }
            if a.temporary {
                notes.push("temporary");
            }
            let _ = write!(out, "  {}/{}", sys(&a.address), a.prefix_len);
            if !notes.is_empty() {
                let _ = write!(out, " ({})", notes.join(", "));
            }
            out.push('\n');
        }
    }
    if !routes.is_empty() {
        out += "Routes:\n";
        let lines: Vec<(String, String)> = routes
            .iter()
            .map(|r| {
                let dest = sys(&r.destination);
                let to = if r.prefix_len == 0 {
                    String::from(if dest.is_ipv6() { "default (IPv6)" } else { "default (IPv4)" })
                } else {
                    format!("{dest}/{}", r.prefix_len)
                };
                let how = if r.direct {
                    format!("card {}, direct", r.card)
                } else {
                    format!("card {}, through {}", r.card, sys(&r.router))
                };
                (to, how)
            })
            .collect();
        let width = lines.iter().map(|(to, _)| to.chars().count()).max().unwrap_or(0);
        for (to, how) in lines {
            let _ = writeln!(out, "  {to:width$}  {how}");
        }
    }
    let servers: Vec<String> = dns.iter().map(|a| format!("{}", sys(a))).collect();
    if servers.is_empty() {
        out += "DNS servers: none yet\n";
    } else {
        let _ = writeln!(out, "DNS servers: {}", servers.join(", "));
    }
    out
}

/// What `lookup` prints for `name`'s addresses.
pub fn lookup(name: &str, addresses: &[IpAddr]) -> String {
    let mut out = format!("{name}:\n");
    for a in addresses {
        let _ = writeln!(out, "  {a}");
    }
    out
}

/// A round trip in milliseconds, to the microsecond: `4.152 ms`.
pub fn millis(ns: u64) -> String {
    let us = ns / 1000;
    format!("{}.{:03} ms", us / 1000, us % 1000)
}

/// One answer, or its absence, as `ping` prints it.
pub fn ping_line(to: IpAddr, answer: Result<u64, &str>) -> String {
    match answer {
        Ok(ns) => format!("Answer from {to}: {}\n", millis(ns)),
        Err(why) => format!("No answer from {to}: {why}\n"),
    }
}

/// `ping`'s last line: how many were sent and answered, and how long the answers took.
pub fn ping_summary(sent: u32, times: &[u64]) -> String {
    let mut out = format!("{sent} sent, {} answered", times.len());
    if let (Some(min), Some(max)) = (times.iter().min(), times.iter().max()) {
        let average = times.iter().sum::<u64>() / times.len() as u64;
        let _ = write!(
            out,
            "; fastest {}, average {}, slowest {}",
            millis(*min),
            millis(average),
            millis(*max)
        );
    }
    out.push('\n');
    out
}

/// A URL `fetch` can follow: `http://` or `https://`, then `HOST[:PORT][/PATH]`, or the same
/// without a scheme (plain HTTP).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    /// `https://`: over TLS (note 0039).
    pub secure: bool,
    /// A name or an address (an IPv6 address without its brackets).
    pub host: String,
    /// The TCP port (80, or 443 for https, if the URL doesn't say).
    pub port: u16,
    /// From the first `/`; `/` if there was none.
    pub path: String,
}

impl Url {
    /// Reads a URL, or says what is wrong with it.
    pub fn parse(text: &str) -> Result<Url, &'static str> {
        let (secure, rest) = if let Some((scheme, rest)) = text.split_once("://") {
            match scheme.to_ascii_lowercase().as_str() {
                "http" => (false, rest),
                "https" => (true, rest),
                _ => return Err("only http:// and https:// URLs can be fetched"),
            }
        } else {
            (false, text)
        };
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        if authority.contains('@') {
            return Err("a URL with a user name in it isn't fetched");
        }
        // `[v6]:port` or `[v6]`; otherwise `host:port` or `host`.
        let (host, port) = if let Some(inside) = authority.strip_prefix('[') {
            let (host, after) = inside.split_once(']').ok_or("an IPv6 address's ] is missing")?;
            let port = match after {
                "" => None,
                p => Some(p.strip_prefix(':').ok_or("something follows the IPv6 address")?),
            };
            if host.parse::<Ipv6Addr>().is_err() {
                return Err("that isn't an IPv6 address inside the [ ]");
            }
            (host, port)
        } else {
            match authority.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (authority, None),
            }
        };
        if host.is_empty() {
            return Err("the URL has no host");
        }
        if host.len() > MAX_HOST {
            return Err("the host's name is too long");
        }
        let port = match port {
            None if secure => 443,
            None => 80,
            Some(p) => match p.parse::<u16>() {
                Ok(n) if n != 0 && p.bytes().all(|b| b.is_ascii_digit()) => n,
                _ => return Err("the port must be a number from 1 to 65535"),
            },
        };
        // A path goes into the request line as it is: no spaces or control characters, which
        // would break the request apart.
        if path.bytes().any(|b| b <= b' ' || b == 0x7f) {
            return Err("the path has spaces or control characters in it");
        }
        Ok(Url { secure, host: String::from(host), port, path: String::from(path) })
    }

    /// The `Host` header's value: the host, bracketed if an IPv6 address, and the port unless
    /// it is the scheme's own (80, or 443 for https).
    fn host_header(&self) -> String {
        let host =
            if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        let default = if self.secure { 443 } else { 80 };
        if self.port == default { host } else { format!("{host}:{}", self.port) }
    }
}

/// The HTTP/1.0 request `fetch` sends: HTTP/1.0, so the server ends the connection when it has
/// sent everything and no chunked encoding is needed to find the end.
pub fn request(url: &Url) -> String {
    format!(
        "GET {} HTTP/1.0\r\nHost: {}\r\nUser-Agent: PrettyBigRock-shell\r\nAccept: */*\r\n\
         Connection: close\r\n\r\n",
        url.path,
        url.host_header()
    )
}

/// The start of an HTTP response: its status and headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    /// The status line, as sent (`HTTP/1.1 200 OK`).
    pub status_line: String,
    /// The status code (`200`).
    pub status: u16,
    /// The headers, in order.
    pub headers: Vec<(String, String)>,
    /// How many bytes of what arrived the head took, blank line included: the body follows.
    pub len: usize,
}

impl Head {
    /// Reads the head from the start of what arrived: `Ok(None)` if the blank line ending it
    /// hasn't come yet.
    pub fn parse(bytes: &[u8]) -> Result<Option<Head>, &'static str> {
        let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
            return Ok(None);
        };
        let text =
            core::str::from_utf8(&bytes[..end]).map_err(|_| "the response's head isn't text")?;
        let mut lines = text.split("\r\n");
        let status_line = lines.next().unwrap_or_default();
        let mut parts = status_line.splitn(3, ' ');
        let version = parts.next().unwrap_or_default();
        let code = parts.next().unwrap_or_default();
        if !version.starts_with("HTTP/1.") || code.len() != 3 {
            return Err("that isn't an HTTP response");
        }
        let status = code.parse::<u16>().map_err(|_| "that isn't an HTTP response")?;
        let mut headers = Vec::new();
        for line in lines {
            let (name, value) = line.split_once(':').ok_or("a header is malformed")?;
            headers.push((String::from(name.trim()), String::from(value.trim())));
        }
        Ok(Some(Head { status_line: String::from(status_line), status, headers, len: end + 4 }))
    }

    /// A header's value, by name (which isn't case-sensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// The most of a body `fetch` shows; past that it says only how much came.
pub const SHOW_BODY: usize = 4096;

/// What `fetch` prints once the server has finished: the head, the body if it is short text,
/// and how much came how fast.
pub fn fetched(head: &Head, body: &[u8], total: u64, ns: u64) -> String {
    let mut out = format!("{}\n", head.status_line);
    for key in ["Content-Type", "Content-Length", "Server", "Location"] {
        if let Some(v) = head.header(key) {
            let _ = writeln!(out, "{key}: {v}");
        }
    }
    if total as usize <= SHOW_BODY
        && let Ok(text) = core::str::from_utf8(body)
        && !text.is_empty()
    {
        out.push('\n');
        out += text;
        if !text.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
    }
    let _ = writeln!(out, "{} of body in {}", crate::format::size(total), rate(total, ns));
    out
}

/// How long `ns` was, and how fast `bytes` came in it.
fn rate(bytes: u64, ns: u64) -> String {
    let ms = ns / 1_000_000;
    let time = if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{}.{} s", ms / 1000, (ms % 1000) / 100)
    };
    if ns == 0 || bytes == 0 {
        return time;
    }
    // Bytes a second, without overflowing for any download that fits a u64.
    let per_second = (u128::from(bytes) * 1_000_000_000 / u128::from(ns)) as u64;
    format!("{time} ({}/s)", crate::format::size(per_second))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(a: IpAddr) -> Address {
        let (v6, bytes) = bytes(a);
        Address { v6, bytes, scope: 0 }
    }

    fn v4(a: [u8; 4]) -> Address {
        address(IpAddr::V4(Ipv4Addr::from(a)))
    }

    fn v6(text: &str) -> Address {
        address(IpAddr::V6(text.parse().unwrap()))
    }

    fn card(model: &str, up: bool, megabits: u32) -> NetworkCard {
        NetworkCard { model: model.into(), mac: [0x52, 0x54, 0, 0x12, 0x34, 0x56], up, megabits }
    }

    fn addr(card: u8, a: Address, prefix_len: u8) -> NetworkAddress {
        NetworkAddress {
            card,
            address: a,
            prefix_len,
            tentative: false,
            deprecated: false,
            temporary: false,
        }
    }

    #[test]
    fn net_shows_cards_addresses_routes_and_dns() {
        let mut temp = addr(0, v6("fec0::1234"), 64);
        temp.temporary = true;
        let mut checking = addr(0, v6("fe80::5054:ff:fe12:3456"), 64);
        checking.tentative = true;
        let routes = [
            Route {
                card: 0,
                destination: v4([10, 0, 2, 0]),
                prefix_len: 24,
                direct: true,
                router: v4([0, 0, 0, 0]),
            },
            Route {
                card: 0,
                destination: v4([0, 0, 0, 0]),
                prefix_len: 0,
                direct: false,
                router: v4([10, 0, 2, 2]),
            },
            Route {
                card: 0,
                destination: v6("::"),
                prefix_len: 0,
                direct: false,
                router: v6("fe80::2"),
            },
        ];
        let text = net(
            &[card("Intel 82540EM", true, 1000), card("Spare", false, 0)],
            &[addr(0, v4([10, 0, 2, 15]), 24), temp, checking],
            &routes,
            &[v4([10, 0, 2, 3]), v6("fec0::3")],
        );
        assert_eq!(
            text,
            "Card 0: Intel 82540EM, 52:54:00:12:34:56, link up at 1 Gbit/s\n\
             \x20 10.0.2.15/24\n\
             \x20 fec0::1234/64 (temporary)\n\
             \x20 fe80::5054:ff:fe12:3456/64 (being checked)\n\
             Card 1: Spare, 52:54:00:12:34:56, no link\n\
             \x20 no addresses yet\n\
             Routes:\n\
             \x20 10.0.2.0/24     card 0, direct\n\
             \x20 default (IPv4)  card 0, through 10.0.2.2\n\
             \x20 default (IPv6)  card 0, through fe80::2\n\
             DNS servers: 10.0.2.3, fec0::3\n"
        );
    }

    #[test]
    fn net_without_cards_or_dns() {
        assert_eq!(
            net(&[], &[], &[], &[]),
            "This computer has no network card that PrettyBigRock can use.\n"
        );
        let text = net(&[card("Virtual", true, 0)], &[], &[], &[]);
        assert_eq!(
            text,
            "Card 0: Virtual, 52:54:00:12:34:56, link up\n  no addresses yet\nDNS servers: none yet\n"
        );
    }

    #[test]
    fn lookup_and_ping_lines() {
        assert_eq!(
            lookup("localhost", &["127.0.0.1".parse().unwrap(), "::1".parse().unwrap()]),
            "localhost:\n  127.0.0.1\n  ::1\n"
        );
        let to = IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2));
        assert_eq!(ping_line(to, Ok(4_152_345)), "Answer from 10.0.2.2: 4.152 ms\n");
        assert_eq!(
            ping_line(to, Err("no answer in 1 s")),
            "No answer from 10.0.2.2: no answer in 1 s\n"
        );
        assert_eq!(ping_summary(3, &[]), "3 sent, 0 answered\n");
        assert_eq!(
            ping_summary(4, &[1_000_000, 3_000_000, 2_000_000]),
            "4 sent, 3 answered; fastest 1.000 ms, average 2.000 ms, slowest 3.000 ms\n"
        );
    }

    fn url(host: &str, port: u16, path: &str) -> Url {
        Url { secure: false, host: host.into(), port, path: path.into() }
    }

    #[test]
    fn urls() {
        assert_eq!(Url::parse("example.com"), Ok(url("example.com", 80, "/")));
        assert_eq!(
            Url::parse("HTTP://example.com:8080/a/b?c=d"),
            Ok(url("example.com", 8080, "/a/b?c=d"))
        );
        assert_eq!(Url::parse("http://10.0.2.2:7007"), Ok(url("10.0.2.2", 7007, "/")));
        assert_eq!(Url::parse("http://[::1]:8000/x"), Ok(url("::1", 8000, "/x")));
        assert_eq!(Url::parse("[fe80::1]"), Ok(url("fe80::1", 80, "/")));
        let secure = Url { secure: true, ..url("example.com", 443, "/") };
        assert_eq!(Url::parse("https://example.com"), Ok(secure.clone()));
        assert_eq!(secure.host_header(), "example.com");
        assert_eq!(Url::parse("https://example.com:8443/"), Ok(Url { port: 8443, ..secure }));
        for bad in [
            "ftp://example.com",
            "http://",
            "http://:80/",
            "http://a:0",
            "http://a:65536",
            "http://a:+80",
            "http://a:x",
            "http://user@a/",
            "http://[::1/",
            "http://[nonsense]/",
            "http://[::1]x/",
            "http://a/b c",
        ] {
            assert!(Url::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_request() {
        assert_eq!(
            request(&url("example.com", 80, "/")),
            "GET / HTTP/1.0\r\nHost: example.com\r\nUser-Agent: PrettyBigRock-shell\r\n\
             Accept: */*\r\nConnection: close\r\n\r\n"
        );
        assert!(request(&url("::1", 8000, "/x")).contains("\r\nHost: [::1]:8000\r\n"));
    }

    #[test]
    fn response_heads() {
        assert_eq!(Head::parse(b"HTTP/1.0 200 OK\r\nServer: x\r\n"), Ok(None));
        let reply =
            b"HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\ncontent-length: 2\r\n\r\nno";
        let head = Head::parse(reply).unwrap().unwrap();
        assert_eq!(head.status, 404);
        assert_eq!(head.status_line, "HTTP/1.1 404 Not Found");
        assert_eq!(head.header("Content-Length"), Some("2"));
        assert_eq!(&reply[head.len..], b"no");
        assert!(Head::parse(b"SSH-2.0-OpenSSH\r\n\r\n").is_err());
        assert!(Head::parse(b"HTTP/1.0 200 OK\r\nno colon\r\n\r\n").is_err());
    }

    #[test]
    fn what_fetch_prints() {
        let head =
            Head::parse(b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\nX-Other: y\r\n\r\n")
                .unwrap()
                .unwrap();
        assert_eq!(
            fetched(&head, b"hello", 5, 2_000_000),
            "HTTP/1.0 200 OK\nContent-Type: text/plain\n\nhello\n\n5 bytes of body in 2 ms (2.4 KB/s)\n"
        );
        let big = fetched(&head, &[], 10 * 1024 * 1024, 2_500_000_000);
        assert!(big.ends_with("10 MB of body in 2.5 s (4 MB/s)\n"), "{big}");
    }
}
