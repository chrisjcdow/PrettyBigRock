// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Builds anyone can repeat (docs/design/0042-releases-people-can-trust.md, section 1): the same
//! commit, built anywhere, must give the same bytes. Then nobody has to trust the machine a
//! release was built on: they can build it themselves and compare.
//!
//! What would spoil that is anything the build takes from its surroundings instead of from the
//! source: the time, the folder it runs in, the order a disk lists its files, a random number.
//! This file is where the build gets such things from the source instead, and holds
//! `cargo xtask compare`, which finds the first difference between two builds.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::{env, fs};

/// When the source was last changed, in seconds since 1970: the one time any output may hold.
///
/// It is the last commit's time, or `SOURCE_DATE_EPOCH` if that is set (the name many build
/// tools have agreed on, for source that didn't come with its git history). `lib/tls` builds it
/// in to tell an unset clock from a certificate that isn't valid yet (note 0039, section 3).
/// It is 0 with neither.
pub fn source_time() -> u64 {
    // A `OnceLock` is a value worked out by whoever asks first and then kept: git runs once.
    static TIME: OnceLock<u64> = OnceLock::new();
    *TIME.get_or_init(|| {
        let given = env::var("SOURCE_DATE_EPOCH").ok().and_then(|s| s.trim().parse().ok());
        given.or_else(commit_time).unwrap_or(0)
    })
}

