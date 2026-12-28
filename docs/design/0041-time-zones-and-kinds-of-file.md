# 0041: Time zones by place, and kinds of file

Status: Accepted · 8 December 2026, accepted 8 December 2026 (from its key decisions) · Built in M8 stage 5, December 2026 · Related: notes 0013 (the wall clock is UTC), 0016 (FAT's local
times), 0017 (manifests), 0024 (the `timezone` setting, section 4), 0025 (Open with…, section 3),
0026 (the shell's `date` and `tz`), 0034 (being told, not polling), 0038 (the clock set by NTP;
the clock-change notification), 0039 (HTTP's `Content-Type`), 0040 (PNG and JPEG);
`docs/m8-plan.md`; milestone M8

## The problem

**Time zones.** Since note 0024, the `timezone` setting is an offset (`+02:00`). That is right
for South Africa, which has had no summer time since 1944, but wrong for most of the world's
people: London is `+00:00` in winter and `+01:00` in summer, and a fixed offset either shows the
wrong time half the year or makes the user change it twice a year. The rules also change: in
the last ten years about a dozen countries changed their offsets or summer time, some with a
few weeks' warning. Every serious system uses the IANA time zone database ("tzdb"), which names
zones by place (`Africa/Johannesburg`, `Europe/London`) and records every rule since 1970. It is
public domain, so it can be kept in the repository.

**Kinds of file.** Today a file's kind is its extension, and a manifest's `opens txt md` lists
extensions. That works while each kind has one extension, but JPEG has three (`jpg`, `jpeg`,
`jpe`), a file can have none, and M8's HTTP is told a page's kind by the server as a MIME type
(`text/html`), not by an extension. The world's name for a kind of file is its **media type**
(MIME type, RFC 6838: `image/png`, `text/plain`), and Files, Open with…, `fetch` and the apps
should all use it.

## Key decisions

1. **The `timezone` setting becomes a place name**: `timezone Africa/Johannesburg`. Summer time
   and every past change follow by themselves. The old `±HH:MM` form stays valid as a fixed
   offset, typed with `set timezone`, so existing settings files keep working, and so that
   someone who would rather not name where they live needn't: an offset is shared by many
   places, while a zone such as `Africa/Johannesburg` narrows it down (section 3). It is also
   what a ship keeps: at sea, clocks follow nautical time zones, fixed offsets changed by hand
   as the ship crosses them, which is why IANA keeps its `Etc/GMT±N` zones. Absent means UTC,
   as now.
2. **The IANA tzdb's source files are kept in the repository** (`data/tzdata/`, release 2026f,
   with its version and SHA-512 recorded), and **our own compiler** (`cargo xtask tzdata`, in
   Rust) turns them into one compact table in **`lib/tz`**: 312 zones from 1970 onwards, about
   80 KiB, plus each zone's rule for every year after the table ends. The table is checked in,
   as the font's is, so a build never needs the internet (plan Q7) and is reproducible.
3. **The compiler is checked against the reference one**: the same source compiled by the
   system's `zic`, read back with Python's `zoneinfo`, must give the same offset, name and
   summer-time flag at every change, for every zone, from 1970 to 2100.
4. **Clocks change by themselves at the moment a rule says, without polling** (note 0034):
   `lib/tz` answers "the offset now, and when it next changes", and the desktop's clock sets a
   timer for that moment. When NTP steps the clock (note 0038) or the setting changes, it asks
   again.
5. **Choosing a zone**: `set timezone Europe/London` and a new `zones TEXT` command in the shell,
   and a **Time zone…** dialog from the desktop clock's right-click menu (a list of places
   grouped by region, with a search box). The dialog and `zones` offer **places and UTC only**,
   as Windows, macOS, GNOME and the phones do, so nobody picks `+00:00` in London by mistake
   and is an hour wrong all summer; a fixed offset is for those who type it. Old names (`Asia/Calcutta`) are accepted and
   understood as the new ones (`Asia/Kolkata`). **PrettyBigRock never guesses the zone from
   the network**: that would tell a server where you are.
6. **Kinds of file are media types** (`image/png`), in a new small library, **`lib/mime`**: a
   table, written by us, of about 60 kinds PrettyBigRock meets (each with its extensions, a
   description such as "PNG picture" and an icon), not the whole IANA register.
7. **A file's kind comes from its extension; its first bytes are looked at only when there is
   no extension or it is unknown** (a PNG starts `\x89PNG`). The contents never overrule the
   name: browsers that "sniffed" a file into a different kind than its name or server said
   were a long-running source of security holes.
