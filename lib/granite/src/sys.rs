// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! The system calls (docs/design/0007-system-calls.md), made through the system page, and
//! the constants that go with them. Most programs use the friendlier types elsewhere in
//! `granite`; these are the building blocks.

use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

/// An error from the kernel (note 0007, section 5), or [`Error::Unknown`] for a code this
/// version of `granite` doesn't know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// No such call.
    InvalidCall,
    /// The handle isn't valid here.
    BadHandle,
    /// The handle refers to the wrong kind of object.
    WrongType,
    /// The capability lacks a right the call needs.
    NoRight,
    /// An argument is out of range, or a reserved bit isn't zero.
    InvalidArgument,
    /// Memory the call had to read or write isn't mapped that way.
    BadAddress,
    /// The budget can't cover it.
    OutOfMemory,
    /// The deadline passed.
    TimedOut,
    /// The other side has gone.
    PeerGone,
    /// A capability in use was destroyed while the call waited.
    Revoked,
    /// Something exceeds a limit.
    TooBig,
    /// The other side's capability table is full.
    TableFull,
    /// Something is already there.
    AlreadyExists,
    /// The object isn't in a state that allows this.
    BadState,
    /// Can't be done here.
    NotSupported,
    /// An error code this version of `granite` doesn't know.
    Unknown(u64),
}

impl Error {
    /// The error for a kernel status code (not 0).
    pub fn from_code(code: u64) -> Error {
        match code {
            1 => Error::InvalidCall,
            2 => Error::BadHandle,
            3 => Error::WrongType,
            4 => Error::NoRight,
            5 => Error::InvalidArgument,
            6 => Error::BadAddress,
            7 => Error::OutOfMemory,
            8 => Error::TimedOut,
            9 => Error::PeerGone,
            10 => Error::Revoked,
            11 => Error::TooBig,
            12 => Error::TableFull,
            13 => Error::AlreadyExists,
            14 => Error::BadState,
            15 => Error::NotSupported,
            other => Error::Unknown(other),
        }
    }

    /// The kernel's code for this error.
    pub fn code(self) -> u64 {
        match self {
            Error::InvalidCall => 1,
            Error::BadHandle => 2,
            Error::WrongType => 3,
            Error::NoRight => 4,
            Error::InvalidArgument => 5,
            Error::BadAddress => 6,
            Error::OutOfMemory => 7,
            Error::TimedOut => 8,
            Error::PeerGone => 9,
            Error::Revoked => 10,
            Error::TooBig => 11,
            Error::TableFull => 12,
            Error::AlreadyExists => 13,
            Error::BadState => 14,
            Error::NotSupported => 15,
            Error::Unknown(c) => c,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidCall => f.write_str("no such system call"),
            Error::BadHandle => f.write_str("not a valid handle"),
            Error::WrongType => f.write_str("the wrong kind of object"),
            Error::NoRight => f.write_str("not allowed"),
            Error::InvalidArgument => f.write_str("an invalid argument"),
            Error::BadAddress => f.write_str("a bad address"),
            Error::OutOfMemory => f.write_str("out of memory"),
            Error::TimedOut => f.write_str("timed out"),
            Error::PeerGone => f.write_str("the other side has gone"),
            Error::Revoked => f.write_str("revoked"),
            Error::TooBig => f.write_str("too big"),
            Error::TableFull => f.write_str("no room for more capabilities"),
            Error::AlreadyExists => f.write_str("already exists"),
            Error::BadState => f.write_str("not possible now"),
            Error::NotSupported => f.write_str("not supported"),
            Error::Unknown(c) => write!(f, "error {c}"),
        }
    }
}

/// A result with a kernel [`Error`].
pub type Result<T> = core::result::Result<T, Error>;

