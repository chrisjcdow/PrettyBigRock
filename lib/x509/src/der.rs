// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! DER, the binary encoding certificates are written in (ITU-T X.690), read strictly.
//!
//! DER writes everything as **tag, length, value**: a byte saying what kind of thing follows
//! (a sequence, an integer, a string…), its length, then its bytes, which for a sequence are
//! more tag-length-values. DER is the *distinguished* subset of the more general BER: each value
//! has exactly one encoding. That matters for security: if two encodings of a certificate were
//! both accepted, a signature over one could be passed off as covering the other. So this reader
//! refuses everything DER doesn't allow (note 0039, section 3): a length that isn't in its
//! shortest form, BER's "indefinite" lengths, tag numbers past 30, an integer with needless
//! leading bytes, a boolean other than 0x00 or 0xFF, anything left over at the end.
//!
//! A [`Reader`] walks over a slice and hands out pieces of it, never copying: what it returns
//! borrows from the certificate's bytes (the `'a` in its type says so, a Rust *lifetime*: the
//! pieces can't outlive the bytes they point into).

/// What can be wrong with DER.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// It ends in the middle of something.
    Truncated,
    /// A length not in DER's form: indefinite, longer than needed, or too large.
    BadLength,
    /// Not the kind of thing expected here.
    UnexpectedTag {
        /// The tag that should have been there.
        expected: u8,
        /// The tag that was.
        found: u8,
    },
    /// Something left over after what should have been the end.
    TrailingData,
    /// A value that isn't valid for its type in DER (an integer with needless leading bytes, a
    /// boolean that isn't 0x00 or 0xFF, a malformed date or OID…).
    BadValue,
    /// A tag number too large for one byte (31 or more), which nothing here uses.
    UnsupportedTag,
}

/// The tags certificates use (X.690, 8.1.2; class and "constructed" bits included).
pub mod tag {
    /// True or false.
    pub const BOOLEAN: u8 = 0x01;
    /// A whole number, two's complement, big-endian.
    pub const INTEGER: u8 = 0x02;
    /// A string of bits (keys, signatures, flags).
    pub const BIT_STRING: u8 = 0x03;
    /// A string of bytes.
    pub const OCTET_STRING: u8 = 0x04;
    /// Nothing (an algorithm's empty parameters).
    pub const NULL: u8 = 0x05;
    /// An object identifier: a name for an algorithm, extension or attribute.
    pub const OID: u8 = 0x06;
    /// Text in UTF-8.
    pub const UTF8_STRING: u8 = 0x0c;
    /// Text in a small ASCII subset.
    pub const PRINTABLE_STRING: u8 = 0x13;
    /// ASCII text (DNS names, e-mail addresses).
    pub const IA5_STRING: u8 = 0x16;
    /// A time with a two-digit year.
    pub const UTC_TIME: u8 = 0x17;
    /// A time with a four-digit year.
    pub const GENERALIZED_TIME: u8 = 0x18;
    /// An ordered group of elements.
    pub const SEQUENCE: u8 = 0x30;
    /// An unordered group of elements (in names).
    pub const SET: u8 = 0x31;
    /// `[n]` with explicit tagging (constructed, context-specific).
    pub const fn explicit(n: u8) -> u8 {
        0xa0 | n
    }
    /// `[n]` with implicit tagging of a primitive value.
    pub const fn implicit(n: u8) -> u8 {
        0x80 | n
    }
}

/// The largest length this reader takes: no certificate comes near it (note 0039 caps them at
/// 16 KiB), and refusing more keeps every offset small.
const MAX_LEN: usize = 1 << 24;

