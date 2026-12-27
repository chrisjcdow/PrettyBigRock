// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Reads the catalogue of worlds and writes it out as Rust
//! (docs/design/0044-clocks-for-other-worlds.md, section 1).
//!
//! The catalogue is text that people edit (`data/worlds/*.txt`; its README explains each line).
//! `cargo xtask worlds` calls [`parse`] on it, then [`compile`], and saves the result as
//! `lib/worlds/src/table.rs`. So the system itself never reads the text: what it holds is
//! tables that Rust's own compiler has checked.
//!
//! The reader is strict. A line it doesn't know, a number out of range, a name used twice, a
//! world without a source: each is an error with its line number, never a guess.
//!
//! # Rust notes
//!
//! `Result<T, Error>` is "a `T`, or an error"; `?` returns early with the error. `Option<T>` is
//! "a `T` or nothing". `[f64; 6]` is an array of exactly six numbers, so a record can't hold five.

#![forbid(unsafe_code)]

use std::fmt::{self, Write as _};

/// What is wrong with the catalogue, and on which line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// The line, counting from 1; for a world that lacks something, its `world` line.
    pub line: usize,
    /// What is wrong.
    pub what: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.what)
    }
}

fn err<T>(line: usize, what: impl Into<String>) -> Result<T, Error> {
    Err(Error { line, what: what.into() })
}

/// The kinds of world: the word in the catalogue, and `lib/worlds`'s name for it.
const KINDS: [(&str, &str); 10] = [
    ("home", "Home"),
    ("planet", "Planet"),
    ("moon", "Moon"),
    ("dwarf", "Dwarf"),
    ("asteroid", "Asteroid"),
    ("comet", "Comet"),
    ("craft", "Craft"),
    ("exoplanet", "Exoplanet"),
    ("star", "Star"),
    ("galaxy", "Galaxy"),
];

/// A place on a world: name, latitude (north is positive), longitude (east is positive), what
/// it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    /// Its name, with `_` for a space.
    pub name: String,
    /// Degrees north.
    pub latitude: f64,
    /// Degrees east, over -180 and up to 180.
    pub longitude: f64,
    /// What it is, in a few words.
    pub text: String,
}

/// One world, as the catalogue gives it. The fields are the catalogue's lines.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct World {
    /// The line its record starts on.
    pub line: usize,
    /// Its name.
    pub name: String,
    kind: Option<&'static str>,
    orbits: Option<String>,
    elements: Option<[f64; 6]>,
    rates: Option<[f64; 6]>,
    extra: Option<[f64; 4]>,
    at: Vec<[f64; 8]>,
    moving: Vec<[f64; 7]>,
    away: Option<[f64; 1]>,
    passes: Option<[f64; 2]>,
    light_years: Option<[f64; 1]>,
    pole: Option<[f64; 4]>,
    spin: Option<[f64; 3]>,
    wobbles: Vec<[f64; 5]>,
    known: Option<[f64; 2]>,
    mars24: bool,
    surface: Option<bool>,
    sure: Option<[f64; 1]>,
    /// Its named places.
    pub places: Vec<Place>,
    note: Option<String>,
    doubt: Option<String>,
    /// Where its numbers came from.
    pub sources: Vec<String>,
}

/// The longest line, name and text the reader takes, and the most worlds.
const MAX_LINE: usize = 400;
const MAX_NAME: usize = 24;
const MAX_TEXT: usize = 120;
const MAX_WORLDS: usize = 1000;

