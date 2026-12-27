// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Clocks for other worlds (docs/design/0044-clocks-for-other-worlds.md): where a planet, moon
//! or spacecraft is, how long light takes to come from it, and what time of day it is there.
//!
//! # What the time on another world is
//!
//! On Earth it is noon when the Sun is highest. The same can be said anywhere that turns and
//! has the Sun in its sky: *local solar time* is where the Sun is, written as an hour, 12:00
//! being noon and 0:00 the middle of the night. The day is cut into 24 hours of 60 minutes
//! whatever its length, so one "minute" on Venus lasts nearly two of our hours.
//!
//! Two things are needed for it. The first is where the world is on its way round the Sun, from
//! its *orbit*: an ellipse, described by six numbers. The second is which way the world is
//! facing, from its *rotation*: where its north pole points, where its prime meridian (its line
//! of longitude 0) was at one moment, and how fast it turns. The International Astronomical
//! Union publishes those. Together they give the longitude where the Sun is overhead, where it
//! is noon; every other longitude is so many hours before or after that.
//!
//! Where a rotation isn't known there is no time of day, and [`Spot::time`] says `None`: this
//! library doesn't guess.
//!
//! # Moments
//!
//! A [`Moment`] counts days from 1 January 2000, 12:00, which astronomers call *J2000*, in
//! *Terrestrial Time*: a count that never has leap seconds (`lib/tz` explains it, and turns a
//! computer's time into it).
//!
//! # Rust notes
//!
//! `#![no_std]` means only Rust's `core` library is used, and there is no `alloc`: nothing here
//! needs a heap. `&'static World` is a reference to a world in the table built into the
//! program, which is there as long as the program runs, so it can be copied and kept freely.
//! `Option<T>` is "a `T` or nothing".

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

use core::fmt;

mod maths;
// The table is written by a program, and some of its angles happen to be near famous numbers
// (Triton swings by 6.28 degrees, which isn't twice pi).
#[rustfmt::skip]
#[allow(clippy::approx_constant)]
mod table;
pub mod words;

#[cfg(test)]
mod tests;

use maths::{direction, floor, half_turn, sin_cos, sqrt, turn};
use table::{HOME, WORLDS};

/// What sort of world it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Earth, from which distances are measured.
    Home,
    /// A planet of the Sun.
    Planet,
    /// A moon of a planet or dwarf planet.
    Moon,
    /// A dwarf planet, such as Pluto.
    Dwarf,
    /// An asteroid.
    Asteroid,
    /// A comet.
    Comet,
    /// A spacecraft.
    Craft,
    /// A planet of another star.
    Exoplanet,
    /// A star.
    Star,
    /// A galaxy.
    Galaxy,
}

/// A world of the catalogue (`data/worlds`).
#[derive(Debug)]
pub struct World {
    /// Its name, with `_` for a space: `Titan`, `Voyager-1`, `TRAPPIST-1/e`.
    pub name: &'static str,
    /// What sort of world it is.
    pub kind: Kind,
    /// What it goes round (`Saturn`), or nothing.
    pub parent: &'static str,
    motion: Motion,
    spin: Option<Spin>,
    /// Whether there is ground to stand on.
    pub surface: bool,
    /// Its named places.
    pub places: &'static [Place],
    /// One line about it.
    pub note: &'static str,
    /// What isn't certain about what a clock for it shows.
    pub doubt: Option<&'static str>,
    /// Where its numbers came from.
    pub sources: &'static [&'static str],
}

/// A named place on a world.
#[derive(Debug, PartialEq)]
pub struct Place {
    /// Its name, with `_` for a space.
    pub name: &'static str,
    /// Degrees north (south is negative).
    pub latitude: f64,
    /// Degrees east, -180 to 180 (west is negative).
    pub longitude: f64,
    /// What it is.
    pub text: &'static str,
}

