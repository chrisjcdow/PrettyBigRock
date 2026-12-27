// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Mars's clocks (note 0041, decision 9 and section 5). The other worlds' are in `lib/worlds`
//! (note 0044); Mars has a time of its own, exact to the second, which its missions keep.
//!
//! # Where the time comes from
//!
//! The computer counts UTC seconds, which are not quite steady: now and then a *leap second* is
//! added to keep UTC in step with the Earth's slowing spin, and the count (POSIX time, note
//! 0013) pretends those seconds did not happen. Astronomers want a steady count, *Terrestrial
//! Time* (TT). TT is UTC plus the number of leap seconds so far plus 10 seconds (together
//! "TAI - UTC") plus a fixed 32.184 seconds. NASA's Goddard Institute (GISS) publishes how to
//! get Mars's time from TT (its Mars24 method, from Allison and McEwen, 2000): count Mars's
//! days ("sols") from a chosen starting moment, one sol being 1.0274912517 Earth days. The
//! count, the *Mars Sol Date* (MSD), is `(JD_TT - 2405522.0028779) / 1.0274912517`, where
//! `JD_TT` is TT as a Julian date (a count of days). Its fraction is the time of day at Mars's
//! prime meridian, *Mars Coordinated Time* (MTC); a place's *local mean solar time* (LMST) is
//! that plus its east longitude divided by 15 hours.
//!
//! # Exact arithmetic
//!
//! Everything here is whole-number arithmetic, in nanoseconds of TT held in an `i128` (a
//! 128-bit integer, wide enough that nothing below can overflow), so the answers are exact and
//! the same on every machine; floating point would not be. The sol is exactly
//! `1.0274912517 * 86400 = 88775.24414688` seconds, that is 88,775,244,146,880 ns, and the
//! longitude is kept in hundredths of a degree, so a turn of the planet is 36,000 of them.
//!
//! # Rust notes
//!
//! `i128::div_euclid` and `rem_euclid` divide rounding down, so the remainder is never
//! negative, even for moments before the starting point. `const` items are values fixed when
//! the program is built.

use core::fmt;

use crate::leap::{LEAP_LIST_EXPIRES, LEAPS};

/// Nanoseconds in a second.
const NS: i128 = 1_000_000_000;

/// 32.184 seconds, TT - TAI, in nanoseconds.
const TT_MINUS_TAI_NS: i128 = 32_184_000_000;

/// The seconds count beyond which moments are treated as that far (about a million years),
/// as everywhere in this library: it keeps every product below in range.
const FAR: i64 = 1 << 45;

/// TAI - UTC at a POSIX second count: the leap seconds so far plus the 10 seconds UTC began
/// with in 1972. Before 1972 this gives 10 too (UTC then ran at a different rate, which the
/// clocks of 1970 and 1971 do not need to be exact about; the error is at most two seconds).
/// After the list expires ([`list_expiry`]) it keeps the last value: no leap second has been
/// added since 2017 and they are to stop by 2035, so that is right unless one is announced,
/// and a newer list then needs a newer build.
fn tai_minus_utc(utc_seconds: i64) -> i64 {
    let mut value = 10;
    for &(from, d) in LEAPS.iter() {
        if utc_seconds >= from {
            value = i64::from(d);
        }
    }
    value
}

/// When the built-in leap second list expires, as a UTC second count.
pub fn list_expiry() -> i64 {
    LEAP_LIST_EXPIRES
}

/// A clock on Mars: which place its zone is named for, and that place's longitude.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Mars {
    /// Which place the zone is named for (see [`Place`]).
    pub place: Place,
    /// East longitude in hundredths of a degree, -18000 to 18000.
    pub longitude: i16,
}

/// How a zone on Mars is named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// `Mars/Coordinated`.
    Coordinated,
    /// A place in the catalogue of worlds, such as `Mars/Jezero`.
    Named(&'static str),
    /// `Mars/150.2E`: only a longitude.
    Longitude,
}

/// The moment the Mars Sol Date's sol 0 starts, in nanoseconds of TT since 1970-01-01T00:00:00
/// TT. It is JD_TT 2405522.0028779. Julian date 2440587.5 is 1970-01-01T00:00 TT, so it is
/// 35065.4971221 days (350654971221 units of 1e-7 day, 8.64e6 ns each) before.
const EPOCH_NS: i128 = -350_654_971_221 * 8_640_000;

/// The length of a sol in nanoseconds: 1.0274912517 days is 88775.24414688 s.
const SOL_NS: i128 = 88_775_244_146_880;

