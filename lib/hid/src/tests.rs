// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Host tests: recorded and hand-written report descriptors, with the reports they must
//! decode, the limits, and random corruption.

use super::*;

/// QEMU's mouse (`usb-mouse`), as QEMU 10.2's device answers `GET_DESCRIPTOR` (recorded by
/// the test class driver on 29 November 2026): five buttons, then X, Y and the wheel as signed
/// bytes.
const QEMU_MOUSE: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x05,
    0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x03, 0x81, 0x01,
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x03,
    0x81, 0x06, 0xC0, 0xC0,
];

/// QEMU's tablet (`usb-tablet`), recorded the same way: five buttons, 16-bit absolute X and Y
/// (0 to 0x7FFF), and a wheel.
const QEMU_TABLET: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x05,
    0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x03, 0x81, 0x01,
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0xFF, 0x7F, 0x35, 0x00, 0x46, 0xFF, 0x7F,
    0x75, 0x10, 0x95, 0x02, 0x81, 0x02, 0x05, 0x01, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7F, 0x35, 0x00,
    0x45, 0x00, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, 0xC0, 0xC0,
];

/// QEMU's keyboard (`usb-kbd`), recorded the same way: modifiers, a reserved byte, five LEDs
/// (an Output, ignored here), and six key codes whose logical maximum is the 1-byte 0xFF (255
/// read as unsigned).
const QEMU_KEYBOARD: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x75, 0x01, 0x95, 0x08, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7,
    0x15, 0x00, 0x25, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x05, 0x75, 0x01,
    0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x01, 0x95, 0x06,
    0x75, 0x08, 0x15, 0x00, 0x25, 0xFF, 0x05, 0x07, 0x19, 0x00, 0x29, 0xFF, 0x81, 0x00, 0xC0,
];

/// A boot keyboard as real ones describe it (logical maximum 101).
const BOOT_KEYBOARD: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x05, 0x75, 0x01,
    0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x01, 0x95, 0x06,
    0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xC0,
];

/// A mouse with a wheel, five buttons and horizontal scrolling (consumer AC Pan, usage 0x238).
const WHEEL_MOUSE: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x05,
    0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x03, 0x81, 0x01,
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x03,
    0x81, 0x06, 0x05, 0x0C, 0x0A, 0x38, 0x02, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x81,
    0x06, 0xC0, 0xC0,
];

/// A wireless receiver: a keyboard (report ID 1) and a mouse (report ID 2) on one interface.
const RECEIVER: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00,
    0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x06,
    0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xC0, 0x05,
    0x01, 0x09, 0x02, 0xA1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29,
    0x05, 0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x03, 0x81,
    0x01, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x02, 0x81,
    0x06, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, 0xC0, 0xC0,
];

/// An NKRO keyboard: the modifiers, then one bit for each usage 0x00 to 0x67.
const NKRO: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x05, 0x07, 0x19, 0x00, 0x29, 0x67, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x68, 0x81, 0x02, 0xC0,
];

/// A game pad: eight buttons and two axes. Declined.
const GAME_PAD: &[u8] = &[
    0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, 0x05, 0x09, 0x19, 0x01, 0x29, 0x08, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0xFF,
    0x00, 0x75, 0x08, 0x95, 0x02, 0x81, 0x02, 0xC0,
];

fn samples() -> Vec<&'static [u8]> {
    vec![
        QEMU_MOUSE,
        QEMU_TABLET,
        QEMU_KEYBOARD,
        BOOT_KEYBOARD,
        WHEEL_MOUSE,
        RECEIVER,
        NKRO,
        GAME_PAD,
    ]
}

fn decoder(bytes: &[u8]) -> Decoder {
    Decoder::new(parse(bytes).expect("parses"))
}

fn key(usage: u16, pressed: bool) -> Event {
    Event::Key { usage, pressed }
}

fn button(number: u8, pressed: bool) -> Event {
    Event::Button { number, pressed }
}