/// Object types (note 0006, section 1).
pub mod kind {
    /// A process.
    pub const PROCESS: u32 = 1;
    /// A thread.
    pub const THREAD: u32 = 2;
    /// A memory object.
    pub const MEMORY: u32 = 3;
    /// An endpoint.
    pub const ENDPOINT: u32 = 4;
    /// A notification.
    pub const NOTIFICATION: u32 = 5;
    /// A reply capability.
    pub const REPLY: u32 = 6;
    /// The kernel log.
    pub const LOG: u32 = 7;
    /// A range of interrupt numbers.
    pub const INTERRUPTS: u32 = 8;
    /// A range of device memory.
    pub const DEVICE_MEMORY: u32 = 9;
    /// A range of I/O ports.
    pub const IO_PORTS: u32 = 10;
    /// The machine itself (docs/design/0019-kernel-1.3.md, section 1).
    pub const MACHINE: u32 = 12;
}

/// Rights (note 0006, section 4).
pub mod rights {
    /// May be copied.
    pub const DUPLICATE: u32 = 1 << 0;
    /// May be sent in a message.
    pub const TRANSFER: u32 = 1 << 1;
    /// May revoke its copies.
    pub const REVOKE: u32 = 1 << 2;
    /// Memory: read, or map readable.
    pub const READ: u32 = 1 << 3;
    /// Memory: write, or map writable. The kernel log: write to it.
    pub const WRITE: u32 = 1 << 4;
    /// Memory: map executable.
    pub const EXECUTE: u32 = 1 << 5;
    /// Memory: map at all.
    pub const MAP: u32 = 1 << 6;
    /// Read details about the object.
    pub const INSPECT: u32 = 1 << 7;
    /// Process or thread: build or start it.
    pub const MANAGE: u32 = 1 << 8;
    /// Process or thread: stop it.
    pub const STOP: u32 = 1 << 9;
    /// Process or thread: be told when it ends.
    pub const WATCH: u32 = 1 << 10;
    /// Endpoint: send to it.
    pub const SEND: u32 = 1 << 8;
    /// Endpoint: receive from it.
    pub const RECEIVE: u32 = 1 << 9;
    /// Endpoint: be told when its last sender goes.
    pub const ENDPOINT_WATCH: u32 = 1 << 10;
    /// Notification: signal it.
    pub const SIGNAL: u32 = 1 << 8;
    /// Notification: wait on it.
    pub const WAIT: u32 = 1 << 9;
    /// Device memory: create DMA memory for the device. Memory: ask for its bus address.
    pub const DMA: u32 = 1 << 8;
    /// The same bit as [`DMA`], on a memory object.
    pub const BUS: u32 = 1 << 8;
    /// Interrupts: bind to a notification.
    pub const BIND: u32 = 1 << 8;
    /// Interrupts: unmask after handling.
    pub const ACKNOWLEDGE: u32 = 1 << 9;
    /// Interrupts: set a line's trigger and polarity (interface 1.4).
    pub const CONFIGURE: u32 = 1 << 10;
    /// The kernel log: take over the screen.
    pub const CONTROL: u32 = 1 << 8;
    /// The machine: turn it off or restart it.
    pub const POWER: u32 = 1 << 8;
    /// The machine: add bytes from a hardware generator to the kernel's random pool
    /// (interface 1.6; docs/design/0036-kernel-1.6-random-numbers.md).
    pub const ENTROPY: u32 = 1 << 9;
    /// The machine: adjust the wall clock (interface 1.7; docs/design/0038-network-stack.md,
    /// section 8). The network service's alone.
    pub const CLOCK: u32 = 1 << 10;
    /// Every right.
    pub const ALL: u32 = 0x07FF;
}

/// Mapping permissions (note 0007, section 6).
pub mod perm {
    /// Readable.
    pub const READ: u64 = 1;
    /// Readable and writable.
    pub const READ_WRITE: u64 = 3;
    /// Readable and executable.
    pub const READ_EXECUTE: u64 = 5;
    /// Device memory only: write-combining instead of uncached (bits 8 and 9 of the word).
    pub const WRITE_COMBINING: u64 = 1 << 8;
}

