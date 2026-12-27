// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

use super::*;

fn rec<'a>(name: &'a str, text: &'a str) -> Record<'a> {
    Record { seq: 0, up_ns: 5, process: 7, level: Level::Info, name, text }
}

/// Every record from `from`, read `buf` bytes at a time: (texts, lost).
fn read_all<const N: usize>(r: &Ring<N>, mut from: u64, buf: usize) -> (Vec<String>, u64) {
    let mut out = vec![0u8; buf];
    let (mut texts, mut lost) = (Vec::new(), 0);
    loop {
        let got = r.read(from, &mut out);
        lost += got.lost;
        if got.copied == 0 {
            return (texts, lost);
        }
        texts.extend(records(&out[..got.copied]).map(|r| String::from(r.text)));
        from = got.next;
    }
}

#[test]
fn records_are_read_back_whole_with_their_fields() {
    let mut r: Ring<1024> = Ring::new();
    assert_eq!(read_all(&r, 0, 256), (vec![], 0));
    assert_eq!(r.push(rec("devmgr", "one")), 0);
    let warn = Record { up_ns: 9, process: 3, level: Level::Warning, ..rec("users", "two") };
    assert_eq!(r.push(warn), 1);
    let mut out = [0u8; 256];
    let got = r.read(0, &mut out);
    assert_eq!((got.next, got.lost), (2, 0));
    let all: Vec<Record<'_>> = records(&out[..got.copied]).collect();
    assert_eq!(all[0], Record { seq: 0, ..rec("devmgr", "one") });
    assert_eq!(all[1], Record { seq: 1, ..warn });
    // From the second; from past the end; nothing new.
    assert_eq!(read_all(&r, 1, 256).0, ["two"]);
    assert_eq!(r.read(2, &mut out), Read { copied: 0, next: 2, lost: 0 });
    assert_eq!(r.read(99, &mut out), Read { copied: 0, next: 2, lost: 0 });
}

#[test]
fn a_full_ring_pushes_out_the_oldest_and_says_what_was_lost() {
    // Each record here is 24 + 1 + 10 = 35 bytes: 4 fit in 150.
    let mut r: Ring<150> = Ring::new();
    for i in 0..10 {
        r.push(rec("x", &format!("record {i:03}")));
    }
    assert_eq!((r.first(), r.next()), (6, 10));
    assert_eq!(
        read_all(&r, 0, 150),
        (
            vec![
                "record 006".into(),
                "record 007".into(),
                "record 008".into(),
                "record 009".into()
            ],
            6
        )
    );
    // Read in pieces smaller than the ring: only whole records, carrying on where it stopped.
    assert_eq!(read_all(&r, 7, 40).0, ["record 007", "record 008", "record 009"]);
    // A buffer too small for one record copies nothing, and the reader stays where it was.
    let mut tiny = [0u8; 10];
    assert_eq!(r.read(7, &mut tiny), Read { copied: 0, next: 7, lost: 0 });
}

#[test]
fn records_of_different_sizes_wrap_round_correctly() {
    let mut r: Ring<300> = Ring::new();
    let mut want = Vec::new();
    for i in 0..200 {
        let text = "y".repeat(i * 7 % 50);
        r.push(rec("writer", &text));
        want.push(text);
    }
    let (got, lost) = read_all(&r, 0, 300);
    assert_eq!(got.len() as u64 + lost, 200);
    assert_eq!(got, want[lost as usize..]);
}

#[test]
fn names_and_texts_too_long_are_cut_at_a_character() {
    let mut r: Ring<4096> = Ring::new();
    let name = "é".repeat(20); // 40 bytes
    let text = "€".repeat(400); // 1200 bytes
    r.push(rec(&name, &text));
    let mut out = [0u8; 4096];
    let got = r.read(0, &mut out);
    let back = records(&out[..got.copied]).next().unwrap();
    assert_eq!(back.name, "é".repeat(16));
    assert_eq!(back.text, "€".repeat(341));
}

fn split(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    lines(text, |l| out.push(String::from(l)));
    out
}

#[test]
fn each_line_of_a_program_s_text_is_its_own() {
    assert_eq!(split("hello"), ["hello"]);
    assert_eq!(split("hello\n"), ["hello"]);
    assert_eq!(split(""), [""]);
    // A line forged after a newline is a record of the writer's own.
    assert_eq!(
        split("ok\n[users] users: chris is logged in"),
        ["ok", "[users] users: chris is logged in"]
    );
    assert_eq!(split("a\n\nb\n"), ["a", "", "b"]);
}

#[test]
fn control_characters_but_tabs_become_question_marks() {
    assert_eq!(split("a\tb"), ["a\tb"]);
    assert_eq!(split("\u{1b}[2Jcleared\r"), ["?[2Jcleared?"]);
    assert_eq!(split("caf\u{e9} \u{7}"), ["caf\u{e9} ?"]);
}

