// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! `cargo xtask fuzz`: runs every fuzzer in `fuzz/` for a while
//! (docs/design/0043-m8-tests-stages-and-release.md, section 1).
//!
//! A fuzzer feeds one parser millions of made-up inputs, steered by which code each input
//! reached, and stops at the first crash, hang or failed check, saving the input that did it
//! in `fuzz/artifacts/NAME/`. That input then becomes an ordinary test before the bug is
//! fixed. The fuzzers are a workspace of their own, built with the pinned nightly in
//! `fuzz/rust-toolchain.toml` and `cargo fuzz` (installed with
//! `cargo install cargo-fuzz --locked`), and nothing from them goes into PrettyBigRock.
//!
//! - `PBR_FUZZ_SECONDS` (30): how long each fuzzer runs; CI runs 30 seconds on every push and
//!   an hour each night.
//! - `PBR_FUZZ_ONLY`: only the fuzzer of exactly this name, or else those whose name contains it.

use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::{Result, parse_channel, status};

/// The longest an input may take before it counts as a hang, in seconds.
const HANG_SECONDS: u32 = 10;
/// The longest input the fuzzers make up, in bytes: enough for any header and table here.
const MAX_INPUT: u32 = 65536;
/// The memory one fuzzer may use, in megabytes, before it counts as a failure.
const MEMORY_MB: u32 = 4096;

pub fn run(root: &Path) -> Result {
    let dir = root.join("fuzz");
    let channel = fs::read_to_string(dir.join("rust-toolchain.toml"))
        .ok()
        .and_then(|t| parse_channel(&t))
        .ok_or("fuzz/rust-toolchain.toml has no `channel`")?;
    let seconds: u32 = match env::var("PBR_FUZZ_SECONDS") {
        Ok(s) => s.parse().map_err(|_| format!("PBR_FUZZ_SECONDS={s} isn't a number"))?,
        Err(_) => 30,
    };
    let only = env::var("PBR_FUZZ_ONLY").unwrap_or_default();
    let manifest = fs::read_to_string(dir.join("Cargo.toml")).map_err(|e| e.to_string())?;
    let all = target_names(&manifest);
    // A name given exactly picks that fuzzer alone (CI's nightly runs one per job);
    // otherwise every fuzzer whose name contains it.
    let targets: Vec<String> = if all.contains(&only) {
        vec![only.clone()]
    } else {
        all.into_iter().filter(|t| t.contains(&only)).collect()
    };
    if targets.is_empty() {
        return Err(format!("no fuzzer's name contains `{only}`"));
    }

    // The fuzzers' own nightly, with lints as strict as the rest of the project's.
    status(nightly(&dir, &channel).args(["clippy", "--bins", "--", "-D", "warnings"]))?;
    status(nightly(&dir, &channel).args(["fuzz", "build", "-O"])).map_err(|e| {
        format!("{e}\n(is `cargo fuzz` installed? `cargo install cargo-fuzz --locked`)")
    })?;

    let mut failed = Vec::new();
    for t in &targets {
        println!("fuzz: {t} for {seconds} s");
        // The first folder named is where new interesting inputs are kept (outside git); the
        // committed seeds, small examples of real files, are read but never written.
        let corpus = dir.join("corpus").join(t);
        fs::create_dir_all(&corpus).map_err(|e| e.to_string())?;
        let mut cmd = nightly(&dir, &channel);
        cmd.args(["fuzz", "run", "-O", t]).arg(&corpus);
        let seeds = dir.join("seeds").join(t);
        if seeds.is_dir() {
            cmd.arg(&seeds);
        }
        cmd.arg("--").args([
            format!("-max_total_time={seconds}"),
            format!("-timeout={HANG_SECONDS}"),
            format!("-max_len={MAX_INPUT}"),
            format!("-rss_limit_mb={MEMORY_MB}"),
            "-print_final_stats=1".to_string(),
        ]);
        if status(&mut cmd).is_err() {
            failed.push(t.clone());
        }
    }
    if failed.is_empty() {
        println!("fuzz: all {} fuzzers ran {seconds} s without a failure", targets.len());
        Ok(())
    } else {
        Err(format!(
            "fuzzers failed: {}; the inputs that did it are in fuzz/artifacts/",
            failed.join(", ")
        ))
    }
}

/// A `cargo` for the fuzz workspace, using its nightly. Cargo started `xtask` with the main
/// toolchain and says so in the environment (`RUSTUP_TOOLCHAIN`, `CARGO`, `RUSTC`), which a
/// cargo started from here would otherwise follow, so those are taken out.
fn nightly(dir: &Path, channel: &str) -> Command {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(dir).arg(format!("+{channel}"));
    for v in ["RUSTUP_TOOLCHAIN", "CARGO", "RUSTC", "RUSTDOC", "RUSTFLAGS", "CARGO_TARGET_DIR"] {
        cmd.env_remove(v);
    }
    cmd
}

/// The names of the fuzzers, from the `[[bin]]` sections of `fuzz/Cargo.toml`.
fn target_names(manifest: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_bin = false;
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            in_bin = line == "[[bin]]";
        } else if in_bin
            && let Some(v) = line.strip_prefix("name")
            && let Some(v) = v.trim_start().strip_prefix('=')
        {
            names.push(v.trim().trim_matches('"').to_string());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::target_names;

    #[test]
    fn names_come_from_bin_sections_only() {
        let toml = "[package]\nname = \"pbr-fuzz\"\n\n[[bin]]\nname = \"archive\"\npath = \"a.rs\"\n\n\
                    [profile.release]\ndebug = 1\n\n[[bin]]\nname   =  \"usb\"\n";
        assert_eq!(target_names(toml), ["archive", "usb"]);
    }
}