8. **Manifests' `opens` names media types**: `opens text/plain text/markdown`, and `image/*` for
   "any picture". Open with… lists apps that open the exact kind first, then the `*` ones, then
   the rest. `pbr.sandbox` gains a method that gives these kinds (its `Opener` record can't
   grow), and the old method keeps answering with extensions.

9. **Clocks for other worlds: Mars first.** A zone may be on Mars: `Mars/Coordinated` (Mars
   Coordinated Time, MTC, the Martian equivalent of UTC) or a place's local mean solar time
   (`Mars/Jezero`, where Perseverance landed; `Mars/Gale`, Curiosity's; or any longitude,
   `Mars/150.2E`). They follow NASA's published Mars24 method (Allison and McEwen, 2000) and
   count days as **sols**, Mars's 24 h 39 min 35 s days. The design treats a world as a clock of
   its own, so the Moon and others can follow (section 5).
10. **Several clocks at once.** A new setting, `clocks`, names up to four more zones, of any
    world, to show beside the main one: `clocks Europe/London Mars/Jezero` puts London's time
    and Jezero's on the taskbar, each labelled. The Time zone… dialog gains an "Also show"
    list, and `date ZONE` shows any zone in the shell.

## The design

### 1. The time zone table

- **Source**: the tzdb's main source files (`africa`, `europe`, …, `backward` for old names),
  as IANA publishes them in `tzdata2026f.tar.gz`. `data/tzdata/VERSION` holds the release and
  the archive's SHA-512 (checked by `cargo xtask tzdata`). Updating is a deliberate commit:
  download the new release, check IANA's signature by hand, run `cargo xtask tzdata`, review
  the changed zones it lists, and commit. Updates reach users with the system (note 0042), as
  for Android and ChromeOS.
- **What is kept**: each zone's changes from 1970 onwards (the tzdb's own promise covers
  timestamps since 1970; `backzone`'s older history is left out), each as the moment of change
  and which of the zone's few "local time types" (offset, abbreviation such as `SAST` or
  `BST`, summer time or not) applies from then. After the last listed change (2037), a zone's
  rule is kept in the same form as POSIX's `TZ` strings (`GMT0BST,M3.5.0/1,M10.5.0`), and
  `lib/tz` works out any later year from it.
- **Encoding**: a header, a sorted index of zone names (with old names pointing at their new
  zone), and per zone its types and its changes as variable-length differences. `lib/tz` reads
  it in place without allocating: `no_std`, so the kernel's report or a future loader could
  use it too.
- **The compiler** reads the source format (`Rule`, `Zone` and `Link` lines, as `zic.8`
  documents them) and is written from that documentation. Its output is a pure function of the
  source, so CI rebuilding it and finding a difference fails.

### 2. `lib/tz`

```rust
/// A zone by name (`Europe/London`), or an old name for one (`Europe/Belfast`).
pub fn zone(name: &str) -> Option<Zone>;
impl Zone {
    pub fn name(&self) -> &'static str;              // the zone's own name
    /// The local time type at `utc_seconds`, and when the next change happens (if any).
    pub fn at(&self, utc_seconds: i64) -> (Local, Option<i64>);
}
pub struct Local { pub offset_seconds: i32, pub abbreviation: &'static str, pub summer: bool }
/// The time of day and the day (an Earth date, or a sol on Mars) at `utc_seconds`, for showing;
/// works for every world's zones (section 5).
pub fn local(zone: &Zone, utc_seconds: i64) -> LocalTime;
/// Every zone, for choosing: name, the region's country (ISO 3166 code) and its comment.
pub fn zones() -> impl Iterator<Item = ZoneInfo>;
```

A fixed offset from the old setting form is a `Zone` too, so callers never handle two cases.
Turning a local time back into UTC (needed for typing a date) gives either one answer, two (an
hour that happens twice when clocks go back) or none (an hour skipped when they go forward), and
the caller must say which it wants; nothing silently picks.

### 3. The setting and its users

- `lib/manifest`'s settings accept `timezone NAME` (any name `lib/tz` knows) or `±HH:MM`;
  `timezone()` gives a `Zone`. The users service checks the value when it is set, as now.
- **Fixed offsets, and what the setting reveals.** The system never sends the time zone
  anywhere, but an app that shows times can read it, and an app with the network could pass it
  on; a place name tells it roughly where you live, an offset only a band of the world. Other
  systems' fixed offsets are awkward (Linux's `TZ='<+02>-2'` and IANA's `Etc/GMT-2` both mean
  +02:00, with the sign backwards, and cover whole hours only); ours reads as it looks and
  covers +05:30 and +05:45.
