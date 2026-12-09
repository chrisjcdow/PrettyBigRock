// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! The time zone table: the file format `cargo xtask tzdata` writes (`zones.bin`), and a
//! reader that uses it in place, without copying or allocating (note 0041, sections 1 and 2).
//!
//! # The format
//!
//! Everything is little-endian. A *byte offset* counts from the start of the table. The table
//! is five parts in a row: a header, an index of every name, the names' text (the "pool"), a
//! directory of zones, and the zones' own data.
//!
//! ```text
//! Header (36 bytes)
//!    0  8  magic            the bytes "PBRTZONE"
//!    8  2  version          1
//!   10  2  reserved         0
//!   12  8  release          the tz database release as ASCII, padded with zero bytes: "2026f"
//!   20  4  name_count       names in the index: zones and their old names ("links")
//!   24  4  zone_count       zones
//!   28  4  pool_len         bytes of name text
//!   32  4  total_len        the length of the whole table, which must equal the bytes given
//!
//! Index (name_count entries of 6 bytes, in order of the names' bytes, so a name can be found
//! by binary search; each name appears once)
//!    0  2  name_offset      into the pool
//!    2  2  zone             which zone the name is for (a link names the zone it points to)
//!    4  1  name_len         1 to 40
//!    5  1  reserved         0
//!
//! Pool: the names, one after another, without separators. A name is ASCII letters, digits
//! and "/_-+" ("America/Argentina/Buenos_Aires", "Etc/GMT+5").
//!
//! Directory (zone_count entries of 8 bytes, in order of the zones' own names)
//!    0  4  data_offset      of the zone's data, from the start of the zone data part
//!    4  2  name_offset      of the zone's own name, in the pool
//!    6  1  name_len
//!    7  1  reserved         0
//!
//! Zone data: one record per zone, back to back, each running to the next one's start
//! ```
//!
//! # A zone
//!
//! ```text
//!    0  2  end_year       the explicit changes cover all moments before 00:00 UTC on
//!                         1 January of this year; later moments follow `rule` (below)
//!    2  2  trans_count    the number of changes
//!    4  2  trans_bytes    the bytes they take
//!    6  2  unit           every change is a multiple of this many seconds (1 to 3600)
//!    8  1  type_count     the number of local time types (at least 1)
//!    9  1  rule_len       bytes of rule string (0: none)
//!   10  1  country_len    bytes of country codes (0: not in zone1970.tab)
//!   11  1  comment_len    bytes of comment
//!   12     the types, one after another:
//!            4  offset     seconds east of UTC (signed)
//!            1  flags      bit 7 set for summer time; bits 0 to 6 the length of the abbreviation
//!            n  abbreviation   1 to 14 printable ASCII characters, such as "SAST"
//!          the changes: trans_bytes bytes (below)
//!          the rule string: rule_len bytes, ASCII
//!          the countries: country_len bytes, ISO 3166 codes separated by commas ("AE,OM")
//!          the comment: comment_len bytes, UTF-8
//! ```
//!
//! A **local time type** is what the clocks show for a while: how far from UTC, what the
//! abbreviation is, and whether it counts as summer time ("daylight saving": any amount of
//! time added to the zone's standard time, and Ireland's negative one in winter counts, as in
//! the tz database). Zones have only a few: `SAST` is one, `GMT` and `BST` two. **Type 0 is
//! the type in force at 00:00 UTC on 1 January 1970**, where the table starts; earlier history
//! isn't kept.
//!
//! **The changes** are listed in time order. Each is a *variable-length integer* (LEB128: seven
//! bits at a time, low bits first, the top bit of each byte set when more follow) holding
//! `(steps << tbits) | type`, where `tbits` is the number of bits needed for a type number
//! (0 for one type, 1 for two, 2 for three or four, and so on), `type` is the type that
//! begins at that moment and `steps` is how many `unit`s after the *previous change* it is (or
//! after 1970-01-01T00:00:00Z, for the first). So a typical Western European change is two
//! bytes. Every change is after the start of 1970, before `end_year`, and later than the one
//! before it.
//!
//! **The rule string** is a POSIX `TZ` string (see `posix.rs`) for what happens from
//! `end_year` on: yearly summer time. If it is empty, the zone has none, and the last type
//! goes on for ever (for a zone with no changes at all, type 0). Most zones' explicit changes
//! end with 2037; a zone whose rules name later years (Morocco's, to 2087) has them listed to
//! the last of those.
//!
//! # Reading it safely
//!
//! A table may one day come from somewhere other than the compiler (an update), so
//! [`Table::parse`] checks all of it: every length and offset, the order of the names, every
//! name, abbreviation and rule string, and every change in every zone. After it succeeds the
//! reader's own indexing is safe whatever the bytes were: the code still reads through
//! checked accessors, so a mistake could give a wrong answer but never a panic or a read
//! outside the table.

