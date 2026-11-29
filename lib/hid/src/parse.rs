// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The report descriptor parser (HID 1.11, section 6.2.2).
//!
//! A descriptor is a list of **items**. Each starts with a prefix byte: the low two bits give
//! the size of the data that follows (0, 1, 2, or 4 bytes for the code 3), the next two the
//! type (main, global, local), and the top four the tag saying which item it is. **Global**
//! items set values that stay until changed (usage page, logical range, report size and count,
//! report ID). **Local** items (usages) apply to the next main item only. A **main** item
//! (Input, Collection, ...) uses both and then clears the locals.
//!
//! Rust notes: a function returning `Result<T, E>` gives back `Ok(value)` or `Err(error)`; a
//! trailing `?` returns the error early instead of carrying on, and `ok_or(e)` turns a missing
//! `Option` value into that error. Indexing and arithmetic that could go wrong use `get`,
//! `checked_*` or `saturating_*`, which return a safe answer instead of panicking.

use alloc::vec::Vec;

use crate::model::{Descriptor, Field, Flags, Report, Usage};
use crate::{
    MAX_COLLECTIONS, MAX_DESCRIPTOR, MAX_FIELD_BITS, MAX_FIELDS, MAX_PUSH, MAX_REPORT_BYTES,
    MAX_USAGES,
};

/// Why a report descriptor was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Longer than [`MAX_DESCRIPTOR`] bytes.
    TooLong,
    /// An item runs past the end of the descriptor.
    Truncated,
    /// Collections nest deeper than [`MAX_COLLECTIONS`].
    TooManyCollections,
    /// An End Collection with no Collection open, or a Collection never closed.
    UnbalancedCollection,
    /// `Push` items nest deeper than [`MAX_PUSH`].
    PushTooDeep,
    /// A `Pop` with nothing pushed.
    PopWithoutPush,
    /// More than [`MAX_FIELDS`] Input items.
    TooManyFields,
    /// More than [`MAX_USAGES`] usages for one item.
    TooManyUsages,
    /// A Report Size above [`MAX_FIELD_BITS`] in a main item.
    FieldTooWide,
    /// A report (or one item) longer than [`MAX_REPORT_BYTES`] bytes.
    ReportTooLong,
    /// A Report ID of 0 (which the specification reserves) or above 255.
    InvalidReportId,
    /// Some Input fields have a report ID and some do not.
    MixedReportIds,
}

/// The global items' values, which `Push` saves and `Pop` restores. A logical limit is kept
/// both ways, signed and unsigned, because which is meant depends on the other limit.
#[derive(Clone, Copy, Default)]
struct Globals {
    page: u16,
    min_signed: i64,
    min_unsigned: i64,
    max_signed: i64,
    max_unsigned: i64,
    size: u32,
    count: u32,
    id: Option<u8>,
}

/// The local items since the last main item. A usage's page is `None` until resolved with the
/// page in force at the main item (a 4-byte usage names its own page).
#[derive(Default)]
struct Locals {
    usages: Vec<(Option<u16>, u16, u16)>,
    min: Option<(Option<u16>, u16)>,
}

