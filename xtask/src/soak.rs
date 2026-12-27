// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Judging a soak test (docs/design/0043-m8-tests-stages-and-release.md, section 4a):
//! `cargo xtask soak-check FILE`, and the end of `cargo xtask soak` (`desktop/soak.rs`).
//!
//! A system left running for days writes what it holds to its log every ten minutes: the kernel
//! (`kernel/src/census.rs`) its memory, its objects and each program's handles; the root program
//! (`services/root/src/soak.rs`) the open sockets and the space used on each volume. This reads
//! those lines, from a serial port's log or from the log a stick keeps (`start-NNNN.jsonl`), into
//! one [`Series`] for each thing counted, and says which **keep growing**.
//!
//! Counts go up and down as apps come and go, so comparing the first with the last says little.
//! What tells a leak from a busy hour is that a leak's *lowest* value rises too, for ever: see
//! [`growing`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// The first hour isn't judged: programs start, and caches fill.
const SETTLING_S: u64 = 3600;
/// The lengths of window looked at, in minutes.
const WINDOWS_MIN: [u64; 6] = [40, 60, 120, 180, 360, 720];
/// How many windows in a row a count must rise over.
const RISES: usize = 5;
/// What a volume may grow by: the most a start's kept log may take (note 0032, section 5).
const LOG_MAX: u64 = 4 << 20;

/// One thing counted: (seconds since the start, how many), in order.
type Series = Vec<(u64, u64)>;

/// What a log says.
#[derive(Default)]
pub struct Counts {
    /// By name: `kernel: capabilities`, `network: handles`...
    pub series: BTreeMap<String, Series>,
    /// When each census was taken, in seconds since the start.
    pub times: Vec<u64>,
    /// The errors the soak test itself reported, as `Soak: ...` lines.
    pub errors: Vec<String>,
}

/// A count that keeps growing.
#[derive(Debug, PartialEq, Eq)]
pub struct Growth {
    /// What was counted.
    pub name: String,
    /// The length of the windows it rose over, in minutes.
    pub window_min: u64,
    /// When the first of them began, in seconds since the start.
    pub from: u64,
    /// The lowest value in each window.
    pub lowest: Vec<u64>,
}

/// The message a line of either kind of log carries: a serial port's line is that already, and
/// a kept log's has it as the JSON string `text`.
fn message(line: &str) -> String {
    let Some((_, rest)) = line.split_once("\"text\":\"").filter(|_| line.starts_with('{')) else {
        return line.to_string();
    };
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            // (The lines looked for hold only quotes and backslashes that need escaping.)
            '\\' => out.extend(chars.next()),
            c => out.push(c),
        }
    }
    out
}

/// Splits `WORDS NUMBER` into the words and the number.
fn counted(part: &str) -> Option<(&str, u64)> {
    let (name, n) = part.trim().rsplit_once(' ')?;
    Some((name, n.parse().ok()?))
}

/// Reads the counts from a log.
pub fn read(log: &str) -> Counts {
    let mut out = Counts::default();
    // For each program, its counts at each census; one not running then has none.
    let mut programs: BTreeMap<String, BTreeMap<usize, u64>> = BTreeMap::new();
    let mut records = None;
    for line in log.lines() {
        let m = message(line);
        if let Some(at) = m.find("Census ") {
            // `Census N: ...`; the line saying how often they come has no number.
            let Some((number, rest)) = m[at + 7..].split_once(": ") else { continue };
            if number.parse::<u64>().is_err() {
                continue;
            }
            if let Some(rest) = rest.strip_prefix("up ") {
                let Some((up, rest)) = rest.split_once(" s, ") else { continue };
                let Ok(up) = up.parse::<u64>() else { continue };
                out.times.push(up);
                for part in rest.split(", ") {
                    if let Some(free) = part.strip_prefix("pages free ") {
                        // Judged by what is used, so that growing is always the bad way.
                        if let Some((free, total)) = free.split_once(" of ")
                            && let (Ok(f), Ok(t)) = (free.parse::<u64>(), total.parse::<u64>())
                        {
                            push(&mut out, "kernel: pages used", up, t.saturating_sub(f));
                        }
                    } else if let Some((name, n)) = counted(part) {
                        if name == "records" {
                            // It only ever grows: how many more each time is what is judged.
                            if let Some(before) = records.replace(n) {
                                let more = n.saturating_sub(before);
                                push(&mut out, "kernel: records logged each time", up, more);
                            }
                        } else {
                            push(&mut out, &format!("kernel: {name}"), up, n);
                        }
                    }
                }
            } else if let Some((name, rest)) =
                rest.strip_prefix('"').and_then(|r| r.split_once("\": "))
                && let Some(now) = out.times.len().checked_sub(1)
            {
                for (what, n) in rest.split(", ").filter_map(counted) {
                    programs.entry(format!("{name}: {what}")).or_default().insert(now, n);
                }
            }
        } else if let Some(at) = m.find("Soak: ") {
            let rest = &m[at + 6..];
            // Between two censuses; the last one's time is near enough.
            let up = out.times.last().copied().unwrap_or(0);
            if let Some(volume) = rest.strip_prefix("volume ") {
                // `volume "WHICH" used N of M`
                if let Some((name, n)) = volume.split(" of ").next().and_then(counted) {
                    let name = name.trim_end_matches(" used");
                    push(&mut out, &format!("volume {name}"), up, n);
                }
            } else if let Some(net) = rest.strip_prefix("network ") {
                for (what, n) in net.split(", ").filter_map(counted) {
                    push(&mut out, &format!("network's {what}"), up, n);
                }
            } else if m.contains("error: ") || line.contains("\"level\":\"error\"") {
                out.errors.push(rest.to_string());
            }
        }
    }
    for (name, at) in programs {
        let all = out.times.iter().enumerate();
        let s = all.map(|(i, &t)| (t, at.get(&i).copied().unwrap_or(0))).collect();
        out.series.insert(name, s);
    }
    out
}

