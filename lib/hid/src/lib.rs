// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! HID report descriptors and reports (docs/design/0030-usb-devices-and-disks.md, section 2).
//!
//! **HID** ("human interface device") is how USB keyboards, mice and tablets talk. A device
//! describes the few bytes it sends at each change (a **report**) in a **report descriptor**: a
//! small language of items such as "the next 8 bits are the modifier keys, one bit each".
//! Everything here comes from a device that may be broken or hostile, so every limit is
//! checked and nothing indexes, subtracts or shifts without checking first.
//!
//! - [`parse`] reads a descriptor into a [`Descriptor`]: for each report, its fields;
//! - [`kind`] says what the device is (keyboard, mouse, tablet);
//! - [`Descriptor::boot_keyboard`] and [`Descriptor::boot_mouse`] are the fixed boot layouts,
//!   built in code so they go through the same decoder;
//! - [`Decoder`] turns reports into [`Event`]s.
//!
//! The crate is `no_std` (it runs inside a driver with no operating-system library) but uses
//! `alloc` for its lists.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod decode;
mod model;
mod parse;
#[cfg(test)]
mod tests;

pub use decode::{Decoder, Event};
pub use model::{Descriptor, Field, Flags, Kind, Report, Usage, kind};
pub use parse::{ParseError, parse};

/// The longest report descriptor accepted, in bytes (note 0030, section 2).
pub const MAX_DESCRIPTOR: usize = 4096;
/// Collections may nest this deep.
pub const MAX_COLLECTIONS: usize = 16;
/// `Push` items may nest this deep.
pub const MAX_PUSH: usize = 8;
/// A descriptor may declare this many input fields in all.
pub const MAX_FIELDS: usize = 256;
/// A field's items may each be at most this many bits.
pub const MAX_FIELD_BITS: u32 = 32;
/// A report (not counting its report ID byte) may be this many bytes.
pub const MAX_REPORT_BYTES: usize = 64;
/// A field may list this many usages (ranges count once).
pub const MAX_USAGES: usize = 256;
