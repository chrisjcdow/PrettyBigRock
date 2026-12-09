// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Clocks for other worlds: Mars first (note 0041, decision 9 and section 5).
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

/// A world's clock: when its day count starts, how long its day is, and where on it the clock
/// is kept.
#[derive(Clone, Copy, Debug)]
pub(crate) struct World {
    /// The world's name, the first part of its zones' names (`Mars`).
    pub body: &'static str,
    /// Which place the zone is named for (see [`Place`]).
    pub place: Place,
    /// The moment day number 0 starts, in nanoseconds of TT since 1970-01-01T00:00:00 TT.
    epoch_ns: i128,
    /// The length of the world's day in nanoseconds.
    day_ns: i128,
    /// East longitude in hundredths of a degree, -18000 to 18000.
    pub longitude: i16,
}

/// How a world zone is named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// `Mars/Coordinated`.
    Coordinated,
    /// `Mars/Jezero`.
    Jezero,
    /// `Mars/Gale`.
    Gale,
    /// `Mars/150.2E`: only a longitude.
    Longitude,
}

/// The named places on Mars: full name, text for pickers, east longitude in hundredths of a degree.
pub(crate) const NAMED: [(Place, &str, &str, i16); 3] = [
    (Place::Coordinated, "Mars/Coordinated", "Mars Coordinated Time, at the prime meridian", 0),
    (Place::Jezero, "Mars/Jezero", "Jezero crater, where Perseverance landed", 7745),
    (Place::Gale, "Mars/Gale", "Gale crater, where Curiosity landed", 13744),
];

impl World {
    /// Mars, by the Mars24 definition, at `longitude` (hundredths of a degree east).
    pub fn mars(place: Place, longitude: i16) -> World {
        World {
            body: "Mars",
            place,
            // MSD 0 is JD_TT 2405522.0028779. Julian date 2440587.5 is 1970-01-01T00:00 TT, so
            // it is 35065.4971221 days (350654971221 units of 1e-7 day, 8.64e6 ns each) before.
            epoch_ns: -350_654_971_221 * 8_640_000,
            // 1.0274912517 days is 88775.24414688 s.
            day_ns: 88_775_244_146_880,
            longitude,
        }
    }

    /// The day number (the whole part of the Sol Date at this clock's longitude) and the
    /// second of that day (0 to 86399, rounding down) at `utc_seconds`.
    pub fn day_and_second(&self, utc_seconds: i64) -> (i64, u32) {
        let (n, d) = self.scaled(utc_seconds);
        let day = n.div_euclid(d);
        let into = n.rem_euclid(d);
        // `into / d` of a day has passed; 86400 seconds in a clock day.
        (day as i64, (into * 86_400 / d) as u32)
    }

    /// The count of this world's minutes (as a whole number, rounding down) at this clock.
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
        let since = tt_ns - self.epoch_ns;
        (since * 36_000 + i128::from(self.longitude) * self.day_ns, self.day_ns * 36_000)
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

/// Parses the part after `Mars/`: `Coordinated`, a named place, or a longitude such as `150.2E`
/// or `24.6W`: digits, then up to two decimals, then `E` or `W`, 0 to 180.
pub(crate) fn parse_mars(rest: &str) -> Option<World> {
    for (place, name, _, longitude) in NAMED {
        if name.strip_prefix("Mars/") == Some(rest) {
            return Some(World::mars(place, longitude));
        }
    }
    let (number, east) = if let Some(n) = rest.strip_suffix('E') {
        (n, true)
    } else {
        (rest.strip_suffix('W')?, false)
    };
    let (whole, fraction) = match number.split_once('.') {
        Some((w, f)) => (w, f),
        None => (number, ""),
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty()
        || whole.len() > 3
        || !digits(whole)
        || fraction.len() > 2
        || !digits(fraction)
    {
        return None;
    }
    // A decimal point must be followed by something (`12.E` is refused).
    if number.contains('.') && fraction.is_empty() {
        return None;
    }
    let mut hundredths = whole.parse::<i32>().ok()? * 100;
    if !fraction.is_empty() {
        let f = fraction.parse::<i32>().ok()?;
        hundredths += if fraction.len() == 1 { f * 10 } else { f };
    }
    if hundredths > 18_000 {
        return None;
    }
    let signed = if east { hundredths } else { -hundredths };
    Some(World::mars(Place::Longitude, signed as i16))
}

/// The zone's name, written into `buf`; gives the length.
pub(crate) fn write_name(w: &World, buf: &mut [u8; 24]) -> usize {
    let mut len = 0;
    let mut put = |bytes: &[u8]| {
        buf[len..len + bytes.len()].copy_from_slice(bytes);
        len += bytes.len();
    };
    match w.place {
        Place::Longitude => {
            put(w.body.as_bytes());
            put(b"/");
            let a = i32::from(w.longitude).abs();
            let (whole, frac) = (a / 100, a % 100);
            let mut digits = [0u8; 3];
            let mut n = 0;
            for (i, div) in [100, 10, 1].into_iter().enumerate() {
                let digit = (whole / div % 10) as u8;
                if digit != 0 || n > 0 || i == 2 {
                    digits[n] = b'0' + digit;
                    n += 1;
                }
            }
            put(&digits[..n]);
            if frac != 0 {
                put(b".");
                put(&[b'0' + (frac / 10) as u8]);
                if frac % 10 != 0 {
                    put(&[b'0' + (frac % 10) as u8]);
                }
            }
            put(if w.longitude < 0 { b"W" } else { b"E" });
        }
        named => {
            for (place, name, _, _) in NAMED {
                if place == named {
                    put(name.as_bytes());
                }
            }
        }
    }
    len
}

/// For tests: TAI - UTC at a moment.
#[cfg(test)]
pub(crate) fn tai_minus_utc_pub(utc_seconds: i64) -> i64 {
    tai_minus_utc(utc_seconds)
}