#[test]
fn sizes_of_the_qemu_descriptors() {
    assert_eq!((QEMU_MOUSE.len(), QEMU_TABLET.len(), QEMU_KEYBOARD.len()), (52, 74, 63));
}

#[test]
fn qemu_keyboard_presses_and_releases() {
    let d = parse(QEMU_KEYBOARD).unwrap();
    assert_eq!(kind(&d), Some(Kind::Keyboard));
    assert_eq!(d.applications, [(1, 6)]);
    assert_eq!(d.reports.len(), 1);
    assert_eq!(d.reports[0].bits, 64);
    let mut dec = Decoder::new(d);
    // Left shift (0xE1) and A (4).
    assert_eq!(dec.report(&[0x02, 0, 4, 0, 0, 0, 0, 0]), [key(4, true), key(0xE1, true)]);
    // Holding them gives nothing new; B joins.
    assert_eq!(dec.report(&[0x02, 0, 4, 5, 0, 0, 0, 0]), [key(5, true)]);
    assert_eq!(
        dec.report(&[0, 0, 0, 0, 0, 0, 0, 0]),
        [key(4, false), key(5, false), key(0xE1, false)]
    );
}

#[test]
fn qemu_mouse_buttons_moves_and_wheel() {
    let d = parse(QEMU_MOUSE).unwrap();
    assert_eq!(kind(&d), Some(Kind::Mouse));
    assert_eq!(d.applications, [(1, 2)]);
    let mut dec = Decoder::new(d);
    assert_eq!(dec.report(&[0x01, 0, 0, 0]), [button(1, true)]);
    assert_eq!(
        dec.report(&[0x05, 5, 0xFB, 0xFF]),
        [button(3, true), Event::Move { x: 5, y: -5 }, Event::Wheel(-1)]
    );
    assert_eq!(dec.report(&[0x00, 0, 0, 1]), [button(1, false), button(3, false), Event::Wheel(1)]);
    // The fourth and fifth buttons (back and forward).
    assert_eq!(dec.report(&[0x18, 0, 0, 0]), [button(4, true), button(5, true)]);
    assert_eq!(dec.report(&[0x00, 0, 0, 0]), [button(4, false), button(5, false)]);
    // -128 is below the logical minimum of -127 and is ignored; so is a short report.
    assert_eq!(dec.report(&[0, 0x80, 0, 0]), []);
    assert_eq!(dec.report(&[1, 1, 1]), []);
}

#[test]
fn qemu_tablet_scales_to_the_full_range() {
    let d = parse(QEMU_TABLET).unwrap();
    assert_eq!(kind(&d), Some(Kind::Tablet));
    let mut dec = Decoder::new(d);
    let pos = |x: u16, y: u16| Event::Position { x, y };
    assert_eq!(dec.report(&[0, 0, 0, 0, 0, 0]), [pos(0, 0)]);
    assert_eq!(dec.report(&[0, 0xFF, 0x7F, 0xFF, 0x7F, 0]), [pos(65535, 65535)]);
    assert_eq!(dec.report(&[0, 0x00, 0x40, 0x00, 0x40, 0]), [pos(32768, 32768)]);
    assert_eq!(dec.report(&[0, 0xFF, 0x7F, 0, 0, 0]), [pos(65535, 0)]);
    // A click and the wheel at the same place: the position isn't posted again.
    assert_eq!(dec.report(&[1, 0xFF, 0x7F, 0, 0, 1]), [button(1, true), Event::Wheel(1)]);
    assert_eq!(dec.report(&[0, 0xFF, 0x7F, 0, 0, 0]), [button(1, false)]);
    // Out of range (above 0x7FFF): that axis is ignored, the other still counts.
    assert_eq!(dec.report(&[1, 0x00, 0x80, 0x00, 0x40, 0]), [button(1, true), pos(65535, 32768)]);
    // After `release_all`, the next position is posted even if it is the same.
    assert_eq!(dec.release_all(), [button(1, false)]);
    assert_eq!(dec.report(&[0, 0xFF, 0x7F, 0x00, 0x40, 0]), [pos(65535, 32768)]);
}