/// System call numbers (note 0007, section 6).
#[allow(missing_docs)]
pub mod num {
    pub const VERSION: u64 = 1;
    pub const CLOCK_NOW: u64 = 2;
    pub const HANDLE_CLOSE: u64 = 10;
    pub const HANDLE_DUPLICATE: u64 = 11;
    pub const HANDLE_REVOKE: u64 = 12;
    pub const HANDLE_INFO: u64 = 13;
    pub const PROCESS_CREATE: u64 = 20;
    pub const PROCESS_GIVE: u64 = 21;
    pub const PROCESS_STOP: u64 = 22;
    pub const PROCESS_INFO: u64 = 23;
    pub const PROCESS_WATCH: u64 = 24;
    pub const PROCESS_EXIT: u64 = 25;
    pub const MEMORY_CREATE: u64 = 30;
    pub const MEMORY_MAP: u64 = 31;
    pub const MEMORY_UNMAP: u64 = 32;
    pub const MEMORY_PROTECT: u64 = 33;
    pub const MEMORY_READ: u64 = 34;
    pub const MEMORY_WRITE: u64 = 35;
    pub const MEMORY_INFO: u64 = 36;
    pub const MEMORY_CREATE_DMA: u64 = 37;
    pub const MEMORY_BUS_ADDRESS: u64 = 38;
    pub const THREAD_CREATE: u64 = 40;
    pub const THREAD_START: u64 = 41;
    pub const THREAD_EXIT: u64 = 42;
    pub const THREAD_STOP: u64 = 43;
    pub const THREAD_YIELD: u64 = 44;
    pub const THREAD_SLEEP: u64 = 45;
    pub const THREAD_WATCH: u64 = 46;
    pub const THREAD_SET_POINTER: u64 = 47;
    pub const ENDPOINT_CREATE: u64 = 50;
    pub const ENDPOINT_MINT: u64 = 51;
    pub const ENDPOINT_CALL: u64 = 52;
    pub const ENDPOINT_RECEIVE: u64 = 53;
    pub const ENDPOINT_REPLY: u64 = 54;
    pub const ENDPOINT_REPLY_RECEIVE: u64 = 55;
    pub const ENDPOINT_BIND: u64 = 56;
    pub const ENDPOINT_WATCH: u64 = 57;
    pub const ENDPOINT_MINT_WATCHED: u64 = 58;
    pub const ENDPOINT_WATCH_RECEIVER: u64 = 59;
    pub const NOTIFICATION_CREATE: u64 = 60;
    pub const NOTIFICATION_SIGNAL: u64 = 61;
    pub const NOTIFICATION_WAIT: u64 = 62;
    pub const RANDOM: u64 = 3;
    pub const RANDOM_ADD: u64 = 4;
    pub const CLOCK_ADJUST: u64 = 5;
    pub const CLOCK_WATCH: u64 = 6;
    pub const LOG_WRITE: u64 = 70;
    pub const LOG_READ: u64 = 71;
    pub const LOG_WATCH: u64 = 73;
    pub const CONSOLE_SCREEN_RELEASE: u64 = 72;
    pub const DEVICE_MEMORY_SLICE: u64 = 80;
    pub const DEVICE_MEMORY_INFO: u64 = 81;
    pub const INTERRUPT_SLICE: u64 = 82;
    pub const INTERRUPT_INFO: u64 = 83;
    pub const INTERRUPT_BIND: u64 = 84;
    pub const INTERRUPT_UNBIND: u64 = 85;
    pub const INTERRUPT_ACKNOWLEDGE: u64 = 86;
    pub const INTERRUPT_MSI_ALLOCATE: u64 = 87;
    pub const INTERRUPT_MSI_INFO: u64 = 88;
    pub const INTERRUPT_CONFIGURE: u64 = 89;
    pub const IOPORT_SLICE: u64 = 90;
    pub const IOPORT_IN: u64 = 91;
    pub const IOPORT_OUT: u64 = 92;
    pub const IOPORT_INFO: u64 = 93;
    pub const INTERRUPT_TRIGGER: u64 = 99;
    pub const MACHINE_POWER: u64 = 100;
}

