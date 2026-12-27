// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The early console: where the kernel's messages go before there are any drivers. Every
//! message goes to the serial port (if there is one) and to the first screen (if there is one),
//! and is kept as a **record** (its time, its writer, its level and its text) in a ring of the
//! newest records, which the users service reads and saves to disk (note 0032).

mod fb;
mod uart;

use crate::sync::{IrqSpinLock, Level};
use core::fmt::{self, Write};
use pbr_bootinfo::BootInfo;
use pbr_logring::{Level as LogLevel, MAX_TEXT, Read, Record, Ring};

/// How much of the log is kept in memory (note 0032, section 1).
const KEPT: usize = 256 * 1024;

enum Serial {
    None,
    Pl011(uart::Pl011),
    Mmio16550(uart::Mmio16550),
    #[cfg(target_arch = "x86_64")]
    Port16550(crate::arch::Port16550),
}

impl Serial {
    fn write_byte(&mut self, b: u8) {
        match self {
            Serial::None => {}
            Serial::Pl011(u) => u.write_byte(b),
            Serial::Mmio16550(u) => u.write_byte(b),
            #[cfg(target_arch = "x86_64")]
            Serial::Port16550(u) => u.write_byte(b),
        }
    }
}

struct Console {
    serial: Serial,
    screen: Option<fb::FbConsole>,
    /// The screen's text, kept so the screen is never read (note 0027, section 5).
    text: fb::Text,
    /// Set when the display stack has taken the screen: text is no longer drawn on it, except
    /// a panic's (note 0010, section 7).
    screen_released: bool,
    /// The newest records (note 0032).
    kept: Ring<KEPT>,
    /// The kernel's own line being printed, until its newline makes it a record.
    line: [u8; MAX_TEXT],
    line_len: usize,
    /// The level the kernel's own lines are kept at: error while a panic is printed.
    kernel_level: LogLevel,
}

// SAFETY: the console's raw pointers are to device memory that only the console uses, and the
// lock around it lets one core at a time near it.
unsafe impl Send for Console {}

impl Console {
    /// Sends text to the serial port and the screen.
    fn out(&mut self, s: &str) {
        for b in s.bytes() {
            if b == b'\n' {
                self.serial.write_byte(b'\r');
            }
            self.serial.write_byte(b);
        }
        if !self.screen_released
            && let Some(screen) = &mut self.screen
        {
            screen.write_str(s, &mut self.text);
        }
    }

    /// Keeps a record, unless it is a debug one and `log=debug` wasn't asked for.
    fn keep(&mut self, process: u32, name: &str, level: LogLevel, text: &str) {
        if level == LogLevel::Debug && !DEBUG.load(core::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let up_ns = crate::time::now_ns();
        self.kept.push(Record { seq: 0, up_ns, process, level, name, text });
        NEW_RECORDS.store(true, core::sync::atomic::Ordering::Relaxed);
    }
}

/// The kernel's own messages: printed as they come, and kept a line at a time as records from
/// `kernel` (process 0).
impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.out(s);
        for &b in s.as_bytes() {
            if b == b'\n' {
                let mut line = [0u8; MAX_TEXT];
                let len = core::mem::take(&mut self.line_len);
                line[..len].copy_from_slice(&self.line[..len]);
                // Bytes were cut only at the end of a full line, never mid-character: the
                // kernel's lines are far shorter than a record's text.
                let text = core::str::from_utf8(&line[..len]).unwrap_or("?");
                let level = self.kernel_level;
                self.keep(0, "kernel", level, text);
            } else if self.line_len < MAX_TEXT {
                self.line[self.line_len] = b;
                self.line_len += 1;
            }
        }
        Ok(())
    }
}

static CONSOLE: IrqSpinLock<Console> = IrqSpinLock::new(
    Level::Console,
    "console",
    Console {
        serial: Serial::None,
        screen: None,
        text: fb::Text::new(),
        screen_released: false,
        kept: Ring::new(),
        line: [0; MAX_TEXT],
        line_len: 0,
        kernel_level: LogLevel::Info,
    },
);

/// Set when a record is kept, and cleared when the watcher is told (note 0034).
static NEW_RECORDS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Who is told of new records (`log_watch`): a notification and its bits.
static WATCH: crate::sync::SpinLock<
    Option<(alloc::sync::Arc<crate::obj::notification::Notification>, u64)>,
> = crate::sync::SpinLock::new(Level::LogWatch, "who is told of new log records", None);

/// From now on, `bits` are signalled on `note` when records are kept (note 0034), in place of
/// whoever was told before.
pub fn set_watch(note: alloc::sync::Arc<crate::obj::notification::Notification>, bits: u64) {
    *WATCH.lock() = Some((note, bits));
    NEW_RECORDS.store(true, core::sync::atomic::Ordering::Relaxed);
}

/// Tells the watcher if records were kept since it was last told. Called only where no lock is
/// held (the end of a system call, the idle loop): records are kept from places that may hold
/// any lock, where waking a thread isn't allowed, so keeping one only sets a flag.
pub fn tell_watcher() {
    use core::sync::atomic::Ordering::Relaxed;
    if NEW_RECORDS.load(Relaxed) && NEW_RECORDS.swap(false, Relaxed) {
        let watch = WATCH.lock().clone();
        if let Some((note, bits)) = watch {
            note.signal(bits);
        }
    }
}