#[test]
fn boot_keyboard_descriptor() {
    let d = parse(BOOT_KEYBOARD).unwrap();
    assert_eq!(kind(&d), Some(Kind::Keyboard));
    let mut dec = Decoder::new(d);
    assert_eq!(dec.report(&[0, 0, 0x04, 0, 0, 0, 0, 0]), [key(4, true)]);
    // A code beyond the logical maximum (0x65) is skipped.
    assert_eq!(dec.report(&[0, 0, 0x04, 0x70, 0, 0, 0, 0]), []);
    assert_eq!(dec.report(&[0, 0, 0, 0, 0, 0, 0, 0]), [key(4, false)]);
}

#[test]
fn mouse_with_wheel_five_buttons_and_pan() {
    let d = parse(WHEEL_MOUSE).unwrap();
    assert_eq!(kind(&d), Some(Kind::Mouse));
    let mut dec = Decoder::new(d);
    assert_eq!(
        dec.report(&[0x10, 1, 2, 0xFE, 3]),
        [button(5, true), Event::Move { x: 1, y: 2 }, Event::Wheel(-2), Event::HWheel(3)]
    );
    assert_eq!(dec.report(&[0, 0, 0, 0, 0]), [button(5, false)]);
}

#[test]
fn receiver_with_report_ids() {
    let d = parse(RECEIVER).unwrap();
    assert_eq!(kind(&d), Some(Kind::KeyboardAndMouse));
    assert_eq!(d.applications, [(1, 6), (1, 2)]);
    assert!(d.uses_report_ids());
    assert_eq!(d.max_report_len(), 9);
    let mut dec = Decoder::new(d);
    assert_eq!(dec.report(&[1, 0x01, 0, 0x1D, 0, 0, 0, 0, 0]), [key(0x1D, true), key(0xE0, true)]);
    // A mouse report doesn't release the keys.
    assert_eq!(dec.report(&[2, 0x01, 4, 0xFC, 0]), [button(1, true), Event::Move { x: 4, y: -4 }]);
    assert_eq!(dec.release_all(), [key(0x1D, false), key(0xE0, false), button(1, false)]);
    // Unknown IDs, empty reports and short ones are ignored.
    assert_eq!(dec.report(&[9, 1, 2, 3, 4, 5, 6, 7, 8]), []);
    assert_eq!(dec.report(&[]), []);
    assert_eq!(dec.report(&[1, 0, 0]), []);
}

#[test]
fn nkro_bitmap() {
    let d = parse(NKRO).unwrap();
    assert_eq!(kind(&d), Some(Kind::Keyboard));
    let mut dec = Decoder::new(d);
    let mut r = [0u8; 14];
    r[0] = 0x80; // right GUI
    r[1] |= 1 << 4; // usage 4 (bit 4 of the bitmap)
    r[1 + 0x67 / 8] |= 1 << (0x67 % 8);
    assert_eq!(dec.report(&r), [key(4, true), key(0x67, true), key(0xE7, true)]);
    assert_eq!(dec.report(&[0; 14]), [key(4, false), key(0x67, false), key(0xE7, false)]);
    // Bit 0 to 3 are not keys.
    r = [0; 14];
    r[1] = 0x0F;
    assert_eq!(dec.report(&r), []);
}

#[test]
fn game_pad_is_declined() {
    let d = parse(GAME_PAD).unwrap();
    assert_eq!(kind(&d), None);
    // Its 1-byte maximum of 0xFF was read as 255.
    assert_eq!(d.reports[0].fields[1].logical_max, 255);
    assert_eq!(kind(&Descriptor::default()), None);
}