- **Further afield.** The International Space Station keeps UTC, which PrettyBigRock already
  does by default. On Mars no offset helps: a Martian day (a "sol") is 24 hours 39 minutes
  long, so Mars time drifts against Earth's by 39 minutes a day, and the tzdb has no
  `Mars/Jezero_Crater`. Section 5 builds Mars's clocks.
- `zones` ends with a line saying an offset such as
  `set timezone +02:00` can be used instead, without summer time.
- **The desktop's clock** shows local time and the abbreviation on hover, and sets its timer to
  the next minute or the next change, whichever comes first. **Files** shows each file's time
  in the zone in force at that time (a file saved in July shows its summer time).
- **The shell**: `date` prints `Tue 8 Dec 2026 10:52:36 SAST` (or `+02:00` for a fixed
  offset); `set timezone Africa/Johannesburg` sets a place, `set timezone +02:00` an offset;
  `zones afr` lists matching zones. `tz HOURS` goes: it says to use `set timezone` and `zones`.
- **The Time zone… dialog** (sandstone, in the desktop): regions down the side, places within
  one, a search box; choosing one calls `pbr.users`' `set` as the shell does.
- **Leap seconds** are not shown: the clock counts POSIX seconds (note 0013), as every system
  does, and NTP's servers smooth over a leap second, so nothing here needs them.

### 4. Kinds of file

- **`lib/mime`** holds one table: media type, extensions (the first is the one used for new
  files), a description, an icon name, and optionally the bytes a file starts with. It starts
  with what PrettyBigRock reads, writes, or meets on the web and on USB sticks: text, Markdown,
  HTML, CSS, JSON, XML, PNG, JPEG, BMP, GIF, WebP, SVG, PDF, ZIP, gzip, tar, our archives, WAV,
  MP3, MP4 and so on, with `application/octet-stream` for anything else. Kinds that are
  plain text say so, so Notepad can open them. Adding one is a line and a test.
- `mime::of(name, first_bytes)` gives the kind by decision 7; `mime::extension(kind)` names a
  file saved from a kind (`fetch` saving a `text/html` page as `index.html`). Matching kinds
  ignores case and parameters (`text/html; charset=utf-8` is `text/html`).
- **Manifests**: `opens` takes up to 16 media types, `type/subtype` or `type/*`, checked
  against RFC 6838's grammar; the old extension form is an error, and every app in the
  repository changes with it (only our own apps have manifests so far). Notepad opens
  `text/*`; Paint `image/png image/jpeg image/bmp`; Files' fallback stays Notepad.
- **`pbr.sandbox`**: a new method `kinds()` gives each opener's media types (a compatible
  addition, as `openers()` was); `openers()` keeps answering, with each type's extensions.
- **Files** shows each file's description and icon from its kind, and Open with… orders apps by
  decision 8. A user's choice of default app for a kind waits (open questions).

### 5. Other worlds, and several clocks

**Mars's time.** NASA's Goddard Institute (GISS) publishes how its Mars24 clock works, from
Allison and McEwen (2000). In short:

1. From UTC to Terrestrial Time (TT), the steady time astronomers use: add the leap seconds so
   far (TAI − UTC, 37 seconds since 2017) and 32.184 seconds.
2. The **Mars Sol Date**, a count of sols like a day number: MSD = (JD_TT − 2405522.0028779) ÷
   1.0274912517, where JD_TT is the Julian date in TT. One sol is 1.0274912517 Earth days, or
   88,775.244 seconds.
3. **Mars Coordinated Time** (MTC) is the fraction of the MSD as a 24-hour clock: the mean solar
   time at Mars's prime meridian, the crater Airy-0.
4. A place's **local mean solar time** (LMST) is MTC plus its east longitude ÷ 15 hours, as on
   Earth before time zones. Missions run on their landing site's LMST.

- **Leap seconds**: step 1 needs the count of leap seconds, which our clock (POSIX time) leaves
  out. `lib/tz` keeps IERS's table (one line per leap second since 1972, in `data/tzdata/`'s
  `leap-seconds.list`, which the tzdb already ships). No leap second has been added since 2017,
  and they are to stop by 2035 (CGPM, 2022), so the table is nearly final.
- **The zones**: `Mars/Coordinated` (shown as `MTC`), `Mars/Jezero` (77.45° E, Perseverance)
  and `Mars/Gale` (137.44° E, Curiosity), each shown as `LMST`; and any `Mars/LONGITUDE` written
  as degrees east (`Mars/150.2E`) or west (`Mars/24.6W`). Mars has no official time zones or
  summer time (its seasons are real, but nobody has moved its clocks yet).
