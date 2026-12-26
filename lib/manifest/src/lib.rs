// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The plain-text files that decide what programs may do, and the decision itself
//! (docs/design/0017-users-sandbox-manager-and-manifests.md):
//!
//! - [`lines`]: the line reader every such file shares, driver manifests included;
//! - [`app`]: an app's manifest, `apps/<name>.app`: what it asks for;
//! - [`rules`]: a user's rules, `System/rules/<user>.txt`: what they allow;
//! - [`users`]: `System/users.txt`, the users;
//! - [`decide`]: what an app is granted, from its manifest and its user's rules;
//! - [`volume_names`]: the names volumes have under an administrator's `/Volumes`.
//!
//! None of it trusts its input: these files can be damaged, or written by someone trying to get
//! more than they should, so every format is checked strictly and the tests include hostile and
//! randomly damaged files. It's all plain computation, so it's built and tested on the host.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod app;
pub mod lines;
pub mod rules;
pub mod settings;
pub mod users;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// The system's name, as `pbr.sysinfo` gives it (note 0026, section 3).
pub const SYSTEM_NAME: &str = "PrettyBigRock";
/// The version being built: M6 released `2.0.0-alpha.1` (note 0026, section 5), and M7 releases
/// this, its second alpha (note 0031, section 6).
pub const VERSION: &str = "2.0.0-alpha.2";
/// Whether this is a **development build**: one that trusts the public test keys, so that anyone
/// can have signed it (note 0042, decision 11). The start-up report, About and the shell say so.
/// Only `cargo xtask build --for-release` makes anything else.
// `cfg!` is true or false as the program is compiled, by a flag given to the compiler.
pub const DEVELOPMENT: bool = !cfg!(pbr_release_build);

/// One of the folders in a user's home that apps ask for by name (note 0017, section 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    /// `/Home/Documents`
    Documents,
    /// `/Home/Pictures`
    Pictures,
    /// `/Home/Music`
    Music,
    /// `/Home/Videos`
    Videos,
    /// `/Home/Downloads`
    Downloads,
}

impl Place {
    /// Every place, in the order homes are made.
    pub const ALL: [Place; 5] =
        [Place::Documents, Place::Pictures, Place::Music, Place::Videos, Place::Downloads];

    /// The word manifests and rules use for it.
    pub fn word(self) -> &'static str {
        match self {
            Place::Documents => "documents",
            Place::Pictures => "pictures",
            Place::Music => "music",
            Place::Videos => "videos",
            Place::Downloads => "downloads",
        }
    }

    /// The folder's name in a home.
    pub fn folder(self) -> &'static str {
        match self {
            Place::Documents => "Documents",
            Place::Pictures => "Pictures",
            Place::Music => "Music",
            Place::Videos => "Videos",
            Place::Downloads => "Downloads",
        }
    }

    /// Its path in a session's tree.
    pub fn path(self) -> String {
        format!("/Home/{}", self.folder())
    }

    /// The place a word names.
    pub fn from_word(w: &str) -> Option<Place> {
        Place::ALL.into_iter().find(|p| p.word() == w)
    }
}

/// What may be done with a place. Reading always comes with it: manifests and rules say
/// `read` or `read write`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rights {
    /// Read only.
    Read,
    /// Read and write.
    ReadWrite,
}

impl Rights {
    /// Parses `read` or `read write`.
    fn parse(words: &[&str]) -> Option<Rights> {
        match words {
            ["read"] => Some(Rights::Read),
            ["read", "write"] => Some(Rights::ReadWrite),
            _ => None,
        }
    }
}

/// How much of the network an app may use (docs/design/0038-network-stack.md, section 5).
/// `Internet` includes everything `Local` allows, so the two are ordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Network {
    /// `local`: this machine's own networks, and names that never leave it.
    Local,
    /// `internet`: anywhere.
    Internet,
}

impl Network {
    /// The word manifests and rules use for it.
    pub fn word(self) -> &'static str {
        match self {
            Network::Local => "local",
            Network::Internet => "internet",
        }
    }

    /// The level a word names.
    pub fn from_word(w: &str) -> Option<Network> {
        match w {
            "local" => Some(Network::Local),
            "internet" => Some(Network::Internet),
            _ => None,
        }
    }
}

/// The most ports one app may listen on (`pbr.network.control`'s limit).
pub const MAX_LISTEN: usize = 16;

