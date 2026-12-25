// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Congestion control: how much a connection may have in flight, so that many connections share
//! a path without overwhelming it (RFC 5681). The **congestion window** grows while
//! acknowledgements come back and shrinks when a loss shows the path is full.
//!
//! - **Slow start**: from a few segments (RFC 5681's initial window), the window grows by a
//!   segment for each segment acknowledged, doubling every round trip, until the first loss or
//!   the slow-start threshold.
//! - **CUBIC** (RFC 9438) after that: the window follows a cubic curve in time since the last
//!   loss, flattening out near the size at which that loss happened and probing beyond it
//!   gently. It is what most systems use, as it fills fast, long paths well.
//! - A **Reno-friendly** estimate (RFC 9438, section 4.3) keeps CUBIC from being slower than
//!   standard TCP on short paths: the window is never below what Reno would have.
//! - On a loss the window is cut to 0.7 of itself; on a timeout, to one segment.
//!
//! Everything is in whole numbers (bytes and milliseconds), so it behaves the same everywhere.

use crate::time::{Duration, Time};

/// CUBIC's multiplicative decrease, in tenths: the window becomes 7/10 on a loss.
const BETA_TENTHS: u64 = 7;
/// CUBIC's C, in tenths: 0.4.
const C_TENTHS: u64 = 4;

/// A connection's congestion state.
#[derive(Clone, Debug)]
pub struct Congestion {
    /// The congestion window, in bytes.
    pub cwnd: u64,
    /// The slow-start threshold, in bytes.
    pub ssthresh: u64,
    mss: u64,
    /// The window when the last loss happened.
    w_max: u64,
    /// When the current growth period began, and CUBIC's K for it (ms).
    epoch: Option<(Time, u64)>,
    /// The curve's plateau for this period.
    origin: u64,
    /// The Reno-friendly window.
    w_est: u64,
}

impl Congestion {
    /// The starting state for segments of `mss` bytes (RFC 5681, section 3.1's initial window).
    pub fn new(mss: u32) -> Congestion {
        let mss = u64::from(mss.max(1));
        let cwnd = initial_window(mss);
        Congestion { cwnd, ssthresh: u64::MAX, mss, w_max: 0, epoch: None, origin: 0, w_est: cwnd }
    }

    /// Whether still in slow start.
    pub fn slow_start(&self) -> bool {
        self.cwnd < self.ssthresh
    }

    /// `acked` new bytes were acknowledged at `now`; `srtt` is the smoothed round trip.
    pub fn on_ack(&mut self, acked: u64, now: Time, srtt: Duration) {
        if acked == 0 {
            return;
        }
        if self.slow_start() {
            // At most a segment per acknowledgement (RFC 5681, with RFC 3465's L of one).
            self.cwnd += acked.min(self.mss);
            return;
        }
        let (epoch, k) = match self.epoch {
            Some(e) => e,
            None => {
                // A new growth period: from the current window back up to (and past) w_max.
                let k = if self.cwnd < self.w_max {
                    // K = cbrt((W_max - cwnd) / C) seconds, in segments; here in ms.
                    let segs_x1e9 = (self.w_max - self.cwnd) as u128 * 10 * 1_000_000_000
                        / (u128::from(C_TENTHS) * u128::from(self.mss));
                    self.origin = self.w_max;
                    icbrt(segs_x1e9)
                } else {
                    self.origin = self.cwnd;
                    0
                };
                self.w_est = self.cwnd;
                self.epoch = Some((now, k));
                (now, k)
            }
        };
        // The curve one round trip ahead: W(t) = C (t - K)^3 + origin.
        let t = (now - epoch).as_ms() + srtt.as_ms();
        let dt = t as i128 - k as i128;
        let grow = i128::from(C_TENTHS) * dt * dt * dt * i128::from(self.mss) / 10 / 1_000_000_000;
        let target = (self.origin as i128 + grow).max(0) as u64;
        // RFC 9438, section 4.4: aim no higher than one and a half times the window.
        let target = target.clamp(self.cwnd, self.cwnd + self.cwnd / 2);
        if target > self.cwnd {
            self.cwnd += ((target - self.cwnd) * acked / self.cwnd).max(1);
        }
        // Reno-friendly: alpha = 3 (1 - beta) / (1 + beta) segments a round trip (9/17).
        let (num, den) = (3 * (10 - BETA_TENTHS), 10 + BETA_TENTHS);
        self.w_est += self.mss * acked * num / den / self.cwnd.max(1);
        if self.w_est > self.cwnd {
            self.cwnd = self.w_est;
        }
    }

