// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Tests: our answers against JPL Horizons', facts anyone can look up, and names.

use super::*;

/// The moment of a Julian date in Terrestrial Time.
fn julian(jd: f64) -> Moment {
    Moment(jd - 2_451_545.0)
}

/// Seconds of Terrestrial Time since 1970 at a UTC date's day count and time, near enough
/// (`lib/tz` does this exactly).
fn seconds(days: i64, hours: i64, minutes: i64) -> i64 {
    days * 86_400 + hours * 3600 + minutes * 60 + 69
}

/// 27 December 2026, 12:00 UTC.
const NOW: i64 = 1_798_372_800 + 69;

fn light_minutes(world: &World, at: Moment) -> f64 {
    match world.light(at) {
        Some(Light::Seconds(s)) => s / 60.0,
        other => panic!("{}: {other:?}", world.name),
    }
}

/// One line of `tests/data/worlds/horizons.txt` (its first lines say how it was made).
struct Reference {
    world: &'static World,
    /// The moment here, and the one there when the light that arrives here then set out.
    here: Moment,
    there: Moment,
    light_minutes: f64,
    noon: Option<f64>,
}

fn references() -> Vec<Reference> {
    include_str!("../../../tests/data/worlds/horizons.txt")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|line| {
            let words: Vec<&str> = line.split(' ').collect();
            let (jd, light): (f64, f64) = (words[1].parse().unwrap(), words[2].parse().unwrap());
            Reference {
                world: find(words[0]).unwrap(),
                here: julian(jd),
                there: julian(jd - light / 1440.0),
                light_minutes: light,
                noon: words[3].parse().ok(),
            }
        })
        .collect()
}

#[test]
fn distances_are_as_horizons_has_them() {
    let all = references();
    for r in &all {
        let off = (light_minutes(r.world, r.here) - r.light_minutes).abs() * 60.0;
        // The worst are Titan and Uranus, by 15 seconds in over an hour, around 1950 and 2100.
        assert!(off < 16.0, "{} is {off} s of light out at {:?}", r.world.name, r.here);
    }
    // Every world of the Sun's is compared, but Earth.
    for w in
        WORLDS.iter().filter(|w| !matches!(w.motion, Motion::Passes { .. } | Motion::Far { .. }))
    {
        let n = all.iter().filter(|r| r.world.name == w.name).count();
        assert!(n >= 5 || w.kind == Kind::Home, "{} is compared {n} times", w.name);
    }
}

#[test]
fn a_spacecrafts_path_holds_for_25_years() {
    // From where each was long ago, to where JPL has it at the end of its table.
    let mut checked = 0;
    for w in &WORLDS {
        let Motion::Moving(dates) = &w.motion else { continue };
        let last = dates.last().unwrap();
        for d in dates.iter().filter(|d| last.day - d.day < DRIFT) {
            let p = coast(d.place, d.speed, last.day - d.day);
            let off = p.iter().zip(last.place).map(|(a, b)| (a - b) * (a - b)).sum::<f64>().sqrt();
            assert!(off * AU_SECONDS < 60.0, "{}: {} s from {}", w.name, off * AU_SECONDS, d.day);
            checked += 1;
        }
    }
    assert!(checked > 25, "{checked}");
}

#[test]
fn times_are_as_close_to_horizons_as_the_catalogue_says() {
    let mut compared = 0;
    for r in references() {
        let (Some(noon), Some(sure)) = (r.noon, r.world.sure_minutes()) else { continue };
        let spin = r.world.spin.as_ref().unwrap();
        if spin.known.as_ref().is_some_and(|k| r.there.0 < k.from || r.there.0 > k.to) {
            assert_eq!(r.world.time(0.0, r.there), None, "{}", r.world.name);
            continue;
        }
        // A degree is four minutes, whatever the length of the day.
        let off = half_turn(r.world.noon_longitude(r.there).unwrap() - noon).abs() * 4.0;
        // `sure` is said of 2000 to 2050; fifty years outside that, a spin that isn't known
        // to the last digit (Vesta's) has drifted further.
        let allowed = if (0.0..18_263.0).contains(&r.there.0) { sure } else { 3.0 * sure };
        assert!(off <= allowed, "{} is {off} minutes out at {:?}", r.world.name, r.there);
        // And the clock agrees with the longitude where it is noon.
        let time = r.world.time(noon, r.there).unwrap();
        let past_noon = (f64::from(time.second) / 60.0 - 720.0).abs();
        assert!(past_noon <= allowed + 0.02, "{}: {time:?}", r.world.name);
        compared += 1;
    }
    assert!(compared > 400, "{compared}");
}

