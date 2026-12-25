# 0004: Loaders and the boot disk

Status: Accepted · 29 October 2026 · Related: DESIGN.md section 5; D3; notes 0001 and 0003;
code: `boot/`

## The problem

PrettyBigRock has to start in three ways for milestone M1:
- UEFI on x86-64;
- UEFI on ARM64;
- BIOS on x86-64.

The Raspberry Pi's own start-up stage comes with milestone M10. Each loader has to produce
exactly the state in note 0003. They should share as much code as possible, so that the
state is produced the same way every time. The result should also be one disk image that
works on every machine, so a single USB stick can start any of them.

## The design

### One disk image for everything

The build tool makes `build/prettybigrock.img`: a GPT disk, with a protective MBR whose boot
code is the BIOS loader's first stage.

| Where | What |
|-------|------|
| Sector 0 | Protective MBR. Bytes 0–439 are the BIOS first stage. Bytes 432–439 hold the BIOS partition's first sector (`u32`) and the number of sectors of BIOS loader (`u16`), filled in by the build tool. |
| Sectors 1–33 | GPT header and partition table (and the backup copy at the end of the disk) |
| Partition 1 | **BIOS boot partition** (type `21686148-6449-6E6F-744E-656564454649`), 32 MiB. It holds the BIOS loader, then the payload (below). |
| Partition 2 | **EFI system partition** (type `C12A7328-F81F-11D2-BA4B-00A0C93EC93B`), 128 MiB, FAT32. |

The EFI system partition holds:
```
EFI/BOOT/BOOTX64.EFI       the UEFI loader for x86-64
EFI/BOOT/BOOTAA64.EFI      the UEFI loader for ARM64
PBR/x86_64/kernel.elf      the kernel for each architecture
PBR/aarch64/kernel.elf
PBR/cmdline.txt            the kernel command line (optional)
PBR/x86_64/ucode/  Intel's microcode files and licence, when built with them (note 0027)
```

The BIOS payload, starting at the first sector after the BIOS loader, is a 512-byte header
followed by the files it lists. The header is:
- the magic `"PBRPAYLD"`;
- a `u32` count of files;
- a `u32` total length of the payload in sectors, header included;
- then, from offset 16, per file, an entry of 48 bytes:
  - a `u32` offset in sectors from the header;
  - a `u32` length in bytes;
  - a 40-byte UTF-8 name, padded with zero bytes.

The names are `kernel.elf` and `cmdline.txt`, the same files as on the EFI system partition.

From M7, the header may also say where **microcode files** are (note 0027, section 1e): at
offset 448, a `u32` first sector of a table (from the header) and a `u32` number of entries,
both zero without them. The table and the files come after the payload's `total` sectors, so
the second stage doesn't copy them with the rest. Each table entry is 12 bytes: the CPUID
signature the file is for (masked with `0x0FFF0FFF`), its first sector (from the header) and
its length in bytes. The second stage runs CPUID, reads the table, and copies only the matching
file, to just after the payload; the third stage passes it on as the module `microcode`.

The FAT32 filesystem and the GPT are written by the build tool's own code, not by outside
tools.

### What's shared: `boot/common` (`pbr-boot-common`)

Everything that isn't firmware-specific is written once and tested on the host:
- **ELF loading**: reading the kernel's program headers, checking it's the right machine,
  and placing its segments.
- **The memory map**: converting firmware maps into note 0003's kinds, carving out the
  kernel, the framebuffers and the stub, sorting, merging neighbours, and rounding Usable
  regions inwards to 4 KiB.
- **Page tables** for x86-64 and AArch64, built from the memory map:
  - the kernel's segments, with their own permissions;
  - the direct map at `0xFFFF_8000_0000_0000`, with each region mapped by kind (RAM as normal
    memory, framebuffers as non-cacheable or write-combining memory, device memory as device
    memory, nothing else). Large pages are used where alignment allows;
  - an identity map of RAM, so the loader keeps running while it switches page tables.