use crate::posix::{MAX_NAME, Posix};
use core::fmt;

/// The version of the format this reader understands.
pub const VERSION: u16 = 1;

const MAGIC: &[u8; 8] = b"PBRTZONE";
const HEADER_LEN: usize = 36;
const INDEX_ENTRY: usize = 6;
const DIR_ENTRY: usize = 8;
const MAX_NAME_LEN: usize = 40;
/// The latest `end_year` accepted: far beyond any real one, and small enough that no date
/// calculation can overflow.
const MAX_END_YEAR: u16 = 3000;

/// Why a table was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// It is shorter than its header or than the header says.
    Truncated,
    /// It doesn't start with the magic bytes, or is a version this reader doesn't know.
    NotATable,
    /// The header's counts and lengths don't fit together or the table.
    Layout,
    /// A name is malformed, or the names aren't in order.
    Names,
    /// A zone's data is malformed (the number is the zone's).
    Zone(u32),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Truncated => f.write_str("the time zone table is cut short"),
            Error::NotATable => f.write_str("not a time zone table this version can read"),
            Error::Layout => f.write_str("the time zone table's lengths don't fit"),
            Error::Names => f.write_str("the time zone table's names are malformed"),
            Error::Zone(n) => write!(f, "the time zone table's zone {n} is malformed"),
        }
    }
}

fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
    let b = data.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    let b = data.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// A validated time zone table, read in place. It is a few numbers and a reference to the
/// bytes, so it is cheap to copy.
#[derive(Clone, Copy, Debug)]
pub struct Table<'a> {
    names: &'a [u8],
    pool: &'a [u8],
    directory: &'a [u8],
    zone_data: &'a [u8],
    release: &'a str,
    name_count: usize,
    zone_count: usize,
}