/// A port number as manifests and rules write it: 1 to 65535, in plain digits.
fn port(s: &str) -> Option<u16> {
    if s.is_empty() || s.len() > 5 || !s.bytes().all(|b| b.is_ascii_digit()) || s.starts_with('0') {
        return None;
    }
    s.parse::<u16>().ok()
}

/// Whether `s` is a user or app name: 1 to 32 lowercase ASCII letters, digits, `-` and `_`
/// (note 0017, section 3). Names become folder names and appear in rules, so they are kept
/// plain: no spaces, nothing that could be mistaken for a path.
pub fn is_name(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// A decimal number of bytes with an optional `K` or `M` suffix, as manifests write sizes.
pub(crate) fn size(s: &str) -> Option<u64> {
    let (digits, shift) = match s.as_bytes().last() {
        Some(b'K') => (&s[..s.len() - 1], 10),
        Some(b'M') => (&s[..s.len() - 1], 20),
        _ => (s, 0),
    };
    if digits.is_empty() || digits.len() > 12 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(1 << shift)
}

/// Why something was granted (note 0017, section 7, `GrantReason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The manifest asked, and as a system app it gets what it asks for unless a rule says no.
    Manifest,
    /// A rule allowed it.
    Rule,
}

/// One place granted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Granted {
    /// Which.
    pub place: Place,
    /// With what rights.
    pub rights: Rights,
    /// Why.
    pub reason: Reason,
}

/// What an app gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    /// The places, in the order the manifest asked for them.
    pub places: Vec<Granted>,
    /// Whether it gets the session's whole tree.
    pub trusted: bool,
    /// Whether it gets the session's terminal.
    pub terminal: bool,
    /// Whether it gets a window capability (if the session has the display; note 0024,
    /// section 3).
    pub windows: bool,
    /// Its own folder, if granted: with what rights, and why.
    pub data: Option<(Rights, Reason)>,
    /// The file picker (only with windows).
    pub picker: bool,
    /// Read-only system information.
    pub sysinfo: bool,
    /// Its windows may be system windows.
    pub system: bool,
    /// It is the session's desktop.
    pub desktop: bool,
    /// A `pbr.sandbox` capability for the permissions viewer.
    pub sandbox_view: bool,
    /// A `pbr.users` capability for the Welcome window.
    pub users_welcome: bool,
    /// It may capture the screen once for each Print Screen press.
    pub screenshot: bool,
    /// The network, if granted: how much of it, and why (note 0038, section 5).
    pub network: Option<(Network, Reason)>,
    /// The ports it may listen on (only with the network).
    pub listen: Vec<u16>,
}

/// Why an app may not be launched at all, whatever the rules say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It isn't a system app, and asks for something only system apps may have (`system`,
    /// `desktop`, `sandbox view`, `users welcome`, `screenshot`): an app installed later that asks to be the desktop is either
    /// broken or up to something.
    SystemOnly,
}

