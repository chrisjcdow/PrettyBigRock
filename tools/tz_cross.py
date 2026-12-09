#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Christopher Cameron-Dow
"""tz_cross: checks lib/tz's time zone answers against the reference tz compiler's.

Used by lib/tz's `cross_check_against_zic` test (docs/design/0041, decision 3 and Testing).
The tz database's own compiler, `zic`, compiled the same source into TZif files; Python's
`zoneinfo` reads those, so for every name this checks, from 1970 to 2100, that the offset,
the abbreviation and the summer-time flag agree at every change.

Usage:
  tz_cross.py DUMP ZICDIR

DUMP is lib/tz's own answers, written by the Rust test, one name after another:
  Z NAME ZONE              a name and the zone it leads to (the same, for a zone)
  I OFFSET ABBR SUMMER     the state at 1970-01-01T00:00:00Z (offset in seconds, SUMMER 0 or 1)
  C TIME OFFSET ABBR SUMMER   a change: from the moment TIME (seconds since 1970) on
ZICDIR is where `zic -d` wrote the compiled files, one per name.

What is checked, for each name:
  * the state at the start of 1970;
  * each change lib/tz lists: the state a second before it is the previous state, and at it,
    the new one, as zoneinfo says;
  * each transition in zic's own list (read from the TZif file's 64-bit block): zoneinfo's
    state at it and a second before agree with lib/tz's (so a change lib/tz misses is found);
  * for the years after zic's explicit list ends (2038 on), where zoneinfo works from the
    file's POSIX rule string, a sample every six hours in some years and every day in the
    rest up to 2100; and every 15 days from 2100 to 2500 (lib/tz lists its changes to 2500;
    zic's own are only compared to 2100), compared with lib/tz's state at that moment.

About the summer-time flag: lib/tz reports the tz database's own flag (`isdst` in TZif), which
is true for any time that is not standard time, including Ireland's winter time (a negative
amount of summer time, so Europe/Dublin's GMT in winter is "summer" and IST is not).
zoneinfo's `dst()` is `utcoffset - standard offset`, which is not zero for those too, so
`dst() != 0` agrees with the flag everywhere the file says it. Where a TZif type has
isdst = 1 but no standard type is near enough for zoneinfo to compare with, it reports one hour,
still not zero. Both ways of reading it are compared where they are available: for changes in
the explicit list the flag is also read straight from the file.
"""
import bisect
import datetime
import struct
import sys
import zoneinfo

END = 4102444800  # 2100-01-01T00:00:00Z
FAR_END = 16725225600  # 2500-01-01T00:00:00Z
UTC = datetime.timezone.utc
ZERO = datetime.timedelta(0)


def read_dump(path):
    """name -> (zone, initial state, [(time, state)]) from lib/tz's answers."""
    out = {}
    name = None
    with open(path, encoding="ascii") as f:
        for line in f:
            p = line.split()
            if p[0] == "Z":
                name = p[1]
                out[name] = [p[2], None, []]
            elif p[0] == "I":
                out[name][1] = (int(p[1]), p[2], p[3] == "1")
            elif p[0] == "C":
                out[name][2].append((int(p[1]), (int(p[2]), p[3], p[4] == "1")))
    return {k: (v[0], v[1], v[2]) for k, v in out.items()}


def tzif_transitions(path):
    """The transition times and the isdst of the type each begins, from the file's 64-bit
    block (version 2 or later), and the type in force before the first one."""
    with open(path, "rb") as f:
        data = f.read()
    if data[:4] != b"TZif":
        raise ValueError("not a TZif file")
    version = data[4]

    def header(at):
        isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt = struct.unpack(">6l", data[at + 20 : at + 44])
        return isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt

    isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt = header(0)
    at = 44 + timecnt * 4 + timecnt + typecnt * 6 + charcnt + leapcnt * 8 + isstdcnt + isutcnt
    size = 4
    if version >= ord("2"):
        if data[at : at + 4] != b"TZif":
            raise ValueError("no second header")
        isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt = header(at)
        at += 44
        size = 8
    times = struct.unpack(">%d%s" % (timecnt, "q" if size == 8 else "l"), data[at : at + timecnt * size])
    at += timecnt * size
    idx = data[at : at + timecnt]
    at += timecnt
    types = [struct.unpack(">lBB", data[at + 6 * i : at + 6 * i + 6]) for i in range(typecnt)]
    return list(times), [types[i][1] for i in idx], types[0][1]


