// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Calling the BIOS: for the boot disk's sectors, for text, and for the screen's mode.

use crate::memory;
use pbr_boot_common::bootpart::{self, MAX_ENTRIES_BYTES};
use pbr_boot_common::choose::Writable;
use pbr_boot_common::fat32::{SECTOR, Sectors, Volume};

/// Where `bios_call` finds and leaves the registers, and other low memory it needs
/// (`stage2.s`'s table).
const REGISTERS: u64 = 0x520;
const PACKET: u64 = 0x700;
const BOOT_DRIVE: u64 = 0x500;
/// Where the BIOS puts what it reads: it can't reach above 1 MiB.
const BUFFER: u64 = 0x7_0000;
const BUFFER_SECTORS: usize = 64;

/// The registers of a BIOS call, before and after.
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Registers {
    eax: u32,
    ebx: u32,
    ecx: u32,
    edx: u32,
    esi: u32,
    edi: u32,
    flags: u32,
}

/// The carry flag, with which a BIOS says that something failed.
const CARRY: u32 = 1;

unsafe extern "C" {
    fn bios_call(number: u8);
}

/// Calls BIOS interrupt `number`.
fn call(number: u8, registers: Registers) -> Registers {
    let at = REGISTERS as *mut Registers;
    // SAFETY: this low memory is set aside for these registers, and `bios_call` (`stage2.s`) comes
    // back with the processor as it was. What is asked of the BIOS is up to the callers here, who
    // give it only memory of the loader's own.
    unsafe {
        at.write(registers);
        bios_call(number);
        at.read()
    }
}

/// Shows a character, in text mode.
pub fn show(b: u8) {
    call(0x10, Registers { eax: 0x0E00 | u32::from(b), ebx: 7, ..Registers::default() });
}

/// Sets VESA mode `mode`, with its framebuffer in one piece. Answers whether it is set (not if
/// `mode` is 0: none).
pub fn set_screen(mode: u16) -> bool {
    let ebx = u32::from(mode) | 0x4000;
    mode != 0
        && call(0x10, Registers { eax: 0x4F02, ebx, ..Registers::default() }).eax & 0xFFFF == 0x4F
}

/// The disk the BIOS started us from.
pub struct Disk;

impl Sectors for Disk {
    fn read(&mut self, at: u64, buf: &mut [u8]) -> bool {
        for (i, part) in buf.chunks_mut(BUFFER_SECTORS * SECTOR).enumerate() {
            let sector = at + (i * BUFFER_SECTORS) as u64;
            let count = part.len().div_ceil(SECTOR) as u16;
            if !transfer(0x4200, sector, count) {
                return false;
            }
            // SAFETY: the BIOS has filled `count` sectors of the buffer, which is ours.
            part.copy_from_slice(unsafe {
                core::slice::from_raw_parts(BUFFER as *const u8, part.len())
            });
        }
        true
    }
}

impl Writable for Disk {
    fn write(&mut self, at: u64, sector: &[u8; SECTOR]) -> bool {
        // SAFETY: the buffer is ours, and has room for far more than a sector.
        unsafe { (BUFFER as *mut [u8; SECTOR]).write(*sector) };
        transfer(0x4300, at, 1)
    }
}

/// Has the BIOS move `count` sectors between the disk, from `sector`, and the buffer: `function` is
/// 0x4200 to read, 0x4300 to write.
fn transfer(function: u32, sector: u64, count: u16) -> bool {
    // SAFETY: the first stage put the drive's number there.
    let drive = unsafe { (BOOT_DRIVE as *const u8).read() };
    // The "disk address packet": its size, how many sectors, the memory (segment and offset), and
    // the first sector.
    let mut packet = [0u8; 16];
    packet[0] = 16;
    packet[2..4].copy_from_slice(&count.to_le_bytes());
    packet[6..8].copy_from_slice(&((BUFFER >> 4) as u16).to_le_bytes());
    packet[8..16].copy_from_slice(&sector.to_le_bytes());
    // (A stick may fail once and then not, as it wakes up.)
    (0..3).any(|_| {
        // SAFETY: this low memory is set aside for the packet, which the BIOS may change.
        unsafe { (PACKET as *mut [u8; 16]).write(packet) };
        let (edx, esi) = (u32::from(drive), PACKET as u32);
        let r = Registers { eax: function, edx, esi, ..Registers::default() };
        call(0x13, r).flags & CARRY == 0
    })
}

/// The boot disk's EFI system partition, where the systems are, under BIOS as under UEFI.
pub struct Boot(Volume<Disk>);

impl Boot {
    /// Finds it. `loader` is the first sector of the partition this loader is in, whose unique GUID
    /// is answered too (note 0027, section 4), all zero if it isn't known.
    pub fn open(loader: u64) -> Option<([u8; 16], Boot)> {
        let mut disk = Disk;
        let mut header = [0; SECTOR];
        disk.read(1, &mut header).then_some(())?;
        let entries = pages(MAX_ENTRIES_BYTES)?;
        disk.read(bootpart::gpt_entries_at(&header)?, entries).then_some(())?;
        let (first, sectors) = bootpart::efi_system_partition(&header, entries)?;
        let guid = bootpart::from_gpt(&header, entries, loader).unwrap_or([0; 16]);
        Some((guid, Boot(Volume::open(disk, first, sectors)?)))
    }

    /// Reads a file whole into pages of its own, if it is no larger than `most`.
    pub fn read(&mut self, path: &str, most: usize) -> Option<&'static [u8]> {
        self.0.read_file(path, most, pages)
    }
}

/// Pages for at least `bytes`.
fn pages(bytes: usize) -> Option<&'static mut [u8]> {
    let at = memory::alloc(bytes as u64)?;
    // SAFETY: just allocated, zeroed, ours, and never given back.
    Some(unsafe { core::slice::from_raw_parts_mut(at as *mut u8, bytes) })
}
