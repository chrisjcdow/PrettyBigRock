// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! x86-64 (AMD64 / Intel 64).

mod apic;
mod clock;
mod context;
mod cpu;
mod entry;
mod interrupts;
pub mod irqchip;
pub mod microcode;
pub mod mitigations;
mod power;
pub mod random;
mod serial;
mod smp;
mod user;

pub use context::{init_thread_stack, switch_context, switch_stack};
pub use cpu::CpuArch;
pub use power::{power_now, power_prepare};
pub use serial::Port16550;
pub use smp::start_other_cores;
pub use user::{
    ELF_MACHINE, SHARES_TOP_LEVEL, UserRegs, activate_space, enter_user, flush_user_pages,
    load_user, save_user, set_kernel_stack, set_thread_pointer, syspage_code, user_clock,
    user_features,
};

use crate::{hw, percpu, time};

/// The name used in messages.
pub const NAME: &str = "x86-64";

/// Reads `width` bytes (1, 2 or 4) from I/O port `port`.
pub fn port_in(port: u16, width: u8) -> u32 {
    // SAFETY: the callers (the I/O port capability) have checked the port isn't one the
    // kernel uses. Reading a port has no effect on memory.
    unsafe {
        match width {
            1 => {
                let v: u8;
                core::arch::asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack));
                u32::from(v)
            }
            2 => {
                let v: u16;
                core::arch::asm!("in ax, dx", out("ax") v, in("dx") port, options(nomem, nostack));
                u32::from(v)
            }
            _ => {
                let v: u32;
                core::arch::asm!("in eax, dx", out("eax") v, in("dx") port, options(nomem, nostack));
                v
            }
        }
    }
}

/// Writes `width` bytes (1, 2 or 4) to I/O port `port`.
pub fn port_out(port: u16, width: u8, value: u32) {
    // SAFETY: as for `port_in`.
    unsafe {
        match width {
            1 => {
                core::arch::asm!("out dx, al", in("dx") port, in("al") value as u8, options(nomem, nostack))
            }
            2 => {
                core::arch::asm!("out dx, ax", in("dx") port, in("ax") value as u16, options(nomem, nostack))
            }
            _ => {
                core::arch::asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack))
            }
        }
    }
}

/// The page-table format.
pub const PAGE_FORMAT: pbr_platform::paging::Format = pbr_platform::paging::Format::X86_64;

/// The kernel's entry point. The loader jumps here in 64-bit mode, with paging on, interrupts
/// off, a valid stack, the boot information's physical address in `rdi` and the direct map's
/// base in `rsi` (docs/design/0003-boot-information.md).
#[unsafe(no_mangle)]
pub extern "C" fn _start(boot_info: u64, direct_map_base: u64) -> ! {
    crate::kernel_main(boot_info, direct_map_base)
}

