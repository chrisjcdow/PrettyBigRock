// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The PHY patch (docs/design/0037-network-devices.md, section 6): `rtl8168e-2.fw`, a small
//! program Realtek ships in linux-firmware that sets up the chip's PHY (the part that turns
//! bits into signals on the cable and agrees a speed with the other end).
//!
//! The file is **untrusted data** (note 0033): it comes from outside the repository, through
//! the build tool and the start-up archive. So it is checked whole before any of it runs, and
//! running it is bounded however it was written.
//!
//! **The format** (the older one, which the RTL8168E's files use): a list of little-endian
//! 32-bit instructions and nothing else. Each is `op` in the top 4 bits, a 12-bit `reg` and a
//! 16-bit `data`:
//!
//! | `op` | Does |
//! |------|------|
//! | 0x0 | read PHY register `reg` into the *value*, and count one more read |
//! | 0x1 | value \|= `data` |
//! | 0x2 | value &= `data` |
//! | 0x3 | jump back `reg` instructions |
//! | 0x7 | set the read count to 0 |
//! | 0x8 | write `data` to PHY register `reg` |
//! | 0x9 | if the read count is `data`, skip the next instruction |
//! | 0xa | if the value is `data`, skip the next `reg` instructions |
//! | 0xb | if the value isn't `data`, skip the next `reg` instructions |
//! | 0xc | write the value to PHY register `reg` |
//! | 0xd | skip the next `reg` instructions |
//! | 0xe | wait `data` milliseconds |
//!
//! The jumps back make loops: the RTL8168E's file polls a register until it reads as expected
//! or it has read it 20 times. So a loop isn't refused (note 0037 first said it would be, before
//! the real file was looked at); instead every run is bounded, in instructions and in time
//! waited, so a file that loops for ever is stopped, not followed.

/// The most instructions a patch may have (the RTL8168E's has 980).
pub const MAX_INSTRUCTIONS: usize = 4096;
/// The most instructions one run may carry out, loops included.
pub const MAX_STEPS: u32 = 200_000;
/// The longest one instruction may wait, and all of them together in one run, in milliseconds.
pub const MAX_DELAY_MS: u16 = 100;
/// See [`MAX_DELAY_MS`].
pub const MAX_TOTAL_DELAY_MS: u32 = 2_000;

const READ: u32 = 0x0;
const OR: u32 = 0x1;
const AND: u32 = 0x2;
const BACK: u32 = 0x3;
const CLEAR_COUNT: u32 = 0x7;
const WRITE: u32 = 0x8;
const COUNT_EQ_SKIP: u32 = 0x9;
const EQ_SKIP: u32 = 0xa;
const NE_SKIP: u32 = 0xb;
const WRITE_VALUE: u32 = 0xc;
const SKIP: u32 = 0xd;
const DELAY: u32 = 0xe;

/// Why a patch was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchError {
    /// No instructions, or more than [`MAX_INSTRUCTIONS`].
    Size,
    /// Not a whole number of 4-byte instructions.
    NotWords,
    /// It starts with a zero word, which marks linux-firmware's newer format (with a header),
    /// which no RTL8168E file uses and which isn't read yet.
    NewerFormat,
    /// Instruction `at` isn't one of the known kinds.
    Unknown {
        /// Its index.
        at: usize,
    },
    /// Instruction `at` names a PHY register that doesn't exist (there are 32).
    Register {
        /// Its index.
        at: usize,
    },
    /// Instruction `at` jumps or skips outside the list, or back to itself.
    Jump {
        /// Its index.
        at: usize,
    },
    /// Instruction `at` waits longer than [`MAX_DELAY_MS`].
    Delay {
        /// Its index.
        at: usize,
    },
}

/// Why a run stopped early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunError {
    /// More than [`MAX_STEPS`] instructions: a loop that didn't end.
    TooLong,
    /// More than [`MAX_TOTAL_DELAY_MS`] waited.
    TooSlow,
    /// The PHY didn't answer a read or write.
    Phy,
}

