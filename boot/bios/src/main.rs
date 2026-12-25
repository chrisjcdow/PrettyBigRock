// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The PrettyBigRock BIOS loader, for x86-64 PCs without UEFI
//! (docs/design/0004-loaders-and-boot-disk.md).
//!
//! The first two stages are assembly (`stage1.s`, `stage2.s`). They ask the BIOS for the memory map
//! and the screen's modes, switch to 64-bit mode and call [`bios_main`], which does everything else
//! in Rust, sharing its code with the UEFI loader: it reads the system from the EFI system
//! partition, the same files UEFI starts, and checks its signatures (note 0042, section 5).
//!
//! Only the BIOS can read the disk (whatever kind it is), and it is 16-bit code, so `disk.rs` goes
//! back to 16-bit mode for each read.

#![no_std]
#![no_main]

extern crate alloc;

mod disk;
mod memory;

use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use memory::Memory;
use pbr_boot_common::elf::{EM_X86_64, Kernel};
use pbr_boot_common::handover::{Handover, jump};
use pbr_boot_common::memmap::{MapBuilder, from_e820};
use pbr_boot_common::paging::{BumpAlloc, Format};
use pbr_boot_common::tables::build_standard;
use pbr_boot_common::{DIRECT_MAP_BASE, IdentityMapped, PAGE, PhysMemory, acpi, align_up, slot};
use pbr_bootinfo::{
    BootInfo, Framebuffer, LoaderKind, MemoryKind, MemoryRegion, Module, PhysRange, PixelFormat,
};

core::arch::global_asm!(include_str!("stage1.s"));
core::arch::global_asm!(include_str!("stage2.s"));

/// Where the second stage leaves things (see the table at the top of stage2.s).
const E820_COUNT: u64 = 0x1000;
const E820_ENTRIES: u64 = 0x1008;
const VBE_MODE_INFO: u64 = 0x2200;
const VBE_CHOSEN: u64 = 0x2600;
/// The loader's own low memory: everything from 0x500 to the top of its stack.
const LOW_START: u64 = 0x500;
const LOW_END: u64 = 0x8_0000;
/// The second stage's temporary page tables identity-map this much (the first 4 GiB);
/// everything the loader allocates or reads is below.
const IDENTITY_LIMIT: u64 = 4 << 30;

/// Where the first stage keeps the loader's first sector: the BIOS boot partition's.
const LOADER_SECTOR: u64 = 0x7DB0;

const STACK_SIZE: u64 = 128 * 1024;
/// The loader's own stack, once it has memory for one: checking an SLH-DSA signature in a build
/// without optimisation needs far more than fits below 0x80000.
const OWN_STACK: u64 = 512 * 1024;

fn outb(port: u16, v: u8) {
    // SAFETY: only used for the serial console's port and the CMOS clock, which every PC has.
    unsafe { core::arch::asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack)) };
}

fn inb(port: u16) -> u8 {
    let v: u8;
    // SAFETY: as for `outb`.
    unsafe { core::arch::asm!("in al, dx", in("dx") port, out("al") v, options(nomem, nostack)) };
    v
}

/// Messages go to the serial console: once the graphics mode is set, the BIOS can't show text.
/// That is the same port the kernel will use (note 0027, section 3), or none (0) when there is
/// no console on an I/O port.
struct Serial;

/// The serial console's I/O port, 0 until it is chosen. An atomic is a value that can be
/// shared safely without a lock; here it only spares us a `static mut`.
static PORT: AtomicU16 = AtomicU16::new(0);

impl Write for Serial {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                self.byte(b'\r');
            }
            self.byte(b);
        }
        Ok(())
    }
}

impl Serial {
    /// Sets up the 16550 UART at `port` at 115,200 bits a second.
    fn init(port: u16) {
        PORT.store(port, Ordering::Relaxed);
        for (off, v) in
            [(1, 0x00), (3, 0x80), (0, 0x01), (1, 0x00), (3, 0x03), (2, 0xC7), (4, 0x03)]
        {
            outb(port + off, v);
        }
    }
    fn byte(&mut self, b: u8) {
        let port = PORT.load(Ordering::Relaxed);
        if port == 0 {
            return;
        }
        for _ in 0..100_000 {
            if inb(port + 5) & 0x20 != 0 {
                break;
            }
        }
        outb(port, b);
    }
}

/// The screen, through the BIOS, for as long as it shows text: until the graphics mode is set.
struct Screen;

static TEXT_MODE: AtomicBool = AtomicBool::new(true);

