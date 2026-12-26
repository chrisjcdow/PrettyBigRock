// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The part of the image writer (docs/design/0042-releases-people-can-trust.md, section 8) that has
//! nothing to do with any system: what is written to a drive, in which order, and how it is checked.
//! It is a library, apart from the program in `main.rs`, so that the boot tests can write a disk
//! with it and start a machine from that.

pub mod ids;
pub mod write;

/// How much is read and written at a time.
pub const MIB: usize = 1 << 20;