- **Hardware description helpers**: checking the ACPI root pointer, finding ACPI tables (SPCR,
  for the serial console on Arm), and a small reader for device trees.
- **The hand-over**: the short piece of assembly per architecture that loads the page tables,
  sets up the registers note 0003 requires, and jumps to the kernel.

### The UEFI loader: `boot/uefi`

It's a UEFI application (Rust targets `x86_64-unknown-uefi` and `aarch64-unknown-uefi`), using
our own small definitions of the UEFI interfaces it needs. Its steps:
1. Find the volume it was loaded from, and read `PBR/<arch>/kernel.elf` and `PBR/cmdline.txt`.
2. Load the kernel into newly allocated pages.
3. Gather:
   - every screen's framebuffer (all Graphics Output Protocol handles, ignoring duplicates);
   - the ACPI, device tree and SMBIOS tables;
   - random bytes (the RNG protocol, then `RDRAND` on x86-64);
   - the time;
   - the serial console (COM1 on x86-64; the ACPI SPCR table or the device tree on ARM64).
4. Allocate everything the hand-over will need in advance: page-table memory, the stack, the
   boot information, and room for the memory map. After `ExitBootServices` nothing can be
   allocated.
5. Get the memory map, call `ExitBootServices`, then build the boot information and page
   tables, and hand over.

On ARM64, if the firmware left the processor at EL2, the loader installs the EL2 stub and
drops to EL1 as part of the hand-over (note 0003).

### The BIOS loader: `boot/bios`

There are three stages, all in one crate. The 16-bit and 32-bit parts are assembly inside the
Rust crate, so no separate assembler is needed.
1. **First stage** (the MBR, 440 bytes): reads the BIOS loader from the BIOS boot partition
   with the BIOS's extended disk reads, and jumps to it.
2. **Second stage** (16-bit, then 64-bit):
   - turns on the A20 line;
   - gets the memory map (`E820`);
   - chooses and sets a graphics mode (VESA BIOS Extensions; prefers the largest 32-bit
     mode up to 1920×1080, with the same choice logic as 1.x);
   - checks that 1 MiB and up, as far as the payload reaches, is one Usable range of the
     memory map, and stops with a message if not (note 0027, section 5);
   - copies the payload above 1 MiB through a buffer in low memory, then this processor's
     microcode file, if the payload has one;
   - reads the GPT's header and partition list, for the boot partition's GUID (note 0027,
     section 4);
   - builds temporary page tables identity-mapping the first 4 GiB, and switches to 64-bit
     mode.
3. **Third stage** (Rust): does what the UEFI loader does from step 2 onwards:
   - finds the ACPI root pointer and SMBIOS by scanning the BIOS areas;
   - reads the time from the CMOS clock;
   - takes randomness from `RDRAND`;
   - converts the `E820` map.

   It takes memory for page tables and the boot information from Usable memory above the
   payload, and records it as LoaderReclaimable.

### Testing

`cargo xtask qemu-test` boots the image four ways:
- x86-64 with UEFI (OVMF);
- x86-64 with BIOS (SeaBIOS);
- ARM64 with UEFI at EL1;
- ARM64 with UEFI at EL2 (`virtualization=on`, which tests the EL2 stub).

Each run watches the serial port for the kernel's start-up report, and fails if it doesn't
appear within the time limit. GitHub Actions runs this on every change.

## Alternatives considered

- **Separate images for BIOS and UEFI.** That's simpler to build, but one image that starts
  anywhere is far more useful on real hardware.
- **Reading the kernel from FAT in the BIOS loader.** It's tidier, but it needs a FAT reader in
  16-bit code. The BIOS boot partition is simpler and is what GRUB does.
- **An outside assembler (NASM) for the BIOS stages.** Rust's built-in assembler handles 16-bit
  code, so the build needs only Rust.

## Open questions

