# The catalogue of worlds

These files are what PrettyBigRock knows about other worlds
([design note 0044](../../docs/design/0044-clocks-for-other-worlds.md)). `cargo xtask worlds`
checks them and compiles them into `lib/worlds/src/table.rs`. To add a world, add a record here,
run that, and add a test.

A record starts with `world NAME`; the indented lines after it are its facts, one to a line. `#`
starts a comment. Text is in double quotes. Names use `_` for a space, as time zones do. Moments
are Julian dates (a count of days that astronomers use; 2451545 is 1 January 2000, 12:00) in
Terrestrial Time. Angles are in degrees, and orbits are measured from the ecliptic (the plane of
Earth's orbit) and equinox of 2000.

| Line | What it says |
| --- | --- |
| `kind KIND` | `planet`, `moon`, `dwarf`, `asteroid`, `comet`, `craft`, `exoplanet`, `star`, `galaxy`, or `home` (Earth, once) |
| `orbits NAME` | what it goes round |
| `elements A E I L PERI NODE`, `rates ...` | a planet's mean orbit in 2000, and its change in a century: size (AU), eccentricity, tilt, mean longitude, longitudes of the perihelion and the node |
| `extra B C S F` | the outer planets' correction to the mean longitude (JPL's table 2b) |
| `at JD A E I NODE PERI M N` | an orbit as it was on one date (repeated): PERI is the argument of the perihelion, M the mean anomaly, N the degrees moved in a day |
| `moving JD X Y Z VX VY VZ` | where a spacecraft was on one date (AU from the Sun), and its speed (AU a day); repeated |
| `away KM` | a moon's mean distance from its planet; only the Moon needs it |
| `passes JD DAYS` | when a planet of another star passed in front of it (or, for one that never does, between it and us), and the length of its year |
| `light-years N` | the distance of a star, its planets, or a galaxy |
| `pole RA RATE DEC RATE` | where the north pole points, and its change in a century |
| `spin W RATE [QUAD]` | the angle of the prime meridian at the start of 2000, degrees a day, and degrees a day squared |
| `wobble ANGLE RATE RA DEC W` | a small swing of the pole and meridian: the angle at 2000, its change in a century, and how far each swings. Swings under a twentieth of a degree are left out: they are a fifth of a clock's minute |
| `known JD JD` | the rotation is only known between these dates |
| `clock mars24` | Mars: `lib/tz` keeps its time, by NASA's own method |
| `surface yes` or `no` | whether there is ground to stand on |
| `sure N` | how close the time is between 2000 and 2050, in the world's own minutes (a 1440th of its day), compared with JPL Horizons |
| `place NAME LAT LON "TEXT"` | a named spot, as `10.573S 167.665E` |
| `note "TEXT"` | one line about the world |
| `doubt "TEXT"` | what isn't certain, in words |
| `source "TEXT"` | where the numbers came from: every record has at least one |

The numbers come only from public sources: the IAU's report on rotation and its gazetteer of names,
JPL's tables and its Horizons service, NASA's Mars24 method, and the NASA Exoplanet Archive. None of
them has endorsed PrettyBigRock.
