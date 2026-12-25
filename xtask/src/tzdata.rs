// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! `cargo xtask tzdata`: compiles the IANA time zone database's source files
//! (`data/tzdata/`) into the table `lib/tz` reads, `lib/tz/src/zones.bin`
//! (docs/design/0041-time-zones-and-kinds-of-file.md, sections 1 and 2).
//!
//! The source is a set of text files in `zic`'s input format (`man 8 zic` documents it, and
//! this file is written from that documentation): `Rule` lines say when a country's clocks
//! change, `Zone` lines say which rules a place follows over the years, and `Link` lines give a
//! zone a second name. This compiler works out, for each zone, every change from 1970 on
//! (each as a moment, and which of the zone's few "local time types" begins), and for the
//! years after the table ends a POSIX `TZ` rule string such as `GMT0BST,M3.5.0/1,M10.5.0`.
//! The table's layout is documented at the top of `lib/tz/src/table.rs`; the writer here
//! (`write_table`) must agree with it.
//!
//! The output is a pure function of the source: the same source gives the same bytes, so a
//! test (and CI) can check that the checked-in table is current.
//!
//! The way a zone's changes are worked out follows `zic`'s own method (a zone is a list of
//! "eras", each with its own offset and rules; within an era, each year's rule changes are
//! taken in time order), because the source's meaning at the joins between eras is defined by
//! what `zic` does there. `lib/tz`'s tests compare the result with `zic`'s, for every zone.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use pbr_crypto::sha2::Sha512;

use crate::Result;

/// The source files with `Rule`, `Zone` and `Link` lines, in the order they are read.
pub const SOURCE_FILES: [&str; 9] = [
    "africa",
    "antarctica",
    "asia",
    "australasia",
    "europe",
    "northamerica",
    "southamerica",
    "etcetera",
    "backward",
];

/// The table's first moment: transitions before it are folded into each zone's first type.
const START: i64 = 0;
/// Rules are worked out at least until the end of this year. (Zones whose rules name later
/// years, such as Morocco's to 2087, are worked out as far as their rules go.)
const MIN_HORIZON_YEAR: i32 = 2037;
/// The most `Zone` eras and rules a name may have; far above anything in the real data.
const MAX_YEAR_LOOP: i32 = 3000;

// ---- the source's calendar -----------------------------------------------------------------

/// Days from 1970-01-01 to the given date of the proleptic Gregorian calendar (Howard
/// Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn month_len(y: i32, m: u8) -> i64 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The weekday of a day number (days since 1970-01-01), 0 = Sunday.
fn weekday(days: i64) -> i64 {
    (days + 4).rem_euclid(7)
}

// ---- the source's lines --------------------------------------------------------------------

/// What a time in the source is relative to: the wall clock, standard time, or UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Wall,
    Standard,
    Utc,
}

/// A time of day (seconds from midnight, possibly negative or over 24 hours) and what it is
/// relative to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tod {
    secs: i32,
    kind: Kind,
}

/// The `ON` field: how a month's day is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DayRule {
    /// A plain day of the month.
    Day(u8),
    /// The last given weekday of the month (`lastSun`); weekdays count from 0 = Sunday.
    Last(u8),
    /// The first weekday on or after the day (`Sun>=8`).
    OnOrAfter(u8, u8),
    /// The last weekday on or before the day (`Sun<=25`).
    OnOrBefore(u8, u8),
}

#[derive(Clone, Debug)]
struct Rule {
    from: i32,
    /// The last year, `i32::MAX` for `max`.
    to: i32,
    month: u8,
    day: DayRule,
    at: Tod,
    /// Seconds added to standard time while the rule is in effect (negative in Ireland).
    save: i32,
    /// Whether this counts as summer time: the `SAVE` is not zero unless a suffix says.
    summer: bool,
    letters: String,
}

/// The `RULES` column of a zone line.
#[derive(Clone, Debug)]
enum Rules {
    None,
    /// A fixed amount of summer time, and whether it counts as summer.
    Fixed(i32, bool),
    Named(String),
}

#[derive(Clone, Debug)]
struct Until {
    year: i32,
    month: u8,
    day: DayRule,
    at: Tod,
}

#[derive(Clone, Debug)]
struct Era {
    stdoff: i32,
    rules: Rules,
    format: String,
    until: Option<Until>,
    /// `file:line`, for messages.
    place: String,
}

/// Everything read from the source.
#[derive(Default, Debug)]
struct Database {
    rules: BTreeMap<String, Vec<Rule>>,
    zones: BTreeMap<String, Vec<Era>>,
    /// Link name -> target (which may itself be a link).
    links: BTreeMap<String, String>,
}

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
const WEEKDAYS: [&str; 7] =
    ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];

/// The index of the one name that starts with `word` (case ignored), if exactly one does.
fn unambiguous(names: &[&str], word: &str) -> Option<usize> {
    if word.is_empty() {
        return None;
    }
    let w = word.to_ascii_lowercase();
    let mut found = None;
    for (i, n) in names.iter().enumerate() {
        if n.starts_with(&w) {
            if found.is_some() {
                return None;
            }
            found = Some(i);
        }
    }
    found
}

