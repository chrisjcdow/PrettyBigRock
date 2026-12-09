#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Christopher Cameron-Dow
"""mars_cross: checks lib/tz's Mars clocks against a second, independent one.

Used by lib/tz's `cross_check_mars_clocks` test (docs/design/0041, Testing, "Mars").
This clock is written from Allison and McEwen (2000), "A post-Pathfinder evaluation of
areocentric solar coordinates with improved timing recipes for Mars seasonal/diurnal climate
studies", and NASA GISS's "Mars24 Sunclock - Algorithm and Worked Examples":

  TT = UTC + (TAI - UTC) + 32.184 s;  JD_TT = 2440587.5 + TT / 86400   (TT since 1970-01-01)
  MSD = (JD_TT - 2405522.0028779) / 1.0274912517
  MTC = 24 h * frac(MSD);  LMST = MTC + east longitude / 15 h  (so the sol at a longitude is
  floor(MSD + longitude / 360)).

It uses Python's exact fractions, no floating point, and reads TAI - UTC straight from the
IERS list (data/tzdata/leap-seconds.list), not from lib/tz's generated table. Before 1972 the
value is taken as 10 s, as lib/tz does (note in lib/tz/src/world.rs).

Usage:
  mars_cross.py LEAPLIST DUMP

DUMP has one line per answer lib/tz gave: `LONGITUDE UTC SOL HOUR MINUTE SECOND`, the east
longitude in hundredths of a degree and UTC as seconds since 1970. It prints every line that
differs and exits 1 if there is any, else prints a summary and exits 0.
"""
import sys
from fractions import Fraction
from math import floor

NTP_TO_UNIX = 2208988800


def read_leaps(path):
    """[(POSIX second from which it applies, TAI - UTC)] from the IERS list."""
    out = []
    with open(path, encoding="ascii") as f:
        for line in f:
            if line.startswith("#") or not line.strip():
                continue
            t, d = line.split()[:2]
            out.append((int(t) - NTP_TO_UNIX, int(d)))
    return out


def tai_minus_utc(leaps, u):
    d = 10
    for t, v in leaps:
        if u >= t:
            d = v
    return d


def mars_clock(leaps, u, longitude_hundredths):
    """(sol, hour, minute, second) of the Mars clock at east longitude, at UTC second u."""
    tt = Fraction(u + tai_minus_utc(leaps, u)) + Fraction("32.184")
    jd_tt = Fraction("2440587.5") + tt / 86400
    msd = (jd_tt - Fraction("2405522.0028779")) / Fraction("1.0274912517")
    msd += Fraction(longitude_hundredths, 100) / 360
    sol = floor(msd)
    second = floor((msd - sol) * 86400)
    return sol, second // 3600, second % 3600 // 60, second % 60


def main():
    leaps = read_leaps(sys.argv[1])
    bad = 0
    count = 0
    with open(sys.argv[2], encoding="ascii") as f:
        for line in f:
            lon, u, *got = (int(x) for x in line.split())
            want = mars_clock(leaps, u, lon)
            count += 1
            if tuple(got) != want:
                bad += 1
                print(f"lon {lon} utc {u}: lib/tz says {tuple(got)}, this says {want}")
    if bad:
        print(f"{bad} of {count} differ")
        return 1
    print(f"mars_cross: {count} Mars clock readings agree")
    return 0


if __name__ == "__main__":
    sys.exit(main())