#[test]
fn boot_layouts() {
    let mut k = Decoder::new(Descriptor::boot_keyboard());
    assert_eq!(kind(&Descriptor::boot_keyboard()), Some(Kind::Keyboard));
    assert_eq!(
        k.report(&[0x22, 0, 0x04, 0x05, 0, 0, 0, 0]),
        [key(4, true), key(5, true), key(0xE1, true), key(0xE5, true)]
    );
    assert_eq!(k.report(&[0; 8]).len(), 4);
    let mut m = Decoder::new(Descriptor::boot_mouse());
    assert_eq!(kind(&Descriptor::boot_mouse()), Some(Kind::Mouse));
    assert_eq!(
        m.report(&[3, 0xF0, 0x10]),
        [button(1, true), button(2, true), Event::Move { x: -16, y: 16 }]
    );
    // A fourth byte (a wheel the boot protocol doesn't have) is ignored.
    assert_eq!(m.report(&[0, 0, 0, 7]), [button(1, false), button(2, false)]);
}

#[test]
fn rollover_reports_change_nothing() {
    for desc in [QEMU_KEYBOARD, BOOT_KEYBOARD] {
        let mut dec = decoder(desc);
        assert_eq!(dec.report(&[0, 0, 4, 0, 0, 0, 0, 0]), [key(4, true)]);
        assert_eq!(dec.report(&[0, 0, 1, 1, 1, 1, 1, 1]), []);
        assert_eq!(dec.report(&[0, 0, 2, 2, 2, 2, 2, 2]), []);
        assert_eq!(dec.report(&[0, 0, 3, 3, 3, 3, 3, 3]), []);
        // Still down; one error code among real keys is just skipped.
        assert_eq!(dec.report(&[0, 0, 4, 1, 0, 0, 0, 0]), []);
        assert_eq!(dec.report(&[0; 8]), [key(4, false)]);
    }
}

#[test]
fn release_all_releases_exactly_what_is_down() {
    let mut dec = decoder(QEMU_KEYBOARD);
    assert_eq!(dec.release_all(), []);
    dec.report(&[0x01, 0, 0x28, 0x04, 0, 0, 0, 0]);
    assert_eq!(dec.release_all(), [key(4, false), key(0x28, false), key(0xE0, false)]);
    assert_eq!(dec.release_all(), []);
    // After it, a report with the same keys presses them again.
    assert_eq!(dec.report(&[0, 0, 4, 0, 0, 0, 0, 0]), [key(4, true)]);
    let mut m = decoder(QEMU_MOUSE);
    m.report(&[0x06, 0, 0, 0]);
    assert_eq!(m.release_all(), [button(2, false), button(3, false)]);
}

#[test]
fn out_of_range_values_are_ignored() {
    // A mouse whose X is -10..10 in bytes: 11 is ignored, Y still counts.
    let d = [
        0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x09, 0x30, 0x15, 0xF6, 0x25, 0x0A, 0x75, 0x08, 0x95,
        0x01, 0x81, 0x06, 0x09, 0x31, 0x15, 0x81, 0x25, 0x7F, 0x81, 0x06, 0xC0,
    ];
    let mut dec = decoder(&d);
    assert_eq!(dec.report(&[11, 3]), [Event::Move { x: 0, y: 3 }]);
    assert_eq!(dec.report(&[0xF6, 0]), [Event::Move { x: -10, y: 0 }]);
    assert_eq!(dec.report(&[0xF5, 0]), []);
}

fn items(n: usize, item: &[u8]) -> Vec<u8> {
    item.iter().copied().cycle().take(item.len() * n).collect()
}

/// A mouse-ish header: usage page, usage, then however many collections `inner` makes.
fn with_fields(setup: &[u8], n: usize) -> Vec<u8> {
    let mut v = setup.to_vec();
    v.extend(items(n, &[0x81, 0x02]));
    v
}