/// What the app called `name`, with manifest `app`, is granted under `rules` (note 0017,
/// section 5). `system` says whether it is a system app (shipped in the start-up archive).
///
/// - A place is granted if a rule allows it, or the app is a system app and no rule denies
///   it. Its rights are what the manifest asks for, cut down to what an `allow` rule gives.
///   (A rules file can't both allow and deny one place to one app: [`rules::Rules::parse`]
///   refuses it.)
/// - `trusted` is granted only if the manifest asks, and the app is a system app no rule
///   distrusts, or a rule trusts it.
/// - `terminal` is granted only if the manifest asks and the app is trusted.
/// - `windows` is granted whenever the manifest asks (the sandbox manager gives it only if the
///   session has the display); `picker` only with `windows`.
/// - `data`, the app's own folder, read and write, is granted like a place: if a rule allows
///   it (with the rights it allows), or the app is a system app and no rule denies it.
/// - `screenshot` only to system apps, unless a rule denies it (`deny APP screenshot`).
/// - `sysinfo` only to system apps; `system`, `desktop`, `sandbox view`, `users welcome` and
///   `screenshot` only to system apps, and an app that isn't one but asks for them is refused altogether
///   ([`Refused::SystemOnly`]). No rule can give them: rules can't name them.
///
/// - `network` like a place (note 0038, section 5): if a rule allows it, at most at the level
///   the rule gives, or the app is a system app and no rule denies it. Each port it asks to
///   listen on, only with the network, and like a place too: a rule allowing that port, or a
///   system app. `deny APP network` takes the network and every port.
///
/// Nothing is granted that the manifest didn't ask for: rules only ever take away, or let an
/// app that isn't a system app have what it asked for.
pub fn decide(
    name: &str,
    app: &app::App,
    rules: &rules::Rules,
    system: bool,
) -> Result<Decision, Refused> {
    if !system
        && (app.system || app.desktop || app.sandbox_view || app.users_welcome || app.screenshot)
    {
        return Err(Refused::SystemOnly);
    }
    let mut places = Vec::new();
    for &(place, asked) in &app.places {
        if rules.denies(name, place) {
            continue;
        }
        if let Some(allowed) = rules.allows(name, place) {
            places.push(Granted { place, rights: asked.min(allowed), reason: Reason::Rule });
        } else if system {
            places.push(Granted { place, rights: asked, reason: Reason::Manifest });
        }
    }
    let trusted = app.trusted && (rules.trusts(name) || (system && !rules.distrusts(name)));
    let data = if !app.data || rules.denies(name, rules::Target::Data) {
        None
    } else if let Some(allowed) = rules.allows(name, rules::Target::Data) {
        Some((Rights::ReadWrite.min(allowed), Reason::Rule))
    } else if system {
        Some((Rights::ReadWrite, Reason::Manifest))
    } else {
        None
    };
    let network = match app.network {
        None => None,
        Some(_) if rules.denies(name, rules::Target::Network) => None,
        Some(asked) => match rules.allows_network(name) {
            Some(allowed) => Some((asked.min(allowed), Reason::Rule)),
            None if system => Some((asked, Reason::Manifest)),
            None => None,
        },
    };
    let listen = if network.is_some() {
        app.listen.iter().copied().filter(|p| system || rules.allows_listen(name, *p)).collect()
    } else {
        Vec::new()
    };
    Ok(Decision {
        network,
        listen,
        places,
        trusted,
        terminal: app.terminal && trusted,
        windows: app.windows,
        data,
        picker: app.picker && app.windows,
        sysinfo: app.sysinfo && system,
        system: app.system,
        desktop: app.desktop,
        sandbox_view: app.sandbox_view,
        users_welcome: app.users_welcome,
        screenshot: app.screenshot && !rules.denies(name, rules::Target::Screenshot),
    })
}

/// The names an administrator's volumes have under `/Volumes`, one for each label in `labels`
/// (in the same order): the label itself, or `Volume` if it is empty or can't be a name in a
/// file tree; and if two would be the same, the later ones get ` 2`, ` 3`… after them.
pub fn volume_names(labels: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for &label in labels {
        // A name in a tree has no `/`, and is what `normalize` leaves it as (no `.` or `..`,
        // no control characters).
        let usable = !label.is_empty()
            && !label.contains('/')
            && pbr_filetree::normalize("/", label).is_ok_and(|p| p[1..] == *label);
        let base = if usable { label } else { "Volume" };
        let mut name = String::from(base);
        let mut n = 2;
        while out.contains(&name) {
            name = format!("{base} {n}");
            n += 1;
        }
        out.push(name);
    }
    out
}

/// A small deterministic random number generator for tests (xorshift64*).
#[cfg(test)]
pub(crate) struct Rng(pub u64);