/// `[-]h[:mm[:ss[.fraction]]]` as seconds, rounded to the nearest second (ties to even), as
/// `zic` does. A lone `-` is zero.
fn parse_hms(s: &str) -> Option<i32> {
    if s == "-" {
        return Some(0);
    }
    let (neg, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let mut parts = body.split(':');
    let digits = |t: &str| t.len() <= 4 && !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    let h = parts.next()?;
    if !digits(h) {
        return None;
    }
    let mut total: i64 = h.parse::<i64>().ok()? * 3600;
    let mut frac: Option<&str> = None;
    if let Some(m) = parts.next() {
        if !digits(m) || m.len() > 2 {
            return None;
        }
        let m: i64 = m.parse().ok()?;
        if m >= 60 {
            return None;
        }
        total += m * 60;
        if let Some(sec) = parts.next() {
            let (whole, f) = match sec.split_once('.') {
                Some((w, f)) => (w, Some(f)),
                None => (sec, None),
            };
            if !digits(whole) || whole.len() > 2 {
                return None;
            }
            let sv: i64 = whole.parse().ok()?;
            if sv >= 60 {
                return None;
            }
            total += sv;
            frac = f;
        }
        if parts.next().is_some() {
            return None;
        }
    }
    if let Some(f) = frac {
        if f.is_empty() || f.len() > 9 || !f.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let num: i64 = f.parse().ok()?;
        let den = 10i64.pow(f.len() as u32);
        match (2 * num).cmp(&den) {
            std::cmp::Ordering::Greater => total += 1,
            std::cmp::Ordering::Equal if total % 2 == 1 => total += 1,
            _ => {}
        }
    }
    let total = if neg { -total } else { total };
    i32::try_from(total).ok()
}

/// A time with an optional suffix: `w`, `s`, `u`, `g` or `z`.
fn parse_tod(s: &str) -> Option<Tod> {
    let (body, kind) = match s.chars().last()? {
        'w' => (&s[..s.len() - 1], Kind::Wall),
        's' => (&s[..s.len() - 1], Kind::Standard),
        'u' | 'g' | 'z' => (&s[..s.len() - 1], Kind::Utc),
        _ => (s, Kind::Wall),
    };
    Some(Tod { secs: parse_hms(body)?, kind })
}

/// A `SAVE` amount with an optional suffix `s` (standard) or `d` (summer): the seconds and
/// whether it counts as summer time (by default, unless it is zero).
fn parse_save(s: &str) -> Option<(i32, bool)> {
    let (body, forced) = match s.chars().last()? {
        's' => (&s[..s.len() - 1], Some(false)),
        'd' => (&s[..s.len() - 1], Some(true)),
        _ => (s, None),
    };
    let secs = parse_hms(body)?;
    Some((secs, forced.unwrap_or(secs != 0)))
}

fn parse_month(s: &str) -> Option<u8> {
    unambiguous(&MONTHS, s).map(|i| i as u8 + 1)
}

fn parse_weekday(s: &str) -> Option<u8> {
    unambiguous(&WEEKDAYS, s).map(|i| i as u8)
}

/// The `ON` field: `5`, `lastSun`, `Sun>=8`, `Sun<=25`.
fn parse_day(s: &str) -> Option<DayRule> {
    let day_number = |t: &str| -> Option<u8> {
        let n: u8 = t.parse().ok()?;
        (t.bytes().all(|b| b.is_ascii_digit()) && (1..=31).contains(&n)).then_some(n)
    };
    if s.len() > 4 && s[..4].eq_ignore_ascii_case("last") {
        return Some(DayRule::Last(parse_weekday(&s[4..])?));
    }
    if let Some((w, d)) = s.split_once(">=") {
        return Some(DayRule::OnOrAfter(parse_weekday(w)?, day_number(d)?));
    }
    if let Some((w, d)) = s.split_once("<=") {
        return Some(DayRule::OnOrBefore(parse_weekday(w)?, day_number(d)?));
    }
    Some(DayRule::Day(day_number(s)?))
}

fn parse_year(s: &str) -> Option<i32> {
    let y: i32 = s.parse().ok()?;
    (-9999..=9999).contains(&y).then_some(y)
}

/// The fields of a line without its comment, or an error if it uses quoting (which the real
/// source doesn't, outside comments).
fn fields(line: &str) -> std::result::Result<Vec<&str>, String> {
    let code = match line.find('#') {
        Some(i) => &line[..i],
        None => line,
    };
    if code.contains('"') {
        return Err("quoted fields are not supported".to_string());
    }
    Ok(code.split_whitespace().collect())
}

/// Reads one source file into `db`. Every malformed line is an error saying `file:line`.
fn parse_file(db: &mut Database, file: &str, text: &str) -> Result {
    // The zone whose next line must be a continuation, if the last line ended in UNTIL.
    let mut open: Option<String> = None;
    for (n, line) in text.lines().enumerate() {
        let at = |msg: &str| format!("{file}:{}: {msg}", n + 1);
        let f = fields(line).map_err(|e| at(&e))?;
        if f.is_empty() {
            continue;
        }
        let place = format!("{file}:{}", n + 1);
        let first = f[0];
        let keyword = if first.starts_with(|c: char| c.is_ascii_alphabetic()) {
            let lower = first.to_ascii_lowercase();
            ["rule", "zone", "link"].iter().find(|k| k.starts_with(&lower)).copied()
        } else {
            None
        };
        match keyword {
            Some(k) if open.is_some() => {
                return Err(at(&format!("a `{k}` line where a zone continuation was expected")));
            }
            Some("rule") => parse_rule(db, &f).map_err(|e| at(&e))?,
            Some("link") => {
                if f.len() != 3 {
                    return Err(at("a Link line has the form `Link TARGET LINK-NAME`"));
                }
                if db.links.insert(f[2].to_string(), f[1].to_string()).is_some() {
                    return Err(at(&format!("the link name {} is defined twice", f[2])));
                }
            }
            Some("zone") => {
                if f.len() < 5 {
                    return Err(at(
                        "a Zone line has the form `Zone NAME STDOFF RULES FORMAT [UNTIL]`",
                    ));
                }
                let name = f[1].to_string();
                if db.zones.contains_key(&name) {
                    return Err(at(&format!("the zone {name} is defined twice")));
                }
                let era = parse_era(&f[2..], place).map_err(|e| at(&e))?;
                open = era.until.is_some().then(|| name.clone());
                db.zones.insert(name, vec![era]);
            }
            Some(_) => unreachable!("the keywords are rule, zone and link"),
            None => {
                // A continuation line: STDOFF RULES FORMAT [UNTIL].
                let Some(name) = open.take() else {
                    return Err(at(
                        "this line is not a Rule, Zone or Link line, and no zone is waiting for a continuation",
                    ));
                };
                let era = parse_era(&f, place).map_err(|e| at(&e))?;
                open = era.until.is_some().then(|| name.clone());
                db.zones.get_mut(&name).expect("the zone was just inserted").push(era);
            }
        }
    }
    if let Some(name) = open {
        return Err(format!("{file}: the zone {name} ends with an UNTIL and has no continuation"));
    }
    Ok(())
}

fn parse_rule(db: &mut Database, f: &[&str]) -> std::result::Result<(), String> {
    if f.len() != 10 {
        return Err("a Rule line has the form `Rule NAME FROM TO - IN ON AT SAVE LETTER/S`".into());
    }
    let from = parse_year(f[2]).ok_or("the FROM year is not a year")?;
    let to = if f[3].len() <= 4 && "only".starts_with(&f[3].to_ascii_lowercase()) {
        from
    } else if f[3].len() >= 2 && "maximum".starts_with(&f[3].to_ascii_lowercase()) {
        i32::MAX
    } else {
        parse_year(f[3]).ok_or("the TO year is not a year, `only` or `max`")?
    };
    if to < from {
        return Err("the TO year is before the FROM year".into());
    }
    if f[4] != "-" {
        return Err("the fourth field must be `-`".into());
    }
    let month = parse_month(f[5]).ok_or("the IN month is not a month")?;
    let day = parse_day(f[6]).ok_or("the ON field is not a day")?;
    let at = parse_tod(f[7]).ok_or("the AT field is not a time")?;
    let (save, summer) = parse_save(f[8]).ok_or("the SAVE field is not an amount of time")?;
    let letters = if f[9] == "-" { String::new() } else { f[9].to_string() };
    db.rules.entry(f[1].to_string()).or_default().push(Rule {
        from,
        to,
        month,
        day,
        at,
        save,
        summer,
        letters,
    });
    Ok(())
}

/// `STDOFF RULES FORMAT [YEAR [MONTH [DAY [TIME]]]]`.
fn parse_era(f: &[&str], place: String) -> std::result::Result<Era, String> {
    if f.len() < 3 || f.len() > 7 {
        return Err("a zone line needs STDOFF RULES FORMAT and at most a four-field UNTIL".into());
    }
    let stdoff = parse_hms(f[0]).ok_or("STDOFF is not an amount of time")?;
    let rules = if f[1] == "-" {
        Rules::None
    } else if f[1].starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+') {
        let (s, d) =
            parse_save(f[1]).ok_or("the RULES field is not a name or an amount of time")?;
        Rules::Fixed(s, d)
    } else {
        Rules::Named(f[1].to_string())
    };
    let format = f[2].to_string();
    if format.is_empty() {
        return Err("FORMAT is empty".into());
    }
    let until = if f.len() > 3 {
        let year = parse_year(f[3]).ok_or("the UNTIL year is not a year")?;
        let month = match f.get(4) {
            Some(m) => parse_month(m).ok_or("the UNTIL month is not a month")?,
            None => 1,
        };
        let day = match f.get(5) {
            Some(d) => parse_day(d).ok_or("the UNTIL day is not a day")?,
            None => DayRule::Day(1),
        };
        let at = match f.get(6) {
            Some(t) => parse_tod(t).ok_or("the UNTIL time is not a time")?,
            None => Tod { secs: 0, kind: Kind::Wall },
        };
        Some(Until { year, month, day, at })
    } else {
        None
    };
    Ok(Era { stdoff, rules, format, until, place })
}

// ---- working out a zone's changes ----------------------------------------------------------

/// A local time type: an offset from UTC, an abbreviation, and whether it is summer time.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Ty {
    offset: i32,
    abbr: String,
    summer: bool,
}

