// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What a report descriptor means once read: reports, fields and usages.
//!
//! A **usage** is a (page, id) pair naming what a value is: page 1 (generic desktop) usage
//! 0x30 is "X", page 7 (keyboard) usage 4 is the A key, page 9 usage 1 is the first button.

use alloc::vec;
use alloc::vec::Vec;

use crate::MAX_REPORT_BYTES;

/// Usage pages used here.
pub(crate) mod page {
    pub const GENERIC_DESKTOP: u16 = 0x01;
    pub const KEYBOARD: u16 = 0x07;
    pub const BUTTON: u16 = 0x09;
    pub const CONSUMER: u16 = 0x0C;
}

/// Generic desktop usages used here.
pub(crate) mod desktop {
    pub const X: u16 = 0x30;
    pub const Y: u16 = 0x31;
    pub const WHEEL: u16 = 0x38;
}

/// Consumer usage "AC Pan": horizontal scrolling.
pub(crate) const AC_PAN: u16 = 0x238;

/// Keyboard-page usages 4 to 0xE7 are real keys; 0 is "no key" and 1 to 3 are error codes.
pub(crate) fn is_key(id: u16) -> bool {
    (0x04..=0xE7).contains(&id)
}

/// A usage page and a run of usage ids on it: a single usage has `min == max`, and a `Usage
/// Minimum`/`Usage Maximum` pair is one value of this type, not expanded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    /// The usage page.
    pub page: u16,
    /// The first usage id.
    pub min: u16,
    /// The last usage id (not less than `min`).
    pub max: u16,
}

impl Usage {
    /// How many usage ids this covers.
    pub fn len(&self) -> u32 {
        u32::from(self.max.saturating_sub(self.min)) + 1
    }

    /// Always false: a usage covers at least one id.
    pub fn is_empty(&self) -> bool {
        false
    }
}

/// The flag bits of an Input item (HID 1.11, section 6.2.2.5), the ones that matter here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    /// Bit 0: constant. The field is padding and is never decoded.
    pub constant: bool,
    /// Bit 1: variable (one value per usage). When false the field is an **array**: each
    /// element is the index of one usage that is active, as a keyboard's six key codes are.
    pub variable: bool,
    /// Bit 2: relative (a change since last time, as a mouse sends) rather than absolute.
    pub relative: bool,
}

/// One Input item: `count` values of `size` bits each, starting `offset` bits into its report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// Bit offset from the start of the report (after the report ID byte, if any).
    pub offset: u32,
    /// Bits per value (1 to 32).
    pub size: u32,
    /// How many values.
    pub count: u32,
    /// Constant, variable and relative flags.
    pub flags: Flags,
    /// The smallest value the field may hold. When negative, values are signed.
    pub logical_min: i64,
    /// The largest value the field may hold.
    pub logical_max: i64,
    /// What the values are, in order.
    pub usages: Vec<Usage>,
}

impl Field {
    /// How many usage ids the field lists in all.
    fn total_usages(&self) -> u64 {
        self.usages.iter().map(|u| u64::from(u.len())).sum()
    }

    /// The `index`th listed usage as `(page, id)`, counting through ranges.
    pub fn usage_at(&self, index: u64) -> Option<(u16, u16)> {
        let mut left = index;
        for u in &self.usages {
            let len = u64::from(u.len());
            if left < len {
                // `left < len <= 65536`, so it fits.
                return Some((u.page, u.min.wrapping_add(left as u16)));
            }
            left -= len;
        }
        None
    }

    /// The usage of the `i`th value of a variable field. When a field has more values than
    /// usages, the last usage covers the rest (HID 1.11, section 6.2.2.8).
    pub fn usage_of_value(&self, i: u32) -> Option<(u16, u16)> {
        let total = self.total_usages();
        let last = total.checked_sub(1)?;
        self.usage_at(u64::from(i).min(last))
    }

    /// Whether any listed usage is on `page` and covers `id`.
    pub fn has_usage(&self, page: u16, id: u16) -> bool {
        self.usages.iter().any(|u| u.page == page && u.min <= id && id <= u.max)
    }
}

/// All the Input fields of one report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The report ID, which the device puts in the first byte of every report; `None` when the
    /// device uses no report IDs.
    pub id: Option<u8>,
    /// The report's length in bits, not counting the ID byte.
    pub bits: u32,
    /// The fields, in the order they appear in the report.
    pub fields: Vec<Field>,
}

/// A parsed report descriptor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Descriptor {
    /// The Input reports. Either one report with no ID, or reports that each have one.
    pub reports: Vec<Report>,
    /// The `(page, usage)` of each top-level application collection, such as keyboard (1, 6)
    /// or mouse (1, 2).
    pub applications: Vec<(u16, u16)>,
}

impl Descriptor {
    /// Whether reports start with a report ID byte.
    pub fn uses_report_ids(&self) -> bool {
        self.reports.first().is_some_and(|r| r.id.is_some())
    }

    /// Every non-constant field of every report.
    fn live_fields(&self) -> impl Iterator<Item = &Field> {
        self.reports.iter().flat_map(|r| r.fields.iter()).filter(|f| !f.flags.constant)
    }