#[test]
fn every_limit_is_its_own_error() {
    let open = [0xA1, 0x00];
    let close = [0xC0];
    let nest = |n: usize| {
        let mut v = items(n, &open);
        v.extend(items(n, &close));
        v
    };
    assert!(parse(&nest(16)).is_ok());
    assert_eq!(parse(&nest(17)), Err(ParseError::TooManyCollections));

    let push = |n: usize| items(n, &[0xA4]);
    assert!(parse(&push(8)).is_ok());
    assert_eq!(parse(&push(9)), Err(ParseError::PushTooDeep));
    assert_eq!(parse(&[0xB4]), Err(ParseError::PopWithoutPush));
    assert_eq!(parse(&[0xA4, 0xB4, 0xB4]), Err(ParseError::PopWithoutPush));

    let one_bit = [0x75, 0x01, 0x95, 0x01];
    assert!(parse(&with_fields(&one_bit, 256)).is_ok());
    assert_eq!(parse(&with_fields(&one_bit, 257)), Err(ParseError::TooManyFields));

    assert!(parse(&with_fields(&[0x75, 0x20, 0x95, 0x01], 1)).is_ok());
    assert_eq!(parse(&with_fields(&[0x75, 0x21, 0x95, 0x01], 1)), Err(ParseError::FieldTooWide));
    // The same limit applies to Output and Feature items.
    assert_eq!(parse(&[0x75, 0x21, 0x95, 0x01, 0x91, 0x02]), Err(ParseError::FieldTooWide));

    assert!(parse(&with_fields(&[0x75, 0x08, 0x95, 0x40], 1)).is_ok());
    assert_eq!(parse(&with_fields(&[0x75, 0x08, 0x95, 0x41], 1)), Err(ParseError::ReportTooLong));
    // Two fields that together are too long.
    assert_eq!(parse(&with_fields(&[0x75, 0x08, 0x95, 0x20], 3)), Err(ParseError::ReportTooLong));
    // A huge count (a 4-byte Report Count of 0xFFFFFFFF) cannot overflow.
    assert_eq!(
        parse(&[0x75, 0x20, 0x97, 0xFF, 0xFF, 0xFF, 0xFF, 0x81, 0x02]),
        Err(ParseError::ReportTooLong)
    );

    assert_eq!(parse(&[0x85, 0x00]), Err(ParseError::InvalidReportId));
    assert_eq!(parse(&[0x86, 0x00, 0x01]), Err(ParseError::InvalidReportId));
    assert_eq!(
        parse(&[0x75, 0x08, 0x95, 0x01, 0x81, 0x02, 0x85, 0x01, 0x81, 0x02]),
        Err(ParseError::MixedReportIds)
    );
    assert_eq!(
        parse(&[0x85, 0x01, 0x75, 0x08, 0x95, 0x01, 0x81, 0x02, 0x85, 0x00]),
        Err(ParseError::InvalidReportId)
    );

    assert_eq!(parse(&[0xC0]), Err(ParseError::UnbalancedCollection));
    assert_eq!(parse(&[0xA1, 0x01]), Err(ParseError::UnbalancedCollection));
    assert_eq!(parse(&[0xA1, 0x01, 0xC0, 0xC0]), Err(ParseError::UnbalancedCollection));

    assert_eq!(parse(&[0x05]), Err(ParseError::Truncated));
    assert_eq!(parse(&[0x07, 1, 2]), Err(ParseError::Truncated));
    assert_eq!(parse(&[0xFE, 4, 0x10, 1, 2]), Err(ParseError::Truncated));
    assert_eq!(parse(&[0xFE]), Err(ParseError::Truncated));

    assert!(parse(&items(256, &[0x09, 0x01])).is_ok());
    assert_eq!(parse(&items(257, &[0x09, 0x01])), Err(ParseError::TooManyUsages));
    // Ranges count once, however wide.
    assert!(parse(&items(256, &[0x19, 0x00, 0x2A, 0xFF, 0xFF])).is_ok());

    assert!(parse(&items(2048, &[0x05, 0x01])).is_ok());
    assert_eq!(parse(&items(2049, &[0x05, 0x01])), Err(ParseError::TooLong));
}