/// The moment (seconds since 1970, but as if the date and time were UTC, with no offset
/// applied) of a rule's day in `year`.
fn rule_local_seconds(year: i32, month: u8, day: DayRule, tod: i32) -> i64 {
    let first = days_from_civil(i64::from(year), i64::from(month), 1);
    let days = match day {
        DayRule::Day(d) => first + i64::from(d) - 1,
        DayRule::Last(w) => {
            let last = first + month_len(year, month) - 1;
            last - (weekday(last) - i64::from(w)).rem_euclid(7)
        }
        DayRule::OnOrAfter(w, d) => {
            let base = first + i64::from(d) - 1;
            base + (i64::from(w) - weekday(base)).rem_euclid(7)
        }
        DayRule::OnOrBefore(w, d) => {
            let base = first + i64::from(d) - 1;
            base - (weekday(base) - i64::from(w)).rem_euclid(7)
        }
    };
    days * 86_400 + i64::from(tod)
}

/// `+hh`, `+hhmm` or `+hhmmss`: what `%z` in a `FORMAT` stands for.
fn numeric_abbreviation(offset: i32) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    let a = offset.unsigned_abs();
    let (h, m, s) = (a / 3600, a % 3600 / 60, a % 60);
    if s != 0 {
        format!("{sign}{h:02}{m:02}{s:02}")
    } else if m != 0 {
        format!("{sign}{h:02}{m:02}")
    } else {
        format!("{sign}{h:02}")
    }
}

/// The abbreviation a `FORMAT` gives: `A/B` slash forms, `%s` for a rule's letters, `%z` for
/// the offset. `letters` is `None` when no rule applies, which is an error for `%s`.
fn abbreviation(
    format: &str,
    letters: Option<&str>,
    summer: bool,
    offset: i32,
) -> std::result::Result<String, String> {
    if let Some((standard, summertime)) = format.split_once('/') {
        return Ok(if summer { summertime } else { standard }.to_string());
    }
    if format.contains("%s") {
        let l = letters.ok_or_else(|| format!("no rule gives the letters for `{format}`"))?;
        return Ok(format.replace("%s", l));
    }
    if format.contains("%z") {
        return Ok(format.replace("%z", &numeric_abbreviation(offset)));
    }
    Ok(format.to_string())
}

/// One zone's compiled form, before it is written.
struct Compiled {
    /// Type 0 is the type in force at the start of the table; the rest follow in order of use.
    types: Vec<Ty>,
    /// Moments after the start (seconds since 1970, increasing) and the type from then on.
    transitions: Vec<(i64, usize)>,
    /// The table's explicit part covers everything before January 1 of this year (UTC).
    end_year: i32,
    /// The POSIX rule string for years from `end_year`, or empty: the last type goes on.
    posix: String,
}

fn work_out(name: &str, eras: &[Era], rules: &BTreeMap<String, Vec<Rule>>) -> Result<Compiled> {
    let at = |era: &Era, msg: String| format!("{}: zone {name}: {msg}", era.place);
    // The years to go through: from the earliest rule to the end of the table.
    let mut first_year = i32::MAX;
    let mut horizon = MIN_HORIZON_YEAR;
    for era in eras {
        if let Rules::Named(r) = &era.rules {
            for rule in rules.get(r).map(Vec::as_slice).unwrap_or(&[]) {
                first_year = first_year.min(rule.from);
                horizon = horizon.max(if rule.to == i32::MAX { rule.from } else { rule.to });
            }
        }
        if let Some(u) = &era.until {
            horizon = horizon.max(u.year);
        }
    }
    if horizon > MAX_YEAR_LOOP {
        return Err(format!("zone {name}: rules reach year {horizon}"));
    }
    let end_year = horizon + 1;

    // What `zic` calls `outzone`: for each era, each year's rule changes in time order.
    let mut changes: Vec<(i64, Ty)> = Vec::new();
    let mut default: Option<Ty> = None;
    let mut start_time: i64 = i64::MIN;
    for (i, era) in eras.iter().enumerate() {
        let mut save: i32 = 0;
        let mut use_start = i > 0;
        let stdoff = era.stdoff;
        let mut start_off = stdoff;
        let mut start_abbr = String::new();
        let until_local = era.until.as_ref().map(|u| {
            let secs = rule_local_seconds(u.year, u.month, u.day, u.at.secs);
            (secs, u.at.kind, u.year)
        });
        match &era.rules {
            Rules::None | Rules::Fixed(..) => {
                let (s, summer) = match era.rules {
                    Rules::Fixed(s, d) => (s, d),
                    _ => (0, false),
                };
                save = s;
                let offset = stdoff + s;
                let abbr =
                    abbreviation(&era.format, None, summer, offset).map_err(|e| at(era, e))?;
                let ty = Ty { offset, abbr, summer };
                if use_start {
                    changes.push((start_time, ty));
                    use_start = false;
                } else {
                    default = Some(ty);
                }
            }
            Rules::Named(r) => {
                let set =
                    rules.get(r).ok_or_else(|| at(era, format!("there are no rules named {r}")))?;
                // For each year, which rules apply, and when (as if UTC; adjusted below).
                for year in first_year..=horizon {
                    if until_local.is_some_and(|(_, _, uy)| year > uy) {
                        break;
                    }
                    let mut todo: Vec<Option<i64>> = set
                        .iter()
                        .map(|rule| {
                            (year >= rule.from && year <= rule.to).then(|| {
                                rule_local_seconds(year, rule.month, rule.day, rule.at.secs)
                            })
                        })
                        .collect();
                    loop {
                        // The moment the era ends, as UTC, with the offsets in force now.
                        let until_utc = until_local.map(|(secs, kind, _)| {
                            let mut t = secs;
                            if kind != Kind::Utc {
                                t -= i64::from(stdoff);
                            }
                            if kind == Kind::Wall {
                                t -= i64::from(save);
                            }
                            t
                        });
                        // The rule that takes effect earliest this year.
                        let mut best: Option<(usize, i64)> = None;
                        for (j, rule) in set.iter().enumerate() {
                            let Some(local) = todo[j] else { continue };
                            let mut offset = 0i64;
                            if rule.at.kind != Kind::Utc {
                                offset += i64::from(stdoff);
                            }
                            if rule.at.kind == Kind::Wall {
                                offset += i64::from(save);
                            }
                            let utc = local - offset;
                            if best.is_none_or(|(_, b)| utc < b) {
                                best = Some((j, utc));
                            } else if best.is_some_and(|(_, b)| utc == b) {
                                let k = best.map_or(0, |(k, _)| k);
                                if set[k].save != rule.save || set[k].letters != rule.letters {
                                    return Err(at(
                                        era,
                                        format!(
                                            "two different rules take effect at the same moment in {year}"
                                        ),
                                    ));
                                }
                            }
                        }
                        let Some((k, ktime)) = best else { break };
                        let rule = &set[k];
                        todo[k] = None;
                        if until_utc.is_some_and(|u| ktime >= u) {
                            if start_abbr.is_empty() && stdoff + rule.save == start_off {
                                start_abbr = abbreviation(
                                    &era.format,
                                    Some(&rule.letters),
                                    rule.summer,
                                    stdoff + rule.save,
                                )
                                .map_err(|e| at(era, e))?;
                            }
                            break;
                        }
                        save = rule.save;
                        if use_start && ktime == start_time {
                            use_start = false;
                        }
                        if use_start {
                            if ktime < start_time {
                                start_off = stdoff + save;
                                start_abbr = abbreviation(
                                    &era.format,
                                    Some(&rule.letters),
                                    rule.summer,
                                    stdoff + save,
                                )
                                .map_err(|e| at(era, e))?;
                                continue;
                            }
                            if start_abbr.is_empty() && start_off == stdoff + save {
                                start_abbr = abbreviation(
                                    &era.format,
                                    Some(&rule.letters),
                                    rule.summer,
                                    stdoff + save,
                                )
                                .map_err(|e| at(era, e))?;
                            }
                        }
                        let offset = stdoff + rule.save;
                        let abbr =
                            abbreviation(&era.format, Some(&rule.letters), rule.summer, offset)
                                .map_err(|e| at(era, e))?;
                        let ty = Ty { offset, abbr, summer: rule.summer };
                        if default.is_none() && !rule.summer {
                            default = Some(ty.clone());
                        }
                        changes.push((ktime, ty));
                    }
                }
            }
        }
        if use_start {
            let summer = start_off != stdoff;
            if start_abbr.is_empty() {
                start_abbr =
                    abbreviation(&era.format, None, summer, start_off).map_err(|e| at(era, e))?;
            }
            changes.push((start_time, Ty { offset: start_off, abbr: start_abbr, summer }));
        }
        if let Some((secs, kind, _)) = until_local {
            start_time = secs;
            if kind == Kind::Wall {
                start_time -= i64::from(save);
            }
            if kind != Kind::Utc {
                start_time -= i64::from(stdoff);
            }
        }
    }
    let default = default.unwrap_or_else(|| {
        changes.first().map(|c| c.1.clone()).unwrap_or(Ty {
            offset: 0,
            abbr: "-00".into(),
            summer: false,
        })
    });

    // Sort by moment (keeping the order within one moment), then drop what changes nothing,
    // as `zic` does when it writes a zone.
    changes.sort_by_key(|c| c.0);
    let mut kept: Vec<(i64, Ty)> = Vec::new();
    for (t, ty) in changes {
        if let Some(last) = kept.last() {
            let before =
                if kept.len() == 1 { default.offset } else { kept[kept.len() - 2].1.offset };
            if t + i64::from(last.1.offset) <= last.0 + i64::from(before) {
                kept.last_mut().expect("checked non-empty").1 = ty;
                continue;
            }
            if last.1 == ty {
                continue;
            }
        }
        kept.push((t, ty));
    }

    // The type in force at the start of the table, and the changes after it.
    let mut initial = default;
    let mut after: Vec<(i64, Ty)> = Vec::new();
    for (t, ty) in kept {
        if t <= START {
            initial = ty;
        } else {
            after.push((t, ty));
        }
    }

    let posix = posix_string(eras, rules).map_err(|e| format!("zone {name}: {e}"))?;
    let table_end = days_from_civil(i64::from(end_year), 1, 1) * 86_400;
    after.retain(|(t, _)| *t < table_end);

    // Drop a change to the type already in force (which dropping others can leave behind).
    let mut types = vec![initial.clone()];
    let mut transitions = Vec::new();
    let mut current = initial;
    for (t, ty) in after {
        if ty == current {
            continue;
        }
        let index = match types.iter().position(|x| *x == ty) {
            Some(i) => i,
            None => {
                types.push(ty.clone());
                types.len() - 1
            }
        };
        transitions.push((t, index));
        current = ty;
    }
    if types.len() > 255 {
        return Err(format!("zone {name} has {} types", types.len()));
    }
    Ok(Compiled { types, transitions, end_year, posix })
}