impl Write for Screen {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        if TEXT_MODE.load(Ordering::Relaxed) {
            for b in s.bytes() {
                if b == b'\n' {
                    disk::show(b'\r');
                }
                disk::show(b);
            }
        }
        Ok(())
    }
}

macro_rules! say {
    ($($a:tt)*) => {
        let _ = writeln!(Serial, $($a)*);
        let _ = writeln!(Screen, $($a)*);
    };
}

fn fail(what: &str) -> ! {
    say!("PrettyBigRock can't start: {what}");
    halt()
}

fn halt() -> ! {
    loop {
        // SAFETY: stops the processor; nothing else.
        unsafe { core::arch::asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    say!("The PrettyBigRock BIOS loader stopped because of a bug: {info}");
    halt()
}

fn read<T: Copy>(addr: u64) -> T {
    // SAFETY: only used on the fixed low-memory addresses the second stage filled in, and on
    // the payload it copied; all identity-mapped.
    unsafe { core::ptr::read_unaligned(addr as *const T) }
}

/// Physical memory as this loader can reach it: through the second stage's identity map. A
/// firmware table that points beyond it (an XSDT may point anywhere) reads as missing rather
/// than faulting, because a fault this early, with no handlers yet, restarts the PC.
struct Mapped;

impl PhysMemory for Mapped {
    fn read(&self, addr: u64, buf: &mut [u8]) -> bool {
        let end = addr.checked_add(buf.len() as u64);
        end.is_some_and(|end| end <= IDENTITY_LIMIT) && IdentityMapped.read(addr, buf)
    }
}

fn cmos(reg: u8) -> u8 {
    outb(0x70, reg);
    inb(0x71)
}

/// The time from the PC's clock, in nanoseconds since 1970, assuming the clock keeps UTC.
fn clock_ns() -> u64 {
    for _ in 0..1_000_000 {
        if cmos(0x0A) & 0x80 == 0 {
            break; // not in the middle of an update
        }
    }
    let status_b = cmos(0x0B);
    let bcd = |v: u8| if status_b & 4 == 0 { (v & 0x0F) + (v >> 4) * 10 } else { v };
    let (s, mi) = (bcd(cmos(0)), bcd(cmos(2)));
    let raw_h = cmos(4);
    let mut h = bcd(raw_h & 0x7F);
    if status_b & 2 == 0 && raw_h & 0x80 != 0 {
        h = (h % 12) + 12; // 12-hour clock, afternoon
    }
    let (d, mo, y) = (bcd(cmos(7)), bcd(cmos(8)), bcd(cmos(9)));
    let century = bcd(cmos(0x32));
    let year = if (19..=21).contains(&century) {
        u32::from(century) * 100 + u32::from(y)
    } else {
        2000 + u32::from(y)
    };
    if !(1..=12).contains(&mo) || d == 0 {
        return 0;
    }
    let (yy, m) = (i64::from(if mo <= 2 { year - 1 } else { year }), i64::from(mo));
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + i64::from(d) - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let secs = days * 86_400 + i64::from(h) * 3600 + i64::from(mi) * 60 + i64::from(s);
    secs.max(0) as u64 * 1_000_000_000
}

fn find_smbios() -> u64 {
    let mut a = 0xF0000;
    while a < 0x10_0000 {
        let sig = read::<[u8; 5]>(a);
        if &sig == b"_SM3_" || &sig[..4] == b"_SM_" {
            return a;
        }
        a += 16;
    }
    0
}

/// Called by the second stage in 64-bit mode, with the first 4 GiB identity-mapped: finds memory
/// for a proper stack, and goes on with it.
#[unsafe(no_mangle)]
pub extern "C" fn bios_main() -> ! {
    let n = usize::from(read::<u16>(E820_COUNT)).min(memory::MAX_E820);
    let mut e820 = [(0u64, 0u64, 0u32); memory::MAX_E820];
    for (i, slot) in e820.iter_mut().enumerate().take(n) {
        let at = E820_ENTRIES + i as u64 * 24;
        *slot = (read::<u64>(at), read::<u64>(at + 8), read::<u32>(at + 16));
    }
    memory::init(&mut e820[..n]);
    let Some(stack) = memory::alloc(OWN_STACK) else { fail("not enough memory") };
    // SAFETY: the stack was just allocated and is ours alone; nothing on the old one is needed any
    // more, as `on_own_stack` never returns.
    unsafe {
        core::arch::asm!(
            "mov rsp, {top}", "xor ebp, ebp", "call {go}", "ud2",
            top = in(reg) stack + OWN_STACK, go = sym on_own_stack, options(noreturn)
        )
    }
}

extern "C" fn on_own_stack() -> ! {
    // COM1 until the command line is read, which may name another port or none.
    let rsdp = acpi::find_rsdp_bios(&Mapped).unwrap_or(0);
    let spcr = (rsdp != 0)
        .then(|| acpi::find_table(&Mapped, rsdp, b"SPCR"))
        .flatten()
        .and_then(|t| acpi::spcr_console(&Mapped, t));
    let first = u64::from(read::<u32>(LOADER_SECTOR));
    let opened = disk::Boot::open(first);
    let (boot_partition, mut files) = match opened {
        Some(b) => b,
        None => {
            Serial::init(0x3F8);
            fail("the boot disk's partitions can't be read")
        }
    };
    // (Not part of the system, so not signed: it is for the machine's owner to change.)
    let cmdline = files.read("PBR/cmdline.txt", 64 * 1024).unwrap_or(&[]);
    // The serial console first, so every message goes where the person asked: the command
    // line's `console=`, else the firmware's SPCR table, else COM1 (note 0027, section 3).
    let console = pbr_boot_common::console::choose_x86(cmdline, spcr);
    if console.kind == 1 {
        Serial::init(console.address as u16);
    }
    say!("PrettyBigRock loader (BIOS, x86_64)");

    // A system whose signatures and files are right: from slot A, or failing that slot B.
    let processor = core::arch::x86_64::__cpuid(1).eax;
    let ucode = pbr_microcode::file_name(processor);
    let ucode = core::str::from_utf8(&ucode).ok();
    let system = ["A", "B"]
        .into_iter()
        .find_map(|name| {
            match slot::load(|path, most| files.read(path, most), name, "x86_64", ucode) {
                Ok(s) => {
                    say!("Slot {name}: PrettyBigRock {}, signed and whole.", s.version);
                    Some(s)
                }
                Err(why) => {
                    say!("Slot {name} can't be started: {why}.");
                    None
                }
            }
        })
        .unwrap_or_else(|| fail("neither slot holds a system that is whole and signed"));
    let kernel = Kernel::parse(system.kernel, EM_X86_64)
        .unwrap_or_else(|_| fail("the kernel file is damaged"));
    let mem = Memory;
    let e820 = memory::map();
    let n = e820.len();
    let (lo, hi) = kernel.span();
    let kernel_phys = mem.alloc(hi - lo);
    // SAFETY: just allocated, `hi - lo` bytes.
    let kmem =
        unsafe { core::slice::from_raw_parts_mut(kernel_phys as *mut u8, (hi - lo) as usize) };
    kernel.load_into(kmem).unwrap_or_else(|_| fail("the kernel file is damaged"));

    let mut info = BootInfo::new(LoaderKind::Bios);
    info.kernel_physical = PhysRange { base: kernel_phys, len: hi - lo };
    info.kernel_virtual_base = lo;
    info.direct_map_base = DIRECT_MAP_BASE;
    let range = |b: &[u8]| PhysRange { base: b.as_ptr() as u64, len: b.len() as u64 };
    if !cmdline.is_empty() {
        info.command_line = range(cmdline);
    }
    // The start-up modules: the archive (note 0009: the kernel reports it if there is none), then
    // this processor's microcode, if the system has it (note 0027, section 1e).
    let mut modules = [Module::default(); 2];
    let mut count = 0;
    for (name, file) in [("startup", system.startup), ("microcode", system.microcode)] {
        if let Some(b) = file {
            modules[count] = Module::new(name, range(b));
            count += 1;
        }
    }
    if count > 0 {
        let list = mem.alloc(PAGE);
        // SAFETY: a page just allocated, big enough for two 64-byte Modules.
        unsafe { core::ptr::copy_nonoverlapping(modules.as_ptr(), list as *mut Module, count) };
        info.modules = PhysRange { base: list, len: 64 * count as u64 };
    }
    info.acpi_rsdp = rsdp;
    info.smbios = find_smbios();
    info.early_console = console;
    info.boot_partition = boot_partition;
    info.boot_time_ns = clock_ns();
    info.boot_cpu_id = u64::from(core::arch::x86_64::__cpuid(1).ebx >> 24);
    if core::arch::x86_64::__cpuid(1).ecx & (1 << 30) != 0 {
        for chunk in info.random_seed.chunks_mut(8) {
            let mut v = 0u64;
            // SAFETY: CPUID said RDRAND exists.
            unsafe { core::arch::x86_64::_rdrand64_step(&mut v) };
            chunk.copy_from_slice(&v.to_le_bytes());
        }
    }

    // The screen, in the mode the second stage chose, if any. From here on the BIOS can't show text.
    if disk::set_screen(read::<u16>(VBE_CHOSEN)) {
        TEXT_MODE.store(false, Ordering::Relaxed);
        let m = VBE_MODE_INFO;
        let version_3 = read::<u16>(0x2004) >= 0x300;
        let stride = u32::from(if version_3 { read::<u16>(m + 50) } else { read::<u16>(m + 16) });
        let height = u32::from(read::<u16>(m + 20));
        info.framebuffers[0] = Framebuffer {
            memory: PhysRange {
                base: u64::from(read::<u32>(m + 40)),
                len: u64::from(stride * height),
            },
            width: u32::from(read::<u16>(m + 18)),
            height,
            stride,
            format: PixelFormat {
                bits_per_pixel: read::<u8>(m + 25),
                red_size: read::<u8>(m + 31),
                red_shift: read::<u8>(m + 32),
                green_size: read::<u8>(m + 33),
                green_shift: read::<u8>(m + 34),
                blue_size: read::<u8>(m + 35),
                blue_shift: read::<u8>(m + 36),
                reserved: 0,
            },
        };
        info.framebuffer_count = 1;
    }

    // Memory for the hand-over.
    let top = e820
        .iter()
        .map(|e| e.0 + e.1)
        .max()
        .unwrap_or(0)
        .max(info.framebuffers[0].memory.base + info.framebuffers[0].memory.len);
    let table_pages = 2 * ((top >> 30) + 4) + 4 * n as u64 + 64;
    let tables = mem.alloc(table_pages * PAGE);
    let regions_cap = 2 * n + 64;
    let regions = mem.alloc(regions_cap as u64 * 24);
    let boot_info = mem.alloc(PAGE);
    let stack = mem.alloc(STACK_SIZE);

    say!(
        "Starting PrettyBigRock: kernel {} KiB, {} screen(s), {} MiB of address space",
        (hi - lo) >> 10,
        info.framebuffer_count,
        top >> 20
    );

    // The memory map, in note 0003's terms.
    // SAFETY: `regions` has room for `regions_cap` regions, and nothing else uses it.
    let rbuf =
        unsafe { core::slice::from_raw_parts_mut(regions as *mut MemoryRegion, regions_cap) };
    let mut mb = MapBuilder::new(rbuf);
    let mut ok = true;
    for &(base, len, kind) in e820 {
        ok &= mb.set(base, len, from_e820(kind)).is_ok();
    }
    ok &= mb.set(0, LOW_START, MemoryKind::Reserved).is_ok(); // interrupt table and BIOS data
    ok &= mb.set(LOW_START, LOW_END - LOW_START, MemoryKind::LoaderReclaimable).is_ok();
    for (base, len) in memory::used() {
        ok &= mb.set(base, len, MemoryKind::LoaderReclaimable).is_ok();
    }
    ok &= mb.set(kernel_phys, hi - lo, MemoryKind::Kernel).is_ok();
    if info.framebuffer_count == 1 {
        let f = info.framebuffers[0].memory;
        ok &= mb.set(f.base, align_up(f.len, PAGE), MemoryKind::Framebuffer).is_ok();
    }
    let map = mb.finish();
    if !ok {
        fail("the memory map is too complicated");
    }
    info.memory_map = PhysRange { base: regions, len: (map.len() * 24) as u64 };

    // SAFETY: `tables` is ours, identity-mapped, `table_pages` pages long.
    let mut fa = unsafe { BumpAlloc::new(tables, table_pages * PAGE) };
    let pt = build_standard(&mut fa, Format::X86_64, &kernel, kernel_phys, map)
        .unwrap_or_else(|_| fail("couldn't build the page tables"));
    // SAFETY: `boot_info` is a page of our own.
    unsafe { (boot_info as *mut BootInfo).write(info) };
    let h = Handover {
        entry: kernel.entry,
        boot_info,
        direct_map_base: DIRECT_MAP_BASE,
        stack_top: DIRECT_MAP_BASE + stack + STACK_SIZE,
        upper_root: pt.upper.root,
        lower_root: pt.lower_root,
        el2_stub_page: 0,
    };
    // SAFETY: the page tables map everything note 0003 requires.
    unsafe { jump(&h) }
}