impl<'a> Table<'a> {
    /// Reads and fully checks a table. Whatever bytes it is given, it returns an error rather
    /// than panic, and a table it accepts can be used without any further checking.
    pub fn parse(data: &'a [u8]) -> Result<Table<'a>, Error> {
        let table = Table::parse_header(data)?;
        table.check_contents()?;
        Ok(table)
    }

    /// The header and the lengths of the parts, but not what is inside them.
    fn parse_header(data: &'a [u8]) -> Result<Table<'a>, Error> {
        if data.len() < HEADER_LEN {
            return Err(Error::Truncated);
        }
        if &data[..8] != MAGIC || u16_at(data, 8) != Some(VERSION) || u16_at(data, 10) != Some(0) {
            return Err(Error::NotATable);
        }
        let count = |o| u32_at(data, o).map(|v| v as usize).ok_or(Error::Truncated);
        let (name_count, zone_count, pool_len, total) =
            (count(20)?, count(24)?, count(28)?, count(32)?);
        if total != data.len() {
            return Err(Error::Truncated);
        }
        // The names are indexed by 16-bit zone numbers and pool offsets.
        if name_count > 0xFFFF
            || zone_count > 0xFFFF
            || pool_len > 0xFFFF
            || zone_count > name_count
        {
            return Err(Error::Layout);
        }
        let index_len = name_count * INDEX_ENTRY;
        let dir_len = zone_count * DIR_ENTRY;
        let pool_start = HEADER_LEN + index_len;
        let dir_start = pool_start + pool_len;
        let data_start = dir_start + dir_len;
        if data_start > data.len() {
            return Err(Error::Layout);
        }
        let release_bytes = &data[12..20];
        let release_len = release_bytes.iter().position(|&b| b == 0).unwrap_or(8);
        let release = &release_bytes[..release_len];
        if release.is_empty()
            || !release.iter().all(|b| (0x21..0x7F).contains(b))
            || release_bytes[release_len..].iter().any(|&b| b != 0)
        {
            return Err(Error::Layout);
        }
        Ok(Table {
            names: &data[HEADER_LEN..pool_start],
            pool: &data[pool_start..dir_start],
            directory: &data[dir_start..data_start],
            zone_data: &data[data_start..],
            // ASCII was just checked, so this can't fail; the fallback is never used.
            release: core::str::from_utf8(release).unwrap_or(""),
            name_count,
            zone_count,
        })
    }

    /// Everything the header doesn't cover: names in order, every zone.
    fn check_contents(&self) -> Result<(), Error> {
        let mut previous: Option<&[u8]> = None;
        for i in 0..self.name_count {
            let (name, zone) = self.index_entry(i).ok_or(Error::Names)?;
            if !valid_name(name) || zone >= self.zone_count {
                return Err(Error::Names);
            }
            if previous.is_some_and(|p| p >= name) {
                return Err(Error::Names);
            }
            previous = Some(name);
        }
        let mut start = 0usize;
        for z in 0..self.zone_count {
            let bad = || Error::Zone(z as u32);
            let (own_name, begin) = self.directory_entry(z).ok_or_else(bad)?;
            if begin != start || !valid_name(own_name) {
                return Err(bad());
            }
            // The zone's own name is in the index and leads to this zone.
            if self.find(own_name) != Some(z) {
                return Err(bad());
            }
            let end = if z + 1 < self.zone_count {
                self.directory_entry(z + 1).ok_or_else(bad)?.1
            } else {
                self.zone_data.len()
            };
            if end <= begin || end > self.zone_data.len() {
                return Err(bad());
            }
            let blob = self.zone_data.get(begin..end).ok_or_else(bad)?;
            let zone = ZoneData::parse(own_name, blob).ok_or_else(bad)?;
            if !zone.check_changes() {
                return Err(bad());
            }
            start = end;
        }
        Ok(())
    }

    /// A table with no names and no zones.
    pub(crate) fn empty() -> Table<'a> {
        Table {
            names: &[],
            pool: &[],
            directory: &[],
            zone_data: &[],
            release: "",
            name_count: 0,
            zone_count: 0,
        }
    }

    /// The table's parts without checking its contents, for bytes that were checked before.
    pub(crate) fn parse_trusted(data: &'a [u8]) -> Table<'a> {
        Table::parse_header(data).unwrap_or_else(|_| Table::empty())
    }

    /// The tz database release this table was made from, such as `2026f`.
    pub fn release(&self) -> &'a str {
        self.release
    }

    /// How many zones there are.
    pub fn zone_count(&self) -> usize {
        self.zone_count
    }

    /// How many names there are, counting each zone's old names too.
    pub fn name_count(&self) -> usize {
        self.name_count
    }

    fn pool_text(&self, offset: usize, len: usize) -> Option<&'a [u8]> {
        self.pool.get(offset..offset.checked_add(len)?)
    }

    /// The `i`th index entry: a name and its zone number.
    fn index_entry(&self, i: usize) -> Option<(&'a [u8], usize)> {
        let e = self.names.get(i * INDEX_ENTRY..(i + 1) * INDEX_ENTRY)?;
        let offset = usize::from(u16::from_le_bytes([e[0], e[1]]));
        let zone = usize::from(u16::from_le_bytes([e[2], e[3]]));
        if e[5] != 0 {
            return None;
        }
        Some((self.pool_text(offset, usize::from(e[4]))?, zone))
    }