/// Whether `name` may be a world's or a place's: letters, digits, `-` and `_`, starting with a
/// letter or digit. A world of another star has one `/` in its name (`TRAPPIST-1/e`).
fn good_name(name: &str, slash: bool) -> bool {
    let good = |part: &str| {
        part.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
            && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    name.len() <= MAX_NAME
        && match name.split_once('/') {
            Some((star, planet)) => slash && good(star) && good(planet),
            None => good(name),
        }
}

/// One plain number: digits, at most one point, perhaps a minus sign. (Rust's own reader also
/// takes `inf`, `NaN` and `1e9`, which have no business here.)
fn number(word: &str) -> Option<f64> {
    let digits = word.strip_prefix('-').unwrap_or(word);
    let plain = digits.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && digits.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && digits.bytes().last().is_some_and(|b| b.is_ascii_digit())
        && word.len() <= 24;
    if !plain {
        return None;
    }
    // Two points make `parse` fail, so they are refused here.
    word.parse().ok()
}

/// Exactly `N` numbers. (`const N: usize` makes the count part of the type: asking for a
/// `[f64; 6]` reads six.)
fn numbers<const N: usize>(line: usize, rest: &str) -> Result<[f64; N], Error> {
    let mut out = [0.0; N];
    let mut words = rest.split_whitespace();
    for slot in &mut out {
        let Some(n) = words.next().and_then(number) else {
            return err(line, format!("needs {N} numbers"));
        };
        *slot = n;
    }
    if words.next().is_some() {
        return err(line, format!("needs only {N} numbers"));
    }
    Ok(out)
}

/// Text in double quotes, and nothing after it.
fn quoted(line: usize, rest: &str) -> Result<String, Error> {
    let inner = rest.trim().strip_prefix('"').and_then(|r| r.strip_suffix('"'));
    match inner {
        Some(t)
            if !t.is_empty()
                && t.len() <= MAX_TEXT
                && t.bytes().all(|b| (b' '..=b'~').contains(&b) && b != b'"' && b != b'\\') =>
        {
            Ok(t.into())
        }
        _ => err(line, format!("needs 1 to {MAX_TEXT} plain characters in double quotes")),
    }
}

/// An angle with its direction, `10.573S`: positive for `plus`, negative for `minus`.
fn direction(word: &str, plus: char, minus: char, most: f64) -> Option<f64> {
    let (n, sign) = match word.strip_suffix(plus) {
        Some(n) => (n, 1.0),
        None => (word.strip_suffix(minus)?, -1.0),
    };
    let n = number(n)?;
    // `0.0 * -1.0` is minus zero, which would be written out as `-0.0`.
    (0.0..=most).contains(&n).then_some(if n == 0.0 { 0.0 } else { n * sign })
}

/// Sets `slot`, or says the line came twice.
fn once<T>(line: usize, slot: &mut Option<T>, value: T) -> Result<(), Error> {
    if slot.is_some() {
        return err(line, "this was already given for this world");
    }
    *slot = Some(value);
    Ok(())
}

/// The line without its comment: a `#` outside quotes starts one.
fn without_comment(line: &str) -> &str {
    let mut in_text = false;
    for (i, b) in line.bytes().enumerate() {
        match b {
            b'"' => in_text = !in_text,
            b'#' if !in_text => return &line[..i],
            _ => {}
        }
    }
    line
}

/// Reads one file of the catalogue. [`check`] then looks at all the files' worlds together.
pub fn parse(text: &str) -> Result<Vec<World>, Error> {
    let mut worlds: Vec<World> = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        if raw.len() > MAX_LINE {
            return err(n, "too long a line");
        }
        let line = without_comment(raw).trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let (key, rest) = line.trim_start().split_once(' ').unwrap_or((line.trim_start(), ""));
        if key == "world" {
            if line.starts_with(' ') || !good_name(rest, true) {
                return err(n, "a record starts with `world NAME`, not indented");
            }
            if worlds.len() == MAX_WORLDS {
                return err(n, "too many worlds");
            }
            worlds.push(World { line: n, name: rest.into(), ..World::default() });
            continue;
        }
        if !line.starts_with(' ') {
            return err(n, "a world's facts are indented");
        }
        let Some(w) = worlds.last_mut() else { return err(n, "a fact before any world") };
        fact(w, n, key, rest)?;
    }
    Ok(worlds)
}