- **Days**: an Earth zone's day is a date (`Tue 8 Dec 2026`); a Mars zone's is its sol number
  (`Sol 54366`, the MSD's whole part: at 08:52 UTC on 8 December 2026 it was 06:30 MTC on
  sol 54366, and 11:39 at Jezero). Mars calendars with months, such as the Darian, are an
  open question. The desktop's timer for a Mars clock is set to its next Mars minute (1.0275
  Earth minutes), so it is still told, never polled.
- **In `lib/tz`**, a `Zone` is one of: an Earth tzdb zone, a fixed offset, or a **world's clock**
  (a reference epoch in TT, a day length, and a longitude), which is how Mars's are made. A
  world whose time is a steady count of its own days fits the same record; one that isn't
  (the Moon, below) is added when its time is defined.
- **The Moon**: today lunar missions keep UTC. The US and the IAU are defining a **Coordinated
  Lunar Time**, whose clocks run about 56 microseconds a day faster than Earth's (general
  relativity: less gravity); it is an open question until it is published.

**Several clocks.**

- The setting **`clocks ZONE...`**: up to four zone names of any world, separated by spaces,
  each checked as `timezone` is. Absent means none.
- **The taskbar** shows the main clock, then each extra one with a short label taken from the
  zone's place (`London 08:52`, `Jezero 14:03`); on hover, each shows its full day, time and
  abbreviation. If they don't fit the screen's width, the extras fold into the main clock's
  hover, and nothing is cut off.