/// How a world moves. The numbers are the catalogue's, whose README says what each is.
#[derive(Debug)]
enum Motion {
    /// A planet: its mean orbit in 2000 and that orbit's slow change in a century.
    Planet { elements: [f64; 6], rates: [f64; 6], extra: [f64; 4] },
    /// An orbit that other planets pull about, given at several dates: the nearest is used.
    Dated(&'static [Dated]),
    /// A spacecraft leaving the Sun behind: where it was at several dates, and its speed.
    Moving(&'static [Moving]),
    /// A moon, which is where its planet is as near as a clock can tell. The Moon also has its
    /// distance from us.
    With { world: usize, away_km: Option<f64> },
    /// A planet of another star: when it once passed in front, and the length of its year.
    Passes { day: f64, year_days: f64, light_years: f64 },
    /// A star or galaxy.
    Far { light_years: f64 },
}

#[derive(Debug)]
struct Dated {
    day: f64,
    /// Size, eccentricity, tilt, node, argument of the perihelion, mean anomaly, degrees a day.
    elements: [f64; 7],
}

#[derive(Debug)]
struct Moving {
    day: f64,
    place: [f64; 3],
    speed: [f64; 3],
}

/// How a world turns.
#[derive(Debug)]
struct Spin {
    /// The north pole's right ascension and its change in a century, and declination and its.
    pole: [f64; 4],
    /// The prime meridian's angle at J2000, degrees a day, degrees a day squared.
    meridian: [f64; 3],
    /// Small swings: angle, change in a century, and how far each moves the pole and meridian.
    wobbles: &'static [[f64; 5]],
    /// Degrees turned a day as seen from the Sun; negative where the Sun rises in the west.
    solar_turn: f64,
    /// The dates between which the rotation is known, if it isn't known for good.
    known: Option<Known>,
    /// How close the time is, in the world's own minutes.
    sure_minutes: f64,
}

#[derive(Debug)]
struct Known {
    from: f64,
    to: f64,
}

/// A moment: days since J2000 (1 January 2000, 12:00) in Terrestrial Time.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Moment(f64);

/// J2000 in seconds since 1 January 1970, counted as if every day had 86,400.
const J2000_SECONDS: i64 = 946_728_000;

/// The planets' orbits hold for a thousand years either side of 2000 and more; moments beyond
/// that are treated as that far, which also keeps every number below in range.
const FAR_DAYS: f64 = 365_250.0;

impl Moment {
    /// The moment `seconds` after 1970-01-01 00:00:00 in Terrestrial Time (not UTC, which is
    /// about 69 seconds behind).
    pub fn from_seconds(seconds: i64) -> Moment {
        let days = seconds.saturating_sub(J2000_SECONDS) as f64 / 86_400.0;
        Moment(days.clamp(-FAR_DAYS, FAR_DAYS))
    }

    fn centuries(self) -> f64 {
        self.0 / 36_525.0
    }
}

/// How far away a world is, as the time light takes to come from it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Light {
    /// Seconds, within the Solar System.
    Seconds(f64),
    /// Years, beyond it.
    Years(f64),
}

/// How many times a world has gone round since 2000.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Year {
    /// Whole years since J2000 (0 is the first; negative before it).
    pub count: i64,
    /// How far through this year it is, in thousandths.
    pub thousandths: u16,
}

/// A time of day on a world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Time {
    /// The day, counting from the one J2000 was in, which is 0. It starts at midnight there.
    pub day: i64,
    /// Seconds since midnight, of which a day there has 86,400 however long it is.
    pub second: u32,
}

/// Every world, in the catalogue's order.
pub fn all() -> &'static [World] {
    &WORLDS
}

/// The world named `name`, exactly as the catalogue has it.
pub fn find(name: &str) -> Option<&'static World> {
    WORLDS.iter().find(|w| w.name == name)
}