impl Mars {
    /// The day number (the whole part of the Sol Date at this clock's longitude) and the
    /// second of that day (0 to 86399, rounding down) at `utc_seconds`.
    pub fn day_and_second(&self, utc_seconds: i64) -> (i64, u32) {
        let (n, d) = self.scaled(utc_seconds);
        let day = n.div_euclid(d);
        let into = n.rem_euclid(d);
        // `into / d` of a day has passed; 86400 seconds in a clock day.
        (day as i64, (into * 86_400 / d) as u32)
    }

    /// The count of Mars's minutes (as a whole number, rounding down) at this clock.
    fn minute_count(&self, utc_seconds: i64) -> i128 {
        let (n, d) = self.scaled(utc_seconds);
        (n * 1440).div_euclid(d)
    }

    /// The day count as the fraction `n / d` of days since day 0, at this longitude, where
    /// `d` is the day's length in nanoseconds times 36,000 (so longitudes in hundredths of
    /// a degree need no rounding).
    fn scaled(&self, utc_seconds: i64) -> (i128, i128) {
        let u = utc_seconds.clamp(-FAR, FAR);
        let tt_ns = (i128::from(u) + i128::from(tai_minus_utc(u))) * NS + TT_MINUS_TAI_NS;
        let since = tt_ns - EPOCH_NS;
        (since * 36_000 + i128::from(self.longitude) * SOL_NS, SOL_NS * 36_000)
    }

    /// The first UTC second after `utc_seconds` at which the clock shows a new minute.
    pub fn next_minute(&self, utc_seconds: i64) -> i64 {
        let u = utc_seconds.clamp(-FAR, FAR);
        let (n, d) = self.scaled(u);
        let wanted = ((n * 1440).div_euclid(d) + 1) * d; // the next minute boundary, times 1440
        // One more UTC second adds this much to `n * 1440`.
        let step = NS * 36_000 * 1440;
        let k = ((wanted - n * 1440) + step - 1) / step;
        let mut at = u + k.max(1) as i64;
        // A leap second in between moves the answer by a second at most; check against the
        // clock itself and move on until it really shows the new minute.
        while self.minute_count(at) <= self.minute_count(u) && at < FAR {
            at += 1;
        }
        at.max(utc_seconds.saturating_add(1))
    }
}

/// Parses the part after `Mars/`: `Coordinated`, a place in the catalogue of worlds, or a
/// longitude such as `150.2E`.
pub(crate) fn parse_mars(rest: &str) -> Option<Mars> {
    if rest == "Coordinated" {
        return Some(Mars { place: Place::Coordinated, longitude: 0 });
    }
    if let Some(place) = pbr_worlds::find("Mars")?.places.iter().find(|p| p.name == rest) {
        // Rounded to a hundredth, away from zero as people do it; `as` alone would cut off.
        let half = if place.longitude < 0.0 { -0.5 } else { 0.5 };
        let longitude = (place.longitude * 100.0 + half) as i16;
        return Some(Mars { place: Place::Named(place.name), longitude });
    }
    let longitude = pbr_worlds::longitude(rest)?;
    Some(Mars { place: Place::Longitude, longitude })
}

/// Writes the zone's name, which [`parse_mars`] reads back.
impl fmt::Display for Mars {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.place {
            Place::Coordinated => f.write_str("Mars/Coordinated"),
            Place::Named(name) => write!(f, "Mars/{name}"),
            Place::Longitude => {
                f.write_str("Mars/")?;
                pbr_worlds::write_longitude(f, self.longitude)
            }
        }
    }
}

/// `utc_seconds` as the moment `lib/worlds` counts in: the whole seconds of Terrestrial Time.
/// (The odd 0.184 of a second is far less than a clock for another world is out by.)
pub(crate) fn terrestrial(utc_seconds: i64) -> i64 {
    let u = utc_seconds.clamp(-FAR, FAR);
    u + tai_minus_utc(u) + 32
}

/// The UTC second at which it is `terrestrial` seconds of Terrestrial Time.
pub(crate) fn utc_of(terrestrial: i64) -> i64 {
    // The count of leap seconds barely changes, so the one a minute or so later is right but
    // for the moments around a leap second itself, where a clock is a second out for a second.
    terrestrial - 32 - tai_minus_utc(terrestrial - 32 - 37)
}

/// For tests: TAI - UTC at a moment.
#[cfg(test)]
pub(crate) fn tai_minus_utc_pub(utc_seconds: i64) -> i64 {
    tai_minus_utc(utc_seconds)
}