#[test]
fn days_are_as_long_as_books_say() {
    let days = |name| find(name).unwrap().day_seconds().unwrap() / 86_400.0;
    let near = |a: f64, b: f64, by: f64| assert!((a - b).abs() < by, "{a}, not {b}");
    near(days("Venus"), 116.75, 0.01);
    near(days("Moon"), 29.5306, 0.001);
    // A day on Mercury is two of its years, of 87.969 days.
    near(days("Mercury"), 2.0 * 87.969, 0.02);
    near(days("Jupiter") * 24.0, 9.9259, 0.001);
    // Titan turns in 15.945 days, and Saturn's year hides one of those turns in 675.
    near(days("Titan"), 15.945 * 675.0 / 674.0, 0.001);
    // On Venus and Uranus the Sun rises in the west; and on Pluto and Triton, whose north poles
    // are the ones they turn anticlockwise about or the IAU calls north.
    let west: Vec<&str> = WORLDS.iter().filter(|w| w.sunrise_in_west()).map(|w| w.name).collect();
    assert_eq!(west, ["Venus", "Uranus", "Triton"]);
}

#[test]
fn a_clock_goes_forward_through_every_day() {
    for w in WORLDS.iter().filter(|w| w.keeps_time()) {
        let day = w.day_seconds().unwrap();
        for longitude in [-180.0, -77.3, 0.0, 121.5, 180.0] {
            // The day J2000 was in is day 0, everywhere.
            assert_eq!(w.time(longitude, Moment(0.0)).unwrap().day, 0, "{}", w.name);
            for start in [-1_577_836_800, J2000_SECONDS - 40_000, NOW] {
                let at = |i: i64| {
                    let s = start + (day / 50.0 * i as f64) as i64;
                    let t = w.time(longitude, Moment::from_seconds(s)).unwrap();
                    t.day * 86_400 + i64::from(t.second)
                };
                for i in 0..170 {
                    let went = at(i + 1) - at(i);
                    // About a fiftieth of a day, never a whole one. Mercury may stand still, and
                    // go back a little.
                    let least = if w.name == "Mercury" { -400 } else { 600 };
                    assert!((least..4000).contains(&went), "{} {longitude} {i}: {went}", w.name);
                }
            }
        }
    }
}

#[test]
fn apollo_11_landed_in_the_lunar_morning() {
    // 20 July 1969, 20:17 UTC. The mission chose a low Sun, about 10 degrees up in the east,
    // for its long shadows: 40 minutes after a sunrise at six.
    let spot = Spot::parse("Moon/Tranquility").unwrap();
    let t = spot.time(Moment::from_seconds(seconds(-165, 20, 17))).unwrap();
    assert_eq!((t.second / 3600, t.second / 60 % 60 / 10), (6, 4), "{t:?}");
}

#[test]
fn how_far_things_are_at_the_end_of_2026() {
    let now = Moment::from_seconds(NOW);
    // Voyager 1 passed one light-day in November 2026.
    let v = light_minutes(find("Voyager-1").unwrap(), now) / 60.0;
    assert!((24.0..24.1).contains(&v), "{v}");
    // Jupiter is always between 32 and 54 minutes away.
    for i in 0..1000 {
        let j = light_minutes(find("Jupiter").unwrap(), Moment(f64::from(i) * 11.0));
        assert!((32.5..54.0).contains(&j), "{j}");
    }
    assert_eq!(find("Sirius").unwrap().light(now), Some(Light::Years(8.601)));
}