#[test]
fn long_items_push_pop_and_locals() {
    // A long item (0xFE, length 2, tag, two bytes) is skipped.
    let mut d = vec![0xFE, 2, 0x10, 0xAA, 0xBB];
    d.extend([0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x81, 0x25, 0x7F]);
    // Push, change the size, pop: the size is back to 8 and the count to 2.
    d.extend([0x75, 0x08, 0x95, 0x02, 0xA4, 0x75, 0x04, 0x95, 0x09, 0xB4, 0x81, 0x06, 0xC0]);
    let parsed = parse(&d).unwrap();
    assert_eq!(kind(&parsed), Some(Kind::Mouse));
    let f = &parsed.reports[0].fields[0];
    assert_eq!((f.size, f.count, f.offset), (8, 2, 0));
    // Locals are cleared by a main item: the second Input has no usages.
    let d = [0x05, 0x01, 0x09, 0x30, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, 0x81, 0x06];
    let parsed = parse(&d).unwrap();
    assert_eq!(parsed.reports[0].fields[0].usages.len(), 1);
    assert!(parsed.reports[0].fields[1].usages.is_empty());
    assert_eq!(parsed.reports[0].fields[1].offset, 8);
    // Output and Feature items do not disturb the Input offsets; constants are padding.
    let d = [0x75, 0x08, 0x95, 0x01, 0x81, 0x01, 0x91, 0x02, 0xB1, 0x02, 0x81, 0x02];
    let parsed = parse(&d).unwrap();
    assert_eq!(parsed.reports[0].fields[1].offset, 8);
    assert_eq!(parsed.reports[0].bits, 16);
    assert!(parsed.reports[0].fields[0].flags.constant);
    assert!(parse(&[]).unwrap().reports.is_empty());
}

#[test]
fn unsigned_maximum_is_reinterpreted() {
    // Logical range 0 to 0xFF in one byte each: read as 0..=255.
    let d = [0x05, 0x01, 0x09, 0x30, 0x15, 0x00, 0x25, 0xFF, 0x75, 0x10, 0x95, 0x01, 0x81, 0x02];
    let f = &parse(&d).unwrap().reports[0].fields[0];
    assert_eq!((f.logical_min, f.logical_max), (0, 255));
    // But -127..127 stays signed.
    let d = [0x05, 0x01, 0x09, 0x30, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06];
    let f = &parse(&d).unwrap().reports[0].fields[0];
    assert_eq!((f.logical_min, f.logical_max), (-127, 127));
}

#[test]
fn four_byte_usages_carry_their_page() {
    // Usage 0x00070004 (A) with a 4-byte item, and a 4-byte Usage Minimum/Maximum pair.
    let d = [0x0B, 0x04, 0x00, 0x07, 0x00, 0x75, 0x01, 0x95, 0x01, 0x81, 0x02];
    let f = &parse(&d).unwrap().reports[0].fields[0];
    assert_eq!(f.usages, [Usage { page: 7, min: 4, max: 4 }]);
    let d = [
        0x1B, 0xE0, 0x00, 0x07, 0x00, 0x2B, 0xE7, 0x00, 0x07, 0x00, 0x75, 0x01, 0x95, 0x08, 0x81,
        0x02,
    ];
    let p = parse(&d).unwrap();
    assert_eq!(p.reports[0].fields[0].usages, [Usage { page: 7, min: 0xE0, max: 0xE7 }]);
    assert_eq!(kind(&p), Some(Kind::Keyboard));
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn corrupted_descriptors_parse_or_fail_cleanly() {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    for sample in samples() {
        for _ in 0..3000 {
            let mut b = sample.to_vec();
            for _ in 0..1 + rng.next() % 4 {
                let i = (rng.next() as usize) % b.len();
                b[i] = rng.next() as u8;
            }
            if rng.next().is_multiple_of(4) {
                let n = (rng.next() as usize) % (b.len() + 1);
                b.truncate(n);
            }
            let Ok(d) = parse(&b) else { continue };
            let _ = kind(&d);
            assert!(d.max_report_len() <= 65);
            let mut dec = Decoder::new(d);
            for _ in 0..8 {
                let len = (rng.next() % 80) as usize;
                let report: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
                let _ = dec.report(&report);
            }
            let _ = dec.release_all();
        }
    }
    // Pure noise too.
    for _ in 0..3000 {
        let len = (rng.next() % 200) as usize;
        let b: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        let _ = parse(&b);
    }
}