/// A POSIX `TZ` rule string for the last era's rules that never end (`max`), or an empty
/// string if there are none. (The standard time and summer time rules; an error for any other
/// combination, which the source doesn't have.)
fn posix_string(
    eras: &[Era],
    rules: &BTreeMap<String, Vec<Rule>>,
) -> std::result::Result<String, String> {
    let Some(era) = eras.last() else { return Ok(String::new()) };
    let Rules::Named(r) = &era.rules else { return Ok(String::new()) };
    let set = rules.get(r).ok_or("missing rules")?;
    let forever: Vec<&Rule> = set.iter().filter(|x| x.to == i32::MAX).collect();
    if forever.is_empty() {
        return Ok(String::new());
    }
    let standard: Vec<&&Rule> = forever.iter().filter(|x| !x.summer).collect();
    let summer: Vec<&&Rule> = forever.iter().filter(|x| x.summer).collect();
    let ([standard], [summer]) = (standard.as_slice(), summer.as_slice()) else {
        return Err(format!(
            "rules {r} have {} standard-time and {} summer-time rules that never end; \
             exactly one of each is needed for a POSIX rule string",
            standard.len(),
            summer.len()
        ));
    };
    let (standard, summer) = (**standard, **summer);
    let stdoff = era.stdoff;
    let std_abbr =
        abbreviation(&era.format, Some(&standard.letters), false, stdoff + standard.save)?;
    let sum_abbr = abbreviation(&era.format, Some(&summer.letters), true, stdoff + summer.save)?;
    let mut s = String::new();
    s.push_str(&posix_name(&std_abbr));
    s.push_str(&posix_offset(-(stdoff + standard.save)));
    s.push_str(&posix_name(&sum_abbr));
    if summer.save - standard.save != 3600 {
        s.push_str(&posix_offset(-(stdoff + summer.save)));
    }
    s.push(',');
    // The change into summer time happens at the clock in force before it (standard), the
    // change out of it at the summer clock.
    s.push_str(&posix_rule(summer, stdoff, standard.save)?);
    s.push(',');
    s.push_str(&posix_rule(standard, stdoff, summer.save)?);
    Ok(s)
}

/// An abbreviation as a POSIX `TZ` string writes it: bare if it is three or more letters,
/// otherwise in `<>`.
fn posix_name(abbr: &str) -> String {
    if abbr.len() >= 3 && abbr.bytes().all(|b| b.is_ascii_alphabetic()) {
        abbr.to_string()
    } else {
        format!("<{abbr}>")
    }
}

/// `h[:mm[:ss]]` with a minus sign if negative; the form of POSIX offsets and times.
fn posix_offset(secs: i32) -> String {
    let sign = if secs < 0 { "-" } else { "" };
    let a = secs.unsigned_abs();
    let (h, m, s) = (a / 3600, a % 3600 / 60, a % 60);
    if s != 0 {
        format!("{sign}{h}:{m:02}:{s:02}")
    } else if m != 0 {
        format!("{sign}{h}:{m:02}")
    } else {
        format!("{sign}{h}")
    }
}

/// One rule as `Mm.w.d[/time]` (or `Jn[/time]`), the time being the wall clock just before
/// the change. `stdoff` is the zone's standard offset and `save_before` the amount of summer
/// time in force just before this rule.
fn posix_rule(rule: &Rule, stdoff: i32, save_before: i32) -> std::result::Result<String, String> {
    let mut tod = i64::from(rule.at.secs);
    match rule.at.kind {
        Kind::Wall => {}
        Kind::Standard => tod += i64::from(save_before),
        Kind::Utc => tod += i64::from(stdoff) + i64::from(save_before),
    }
    // `Mm.w.d` means weekday d of week w, counting from the 1st; the source's "first Friday
    // on or after the 23rd" is written as the Thursday of week 4, a day later in the day.
    let moved = |weekday: u8, day: u8| -> std::result::Result<(u8, u8, i64), String> {
        let k = (day - 1) % 7;
        let week = (day - 1) / 7 + 1;
        if week > 4 {
            return Err(format!("a rule on or after day {day} can't be a POSIX rule"));
        }
        Ok((week, (weekday + 7 - k) % 7, i64::from(k) * 86_400))
    };
    let (text, tod) = match rule.day {
        DayRule::Last(w) => (format!("M{}.5.{w}", rule.month), tod),
        DayRule::OnOrAfter(w, d) => {
            let (week, wd, shift) = moved(w, d)?;
            (format!("M{}.{week}.{wd}", rule.month), tod + shift)
        }
        DayRule::OnOrBefore(w, d) => {
            if d < 7 {
                return Err(format!("a rule on or before day {d} can't be a POSIX rule"));
            }
            let (week, wd, shift) = moved(w, d - 6)?;
            (format!("M{}.{week}.{wd}", rule.month), tod + shift)
        }
        DayRule::Day(d) => {
            const BEFORE: [u16; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
            if rule.month == 2 && d == 29 {
                return Err("a rule on 29 February can't be a POSIX rule".into());
            }
            (format!("J{}", BEFORE[usize::from(rule.month) - 1] + u16::from(d)), tod)
        }
    };
    let tod = i32::try_from(tod).map_err(|_| "a rule's time is out of range".to_string())?;
    Ok(if tod == 7200 { text } else { format!("{text}/{}", posix_offset(tod)) })
}

// ---- reading the source and writing the table ----------------------------------------------

/// The names and codes `zone1970.tab` gives each zone: its countries and comment.
fn parse_zone_tab(
    text: &str,
    countries: &BTreeSet<String>,
) -> Result<BTreeMap<String, (String, String)>> {
    let mut out = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let at = |msg: &str| format!("zone1970.tab:{}: {msg}", n + 1);
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 3 || f.len() > 4 {
            return Err(at("a line has codes, coordinates, a zone name and an optional comment"));
        }
        for code in f[0].split(',') {
            if !countries.contains(code) {
                return Err(at(&format!("{code} is not in iso3166.tab")));
            }
        }
        let comment = f.get(3).copied().unwrap_or("").to_string();
        if f[0].len() > 255 || comment.len() > 255 {
            return Err(at("a code list or comment is over 255 bytes"));
        }
        if out.insert(f[2].to_string(), (f[0].to_string(), comment)).is_some() {
            return Err(at(&format!("{} appears twice", f[2])));
        }
    }
    Ok(out)
}