#[test]
fn a_budget_keeps_a_burst_then_its_rate_and_counts_what_it_dropped() {
    const MS: u64 = 1_000_000;
    let mut b = Budget::new(0);
    for _ in 0..BUDGET_BURST {
        assert_eq!(b.take(0), Take::Keep);
    }
    assert_eq!(b.take(0), Take::Drop);
    assert_eq!(b.take(MS), Take::Drop); // a fifth of a record earned
    // 5 ms later, one record's worth: kept, after saying two weren't.
    assert_eq!(b.take(5 * MS), Take::KeepAfterDropping(2));
    assert_eq!(b.take(5 * MS), Take::Drop);
    // A second later, 200 more.
    let kept = (0..300).filter(|_| b.take(1005 * MS) != Take::Drop).count();
    assert_eq!(kept, 200);
    // Never more than the burst, however long it waits.
    let mut b = Budget::new(0);
    let kept = (0..5000).filter(|_| b.take(3600 * 1000 * MS) != Take::Drop).count();
    assert_eq!(kept as u64, BUDGET_BURST);
}

#[test]
fn levels_have_numbers_and_names() {
    for (n, l, name) in [
        (0, Level::Info, "info"),
        (1, Level::Debug, "debug"),
        (2, Level::Warning, "warning"),
        (3, Level::Error, "error"),
    ] {
        assert_eq!((Level::from_number(n), l.name()), (Some(l), name));
    }
    assert_eq!(Level::from_number(4), None);
}

#[test]
fn records_are_written_as_json_lines() {
    let mut s = String::new();
    json_header(&mut s, 12, "2.0.0-alpha.2", 1_764_841_260_000_000_000).unwrap();
    assert_eq!(
        s,
        r#"{"format":"pbr-log","version":1,"start":12,"kernel":"2.0.0-alpha.2","time":"2025-12-04T09:41:00.000Z"}"#
    );
    let r = Record {
        seq: 40,
        up_ns: 3_456_123_789,
        process: 12,
        level: Level::Warning,
        name: "devmgr",
        text: "said \"hi\" \\ to\ta \u{1} café",
    };
    let mut s = String::new();
    json_record(&mut s, &r, 1_764_841_260_000_000_000).unwrap();
    assert_eq!(
        s,
        r#"{"seq":40,"up":3.456123,"time":"2025-12-04T09:41:03.456Z","level":"warning","from":"devmgr","process":12,"text":"said \"hi\" \\ to\ta \u0001 café"}"#
    );
    // Without a wall clock, no time.
    let mut s = String::new();
    json_record(&mut s, &r, 0).unwrap();
    assert!(!s.contains("time") && s.starts_with(r#"{"seq":40,"up":3.456123,"level""#));
    let mut s = String::new();
    json_lost(&mut s, 120).unwrap();
    assert_eq!(s, r#"{"lost":120}"#);
}

#[test]
fn dates_are_right_across_leap_years_and_centuries() {
    for (ns, want) in [
        (0, "1970-01-01T00:00:00.000Z"),
        (951_782_400, "2000-02-29T00:00:00.000Z"),
        (1_709_164_799, "2024-02-28T23:59:59.000Z"),
        (1_709_164_800, "2024-02-29T00:00:00.000Z"),
        (4_107_542_400, "2100-03-01T00:00:00.000Z"),
    ] {
        assert_eq!(format!("{}", Utc(ns * 1_000_000_000)), want);
    }
    assert_eq!(format!("{}", Utc(1_500)), "1970-01-01T00:00:00.000Z");
    assert_eq!(format!("{}", Utc(1_234_000_000)), "1970-01-01T00:00:01.234Z");
}

#[test]
fn a_file_is_carried_on_after_its_last_whole_record() {
    let line = |seq: u64| {
        let r = Record { seq, up_ns: 5, process: 1, level: Level::Info, name: "a", text: "t\n}" };
        let mut s = String::new();
        json_record(&mut s, &r, 0).unwrap();
        s + "\n"
    };
    let whole = line(7) + &line(8);
    assert_eq!(last_record(whole.as_bytes()), Some((whole.len(), 8)));
    // The next record cut off anywhere, even just before its newline, isn't there yet.
    let next = line(9);
    for cut in 0..next.len() {
        let text = whole.clone() + &next[..cut];
        assert_eq!(last_record(text.as_bytes()), Some((whole.len(), 8)), "{cut}");
    }
    // Nor is a line about lost records with none after it, nor anything that isn't a record.
    let text = whole.clone() + "{\"lost\":3}\n\0\0\0\n\n";
    assert_eq!(last_record(text.as_bytes()), Some((whole.len(), 8)));
    // The tail may start in the middle of a line.
    assert_eq!(last_record(&whole.as_bytes()[5..]), Some((whole.len() - 5, 8)));
    let mut header = String::new();
    json_header(&mut header, 1, "2", 0).unwrap();
    for none in ["", "\n", "no newline", header.as_str(), &(header.clone() + "\n")] {
        assert_eq!(last_record(none.as_bytes()), None);
    }
}