    /// A loss found by duplicate acknowledgements or SACK, with `flight` bytes outstanding:
    /// the window is cut (RFC 9438, section 4.6, with fast convergence, 4.7).
    ///
    /// It is cut from what was outstanding, not from a window that was never filled: that one
    /// says nothing about what the path carries.
    pub fn on_loss(&mut self, flight: u64) {
        self.epoch = None;
        let used = self.cwnd.min(flight);
        self.w_max = if used < self.w_max { used * (10 + BETA_TENTHS) / 20 } else { used };
        self.ssthresh = (used * BETA_TENTHS / 10).max(2 * self.mss);
        self.cwnd = self.ssthresh;
        self.w_est = self.cwnd;
    }

    /// The retransmission timer ran out: start again from one segment (RFC 5681, section 3.1).
    pub fn on_timeout(&mut self, flight: u64) {
        self.epoch = None;
        self.w_max = self.cwnd;
        self.ssthresh = (flight / 2).max(2 * self.mss);
        self.cwnd = self.mss;
        self.w_est = self.cwnd;
    }

    /// Nothing has been sent for longer than the retransmission timeout: what was learnt of the path
    /// is out of date, and a full window at once would be a burst (RFC 5681, section 4.1).
    pub fn on_idle(&mut self) {
        self.epoch = None;
        self.cwnd = self.cwnd.min(initial_window(self.mss));
        self.w_est = self.cwnd;
    }

    /// The segment size changed (path MTU): keep the window in whole segments' terms.
    pub fn set_mss(&mut self, mss: u32) {
        self.mss = u64::from(mss.max(1));
        self.cwnd = self.cwnd.max(self.mss);
    }
}

fn initial_window(mss: u64) -> u64 {
    if mss > 2190 {
        2 * mss
    } else if mss > 1095 {
        3 * mss
    } else {
        4 * mss
    }
}

/// The integer cube root of `x`, rounded down.
fn icbrt(x: u128) -> u64 {
    if x == 0 {
        return 0;
    }
    let (mut lo, mut hi) = (0u64, 1u64 << 43);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        let m = u128::from(mid);
        if m * m * m <= x {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_roots() {
        assert_eq!(icbrt(0), 0);
        assert_eq!(icbrt(26), 2);
        assert_eq!(icbrt(27), 3);
        assert_eq!(icbrt(1_000_000_000), 1000);
    }

    #[test]
    fn slow_start_doubles_then_a_loss_cuts_to_seven_tenths() {
        let mut c = Congestion::new(1460);
        assert_eq!(c.cwnd, 3 * 1460);
        let t = Time(0);
        let start = c.cwnd;
        c.on_ack(start, t, Duration::ms(10));
        // One segment per acknowledgement: three acks of a segment each grow it by three.
        let mut c = Congestion::new(1460);
        for _ in 0..3 {
            c.on_ack(1460, t, Duration::ms(10));
        }
        assert_eq!(c.cwnd, 6 * 1460);
        c.on_loss(c.cwnd);
        assert_eq!(c.cwnd, 6 * 1460 * 7 / 10);
        assert!(!c.slow_start());
    }

    #[test]
    fn cubic_returns_to_the_old_window_and_grows_past_it() {
        let mut c = Congestion::new(1460);
        c.cwnd = 100 * 1460;
        c.on_loss(c.cwnd);
        assert_eq!(c.cwnd, 70 * 1460);
        // K = cbrt(30 / 0.4) = cbrt(75), about 4.2 seconds. On a 200 ms path the cubic curve
        // leads (on short paths the Reno-friendly window does, as RFC 9438 intends).
        let mut now = Time(0);
        let rtt = Duration::ms(200);
        let mut at_k = 0;
        for step in 0..50u64 {
            // A window's worth acknowledged each round trip.
            let w = c.cwnd;
            c.on_ack(w, now, rtt);
            now = now + rtt;
            if step == 20 {
                at_k = c.cwnd;
            }
        }
        // Near K the window is back about where the loss was; six seconds on, well past it.
        assert!((95 * 1460..=106 * 1460).contains(&at_k), "{}", at_k / 1460);
        assert!(c.cwnd > 115 * 1460, "{}", c.cwnd / 1460);
    }

    #[test]
    fn a_timeout_starts_again_from_one_segment() {
        let mut c = Congestion::new(1000);
        c.cwnd = 40_000;
        c.on_timeout(30_000);
        assert_eq!((c.cwnd, c.ssthresh), (1000, 15_000));
        assert!(c.slow_start());
    }
}