/// Checks every file listed in `SHA512SUMS` against its SHA-512.
fn check_sums(dir: &Path) -> Result {
    let sums = fs::read_to_string(dir.join("SHA512SUMS"))
        .map_err(|e| format!("{}: {e}", dir.join("SHA512SUMS").display()))?;
    let mut seen = BTreeSet::new();
    for (n, line) in sums.lines().enumerate() {
        let Some((hash, name)) = line.split_once("  ") else {
            return Err(format!("SHA512SUMS:{}: not `HASH  NAME`", n + 1));
        };
        let data = fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}"))?;
        let got: String = Sha512::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
        if !got.eq_ignore_ascii_case(hash) {
            return Err(format!("{name}: its SHA-512 is not the one in SHA512SUMS"));
        }
        seen.insert(name.to_string());
    }
    for name in SOURCE_FILES.iter().chain(&["zone1970.tab", "iso3166.tab", "leap-seconds.list"]) {
        if !seen.contains(*name) {
            return Err(format!("{name} is not listed in SHA512SUMS"));
        }
    }
    Ok(())
}

/// What `compile` gives.
pub struct Table {
    /// The bytes of `zones.bin`.
    pub bytes: Vec<u8>,
    /// Each zone's own bytes in the table, by name (to say which zones changed).
    pub zones: BTreeMap<String, Vec<u8>>,
    /// Link name -> the zone it names.
    pub links: BTreeMap<String, String>,
}

/// Compiles the source in `dir` (after checking its SHA-512s) into the table.
pub fn compile(dir: &Path) -> Result<Table> {
    check_sums(dir)?;
    let version = fs::read_to_string(dir.join("VERSION")).map_err(|e| format!("VERSION: {e}"))?;
    let release = version
        .lines()
        .find_map(|l| l.strip_prefix("release "))
        .ok_or("VERSION has no `release` line")?
        .trim()
        .to_string();
    let mut db = Database::default();
    for file in SOURCE_FILES {
        let text = fs::read_to_string(dir.join(file)).map_err(|e| format!("{file}: {e}"))?;
        parse_file(&mut db, file, &text)?;
    }
    let countries: BTreeSet<String> = fs::read_to_string(dir.join("iso3166.tab"))
        .map_err(|e| format!("iso3166.tab: {e}"))?
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split('\t').next().map(str::to_string))
        .collect();
    let tab = parse_zone_tab(
        &fs::read_to_string(dir.join("zone1970.tab")).map_err(|e| format!("zone1970.tab: {e}"))?,
        &countries,
    )?;
    build(&db, &release, &tab)
}

fn build(db: &Database, release: &str, tab: &BTreeMap<String, (String, String)>) -> Result<Table> {
    // Links resolved to the zone they end at.
    let mut links = BTreeMap::new();
    for (name, target) in &db.links {
        if db.zones.contains_key(name) {
            return Err(format!("{name} is both a zone and a link"));
        }
        let mut at = target;
        let mut steps = 0;
        while let Some(next) = db.links.get(at) {
            at = next;
            steps += 1;
            if steps > 16 {
                return Err(format!("the link {name} loops"));
            }
        }
        if !db.zones.contains_key(at) {
            return Err(format!("the link {name} leads to {at}, which is not a zone"));
        }
        links.insert(name.clone(), at.clone());
    }
    for name in tab.keys() {
        if !db.zones.contains_key(name) {
            return Err(format!("zone1970.tab names {name}, which is not a zone"));
        }
    }
    let mut zones = BTreeMap::new();
    for (name, eras) in &db.zones {
        let compiled = work_out(name, eras, &db.rules)?;
        let (countries, comment) = tab.get(name).cloned().unwrap_or_default();
        zones.insert(name.clone(), write_zone(&compiled, &countries, &comment)?);
    }
    let bytes = write_table(release, &zones, &links)?;
    Ok(Table { bytes, zones, links })
}

fn put_u16(out: &mut Vec<u8>, v: usize) -> Result {
    let v = u16::try_from(v).map_err(|_| format!("{v} doesn't fit in 16 bits"))?;
    out.extend_from_slice(&v.to_le_bytes());
    Ok(())
}

fn put_u8(out: &mut Vec<u8>, v: usize) -> Result {
    out.push(u8::try_from(v).map_err(|_| format!("{v} doesn't fit in 8 bits"))?);
    Ok(())
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v & 0x7F) as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// One zone's bytes (see `lib/tz/src/table.rs`, "A zone").
fn write_zone(z: &Compiled, countries: &str, comment: &str) -> Result<Vec<u8>> {
    // Every change is a multiple of `unit` seconds (up to an hour), which makes the numbers
    // that are stored smaller.
    let unit = z.transitions.iter().fold(3600u64, |g, (t, _)| gcd(g, *t as u64));
    let tbits = usize::BITS - (z.types.len() - 1).leading_zeros();
    let mut trans = Vec::new();
    let mut previous = 0i64;
    for (t, ty) in &z.transitions {
        let steps = ((*t - previous) as u64) / unit;
        put_varint(&mut trans, (steps << tbits) | *ty as u64);
        previous = *t;
    }
    let mut out = Vec::new();
    put_u16(&mut out, z.end_year as usize)?;
    put_u16(&mut out, z.transitions.len())?;
    put_u16(&mut out, trans.len())?;
    put_u16(&mut out, unit as usize)?;
    put_u8(&mut out, z.types.len())?;
    put_u8(&mut out, z.posix.len())?;
    put_u8(&mut out, countries.len())?;
    put_u8(&mut out, comment.len())?;
    for ty in &z.types {
        out.extend_from_slice(&ty.offset.to_le_bytes());
        if ty.abbr.is_empty()
            || ty.abbr.len() > 14
            || !ty.abbr.bytes().all(|b| (0x21..0x7F).contains(&b))
        {
            return Err(format!(
                "the abbreviation `{}` is not 1 to 14 printable characters",
                ty.abbr
            ));
        }
        put_u8(&mut out, ty.abbr.len() | if ty.summer { 0x80 } else { 0 })?;
        out.extend_from_slice(ty.abbr.as_bytes());
    }
    out.extend_from_slice(&trans);
    out.extend_from_slice(z.posix.as_bytes());
    out.extend_from_slice(countries.as_bytes());
    out.extend_from_slice(comment.as_bytes());
    Ok(out)
}

