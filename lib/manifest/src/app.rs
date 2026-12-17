// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! App manifests (note 0017, section 4): the small text file, `apps/<name>.app`, beside each
//! app in the start-up archive, saying what it is and what it asks for.
//!
//! ```text
//! # apps/notes.app
//! title "Notes"
//! budget 16M
//! files documents read write
//! files pictures read
//! ```
//!
//! A manifest only *asks*; what the app gets is decided by [`crate::decide`], with the user's
//! rules. Anything unexpected refuses the whole manifest, and the app can't be launched.
//!
//! M6 adds the desktop's keys (note 0024, section 3): `windows`, `data`, `picker`, `sysinfo`,
//! `system`, `desktop`, `sandbox view` and `users welcome` ask for something; `hidden`, `icon NAME` and
//! `opens KIND...` are hints for the desktop and Files, which grant nothing. Since M8 (note
//! 0041, decision 8) `opens` names *media types* (`image/png`), or `type/*` for every kind of
//! one type (`text/*`), as `pbr_mime` checks them; the older extensions (`txt`) are refused.
//! M8 adds the network (note 0038, section 5): `network local` or `network internet`, and
//! `network listen PORT` for each port it accepts connections or datagrams on.

use crate::lines::{self, Limits, ReadError};
use crate::{Network, Place, Rights, is_name, size};
use alloc::string::String;
use alloc::vec::Vec;

/// The largest manifest.
pub const MAX_SIZE: usize = 4096;
/// The longest line.
pub const MAX_LINE: usize = 200;
/// The longest title, in bytes.
pub const MAX_TITLE: usize = 64;
/// The longest `args` value. The sandbox manager adds the launch's own arguments after it, and
/// a program can be given at most 3 KiB.
pub const MAX_ARGS: usize = 1024;
/// The most kinds of file one app may say it opens, and the longest such kind, in bytes
/// (`pbr.sandbox`'s `Kinds.opens`; long enough for
/// `application/vnd.openxmlformats-officedocument.wordprocessingml.document`).
pub const MAX_OPENS: usize = 16;
/// See [`MAX_OPENS`].
pub const MAX_KIND: usize = 96;

/// The smallest and largest budgets.
pub const MIN_BUDGET: u64 = 64 << 10;
/// See [`MIN_BUDGET`].
pub const MAX_BUDGET: u64 = 1 << 30;

const LIMITS: Limits = Limits { max_size: MAX_SIZE, max_line: MAX_LINE, quotes: true };

/// A parsed manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    /// The name people see.
    pub title: String,
    /// Its memory budget in bytes.
    pub budget: u64,
    /// The places it asks for, in the order asked, each once.
    pub places: Vec<(Place, Rights)>,
    /// Whether it asks for the user's whole tree.
    pub trusted: bool,
    /// Whether it asks for the session's terminal.
    pub terminal: bool,
    /// Arguments to start it with.
    pub args: String,
    /// `windows`: a `pbr.window` capability (note 0022).
    pub windows: bool,
    /// `data`: its own folder, `/Home/Apps/<app>` (note 0024, section 4).
    pub data: bool,
    /// `picker`: the file picker (note 0025).
    pub picker: bool,
    /// `sysinfo`: read-only system information (note 0026, section 3).
    pub sysinfo: bool,
    /// `system`: its windows may be system windows (note 0022, section 6).
    pub system: bool,
    /// `desktop`: it is the session's desktop.
    pub desktop: bool,
    /// `sandbox view`: a `pbr.sandbox` capability that may look at apps and take grants back
    /// (the permissions viewer).
    pub sandbox_view: bool,
    /// `users welcome`: a `pbr.users` capability for the Welcome window (note 0024, section
    /// 6a).
    pub users_welcome: bool,
    /// `screenshot`: it may capture the screen, once for each Print Screen press (the screenshot
    /// tool; docs/design/0040-pictures-screenshots-wallpapers.md, section 4). System apps only.
    pub screenshot: bool,
    /// `hidden`: not listed in the start menu or on the desktop.
    pub hidden: bool,
    /// `icon NAME`: which of the system's icons to show for it.
    pub icon: Option<String>,
    /// `opens KIND...`: the kinds of file it opens (`text/plain`, `image/*`), for "Open
    /// with...", in the manifest's order.
    pub opens: Vec<String>,
    /// `network local` or `network internet`: the network (note 0038, section 5).
    pub network: Option<Network>,
    /// `network listen PORT`, one line each: ports to accept connections or datagrams on.
    /// Only with `network local` or `internet`.
    pub listen: Vec<u16>,
}