/// Reads one indented line into `w`.
fn fact(w: &mut World, n: usize, key: &str, rest: &str) -> Result<(), Error> {
    match key {
        "kind" => match KINDS.iter().find(|k| k.0 == rest) {
            Some(k) => once(n, &mut w.kind, k.0),
            None => err(n, "not a kind of world"),
        },
        "orbits" if good_name(rest, false) => once(n, &mut w.orbits, rest.into()),
        "elements" => once(n, &mut w.elements, numbers(n, rest)?),
        "rates" => once(n, &mut w.rates, numbers(n, rest)?),
        "extra" => once(n, &mut w.extra, numbers(n, rest)?),
        "at" => {
            let v: [f64; 8] = numbers(n, rest)?;
            if w.at.last().is_some_and(|last| v[0] <= last[0]) {
                return err(n, "the dates must be in order");
            }
            w.at.push(v);
            Ok(())
        }
        "moving" => {
            let v: [f64; 7] = numbers(n, rest)?;
            if w.moving.last().is_some_and(|last| v[0] <= last[0]) {
                return err(n, "the dates must be in order");
            }
            w.moving.push(v);
            Ok(())
        }
        "away" => once(n, &mut w.away, numbers(n, rest)?),
        "passes" => once(n, &mut w.passes, numbers(n, rest)?),
        "light-years" => once(n, &mut w.light_years, numbers(n, rest)?),
        "pole" => once(n, &mut w.pole, numbers(n, rest)?),
        "spin" => {
            let v = if rest.split_whitespace().count() == 2 {
                let [w, rate] = numbers(n, rest)?;
                [w, rate, 0.0]
            } else {
                numbers(n, rest)?
            };
            once(n, &mut w.spin, v)
        }
        "wobble" => {
            w.wobbles.push(numbers(n, rest)?);
            Ok(())
        }
        "known" => {
            let v: [f64; 2] = numbers(n, rest)?;
            if v[0] >= v[1] {
                return err(n, "the dates must be in order");
            }
            once(n, &mut w.known, v)
        }
        "clock" if rest == "mars24" && !w.mars24 => {
            w.mars24 = true;
            Ok(())
        }
        "surface" if rest == "yes" || rest == "no" => once(n, &mut w.surface, rest == "yes"),
        "sure" => once(n, &mut w.sure, numbers(n, rest)?),
        "place" => {
            let mut words = rest.splitn(4, ' ');
            let (Some(name), Some(lat), Some(lon), Some(text)) =
                (words.next(), words.next(), words.next(), words.next())
            else {
                return err(n, "needs a name, a latitude, a longitude and a text");
            };
            // A name starting with a digit could be taken for a longitude.
            if !good_name(name, false) || !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
                return err(n, "not a name for a place");
            }
            if w.places.iter().any(|p| p.name == name) {
                return err(n, "this place was already given");
            }
            let (Some(latitude), Some(longitude)) =
                (direction(lat, 'N', 'S', 90.0), direction(lon, 'E', 'W', 180.0))
            else {
                return err(n, "needs a latitude and longitude such as 10.573S 167.665E");
            };
            w.places.push(Place { name: name.into(), latitude, longitude, text: quoted(n, text)? });
            Ok(())
        }
        "note" => once(n, &mut w.note, quoted(n, rest)?),
        "doubt" => once(n, &mut w.doubt, quoted(n, rest)?),
        "source" => {
            w.sources.push(quoted(n, rest)?);
            Ok(())
        }
        _ => err(n, format!("`{key}` isn't understood here")),
    }
}