/// Reads a report descriptor. Only Input items are kept (Output and Feature items are checked
/// against the same limits and then ignored: nothing here sends them).
///
/// Everything is checked as hostile input: see [`ParseError`] for the limits.
pub fn parse(desc: &[u8]) -> Result<Descriptor, ParseError> {
    if desc.len() > MAX_DESCRIPTOR {
        return Err(ParseError::TooLong);
    }
    let mut out = Descriptor::default();
    let mut g = Globals::default();
    let mut pushed: Vec<Globals> = Vec::new();
    let mut local = Locals::default();
    // Each open collection; only the depth matters, plus whether it is top level (for
    // `applications`).
    let mut depth = 0usize;
    let mut fields = 0usize;
    let mut pos = 0usize;
    while pos < desc.len() {
        let prefix = desc[pos];
        if prefix == 0xFE {
            // A long item: a length byte, a tag byte, then the data. Nothing defines one, so
            // it is skipped (but its length must fit).
            let len = usize::from(*desc.get(pos + 1).ok_or(ParseError::Truncated)?);
            pos = pos
                .checked_add(3 + len)
                .filter(|&p| p <= desc.len())
                .ok_or(ParseError::Truncated)?;
            continue;
        }
        let size = match prefix & 3 {
            3 => 4,
            n => usize::from(n),
        };
        let data = desc.get(pos + 1..pos + 1 + size).ok_or(ParseError::Truncated)?;
        pos += 1 + size;
        let raw = data.iter().rev().fold(0u32, |acc, &b| (acc << 8) | u32::from(b));
        // Sign-extend from the item's own size.
        let signed = match size {
            1 => i64::from(raw as u8 as i8),
            2 => i64::from(raw as u16 as i16),
            4 => i64::from(raw as i32),
            _ => 0,
        };
        let tag = prefix >> 4;
        match (prefix >> 2) & 3 {
            // Main items.
            0 => {
                match tag {
                    0x8 => {
                        input(&mut out, &g, &mut local, raw, &mut fields)?;
                    }
                    0x9 | 0xB => check_size(&g)?, // Output, Feature
                    0xA => {
                        if depth >= MAX_COLLECTIONS {
                            return Err(ParseError::TooManyCollections);
                        }
                        // Collection type 1 is Application; at the top level it says what the
                        // device is (a keyboard, a mouse).
                        if depth == 0
                            && raw == 1
                            && let Some(&(p, min, _)) = local.usages.first()
                        {
                            out.applications.push((p.unwrap_or(g.page), min));
                        }
                        depth += 1;
                    }
                    0xC => {
                        depth = depth.checked_sub(1).ok_or(ParseError::UnbalancedCollection)?;
                    }
                    _ => {}
                }
                local = Locals::default();
            }
            // Global items.
            1 => match tag {
                0x0 => g.page = raw as u16,
                0x1 => {
                    g.min_signed = signed;
                    g.min_unsigned = i64::from(raw);
                }
                0x2 => {
                    g.max_signed = signed;
                    g.max_unsigned = i64::from(raw);
                }
                0x7 => g.size = raw,
                0x8 => {
                    if raw == 0 || raw > 255 {
                        return Err(ParseError::InvalidReportId);
                    }
                    g.id = Some(raw as u8);
                }
                0x9 => g.count = raw,
                0xA => {
                    if pushed.len() >= MAX_PUSH {
                        return Err(ParseError::PushTooDeep);
                    }
                    pushed.push(g);
                }
                0xB => g = pushed.pop().ok_or(ParseError::PopWithoutPush)?,
                _ => {} // physical limits, unit and exponent: not needed
            },
            // Local items.
            2 => {
                // A 4-byte usage carries its own page in the top 16 bits.
                let (page, id) = if size == 4 {
                    (Some((raw >> 16) as u16), raw as u16)
                } else {
                    (None, raw as u16)
                };
                match tag {
                    0x0 => {
                        if local.usages.len() >= MAX_USAGES {
                            return Err(ParseError::TooManyUsages);
                        }
                        local.usages.push((page, id, id));
                    }
                    0x1 => local.min = Some((page, id)),
                    0x2 => {
                        if let Some((min_page, min)) = local.min.take() {
                            // An unusable range (backwards) is dropped.
                            if min <= id {
                                if local.usages.len() >= MAX_USAGES {
                                    return Err(ParseError::TooManyUsages);
                                }
                                local.usages.push((min_page.or(page), min, id));
                            }
                        }
                    }
                    _ => {} // designators and strings: not needed
                }
            }
            _ => {} // a reserved item type
        }
    }
    if depth != 0 {
        return Err(ParseError::UnbalancedCollection);
    }
    Ok(out)
}

/// Checks the report size and count of an Output or Feature item against the limits.
fn check_size(g: &Globals) -> Result<(), ParseError> {
    if g.size > MAX_FIELD_BITS {
        return Err(ParseError::FieldTooWide);
    }
    // 32 bits times a 32-bit count fits in 64 bits, so this cannot overflow.
    if u64::from(g.size) * u64::from(g.count) > MAX_REPORT_BYTES as u64 * 8 {
        return Err(ParseError::ReportTooLong);
    }
    Ok(())
}

/// Adds the fields of an Input item to its report.
fn input(
    out: &mut Descriptor,
    g: &Globals,
    local: &mut Locals,
    flags: u32,
    fields: &mut usize,
) -> Result<(), ParseError> {
    check_size(g)?;
    let bits = g.size * g.count; // at most 512, checked above
    if bits == 0 {
        return Ok(());
    }
    if *fields >= MAX_FIELDS {
        return Err(ParseError::TooManyFields);
    }
    if let Some(first) = out.reports.first()
        && first.id.is_some() != g.id.is_some()
    {
        return Err(ParseError::MixedReportIds);
    }
    let index = match out.reports.iter().position(|r| r.id == g.id) {
        Some(i) => i,
        None => {
            out.reports.push(Report { id: g.id, bits: 0, fields: Vec::new() });
            out.reports.len() - 1
        }
    };
    let report = &mut out.reports[index];
    let end = report.bits + bits;
    if end as usize > MAX_REPORT_BYTES * 8 {
        return Err(ParseError::ReportTooLong);
    }
    // A maximum below the minimum means the limits were written as unsigned numbers whose top
    // bit is set (a 1-byte maximum of 0xFF is 255, not -1), so read both that way instead.
    let (logical_min, logical_max) = if g.max_signed < g.min_signed {
        (g.min_unsigned, g.max_unsigned)
    } else {
        (g.min_signed, g.max_signed)
    };
    let usages = local
        .usages
        .iter()
        .map(|&(page, min, max)| Usage { page: page.unwrap_or(g.page), min, max })
        .collect();
    report.fields.push(Field {
        offset: report.bits,
        size: g.size,
        count: g.count,
        flags: Flags {
            constant: flags & 1 != 0,
            variable: flags & 2 != 0,
            relative: flags & 4 != 0,
        },
        logical_min,
        logical_max,
        usages,
    });
    report.bits = end;
    *fields += 1;
    Ok(())
}