/// The whole table (see `lib/tz/src/table.rs`).
fn write_table(
    release: &str,
    zones: &BTreeMap<String, Vec<u8>>,
    links: &BTreeMap<String, String>,
) -> Result<Vec<u8>> {
    if release.len() > 8 || !release.is_ascii() {
        return Err(format!("the release `{release}` doesn't fit in 8 ASCII bytes"));
    }
    // Zone numbers follow the sorted names; the index of all names is sorted the same way.
    let zone_number: BTreeMap<&str, usize> =
        zones.keys().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
    let mut all: Vec<(&str, usize)> =
        zones.keys().map(|n| (n.as_str(), zone_number[n.as_str()])).collect();
    for (link, target) in links {
        all.push((link.as_str(), zone_number[target.as_str()]));
    }
    all.sort();
    let mut pool = Vec::new();
    let mut pool_at: BTreeMap<&str, usize> = BTreeMap::new();
    for (name, _) in &all {
        if name.is_empty()
            || name.len() > 40
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_-+".contains(&b))
        {
            return Err(format!(
                "the name `{name}` is not 1 to 40 characters of letters, digits and /_-+"
            ));
        }
        pool_at.insert(name, pool.len());
        pool.extend_from_slice(name.as_bytes());
    }
    let mut index = Vec::new();
    for (name, zone) in &all {
        put_u16(&mut index, pool_at[name])?;
        put_u16(&mut index, *zone)?;
        put_u8(&mut index, name.len())?;
        index.push(0);
    }
    let mut directory = Vec::new();
    let mut data = Vec::new();
    for (name, blob) in zones {
        directory.extend_from_slice(&(data.len() as u32).to_le_bytes());
        put_u16(&mut directory, pool_at[name.as_str()])?;
        put_u8(&mut directory, name.len())?;
        directory.push(0);
        data.extend_from_slice(blob);
    }
    let header_len = 36;
    let total = header_len + index.len() + pool.len() + directory.len() + data.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"PBRTZONE");
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    let mut rel = [0u8; 8];
    rel[..release.len()].copy_from_slice(release.as_bytes());
    out.extend_from_slice(&rel);
    out.extend_from_slice(&(all.len() as u32).to_le_bytes());
    out.extend_from_slice(&(zones.len() as u32).to_le_bytes());
    out.extend_from_slice(&(pool.len() as u32).to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&index);
    out.extend_from_slice(&pool);
    out.extend_from_slice(&directory);
    out.extend_from_slice(&data);
    debug_assert_eq!(out.len(), total);
    Ok(out)
}

/// Each zone's bytes and each link, read back from a table written by `write_table` (to say
/// what a new table changes); `None` if it isn't one.
/// A table's zones' bytes by name, and its links.
type Summary = (BTreeMap<String, Vec<u8>>, BTreeMap<String, String>);

fn read_summary(bytes: &[u8]) -> Option<Summary> {
    let u16_at =
        |o: usize| bytes.get(o..o + 2).map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])));
    let u32_at = |o: usize| {
        bytes.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    if bytes.get(..8)? != b"PBRTZONE" {
        return None;
    }
    let (names, zones, pool_len) = (u32_at(20)?, u32_at(24)?, u32_at(28)?);
    let index = 36;
    let pool = index + names * 6;
    let dir = pool + pool_len;
    let data = dir + zones * 8;
    let name_at = |off: usize, len: usize| {
        bytes.get(pool + off..pool + off + len).map(|b| String::from_utf8_lossy(b).into_owned())
    };
    let mut zone_names = Vec::new();
    let mut starts = Vec::new();
    for z in 0..zones {
        let e = dir + z * 8;
        starts.push(data + u32_at(e)?);
        zone_names.push(name_at(u16_at(e + 4)?, *bytes.get(e + 6)? as usize)?);
    }
    starts.push(bytes.len());
    let mut blobs = BTreeMap::new();
    for (z, name) in zone_names.iter().enumerate() {
        blobs.insert(name.clone(), bytes.get(starts[z]..starts[z + 1])?.to_vec());
    }
    let mut links = BTreeMap::new();
    for i in 0..names {
        let e = index + i * 6;
        let name = name_at(u16_at(e)?, *bytes.get(e + 4)? as usize)?;
        let zone = zone_names.get(u16_at(e + 2)?)?.clone();
        if name != zone {
            links.insert(name, zone);
        }
    }
    Some((blobs, links))
}

/// Seconds from 1900-01-01 (where NTP, and so `leap-seconds.list`, counts from) to 1970-01-01.
const NTP_TO_UNIX: i64 = 2_208_988_800;

/// Turns IERS's `leap-seconds.list` into the Rust source of `lib/tz/src/leap.rs` (note 0041,
/// section 5's "Leap seconds"). Mars's clock needs TAI - UTC, which POSIX time leaves out.
///
/// The table is a separate small generated file, not a section of `zones.bin`, so the table's
/// format (and its reader and fuzzer) stay as they are; the same command writes both and the
/// same test checks both are current. Times are converted from NTP seconds to POSIX ones.
pub fn leap_source(dir: &Path) -> Result<String> {
    check_sums(dir)?;
    let text = fs::read_to_string(dir.join("leap-seconds.list"))
        .map_err(|e| format!("leap-seconds.list: {e}"))?;
    let mut leaps: Vec<(i64, i64)> = Vec::new();
    let mut expires = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("#@") {
            let n: i64 = rest.trim().parse().map_err(|_| "leap-seconds.list: bad expiry")?;
            expires = Some(n - NTP_TO_UNIX);
        } else if !line.starts_with('#') && !line.trim().is_empty() {
            let mut f = line.split_whitespace();
            let (Some(t), Some(d)) = (f.next(), f.next()) else {
                return Err(format!("leap-seconds.list: bad line `{line}`"));
            };
            let t: i64 = t.parse().map_err(|_| format!("leap-seconds.list: bad line `{line}`"))?;
            let d: i64 = d.parse().map_err(|_| format!("leap-seconds.list: bad line `{line}`"))?;
            leaps.push((t - NTP_TO_UNIX, d));
        }
    }
    let expires = expires.ok_or("leap-seconds.list has no expiry line (`#@`)")?;
    if leaps.is_empty() || leaps.windows(2).any(|w| w[0].0 >= w[1].0 || w[0].1 >= w[1].1) {
        return Err("leap-seconds.list: times and values must be in increasing order".into());
    }
    let mut out = String::new();
    out.push_str("// SPDX-License-Identifier: MPL-2.0\n");
    out.push_str("// Copyright (C) 2026 Christopher Cameron-Dow\n\n");
    out.push_str(
        "//! Leap seconds, made by `cargo xtask tzdata` from `data/tzdata/leap-seconds.list`.\n",
    );
    out.push_str(
        "//! Do not edit by hand: a test fails if this is not what the source compiles to.\n\n",
    );
    out.push_str("/// Each leap second: the POSIX second count (since 1970 UTC) from which TAI - UTC is the\n");
    out.push_str("/// second number, in seconds.\n");
    writeln!(out, "pub(crate) static LEAPS: [(i64, i32); {}] = [", leaps.len()).ok();
    for (t, d) in &leaps {
        writeln!(out, "    ({t}, {d}),").ok();
    }
    out.push_str("];\n\n");
    out.push_str("/// When the list expires (a POSIX second count): after it no later leap second is known.\n");
    writeln!(out, "pub(crate) const LEAP_LIST_EXPIRES: i64 = {expires};").ok();
    Ok(out)
}