/// The interface version this `granite` is built for, recorded in every program's
/// PrettyBigRock note.
pub const VERSION: (u16, u16) = (1, 8);

static CALL: AtomicU64 = AtomicU64::new(0);
static CLOCK: AtomicU64 = AtomicU64::new(0);
/// The system data page, which follows the code page (note 0007, section 1).
static DATA: AtomicU64 = AtomicU64::new(0);

/// Records where the system page is. Called once, at start-up, before any system call.
///
/// # Safety
/// `page` must be the system page's address, as the kernel passed it.
pub unsafe fn set_system_page(page: u64) {
    // SAFETY: the kernel maps the system page readable; its header is note 0007's.
    let (call, clock) = unsafe {
        (
            core::ptr::read_volatile((page + 16) as *const u64),
            core::ptr::read_volatile((page + 24) as *const u64),
        )
    };
    CALL.store(page + call, Ordering::Release);
    CLOCK.store(page + clock, Ordering::Release);
    DATA.store(page + 4096, Ordering::Release);
}

/// The wall-clock time when the monotonic clock started, in nanoseconds since 1970 UTC, from
/// the system data page (interface 1.2, docs/design/0013-kernel-1.2.md, section 4); 0 if the
/// kernel didn't know it, or is older than 1.2.
pub fn wall_clock_start() -> u64 {
    let data = DATA.load(Ordering::Acquire);
    if data == 0 {
        return 0;
    }
    // SAFETY: the kernel maps the data page readable after the code page; a 1.0 or 1.1 kernel
    // left offset 24 as 0, which reads as "unknown".
    unsafe { core::ptr::read_volatile((data + 24) as *const u64) }
}

/// Makes system call `n` with six arguments. Returns (status, result 1, result 2).
#[cfg(target_arch = "x86_64")]
pub fn raw(n: u64, a: [u64; 6]) -> (u64, u64, u64) {
    let entry = CALL.load(Ordering::Acquire);
    if entry == 0 {
        return NO_SYSTEM_PAGE; // not on PrettyBigRock (a host test), or before start-up
    }
    let (status, r1, r2);
    // SAFETY: the system page's `call` follows note 0007's convention: it changes only rax,
    // rcx, r11, rdx and rsi, and the kernel checks every argument.
    unsafe {
        core::arch::asm!(
            "call {entry}",
            entry = in(reg) entry,
            inlateout("rax") n => status,
            inlateout("rdi") a[0] => _,
            inlateout("rsi") a[1] => r2,
            inlateout("rdx") a[2] => r1,
            in("r10") a[3],
            in("r8") a[4],
            in("r9") a[5],
            out("rcx") _,
            out("r11") _,
        );
    }
    (status, r1, r2)
}

/// Makes system call `n` with six arguments. Returns (status, result 1, result 2).
#[cfg(target_arch = "aarch64")]
pub fn raw(n: u64, a: [u64; 6]) -> (u64, u64, u64) {
    let entry = CALL.load(Ordering::Acquire);
    if entry == 0 {
        return NO_SYSTEM_PAGE; // not on PrettyBigRock (a host test), or before start-up
    }
    let (status, r1, r2);
    // SAFETY: the system page's `call` follows note 0007's convention: it changes only x0 to
    // x2, x8, x16 and x17 (and x30, which `blr` sets).
    unsafe {
        core::arch::asm!(
            "blr {entry}",
            entry = in(reg) entry,
            inlateout("x8") n => _,
            inlateout("x0") a[0] => status,
            inlateout("x1") a[1] => r1,
            inlateout("x2") a[2] => r2,
            in("x3") a[3],
            in("x4") a[4],
            in("x5") a[5],
            out("x16") _,
            out("x17") _,
            out("x30") _,
        );
    }
    (status, r1, r2)
}

/// What a system call returns when there's no system page to make it through:
/// `NotSupported` (15).
const NO_SYSTEM_PAGE: (u64, u64, u64) = (15, 0, 0);

