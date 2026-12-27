// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! What clocks for other worlds say, in words, so that the taskbar and the shell say the same.
//!
//! This crate has no heap to build a `String` in. Each function here gives back a small value
//! that knows how to write itself (`impl Display` means "some type that `{}` can print"), and
//! the caller prints it wherever it likes.

use core::fmt::{self, Display, Formatter};

use crate::{Kind, Light, Moment, World, floor};

/// A name as people read it: `Kraken_Mare` is "Kraken Mare", `TRAPPIST-1/e` is "TRAPPIST-1 e".
pub fn plain(name: &'static str) -> impl Display {
    Plain(name)
}

struct Plain(&'static str);

impl Display for Plain {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        for (i, part) in self.0.split(['_', '/']).enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            f.write_str(part)?;
        }
        Ok(())
    }
}

/// The whole number nearest to `x`.
fn round(x: f64) -> u64 {
    floor(x + 0.5) as u64
}

/// How far away, as short as a taskbar needs: `1.3s`, `43m`, `23h 52m`, `4.2 ly`, `2.5M ly`
/// (`ly` is light-years).
impl Display for Light {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match *self {
            Light::Seconds(s) if s < 60.0 => write!(f, "{s:.1}s"),
            Light::Seconds(s) => match round(s / 60.0) {
                m @ 0..60 => write!(f, "{m}m"),
                m => write!(f, "{}h {:02}m", m / 60, m % 60),
            },
            Light::Years(y) if y < 100.0 => write!(f, "{y:.1} ly"),
            Light::Years(y) if y < 1e6 => write!(f, "{} ly", round(y)),
            Light::Years(y) => write!(f, "{:.1}M ly", y / 1e6),
        }
    }
}

/// `n` of something, with an `s` unless there is one.
struct Count(u64, &'static str);

impl Display for Count {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}{}", self.0, self.1, if self.0 == 1 { "" } else { "s" })
    }
}

/// A sentence about how far away `world` is: "Light from Jupiter takes 43 minutes to reach
/// us.", or "The light reaching us now left Sirius in 2018." It says nothing (writes nothing)
/// when the catalogue doesn't cover the moment.
pub fn distance(world: &'static World, at: Moment) -> impl Display {
    Distance(world, at)
}

struct Distance(&'static World, Moment);

impl Display for Distance {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let Distance(world, at) = *self;
        // Earth's own light is no news, and "the Moon" has its article.
        let the = if world.name == "Moon" { "the " } else { "" };
        let name = plain(world.name);
        match world.light(at) {
            None => Ok(()),
            Some(_) if world.kind == Kind::Home => Ok(()),
            Some(Light::Seconds(s)) => {
                write!(f, "Light from {the}{name} takes ")?;
                match round(s / 60.0) {
                    _ if s < 60.0 => write!(f, "{s:.1} seconds")?,
                    m @ 0..60 => write!(f, "{}", Count(m, "minute"))?,
                    m if m % 60 == 0 => write!(f, "{}", Count(m / 60, "hour"))?,
                    m => write!(f, "{} and {}", Count(m / 60, "hour"), Count(m % 60, "minute"))?,
                }
                f.write_str(" to reach us.")
            }
            Some(Light::Years(y)) => {
                write!(f, "The light reaching us now left {name} ")?;
                // The distances of nearby stars are known well enough to name the year.
                let year = floor(2000.0 + at.0 / 365.2425 - y) as i64;
                match y {
                    y if y < 100.0 => write!(f, "in {year}."),
                    y if y < 1e6 => write!(f, "about {} years ago.", round(y)),
                    y => write!(f, "about {:.1} million years ago.", y / 1e6),
                }
            }
        }
    }
}

/// What sort of world it is, in words: "moon of Saturn", "planet", "spacecraft".
pub fn kind(world: &'static World) -> impl Display {
    KindOf(world)
}

struct KindOf(&'static World);

impl Display for KindOf {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0.kind {
            Kind::Home => "home",
            Kind::Planet => "planet",
            Kind::Moon => return write!(f, "moon of {}", plain(self.0.parent)),
            Kind::Dwarf => "dwarf planet",
            Kind::Asteroid => "asteroid",
            Kind::Comet => "comet",
            Kind::Craft => "spacecraft",
            Kind::Exoplanet => return write!(f, "planet of {}", plain(self.0.parent)),
            Kind::Star => "star",
            Kind::Galaxy => "galaxy",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find;

    /// 27 December 2026, 12:00 UTC.
    const NOW: i64 = 1_798_372_800 + 69;

    #[test]
    fn distances_in_words() {
        let say = |name| distance(find(name).unwrap(), Moment::from_seconds(NOW)).to_string();
        assert_eq!(say("Moon"), "Light from the Moon takes 1.3 seconds to reach us.");
        assert_eq!(
            say("Voyager-1"),
            "Light from Voyager-1 takes 24 hours and 3 minutes to reach us."
        );
        assert_eq!(say("TRAPPIST-1/e"), "The light reaching us now left TRAPPIST-1 e in 1986.");
        assert_eq!(
            say("Proxima_Centauri/b"),
            "The light reaching us now left Proxima Centauri b in 2022."
        );
        assert_eq!(
            say("Betelgeuse"),
            "The light reaching us now left Betelgeuse about 548 years ago."
        );
        assert_eq!(
            say("Andromeda"),
            "The light reaching us now left Andromeda about 2.5 million years ago."
        );
        assert_eq!(say("Earth"), "");
    }

    #[test]
    fn distances_in_short() {
        for (light, short) in [
            (Light::Seconds(1.28), "1.3s"),
            (Light::Seconds(59.96 * 60.0), "1h 00m"),
            (Light::Seconds(2580.0), "43m"),
            (Light::Seconds(85_920.0), "23h 52m"),
            (Light::Years(4.244), "4.2 ly"),
            (Light::Years(548.0), "548 ly"),
            (Light::Years(2_482_000.0), "2.5M ly"),
        ] {
            assert_eq!(light.to_string(), short);
        }
        assert_eq!(kind(find("Titan").unwrap()).to_string(), "moon of Saturn");
        assert_eq!(kind(find("Voyager-1").unwrap()).to_string(), "spacecraft");
        assert_eq!(plain("Kraken_Mare").to_string(), "Kraken Mare");
        assert_eq!(plain("TRAPPIST-1/e").to_string(), "TRAPPIST-1 e");
    }
}