/// How the patch reaches the PHY: the chip's driver, or a fake one in tests.
pub trait Phy {
    /// Reads PHY register `reg` (below 32).
    fn read(&mut self, reg: u8) -> Result<u16, RunError>;
    /// Writes PHY register `reg` (below 32).
    fn write(&mut self, reg: u8, value: u16) -> Result<(), RunError>;
    /// Waits `ms` milliseconds.
    fn delay_ms(&mut self, ms: u16);
}

/// A patch that has been checked whole and may be run. (`'a` is a *lifetime*: the patch
/// borrows the bytes it was checked from, and Rust makes sure they outlive it.)
#[derive(Clone, Copy, Debug)]
pub struct Patch<'a> {
    bytes: &'a [u8],
}

/// One instruction, split into its parts.
fn split(word: u32) -> (u32, u16, u16) {
    (word >> 28, ((word >> 16) & 0xfff) as u16, word as u16)
}

impl<'a> Patch<'a> {
    /// Checks `bytes` whole: every instruction known, every register real, every jump and skip
    /// landing inside the list (or just at its end, which finishes it), and no wait too long.
    pub fn check(bytes: &'a [u8]) -> Result<Patch<'a>, PatchError> {
        if !bytes.len().is_multiple_of(4) {
            return Err(PatchError::NotWords);
        }
        let n = bytes.len() / 4;
        if n == 0 || n > MAX_INSTRUCTIONS {
            return Err(PatchError::Size);
        }
        let p = Patch { bytes };
        if p.word(0) == 0 {
            return Err(PatchError::NewerFormat);
        }
        for at in 0..n {
            let (op, reg, data) = split(p.word(at));
            let lands = |to: usize| if to <= n { Ok(()) } else { Err(PatchError::Jump { at }) };
            match op {
                READ | WRITE | WRITE_VALUE if reg >= 32 => return Err(PatchError::Register { at }),
                READ | OR | AND | CLEAR_COUNT | WRITE | WRITE_VALUE => {}
                // Back to itself would loop doing nothing; before the start is outside.
                BACK if reg == 0 || usize::from(reg) > at => return Err(PatchError::Jump { at }),
                BACK => {}
                COUNT_EQ_SKIP => lands(at + 2)?,
                EQ_SKIP | NE_SKIP | SKIP => lands(at + 1 + usize::from(reg))?,
                DELAY if data > MAX_DELAY_MS => return Err(PatchError::Delay { at }),
                DELAY => {}
                _ => return Err(PatchError::Unknown { at }),
            }
        }
        Ok(p)
    }

    /// How many instructions it has.
    pub fn len(&self) -> usize {
        self.bytes.len() / 4
    }

    /// Always false: a checked patch has at least one instruction.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn word(&self, at: usize) -> u32 {
        let b = &self.bytes[at * 4..at * 4 + 4];
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    /// Runs it against `phy`. Returns how many instructions were carried out.
    pub fn run(&self, phy: &mut impl Phy) -> Result<u32, RunError> {
        let (mut at, mut steps, mut waited) = (0usize, 0u32, 0u32);
        let (mut value, mut count) = (0u16, 0u16);
        while at < self.len() {
            steps += 1;
            if steps > MAX_STEPS {
                return Err(RunError::TooLong);
            }
            let (op, reg, data) = split(self.word(at));
            // Where to go next; `check` made sure every target is at most the end.
            let mut next = at + 1;
            match op {
                READ => {
                    value = phy.read(reg as u8)?;
                    count = count.saturating_add(1);
                }
                OR => value |= data,
                AND => value &= data,
                BACK => next = at - usize::from(reg),
                CLEAR_COUNT => count = 0,
                WRITE => phy.write(reg as u8, data)?,
                COUNT_EQ_SKIP if count == data => next = at + 2,
                EQ_SKIP if value == data => next = at + 1 + usize::from(reg),
                NE_SKIP if value != data => next = at + 1 + usize::from(reg),
                WRITE_VALUE => phy.write(reg as u8, value)?,
                SKIP => next = at + 1 + usize::from(reg),
                DELAY => {
                    waited += u32::from(data);
                    if waited > MAX_TOTAL_DELAY_MS {
                        return Err(RunError::TooSlow);
                    }
                    phy.delay_ms(data);
                }
                // A skip whose condition didn't hold.
                _ => {}
            }
            at = next;
        }
        Ok(steps)
    }
}