/// Makes system call `n`, turning a non-zero status into an [`Error`].
pub fn call(n: u64, a: [u64; 6]) -> Result<(u64, u64)> {
    let (s, r1, r2) = raw(n, a);
    if s == 0 { Ok((r1, r2)) } else { Err(Error::from_code(s)) }
}

/// The monotonic clock, in nanoseconds since start-up, from the system page.
pub fn clock_now() -> u64 {
    let f = CLOCK.load(Ordering::Acquire);
    if f == 0 {
        return 0; // no system page (a host test, or before start-up)
    }
    // SAFETY: the system page's `clock_now` is an ordinary C-convention function (note 0007).
    let clock: extern "C" fn() -> u64 = unsafe { core::mem::transmute(f as usize) };
    clock()
}

/// The kernel's interface version: (major, minor).
pub fn version() -> (u64, u64) {
    call(num::VERSION, [0; 6]).unwrap_or((0, 0))
}

/// Fills `buf` (at most 64 KiB) with random bytes from the kernel (interface 1.6; note 0036).
pub fn random(buf: &mut [u8]) -> Result<()> {
    call(num::RANDOM, [buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0, 0]).map(|_| ())
}

/// Adds `bytes` (at most 4 KiB) from a hardware generator to the kernel's random pool,
/// through `machine` (the machine object with the `ENTROPY` right; interface 1.6).
pub fn random_add(machine: u32, bytes: &[u8]) -> Result<()> {
    call(num::RANDOM_ADD, [machine.into(), bytes.as_ptr() as u64, bytes.len() as u64, 0, 0, 0])
        .map(|_| ())
}

/// Moves the wall clock by `offset_ns`, at once (`step`) or by slewing it at most 500 µs a
/// second, through `machine` (the machine object with the `CLOCK` right; interface 1.7). A slew
/// of more than half a second is refused: step instead.
pub fn clock_adjust(machine: u32, offset_ns: i64, step: bool) -> Result<()> {
    call(num::CLOCK_ADJUST, [machine.into(), offset_ns as u64, u64::from(step), 0, 0, 0])
        .map(|_| ())
}

/// From now on, `bits` are signalled on notification `note` whenever the wall clock steps
/// (interface 1.7). Watching again with the same notification changes the bits.
pub fn clock_watch(note: u32, bits: u64) -> Result<()> {
    call(num::CLOCK_WATCH, [note.into(), bits, 0, 0, 0, 0]).map(|_| ())
}

/// The wall clock, read from the system data page: nanoseconds since 1970 UTC at monotonic time
/// `mono`, or `None` if the kernel doesn't know the time of day. From interface 1.7 the
/// kernel can correct it while we run, so it is read under the page's sequence number (see
/// `kernel/src/syspage.rs`): read the number, the fields, the number again, and try again if
/// the kernel was writing. Older kernels keep only a start time at offset 24.
pub fn wall_clock_at(mono: u64) -> Option<u64> {
    let data = DATA.load(Ordering::Acquire);
    if data == 0 {
        return None;
    }
    let word = |offset: u64| {
        // SAFETY: the kernel maps the data page readable after the code page, and every offset
        // read here is inside it and 8-byte aligned.
        unsafe { core::ptr::read_volatile((data + offset) as *const u64) }
    };
    let (major, minor) = version_cached();
    if (major, minor) < (1, 7) {
        return match word(24) {
            0 => None,
            start => Some(start.saturating_add(mono)),
        };
    }
    loop {
        let before = word(32);
        if before & 1 != 0 {
            core::hint::spin_loop();
            continue;
        }
        core::sync::atomic::fence(Ordering::Acquire);
        let (base_wall, base_mono, rate, slew_end) =
            (word(40) as i64, word(48), word(56) as i64, word(64));
        core::sync::atomic::fence(Ordering::Acquire);
        if word(32) != before {
            continue;
        }
        if base_wall == 0 {
            return None;
        }
        let gone = mono.saturating_sub(base_mono);
        let slewing = mono.min(slew_end).saturating_sub(base_mono);
        let wall = base_wall
            .saturating_add(gone as i64)
            .saturating_add(rate * (slewing / 1_000) as i64 / 1_000);
        return u64::try_from(wall).ok();
    }
}