/// Whether debug records are kept: `log=debug` on the command line (note 0032, section 2).
static DEBUG: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Keeps debug records from now on (`log=debug`).
pub fn keep_debug() {
    DEBUG.store(true, core::sync::atomic::Ordering::Relaxed);
}

static UART_KIND: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static UART_ADDRESS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The physical address and length of the early console's registers, if it's memory-mapped:
/// no program may be given them (docs/design/0010-device-access.md, section 1).
pub fn uart_registers() -> Option<(u64, u64)> {
    use core::sync::atomic::Ordering::Relaxed;
    matches!(UART_KIND.load(Relaxed), 2 | 3).then(|| (UART_ADDRESS.load(Relaxed), 0x1000))
}

/// The I/O port of the early console, if it's a port.
#[cfg(target_arch = "x86_64")]
pub fn uart_port() -> Option<u16> {
    use core::sync::atomic::Ordering::Relaxed;
    (UART_KIND.load(Relaxed) == 1).then(|| UART_ADDRESS.load(Relaxed) as u16)
}

/// Sets up the console from the boot information.
///
/// # Safety
/// Call once, early, with the boot information the loader gave; `direct_map_base` must be
/// where the loader mapped physical memory.
pub unsafe fn init(info: &BootInfo, direct_map_base: u64) {
    let ec = info.early_console;
    UART_KIND.store(u64::from(ec.kind), core::sync::atomic::Ordering::Relaxed);
    UART_ADDRESS.store(ec.address, core::sync::atomic::Ordering::Relaxed);
    let serial = match ec.kind {
        // SAFETY: the loader described this UART and mapped it in the direct map as device
        // memory; nothing else uses it.
        3 => Serial::Pl011(unsafe { uart::Pl011::new(direct_map_base + ec.address) }),
        2 => {
            let base = direct_map_base + ec.address;
            // SAFETY: as for the PL011.
            Serial::Mmio16550(unsafe { uart::Mmio16550::new(base, ec.register_width as usize) })
        }
        #[cfg(target_arch = "x86_64")]
        1 => crate::arch::Port16550::new(ec.address as u16).map_or(Serial::None, Serial::Port16550),
        _ => Serial::None,
    };
    let screen = info.framebuffers().first().and_then(|f| {
        // SAFETY: the loader mapped every framebuffer in the direct map, writable.
        unsafe { fb::FbConsole::new(*f, direct_map_base + f.memory.base) }
    });
    let mut c = CONSOLE.lock();
    c.serial = serial;
    if let Some(s) = &screen {
        s.clear(&mut c.text);
    }
    c.screen = screen;
}

/// Used by [`kprint!`] and [`kprintln!`].
pub fn print(args: fmt::Arguments<'_>) {
    let _ = CONSOLE.lock().write_fmt(args);
}

/// A line from a program (note 0032): printed as `[name] text` (with its level, if it isn't
/// info), and kept as a record unless `keep` is false (the process has used up its share).
pub fn program_line(process: u32, name: &str, level: LogLevel, text: &str, keep: bool) {
    let mut c = CONSOLE.lock();
    let _ = match level {
        LogLevel::Info => writeln!(Out(&mut c), "[{name}] {text}"),
        l => writeln!(Out(&mut c), "[{name}] {}: {text}", l.name()),
    };
    if keep {
        c.keep(process, name, level, text);
    }
}

/// A record from the kernel itself, at `level`, printed and kept like its other lines.
pub fn kernel_record(level: LogLevel, args: fmt::Arguments<'_>) {
    let mut c = CONSOLE.lock();
    let old = core::mem::replace(&mut c.kernel_level, level);
    let _ = c.write_fmt(format_args!("{args}\n"));
    c.kernel_level = old;
}

/// Writes to the serial port and the screen only: a program's line is kept as a record of its
/// own, not as a line of the kernel's.
struct Out<'a>(&'a mut Console);

impl Write for Out<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.out(s);
        Ok(())
    }
}

/// Copies whole records from sequence number `from` into `out` (note 0032, section 1).
pub fn read_kept(from: u64, out: &mut [u8]) -> Read {
    CONSOLE.lock().kept.read(from, out)
}

/// How many records have been kept since the start, the ones since dropped too.
pub fn records() -> u64 {
    CONSOLE.lock().kept.next()
}

/// Prints even if the console is locked: for reporting a panic, which may have happened while
/// this core was printing. Its lines are kept as errors.
pub fn print_panic(args: fmt::Arguments<'_>) {
    for _ in 0..10_000_000 {
        if let Some(mut c) = CONSOLE.try_lock() {
            c.screen_released = false; // a panic is drawn over whatever is on the screen
            c.kernel_level = LogLevel::Error;
            let _ = c.write_fmt(args);
            return;
        }
        core::hint::spin_loop();
    }
    // SAFETY: the system is stopping; whoever held the console will never release it.
    unsafe { CONSOLE.force_unlock() };
    let mut c = CONSOLE.lock();
    c.screen_released = false;
    c.kernel_level = LogLevel::Error;
    let _ = c.write_fmt(args);
}

/// Stops the kernel drawing text on the screen; serial output carries on.
pub fn release_screen() {
    CONSOLE.lock().screen_released = true;
}

/// Prints to the console.
#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => { $crate::console::print(format_args!($($arg)*)) };
}

/// Prints a line to the console.
#[macro_export]
macro_rules! kprintln {
    () => { $crate::kprint!("\n") };
    ($($arg:tt)*) => { $crate::console::print(format_args!("{}\n", format_args!($($arg)*))) };
}
