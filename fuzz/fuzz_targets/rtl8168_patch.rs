// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The RTL8168E's PHY patch (`lib/rtl8168`, note 0037, section 6): a small program for the
//! chip's PHY that comes from outside the repository (linux-firmware), so it is untrusted data.
//! The input's first bytes are what the fake PHY answers when read; the rest is the patch.
//!
//! The promises: checking never panics; a patch that passes runs without panicking, touches
//! only the PHY's 32 registers, and stops within its bounds in steps and time waited, whatever
//! the PHY answers.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_rtl8168::patch::{MAX_STEPS, MAX_TOTAL_DELAY_MS, Patch, Phy, RunError};

/// A PHY that answers reads from the input, in turn, and counts what it is asked.
struct Fake<'a> {
    answers: &'a [u8],
    next: usize,
    waited: u32,
}

impl Phy for Fake<'_> {
    fn read(&mut self, reg: u8) -> Result<u16, RunError> {
        assert!(reg < 32, "a read of register {reg}");
        if self.answers.is_empty() {
            return Ok(0);
        }
        let i = self.next % self.answers.len();
        self.next += 1;
        Ok(u16::from(self.answers[i]) * 0x0101)
    }
    fn write(&mut self, reg: u8, _value: u16) -> Result<(), RunError> {
        assert!(reg < 32, "a write of register {reg}");
        Ok(())
    }
    fn delay_ms(&mut self, ms: u16) {
        self.waited += u32::from(ms);
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&n, rest)) = data.split_first() else { return };
    let n = usize::from(n % 16).min(rest.len());
    let (answers, bytes) = rest.split_at(n);
    let Ok(p) = Patch::check(bytes) else { return };
    let mut phy = Fake { answers, next: 0, waited: 0 };
    match p.run(&mut phy) {
        Ok(steps) => assert!(steps <= MAX_STEPS),
        Err(RunError::TooLong | RunError::TooSlow) => {}
        Err(RunError::Phy) => unreachable!("the fake PHY always answers"),
    }
    assert!(phy.waited <= MAX_TOTAL_DELAY_MS);
});
