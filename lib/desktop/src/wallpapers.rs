// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The wallpapers there are, and which one a user has (docs/design/0040-pictures-screenshots-
//! wallpapers.md, section 6): the photo of Table Mountain from Bloubergstrand, the default
//! from M8, and the drawn "Table Mountain at dusk" from PrettyBigRock 1.3, which every release
//! keeps.
//!
//! The photo is built into the desktop program (`include_bytes!` puts a file's bytes into the
//! program when it is compiled), so it reaches the start-up archive inside the desktop's own
//! file and needs no file of its own.

use crate::photo::Photo;

/// How a wallpaper is made.
#[derive(Clone, Copy)]
pub enum Kind {
    /// A photo, scaled to cover the screen around its focal point.
    Photo(Photo),
    /// Drawn by code: Table Mountain at dusk ([`crate::wallpaper`]).
    Drawn,
}

/// One wallpaper.
#[derive(Clone, Copy)]
pub struct Wallpaper {
    /// Its name in the `wallpaper` setting.
    pub name: &'static str,
    /// What the Wallpaper dialog calls it.
    pub title: &'static str,
    /// Who made it and its licence, which the dialog and About show (CC BY-SA asks for it).
    pub credit: Option<&'static str>,
    /// How it is made.
    pub kind: Kind,
}

/// The photo's name, the default.
pub const PHOTO: &str = "table-mountain-from-bloubergstrand";
/// The drawn wallpaper's name.
pub const DRAWN: &str = "table-mountain-at-dusk";

/// Every wallpaper, the default first.
pub const ALL: [Wallpaper; 2] = [
    Wallpaper {
        name: PHOTO,
        title: "Table Mountain from Bloubergstrand",
        credit: Some("Photo by Christopher Cameron-Dow, CC BY-SA 4.0"),
        kind: Kind::Photo(Photo {
            jpeg: include_bytes!("../../../art/wallpapers/table-mountain-from-bloubergstrand.jpg"),
            // The table's middle (decision 8; Chris may choose another when he sees it).
            focus: (510, 500),
        }),
    },
    Wallpaper { name: DRAWN, title: "Table Mountain at dusk", credit: None, kind: Kind::Drawn },
];

/// The wallpaper the `wallpaper` setting names, or the default for none or a name not known
/// (a setting written by a later version, say).
pub fn named(name: Option<&str>) -> &'static Wallpaper {
    ALL.iter().find(|w| Some(w.name) == name).unwrap_or(&ALL[0])
}