    /// The boot protocol keyboard (HID 1.11, appendix B.1): eight bytes, the modifier keys one
    /// bit each, a reserved byte, then six key codes. The logical range is widened to 0 to
    /// 255 so no key a device sends is dropped.
    pub fn boot_keyboard() -> Descriptor {
        let flags = |constant, variable| Flags { constant, variable, relative: false };
        let field = |offset, size, count, flags, max, usages| Field {
            offset,
            size,
            count,
            flags,
            logical_min: 0,
            logical_max: max,
            usages,
        };
        let key = |min, max| Usage { page: page::KEYBOARD, min, max };
        Descriptor {
            reports: vec![Report {
                id: None,
                bits: 64,
                fields: vec![
                    field(0, 1, 8, flags(false, true), 1, vec![key(0xE0, 0xE7)]),
                    field(8, 8, 1, flags(true, true), 0, Vec::new()),
                    field(16, 8, 6, flags(false, false), 255, vec![key(0, 255)]),
                ],
            }],
            applications: vec![(page::GENERIC_DESKTOP, 6)],
        }
    }

    /// The boot protocol mouse (HID 1.11, appendix B.2): three buttons in the low bits of the
    /// first byte, then X and Y as signed bytes. A device may send more bytes (a wheel); they
    /// are ignored. The movement range is -128 to 127 (the specification says -127).
    pub fn boot_mouse() -> Descriptor {
        let var = Flags { constant: false, variable: true, relative: false };
        let usage = |id| Usage { page: page::GENERIC_DESKTOP, min: id, max: id };
        Descriptor {
            reports: vec![Report {
                id: None,
                bits: 24,
                fields: vec![
                    Field {
                        offset: 0,
                        size: 1,
                        count: 3,
                        flags: var,
                        logical_min: 0,
                        logical_max: 1,
                        usages: vec![Usage { page: page::BUTTON, min: 1, max: 3 }],
                    },
                    Field {
                        offset: 3,
                        size: 5,
                        count: 1,
                        flags: Flags { constant: true, ..var },
                        logical_min: 0,
                        logical_max: 0,
                        usages: Vec::new(),
                    },
                    Field {
                        offset: 8,
                        size: 8,
                        count: 2,
                        flags: Flags { relative: true, ..var },
                        logical_min: -128,
                        logical_max: 127,
                        usages: vec![usage(desktop::X), usage(desktop::Y)],
                    },
                ],
            }],
            applications: vec![(page::GENERIC_DESKTOP, 2)],
        }
    }

    /// The longest report this descriptor can give, in bytes including any ID byte.
    pub fn max_report_len(&self) -> usize {
        let id = usize::from(self.uses_report_ids());
        self.reports
            .iter()
            .map(|r| (r.bits as usize).div_ceil(8).min(MAX_REPORT_BYTES) + id)
            .max()
            .unwrap_or(0)
    }
}

/// What a HID interface is, as `pbr.input`'s `InputKind` (note 0021) will see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Keys.
    Keyboard,
    /// Relative X and Y (and buttons, a wheel).
    Mouse,
    /// Absolute X and Y.
    Tablet,
    /// A keyboard and a mouse on one interface, as some wireless receivers present.
    KeyboardAndMouse,
}

/// Decides what a descriptor describes, or `None` for anything else (a game pad, a UPS).
///
/// A keyboard has an Input field with usages on the keyboard page that are real keys; a mouse
/// has relative X and Y; a tablet absolute X and Y and no relative ones (both inside a Mouse or
/// Pointer application, so a game pad's axes don't count). A keyboard that also
/// has a tablet is reported as a keyboard: note 0030 names no such combination.
pub fn kind(desc: &Descriptor) -> Option<Kind> {
    let mut keyboard = false;
    let (mut rel_x, mut rel_y, mut abs_x, mut abs_y) = (false, false, false, false);
    for f in desc.live_fields() {
        if f.usages.iter().any(|u| u.page == page::KEYBOARD && u.max >= 4 && u.min <= 0xE7) {
            keyboard = true;
        }
        let (x, y) =
            if f.flags.relative { (&mut rel_x, &mut rel_y) } else { (&mut abs_x, &mut abs_y) };
        if f.flags.variable {
            *x |= f.has_usage(page::GENERIC_DESKTOP, desktop::X);
            *y |= f.has_usage(page::GENERIC_DESKTOP, desktop::Y);
        }
    }
    // A game pad has X and Y axes too: only a Pointer or Mouse application is a pointing device.
    let pointer =
        desc.applications.iter().any(|&(p, u)| p == page::GENERIC_DESKTOP && (u == 1 || u == 2));
    let mouse = pointer && rel_x && rel_y;
    let tablet = pointer && abs_x && abs_y && !rel_x && !rel_y;
    match (keyboard, mouse, tablet) {
        (true, true, _) => Some(Kind::KeyboardAndMouse),
        (true, false, _) => Some(Kind::Keyboard),
        (false, true, _) => Some(Kind::Mouse),
        (false, false, true) => Some(Kind::Tablet),
        _ => None,
    }
}