- **The Time zone… dialog** gains an **Also show** list (add, remove, up to four), with Mars's
  zones under a "Mars" region beside Earth's. **The shell**: `date ZONE` shows any zone, `set
  clocks Europe/London Mars/Jezero` sets them, and `zones mars` lists Mars's.

## Testing

- **The tz cross-check** (decision 3): every zone, every change from 1970 to 2100, against
  `zic` and Python's `zoneinfo`; skipped with a message where `zic` is missing.
- **Known answers**: London's clocks going forward on 29 March 2026 and back on 25 October;
  Johannesburg never changing; Lord Howe Island's half-hour summer time; Morocco's summer time
  suspended for Ramadan; an hour that happens twice and one that never happens; a date in 2200.
- **`lib/tz`'s reader is fuzzed** (it reads a checked-in table, but it will one day read updates).
- **`lib/mime`**: every extension maps to one kind and back; every signature recognises its own
  test file and no other; a name with a known extension is never overruled by its contents.
- **Manifests**: `opens` with bad types (`image`, `image/`, `*/png`, spaces, 17 of them) is
  refused.
- **Mars**: Allison and McEwen's and GISS's worked examples give the same MSD and MTC to the
  second; a second Mars clock written in Python from the same paper (in `tools/`, as other
  cross-checks are) agrees with `lib/tz` at a thousand random moments from 1970 to 2100; LMST
  at 0° equals MTC; a longitude 15° east is one Mars hour ahead; sols always increase, by
  exactly one per 88,775.244 seconds.
- **Several clocks**: `clocks` with five zones, an unknown zone, or a repeated one is refused;
  the taskbar's picture with two extra clocks, and with too little room for them, is a
  reference picture.
- **The desktop boot**: `set timezone Europe/London` with the clock just before a change, and
  the taskbar's clock moves at the change without any key being pressed; `date` shows the new
  abbreviation.

## Alternatives considered

- **Keeping offsets**: wrong for most people half the year (the problem).
- **Using the build machine's `/usr/share/zoneinfo`**: the result would depend on whichever
  Ubuntu built it, and so not be reproducible (note 0042).
- **Running `zic` at build time**: a build tool we don't own, against note 0002; it stays as the
  test's reference.
- **The table as a file in `/System`**: smaller if many programs need it, but every program
  would need a capability to read it; compiled in, it costs 80 KiB in the few programs that
  show times, and updates arrive with the system anyway. M9's POSIX programs will want TZif
  files in `/usr/share/zoneinfo`; we can write those from the same table then.
- **freedesktop.org's `shared-mime-info` database**: over a thousand kinds, mostly irrelevant,
  under the GPL-2.0-or-later, and its contents-first rules are the sniffing decision 7 avoids.
- **Guessing the zone from the IP address or Wi-Fi** (as phones do): it tells a lookup service
  where the user is; choosing it once is a small cost.

## Open questions

- A default app per kind, chosen by the user ("Always use this app"), when two apps open the
  same kind.
- FAT's local times (note 0016): converting them with the user's zone needs the files service
  to know it; still UTC.
- TZif files for M9's POSIX programs, written from `lib/tz`'s table.
- The Moon's time, once Coordinated Lunar Time is published.
- Mars calendars with months (the Darian), and mission sol counts ("Sol 1712 of Perseverance").
- How far away Mars is, in light minutes, on the Mars clock's hover (it needs the planets'
  positions; JPL publishes a simple public-domain table good enough for that).

## Changes

- 27 December 2026: other worlds than Mars have clocks (note 0044). The Time zone… dialog's Mars
  region is now part of its Solar System region.
- 9 December 2026, Chris: the file picker reads the time zone through a `pbr.users` that may
  only call `settings` and `watch_settings` (note 0025, Changes), so its times are the user's,
  not UTC, and follow a change while it is open. Every program that can read the time zone is
  told when it changes.
- 9 December 2026, the clock-change boot test: the desktop boot's third boot (dana's) starts
  the guest's clock 100 seconds before London's clocks go forward on 28 March 2027 (QEMU's
  `-rtc base=`); dana sets Europe/London in Terminal, and with nothing sent to the machine the
  taskbar goes from 00:59 GMT to 02:00 BST and `date` says BST.
- 9 December 2026, the desktop's clocks built (stage 5). The display server has no tooltips (a
  window that appears when the pointer rests), so the "hover" text is a popup a left click on
  any of the clocks opens: one line for each clock, "London: Wednesday 9 December 2026, 08:52
  GMT". A right click opens the menu with Time zone…. The extras are drawn only when all of them
  fit while the window buttons keep one button's room (166 pixels); otherwise none is drawn and
  they are only in that popup. The dialog's Remove of the last extra clock sets `clocks` to
  nothing, which the users service takes as removing the setting. A screenshot taken while the
  clock is on Mars is named by UTC's date, since a sol isn't a date other systems sort by. The
  dialog offers the places of `zone1970.tab`, Mars's named clocks and UTC; the shell's `set
  clocks` takes any zone.
- 9 December 2026, Mars's clocks built in `lib/tz` (`world.rs`), with these departures: leap
  seconds are a second generated file, `lib/tz/src/leap.rs` (written by `cargo xtask tzdata`
  beside `zones.bin`, checked by the same staleness test), not a new section of the table, so
  the table's format and its fuzzed reader are unchanged. The arithmetic is exact (`i128`
  nanoseconds), not floating point. Before 1972 TAI - UTC is taken as 10 s; after the list's
  expiry (28 June 2027) the last value is kept. A Mars `Local` has `offset_seconds` 0 (it means
  nothing: use `local()`), `summer` false and no next change; `from_local` is always `Never`.
  `Mars/0W` is `Mars/0E` and `Mars/77.45E` stays that, not `Mars/Jezero`. New: `Day::Sol`,
  `next_minute(zone, utc)` for every world's zones, `worlds()` (the named Mars zones, apart
  from `zones()`), `leap_list_expiry()`, and `utc()` (a `UTC` zone needing no table, for
  settings' default).
- 9 December 2026, built (stage 5): the table holds 344 zones and 597 names in 79,665 bytes
  (2026f; zone1970.tab's 312 places are the ones offered for choosing, the rest are `Etc/` and
  zones kept for old settings). Each zone's changes run to the last year its rules name (2038
  for most, 2087 for Gaza and Hebron), not to 2037 for all, and its POSIX rule takes over from
  there. Names and abbreviations come back as a small inline string (`Text`), since `lib/tz`
  has no heap; `FromLocal`'s "none" is `Never`. `lib/tz` and `lib/mime` are MPL-2.0, as other
  libraries third-party programs use are. The cross-check against `zic` and `zoneinfo` found no
  differences, 1970 to 2500. `lib/mime` has 61 kinds; our own and C, Rust and shell source
  use RFC 6838's `x.` tree (`application/x.pbr-archive`, `text/x.rust`).
- 8 December 2026: clocks for Mars (MTC and local mean solar time, by NASA's Mars24 method)
  and up to four extra clocks on the taskbar, at Chris's request: decisions 9 and 10, section 5.
- 8 December 2026: accepted by Chris from its key decisions, after asking whether to drop
  the `±HH:MM` form: kept, typed only, for those who don't want to name a place; the dialog and
  `zones` offer places and UTC. Chris added ships at sea, and spacecraft and other planets.
- 8 December 2026: first draft.