def zone_state(zi, t):
    dt = datetime.datetime.fromtimestamp(t, zi)
    return (int(dt.utcoffset().total_seconds()), dt.tzname(), dt.dst() != ZERO)


class Mine:
    """lib/tz's state at any moment, from its list of changes."""

    def __init__(self, initial, changes):
        self.initial = initial
        self.times = [c[0] for c in changes]
        self.states = [c[1] for c in changes]

    def at(self, t):
        i = bisect.bisect_right(self.times, t)
        return self.initial if i == 0 else self.states[i - 1]


def check_zone(name, zone, initial, changes, zi, tzif_path, deep, problems):
    def bad(msg):
        problems.append("%s: %s" % (name, msg))

    mine = Mine(initial, changes)
    if zone_state(zi, 0) != initial:
        bad("at the start of 1970 zoneinfo says %r, lib/tz %r" % (zone_state(zi, 0), initial))
    previous = initial
    for t, state in changes:
        if state == previous:
            bad("lib/tz lists a change at %d that changes nothing" % t)
        if zone_state(zi, t - 1) != previous:
            bad("a second before %d zoneinfo says %r, lib/tz %r" % (t, zone_state(zi, t - 1), previous))
        if zone_state(zi, t) != state:
            bad("at %d zoneinfo says %r, lib/tz %r" % (t, zone_state(zi, t), state))
        previous = state
    times, isdsts, _ = tzif_transitions(tzif_path)
    for t, isdst in zip(times, isdsts):
        if t < 1 or t >= END:
            continue
        for moment in (t - 1, t):
            if zone_state(zi, moment) != mine.at(moment):
                bad("at %d zic's list has a change; zoneinfo says %r, lib/tz %r"
                    % (moment, zone_state(zi, moment), mine.at(moment)))
        # The flag as the file says it, for what zic lists.
        if bool(isdst) != mine.at(t)[2]:
            bad("at %d the file's isdst is %d, lib/tz's summer flag %r" % (t, isdst, mine.at(t)[2]))
    if not deep:
        return
    # Samples: every six hours in a few years, and every day in 2038 to 2100 (where zoneinfo
    # is working from the rule string), every three days before.
    step_years = {2038, 2039, 2099}
    t = 3600
    while t < FAR_END:
        year = 1970 + int(t // 31556952)
        if year >= 2100:
            step = 15 * 86400
        elif year in step_years:
            step = 6 * 3600
        else:
            step = 86400 if year >= 2038 else 3 * 86400
        if zone_state(zi, t) != mine.at(t):
            bad("at %d zoneinfo says %r, lib/tz %r" % (t, zone_state(zi, t), mine.at(t)))
            break
        t += step


def main(argv):
    if len(argv) != 3:
        sys.stderr.write(__doc__)
        return 2
    dump, zicdir = argv[1], argv[2]
    names = read_dump(dump)
    problems = []
    checked = {}
    for name, (zone, initial, changes) in names.items():
        path = "%s/%s" % (zicdir, name)
        with open(path, "rb") as f:
            zi = zoneinfo.ZoneInfo.from_file(f, key=name)
        # A zone's own name is checked deeply; its old names only against the same list.
        deep = name == zone
        check_zone(name, zone, initial, changes, zi, path, deep, problems)
        if name != zone and names[zone][1:] != (initial, changes):
            problems.append("%s: its answers differ from %s's" % (name, zone))
        if len(problems) > 40:
            break
    for p in problems[:40]:
        print(p)
    if problems:
        print("%d problems" % len(problems))
        return 1
    n_changes = sum(len(v[2]) for v in names.values())
    print("tz_cross: %d names, %d changes checked" % (len(names), n_changes))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