/// `cargo xtask tzdata`: checks the source, compiles it, writes `lib/tz/src/zones.bin` and
/// `lib/tz/src/leap.rs`, and says what changed.
pub fn run(root: &Path) -> Result {
    let table = compile(&root.join("data").join("tzdata"))?;
    let leap = leap_source(&root.join("data").join("tzdata"))?;
    let leap_out = root.join("lib").join("tz").join("src").join("leap.rs");
    fs::write(&leap_out, leap).map_err(|e| format!("{}: {e}", leap_out.display()))?;
    let out = root.join("lib").join("tz").join("src").join("zones.bin");
    let previous = fs::read(&out).ok().and_then(|b| read_summary(&b));
    fs::write(&out, &table.bytes).map_err(|e| format!("{}: {e}", out.display()))?;
    println!(
        "tzdata: {} zones, {} names, {} bytes in {}",
        table.zones.len(),
        table.zones.len() + table.links.len(),
        table.bytes.len(),
        out.strip_prefix(root).unwrap_or(&out).display()
    );
    match previous {
        None => println!("tzdata: no previous table to compare with"),
        Some((old_zones, old_links)) => {
            let mut changes = String::new();
            for (name, blob) in &table.zones {
                match old_zones.get(name) {
                    None => writeln!(changes, "  new zone {name}").ok(),
                    Some(old) if old != blob => writeln!(changes, "  changed zone {name}").ok(),
                    Some(_) => None,
                };
            }
            for name in old_zones.keys().filter(|n| !table.zones.contains_key(*n)) {
                writeln!(changes, "  removed zone {name}").ok();
            }
            for (name, target) in &table.links {
                match old_links.get(name) {
                    None => writeln!(changes, "  new link {name} -> {target}").ok(),
                    Some(old) if old != target => {
                        writeln!(changes, "  link {name} now -> {target} (was {old})").ok()
                    }
                    Some(_) => None,
                };
            }
            for name in old_links.keys().filter(|n| !table.links.contains_key(*n)) {
                writeln!(changes, "  removed link {name}").ok();
            }
            if changes.is_empty() {
                println!("tzdata: no zone changed");
            } else {
                println!("tzdata: changes since the previous table:\n{}", changes.trim_end());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(text: &str) -> std::result::Result<Database, String> {
        let mut db = Database::default();
        parse_file(&mut db, "test", text)?;
        Ok(db)
    }

    #[test]
    fn times() {
        assert_eq!(parse_hms("2"), Some(7200));
        assert_eq!(parse_hms("2:30"), Some(9000));
        assert_eq!(parse_hms("-0:44:30"), Some(-2670));
        assert_eq!(parse_hms("24:00"), Some(86400));
        assert_eq!(parse_hms("260:00"), Some(936_000));
        assert_eq!(parse_hms("-"), Some(0));
        // Fractions round to the nearest second, ties to even.
        assert_eq!(parse_hms("0:29:45.50"), Some(1786));
        assert_eq!(parse_hms("0:00:00.5"), Some(0));
        assert_eq!(parse_hms("0:00:01.5"), Some(2));
        assert_eq!(parse_hms("0:00:19.13"), Some(19));
        assert_eq!(parse_hms("1:60"), None);
        assert_eq!(parse_hms(""), None);
        assert_eq!(parse_hms("1::2"), None);
        assert_eq!(parse_hms("x"), None);
    }

    #[test]
    fn at_suffixes() {
        let t = |s| parse_tod(s).unwrap();
        assert_eq!(t("2:00"), Tod { secs: 7200, kind: Kind::Wall });
        assert_eq!(t("2:00w"), Tod { secs: 7200, kind: Kind::Wall });
        assert_eq!(t("2:00s"), Tod { secs: 7200, kind: Kind::Standard });
        for s in ["1:00u", "1:00g", "1:00z"] {
            assert_eq!(t(s), Tod { secs: 3600, kind: Kind::Utc });
        }
        assert_eq!(t("-1"), Tod { secs: -3600, kind: Kind::Wall });
        assert_eq!(parse_save("1:00d"), Some((3600, true)));
        assert_eq!(parse_save("0:00d"), Some((0, true)));
        assert_eq!(parse_save("1:00s"), Some((3600, false)));
        assert_eq!(parse_save("-1:00"), Some((-3600, true)));
        assert_eq!(parse_save("0"), Some((0, false)));
    }

    #[test]
    fn days_of_the_month() {
        assert_eq!(parse_day("5"), Some(DayRule::Day(5)));
        assert_eq!(parse_day("lastSun"), Some(DayRule::Last(0)));
        assert_eq!(parse_day("lastsa"), Some(DayRule::Last(6)));
        assert_eq!(parse_day("Sun>=8"), Some(DayRule::OnOrAfter(0, 8)));
        assert_eq!(parse_day("Sat<=25"), Some(DayRule::OnOrBefore(6, 25)));
        assert_eq!(parse_day("Thursday>=1"), Some(DayRule::OnOrAfter(4, 1)));
        assert_eq!(parse_day("32"), None);
        assert_eq!(parse_day("0"), None);
        assert_eq!(parse_day("last"), None);
        assert_eq!(parse_day("S>=1"), None);
        assert_eq!(parse_day("Foo>=1"), None);
        // 2026-03-29 was the last Sunday of March; 2026-10-25 the last of October.
        let secs = |y, m, d, t| rule_local_seconds(y, m, d, t);
        let day = |s: i64| s.div_euclid(86_400);
        assert_eq!(day(secs(2026, 3, DayRule::Last(0), 0)), days_from_civil(2026, 3, 29));
        assert_eq!(day(secs(2026, 3, DayRule::OnOrAfter(0, 8), 0)), days_from_civil(2026, 3, 8));
        assert_eq!(
            day(secs(2026, 10, DayRule::OnOrBefore(0, 25), 0)),
            days_from_civil(2026, 10, 25)
        );
        assert_eq!(day(secs(2026, 3, DayRule::Day(9), 0)), days_from_civil(2026, 3, 9));
        // "Oct Sun>=31" can be in November: 2026-11-01 is a Sunday.
        assert_eq!(day(secs(2026, 10, DayRule::OnOrAfter(0, 31), 0)), days_from_civil(2026, 11, 1));
        assert_eq!(
            secs(2026, 3, DayRule::Day(9), 25 * 3600),
            (days_from_civil(2026, 3, 9) + 1) * 86_400 + 3600
        );
    }

    #[test]
    fn rule_and_zone_lines() {
        let d = db("# a comment\n\
                    Rule  EU  1981 max - Mar lastSun 1:00u 1:00 S # trailing\n\
                    Rule  EU  1977 only - Sep lastSun 1:00u 0 -\n\
                    Zone Europe/Test 0:34:08 - LMT 1853 Jul 16\n\
                    \t1:00 EU CE%sT 1981\n\
                    \t1:00 1:00 CEST 2000 Mar lastSun 2:00s\n\
                    \t1:00 - CET\n\
                    Link Europe/Test Europe/Other\n")
        .unwrap();
        let rules = &d.rules["EU"];
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].to, i32::MAX);
        assert_eq!(rules[1].to, 1977);
        assert_eq!(rules[1].letters, "");
        let z = &d.zones["Europe/Test"];
        assert_eq!(z.len(), 4);
        assert_eq!(z[0].stdoff, 2048);
        let u = z[0].until.as_ref().unwrap();
        assert_eq!((u.year, u.month, u.day, u.at.secs), (1853, 7, DayRule::Day(16), 0));
        assert!(matches!(z[1].rules, Rules::Named(ref n) if n == "EU"));
        assert!(matches!(z[2].rules, Rules::Fixed(3600, true)));
        let u = z[2].until.as_ref().unwrap();
        assert_eq!((u.year, u.month, u.day), (2000, 3, DayRule::Last(0)));
        assert_eq!(u.at, Tod { secs: 7200, kind: Kind::Standard });
        assert!(z[3].until.is_none());
        assert_eq!(d.links["Europe/Other"], "Europe/Test");
        // A partial UNTIL: just a year.
        assert_eq!(z[1].until.as_ref().unwrap().month, 1);
    }

    #[test]
    fn bad_lines_say_where() {
        let e =
            db("Rule X 2000 2001 - Mar lastSun 2:00 1:00 S\nRule X 2000 1999 - Mar 1 2:00 0 -\n")
                .unwrap_err();
        assert!(e.starts_with("test:2:"), "{e}");
        let e = db("Rule X 2000 2001 - Foo 1 2:00 0 -\n").unwrap_err();
        assert!(e.starts_with("test:1:") && e.contains("IN"), "{e}");
        let e = db("Rule X 2000 2001 - Mar 1 2:00 0\n").unwrap_err();
        assert!(e.starts_with("test:1:"), "{e}");
        let e = db("Zone A 1:00 - X 2000\n\nRule X 2000 2001 - Mar 1 2:00 0 -\n").unwrap_err();
        assert!(e.starts_with("test:3:") && e.contains("continuation"), "{e}");
        let e = db("Zone A 1:00 - X 2000\n").unwrap_err();
        assert!(e.contains("A") && e.contains("continuation"), "{e}");
        let e = db("  1:00 - X\n").unwrap_err();
        assert!(e.starts_with("test:1:"), "{e}");
        let e = db("Zone A 1:00 - X\nZone A 2:00 - Y\n").unwrap_err();
        assert!(e.starts_with("test:2:") && e.contains("twice"), "{e}");
        let e = db("Zone A 1:xx - X\n").unwrap_err();
        assert!(e.starts_with("test:1:") && e.contains("STDOFF"), "{e}");
        let e = db("Zone A 1:00 - X 2000 Foo\n 1:00 - Y\n").unwrap_err();
        assert!(e.starts_with("test:1:") && e.contains("month"), "{e}");
        let e = db("Link A\n").unwrap_err();
        assert!(e.starts_with("test:1:"), "{e}");
        let e = db("Frob A B\n").unwrap_err();
        assert!(e.starts_with("test:1:"), "{e}");
    }

    const LONDON: &str = "\
Rule GB-Eire 1972 1980 - Mar Sun>=16 2:00s 1:00 BST
Rule GB-Eire 1972 1980 - Oct Sun>=23 2:00s 0 GMT
Rule EU 1981 max - Mar lastSun 1:00u 1:00 S
Rule EU 1996 max - Oct lastSun 1:00u 0 -
Zone Europe/London -0:01:15 - LMT 1847 Dec 1
\t0:00 GB-Eire %s 1996
\t0:00 EU GMT/BST
Zone Etc/UTC 0 - UTC
Zone Etc/GMT-14 14 - %z
Zone Asia/Kolkata 5:30 - IST
";

    fn compile_text(text: &str, name: &str) -> Compiled {
        let d = db(text).unwrap();
        work_out(name, &d.zones[name], &d.rules).unwrap()
    }

    #[test]
    fn a_small_zone() {
        let london = compile_text(LONDON, "Europe/London");
        assert_eq!(london.posix, "GMT0BST,M3.5.0/1,M10.5.0");
        assert_eq!(london.end_year, 2038);
        assert_eq!(london.types[0], Ty { offset: 0, abbr: "GMT".into(), summer: false });
        // 2026's changes are the last Sundays of March and October, at 01:00 UTC.
        let at = |y, m, d| days_from_civil(y, m, d) * 86_400 + 3600;
        let find = |t| london.transitions.iter().find(|c| c.0 == t).map(|c| &london.types[c.1]);
        let bst = find(at(2026, 3, 29)).expect("the March change");
        assert_eq!((bst.offset, bst.abbr.as_str(), bst.summer), (3600, "BST", true));
        let gmt = find(at(2026, 10, 25)).expect("the October change");
        assert_eq!((gmt.offset, gmt.abbr.as_str(), gmt.summer), (0, "GMT", false));
        // Strictly increasing, all after the start, and no change to the type in force.
        assert!(london.transitions.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 != w[1].1));
        assert!(london.transitions[0].0 > 0);

        let utc = compile_text(LONDON, "Etc/UTC");
        assert_eq!((utc.types.len(), utc.transitions.len(), utc.posix.as_str()), (1, 0, ""));
        let plus14 = compile_text(LONDON, "Etc/GMT-14");
        assert_eq!(plus14.types[0], Ty { offset: 50_400, abbr: "+14".into(), summer: false });
        let kolkata = compile_text(LONDON, "Asia/Kolkata");
        assert_eq!(kolkata.types[0].abbr, "IST");
    }

    #[test]
    fn posix_strings() {
        let rule = |text: &str| {
            let d = db(&format!("Rule R {text}\n")).unwrap();
            d.rules["R"][0].clone()
        };
        // Israel: the Friday on or after the 23rd at 02:00 is the Thursday of week 4 at 26:00.
        let r = rule("2013 max - Mar Fri>=23 2:00 1:00 D");
        assert_eq!(posix_rule(&r, 7200, 0).unwrap(), "M3.4.4/26");
        // Palestine's "Sat<=30" is the Thursday of week 4, two days later in the day.
        let r = rule("2059 max - Mar Sat<=30 2:00 1:00 S");
        assert_eq!(posix_rule(&r, 7200, 0).unwrap(), "M3.4.4/50");
        // Greenland: 01:00 UTC at -2:00 standard time is -1:00 on the clock.
        let r = rule("2023 max - Mar lastSun 1:00u 1:00 -");
        assert_eq!(posix_rule(&r, -7200, 0).unwrap(), "M3.5.0/-1");
        // Chatham: 2:45 standard time, and an hour later at the end of summer time.
        let r = rule("2008 max - Apr Sun>=1 2:45s 0 -");
        assert_eq!(posix_rule(&r, 45_900, 3600).unwrap(), "M4.1.0/3:45");
        let r = rule("2008 max - Oct 25 2:00 0 -");
        assert_eq!(posix_rule(&r, 0, 0).unwrap(), "J298");
        assert_eq!(posix_name("BST"), "BST");
        assert_eq!(posix_name("+03"), "<+03>");
        assert_eq!(posix_name("-0430"), "<-0430>");
        assert_eq!(posix_offset(-3600), "-1");
        assert_eq!(posix_offset(45_900), "12:45");
        assert_eq!(posix_offset(0), "0");
    }

    #[test]
    fn format_letters() {
        assert_eq!(abbreviation("C%sT", Some("D"), true, 0).unwrap(), "CDT");
        assert_eq!(abbreviation("GMT/BST", None, true, 0).unwrap(), "BST");
        assert_eq!(abbreviation("GMT/BST", None, false, 0).unwrap(), "GMT");
        assert_eq!(abbreviation("%z", None, false, 19_800).unwrap(), "+0530");
        assert_eq!(abbreviation("%z", None, false, -14_400).unwrap(), "-04");
        assert!(abbreviation("C%sT", None, false, 0).is_err());
    }

    /// The checked-in table is exactly what the source compiles to: a hand edit, or a source
    /// change without `cargo xtask tzdata`, fails here.
    #[test]
    fn the_checked_in_table_is_current() {
        let root = crate::repo_root().unwrap();
        let table = compile(&root.join("data").join("tzdata")).unwrap();
        let checked_in = fs::read(root.join("lib").join("tz").join("src").join("zones.bin"))
            .expect("lib/tz/src/zones.bin is missing: run `cargo xtask tzdata`");
        assert!(
            table.bytes == checked_in,
            "lib/tz/src/zones.bin is out of date with data/tzdata: run `cargo xtask tzdata`"
        );
        let (zones, links) = read_summary(&checked_in).expect("the table reads back");
        assert_eq!(zones, table.zones);
        assert_eq!(links, table.links);
        let leap = leap_source(&root.join("data").join("tzdata")).unwrap();
        let leap_in = fs::read_to_string(root.join("lib").join("tz").join("src").join("leap.rs"))
            .expect("lib/tz/src/leap.rs is missing: run `cargo xtask tzdata`");
        assert!(
            leap == leap_in,
            "lib/tz/src/leap.rs is out of date with data/tzdata: run `cargo xtask tzdata`"
        );
    }

    #[test]
    fn a_changed_source_file_is_refused() {
        let root = crate::repo_root().unwrap();
        let dir = std::env::temp_dir().join(format!("pbr-tzdata-sums-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for entry in fs::read_dir(root.join("data").join("tzdata")).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
        }
        let mut text = fs::read_to_string(dir.join("europe")).unwrap();
        text.push_str("# changed\n");
        fs::write(dir.join("europe"), text).unwrap();
        let e = compile(&dir).err().expect("a changed file is refused");
        assert!(e.contains("europe"), "{e}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