/// What was wrong with a manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The file itself: too long, not text, a broken quote.
    Read(ReadError),
    /// A key that isn't one of the known keys.
    UnknownKey,
    /// A key given twice (or `files` for one place twice).
    Repeated,
    /// A value that's missing, malformed, or where none belongs.
    BadValue,
    /// A size outside what is allowed, or a title or arguments too long.
    OutOfRange,
    /// No `title` or `budget`.
    Missing,
}

impl From<ReadError> for Error {
    fn from(e: ReadError) -> Error {
        Error::Read(e)
    }
}

/// Sets `slot` once: a second time is [`Error::Repeated`].
fn once<T>(slot: &mut Option<T>, v: T) -> Result<(), Error> {
    if slot.is_some() {
        return Err(Error::Repeated);
    }
    *slot = Some(v);
    Ok(())
}

impl App {
    /// Parses a manifest.
    pub fn parse(text: &[u8]) -> Result<App, Error> {
        let (mut title, mut budget, mut args) = (None, None, None);
        let (mut trusted, mut terminal) = (None, None);
        // The keys that are just a word: each at most once.
        let (mut windows, mut data, mut picker, mut sysinfo) = (None, None, None, None);
        let (mut system, mut desktop, mut hidden, mut sandbox_view) = (None, None, None, None);
        let mut screenshot = None;
        let (mut icon, mut opens, mut users_welcome) = (None, None, None);
        let mut places: Vec<(Place, Rights)> = Vec::new();
        let (mut network, mut listen) = (None, Vec::new());
        for line in lines::read(text, LIMITS)? {
            match line.key {
                "network" => {
                    let w = line.plain_words()?;
                    match w.as_slice() {
                        ["listen", p] => {
                            let p = crate::port(p).ok_or(Error::BadValue)?;
                            if listen.contains(&p) {
                                return Err(Error::Repeated);
                            }
                            if listen.len() == crate::MAX_LISTEN {
                                return Err(Error::OutOfRange);
                            }
                            listen.push(p);
                        }
                        [level] => {
                            once(&mut network, Network::from_word(level).ok_or(Error::BadValue)?)?
                        }
                        _ => return Err(Error::BadValue),
                    }
                }
                "title" => {
                    let w = line.words()?;
                    let [t] = w.as_slice() else { return Err(Error::BadValue) };
                    if !t.quoted || t.text.trim().is_empty() {
                        return Err(Error::BadValue);
                    }
                    if t.text.len() > MAX_TITLE {
                        return Err(Error::OutOfRange);
                    }
                    once(&mut title, String::from(t.text))?;
                }
                "budget" => {
                    let w = line.plain_words()?;
                    let [s] = w.as_slice() else { return Err(Error::BadValue) };
                    let v = size(s).ok_or(Error::BadValue)?;
                    if !(MIN_BUDGET..=MAX_BUDGET).contains(&v) {
                        return Err(Error::OutOfRange);
                    }
                    once(&mut budget, v)?;
                }
                "files" => {
                    let w = line.plain_words()?;
                    let (place, rights) = w.split_first().ok_or(Error::BadValue)?;
                    let place = Place::from_word(place).ok_or(Error::BadValue)?;
                    let rights = Rights::parse(rights).ok_or(Error::BadValue)?;
                    if places.iter().any(|&(p, _)| p == place) {
                        return Err(Error::Repeated);
                    }
                    places.push((place, rights));
                }
                "trusted" | "terminal" | "windows" | "data" | "picker" | "sysinfo" | "system"
                | "desktop" | "hidden" | "screenshot" => {
                    if !line.rest.is_empty() {
                        return Err(Error::BadValue);
                    }
                    let slot = match line.key {
                        "trusted" => &mut trusted,
                        "terminal" => &mut terminal,
                        "windows" => &mut windows,
                        "data" => &mut data,
                        "picker" => &mut picker,
                        "sysinfo" => &mut sysinfo,
                        "system" => &mut system,
                        "desktop" => &mut desktop,
                        "screenshot" => &mut screenshot,
                        _ => &mut hidden,
                    };
                    once(slot, ())?;
                }
                // `sandbox view` is the only `sandbox` there is; later versions may add others
                // (launching only, say), so the word after it is required.
                "sandbox" => {
                    let w = line.plain_words()?;
                    if w.as_slice() != ["view"] {
                        return Err(Error::BadValue);
                    }
                    once(&mut sandbox_view, ())?;
                }
                // Likewise `users welcome`, the only `users` there is.
                "users" => {
                    let w = line.plain_words()?;
                    if w.as_slice() != ["welcome"] {
                        return Err(Error::BadValue);
                    }
                    once(&mut users_welcome, ())?;
                }
                "icon" => {
                    let w = line.plain_words()?;
                    let [name] = w.as_slice() else { return Err(Error::BadValue) };
                    if !is_name(name) {
                        return Err(Error::BadValue);
                    }
                    once(&mut icon, String::from(*name))?;
                }
                "opens" => {
                    let w = line.plain_words()?;
                    if w.is_empty() {
                        return Err(Error::BadValue);
                    }
                    if w.len() > MAX_OPENS {
                        return Err(Error::OutOfRange);
                    }
                    let mut kinds: Vec<String> = Vec::new();
                    for k in w {
                        // A media type or `type/*` by RFC 6838's grammar, in lower case (media
                        // types ignore case; one spelling keeps comparing them simple).
                        let lower = !k.bytes().any(|b| b.is_ascii_uppercase());
                        if k.len() > MAX_KIND || !lower || !pbr_mime::valid_pattern(k) {
                            return Err(Error::BadValue);
                        }
                        if kinds.iter().any(|x| x == k) {
                            return Err(Error::Repeated);
                        }
                        kinds.push(String::from(k));
                    }
                    once(&mut opens, kinds)?;
                }
                "args" => {
                    // The arguments are passed as they are written: quotes in them are just
                    // characters to the app (which splits its arguments itself).
                    if line.rest.is_empty() {
                        return Err(Error::BadValue);
                    }
                    if line.rest.len() > MAX_ARGS {
                        return Err(Error::OutOfRange);
                    }
                    once(&mut args, String::from(line.rest))?;
                }
                _ => return Err(Error::UnknownKey),
            }
        }
        // Listening is a use of the network: asking for it alone is a mistake.
        if !listen.is_empty() && network.is_none() {
            return Err(Error::Missing);
        }
        match (title, budget) {
            (Some(title), Some(budget)) => Ok(App {
                title,
                budget,
                places,
                trusted: trusted.is_some(),
                terminal: terminal.is_some(),
                args: args.unwrap_or_default(),
                windows: windows.is_some(),
                data: data.is_some(),
                picker: picker.is_some(),
                sysinfo: sysinfo.is_some(),
                system: system.is_some(),
                desktop: desktop.is_some(),
                screenshot: screenshot.is_some(),
                sandbox_view: sandbox_view.is_some(),
                users_welcome: users_welcome.is_some(),
                hidden: hidden.is_some(),
                icon,
                opens: opens.unwrap_or_default(),
                network,
                listen,
            }),
            _ => Err(Error::Missing),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::vec;

    const NOTES: &str = "# apps/notes.app\ntitle \"Chris's Notes \u{2014} #1\"\nbudget 16M\nfiles documents read write\nfiles pictures read # only looking\nargs --plain \"x\"\n";

    #[test]
    fn reads_a_manifest() {
        let a = App::parse(NOTES.as_bytes()).unwrap();
        assert_eq!(a.title, "Chris's Notes \u{2014} #1");
        assert_eq!(a.budget, 16 << 20);
        assert_eq!(
            a.places,
            vec![(Place::Documents, Rights::ReadWrite), (Place::Pictures, Rights::Read)]
        );
        assert!(!a.trusted && !a.terminal);
        assert_eq!(a.args, "--plain \"x\"");
        let s = App::parse(b"title \"Shell\"\r\nbudget 512K\r\ntrusted\r\nterminal\r\n").unwrap();
        assert!(s.trusted && s.terminal && s.places.is_empty() && s.args.is_empty());
        assert_eq!(s.budget, 512 << 10);
        assert!(!s.windows && !s.data && !s.hidden && s.icon.is_none() && s.opens.is_empty());
    }

    #[test]
    fn reads_the_desktop_keys() {
        let text = "title \"Desktop\"\nbudget 8M\nwindows\ndesktop\ndata\nhidden\nsystem\npicker\nsysinfo\nsandbox view\nicon notepad\nopens text/plain image/*\n";
        let a = App::parse(text.as_bytes()).unwrap();
        assert!(a.windows && a.desktop && a.data && a.hidden && a.system && a.picker);
        assert!(a.sysinfo && a.sandbox_view && !a.trusted);
        assert_eq!(a.icon.as_deref(), Some("notepad"));
        assert_eq!(a.opens, vec![String::from("text/plain"), String::from("image/*")]);
    }

    #[test]
    fn reads_the_network() {
        let a = App::parse(
            b"title \"S\"\nbudget 1M\nnetwork local\nnetwork listen 8080\nnetwork listen 1\n",
        )
        .unwrap();
        assert_eq!((a.network, a.listen.as_slice()), (Some(Network::Local), &[8080, 1][..]));
        let b = App::parse(b"title \"B\"\nbudget 1M\nnetwork internet\n").unwrap();
        assert_eq!((b.network, b.listen.len()), (Some(Network::Internet), 0));
        let p = |s: &str| App::parse(format!("title \"x\"\nbudget 1M\n{s}").as_bytes()).map(|_| ());
        assert_eq!(p("network"), Err(Error::BadValue));
        assert_eq!(p("network everywhere"), Err(Error::BadValue));
        assert_eq!(p("network local\nnetwork internet"), Err(Error::Repeated));
        assert_eq!(p("network local\nnetwork listen 0"), Err(Error::BadValue));
        assert_eq!(p("network local\nnetwork listen 080"), Err(Error::BadValue));
        assert_eq!(p("network local\nnetwork listen 65536"), Err(Error::BadValue));
        assert_eq!(p("network local\nnetwork listen 80\nnetwork listen 80"), Err(Error::Repeated));
        assert_eq!(p("network listen 80"), Err(Error::Missing), "listening needs the network");
        let many: String = (1..=17).map(|i| format!("network listen {i}\n")).collect();
        assert_eq!(p(&format!("network local\n{many}")), Err(Error::OutOfRange));
    }

    #[test]
    fn refuses_the_wrong() {
        let base = "title \"A\"\nbudget 1M\n";
        let p = |s: &str| App::parse(s.as_bytes());
        assert!(p(base).is_ok());
        let with = |extra: &str| p(&format!("{base}{extra}\n"));
        assert_eq!(p("budget 1M\n"), Err(Error::Missing));
        assert_eq!(p("title \"A\"\n"), Err(Error::Missing));
        assert_eq!(p(""), Err(Error::Missing));
        assert_eq!(with("colour red"), Err(Error::UnknownKey));
        assert_eq!(with("Files documents read"), Err(Error::UnknownKey));
        assert_eq!(with("title \"B\""), Err(Error::Repeated));
        assert_eq!(with("budget 2M"), Err(Error::Repeated));
        assert_eq!(with("trusted\ntrusted"), Err(Error::Repeated));
        assert_eq!(with("terminal\nterminal"), Err(Error::Repeated));
        assert_eq!(with("args a\nargs b"), Err(Error::Repeated));
        assert_eq!(with("files music read\nfiles music read write"), Err(Error::Repeated));
        assert_eq!(p("title A\nbudget 1M\n"), Err(Error::BadValue), "an unquoted title");
        assert_eq!(p("title \"A\" \"B\"\nbudget 1M\n"), Err(Error::BadValue));
        assert_eq!(p("title \" \"\nbudget 1M\n"), Err(Error::BadValue));
        assert_eq!(p("title\nbudget 1M\n"), Err(Error::BadValue));
        let long = format!("title \"{}\"\nbudget 1M\n", "x".repeat(65));
        assert_eq!(p(&long), Err(Error::OutOfRange));
        assert_eq!(p("title \"A\"\nbudget 1G\n"), Err(Error::BadValue));
        assert_eq!(p("title \"A\"\nbudget 4K\n"), Err(Error::OutOfRange));
        assert_eq!(p("title \"A\"\nbudget 1025M\n"), Err(Error::OutOfRange));
        assert_eq!(p("title \"A\"\nbudget 99999999999999M\n"), Err(Error::BadValue));
        assert_eq!(p("title \"A\"\nbudget 999999999999M\n"), Err(Error::OutOfRange));
        assert_eq!(p("title \"A\"\nbudget \"1M\"\n"), Err(Error::Read(ReadError::BadQuote)));
        assert_eq!(p("title \"A\"\nbudget 1M 2M\n"), Err(Error::BadValue));
        assert_eq!(with("files"), Err(Error::BadValue));
        assert_eq!(with("files documents"), Err(Error::BadValue));
        assert_eq!(with("files documents write"), Err(Error::BadValue));
        assert_eq!(with("files documents write read"), Err(Error::BadValue));
        assert_eq!(with("files documents read write read"), Err(Error::BadValue));
        assert_eq!(with("files home read"), Err(Error::BadValue));
        assert_eq!(with("files ../secret read"), Err(Error::BadValue));
        assert_eq!(with("trusted yes"), Err(Error::BadValue));
        for key in ["windows", "data", "picker", "sysinfo", "system", "desktop", "hidden"] {
            assert_eq!(with(&format!("{key}\n{key}")), Err(Error::Repeated), "{key}");
            assert_eq!(with(&format!("{key} yes")), Err(Error::BadValue), "{key}");
        }
        assert_eq!(with("sandbox"), Err(Error::BadValue));
        assert_eq!(with("sandbox all"), Err(Error::BadValue));
        assert_eq!(with("sandbox view view"), Err(Error::BadValue));
        assert_eq!(with("sandbox view\nsandbox view"), Err(Error::Repeated));
        assert_eq!(with("users"), Err(Error::BadValue));
        assert_eq!(with("users all"), Err(Error::BadValue));
        assert_eq!(with("users welcome welcome"), Err(Error::BadValue));
        assert_eq!(with("users welcome\nusers welcome"), Err(Error::Repeated));
        assert_eq!(with("Windows"), Err(Error::UnknownKey));
        assert_eq!(with("icon"), Err(Error::BadValue));
        assert_eq!(with("icon Notepad"), Err(Error::BadValue));
        assert_eq!(with("icon a b"), Err(Error::BadValue));
        assert_eq!(with("icon ../x"), Err(Error::BadValue));
        assert_eq!(with("icon a\nicon b"), Err(Error::Repeated));
        assert_eq!(with("opens"), Err(Error::BadValue));
        // Note 0041's list: no subtype, an empty one, a wildcard type, and the old extensions.
        for bad in ["image", "image/", "*/png", "*/*", "/png", "txt", "Image/PNG", "image/png;q=1"]
        {
            assert_eq!(with(&format!("opens {bad}")), Err(Error::BadValue), "{bad}");
        }
        let long = format!("application/{}", "x".repeat(MAX_KIND));
        assert_eq!(with(&format!("opens {long}")), Err(Error::BadValue));
        assert_eq!(with("opens text/plain text/plain"), Err(Error::Repeated));
        assert_eq!(with("opens text/plain\nopens text/markdown"), Err(Error::Repeated));
        let many: Vec<String> = (0..17).map(|i| format!("image/x.e{i}")).collect();
        assert_eq!(with(&format!("opens {}", many.join(" "))), Err(Error::OutOfRange));
        assert_eq!(with("args"), Err(Error::BadValue));
        assert_eq!(
            with(&format!("args {}", "x".repeat(MAX_LINE))),
            Err(Error::Read(ReadError::LineTooLong))
        );
        assert_eq!(p(&format!("{base}{}", "#".repeat(4096))), Err(Error::Read(ReadError::TooLong)));
        assert_eq!(p("title \"A\x01\"\nbudget 1M\n"), Err(Error::Read(ReadError::NotText)));
        assert_eq!(p("title \"A\"\nbudget 1M\u{e9}\n"), Err(Error::Read(ReadError::NotText)));
    }

    #[test]
    fn random_damage_never_panics_or_widens() {
        crate::damage(NOTES.as_bytes(), 20_000, |b| {
            if let Ok(a) = App::parse(b) {
                assert!((MIN_BUDGET..=MAX_BUDGET).contains(&a.budget));
                assert!(a.title.len() <= MAX_TITLE && a.args.len() <= MAX_ARGS);
                assert!(a.places.len() <= Place::ALL.len());
                assert!(a.opens.len() <= MAX_OPENS);
                assert!(a.icon.as_deref().is_none_or(is_name));
            }
        });
    }

    /// The manifests the start-up archive carries for the self-test parse (or don't) as meant.
    #[test]
    fn the_shipped_manifests() {
        let ok = App::parse(include_bytes!("../../../tests/programs/sandboxed/sandboxed.app"));
        let ok = ok.unwrap();
        assert!(ok.trusted && ok.places.len() == 3 && ok.title == "Sandbox test");
        let broken = App::parse(include_bytes!("../../../tests/programs/sandboxed/broken.app"));
        assert_eq!(broken, Err(Error::BadValue));
    }
}