    /// The `z`th directory entry: the zone's own name and where its data starts.
    fn directory_entry(&self, z: usize) -> Option<(&'a [u8], usize)> {
        let e = self.directory.get(z * DIR_ENTRY..(z + 1) * DIR_ENTRY)?;
        let start = u32::from_le_bytes([e[0], e[1], e[2], e[3]]) as usize;
        let offset = usize::from(u16::from_le_bytes([e[4], e[5]]));
        if e[7] != 0 {
            return None;
        }
        Some((self.pool_text(offset, usize::from(e[6]))?, start))
    }

    /// The zone number a name leads to (binary search of the sorted index).
    fn find(&self, name: &[u8]) -> Option<usize> {
        let (mut low, mut high) = (0usize, self.name_count);
        while low < high {
            let mid = low + (high - low) / 2;
            let (candidate, zone) = self.index_entry(mid)?;
            match candidate.cmp(name) {
                core::cmp::Ordering::Equal => return Some(zone),
                core::cmp::Ordering::Less => low = mid + 1,
                core::cmp::Ordering::Greater => high = mid,
            }
        }
        None
    }

    fn zone_by_number(&self, z: usize) -> Option<ZoneData<'a>> {
        let (name, begin) = self.directory_entry(z)?;
        let end = if z + 1 < self.zone_count {
            self.directory_entry(z + 1)?.1
        } else {
            self.zone_data.len()
        };
        ZoneData::parse(name, self.zone_data.get(begin..end)?)
    }

    /// A zone by name, or by one of its old names (a link): `Asia/Calcutta` gives the zone
    /// named `Asia/Kolkata`. Names are matched exactly, byte for byte.
    pub fn lookup(&self, name: &str) -> Option<ZoneData<'a>> {
        self.zone_by_number(self.find(name.as_bytes())?)
    }

    /// Every name in the table, in order: the zones' own and their old names.
    pub fn names(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        let table = *self;
        (0..self.name_count)
            .filter_map(move |i| table.index_entry(i))
            .filter_map(|(name, _)| core::str::from_utf8(name).ok())
    }

    /// The zones that `zone1970.tab` lists, in order of name: the ones to choose from.
    pub fn zones(&self) -> impl Iterator<Item = ZoneInfo<'a>> + use<'a> {
        let table = *self;
        (0..self.zone_count).filter_map(move |z| {
            let zone = table.zone_by_number(z)?;
            (!zone.countries.is_empty()).then_some(ZoneInfo {
                name: zone.name,
                countries: zone.countries,
                comment: zone.comment,
            })
        })
    }
}

/// A name in the table: 1 to 40 ASCII letters, digits and `/_-+`.
fn valid_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name.iter().all(|b| b.is_ascii_alphanumeric() || b"/_-+".contains(b))
}

/// What the zone list shows about a zone: its name, the countries it is used in, and the
/// table's comment (which says which part of the country, if there is more than one zone).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZoneInfo<'a> {
    /// The zone's name, such as `Africa/Johannesburg`.
    pub name: &'a str,
    /// ISO 3166 country codes separated by commas: `ZA,LS,SZ`.
    pub countries: &'a str,
    /// The tz database's comment, such as `Crozet` (empty if it has none).
    pub comment: &'a str,
}

/// One local time type: what the clocks show for a while.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TypeInfo<'a> {
    pub offset: i32,
    pub abbreviation: &'a str,
    pub summer: bool,
}

/// One zone, read from a table. It borrows the table's bytes.
#[derive(Clone, Copy, Debug)]
pub struct ZoneData<'a> {
    name: &'a str,
    end_year: u16,
    unit: u16,
    type_count: usize,
    transition_count: usize,
    types: &'a [u8],
    transitions: &'a [u8],
    rule: &'a str,
    countries: &'a str,
    comment: &'a str,
}

/// The bits a type number takes in a change.
fn type_bits(type_count: usize) -> u32 {
    usize::BITS - type_count.saturating_sub(1).leading_zeros()
}