fn commit_time() -> Option<u64> {
    let out = Command::new("git")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        // `log.showSignature` in someone's own settings would add lines of its own.
        .args(["-c", "log.showSignature=false", "log", "-1", "--format=%ct"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Sixteen bytes that look random but come from `parts`: for an ID that must differ between
/// things and be the same each time one of them is built.
pub fn id_from(parts: &[&[u8]]) -> [u8; 16] {
    let mut all = Vec::new();
    for p in parts {
        // Each part's length goes in too, so that ("ab", "c") and ("a", "bc") differ.
        all.extend_from_slice(&(p.len() as u64).to_le_bytes());
        all.extend_from_slice(p);
    }
    let mut id = [0; 16];
    id.copy_from_slice(&pbr_crypto::sha2::Sha256::digest(&all)[..16]);
    id
}

/// Compiler flags that keep the folders this computer builds in out of what is built. Panic
/// messages and debug information name source files; these flags have the compiler write
/// `/pbr/...` for the repository, `/cargo/...` for Cargo's folder and `/rust/...` for the
/// toolchain (whose library is built from source for our programs), wherever they really are.
///
/// They are for `CARGO_ENCODED_RUSTFLAGS`, which separates flags by the byte 0x1F, so a folder
/// with a space in its name works.
pub fn flags(root: &Path, sysroot: &Path, extra: &str) -> String {
    let cargo_home = env::var("CARGO_HOME")
        .or_else(|_| env::var("HOME").map(|h| format!("{h}/.cargo")))
        .unwrap_or_default();
    let mut flags = Vec::new();
    // Where several match a path, the compiler uses the last: the repository, which may itself
    // be somewhere under the others.
    for (from, to) in [
        (cargo_home, "/cargo"),
        (sysroot.display().to_string(), "/rust"),
        (root.display().to_string(), "/pbr"),
    ] {
        // An empty prefix would match every path.
        if !from.is_empty() {
            flags.push(format!("--remap-path-prefix={from}={to}"));
        }
    }
    flags.extend(extra.split_whitespace().map(String::from));
    flags.join("\x1f")
}

/// `cargo xtask compare A B`: compares two files, or every file in two folders, and says where
/// each pair first differs.
pub fn compare(args: &[String]) -> Result<(), String> {
    let [a, b] = args else {
        return Err("compare needs two files, or two folders".into());
    };
    let (a, b) = (Path::new(a), Path::new(b));
    let differences = differences(a, b)?;
    if differences.is_empty() {
        println!("compare: the same");
        Ok(())
    } else {
        Err(format!("not the same:\n  {}", differences.join("\n  ")))
    }
}

/// Where two files, or the files of two folders, differ, in words: nothing if they don't.
pub fn differences(a: &Path, b: &Path) -> Result<Vec<String>, String> {
    if a.is_dir() != b.is_dir() {
        return Err("compare needs two files, or two folders, not one of each".into());
    }
    if !a.is_dir() {
        return Ok(difference(a, b)?.into_iter().collect());
    }
    let (in_a, in_b) = (files_in(a)?, files_in(b)?);
    if in_a.is_empty() && in_b.is_empty() {
        // Two builds that made nothing must not pass for two that agree.
        return Err("both folders are empty".into());
    }
    let mut out = Vec::new();
    for name in in_a.union(&in_b) {
        let shown = name.display();
        if !in_b.contains(name) {
            out.push(format!("{shown}: only in {}", a.display()));
        } else if !in_a.contains(name) {
            out.push(format!("{shown}: only in {}", b.display()));
        } else if let Some(d) = difference(&a.join(name), &b.join(name))? {
            out.push(format!("{shown}: {d}"));
        }
    }
    Ok(out)
}

/// Every file under `dir`, by its path from there, sorted (a `BTreeSet` keeps its order).
fn files_in(dir: &Path) -> Result<BTreeSet<PathBuf>, String> {
    let mut out = BTreeSet::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let fail = |e: std::io::Error| format!("{}: {e}", d.display());
        for entry in fs::read_dir(&d).map_err(fail)? {
            let path = entry.map_err(fail)?.path();
            if path.is_dir() {
                todo.push(path);
            } else if let Ok(name) = path.strip_prefix(dir) {
                out.insert(name.to_path_buf());
            }
        }
    }
    Ok(out)
}

/// Where two files first differ, in words, or `None` if they don't.
fn difference(a: &Path, b: &Path) -> Result<Option<String>, String> {
    let read = |p: &Path| fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
    let (a, b) = (read(a)?, read(b)?);
    if a == b {
        return Ok(None);
    }
    let sizes = if a.len() == b.len() {
        String::new()
    } else {
        format!(", {} bytes against {}", a.len(), b.len())
    };
    let Some(at) = a.iter().zip(&b).position(|(x, y)| x != y) else {
        return Ok(Some(format!("one is the start of the other{sizes}")));
    };
    let count = a.iter().zip(&b).filter(|(x, y)| x != y).count();
    let section = section_at(&a, at).map(|s| format!(" in section {s}")).unwrap_or_default();
    Ok(Some(format!(
        "differs from byte {at:#x}{section} ({count} bytes in all{sizes})\n      {}\n      {}",
        around(&a, at),
        around(&b, at)
    )))
}

/// The bytes around `at`, as text where they are text: a path or a date shows itself.
fn around(bytes: &[u8], at: usize) -> String {
    let part = &bytes[at.saturating_sub(16)..bytes.len().min(at + 48)];
    part.iter().map(|&b| if (0x20..0x7F).contains(&b) { b as char } else { '.' }).collect()
}

/// The name of the section of a 64-bit ELF file that holds byte `at` of the file. An ELF file
/// (a kernel or a program) is a run of named sections: `.text` is code, `.rodata` constants,
/// `.debug_line` which source line each instruction came from.
fn section_at(elf: &[u8], at: usize) -> Option<String> {
    if !elf.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    // Everything is read with `get`, since a file being compared may be damaged.
    let number = |o: usize, n: usize| -> Option<usize> {
        let bytes = elf.get(o..o.checked_add(n)?)?;
        usize::try_from(bytes.iter().rev().fold(0u64, |v, &b| (v << 8) | u64::from(b))).ok()
    };
    let (table, size) = (number(40, 8)?, number(58, 2)?);
    let (count, names) = (number(60, 2)?, number(62, 2)?);
    let header = |i: usize| table.checked_add(i.checked_mul(size)?);
    let names_at = number(header(names)?.checked_add(24)?, 8)?;
    (0..count).find_map(|i| {
        let h = header(i)?;
        const NOBITS: usize = 8; // a section with no bytes in the file, such as `.bss`
        let (kind, start, len) = (number(h + 4, 4)?, number(h + 24, 8)?, number(h + 32, 8)?);
        if kind == NOBITS || at < start || at - start >= len {
            return None;
        }
        let name = elf.get(names_at.checked_add(number(h, 4)?)?..)?;
        let end = name.iter().position(|&b| b == 0)?;
        Some(String::from_utf8_lossy(&name[..end]).into_owned())
    })
}

/// For `cargo xtask check`: `HashMap` and `HashSet` list what they hold in an order that changes
/// from run to run (on purpose, so nobody can choose keys that make them slow), so nothing the
/// build does may use them. `BTreeMap` and `BTreeSet` keep theirs sorted.
pub fn check_no_hash_maps(root: &Path) -> Result<(), String> {
    // Put together here so that this file doesn't find itself.
    let words = [concat!("Hash", "Map"), concat!("Hash", "Set")];
    let mut problems = Vec::new();
    let build_scripts = ["kernel/build.rs", "boot/bios/build.rs", "lib/interfaces/build.rs"];
    let mut files: Vec<PathBuf> = build_scripts.iter().map(|p| root.join(p)).collect();
    for dir in ["xtask/src", "lib/interface-compiler/src"] {
        files.extend(files_in(&root.join(dir))?.iter().map(|f| root.join(dir).join(f)));
    }
    for path in files {
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        for (n, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            if words.iter().any(|w| code.contains(w)) {
                let shown = path.strip_prefix(root).unwrap_or(&path).display();
                problems.push(format!("{shown}:{}: use a BTreeMap or BTreeSet", n + 1));
            }
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the build must do everything in the same order each time (note 0042):\n  {}",
            problems.join("\n  ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = env::temp_dir().join(format!("pbr-repeat-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("a/inner")).unwrap();
        fs::create_dir_all(d.join("b/inner")).unwrap();
        d
    }

    #[test]
    fn ids_come_from_every_part() {
        assert_eq!(id_from(&[b"ab", b"c"]), id_from(&[b"ab", b"c"]));
        assert_ne!(id_from(&[b"ab", b"c"]), id_from(&[b"a", b"bc"]));
        assert_ne!(id_from(&[b"ab"]), id_from(&[b"ab", b""]));
    }

    #[test]
    fn flags_keep_folders_with_spaces_whole() {
        let f = flags(Path::new("/my code/pbr"), Path::new("/rust up"), "-C debuginfo=0");
        let f: Vec<&str> = f.split('\x1f').collect();
        assert!(f.contains(&"--remap-path-prefix=/my code/pbr=/pbr"));
        assert!(f.contains(&"--remap-path-prefix=/rust up=/rust"));
        assert_eq!(f[f.len() - 2..], ["-C", "debuginfo=0"]);
    }

    #[test]
    fn folders_are_compared_whole() {
        let d = folder("folders");
        let (a, b) = (d.join("a"), d.join("b"));
        assert!(differences(&a, &b).is_err(), "nothing isn't the same as nothing");
        for x in [&a, &b] {
            fs::write(x.join("inner/same"), b"same").unwrap();
        }
        assert_eq!(differences(&a, &b).unwrap(), Vec::<String>::new());
        fs::write(a.join("inner/other"), b"built in /home/me").unwrap();
        fs::write(b.join("inner/other"), b"built in /home/you").unwrap();
        fs::write(a.join("extra"), b"").unwrap();
        fs::write(b.join("start"), b"").unwrap();
        let found = differences(&a, &b).unwrap();
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(found[0].starts_with("extra: only in"));
        assert!(found[1].contains("from byte 0xf") && found[1].contains("17 bytes against 18"));
        assert!(found[2].starts_with("start: only in"));
        fs::write(a.join("short"), b"abc").unwrap();
        assert!(differences(&a.join("short"), &a.join("extra")).unwrap()[0].contains("the start"));
        assert!(differences(&a, &a.join("short")).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    /// A small ELF file of three sections: none, the names, and `.text` at byte 200.
    #[test]
    fn a_difference_in_a_program_names_its_section() {
        let mut f = vec![0u8; 500];
        f[..6].copy_from_slice(b"\x7fELF\x02\x01");
        f[40] = 0xE0; // the section headers' place: 224
        f[58] = 64; // the size of each
        f[60] = 3; // how many
        f[62] = 1; // which holds the names
        f[100..113].copy_from_slice(b"\0.text\0names\0");
        for (i, name, start, len) in [(1, 7, 100, 13), (2, 1, 200, 10)] {
            let h = 224 + i * 64;
            f[h] = name;
            f[h + 4] = 1;
            f[h + 24] = start;
            f[h + 32] = len;
        }
        assert_eq!(section_at(&f, 205).as_deref(), Some(".text"));
        assert_eq!(section_at(&f, 210), None);
        assert_eq!(section_at(&f, 100).as_deref(), Some("names"));
        // Damaged in any one byte, it is still read safely.
        for i in 0..f.len() {
            let mut g = f.clone();
            g[i] = 0xFF;
            let _ = section_at(&g, 205);
        }
        for n in 0..f.len() {
            let _ = section_at(&f[..n], 205);
        }
    }

    #[test]
    fn nothing_in_the_build_uses_a_hash_map() {
        check_no_hash_maps(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()).unwrap();
    }
}