/// One astronomical unit (about the Earth's distance from the Sun) and one kilometre, in
/// seconds of light.
const AU_SECONDS: f64 = 499.004_783_84;
const KM_SECONDS: f64 = 1.0 / 299_792.458;

/// The Sun's pull, in AU cubed per day squared: what bends a spacecraft's path.
const SUN: f64 = 0.000_295_912_208;

/// The angle between the ecliptic (the plane of the Earth's orbit) and the equator in 2000.
const OBLIQUITY: f64 = 23.439_291_1;

/// A point on an orbit, from its size, eccentricity, tilt, node, argument of the perihelion and
/// mean anomaly: AU from the Sun, in the ecliptic's directions.
///
/// A planet moves faster when nearer the Sun. The *mean anomaly* is the angle it would have
/// gone since its nearest point if it moved evenly; *Kepler's equation*, `M = E - e sin E`,
/// gives from it the angle `E` that says where it really is. No formula solves that for `E`,
/// but Newton's method finds it in a few steps.
fn on_orbit([a, e, tilt, node, peri, mean]: [f64; 6]) -> [f64; 3] {
    const DEGREE: f64 = core::f64::consts::PI / 180.0;
    let mean = half_turn(mean);
    // For a long, thin orbit starting from the far end can't overshoot.
    let mut angle = if e > 0.7 { if mean < 0.0 { -180.0 } else { 180.0 } } else { mean };
    for _ in 0..12 {
        let (s, c) = sin_cos(angle);
        angle -= (angle - e / DEGREE * s - mean) / (1.0 - e * c);
    }
    let (s, c) = sin_cos(angle);
    // In the orbit's own plane, x towards the nearest point.
    let (x, y) = (a * (c - e), a * sqrt(1.0 - e * e) * s);
    let ((sp, cp), (sn, cn), (st, ct)) = (sin_cos(peri), sin_cos(node), sin_cos(tilt));
    [
        (cp * cn - sp * sn * ct) * x - (sp * cn + cp * sn * ct) * y,
        (cp * sn + sp * cn * ct) * x - (sp * sn - cp * cn * ct) * y,
        sp * st * x + cp * st * y,
    ]
}

/// Where something at `place` going at `speed` is after `days` (which may be negative), with
/// nothing but the Sun pulling it.
///
/// The pull changes as it moves, so this goes in steps of at most a year, working the pull out
/// again at each: half the step's change of speed before moving, and half after.
fn coast(mut place: [f64; 3], mut speed: [f64; 3], days: f64) -> [f64; 3] {
    // A spacecraft's table covers decades, so a hundred steps are plenty; for moments
    // further off, which only have to give some answer, the steps are longer.
    let steps = floor(days.abs() / 365.25).min(99.0) + 1.0;
    let step = days / steps;
    let half_pull = |p: &[f64; 3]| {
        let r2 = p[0] * p[0] + p[1] * p[1] + p[2] * p[2];
        -0.5 * SUN / (r2 * sqrt(r2)) * step
    };
    for _ in 0..steps as u32 {
        let pull = half_pull(&place);
        for (v, p) in speed.iter_mut().zip(&mut place) {
            *v += *p * pull;
            *p += *v * step;
        }
        let pull = half_pull(&place);
        for (v, p) in speed.iter_mut().zip(place) {
            *v += p * pull;
        }
    }
    place
}

