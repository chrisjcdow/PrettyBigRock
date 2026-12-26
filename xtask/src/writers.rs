// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Builds the image writer (`tools/writer`, docs/design/0042-releases-people-can-trust.md, section 8)
//! as people download it: one program for Windows and one for Linux, both on x86-64, and both from
//! one Linux machine, since a release is signed on one.
//!
//! A program for a computer is put together by a **linker** from its own code and pieces that belong
//! to the system it is for. If those came from whatever the machine has installed, two machines
//! would make two different programs, and nobody could check a release. So here everything comes from
//! Rust's own downloads, at the pinned version:
//!
//! - the linker is `rust-lld`, which comes with the toolchain;
//! - for Linux, the target is `musl`, a small C library that comes with it too and goes into the
//!   program, which then runs on any Linux, however old;
//! - for Windows, the pieces are in a package that Rust installs only on Windows itself, so it is
//!   fetched here, and checked against the hash below.

use crate::{Toolchain, cargo, firmware, status};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The package with Windows' pieces: the version of Rust it belongs to, and its SHA-256, which is in
/// the list signed by Rust's own release key.
const PIECES: (&str, &str) =
    ("1.97.0", "5d0bb89c6652df6dd759247c3c5c92d8d681f0fe1d7650bc5db9f31f179844ee");

/// Each program: its name in a release, its target, and what Cargo calls the file.
const WRITERS: [(&str, &str, &str); 2] = [
    ("writer.exe", "x86_64-pc-windows-gnu", "writer.exe"),
    ("writer-linux", "x86_64-unknown-linux-musl", "writer"),
];

/// Builds them, optimised, and gives each with its name.
pub fn build(root: &Path, tc: &Toolchain) -> Result<Vec<(String, Vec<u8>)>, String> {
    // The same program is several linkers, and goes by its name to know which to be.
    let linker = root.join("target/writer-linker/ld.lld");
    let lld = tc.sysroot.join("lib/rustlib/x86_64-unknown-linux-gnu/bin/rust-lld");
    let link = |e: std::io::Error| format!("{}: {e}", linker.display());
    fs::create_dir_all(linker.parent().unwrap_or(root)).map_err(link)?;
    let _ = fs::remove_file(&linker);
    std::os::unix::fs::symlink(&lld, &linker).map_err(link)?;
    let pieces = pieces(root)?;

    let mut out = Vec::new();
    for (name, target, file) in WRITERS {
        if !tc.has_prebuilt(target) {
            return Err(format!("run `rustup target add {target}`"));
        }
        // No symbols, which nobody needs in a download, and which would name folders.
        let mut flags = "-C linker-flavor=ld -C link-self-contained=yes -C strip=symbols \
                         -C debuginfo=0"
            .to_string();
        if target.contains("windows") {
            // (A program for Windows has the time it was linked in it, unless told otherwise.)
            flags += " -C link-arg=--no-insert-timestamp";
        }
        let mut flags = tc.flags(root, &flags);
        if target.contains("windows") {
            // By itself, for its folder may have a space in its name.
            flags += &format!("\x1f-Lnative={}", pieces.display());
        }
        let mut cmd = cargo(root);
        cmd.args(["build", "--release", "--package", "pbr-writer", "--target", target]);
        let variable = target.to_uppercase().replace('-', "_");
        cmd.env(format!("CARGO_TARGET_{variable}_LINKER"), &linker);
        cmd.env(crate::RUSTFLAGS, flags);
        status(&mut cmd)?;
        let built = root.join("target").join(target).join("release").join(file);
        let bytes = fs::read(&built).map_err(|e| format!("{}: {e}", built.display()))?;
        out.push((name.to_string(), bytes));
    }
    Ok(out)
}

/// The folder with Windows' pieces, fetched the first time.
fn pieces(root: &Path) -> Result<PathBuf, String> {
    let (version, sha256) = PIECES;
    if crate::pinned_version(root)? != version {
        return Err(format!(
            "the writer for Windows is linked with pieces of Rust {version}; with another version of \
             Rust, xtask/src/writers.rs needs that one's hash"
        ));
    }
    let name = format!("rust-mingw-{version}-x86_64-pc-windows-gnu");
    let folder = root.join("target/writer-linker").join(&name);
    let inside = "rust-mingw/lib/rustlib/x86_64-pc-windows-gnu/lib/self-contained";
    let pieces = folder.join(inside);
    // It is renamed to its place only when it is whole.
    if pieces.is_dir() {
        return Ok(pieces);
    }
    let bytes = firmware::download(&format!("https://static.rust-lang.org/dist/{name}.tar.xz"))?;
    firmware::has_sha256(&bytes, sha256).map_err(|got| {
        format!("{name}.tar.xz has SHA-256 {got}, not the {sha256} recorded; it wasn't used")
    })?;
    let say = |e: std::io::Error| format!("{}: {e}", folder.display());
    let part = folder.with_extension("part");
    let _ = fs::remove_dir_all(&part);
    fs::create_dir_all(&part).map_err(say)?;
    let archive = part.join("archive.tar.xz");
    fs::write(&archive, &bytes).map_err(say)?;
    // Only the pieces: the package has programs for Windows in it as well.
    let mut tar = Command::new("tar");
    tar.arg("-xJf").arg(&archive).arg("-C").arg(&part);
    tar.args(["--strip-components=1", "--no-same-owner", "--no-same-permissions"]);
    status(tar.arg(format!("{name}/{inside}")))?;
    let _ = fs::remove_file(&archive);
    fs::rename(&part, &folder).map_err(say)?;
    Ok(pieces)
}

/// `cargo xtask writer`: builds them in `build/writer/`.
pub fn run(root: &Path, tc: &Toolchain) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    for (name, bytes) in build(root, tc)? {
        let path = crate::write_out(root, &format!("build/writer/{name}"), &bytes)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}