#[cfg(test)]
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Randomly damages `base` a few bytes at a time, `rounds` times, handing each result to `f`.
#[cfg(test)]
pub(crate) fn damage(base: &[u8], rounds: usize, mut f: impl FnMut(&[u8])) {
    let mut rng = Rng(0x5eed);
    for _ in 0..rounds {
        let mut b = base.to_vec();
        for _ in 0..1 + rng.below(6) {
            let i = rng.below(b.len() as u64) as usize;
            match rng.below(3) {
                0 => b[i] = rng.next() as u8,
                1 => {
                    b.remove(i);
                }
                _ => b.insert(
                    i,
                    b"abcdefghijklmnopqrstuvwxyz \n\"#KM0123456789"[rng.below(42) as usize],
                ),
            }
        }
        f(&b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn app(text: &str) -> app::App {
        app::App::parse(text.as_bytes()).unwrap()
    }
    fn rules(text: &str) -> rules::Rules {
        rules::Rules::parse(text.as_bytes()).unwrap()
    }
    fn decide(name: &str, app: &app::App, rules: &rules::Rules, system: bool) -> Decision {
        super::decide(name, app, rules, system).unwrap()
    }
    fn g(place: Place, rights: Rights, reason: Reason) -> Granted {
        Granted { place, rights, reason }
    }

    const NOTES: &str =
        "title \"Notes\"\nbudget 1M\nfiles documents read write\nfiles pictures read\n";

    #[test]
    fn names() {
        assert!(
            is_name("chris") && is_name("a") && is_name("user_2-b") && is_name(&"x".repeat(32))
        );
        for bad in ["", "Chris", "a b", "a/b", "..", "é", &"x".repeat(33), "a.b"] {
            assert!(!is_name(bad), "{bad:?}");
        }
        assert_eq!(Place::from_word("music"), Some(Place::Music));
        assert_eq!(Place::from_word("Music"), None);
        assert_eq!(Place::Videos.path(), "/Home/Videos");
    }

    #[test]
    fn a_system_app_gets_what_it_asks_for() {
        let d = decide("notes", &app(NOTES), &rules(""), true);
        assert_eq!(
            d.places,
            vec![
                g(Place::Documents, Rights::ReadWrite, Reason::Manifest),
                g(Place::Pictures, Rights::Read, Reason::Manifest),
            ]
        );
        assert!(!d.trusted && !d.terminal);
        // Not a system app, and no rule: nothing.
        let d = decide("notes", &app(NOTES), &rules(""), false);
        assert!(d.places.is_empty());
    }

    #[test]
    fn rules_take_away() {
        let r = rules("deny notes pictures\nallow notes documents read\ndeny other documents\n");
        let d = decide("notes", &app(NOTES), &r, true);
        assert_eq!(d.places, vec![g(Place::Documents, Rights::Read, Reason::Rule)]);
        // Rules for other apps don't matter.
        let d = decide("paint", &app(NOTES), &r, true);
        assert_eq!(d.places.len(), 2);
        // An allow never gives more than the manifest asked for, nor a place it didn't ask for.
        let r = rules("allow notes pictures read write\nallow notes music read write\n");
        let d = decide("notes", &app(NOTES), &r, true);
        assert_eq!(
            d.places,
            vec![
                g(Place::Documents, Rights::ReadWrite, Reason::Manifest),
                g(Place::Pictures, Rights::Read, Reason::Rule),
            ]
        );
        // An app that isn't a system app gets only what rules allow.
        let d = decide("notes", &app(NOTES), &r, false);
        assert_eq!(d.places, vec![g(Place::Pictures, Rights::Read, Reason::Rule)]);
    }

    #[test]
    fn trust() {
        let shell = app("title \"Shell\"\nbudget 1M\ntrusted\nterminal\nfiles documents read\n");
        let d = decide("shell", &shell, &rules(""), true);
        assert!(d.trusted && d.terminal);
        let d = decide("shell", &shell, &rules("distrust shell\n"), true);
        assert!(!d.trusted && !d.terminal);
        // Distrusted, it still gets its places.
        assert_eq!(d.places, vec![g(Place::Documents, Rights::Read, Reason::Manifest)]);
        assert!(!decide("shell", &shell, &rules(""), false).trusted);
        assert!(decide("shell", &shell, &rules("trust shell\n"), false).trusted);
        // Trust only if the manifest asks.
        let d = decide("notes", &app(NOTES), &rules("trust notes\n"), true);
        assert!(!d.trusted);
        // A terminal only with trust.
        let t = app("title \"T\"\nbudget 1M\nterminal\n");
        assert!(!decide("t", &t, &rules(""), true).terminal);
    }

    #[test]
    fn the_desktop_keys() {
        let desk =
            app("title \"Desktop\"\nbudget 1M\nwindows\ndesktop\ndata\nhidden\nsysinfo\npicker\n");
        let d = decide("desktop", &desk, &rules(""), true);
        assert!(d.windows && d.desktop && d.picker && d.sysinfo && !d.system && !d.trusted);
        assert_eq!(d.data, Some((Rights::ReadWrite, Reason::Manifest)));
        // The app's own folder can be denied, or cut down to reading, by a rule.
        let d = decide("desktop", &desk, &rules("deny desktop data\n"), true);
        assert_eq!(d.data, None);
        let d = decide("desktop", &desk, &rules("allow desktop data read\n"), true);
        assert_eq!(d.data, Some((Rights::Read, Reason::Rule)));
        // `picker` comes only with `windows`.
        let p = app("title \"P\"\nbudget 1M\npicker\ndata\nsysinfo\n");
        let d = decide("p", &p, &rules(""), true);
        assert!(!d.picker && !d.windows);
        // An app that isn't a system app: `data` only by a rule, `sysinfo` never.
        let d = decide("p", &p, &rules(""), false);
        assert!(d.data.is_none() && !d.sysinfo);
        let d = decide("p", &p, &rules("allow p data read write\n"), false);
        assert_eq!(d.data, Some((Rights::ReadWrite, Reason::Rule)));
        // `system`, `desktop`, `sandbox view` and `users welcome` refuse an app that isn't a
        // system app, whatever the rules say (no rule can name them; `trust` doesn't give them).
        for key in ["system", "desktop", "sandbox view", "users welcome", "screenshot"] {
            let a = app(&alloc::format!("title \"X\"\nbudget 1M\nwindows\ntrusted\n{key}\n"));
            let r = rules("trust x\nallow x data read write\n");
            assert_eq!(super::decide("x", &a, &r, false), Err(Refused::SystemOnly), "{key}");
            assert!(super::decide("x", &a, &r, true).is_ok());
        }
        assert!(rules::Rules::parse(b"allow x system read").is_err());
        assert!(rules::Rules::parse(b"allow x desktop").is_err());
        // `screenshot` (note 0040, section 4): a system app asking has it, unless a rule denies
        // it; a rule can never give it.
        let shot = app("title \"Screenshot\"\nbudget 1M\nwindows\nhidden\nscreenshot\n");
        assert!(decide("screenshot", &shot, &rules(""), true).screenshot);
        assert!(
            !decide("screenshot", &shot, &rules("deny screenshot screenshot\n"), true).screenshot
        );
        assert!(!decide("paint", &p, &rules(""), true).screenshot, "only when asked for");
        assert!(rules::Rules::parse(b"allow x screenshot read").is_err());
        assert!(rules::Rules::parse(b"allow x screenshot").is_err());
        let v = app("title \"V\"\nbudget 1M\nwindows\nsystem\nsandbox view\n");
        let d = decide("v", &v, &rules(""), true);
        assert!(d.system && d.sandbox_view && !d.desktop && !d.users_welcome);
        let w = app("title \"W\"\nbudget 1M\nwindows\nsystem\nusers welcome\n");
        let d = decide("w", &w, &rules(""), true);
        assert!(d.users_welcome && !d.trusted && !d.sandbox_view);
        assert!(rules::Rules::parse(b"allow x users").is_err());
    }

    #[test]
    fn the_network_is_granted_like_a_place() {
        let browser = app("title \"B\"\nbudget 1M\nnetwork internet\n");
        let server =
            app("title \"S\"\nbudget 1M\nnetwork local\nnetwork listen 8080\nnetwork listen 53\n");
        // A system app gets what it asks for, unless a rule denies it.
        let d = decide("browser", &browser, &rules(""), true);
        assert_eq!(d.network, Some((Network::Internet, Reason::Manifest)));
        let d = decide("server", &server, &rules(""), true);
        assert_eq!(
            (d.network, d.listen.as_slice()),
            (Some((Network::Local, Reason::Manifest)), &[8080, 53][..])
        );
        let d = decide("server", &server, &rules("deny server network"), true);
        assert_eq!((d.network, d.listen.len()), (None, 0));
        // Another app only by a rule, at most at the rule's level, and each port by a rule.
        assert_eq!(decide("browser", &browser, &rules(""), false).network, None);
        let r = rules(
            "allow browser network local\nallow server network internet\nallow server listen 53",
        );
        assert_eq!(
            decide("browser", &browser, &r, false).network,
            Some((Network::Local, Reason::Rule))
        );
        let d = decide("server", &server, &r, false);
        assert_eq!(
            (d.network, d.listen.as_slice()),
            (Some((Network::Local, Reason::Rule)), &[53][..])
        );
        // Nothing the manifest didn't ask for.
        let none = app("title \"N\"\nbudget 1M\n");
        let d = decide(
            "none",
            &none,
            &rules("allow none network internet\nallow none listen 80"),
            true,
        );
        assert_eq!((d.network, d.listen.len()), (None, 0));
    }

    #[test]
    fn volumes_are_named() {
        assert_eq!(
            volume_names(&["Data", "Home", "Data", "", "a/b", "Data 2", "Data", "..", "x\u{1}"]),
            vec![
                "Data", "Home", "Data 2", "Volume", "Volume 2", "Data 2 2", "Data 3", "Volume 3",
                "Volume 4"
            ]
        );
        assert_eq!(volume_names(&[]), Vec::<String>::new());
    }
}