- Some old BIOSes only boot a disk with an "active" partition, which a protective MBR doesn't
  have. Roxy's doesn't need one (M7); note 0031 (section 1) says what to try on one that does.
- Secure Boot: the loaders aren't signed. Machines need Secure Boot turned off for now.

## Changes
- 26 December 2026, M8 stage 9: **the BIOS loader reads the system from the EFI system partition**, as
  UEFI does, instead of from a payload in its own partition (note 0042, Changes). The second stage no
  longer copies anything: it asks for the memory map, chooses the screen's mode and goes to 64-bit
  mode; Rust calls the BIOS from there, through `bios_call`, which goes back to 16-bit mode and
  forward again. What sections above say of the payload, its header and the microcode table no longer
  holds. The BIOS boot partition is 4 MiB, the EFI system partition 384 MiB.
- 26 December 2026, M8 stage 9: on the EFI system partition the system's files moved from `PBR/` to
  `PBR/A/`, beside a signed manifest the UEFI loader checks them against (note 0042, section 5).
- 29 October 2026: first version.
- 29 October 2026: built. The payload header gained its total length, so the second stage
  can copy it without understanding it.
- 7 November 2026, M5 stage 5: the BIOS boot partition grew from 8 MiB to 16 MiB. The debug
  kernel and start-up archive, with a second filesystem server, no longer fitted. The payload is
  copied to 1 MiB and up in one piece, so it now reaches 17 MiB at most.
- 13 November 2026, M6 stage 6: the BIOS boot partition grew from 16 MiB to 32 MiB: with the
  desktop app and the power service, the debug start-up archive passed 16 MiB. The payload now
  reaches 33 MiB at most, still far inside the test machines' 1 GiB.
- 22 November 2026, M6 stage 10b: the EFI system partition grew from 64 MiB to 96 MiB. It holds
  both architectures' kernels and start-up archives, and with the Welcome window (note 0024,
  section 6a) the two debug archives, about 31 MiB each, no longer fitted. The image is now
  130 MiB; the release's are mostly zeros, so its zip grows little.
- 26 November 2026, M7 stage 1a: the BIOS boot partition grew from 32 MiB to 64 MiB, for
  Intel's microcode files (note 0027, section 1e), so the images are 162 MiB. The partitions'
  and the disk's unique GUIDs are now made from the version rather than fixed (note 0031,
  section 1). The USB stick image, `prettybigrock-stick.img`, adds the system volume as a third
  partition (note 0031). The protective MBR stays unmarked, as the UEFI specification says.
- 26 November 2026, M7 Roxy visit 1a: Roxy's BIOS starts the image with the protective MBR
  unmarked, so the open question about the active mark is settled: neither it nor a hybrid MBR
  is needed for Roxy.
- 26 November 2026, M7 stage 1a: the UEFI loader chooses the screen's mode as the BIOS loader
  does: the largest by area with 32-bit pixels and a framebuffer, up to 1920x1080, instead of
  keeping the firmware's. Roxy's UEFI had left a small mode (QEMU's OVMF leaves 1280x800, now
  1920x1080). If no mode fits, or the firmware refuses, the screen stays as it was.
- 27 November 2026, M7 stage 1b (note 0027): the BIOS second stage checks the payload's
  destination against the memory map, reads the GPT for the boot partition's GUID, and reads
  only this processor's microcode file through a table after the payload (offset 448 of the
  header). The x86-64 loaders choose the serial console from `console=`, SPCR, then COM1. The
  UEFI loader passes the boot partition's GUID from its device path, and the microcode file
  `PBR/x86_64/ucode/<family>-<model>-<stepping>` if it is there.
- 17 December 2026, M8 stage 7: the EFI system partition grew from 96 MiB to 128 MiB. With the
  network service (note 0038) the two debug start-up archives with the tests, about 50 MiB each,
  and the kernels no longer fitted. The images are now 194 MiB; as before, the release's are
  mostly zeros.