/// Reads DER from a slice, front to back.
#[derive(Clone, Copy, Debug)]
pub struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    /// A reader over `data`.
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data }
    }

    /// Whether everything has been read.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// The next element's tag, without reading it.
    pub fn peek_tag(&self) -> Option<u8> {
        self.data.first().copied()
    }

    /// Fails unless everything has been read.
    pub fn finish(&self) -> Result<(), Error> {
        if self.data.is_empty() { Ok(()) } else { Err(Error::TrailingData) }
    }

    /// The next element: its tag, its value, and the whole element's bytes (tag and length
    /// included, which is what a signature covers).
    pub fn read_any(&mut self) -> Result<(u8, &'a [u8], &'a [u8]), Error> {
        let d = self.data;
        let (&t, rest) = d.split_first().ok_or(Error::Truncated)?;
        if t & 0x1f == 0x1f {
            return Err(Error::UnsupportedTag);
        }
        let (&first, rest) = rest.split_first().ok_or(Error::Truncated)?;
        let (len, rest) = if first < 0x80 {
            (first as usize, rest)
        } else {
            // Long form: the low bits say how many length bytes follow. 0x80 alone is BER's
            // indefinite length, which DER forbids.
            let n = (first & 0x7f) as usize;
            if n == 0 || n > 3 || rest.len() < n {
                return Err(if rest.len() < n { Error::Truncated } else { Error::BadLength });
            }
            let len = rest[..n].iter().fold(0usize, |a, b| a << 8 | *b as usize);
            // The shortest form: no leading zero byte, and the long form only for 128 or more.
            if rest[0] == 0 || len < 0x80 {
                return Err(Error::BadLength);
            }
            (len, &rest[n..])
        };
        if len > MAX_LEN {
            return Err(Error::BadLength);
        }
        if rest.len() < len {
            return Err(Error::Truncated);
        }
        let header = d.len() - rest.len();
        let (value, after) = rest.split_at(len);
        self.data = after;
        Ok((t, value, &d[..header + len]))
    }

    /// The next element, which must have tag `expected`: its value.
    pub fn read(&mut self, expected: u8) -> Result<&'a [u8], Error> {
        let (t, value, _) = self.read_any()?;
        if t != expected {
            return Err(Error::UnexpectedTag { expected, found: t });
        }
        Ok(value)
    }

    /// The next element with tag `expected`, as its whole bytes (tag and length included).
    pub fn read_whole(&mut self, expected: u8) -> Result<&'a [u8], Error> {
        let (t, _, whole) = self.read_any()?;
        if t != expected {
            return Err(Error::UnexpectedTag { expected, found: t });
        }
        Ok(whole)
    }

    /// The next element if it has tag `t`, else nothing read.
    pub fn optional(&mut self, t: u8) -> Result<Option<&'a [u8]>, Error> {
        if self.peek_tag() == Some(t) { self.read(t).map(Some) } else { Ok(None) }
    }

    /// A SEQUENCE, as a reader over its contents.
    pub fn sequence(&mut self) -> Result<Reader<'a>, Error> {
        self.read(tag::SEQUENCE).map(Reader::new)
    }

    /// A BOOLEAN: in DER, only 0x00 and 0xFF.
    pub fn boolean(&mut self) -> Result<bool, Error> {
        match self.read(tag::BOOLEAN)? {
            [0x00] => Ok(false),
            [0xff] => Ok(true),
            _ => Err(Error::BadValue),
        }
    }

    /// A non-negative INTEGER, as its big-endian bytes without the sign byte (so 0 is empty).
    /// Negative integers and needless leading bytes are refused.
    pub fn unsigned(&mut self) -> Result<&'a [u8], Error> {
        let v = self.read(tag::INTEGER)?;
        match v {
            [] => Err(Error::BadValue),
            [b, ..] if b & 0x80 != 0 => Err(Error::BadValue),
            [0, b, ..] if b & 0x80 == 0 => Err(Error::BadValue),
            [0, rest @ ..] => Ok(rest),
            _ => Ok(v),
        }
    }

    /// A small non-negative INTEGER (one that fits in 64 bits).
    pub fn small_unsigned(&mut self) -> Result<u64, Error> {
        let v = self.unsigned()?;
        if v.len() > 8 {
            return Err(Error::BadValue);
        }
        Ok(v.iter().fold(0u64, |a, b| a << 8 | u64::from(*b)))
    }

    /// An OBJECT IDENTIFIER, as its encoded bytes (compared with the constants in `oid`). Its
    /// encoding is checked: not empty, and no sub-identifier with a needless leading 0x80, nor
    /// one cut off.
    pub fn oid(&mut self) -> Result<&'a [u8], Error> {
        let v = self.read(tag::OID)?;
        if v.is_empty() || v[v.len() - 1] & 0x80 != 0 {
            return Err(Error::BadValue);
        }
        let mut start = true;
        for b in v {
            if start && *b == 0x80 {
                return Err(Error::BadValue);
            }
            start = b & 0x80 == 0;
        }
        Ok(v)
    }

    /// A BIT STRING whose length is a whole number of bytes (as keys and signatures are): its
    /// bytes.
    pub fn bit_string_bytes(&mut self) -> Result<&'a [u8], Error> {
        match self.read(tag::BIT_STRING)? {
            [0, rest @ ..] => Ok(rest),
            _ => Err(Error::BadValue),
        }
    }

    /// A BIT STRING of flags (as key usage is): its bytes and how many bits of the last are
    /// unused, which must be zero. (DER also drops trailing zeros, X.690, 11.2.2, but real CAs'
    /// software leaves them, and they can't mean anything else.)
    pub fn bit_string_flags(&mut self) -> Result<(&'a [u8], u8), Error> {
        let v = self.read(tag::BIT_STRING)?;
        let (&unused, bits) = v.split_first().ok_or(Error::BadValue)?;
        if unused > 7 || (bits.is_empty() && unused != 0) {
            return Err(Error::BadValue);
        }
        if let Some(last) = bits.last()
            && last & ((1u8 << unused) - 1) != 0
        {
            return Err(Error::BadValue);
        }
        Ok((bits, unused))
    }

    /// A NULL.
    pub fn null(&mut self) -> Result<(), Error> {
        if self.read(tag::NULL)?.is_empty() { Ok(()) } else { Err(Error::BadValue) }
    }

    /// A time (UTCTime or GeneralizedTime, as RFC 5280, 4.1.2.5 allows them: in UTC, with
    /// seconds, "Z" at the end, no fractions), as seconds since 1970.
    pub fn time(&mut self) -> Result<i64, Error> {
        let (t, v, _) = self.read_any()?;
        let (year, rest) = match (t, v.len()) {
            // YYMMDDHHMMSSZ: years 50 to 99 are 1950 to 1999, 00 to 49 are 2000 to 2049.
            (tag::UTC_TIME, 13) => {
                let yy = digits(&v[..2])?;
                (if yy >= 50 { 1900 + yy } else { 2000 + yy }, &v[2..])
            }
            // YYYYMMDDHHMMSSZ. (RFC 5280 wants this only from 2050 on, but one of Mozilla's roots,
            // Certum Trusted Network CA 2, has it for 2011, and there is no doubt what it means.)
            (tag::GENERALIZED_TIME, 15) => (digits(&v[..4])?, &v[4..]),
            (tag::UTC_TIME | tag::GENERALIZED_TIME, _) => return Err(Error::BadValue),
            (found, _) => return Err(Error::UnexpectedTag { expected: tag::UTC_TIME, found }),
        };
        if rest[10] != b'Z' {
            return Err(Error::BadValue);
        }
        let month = digits(&rest[0..2])?;
        let day = digits(&rest[2..4])?;
        let hour = digits(&rest[4..6])?;
        let minute = digits(&rest[6..8])?;
        let second = digits(&rest[8..10])?;
        if !(1..=12).contains(&month)
            || day < 1
            || day > days_in_month(year, month)
            || hour > 23
            || minute > 59
            || second > 59
        {
            return Err(Error::BadValue);
        }
        let days = days_from_civil(year, month, day);
        Ok(days * 86_400 + i64::from(hour * 3600 + minute * 60 + second))
    }
}