/// Stops this core for good.
pub fn halt_forever() -> ! {
    loop {
        // SAFETY: `cli; hlt` only stops this core.
        unsafe { core::arch::asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

/// Whether interrupts were enabled, as saved by [`irq_save`].
#[derive(Clone, Copy)]
pub struct IrqState(bool);

/// Masks interrupts on this core, returning whether they were enabled.
pub fn irq_save() -> IrqState {
    let flags: u64;
    // SAFETY: reads RFLAGS and clears IF; nothing else.
    unsafe { core::arch::asm!("pushfq", "pop {}", "cli", out(reg) flags, options(nomem)) };
    IrqState(flags & (1 << 9) != 0)
}

/// Restores what [`irq_save`] saved.
pub fn irq_restore(s: IrqState) {
    if s.0 {
        irq_enable();
    }
}

/// Enables interrupts on this core.
pub fn irq_enable() {
    // SAFETY: allowing interrupts is always safe once the IDT is loaded.
    unsafe { core::arch::asm!("sti", options(nomem, nostack)) };
}

/// Masks interrupts on this core.
pub fn irq_disable() {
    // SAFETY: masking interrupts is always safe.
    unsafe { core::arch::asm!("cli", options(nomem, nostack)) };
}

/// Enables interrupts and waits for one, as a single step (so one arriving just before can't
/// be missed).
pub fn wait_for_interrupt() {
    // SAFETY: `sti; hlt` is the standard way to wait; the interrupt runs before `hlt` returns.
    unsafe { core::arch::asm!("sti", "hlt", options(nomem, nostack)) };
}

const IA32_GS_BASE: u32 = 0xC000_0101;

/// Points this core's `GS` at its per-core data: its entry block, whose first word is the
/// address of its `PerCpu` (note 0027, section 1b). 0 clears it.
pub fn set_percpu(p: u64) {
    let base = if p == 0 {
        0
    } else {
        // SAFETY: `p` is a leaked, so 'static, PerCpu (`percpu::install`).
        unsafe { &*(p as *const percpu::PerCpu) }.arch.slot()
    };
    // SAFETY: GS isn't otherwise used by the kernel.
    unsafe { cpu::wrmsr(IA32_GS_BASE, base) };
}

/// Clears the `GS` base, so [`get_percpu`] means "not set" until it's set. The firmware may
/// leave anything in it.
pub fn zero_percpu() {
    set_percpu(0);
}

/// Records what the firmware said about a core, and makes its slot in the entry area. The boot
/// core's comes first: then the protections against Meltdown and MDS are decided, for every
/// core, and the entry area's code and IDT are mapped.
pub fn set_core_info(cpu: &percpu::PerCpu, _core: &hw::Core) {
    if cpu.index == 0 {
        smp::reserve_trampoline();
        mitigations::decide(crate::command_line());
        entry::init();
    }
    let mut flags = 0;
    if mitigations::kpti() {
        flags |= entry::FLAG_KPTI;
    }
    if mitigations::mds() {
        flags |= entry::FLAG_MDS;
    }
    cpu.arch.set_slot(entry::make_slot(cpu.index, cpu, flags));
}

/// This core's per-core data pointer, or 0 if not set yet.
pub fn get_percpu() -> u64 {
    // GS's base is read with RDMSR rather than through GS, so it's safe before it's set.
    // SAFETY: reading the GS base MSR has no side effects.
    let base = unsafe { cpu::rdmsr(IA32_GS_BASE) };
    // Only a kernel address is an entry block; a program's value can be there for an instant
    // while a core enters or leaves the kernel.
    if base < 0xFFFF_8000_0000_0000 {
        return 0;
    }
    // SAFETY: a kernel-half GS base is only ever set by `set_percpu`, to an entry block, which
    // stays mapped; its first word is the PerCpu's address.
    unsafe { core::ptr::read_volatile(base as *const u64) }
}

/// Programs get their own top-level page table (KPTI): `Some`, saying whether the kernel's
/// copy should mark the program's half no-execute (on processors without SMEP), or `None`.
pub fn separate_user_tables() -> Option<bool> {
    mitigations::kpti().then(|| !user::describe_protections().1)
}

/// Fills in a program's own top-level table from the kernel's copy (note 0027, section 1b).
pub use entry::fill_user_copy;

/// The self-test's check of a program's two top-level tables.
pub use entry::check_user_copy;

/// The entry area: (start, end), for the kernel's page tables to make its top-level entry.
pub const ENTRY_AREA: Option<(u64, u64)> = Some((entry::AREA, entry::AREA_END));

/// Switches to the kernel's page tables.
pub fn activate_kernel_tables(root: u64) {
    // SAFETY: the new tables map the kernel and the direct map, which is all that's in use.
    unsafe { core::arch::asm!("mov cr3, {}", in(reg) root, options(nostack)) };
}

/// Forgets any cached translation of `virt` on this core.
pub fn tlb_flush_page(virt: u64) {
    // SAFETY: INVLPG only discards a cached translation.
    unsafe { core::arch::asm!("invlpg [{}]", in(reg) virt, options(nostack)) };
}

/// The clock's counter (see `crate::time`).
pub fn clock_counter() -> u64 {
    clock::counter()
}

/// Kinds of inter-core interrupt.
#[derive(Clone, Copy)]
pub enum Ipi {
    /// Look at your run queue.
    Reschedule,
    /// Stop (the kernel has panicked).
    Stop,
}

/// Sends an inter-core interrupt.
pub fn send_ipi(to: &percpu::PerCpu, kind: Ipi) {
    let v = match kind {
        Ipi::Reschedule => interrupts::IPI_RESCHEDULE,
        Ipi::Stop => interrupts::IPI_STOP,
    };
    apic::send(to.hw_id as u32, u32::from(v));
}

/// This core's hardware ID, as the firmware tables list it.
pub fn this_core_hw_id() -> u64 {
    u64::from(core::arch::x86_64::__cpuid(1).ebx >> 24)
}

/// Sets up the boot core: exceptions, the interrupt controller, the clock and its timer.
pub fn init_boot_core(m: &hw::Machine) {
    interrupts::build_idt();
    cpu::init_this_core(percpu::this());
    apic::init(m.lapic);
    irqchip::init(m);
    let freq = clock::init(m.hpet);
    time::init(freq);
    apic::start_timer();
}

/// Executes a breakpoint instruction, which the exception handler counts and steps over.
pub fn breakpoint() {
    // SAFETY: INT3 traps to our handler, which returns straight after it.
    unsafe { core::arch::asm!("int3", options(nomem, nostack)) };
}

/// Breakpoints taken so far.
pub fn breakpoints() -> u64 {
    interrupts::BREAKPOINTS.load(core::sync::atomic::Ordering::Relaxed)
}

/// The self-test's check that a non-maskable interrupt can be taken whichever page tables are
/// loaded (note 0027, Changes). The entry code clears bit 12 of `CR3` to be sure of the kernel's
/// copy, which is right only for tables made as a pair. So: the kernel's own table must be at
/// an even page, and, without KPTI, a table at an odd page must be left alone. A mistake here
/// restarts the machine without a word, on an NMI, a double fault or a machine check.
pub fn check_nmi() -> Result<(), &'static str> {
    use crate::mem::{PAGE, phys_ptr, pmm, vm};
    let root = vm::root();
    if root & PAGE != 0 {
        return Err("the kernel's own page table is at an odd page");
    }
    // Interrupts stay masked, so that this thread stays here and nothing else loads tables.
    let irq = irq_save();
    activate_kernel_tables(root);
    let mut taken = interrupts::take_nmi();
    if taken && separate_user_tables().is_none() {
        let Some(pair) = pmm::alloc(2, 2, u64::MAX) else {
            irq_restore(irq);
            return Err("no memory for a page table");
        };
        // SAFETY: the second of two pages just allocated, so ours alone; the kernel's top-level
        // entries don't change once the first program could exist (`ensure_top_entries`).
        unsafe {
            core::ptr::copy_nonoverlapping(
                phys_ptr::<u64>(root),
                phys_ptr::<u64>(pair + PAGE),
                512,
            );
        }
        activate_kernel_tables(pair + PAGE);
        taken = interrupts::take_nmi();
        activate_kernel_tables(root);
        pmm::free(pair, 2);
    }
    irq_restore(irq);
    if taken { Ok(()) } else { Err("a non-maskable interrupt didn't arrive") }
}

/// Facts about the processor worth reporting at start-up.
pub fn describe(out: &mut dyn core::fmt::Write) -> core::fmt::Result {
    let mut vendor = [0u8; 12];
    let r = core::arch::x86_64::__cpuid(0);
    vendor[..4].copy_from_slice(&r.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&r.edx.to_le_bytes());
    vendor[8..].copy_from_slice(&r.ecx.to_le_bytes());
    write!(
        out,
        "{}, {}",
        core::str::from_utf8(&vendor).unwrap_or("unknown vendor"),
        apic::describe()
    )?;
    write!(out, ", clock: {}", clock::describe())?;
    let (fp, smep, smap) = user::describe_protections();
    write!(out, ", {fp}{}{}", if smep { ", SMEP" } else { "" }, if smap { ", SMAP" } else { "" })
}
