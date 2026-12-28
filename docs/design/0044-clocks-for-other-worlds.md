# 0044: Clocks for other worlds

Status: Accepted · 8 December 2026, accepted 8 December 2026 (from its key decisions) · Built 27 December 2026 (M8 stage 10) · Related: note 0041 (time zones; Mars's clocks and several
clocks at once, section 5), 0024 (the desktop's taskbar), 0043 (stage 10); `docs/m8-plan.md`
(note 0044, added at Chris's request); milestone M8, or M9's start

## The problem

Note 0041 gave PrettyBigRock Mars's clocks and let the taskbar show several clocks at once.
Chris would like as many of the Solar System's worlds as possible, and beyond it where that
means something. What "the time there" means differs from world to world, and the honest
answer is sometimes "nobody knows":

- a planet or moon with a surface and a known rotation has a **time of day**: where the Sun is
  in its sky, as a sundial shows it;
- a gas giant has no surface, only an agreed rotation of its magnetic field;
- a spacecraft has no day, but it has a **distance**, and a signal takes hours to reach it;
- a planet around another star has a **year** we can count precisely (from when it passes in
  front of its star), but almost never a known day;
- a star or a galaxy has only a distance: the light we see left it long ago.

## Key decisions

1. **A catalogue of worlds, as data**: `data/worlds/`, one line per object, each line naming
   the published source of its numbers. Adding an object is one line and a test. The
   catalogue is compiled into **`lib/worlds`** (by `cargo xtask worlds`, checked in, as the
   time zones are).
2. **What a clock shows depends on what is known, and it says so plainly**:
   - **time of day**: local solar time where a world has a surface (or an agreed rotation) and
     the IAU's published rotation model; with a count of its days and years;
   - **distance**: how far it is from Earth now, in light-minutes, light-hours or light-years;
   - **year**: for planets around other stars, how many times it has gone round since a
     reference date, and how far through this year it is;
   - and where a time of day isn't known, the clock says "Time of day unknown", never a guess.
3. **Mars stays exact** (note 0041: Mars24's Mars Coordinated Time and sols, to the second).
   **The other worlds' times are within a few minutes**, shown to the minute, and the hover
   says how sure the figure is (Saturn's day, for example, is known only to about a minute).
4. **What it starts with**:
   - **Planets**: Mercury, Venus, Earth, Mars, Jupiter, Saturn, Uranus, Neptune.
   - **Moons**: the Moon; Phobos and Deimos; Io, Europa, Ganymede and Callisto; Titan and
     Enceladus; Triton; Charon.
   - **Dwarf planets, asteroids and comets that spacecraft have visited**: Pluto, Ceres, Vesta,
     Bennu, Ryugu, and comet 67P (whose day changes at each pass of the Sun, so its line has
     dates).
   - **Spacecraft**: Voyager 1 and 2, New Horizons, Parker Solar Probe; and the Mars rovers
     as places on Mars.
   - **Beyond**: planets of Proxima Centauri, TRAPPIST-1 (all seven), 51 Pegasi, Kepler-186
     and others whose orbits are well measured; a few nearby stars (Alpha Centauri, Sirius,
     Betelgeuse) and galaxies (Andromeda), by distance only.
5. **Every world can be an extra clock**, through note 0041's `clocks` setting and the same
   names: `Moon/Tranquility` (where Apollo 11 landed), `Titan/Huygens`, `Jupiter/System-III`,
   `TRAPPIST-1/e`, `Voyager-1`, or any world with a longitude (`Ceres/120E`). The Time zone…
   dialog's "Also show" list gains a **Solar System** region and a **Beyond** region, and every
   clock's hover shows its distance in light-time and one line about the world ("On Venus the
   Sun rises in the west, and a day lasts 117 Earth days").
6. **Our own conventions are marked as ours**: outside Earth and Mars there are no official
   calendars, so day and year counts start from the astronomers' usual reference moment
   (1 January 2000, 12:00 TT, "J2000") and are labelled "since 2000". When the IAU or a space
   agency publishes a world's official time (the Moon's Coordinated Lunar Time first), we
   follow it.
7. **The numbers come from public sources only**: the IAU's report on rotation models
   (Archinal and others, the Working Group on Cartographic Coordinates and Rotational
   Elements), JPL's tables of planetary and satellite orbits (US government work, public
   domain), JPL Horizons for the spacecraft, and NASA's Exoplanet Archive (which asks to be
   acknowledged: About does). No outside code.

## The design

### 1. The catalogue

`data/worlds/solar-system.txt`, `spacecraft.txt` and `beyond.txt`, in the settings files'
style, one record per world:

```text
world Venus
  kind planet
  orbits Sun elements jpl-approx-2a              # JPL's table 2a, valid 3000 BC to AD 3000
  rotation iau-2015 pole 272.76 67.16 w 160.20 -1.4813688   # degrees, degrees/day; retrograde
  surface yes
  note "The Sun rises in the west, and a day lasts 117 Earth days."
  source "Archinal et al. 2018, Celest. Mech. Dyn. Astr. 130:22, table 1"
```

- **`orbits`**: what it goes round and how: JPL's mean elements for planets, JPL's satellite
  mean elements for moons, a position and velocity at a date for a spacecraft beyond the
  planets (where it moves in a near-straight line, so this is accurate to seconds of light-time
  for years), a period and reference passage for a planet of another star.
- **`rotation`**: the IAU's pole direction and prime meridian angle with its rate (so a
  longitude means what it means on the IAU's maps), or `unknown`.
- **`surface`**: `yes`, `no` (a gas giant: times are of its agreed rotation), or absent.
- **`places`**: named spots, with latitude and longitude from the mission or the IAU's
  gazetteer (`place Tranquility 0.6741N 23.4730E "Apollo 11, 1969"`).
- Every record has a `source`; the compiler refuses one without. The file's own tests check
  each value against the source's own example where it gives one.

### 2. Working out the time

- **Where the Sun is**: from the world's position around the Sun (for a moon, its planet's: the
  moon's own offset changes the Sun's direction by less than the clock shows) and the world's
  rotation at that moment, the compiler's tables give the longitude where the Sun is overhead.