/// The one of `dates` (in order) nearest to `day`. A table always has a date: the compiler makes
/// no empty ones.
fn nearest<T>(dates: &'static [T], day: f64, of: impl Fn(&T) -> f64) -> Option<&'static T> {
    let after = dates.partition_point(|d| of(d) <= day).min(dates.len().checked_sub(1)?);
    let before = after.saturating_sub(1);
    let closer = (day - of(&dates[before])).abs() <= (day - of(&dates[after])).abs();
    dates.get(if closer { before } else { after })
}

/// Whether `day` is within `dates`, or outside by no more than `before` or `after` days.
fn covers<T>(dates: &[T], day: f64, of: impl Fn(&T) -> f64, before: f64, after: f64) -> bool {
    match (dates.first(), dates.last()) {
        (Some(first), Some(last)) => day >= of(first) - before && day <= of(last) + after,
        _ => false,
    }
}

/// How long after its last known place a spacecraft's path is still trusted, in days: after 25
/// years it is still within a minute of light of where this says (a test checks that).
const DRIFT: f64 = 25.0 * 365.25;

/// How long outside its table's dates an orbit is still trusted, in days: a year.
const ORBIT: f64 = 366.0;

impl World {
    /// Whether the catalogue says where it is at that moment.
    fn covers(&self, at: Moment) -> bool {
        match &self.motion {
            Motion::Dated(dates) => covers(dates, at.0, |d| d.day, ORBIT, ORBIT),
            Motion::Moving(dates) => covers(dates, at.0, |d| d.day, 0.0, DRIFT),
            Motion::With { world, .. } => match &WORLDS[*world].motion {
                Motion::With { .. } => false,
                _ => WORLDS[*world].covers(at),
            },
            _ => true,
        }
    }

    /// Where it is: AU from the Sun, in the ecliptic's directions; `None` for a world beyond
    /// the Sun's. At a moment the catalogue doesn't cover, the answer is a rough one: good
    /// enough for the time of day, which must never stop, but not for a distance.
    fn place(&self, at: Moment) -> Option<[f64; 3]> {
        let t = at.centuries();
        match &self.motion {
            Motion::Planet { elements, rates, extra } => {
                // The orbit as it is now: each number moved by its change.
                let mut now = *elements;
                for (n, r) in now.iter_mut().zip(rates) {
                    *n += r * t;
                }
                let [a, e, tilt, longitude, perihelion, node] = now;
                let [b, c, s, f] = *extra;
                let (sf, cf) = sin_cos(f * t);
                let mean = longitude - perihelion + b * t * t + c * cf + s * sf;
                Some(on_orbit([a, e, tilt, node, perihelion - node, mean]))
            }
            Motion::Dated(dates) => {
                let d = nearest(dates, at.0, |d| d.day)?;
                let [a, e, tilt, node, peri, mean, daily] = d.elements;
                Some(on_orbit([a, e, tilt, node, peri, mean + daily * (at.0 - d.day)]))
            }
            Motion::Moving(dates) => {
                let d = nearest(dates, at.0, |d| d.day)?;
                Some(coast(d.place, d.speed, at.0 - d.day))
            }
            Motion::With { world, .. } => match &WORLDS[*world].motion {
                // The compiler refuses a moon of a moon, so this goes one deep and no more.
                Motion::With { .. } => None,
                _ => WORLDS[*world].place(at),
            },
            Motion::Passes { .. } | Motion::Far { .. } => None,
        }
    }

    /// How long light takes to come from it to us, if the catalogue covers that moment.
    pub fn light(&self, at: Moment) -> Option<Light> {
        match &self.motion {
            Motion::Passes { light_years, .. } | Motion::Far { light_years } => {
                Some(Light::Years(*light_years))
            }
            Motion::With { away_km: Some(km), .. } => Some(Light::Seconds(km * KM_SECONDS)),
            _ if !self.covers(at) => None,
            _ => {
                let (it, us) = (self.place(at)?, WORLDS[HOME].place(at)?);
                let [x, y, z] = [it[0] - us[0], it[1] - us[1], it[2] - us[2]];
                Some(Light::Seconds(sqrt(x * x + y * y + z * z) * AU_SECONDS))
            }
        }
    }

    /// Its years since 2000: for a moon, its planet's. For a planet of another star, a year
    /// starts when it passes in front of its star as seen from here (the light of that left it
    /// long before). `None` for what goes round nothing, or leaves.
    pub fn year(&self, at: Moment) -> Option<Year> {
        let turns = match &self.motion {
            Motion::Planet { rates, .. } => at.0 * rates[3] / (36_525.0 * 360.0),
            Motion::Dated(dates) if self.kind != Kind::Craft => {
                at.0 * nearest(dates, 0.0, |d| d.day)?.elements[6] / 360.0
            }
            Motion::With { world, .. } => match &WORLDS[*world].motion {
                Motion::With { .. } => return None,
                _ => return WORLDS[*world].year(at),
            },
            Motion::Passes { day, year_days, .. } => {
                (at.0 - day) / year_days - floor(-day / year_days)
            }
            _ => return None,
        };
        let count = floor(turns);
        Some(Year { count: count as i64, thousandths: ((turns - count) * 1000.0) as u16 })
    }

    /// The day at which the year in [`World::year`] next changes, for a planet of another star.
    fn next_passage(&self, at: Moment) -> Option<f64> {
        let Motion::Passes { day, year_days, .. } = &self.motion else { return None };
        Some(day + (floor((at.0 - day) / year_days) + 1.0) * year_days)
    }

    /// Whether it has a time of day that is known for good, so that a clock there never stops
    /// (unlike comet 67P's, whose rotation was only known while a spacecraft watched).
    pub fn keeps_time(&self) -> bool {
        self.spin.as_ref().is_some_and(|s| s.known.is_none())
    }

    /// How close its time of day is, in its own minutes; `None` if it has none.
    pub fn sure_minutes(&self) -> Option<f64> {
        self.spin.as_ref().map(|s| s.sure_minutes)
    }

    /// The length of its day, from noon to noon on average, in seconds.
    pub fn day_seconds(&self) -> Option<f64> {
        self.spin.as_ref().map(|s| 360.0 / s.solar_turn.abs() * 86_400.0)
    }

    /// Whether the Sun rises in the west there.
    pub fn sunrise_in_west(&self) -> bool {
        self.spin.as_ref().is_some_and(|s| s.solar_turn < 0.0)
    }

    /// The longitude, in degrees east, where the Sun is overhead: where it is noon.
    pub fn noon_longitude(&self, at: Moment) -> Option<f64> {
        let spin = self.spin.as_ref()?;
        let sun = self.place(at)?.map(|x| -x);
        // From the ecliptic's directions to the equator's, in which poles are given.
        let (so, co) = sin_cos(OBLIQUITY);
        let sun = [sun[0], sun[1] * co - sun[2] * so, sun[1] * so + sun[2] * co];
        let t = at.centuries();
        let [ra, ra_rate, dec, dec_rate] = spin.pole;
        let (mut ra, mut dec) = (ra + ra_rate * t, dec + dec_rate * t);
        let [w, daily, faster] = spin.meridian;
        let mut meridian = w + (daily + faster * at.0) * at.0;
        for &[angle, rate, in_ra, in_dec, in_w] in spin.wobbles {
            let (s, c) = sin_cos(angle + rate * t);
            ra += in_ra * s;
            dec += in_dec * c;
            meridian += in_w * s;
        }
        // The world's equator crosses ours at the point the IAU counts its meridian from. `along`
        // and `across` are the Sun's direction in the plane of the world's equator, from there.
        let ((sr, cr), (sd, cd)) = (sin_cos(ra), sin_cos(dec));
        let along = cr * sun[1] - sr * sun[0];
        let across = cd * sun[2] - sd * (cr * sun[0] + sr * sun[1]);
        Some(half_turn(direction(across, along) - meridian))
    }

    /// The local solar time at `longitude` (degrees east), or `None` where it isn't known.
    pub fn time(&self, longitude: f64, at: Moment) -> Option<Time> {
        let spin = self.spin.as_ref()?;
        if spin.known.as_ref().is_some_and(|k| at.0 < k.from || at.0 > k.to) {
            return None;
        }
        let of_day = self.of_day(spin, longitude, at)?;
        // Which day it is: the average length of a day says how many have passed since J2000,
        // to within a quarter of one (a world speeds up and slows down on its way round), and
        // the time of day then says exactly.
        let start = self.of_day(spin, longitude, Moment(0.0))?;
        let turned = (spin.solar_turn + sign(spin.solar_turn) * spin.meridian[2] * at.0) * at.0;
        let mean = start + turned.abs() / 360.0 * sign(at.0);
        let day = floor(mean - of_day + 0.5);
        Some(Time { day: day as i64, second: ((of_day * 86_400.0) as u32).min(86_399) })
    }

    /// How much of the day has passed at `longitude`: 0 at midnight, a half at noon.
    fn of_day(&self, spin: &Spin, longitude: f64, at: Moment) -> Option<f64> {
        let past_noon = (longitude - self.noon_longitude(at)?) * sign(spin.solar_turn);
        Some(turn(past_noon + 180.0) / 360.0)
    }
}

fn sign(x: f64) -> f64 {
    if x < 0.0 { -1.0 } else { 1.0 }
}

/// A world and where on it a clock is kept: what a clock's name says.
///
/// `Titan/Huygens` is a named place, `Ceres/120E` a longitude, and `Titan` alone its prime
/// meridian (or, for a world with no time of day, just the world).
#[derive(Clone, Copy, Debug)]
pub struct Spot {
    /// The world.
    pub world: &'static World,
    /// Where on it.
    pub whereabouts: Whereabouts,
}

/// Where on a world a clock is kept.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Whereabouts {
    /// Nowhere in particular: its prime meridian.
    World,
    /// A named place.
    Place(&'static Place),
    /// A longitude in hundredths of a degree east, -18000 to 18000.
    Longitude(i16),
}

/// Reads a longitude such as `150.2E` or `24.6W`: digits, perhaps a point and one or two more,
/// then `E` or `W`; 0 to 180. The answer is in hundredths of a degree east.
pub fn longitude(text: &str) -> Option<i16> {
    let (number, east) = match text.strip_suffix('E') {
        Some(n) => (n, true),
        None => (text.strip_suffix('W')?, false),
    };
    let (whole, part) = number.split_once('.').map_or((number, None), |(w, p)| (w, Some(p)));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if !(1..=3).contains(&whole.len()) || !digits(whole) {
        return None;
    }
    let mut hundredths = whole.parse::<i32>().ok()? * 100;
    // A point must be followed by one or two digits: `12.E` is refused.
    match part {
        None => {}
        Some(p) if digits(p) && p.len() == 1 => hundredths += p.parse::<i32>().ok()? * 10,
        Some(p) if digits(p) && p.len() == 2 => hundredths += p.parse::<i32>().ok()?,
        Some(_) => return None,
    }
    if hundredths > 18_000 {
        return None;
    }
    i16::try_from(if east { hundredths } else { -hundredths }).ok()
}

impl Spot {
    /// Finds a spot by name: a world's, or a world's then `/` and a place or longitude. Names
    /// are matched exactly. A longitude means something only on a world with a time of day.
    pub fn parse(name: &str) -> Option<Spot> {
        if let Some(world) = find(name) {
            return Some(Spot { world, whereabouts: Whereabouts::World });
        }
        let (world, rest) = name.split_once('/')?;
        let world = find(world)?;
        let whereabouts = match world.places.iter().find(|p| p.name == rest) {
            Some(place) => Whereabouts::Place(place),
            None if world.spin.is_some() => Whereabouts::Longitude(longitude(rest)?),
            None => return None,
        };
        Some(Spot { world, whereabouts })
    }

    /// Its longitude in degrees east.
    pub fn longitude(&self) -> f64 {
        match self.whereabouts {
            Whereabouts::World => 0.0,
            Whereabouts::Place(p) => p.longitude,
            Whereabouts::Longitude(hundredths) => f64::from(hundredths) / 100.0,
        }
    }

    /// The local solar time there, or `None` if it isn't known.
    pub fn time(&self, at: Moment) -> Option<Time> {
        self.world.time(self.longitude(), at)
    }

    /// When a clock for this spot should next be drawn: a later second than `seconds` (both are
    /// counted from 1970 in Terrestrial Time), at which the minute it shows has just changed.
    ///
    /// It may also be a moment at which nothing has changed, and drawing the same again does no
    /// harm. That happens on Mercury, where near its closest to the Sun it moves round faster
    /// than it turns, so that the Sun stops in the sky and goes back for a while.
    pub fn next_change(&self, seconds: i64) -> i64 {
        /// A distance changes slowly; what a clock shows of it is looked at this often.
        const DISTANCE: i64 = 600;
        let shown = |s: i64| self.time(Moment::from_seconds(s)).map(|t| (t.day, t.second / 60));
        let now = shown(seconds);
        let (Some(_), Some(day)) = (now, self.world.day_seconds()) else {
            let at = Moment::from_seconds(seconds);
            // A year of another world's may end sooner.
            let days = self.world.next_passage(at).map_or(FAR_DAYS, |p| p - at.0);
            let year_ends = (days * 86_400.0) as i64 + 1;
            return seconds.saturating_add(DISTANCE.min(year_ends));
        };
        // Walk on by a quarter of a minute until the minute differs, then halve the last step
        // until the second it changed at is found.
        let step = ((day / 1440.0 / 4.0) as i64).max(1);
        let (mut same, mut changed) = (seconds, None);
        for _ in 0..12 {
            let next = same.saturating_add(step);
            if shown(next) != now {
                changed = Some(next);
                break;
            }
            same = next;
        }
        let Some(mut changed) = changed else { return same.max(seconds.saturating_add(1)) };
        while changed - same > 1 {
            let middle = same + (changed - same) / 2;
            if shown(middle) == now {
                same = middle;
            } else {
                changed = middle;
            }
        }
        changed
    }
}

impl PartialEq for Spot {
    /// The same spot: a named place and its longitude are two different clocks.
    fn eq(&self, other: &Spot) -> bool {
        self.world.name == other.world.name && self.whereabouts == other.whereabouts
    }
}

impl Spot {
    /// The name people read for it: "Titan, Kraken Mare", "Ceres, 120E", "Voyager-1".
    pub fn plain(&self) -> impl fmt::Display {
        PlainSpot(*self)
    }
}

struct PlainSpot(Spot);

impl fmt::Display for PlainSpot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        words::plain(self.0.world.name).fmt(f)?;
        match self.0.whereabouts {
            Whereabouts::World => Ok(()),
            Whereabouts::Place(p) => write!(f, ", {}", words::plain(p.name)),
            Whereabouts::Longitude(l) => {
                f.write_str(", ")?;
                write_longitude(f, l)
            }
        }
    }
}

/// Writes the spot's name, which [`Spot::parse`] reads back.
impl fmt::Display for Spot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.world.name)?;
        match self.whereabouts {
            Whereabouts::World => Ok(()),
            Whereabouts::Place(p) => write!(f, "/{}", p.name),
            Whereabouts::Longitude(l) => {
                f.write_str("/")?;
                write_longitude(f, l)
            }
        }
    }
}

/// Writes a longitude in hundredths of a degree east as [`longitude`] reads it: `12.5W`.
pub fn write_longitude(f: &mut fmt::Formatter<'_>, longitude: i16) -> fmt::Result {
    let a = longitude.unsigned_abs();
    write!(f, "{}", a / 100)?;
    match a % 100 {
        0 => {}
        part if part % 10 == 0 => write!(f, ".{}", part / 10)?,
        part => write!(f, ".{part:02}")?,
    }
    f.write_str(if longitude < 0 { "W" } else { "E" })
}
