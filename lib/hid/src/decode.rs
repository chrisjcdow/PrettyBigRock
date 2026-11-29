// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Turning reports into events.
//!
//! A report is a few bytes the device sends each time something changes. The descriptor says
//! where each value sits; the decoder reads them out, compares the keys and buttons with what
//! was down before, and says what changed. A value outside its field's logical range is
//! ignored, as the HID specification requires.
//!
//! Rust notes: `let Some(x) = e else { return ... };` unpacks an `Option` or returns early;
//! a `BTreeSet` is a sorted set, which is what makes the order of events deterministic.

use alloc::collections::BTreeSet;
use alloc::vec::Vec;

use crate::model::{AC_PAN, Descriptor, Field, desktop, is_key, page};

/// Something a device did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A key (a keyboard-page usage, 4 to 0xE7) went down or up.
    Key {
        /// The usage id; `pbr_devices::keys::from_hid` turns it into a key code.
        usage: u16,
        /// Down (`true`) or up.
        pressed: bool,
    },
    /// A button (1 to 32; 1 is left, 2 right, 3 middle) went down or up.
    Button {
        /// The button's number.
        number: u8,
        /// Down (`true`) or up.
        pressed: bool,
    },
    /// The mouse moved: right and down are positive.
    Move {
        /// Movement to the right.
        x: i32,
        /// Movement down.
        y: i32,
    },
    /// The vertical wheel turned.
    Wheel(i32),
    /// The horizontal wheel (AC Pan) turned.
    HWheel(i32),
    /// A tablet's pointer is here, each axis scaled to 0 to 65535.
    Position {
        /// Across.
        x: u16,
        /// Down.
        y: u16,
    },
}

/// Decodes the reports of one interface, remembering which keys and buttons are down.
#[derive(Clone, Debug)]
pub struct Decoder {
    desc: Descriptor,
    keys: BTreeSet<u16>,
    buttons: u32,
    abs_x: Option<u16>,
    abs_y: Option<u16>,
    /// The last position posted: a tablet repeats its position in every report (with each
    /// click), and only a new one is posted, as virtio tablets do.
    posted: Option<(u16, u16)>,
}

/// What one report said, gathered field by field before any event is made.
#[derive(Default)]
struct Gathered {
    keyboard: bool,
    rollover: bool,
    keys: BTreeSet<u16>,
    buttons_present: u32,
    buttons_down: u32,
    dx: i64,
    dy: i64,
    wheel: i64,
    hwheel: i64,
    x: Option<u16>,
    y: Option<u16>,
}

impl Decoder {
    /// A decoder for reports laid out as `desc` says, with nothing down.
    pub fn new(desc: Descriptor) -> Decoder {
        Decoder { desc, keys: BTreeSet::new(), buttons: 0, abs_x: None, abs_y: None, posted: None }
    }

    /// Reads one report (as the device sent it, starting with the report ID byte if the
    /// descriptor uses IDs) and says what changed. A report of an unknown ID, or shorter than
    /// its layout, gives nothing. Events come in a fixed order: key presses, key releases,
    /// button presses, button releases, movement, wheel, horizontal wheel, position.
    pub fn report(&mut self, data: &[u8]) -> Vec<Event> {
        let (report, payload) = if self.desc.uses_report_ids() {
            let Some((&id, rest)) = data.split_first() else { return Vec::new() };
            match self.desc.reports.iter().find(|r| r.id == Some(id)) {
                Some(r) => (r, rest),
                None => return Vec::new(),
            }
        } else {
            match self.desc.reports.first() {
                Some(r) => (r, data),
                None => return Vec::new(),
            }
        };
        if (payload.len() as u64) * 8 < u64::from(report.bits) {
            return Vec::new();
        }
        let mut got = Gathered::default();
        for field in report.fields.iter().filter(|f| !f.flags.constant) {
            gather(field, payload, &mut got);
        }

        let mut events = Vec::new();
        if got.keyboard && !got.rollover {
            let pressed: Vec<u16> = got.keys.difference(&self.keys).copied().collect();
            let released: Vec<u16> = self.keys.difference(&got.keys).copied().collect();
            events.extend(pressed.into_iter().map(|usage| Event::Key { usage, pressed: true }));
            events.extend(released.into_iter().map(|usage| Event::Key { usage, pressed: false }));
            self.keys = got.keys;
        }
        let new = (self.buttons & !got.buttons_present) | got.buttons_down;
        let changed = new ^ self.buttons;
        for pressed in [true, false] {
            for n in 0..32u8 {
                let bit = 1u32 << n;
                if changed & bit != 0 && (new & bit != 0) == pressed {
                    events.push(Event::Button { number: n + 1, pressed });
                }
            }
        }
        self.buttons = new;
        if got.dx != 0 || got.dy != 0 {
            events.push(Event::Move { x: clamp(got.dx), y: clamp(got.dy) });
        }
        if got.wheel != 0 {
            events.push(Event::Wheel(clamp(got.wheel)));
        }
        if got.hwheel != 0 {
            events.push(Event::HWheel(clamp(got.hwheel)));
        }
        // A position is sent when either axis was in this report, both have been seen, and
        // it isn't the one sent last.
        if got.x.is_some() || got.y.is_some() {
            self.abs_x = got.x.or(self.abs_x);
            self.abs_y = got.y.or(self.abs_y);
            if let (Some(x), Some(y)) = (self.abs_x, self.abs_y)
                && self.posted != Some((x, y))
            {
                self.posted = Some((x, y));
                events.push(Event::Position { x, y });
            }
        }
        events
    }

