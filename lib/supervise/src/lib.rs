// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! When to restart a program that ended, and when to give up: the policy every supervisor in
//! PrettyBigRock uses (docs/design/0012, section 4, for drivers; docs/design/0018, section 3,
//! for services: the root program, the device manager, the storage service and the users
//! service all use this).
//!
//! | Crash number within 30 seconds | Delay before restarting |
//! |:------------------------------:|-------------------------|
//! | 1 | at once |
//! | 2 | 100 ms |
//! | 3 | 1 s |
//! | 4 | none: give up (a driver's device is disabled; a service is left stopped, and logged) |
//!
//! A program that has run for 30 seconds since it was last started has its count reset.
//!
//! It is plain arithmetic on times the caller passes in, so it is tested on the host.

#![cfg_attr(not(test), no_std)]

/// How long a program must have run for its crashes to be forgotten.
pub const WINDOW_MS: u64 = 30_000;

/// What to do about a crash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Start it again after this many milliseconds.
    Restart {
        /// The wait.
        delay_ms: u64,
    },
    /// Leave it stopped.
    GiveUp,
}

/// One supervised program's crash history.
#[derive(Clone, Copy, Debug, Default)]
pub struct History {
    count: u32,
    started_at: u64,
}

impl History {
    /// A new history.
    pub const fn new() -> History {
        History { count: 0, started_at: 0 }
    }

    /// It was started at `now` (milliseconds on any steady clock).
    pub fn started(&mut self, now: u64) {
        self.started_at = now;
    }

    /// It ended at `now`: what to do about it.
    pub fn crashed(&mut self, now: u64) -> Decision {
        if now.saturating_sub(self.started_at) >= WINDOW_MS {
            self.count = 0;
        }
        self.count = self.count.saturating_add(1);
        match self.count {
            1 => Decision::Restart { delay_ms: 0 },
            2 => Decision::Restart { delay_ms: 100 },
            3 => Decision::Restart { delay_ms: 1000 },
            _ => Decision::GiveUp,
        }
    }

    /// Forgets the crashes (for tests).
    pub fn forgive(&mut self) {
        self.count = 0;
    }
}

/// How long nothing may restart, once the user at the screen can work, for a start to be good.
pub const GOOD_AFTER_MS: u64 = 60_000;

/// Whether this start of the system is a **good** one (docs/design/0042, section 5 and Changes): an
/// update that comes to a good start stays, and one that doesn't is replaced by the system before
/// it at the next start. So this must never say yes to a system that doesn't work; saying no to
/// one that does costs only an update that has to be installed again.
///
/// It is good once the user at the screen has been able to work for [`GOOD_AFTER_MS`] with no
/// service restarting. If any service was given up on, it never is.
#[derive(Clone, Copy, Debug, Default)]
pub struct GoodStart {
    /// Since when the user can work and nothing has restarted.
    since: Option<u64>,
    /// A service was given up on.
    spoiled: bool,
    /// It was found good, and said so.
    said: bool,
}

impl GoodStart {
    /// A start that has only begun.
    pub const fn new() -> GoodStart {
        GoodStart { since: None, spoiled: false, said: false }
    }

    /// The user at the screen can work, or can't any more, at `now` (milliseconds).
    pub fn front(&mut self, works: bool, now: u64) {
        self.since = works.then_some(now);
    }

    /// A service ended at `now` and is started again.
    pub fn restarted(&mut self, now: u64) {
        if self.since.is_some() {
            self.since = Some(now);
        }
    }

    /// A service was given up on.
    pub fn gave_up(&mut self) {
        self.spoiled = true;
    }

    /// Whether a service was given up on, so that this start can't be good.
    pub fn is_spoiled(&self) -> bool {
        self.spoiled
    }

    /// When to ask [`GoodStart::is_good`] next, if there is anything to wait for.
    pub fn due(&self) -> Option<u64> {
        if self.spoiled || self.said { None } else { Some(self.since? + GOOD_AFTER_MS) }
    }

    /// Whether the start has turned out good by `now`. It says yes once.
    pub fn is_good(&mut self, now: u64) -> bool {
        // (Once it is said, `due` is `None` for ever, so it isn't said again.)
        let good = self.due().is_some_and(|t| now >= t);
        self.said |= good;
        good
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_is_good_after_a_quiet_minute() {
        let mut g = GoodStart::new();
        assert!(g.due().is_none() && !g.is_good(1_000_000));
        g.front(true, 5_000);
        assert_eq!(g.due(), Some(65_000));
        assert!(!g.is_good(64_999));
        // Something restarts: the minute begins again.
        g.restarted(50_000);
        assert!(!g.is_good(65_000));
        assert!(g.is_good(110_000));
        // Once only, whatever happens afterwards.
        g.front(true, 120_000);
        assert!(g.due().is_none() && !g.is_good(500_000));
    }

    #[test]
    fn a_session_that_keeps_ending_is_never_good() {
        let mut g = GoodStart::new();
        for i in 0..100 {
            let now = i * 30_000;
            g.front(true, now);
            assert!(!g.is_good(now + 29_999));
            g.front(false, now + 29_999);
        }
        // It ended for the last time, and nobody came back: nor is that good.
        g.restarted(3_000_000);
        assert!(g.due().is_none() && !g.is_good(10_000_000));
    }

    #[test]
    fn a_service_given_up_on_spoils_the_start() {
        let mut g = GoodStart::new();
        g.gave_up();
        // The console works in the desktop's place.
        g.front(true, 10_000);
        assert!(g.due().is_none() && !g.is_good(1_000_000));
    }

    #[test]
    fn delays_grow_then_it_gives_up() {
        let mut h = History::new();
        h.started(0);
        assert_eq!(h.crashed(10), Decision::Restart { delay_ms: 0 });
        h.started(10);
        assert_eq!(h.crashed(20), Decision::Restart { delay_ms: 100 });
        h.started(120);
        assert_eq!(h.crashed(130), Decision::Restart { delay_ms: 1000 });
        h.started(1130);
        assert_eq!(h.crashed(1140), Decision::GiveUp);
        // And it stays given up on.
        assert_eq!(h.crashed(1150), Decision::GiveUp);
    }

    #[test]
    fn a_long_run_forgives() {
        let mut h = History::new();
        h.started(0);
        assert_eq!(h.crashed(1), Decision::Restart { delay_ms: 0 });
        h.started(1);
        assert_eq!(h.crashed(2), Decision::Restart { delay_ms: 100 });
        h.started(102);
        // It ran for the whole window this time.
        assert_eq!(h.crashed(102 + WINDOW_MS), Decision::Restart { delay_ms: 0 });
        h.started(102 + WINDOW_MS);
        // One millisecond short of the window doesn't forgive.
        assert_eq!(h.crashed(101 + 2 * WINDOW_MS), Decision::Restart { delay_ms: 100 });
    }

    #[test]
    fn forgiving_starts_again() {
        let mut h = History::new();
        for _ in 0..3 {
            h.started(0);
            h.crashed(1);
        }
        h.forgive();
        assert_eq!(h.crashed(2), Decision::Restart { delay_ms: 0 });
    }

    #[test]
    fn a_clock_that_goes_backwards_is_harmless() {
        let mut h = History::new();
        h.started(1000);
        assert_eq!(h.crashed(5), Decision::Restart { delay_ms: 0 });
    }
}