/// A run of ASCII digits as a number.
fn digits(b: &[u8]) -> Result<u32, Error> {
    b.iter().try_fold(0u32, |a, c| {
        if c.is_ascii_digit() { Ok(a * 10 + u32::from(c - b'0')) } else { Err(Error::BadValue) }
    })
}

fn is_leap(y: u32) -> bool {
    (y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400)
}

fn days_in_month(y: u32, m: u32) -> u32 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to the given date (Howard Hinnant's algorithm, for the proleptic
/// Gregorian calendar).
fn days_from_civil(y: u32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(b: &[u8]) -> Reader<'_> {
        Reader::new(b)
    }

    #[test]
    fn lengths_are_read_strictly() {
        // Short and long forms.
        assert_eq!(r(&[0x04, 0x02, 1, 2]).read(tag::OCTET_STRING), Ok(&[1u8, 2][..]));
        let mut long = std::vec![0x04, 0x81, 0x80];
        long.extend([7u8; 128]);
        assert_eq!(r(&long).read(tag::OCTET_STRING).map(<[u8]>::len), Ok(128));
        // The long form for a short length, a leading zero length byte, indefinite: refused.
        assert_eq!(r(&[0x04, 0x81, 0x02, 1, 2]).read(tag::OCTET_STRING), Err(Error::BadLength));
        assert_eq!(r(&[0x04, 0x82, 0x00, 0x80]).read(tag::OCTET_STRING), Err(Error::BadLength));
        assert_eq!(r(&[0x30, 0x80, 0, 0]).read(tag::SEQUENCE), Err(Error::BadLength));
        // Cut short, and a tag number past 30.
        assert_eq!(r(&[0x04, 0x05, 1]).read(tag::OCTET_STRING), Err(Error::Truncated));
        assert_eq!(r(&[0x04]).read(tag::OCTET_STRING), Err(Error::Truncated));
        assert_eq!(r(&[0x1f, 0x81, 0x00]).read_any().map(|_| ()), Err(Error::UnsupportedTag));
        // The wrong tag, and something left over.
        assert_eq!(
            r(&[0x05, 0x00]).read(tag::INTEGER),
            Err(Error::UnexpectedTag { expected: tag::INTEGER, found: tag::NULL })
        );
        let mut two = r(&[0x05, 0x00, 0x05, 0x00]);
        two.null().unwrap();
        assert_eq!(two.finish(), Err(Error::TrailingData));
    }

    #[test]
    fn integers_and_booleans_have_one_encoding() {
        assert_eq!(r(&[0x02, 0x01, 0x05]).small_unsigned(), Ok(5));
        assert_eq!(r(&[0x02, 0x02, 0x00, 0x80]).unsigned(), Ok(&[0x80u8][..]));
        assert_eq!(r(&[0x02, 0x01, 0x00]).unsigned(), Ok(&[][..]));
        // A needless leading zero, a negative number, nothing at all.
        assert_eq!(r(&[0x02, 0x02, 0x00, 0x05]).unsigned(), Err(Error::BadValue));
        assert_eq!(r(&[0x02, 0x01, 0x80]).unsigned(), Err(Error::BadValue));
        assert_eq!(r(&[0x02, 0x00]).unsigned(), Err(Error::BadValue));
        assert_eq!(r(&[0x01, 0x01, 0xff]).boolean(), Ok(true));
        assert_eq!(r(&[0x01, 0x01, 0x01]).boolean(), Err(Error::BadValue));
    }

    #[test]
    fn oids_and_bit_strings() {
        // 1.2.840.113549 (RSA's arc).
        let rsa = [0x06, 0x06, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d];
        assert_eq!(r(&rsa).oid(), Ok(&rsa[2..]));
        assert_eq!(r(&[0x06, 0x02, 0x80, 0x01]).oid(), Err(Error::BadValue), "a padded arc");
        assert_eq!(r(&[0x06, 0x01, 0x86]).oid(), Err(Error::BadValue), "cut off");
        assert_eq!(r(&[0x03, 0x03, 0x00, 1, 2]).bit_string_bytes(), Ok(&[1u8, 2][..]));
        assert_eq!(r(&[0x03, 0x02, 0x01, 0x02]).bit_string_bytes(), Err(Error::BadValue));
        // Key usage's digitalSignature only: 1 bit used of 8, the rest zero.
        assert_eq!(r(&[0x03, 0x02, 0x07, 0x80]).bit_string_flags(), Ok((&[0x80u8][..], 7)));
        assert_eq!(r(&[0x03, 0x02, 0x07, 0x81]).bit_string_flags(), Err(Error::BadValue));
    }

    #[test]
    fn times() {
        let utc = |s: &str| {
            let mut v = std::vec![tag::UTC_TIME, s.len() as u8];
            v.extend(s.as_bytes());
            Reader::new(&v).time()
        };
        let general = |s: &str| {
            let mut v = std::vec![tag::GENERALIZED_TIME, s.len() as u8];
            v.extend(s.as_bytes());
            Reader::new(&v).time()
        };
        assert_eq!(utc("700101000000Z"), Ok(0));
        assert_eq!(utc("491231235959Z"), Ok(2_524_607_999), "49 is 2049");
        assert_eq!(utc("500101000000Z"), Ok(-631_152_000), "50 is 1950");
        assert_eq!(general("20261218060000Z"), Ok(1_797_573_600));
        assert_eq!(general("20240229120000Z"), Ok(1_709_208_000), "a leap day");
        assert_eq!(general("20230229120000Z"), Err(Error::BadValue), "not a leap year");
        assert_eq!(utc("7001010000Z"), Err(Error::BadValue), "no seconds");
        assert_eq!(utc("700101000000+0000"), Err(Error::BadValue));
        assert_eq!(general("20261218060000.5Z"), Err(Error::BadValue), "a fraction");
        assert_eq!(utc("701301000000Z"), Err(Error::BadValue), "month 13");
    }
}