- **Local solar time** at longitude λ is then 12:00 plus the angle from that point to λ, at
  the world's own day length: a sundial's time. (For Mars, note 0041's *mean* solar time is
  used instead, as Mars's missions do.)
- **Days and years "since 2000"**: whole solar days and whole orbits since J2000 at that place.
- **Light-time from Earth**: the distance between Earth's position and the world's, divided by
  the speed of light. Hover: "Light from Jupiter takes 43 minutes to reach us now" (between
  33 and 54, as Earth and Jupiter move).
- **Beyond**: a planet's year count is whole orbits since its reference passage; its light-time
  is its star's distance in light-years ("Light arriving now left Proxima Centauri in 2022").
  For stars and galaxies, only that sentence.
- **`lib/tz`'s Zone** gains this as a world clock (note 0041, section 5): "what is the local
  time, and when does the shown minute next change?" Long days are cheap: a world's
  "minute" is a 1440th of its day, so a Venus clock's minute changes about every two Earth
  hours, Mercury's every three, and the Moon's every half hour; the desktop's timers stay few.

### 3. Showing it

- **Taskbar**: as note 0041, with the world's name as the label (`Titan 14:02`, `Voyager-1
  23h 52m`, `TRAPPIST-1e yr 4512`). A clock with no time of day shows its distance or year.
- **Hover**: the full card: time of day (or "unknown"), day and year since 2000, distance in
  light-time, how sure the time is, the world's one-line note.
- **The shell**: `date Titan/Huygens`, `worlds` lists every world and its places, `worlds
  jupiter` the Jovian ones.

## Testing

- **Against JPL Horizons** (the reference everyone uses): a table of answers for each world at
  20 moments from 1950 to 2100 (the Sun's sub-point longitude, the distance from Earth), fetched
  once by hand with the date and query recorded, committed in `tests/data/worlds/`. Our times
  must agree to within each world's stated accuracy. Tests never fetch (Q7).
- **Known facts as tests**: Venus's day is about 116.75 Earth days and its Sun rises in the
  west; Mercury's day is two of its years; the Moon's day is 29.53 Earth days; at Tranquility,
  Apollo 11's landing (20 July 1969, 20:17 UTC) was in the lunar morning; TRAPPIST-1e's year is
  6.10 days; Voyager 1 is about a light-day from Earth by late 2026.
- **The catalogue**: every record has a source; every place's world exists; every name is
  unique; the compiler is deterministic.
- **Fuzzed**: the catalogue's reader (it reads only our checked-in file, but it is a parser).

## Alternatives considered

- **Only Earth and Mars** (note 0041 alone): simple, but Chris asked for more, and once one
  world fits, the rest are data.
- **A full ephemeris (JPL's DE440)**: accurate to metres, but gigabytes in its full form and
  far beyond what a clock to the minute needs; the mean elements are enough.
- **Inventing calendars** for worlds without them: fun, but it would be presented as fact;
  "since 2000" says honestly whose convention it is.
- **Guessing exoplanets' days** (for instance assuming they always face their star): most
  probably do, but "probably" isn't a clock.

## Open questions

- The Moon's Coordinated Lunar Time, once published.
- A small **Orrery** app: the worlds drawn in their places, with these clocks (Beyond).
- Mission sol counts ("Perseverance sol 1,754") and the Darian calendar for Mars (note 0041).
- New worlds as spacecraft arrive at them (an update carries the new catalogue).

## Changes

- 27 December 2026, on building the catalogue and `lib/worlds`:
  - **The format** is written down in `data/worlds/README.md`, a little changed from the sketch
    in section 1. It is compiled to Rust source (`lib/worlds/src/table.rs`), which the compiler
    checks, so nothing reads a table at run time; `lib/worlds-compiler` is the reader, and fuzzed.
  - **A moon is where its planet is**, and needs no orbit of its own: that changes the time by
    under a minute and the distance by a few seconds of light. The Moon has its mean distance.
  - **Dwarf planets, asteroids and 67P** use JPL's orbit for the nearest of many dates, since the
    planets pull their orbits about. Distances outside those dates aren't given.
  - **How close it is** (against 557 answers from Horizons, 1950 to 2100): distances within 15
    seconds of light; times within 2 minutes for every planet and moon, and between 2000 and 2050
    within 3 for Ceres and 10 for Vesta, whose published spin differs from the one JPL uses now.
  - **Three have no time of day today**: Ryugu (no public source we found says which way it faces
    at a moment), 67P (known only while Rosetta watched, in 2014 and 2015), and, from 2030, Bennu
    (its spin is speeding up).
  - **All counts of years start in 2000**, those of other stars' planets too; such a year starts
    when the planet passes in front of its star as seen from here.
  - **Local solar time runs forwards on every world**: where the Sun rises in the west, places
    to the west have their morning first. On Mercury the Sun stops and goes back for a few days
    around its closest point, and the clock does too, since that is what the sky does.
- 27 December 2026, on showing them:
  - **The user's own time zone must be able to tell the time.** `timezone` takes a world whose
    time of day is known for good (`Titan/Huygens`); `clocks` takes any (`Voyager-1`). In
    `lib/tz`, `setting` answers for the first and `clock` for both. In the Time zone… dialog,
    Use is switched off for a world that can only be an extra clock, and the window says why.
  - **Mars is in the Solar System region**, not one of its own, and UTC comes before the two new
    regions. Mars gains Meridiani, Gusev and Olympus Mons, from the catalogue.
  - **A world's name alone is a clock too** (`Ceres`): the one at its prime meridian.
  - **The card over the clocks** says more under each clock on another world: its years since
    2000, its distance, its line, and what isn't certain. Where that wouldn't fit the screen,
    it lists only the clocks. `date WORLD` says the same.
  - **`worlds`** lists them, `worlds jupiter` Jupiter and its moons, and `worlds titan` everything
    about one, with where its numbers come from.
  - **About** thanks the NASA Exoplanet Archive.
- 8 December 2026: accepted by Chris from its key decisions.
- 8 December 2026: first draft.
