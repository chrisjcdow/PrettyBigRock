// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

//! Compiles every interface file in `interfaces/` into one Rust file in `OUT_DIR`.

use std::path::Path;
use std::{env, fs};

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../interfaces");
    println!("cargo::rerun-if-changed={}", dir.display());
    let mut files: Vec<_> = fs::read_dir(&dir)
        .expect("the interfaces folder")
        .map(|e| e.expect("a folder entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "pbi"))
        .collect();
    files.sort();
    let mut out = pbr_interface_compiler::rust::header();
    let mut modules = Vec::new();
    for f in &files {
        println!("cargo::rerun-if-changed={}", f.display());
        let name = f.file_name().expect("a file name").to_string_lossy().into_owned();
        let src = fs::read_to_string(f).expect("an interface file");
        match pbr_interface_compiler::compile(&src, &name) {
            Ok(code) => {
                out.push('\n');
                out.push_str(&code);
                let iface = pbr_interface_compiler::load(&src).expect("compiled just now");
                modules.push(iface.module_name());
            }
            Err(d) => panic!("interfaces/{name}:{d}"),
        }
    }
    // One list of every interface's fuzzing tables, so the fuzzer needs no list of its own
    // (docs/design/0043-m8-tests-stages-and-release.md, section 1).
    out.push_str(
        "\n/// Every interface's decoders and struct round trips, by interface name: for the\n\
         /// fuzzers, which must reach all of them.\n\
         #[allow(clippy::type_complexity, reason = \"a table of tables\")]\n\
         pub const ALL: &[(&str, &[(&str, ::granite::interface::FuzzDecode)], &[(&str, ::granite::interface::FuzzRoundTrip)])] = &[\n",
    );
    for m in &modules {
        out.push_str(&format!("    ({m}::NAME, {m}::DECODERS, {m}::ROUND_TRIPS),\n"));
    }
    out.push_str("];\n");
    let dest = Path::new(&env::var("OUT_DIR").expect("OUT_DIR")).join("interfaces.rs");
    fs::write(dest, out).expect("writing the generated code");
}