impl<'a> ZoneData<'a> {
    /// Reads the zone's header, types and strings, checking them. (The changes are checked
    /// by `check_changes`.)
    fn parse(name: &'a [u8], blob: &'a [u8]) -> Option<ZoneData<'a>> {
        let name = core::str::from_utf8(name).ok()?;
        let end_year = u16_at(blob, 0)?;
        let transition_count = usize::from(u16_at(blob, 2)?);
        let transition_bytes = usize::from(u16_at(blob, 4)?);
        let unit = u16_at(blob, 6)?;
        let type_count = usize::from(*blob.get(8)?);
        let rule_len = usize::from(*blob.get(9)?);
        let country_len = usize::from(*blob.get(10)?);
        let comment_len = usize::from(*blob.get(11)?);
        if !(1971..=MAX_END_YEAR).contains(&end_year)
            || !(1..=3600).contains(&unit)
            || type_count == 0
            || (transition_count == 0) != (transition_bytes == 0)
            || transition_bytes < transition_count
        {
            return None;
        }
        let mut pos = 12usize;
        for _ in 0..type_count {
            let offset = i32::from_le_bytes(blob.get(pos..pos + 4)?.try_into().ok()?);
            let flags = *blob.get(pos + 4)?;
            let len = usize::from(flags & 0x7F);
            let abbreviation = blob.get(pos + 5..pos + 5 + len)?;
            if offset.unsigned_abs() > 86_400
                || !(1..=MAX_NAME).contains(&len)
                || !abbreviation.iter().all(|b| (0x21..0x7F).contains(b))
            {
                return None;
            }
            pos += 5 + len;
        }
        let types = blob.get(12..pos)?;
        let transitions = blob.get(pos..pos.checked_add(transition_bytes)?)?;
        pos += transition_bytes;
        let rule = blob.get(pos..pos + rule_len)?;
        pos += rule_len;
        let countries = blob.get(pos..pos + country_len)?;
        pos += country_len;
        let comment = blob.get(pos..pos + comment_len)?;
        pos += comment_len;
        if pos != blob.len() {
            return None;
        }
        let rule = core::str::from_utf8(rule).ok().filter(|r| r.is_ascii())?;
        // A rule string must be one with summer time; none at all is the empty string.
        if !rule.is_empty() && Posix::parse(rule).is_none() {
            return None;
        }
        if !valid_countries(countries) {
            return None;
        }
        let comment =
            core::str::from_utf8(comment).ok().filter(|c| !c.chars().any(char::is_control))?;
        Some(ZoneData {
            name,
            end_year,
            unit,
            type_count,
            transition_count,
            types,
            transitions,
            rule,
            countries: core::str::from_utf8(countries).ok()?,
            comment,
        })
    }

    /// Checks the changes: the right number, in range and in order, naming types that exist.
    fn check_changes(&self) -> bool {
        let mut count = 0usize;
        let mut last = 0i64;
        let mut iter = self.changes();
        for (time, _) in &mut iter {
            if time <= last || time >= self.end() {
                return false;
            }
            last = time;
            count += 1;
        }
        count == self.transition_count && iter.finished_cleanly()
    }

    /// The zone's own name (for a link's target, the name of the zone it points to).
    pub fn name(&self) -> &'a str {
        self.name
    }

    /// The POSIX rule string for the years after the explicit changes end; empty if the
    /// zone has none (see the format notes above).
    pub fn rule_string(&self) -> &'a str {
        self.rule
    }

    /// The countries and comment from `zone1970.tab`, empty for a zone it doesn't list.
    pub fn info(&self) -> ZoneInfo<'a> {
        ZoneInfo { name: self.name, countries: self.countries, comment: self.comment }
    }

    /// The moment the explicit changes end and the rule string takes over: 1 January of
    /// `end_year`, 00:00 UTC.
    fn end(&self) -> i64 {
        crate::civil::days_from_civil(i64::from(self.end_year), 1, 1) * 86_400
    }

    /// The `n`th local time type, if there is one.
    fn nth_type(&self, n: usize) -> Option<TypeInfo<'a>> {
        let mut pos = 0usize;
        for i in 0..self.type_count {
            let bytes = self.types.get(pos..pos + 5)?;
            let len = usize::from(bytes[4] & 0x7F);
            if i == n {
                return Some(TypeInfo {
                    offset: i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                    abbreviation: core::str::from_utf8(self.types.get(pos + 5..pos + 5 + len)?)
                        .ok()?,
                    summer: bytes[4] & 0x80 != 0,
                });
            }
            pos += 5 + len;
        }
        None
    }

    /// The `n`th local time type; type 0 if there isn't one (which can't happen in a table
    /// that was checked).
    fn type_info(&self, n: usize) -> TypeInfo<'a> {
        self.nth_type(n).or_else(|| self.nth_type(0)).unwrap_or(TypeInfo {
            offset: 0,
            abbreviation: "",
            summer: false,
        })
    }

    fn changes(&self) -> Changes<'a> {
        Changes {
            bytes: self.transitions,
            tbits: type_bits(self.type_count),
            unit: i64::from(self.unit),
            time: 0,
            type_count: self.type_count,
            failed: false,
        }
    }

    /// The local time type in force at `utc` (seconds since 1970), and the moment of the
    /// next change if there is one. For a moment so far from now that the calendar would
    /// overflow, the answer is the nearest one that is computed, with no next change.
    pub(crate) fn raw_at(&self, utc: i64) -> (TypeInfo<'a>, Option<i64>) {
        const FAR: i64 = 1 << 45;
        let clamped = utc.clamp(-FAR, FAR);
        let far = clamped != utc;
        let rule = if self.rule.is_empty() { None } else { Posix::parse(self.rule) };
        if let Some(rule) = rule.filter(|_| clamped >= self.end()) {
            let (state, next) = rule.at(clamped);
            let info =
                TypeInfo { offset: state.offset, abbreviation: state.name, summer: state.summer };
            return (info, next.filter(|_| !far));
        }
        let mut current = 0usize;
        let mut next = None;
        for (time, ty) in self.changes() {
            if time > clamped {
                next = Some(time);
                break;
            }
            current = ty;
        }
        if next.is_none() {
            // Past the last explicit change: the rule's next change, if the zone has a rule.
            if let Some(rule) = rule {
                next = rule.at(clamped.max(self.end() - 1)).1;
            }
        }
        (self.type_info(current), next.filter(|_| !far))
    }
}

