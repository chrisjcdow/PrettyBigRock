// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! TCP's sequence numbers: 32-bit counters of bytes that wrap around (RFC 9293, section 3.4),
//! so "before" and "after" mean "within half the number space behind or ahead". Plain `<` on
//! the numbers would be wrong just after a wrap.

use core::fmt;

/// A position in a stream's sequence space.
#[derive(Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Seq(pub u32);

impl Seq {
    /// `n` bytes further on.
    pub fn add(self, n: u32) -> Seq {
        Seq(self.0.wrapping_add(n))
    }

    /// `n` bytes back.
    pub fn sub(self, n: u32) -> Seq {
        Seq(self.0.wrapping_sub(n))
    }

    /// How far on from `earlier` this is (`earlier` must not be after it).
    pub fn since(self, earlier: Seq) -> u32 {
        self.0.wrapping_sub(earlier.0)
    }

    /// Whether this is before `other`.
    pub fn lt(self, other: Seq) -> bool {
        (self.0.wrapping_sub(other.0) as i32) < 0
    }

    /// Whether this is before or at `other`.
    pub fn le(self, other: Seq) -> bool {
        (self.0.wrapping_sub(other.0) as i32) <= 0
    }

    /// Whether this is after `other`.
    pub fn gt(self, other: Seq) -> bool {
        other.lt(self)
    }

    /// Whether this is at or after `other`.
    pub fn ge(self, other: Seq) -> bool {
        other.le(self)
    }

    /// The earlier of the two.
    pub fn min(self, other: Seq) -> Seq {
        if self.lt(other) { self } else { other }
    }

    /// The later of two.
    pub fn max(self, other: Seq) -> Seq {
        if self.lt(other) { other } else { self }
    }

    /// Whether this lies in `[start, end)`.
    pub fn within(self, start: Seq, end: Seq) -> bool {
        start.le(self) && self.lt(end)
    }
}

impl fmt::Debug for Seq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::Seq;

    #[test]
    fn comparisons_survive_the_wrap() {
        let a = Seq(u32::MAX - 10);
        let b = a.add(20);
        assert_eq!(b, Seq(9));
        assert!(a.lt(b) && b.gt(a) && a.le(a) && b.ge(b));
        assert_eq!(b.since(a), 20);
        assert!(Seq(5).within(a, b) && !b.within(a, b));
        assert_eq!(a.max(b), b);
    }
}
