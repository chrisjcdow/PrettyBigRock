// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The retransmission timer (RFC 6298): how long to wait for an acknowledgement before sending
//! again. It follows the measured round trip: a smoothed average and how much it varies, the
//! timeout being the average plus four times the variation, never under a second (the RFC's
//! floor, which keeps a burst of fast samples from making us resend too eagerly) nor over a
//! minute. Each timeout doubles it ("backing off") until a new measurement comes.

use crate::time::Duration;

/// The timeout before anything has been measured.
pub const INITIAL: Duration = Duration::secs(1);
/// The floor (RFC 6298, section 2.4).
pub const MIN: Duration = Duration::secs(1);
/// The ceiling (RFC 6298, section 2.5, allows a minute).
pub const MAX: Duration = Duration::secs(60);

/// A connection's round-trip estimate.
#[derive(Clone, Copy, Debug)]
pub struct Rtt {
    srtt: Option<Duration>,
    rttvar: Duration,
    rto: Duration,
}

impl Default for Rtt {
    fn default() -> Rtt {
        Rtt { srtt: None, rttvar: Duration::ZERO, rto: INITIAL }
    }
}

impl Rtt {
    /// The current timeout.
    pub fn rto(&self) -> Duration {
        self.rto
    }

    /// The smoothed round trip, once measured.
    pub fn srtt(&self) -> Option<Duration> {
        self.srtt
    }

    /// Takes in a measured round trip `r` (RFC 6298, section 2.2 and 2.3).
    pub fn sample(&mut self, r: Duration) {
        let r = r.0;
        match self.srtt {
            None => {
                self.srtt = Some(Duration(r));
                self.rttvar = Duration(r / 2);
            }
            Some(s) => {
                let diff = s.0.abs_diff(r);
                self.rttvar = Duration((3 * self.rttvar.0 + diff) / 4);
                self.srtt = Some(Duration((7 * s.0 + r) / 8));
            }
        }
        let s = self.srtt.map_or(0, |d| d.0);
        // A clock granularity of a millisecond.
        let rto = s + (4 * self.rttvar.0).max(1_000_000);
        self.rto = Duration(rto.clamp(MIN.0, MAX.0));
    }

    /// The timer ran out: wait twice as long next time (section 5.5).
    pub fn back_off(&mut self) {
        self.rto = self.rto.doubled(MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_samples_with_the_floor_and_backs_off_to_the_ceiling() {
        let mut r = Rtt::default();
        assert_eq!(r.rto(), INITIAL);
        r.sample(Duration::ms(100));
        // 100 ms + 4 * 50 ms = 300 ms, raised to the floor.
        assert_eq!(r.rto(), MIN);
        r.sample(Duration::ms(800));
        // srtt = 187.5 ms, rttvar = (3 * 50 + 700) / 4 = 212.5 ms: 1037.5 ms.
        assert_eq!(r.rto(), Duration(1_037_500_000));
        for _ in 0..10 {
            r.back_off();
        }
        assert_eq!(r.rto(), MAX);
    }
}