    /// Releases every key and button believed down (for a restart or a lost device), keys
    /// first, each in ascending order.
    pub fn release_all(&mut self) -> Vec<Event> {
        let mut events: Vec<Event> =
            self.keys.iter().map(|&usage| Event::Key { usage, pressed: false }).collect();
        for n in 0..32u8 {
            if self.buttons & (1 << n) != 0 {
                events.push(Event::Button { number: n + 1, pressed: false });
            }
        }
        self.keys.clear();
        self.buttons = 0;
        // The next position is posted whatever it is: whoever reads the events may have lost
        // track of the last.
        self.posted = None;
        events
    }
}

fn clamp(v: i64) -> i32 {
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// The bits `offset..offset + size` of `data` (least significant bit first, as HID packs
/// them), reading zeros past the end. `size` is at most 32.
fn bits(data: &[u8], offset: u32, size: u32) -> u32 {
    let mut v = 0u32;
    for i in 0..size {
        let bit = offset as usize + i as usize;
        let byte = data.get(bit / 8).copied().unwrap_or(0);
        v |= u32::from(byte >> (bit % 8) & 1) << i;
    }
    v
}

/// Scales `v` from the field's logical range to 0..=65535.
fn scale(v: i64, f: &Field) -> Option<u16> {
    let range = f.logical_max.checked_sub(f.logical_min).filter(|&r| r > 0)?;
    let scaled = i128::from(v - f.logical_min) * 65535 / i128::from(range);
    Some(scaled.clamp(0, 65535) as u16)
}

/// Reads one non-constant field of a report into `got`.
fn gather(f: &Field, payload: &[u8], got: &mut Gathered) {
    let keyboard_field = f.usages.iter().any(|u| u.page == page::KEYBOARD);
    if keyboard_field {
        got.keyboard = true;
    }
    let mut array_errors = 0u32;
    for i in 0..f.count {
        let raw = bits(payload, f.offset + i * f.size, f.size);
        let v = if f.logical_min < 0 && f.size < 32 {
            // Sign-extend from the field's size: shift the sign bit to the top and back.
            i64::from((raw << (32 - f.size)) as i32 >> (32 - f.size))
        } else if f.logical_min < 0 {
            i64::from(raw as i32)
        } else {
            i64::from(raw)
        };
        if v < f.logical_min || v > f.logical_max {
            continue; // out of range: nothing from this value
        }
        if !f.flags.variable {
            // An array: the value picks one of the field's usages. Only keyboards use these.
            if (1..=3).contains(&v) {
                array_errors += 1;
            }
            let usage = f.usage_at((v - f.logical_min) as u64);
            if let Some((page::KEYBOARD, id)) = usage
                && is_key(id)
            {
                got.keys.insert(id);
            }
            continue;
        }
        let Some((p, id)) = f.usage_of_value(i) else { continue };
        let on = v != 0;
        match (p, id) {
            (page::KEYBOARD, id) if is_key(id) => {
                if on {
                    got.keys.insert(id);
                }
            }
            (page::BUTTON, n @ 1..=32) => {
                let bit = 1u32 << (n - 1);
                got.buttons_present |= bit;
                if on {
                    got.buttons_down |= bit;
                }
            }
            (page::GENERIC_DESKTOP, desktop::X) if f.flags.relative => {
                got.dx = got.dx.saturating_add(v)
            }
            (page::GENERIC_DESKTOP, desktop::Y) if f.flags.relative => {
                got.dy = got.dy.saturating_add(v)
            }
            (page::GENERIC_DESKTOP, desktop::WHEEL) if f.flags.relative => {
                got.wheel = got.wheel.saturating_add(v);
            }
            (page::CONSUMER, AC_PAN) if f.flags.relative => {
                got.hwheel = got.hwheel.saturating_add(v);
            }
            (page::GENERIC_DESKTOP, desktop::X) => got.x = scale(v, f).or(got.x),
            (page::GENERIC_DESKTOP, desktop::Y) => got.y = scale(v, f).or(got.y),
            _ => {}
        }
    }
    // Every element of an array field was an error code: the keyboard has too many keys down
    // to say which, so this report changes nothing.
    if keyboard_field && !f.flags.variable && f.count > 0 && array_errors == f.count {
        got.rollover = true;
    }
}