/// The changes of one zone, decoded one at a time: the moment and the type that begins.
/// Decoding stops at the first thing wrong.
struct Changes<'a> {
    bytes: &'a [u8],
    tbits: u32,
    unit: i64,
    time: i64,
    type_count: usize,
    failed: bool,
}

impl Changes<'_> {
    /// A variable-length integer, or `None` if the bytes end or it is over-long.
    fn varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for i in 0..10 {
            let (&byte, rest) = self.bytes.split_first()?;
            self.bytes = rest;
            let low = u64::from(byte & 0x7F);
            if i == 9 && low > 1 {
                return None;
            }
            value |= low << (7 * i);
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    /// Whether the iteration ended because the bytes ran out, not because of damage.
    fn finished_cleanly(&self) -> bool {
        !self.failed && self.bytes.is_empty()
    }
}

impl Iterator for Changes<'_> {
    type Item = (i64, usize);

    fn next(&mut self) -> Option<(i64, usize)> {
        if self.failed || self.bytes.is_empty() {
            return None;
        }
        let item = (|| {
            let v = self.varint()?;
            let steps = i64::try_from(v >> self.tbits).ok()?;
            let ty = (v & ((1u64 << self.tbits) - 1)) as usize;
            if ty >= self.type_count {
                return None;
            }
            self.time = self.time.checked_add(steps.checked_mul(self.unit)?)?;
            Some((self.time, ty))
        })();
        self.failed = item.is_none();
        item
    }
}

/// Country codes: two capital letters each, separated by single commas; or nothing.
fn valid_countries(text: &[u8]) -> bool {
    text.is_empty()
        || text.split(|&b| b == b',').all(|c| c.len() == 2 && c.iter().all(u8::is_ascii_uppercase))
}