#[test]
fn years_are_counted_from_2000() {
    let now = Moment::from_seconds(NOW);
    let year = |name| find(name).unwrap().year(now).unwrap();
    // 27 years, less a few days, of 365.256 days.
    assert_eq!(year("Earth").count, 26);
    assert_eq!((year("Neptune").count, year("Neptune").thousandths), (0, 163));
    // A year of TRAPPIST-1e's is 6.1 days, and a moon's is its planet's.
    assert_eq!(year("TRAPPIST-1/e").count, 1616);
    assert_eq!(year("Titan"), year("Saturn"));
    assert_eq!(find("Voyager-1").unwrap().year(now), None);
    assert_eq!(find("Andromeda").unwrap().year(now), None);
    // Its year began when it passed in front of its star.
    let e = find("TRAPPIST-1/e").unwrap();
    let passed = julian(2_457_660.367_662_1);
    assert!(e.year(Moment(passed.0 + 0.01)).unwrap().thousandths < 5);
    assert!(e.year(Moment(passed.0 - 0.01)).unwrap().thousandths > 995);
}

#[test]
fn names_find_spots_and_are_written_back() {
    let good = [
        "Titan/Huygens",
        "Titan",
        "Ceres/120E",
        "Ceres/12.5W",
        "Ceres/0.05W",
        "Jupiter/System-III",
        "TRAPPIST-1/e",
        "Voyager-1",
        "Moon/180W",
    ];
    for name in good {
        let spot = Spot::parse(name).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(spot.to_string(), name);
        assert_eq!(Spot::parse(name), Some(spot));
    }
    assert_eq!(Spot::parse("Ceres/12.50W"), Spot::parse("Ceres/12.5W"));
    assert_ne!(Spot::parse("Titan"), Spot::parse("Titan/0E"));
    for name in [
        "",
        "/",
        "Titan/",
        "titan",
        "Titan/huygens",
        "Titan/200E",
        "Titan/180.01E",
        "Titan/12.E",
        "Titan/1.234E",
        "Titan/-5E",
        "Titan/E",
        "Titan/+1E",
        "Voyager-1/10E",
        "TRAPPIST-1",
        "TRAPPIST-1/e/10E",
        "Sirius/b",
        "Titan/Huygens/x",
    ] {
        assert_eq!(Spot::parse(name), None, "{name}");
    }
}

#[test]
fn what_isnt_known_isnt_said() {
    let now = Moment::from_seconds(NOW);
    for name in ["67P", "Ryugu", "Voyager-1", "TRAPPIST-1/e", "Sirius", "Earth"] {
        let w = find(name).unwrap();
        assert!(w.time(0.0, now).is_none() && !w.keeps_time(), "{name}");
    }
    // While Rosetta was there, 67P's time was known.
    assert!(find("67P").unwrap().time(0.0, julian(2_457_000.0)).is_some());
    // Voyager 1's distance isn't given before the dates the catalogue has.
    assert_eq!(find("Voyager-1").unwrap().light(Moment(-8000.0)), None);
}

#[test]
fn the_next_change_is_when_the_minute_changes() {
    for w in &WORLDS {
        let spot = Spot { world: w, whereabouts: Whereabouts::World };
        let mut s = NOW;
        for _ in 0..40 {
            let next = spot.next_change(s);
            assert!(next > s, "{}", w.name);
            let shown = |s| spot.time(Moment::from_seconds(s)).map(|t| t.second / 60);
            if shown(s).is_some() {
                // Nothing changed in between, so the clock on screen was never wrong; and it
                // doesn't wait past its own minute.
                assert_eq!(shown(next - 1), shown(s), "{}", w.name);
                let minute = w.day_seconds().unwrap() / 1440.0;
                assert!(((next - s) as f64) < 3.0 * minute + 2.0, "{}: {}", w.name, next - s);
            } else {
                assert!(next - s <= 600, "{}", w.name);
            }
            s = next;
        }
    }
}

#[test]
fn any_moment_at_all_gets_an_answer() {
    for w in &WORLDS {
        let spot = Spot { world: w, whereabouts: Whereabouts::Longitude(-18_000) };
        for s in [i64::MIN, i64::MIN / 2, -1 << 45, -1, 0, NOW, 1 << 45, i64::MAX - 1] {
            let at = Moment::from_seconds(s);
            let _ = (w.light(at), w.year(at), w.noon_longitude(at));
            if let Some(t) = spot.time(at) {
                assert!(t.second < 86_400);
            }
            assert!(spot.next_change(s) > s, "{} at {s}", w.name);
        }
        let _ = spot.next_change(i64::MAX);
    }
}