fn push(out: &mut Counts, name: &str, up: u64, n: u64) {
    out.series.entry(name.to_string()).or_default().push((up, n));
}

/// Whether `series` keeps growing over windows of `window_min` minutes: over [`RISES`] windows in a
/// row, each window's lowest value is above the one before's, and the last one's lowest is more
/// than `slack` above the first one's *highest*.
///
/// A busy hour raises a count's highest value and leaves its lowest, so it fails the first test; a
/// count that wanders may pass it for a while by chance, but not the second. A leak passes both once
/// it has grown past the count's ordinary ups and downs.
fn growing(name: &str, series: &Series, window_min: u64, slack: u64) -> Option<Growth> {
    let length = window_min * 60;
    // For each whole window after the first hour: its lowest and highest value.
    let mut windows: BTreeMap<u64, (u64, u64)> = BTreeMap::new();
    for &(at, n) in series.iter().filter(|(at, _)| *at >= SETTLING_S) {
        let w = windows.entry((at - SETTLING_S) / length).or_insert((n, n));
        *w = (w.0.min(n), w.1.max(n));
    }
    // The last window is left out unless the run reached its end.
    let end = series.last()?.0;
    let whole: Vec<(u64, (u64, u64))> = windows
        .into_iter()
        .filter(|(i, _)| SETTLING_S + (i + 1) * length <= end + length / 4)
        .collect();
    whole.windows(RISES).find_map(|run| {
        let follow = run.windows(2).all(|p| p[1].0 == p[0].0 + 1);
        let rises = run.windows(2).all(|p| p[1].1.0 > p[0].1.0);
        let (first, last) = (run[0], run[RISES - 1]);
        (follow && rises && last.1.0 > first.1.1 + slack).then(|| Growth {
            name: name.to_string(),
            window_min,
            from: SETTLING_S + first.0 * length,
            lowest: run.iter().map(|w| w.1.0).collect(),
        })
    })
}

/// Everything in `counts` that keeps growing, each at the shortest window that shows it.
pub fn judge(counts: &Counts) -> Vec<Growth> {
    let one = |(name, s): (&String, &Series)| {
        let slack = if name.starts_with("volume ") { LOG_MAX } else { 0 };
        WINDOWS_MIN.iter().find_map(|&w| growing(name, s, w, slack))
    };
    counts.series.iter().filter_map(one).collect()
}

/// What the counts were and what keeps growing, in words; and whether the run is good.
pub fn report(counts: &Counts) -> (String, bool) {
    let hours = |s: u64| format!("{}.{} h", s / 3600, s % 3600 / 360);
    let last = counts.times.last().copied().unwrap_or(0);
    let mut out = format!("{} counts over {}\n", counts.times.len(), hours(last));
    if last < SETTLING_S + WINDOWS_MIN[0] * 60 * RISES as u64 {
        out.push_str("(too short a run to find a leak in)\n");
    }
    let grows = judge(counts);
    let bad: BTreeSet<&str> = grows.iter().map(|g| g.name.as_str()).collect();
    for (name, s) in &counts.series {
        let after = |s: &Series| -> Vec<u64> {
            s.iter().filter(|(t, _)| *t >= SETTLING_S).map(|(_, n)| *n).collect()
        };
        let values = after(s);
        let (Some(first), Some(last)) = (values.first(), values.last()) else { continue };
        let (low, high) =
            (values.iter().min().unwrap_or(first), values.iter().max().unwrap_or(last));
        let mark = if bad.contains(name.as_str()) { "GROWING" } else { "" };
        out.push_str(&format!(
            "  {name:<44} first {first:>12}  last {last:>12}  lowest {low:>12}  highest {high:>12}  {mark}\n"
        ));
    }
    for g in &grows {
        out.push_str(&format!(
            "{} keeps growing: its lowest in {} windows of {} minutes from {}: {:?}\n",
            g.name,
            RISES,
            g.window_min,
            hours(g.from),
            g.lowest
        ));
    }
    for e in &counts.errors {
        out.push_str(&format!("error: {e}\n"));
    }
    (out, grows.is_empty() && counts.errors.is_empty() && !counts.times.is_empty())
}

