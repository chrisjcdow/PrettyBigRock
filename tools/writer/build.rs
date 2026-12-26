// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Cargo runs this before it builds the writer. For Windows it puts `writer.manifest` in the
//! program, which tells Windows how to show its window. (Only Microsoft's linker can do that by
//! itself; without it everything works, and looks thirty years old.)

fn main() {
    println!("cargo::rerun-if-changed=writer.manifest");
    let target = |what: &str| std::env::var(format!("CARGO_CFG_TARGET_{what}")).unwrap_or_default();
    if target("OS") == "windows" && target("ENV") == "msvc" {
        let folder = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        println!("cargo::rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo::rustc-link-arg-bins=/MANIFESTINPUT:{folder}\\writer.manifest");
        // Rights are asked for by the program itself, and only for its window.
        println!("cargo::rustc-link-arg-bins=/MANIFESTUAC:NO");
    }
}