/// How many times the wall clock has stepped since start-up (interface 1.7; 0 before), so a
/// program that only looks now and then can tell it moved.
pub fn wall_clock_steps() -> u64 {
    let data = DATA.load(Ordering::Acquire);
    if data == 0 || version_cached() < (1, 7) {
        return 0;
    }
    // SAFETY: as in `wall_clock_at`.
    unsafe { core::ptr::read_volatile((data + 72) as *const u64) }
}

/// The optional instructions of the processor that programs may use, for [`processor_features`].
pub mod feature {
    /// ARM64: AES's instructions (`AESE`, `AESMC` and their opposites).
    pub const ARM64_AES: u64 = 1 << 0;
    /// ARM64: the 64-bit carry-less multiplication, `PMULL`.
    pub const ARM64_PMULL: u64 = 1 << 1;
}

/// Which of the processor's optional instructions every core has, so a program may use them, as
/// the bits in [`feature`] (interface 1.8; note 0007, section 1). An ARM64 program can't ask the
/// processor itself. An x86-64 one can (`CPUID`), so there this is 0, as it is under an older
/// kernel, which leaves the word empty.
pub fn processor_features() -> u64 {
    let data = DATA.load(Ordering::Acquire);
    if data == 0 {
        return 0; // no system page (a host test, or before start-up)
    }
    // SAFETY: the kernel maps the data page readable after the code page; offset 80 is inside it.
    unsafe { core::ptr::read_volatile((data + 80) as *const u64) }
}

/// The kernel's interface version, asked once.
fn version_cached() -> (u64, u64) {
    static KNOWN: AtomicU64 = AtomicU64::new(0);
    let v = KNOWN.load(Ordering::Relaxed);
    if v != 0 {
        return (v >> 32, v & 0xffff_ffff);
    }
    let (major, minor) = version();
    KNOWN.store(major << 32 | minor, Ordering::Relaxed);
    (major, minor)
}

/// Writes `text` to the kernel log through `log` (a handle with the write right), at `level`
/// (note 0032: 0 info, 1 debug, 2 warning, 3 error; interface 1.5).
pub fn log_write(log: u32, level: u64, text: &str) -> Result<()> {
    call(num::LOG_WRITE, [log.into(), text.as_ptr() as u64, text.len() as u64, level, 0, 0])
        .map(|_| ())
}

/// Reads whole records the kernel kept, from sequence number `from`, into `buf` (at most
/// 64 KiB are used), through `log` (a handle with the read right; interface 1.5). Answers the
/// sequence number to read from next, and how many records had already gone.
pub fn log_read(log: u32, from: u64, buf: &mut [u8]) -> Result<(u64, u64)> {
    call(num::LOG_READ, [log.into(), from, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0])
}

/// Asks the kernel to signal `bits` on the notification `note` whenever records are added to
/// the log (note 0034), through `log` (a handle with the read right; interface 1.5).
pub fn log_watch(log: u32, note: u32, bits: u64) -> Result<()> {
    call(num::LOG_WATCH, [log.into(), note.into(), bits, 0, 0, 0]).map(|_| ())
}

/// Ends the whole process with `status`.
pub fn process_exit(status: u64) -> ! {
    let _ = raw(num::PROCESS_EXIT, [status, 0, 0, 0, 0, 0]);
    // The kernel never returns from this; if it somehow did, don't run on.
    loop {
        let _ = raw(num::THREAD_EXIT, [0; 6]);
    }
}

/// Ends the calling thread.
pub fn thread_exit() -> ! {
    loop {
        let _ = raw(num::THREAD_EXIT, [0; 6]);
    }
}