/// `cargo xtask soak-check FILE`.
pub fn check(args: &[String]) -> Result<(), String> {
    let [file] = args else { return Err("which log? cargo xtask soak-check FILE".into()) };
    let bytes = fs::read(Path::new(file)).map_err(|e| format!("{file}: {e}"))?;
    let counts = read(&String::from_utf8_lossy(&bytes));
    if counts.times.is_empty() {
        return Err(format!("{file} has no counts in it: was `soak` on the command line?"));
    }
    let (text, good) = report(&counts);
    print!("{text}");
    if good { Ok(()) } else { Err("the soak test failed: see above".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log with a count every ten minutes for `hours`, where the program `svc` holds
    /// `handles(minutes since the start)` handles.
    fn log(hours: u64, handles: impl Fn(u64) -> u64) -> String {
        let mut out = String::from("Census: counting every 600 s\n");
        for i in 1..=hours * 6 {
            let min = i * 10;
            out.push_str(&format!(
                "Census {i}: up {} s, pages free {} of 5000, heap 100, capabilities 7, \
                 processes 3, records {}\nCensus {i}: \"svc\": processes 1, handles {}, used 4096\n\
                 Census {i}: done\n[root] Soak: network grants 1, sockets {}\n\
                 [root] Soak: volume \"gpt A B\" used 1000 of 9000\n",
                min * 60,
                4000 - i % 7,
                i * 50,
                handles(min),
                i % 3
            ));
        }
        out
    }

    fn found(log: &str) -> Vec<String> {
        judge(&read(log)).into_iter().map(|g| g.name).collect()
    }

    /// Numbers that look random, the same every time: a small mixing function.
    fn noise(n: u64, below: u64) -> u64 {
        let x = (n + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        ((x ^ (x >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9) >> 33) % below.max(1)
    }

    #[test]
    fn reads_every_count() {
        let c = read(&log(2, |m| m));
        assert_eq!(c.times.len(), 12);
        assert_eq!(c.series["svc: handles"][0], (600, 10));
        assert_eq!(c.series["kernel: pages used"][0], (600, 1001));
        assert_eq!(c.series["kernel: capabilities"].len(), 12);
        assert_eq!(c.series["kernel: records logged each time"][0], (1200, 50));
        assert_eq!(c.series["network's sockets"][1], (1200, 2));
        assert_eq!(c.series["volume \"gpt A B\""][0], (600, 1000));
        assert!(c.errors.is_empty());
    }

    #[test]
    fn a_kept_log_reads_the_same() {
        let serial = log(2, |m| m);
        let kept: String = serial
            .lines()
            .map(|l| {
                let text = l.strip_prefix("[root] ").unwrap_or(l).replace('"', "\\\"");
                format!("{{\"seq\":1,\"level\":\"info\",\"from\":\"x\",\"text\":\"{text}\"}}\n")
            })
            .collect();
        assert_eq!(read(&serial).series, read(&kept).series);
    }

    #[test]
    fn a_handle_a_minute_is_found_within_six_hours() {
        assert_eq!(found(&log(6, |m| 40 + m)), ["svc: handles"]);
        // Among ordinary ups and downs too.
        assert_eq!(found(&log(6, |m| 40 + m + noise(m, 30))), ["svc: handles"]);
    }

    #[test]
    fn a_handle_every_three_hours_is_found_in_a_quiet_stretch() {
        assert_eq!(found(&log(24, |m| 40 + m / 180)), ["svc: handles"]);
    }

    #[test]
    fn three_days_of_ups_and_downs_are_not_a_leak() {
        assert_eq!(found(&log(72, |m| 40 + noise(m, 500))), [""; 0]);
        // A level that is reached and kept, however late.
        assert_eq!(found(&log(72, |m| if m > 1500 { 900 } else { 40 })), [""; 0]);
        // An app that is open now and then.
        assert_eq!(found(&log(72, |m| if m % 50 == 0 { m } else { 0 })), [""; 0]);
    }

    #[test]
    fn the_first_hour_is_not_judged() {
        assert_eq!(found(&log(72, |m| m.min(60) * 100)), [""; 0]);
    }

    #[test]
    fn a_volume_may_grow_by_the_kept_log() {
        let grows = |step: u64| {
            let mut c = Counts::default();
            for i in 1..200u64 {
                push(&mut c, "volume \"x\"", i * 600, i * step);
            }
            !judge(&c).is_empty()
        };
        // 4 MiB over the whole run is the log; ten times that isn't.
        assert!(!grows((4 << 20) / 200));
        assert!(grows((40 << 20) / 200));
    }

    #[test]
    fn an_error_fails_the_run() {
        let bad = log(12, |_| 5) + "[root] error: Soak: input wasn't started again\n";
        let (text, good) = report(&read(&bad));
        assert!(!good && text.contains("input wasn't started again"), "{text}");
        assert!(report(&read(&log(12, |_| 5))).1);
    }
}
