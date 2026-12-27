// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! The few functions on angles that working out a planet's place needs.
//!
//! Rust's `core` library, which is all this crate uses, has no sine or square root: those come
//! with an operating system's own mathematics library, which PrettyBigRock doesn't have. The
//! ones here use only `+ - * /`, which every processor rounds in exactly the same way (the
//! IEEE 754 standard says how), so a clock shows the same on every machine and in every test.
//! They are good to about one part in a million million, far more than a clock needs.
//!
//! Angles are in degrees, as in astronomers' tables.

use core::f64::consts::{FRAC_PI_2, PI};

/// The whole number at or below `x`, for any `x` a clock can come to (up to about 2^62).
pub(crate) fn floor(x: f64) -> f64 {
    // `as` cuts off towards zero, which for a negative number is up instead of down.
    let cut = x as i64 as f64;
    if cut > x { cut - 1.0 } else { cut }
}

/// `x` moved by whole turns into 0 to 360.
pub(crate) fn turn(x: f64) -> f64 {
    let t = x - 360.0 * floor(x / 360.0);
    // Rounding can give exactly 360 for a tiny negative angle.
    if t >= 360.0 { 0.0 } else { t }
}

/// `x` moved by whole turns into -180 to 180.
pub(crate) fn half_turn(x: f64) -> f64 {
    let t = turn(x);
    if t > 180.0 { t - 360.0 } else { t }
}

/// The sine and cosine of an angle in degrees.
pub(crate) fn sin_cos(degrees: f64) -> (f64, f64) {
    // Take out whole quarter turns, leaving an angle of at most 45 degrees either way, for
    // which the series below (Taylor's) need only a few terms.
    let t = turn(degrees);
    let quarter = floor(t / 90.0 + 0.5);
    let r = (t - quarter * 90.0) * (PI / 180.0);
    let q = r * r;
    let (mut s, mut c) = (0.0, 0.0);
    // Horner's rule, from the smallest term: 1 - q/(2*3) * (1 - q/(4*5) * (1 - ...)).
    let mut n = 16.0;
    while n > 0.0 {
        s = 1.0 - q / (n * (n + 1.0)) * if n == 16.0 { 1.0 } else { s };
        c = 1.0 - q / (n * (n - 1.0)) * if n == 16.0 { 1.0 } else { c };
        n -= 2.0;
    }
    let s = s * r;
    match quarter as i64 % 4 {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

/// The square root; 0 for a negative number.
pub(crate) fn sqrt(x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    // Halving the exponent, by halving the number's bits, gives a first guess within a few
    // per cent; each of Newton's steps then doubles the number of right digits.
    let mut y = f64::from_bits((x.to_bits() >> 1) + (0x3FF0_0000_0000_0000 >> 1));
    for _ in 0..5 {
        y = 0.5 * (y + x / y);
    }
    y
}

/// The direction of the point (`x`, `y`) in degrees, -180 to 180, counting from the x axis
/// towards the y axis.
pub(crate) fn direction(y: f64, x: f64) -> f64 {
    let (ax, ay) = (x.abs(), y.abs());
    if ax == 0.0 && ay == 0.0 {
        return 0.0;
    }
    // The angle whose tangent is `t`, for `t` from 0 to 1. Halving the angle twice makes `t`
    // under 0.2, for which the series t - t^3/3 + t^5/5 ... is short.
    let mut t = if ax > ay { ay / ax } else { ax / ay };
    for _ in 0..2 {
        t /= 1.0 + sqrt(1.0 + t * t);
    }
    let q = t * t;
    let mut sum = 0.0;
    let mut n = 19.0;
    while n > 0.0 {
        sum = 1.0 / n - q * sum;
        n -= 2.0;
    }
    let near = 4.0 * t * sum;
    let angle = if ax > ay { near } else { FRAC_PI_2 - near };
    let angle = if x < 0.0 { PI - angle } else { angle };
    (if y < 0.0 { -angle } else { angle }) * (180.0 / PI)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_the_hosts_own_functions() {
        for i in -40_000..40_000 {
            let d = f64::from(i) * 0.37;
            let (s, c) = sin_cos(d);
            let r = d.to_radians();
            assert!((s - r.sin()).abs() < 1e-11 && (c - r.cos()).abs() < 1e-11, "{d}");
            let back = direction(s * 3.0, c * 3.0);
            assert!(half_turn(back - d).abs() < 1e-10, "{d}: {back}");
            let x = d.abs() * 1e3 + 1e-9;
            assert!((sqrt(x) / x.sqrt() - 1.0).abs() < 1e-14, "{x}");
            assert_eq!(floor(d), d.floor());
        }
        assert_eq!((sqrt(0.0), sqrt(-1.0), direction(0.0, 0.0)), (0.0, 0.0, 0.0));
        assert_eq!((turn(-1e-20), turn(360.0), half_turn(270.0)), (0.0, 0.0, -90.0));
    }
}
