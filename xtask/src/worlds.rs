// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! `cargo xtask worlds`: compiles the catalogue of worlds (`data/worlds/*.txt`) into
//! `lib/worlds/src/table.rs` (docs/design/0044-clocks-for-other-worlds.md, section 1).

use std::fs;
use std::path::Path;

use crate::Result;

/// The catalogue's files, in the order their worlds are listed.
const FILES: [&str; 3] = ["solar-system.txt", "spacecraft.txt", "beyond.txt"];

/// The table's source, and how many worlds it has.
fn compile(root: &Path) -> Result<(String, usize)> {
    let mut worlds = Vec::new();
    for name in FILES {
        let path = root.join("data").join("worlds").join(name);
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        // A mistake in a line is reported with its file's name. What the files say together is
        // checked by `compile` below, whose messages name the world.
        worlds.extend(pbr_worlds_compiler::parse(&text).map_err(|e| format!("{name}, {e}"))?);
    }
    let count = worlds.len();
    let table = pbr_worlds_compiler::compile(&worlds).map_err(|e| format!("data/worlds, {e}"))?;
    Ok((table, count))
}

/// `cargo xtask worlds`.
pub fn run(root: &Path) -> Result {
    let (table, count) = compile(root)?;
    let out = root.join("lib").join("worlds").join("src").join("table.rs");
    let same = fs::read_to_string(&out).is_ok_and(|old| old == table);
    fs::write(&out, &table).map_err(|e| format!("{}: {e}", out.display()))?;
    let news = if same { "nothing changed" } else { "lib/worlds/src/table.rs is new" };
    println!("worlds: {count} worlds; {news}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The checked-in table is what the catalogue compiles to: a change to one without `cargo
    /// xtask worlds` fails here.
    #[test]
    fn the_checked_in_table_is_the_catalogues() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let (table, _) = compile(root).unwrap();
        let there = fs::read_to_string(root.join("lib/worlds/src/table.rs")).unwrap();
        assert!(there == table, "lib/worlds/src/table.rs is out of date: run `cargo xtask worlds`");
    }
}