/// How a world moves, worked out from which lines its record has.
enum Motion<'a> {
    Planet(&'a [f64; 6], &'a [f64; 6], Option<&'a [f64; 4]>),
    Dated(&'a [[f64; 8]]),
    Moving(&'a [[f64; 7]]),
    /// With another world, by its place in the list; the Moon also has a distance from it.
    With(usize, Option<f64>),
    Passes(&'a [f64; 2], f64),
    Far(f64),
}

/// The world's motion, or what is missing or too much.
fn motion<'a>(worlds: &[World], w: &'a World) -> Result<Motion<'a>, Error> {
    let ways = [
        w.elements.is_some() || w.rates.is_some(),
        !w.at.is_empty(),
        !w.moving.is_empty(),
        w.passes.is_some(),
        w.kind == Some("moon"),
    ];
    if ways.iter().filter(|x| **x).count() > 1 {
        return err(w.line, format!("{} has two kinds of orbit", w.name));
    }
    if w.kind == Some("moon") {
        let parent = w.orbits.as_deref().unwrap_or("");
        let Some(at) = worlds.iter().position(|p| p.name == parent && p.kind != Some("moon"))
        else {
            return err(w.line, format!("{} goes round nothing here", w.name));
        };
        return Ok(Motion::With(at, w.away.map(|a| a[0])));
    }
    let sun = w.orbits.as_deref() == Some("Sun");
    if let (Some(e), Some(r), true) = (&w.elements, &w.rates, sun) {
        return Ok(Motion::Planet(e, r, w.extra.as_ref()));
    }
    if !w.at.is_empty() && sun {
        return Ok(Motion::Dated(&w.at));
    }
    if !w.moving.is_empty() && sun {
        return Ok(Motion::Moving(&w.moving));
    }
    match (w.light_years, &w.passes, &w.orbits) {
        (Some([ly]), Some(p), Some(_)) if !sun => Ok(Motion::Passes(p, ly)),
        (Some([ly]), None, None) => Ok(Motion::Far(ly)),
        _ => err(w.line, format!("{} has no whole orbit or distance", w.name)),
    }
}

/// Checks what no single line can show: names used twice, records that lack something, and
/// numbers no world has.
pub fn check(worlds: &[World]) -> Result<(), Error> {
    if worlds.iter().filter(|w| w.kind == Some("home")).count() != 1 {
        return err(0, "exactly one world must be home");
    }
    for (i, w) in worlds.iter().enumerate() {
        let name = &w.name;
        if worlds[..i].iter().any(|o| o.name == *name) {
            return err(w.line, format!("there are two worlds named {name}"));
        }
        // `Titan/Kraken` must not be both a world and a place.
        if let Some((star, _)) = name.split_once('/')
            && worlds.iter().any(|o| o.name == star && !o.places.is_empty())
        {
            return err(w.line, format!("{name} could be a place on {star}"));
        }
        if w.sources.is_empty() {
            return err(w.line, format!("{name} has no source"));
        }
        if w.kind.is_none() || w.note.is_none() {
            return err(w.line, format!("{name} needs a kind and a note"));
        }
        let motion = motion(worlds, w)?;
        let orbit_ok = match &motion {
            // Sizes in AU, eccentricities under 1 (a closed orbit), and every world goes round
            // the same way as Earth: a motion the wrong sign would be a slip.
            Motion::Planet(e, r, _) => {
                e[0] > 0.0 && (0.0..0.9).contains(&e[1]) && r[1].abs() < 0.001 && r[3] > 0.0
            }
            Motion::Dated(at) => {
                at.iter().all(|e| e[1] > 0.0 && (0.0..0.95).contains(&e[2]) && e[7] > 0.0)
            }
            Motion::Moving(at) => at.iter().all(|m| m[1..4].iter().any(|x| x.abs() > 0.01)),
            Motion::With(_, away) => away.is_none_or(|a| a > 0.0),
            Motion::Passes(p, ly) => p[1] > 0.0 && *ly > 0.0,
            Motion::Far(ly) => *ly > 0.0,
        };
        if !orbit_ok {
            return err(w.line, format!("{name}'s orbit has a number no orbit has"));
        }
        if w.pole.is_some() != w.spin.is_some() || w.spin.is_some() != w.sure.is_some() {
            return err(w.line, format!("{name} needs all of pole, spin and sure, or none"));
        }
        if w.spin.is_some() && (w.mars24 || matches!(motion, Motion::Passes(..) | Motion::Far(_))) {
            return err(w.line, format!("{name} can't have a spin"));
        }
        if w.spin.is_none() && (w.known.is_some() || !w.wobbles.is_empty()) {
            return err(w.line, format!("{name} has no spin to say this of"));
        }
        if w.spin.is_none() && !w.mars24 && !w.places.is_empty() {
            return err(w.line, format!("{name} has places but no time of day for them"));
        }
        if w.spin.is_some() && solar_turn(worlds, w)?.abs() < 0.01 {
            return err(w.line, format!("{name}'s days are too long to be right"));
        }
    }
    Ok(())
}

/// How many degrees the world turns in a day *as seen from the Sun*, on average: its spin, less
/// how far it moves round the Sun, which hides or adds a turn each year. Positive when the Sun
/// goes from east to west, as on Earth; negative where it goes the other way, as on Venus.
fn solar_turn(worlds: &[World], w: &World) -> Result<f64, Error> {
    let (Some(spin), Some(pole)) = (w.spin, w.pole) else {
        return err(w.line, "no spin");
    };
    let (node, tilt, daily) = match motion(worlds, w)? {
        Motion::Planet(e, r, _) => (e[5], e[2], r[3] / 36_525.0),
        Motion::Dated(at) => {
            // The orbit nearest to 2000, which the counts of days start from.
            let mut best = &at[0];
            for e in at {
                if (e[0] - J2000).abs() < (best[0] - J2000).abs() {
                    best = e;
                }
            }
            (best[4], best[3], best[7])
        }
        Motion::With(parent, _) => {
            let p = &worlds[parent];
            let turn_of = World { spin: Some([0.0; 3]), pole: w.pole, ..p.clone() };
            // With no spin, all that is left is the parent's motion round the Sun.
            return Ok(spin[1] + solar_turn(worlds, &turn_of)?);
        }
        _ => return Ok(spin[1]),
    };
    // Which side of its orbit's plane the pole is: the sign of the cosine of the angle between
    // the pole and the orbit's own axis. (Only the sign is used, so the answer can't depend on
    // the last digit of one computer's sine.)
    let (s, c) = (|a: f64| a.to_radians().sin(), |a: f64| a.to_radians().cos());
    let axis = [s(tilt) * s(node), -s(tilt) * c(node), c(tilt)];
    // From the ecliptic to the equator's directions, in which poles are given.
    let axis = [
        axis[0],
        axis[1] * c(OBLIQUITY) - axis[2] * s(OBLIQUITY),
        axis[1] * s(OBLIQUITY) + axis[2] * c(OBLIQUITY),
    ];
    let north = [c(pole[2]) * c(pole[0]), c(pole[2]) * s(pole[0]), s(pole[2])];
    let same_side = axis[0] * north[0] + axis[1] * north[1] + axis[2] * north[2] > 0.0;
    Ok(if same_side { spin[1] - daily } else { spin[1] + daily })
}

/// 1 January 2000, 12:00 TT, as a Julian date, and the tilt of the Earth's equator then.
const J2000: f64 = 2_451_545.0;
const OBLIQUITY: f64 = 23.439_291_1;

/// `Some(x)` or `None`, with the numbers written so that Rust reads back exactly the same ones
/// (`{:?}` writes the shortest text that does).
fn option<T: fmt::Debug>(v: Option<T>) -> String {
    v.map_or_else(|| "None".into(), |v| format!("Some({v:?})"))
}

/// The catalogue as Rust source: `lib/worlds/src/table.rs`. The same worlds always give the
/// same bytes.
pub fn compile(worlds: &[World]) -> Result<String, Error> {
    check(worlds)?;
    let mut out = String::from(
        "// SPDX-License-Identifier: MPL-2.0\n\
         // Copyright (C) 2026 Christopher Cameron-Dow\n\n\
         //! The catalogue of worlds, made by `cargo xtask worlds` from `data/worlds`.\n\
         //! Do not edit by hand: a test fails if this is not what the source compiles to.\n\n\
         use crate::{Dated, Kind, Known, Motion, Moving, Place, Spin, World};\n\n",
    );
    let home = worlds.iter().position(|w| w.kind == Some("home")).unwrap_or(0);
    // Writing to a `String` can't fail, so the results of `writeln!` are dropped with `.ok()`.
    writeln!(out, "/// Where Earth is in [`WORLDS`].\npub(crate) const HOME: usize = {home};\n")
        .ok();
    writeln!(out, "/// Every world.\npub(crate) static WORLDS: [World; {}] = [", worlds.len()).ok();
    for w in worlds {
        world(&mut out, worlds, w)?;
    }
    out.push_str("];\n");
    Ok(out)
}

fn world(out: &mut String, worlds: &[World], w: &World) -> Result<(), Error> {
    let kind = KINDS.iter().find(|k| Some(k.0) == w.kind).map_or("", |k| k.1);
    writeln!(out, "    World {{\n        name: {:?},\n        kind: Kind::{kind},", w.name).ok();
    writeln!(out, "        parent: {:?},", w.orbits.as_deref().unwrap_or("")).ok();
    match motion(worlds, w)? {
        Motion::Planet(e, r, x) => {
            writeln!(out, "        motion: Motion::Planet {{").ok();
            writeln!(out, "            elements: {e:?},\n            rates: {r:?},").ok();
            writeln!(out, "            extra: {:?},\n        }},", x.unwrap_or(&[0.0; 4])).ok();
        }
        Motion::Dated(at) => {
            writeln!(out, "        motion: Motion::Dated(&[").ok();
            for e in at {
                let elements: [f64; 7] = [e[1], e[2], e[3], e[4], e[5], e[6], e[7]];
                writeln!(
                    out,
                    "            Dated {{ day: {:?}, elements: {elements:?} }},",
                    e[0] - J2000
                )
                .ok();
            }
            writeln!(out, "        ]),").ok();
        }
        Motion::Moving(at) => {
            writeln!(out, "        motion: Motion::Moving(&[").ok();
            for m in at {
                let (place, speed) = ([m[1], m[2], m[3]], [m[4], m[5], m[6]]);
                writeln!(
                    out,
                    "            Moving {{ day: {:?}, place: {place:?}, speed: {speed:?} }},",
                    m[0] - J2000
                )
                .ok();
            }
            writeln!(out, "        ]),").ok();
        }
        Motion::With(p, away) => {
            writeln!(
                out,
                "        motion: Motion::With {{ world: {p}, away_km: {} }},",
                option(away)
            )
            .ok();
        }
        Motion::Passes(p, ly) => {
            writeln!(
                out,
                "        motion: Motion::Passes {{ day: {:?}, year_days: {:?}, light_years: {ly:?} }},",
                p[0] - J2000,
                p[1]
            )
            .ok();
        }
        Motion::Far(ly) => {
            writeln!(out, "        motion: Motion::Far {{ light_years: {ly:?} }},").ok();
        }
    }
    match (&w.spin, &w.pole) {
        (Some(spin), Some(pole)) => {
            writeln!(out, "        spin: Some(Spin {{\n            pole: {pole:?},").ok();
            writeln!(out, "            meridian: {spin:?},\n            wobbles: &[").ok();
            for v in &w.wobbles {
                writeln!(out, "                {v:?},").ok();
            }
            writeln!(out, "            ],\n            solar_turn: {:?},", solar_turn(worlds, w)?)
                .ok();
            let known = w.known.map_or_else(
                || "None".into(),
                |k| format!("Some(Known {{ from: {:?}, to: {:?} }})", k[0] - J2000, k[1] - J2000),
            );
            writeln!(out, "            known: {known},").ok();
            writeln!(
                out,
                "            sure_minutes: {:?},\n        }}),",
                w.sure.map_or(0.0, |s| s[0])
            )
            .ok();
        }
        _ => {
            writeln!(out, "        spin: None,").ok();
        }
    }
    writeln!(out, "        surface: {},\n        places: &[", w.surface == Some(true)).ok();
    for p in &w.places {
        writeln!(
            out,
            "            Place {{ name: {:?}, latitude: {:?}, longitude: {:?}, text: {:?} }},",
            p.name, p.latitude, p.longitude, p.text
        )
        .ok();
    }
    writeln!(out, "        ],\n        note: {:?},", w.note.as_deref().unwrap_or("")).ok();
    writeln!(out, "        doubt: {},", option(w.doubt.as_deref())).ok();
    writeln!(out, "        sources: &[").ok();
    for s in &w.sources {
        writeln!(out, "            {s:?},").ok();
    }
    writeln!(out, "        ],\n    }},").ok();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EARTH: &str = "world Earth\n  kind home\n  orbits Sun\n  elements 1 0.0167 0 100.46 102.93 0\n  \
                         rates 0 0 0 35999.37 0.3 0\n  note \"Home.\"\n  source \"A book\"\n";

    fn read(more: &str) -> Result<String, Error> {
        compile(&parse(&format!("{EARTH}{more}"))?)
    }

    fn refused(more: &str) -> String {
        read(more).unwrap_err().to_string()
    }

    #[test]
    fn a_record_becomes_rust() {
        let moon = "world Moon # ours\n  kind moon\n  orbits Earth\n  away 384400\n  pole 270 0 66.5 0\n  \
                    spin 38.3 13.176\n  sure 2\n  place Tranquility 0.67N 23.4732E \"Tranquility #1\"\n  \
                    note \"The Moon.\"\n  source \"A book\"\n";
        let out = read(moon).unwrap();
        assert!(
            out.contains("motion: Motion::With { world: 0, away_km: Some(384400.0) }"),
            "{out}"
        );
        assert!(out.contains("longitude: 23.4732, text: \"Tranquility #1\""), "{out}");
        // The Moon turns once in 27.3 days, but its day, from noon to noon, is 29.53 days.
        let turn = out.lines().find_map(|l| l.trim().strip_prefix("solar_turn: ")).unwrap();
        let turn: f64 = turn.trim_end_matches(',').parse().unwrap();
        assert!((360.0 / turn - 29.53).abs() < 0.01, "{turn}");
        // The same text gives the same bytes.
        assert_eq!(out, read(moon).unwrap());
    }

    #[test]
    fn mistakes_are_refused_with_their_lines() {
        let star = "world Sirius\n  kind star\n  light-years 8.6\n  note \"Bright.\"\n";
        assert_eq!(refused(star), "line 8: Sirius has no source");
        let star = format!("{star}  source \"A book\"\n");
        assert!(read(&star).is_ok());
        assert_eq!(refused(&format!("{star}{star}")), "line 13: there are two worlds named Sirius");
        for (line, why) in [
            ("  light-years 9", "already given"),
            ("  colour blue", "isn't understood"),
            ("  sure two", "needs 1 numbers"),
            ("  away 1 2", "needs only 1 numbers"),
            ("  away 1e9", "needs 1 numbers"),
            ("  away inf", "needs 1 numbers"),
            ("  away 1.2.3", "needs 1 numbers"),
            ("  source \"half", "in double quotes"),
            ("  source \"a \\\" b\"", "in double quotes"),
            ("  place Dog_Star 1N 200E \"x\"", "latitude and longitude"),
            ("  place 12E 1N 20E \"x\"", "not a name"),
            ("note \"x\"", "indented"),
            ("  place A 1N 2E \"x\"", "no time of day"),
            ("  spin 1 2", "all of pole, spin and sure"),
        ] {
            let e = refused(&format!("{star}{line}\n"));
            assert!(e.contains(why), "{line}: {e}");
        }
        assert!(parse("  kind star\n").unwrap_err().what.contains("before any world"));
        assert!(
            refused("world Io\n  kind moon\n  orbits Jupiter\n  note \"x\"\n  source \"y\"\n")
                .contains("goes round nothing")
        );
    }
}
