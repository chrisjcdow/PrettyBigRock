# PrettyBigRock development log

PrettyBigRock (originally FynbosOS) is developed by Chris together with Claude, Anthropic's AI model.
This log records what was built in each session and who did what.

## Session 1: 28 October 2026, from one prompt to a booting desktop (FynbosOS 1.0)

**The prompt (Chris):** "Could you write me an operating system that I could boot in a VM.
This OS should have a GUI. Try not to plagiarise too much."

**What Claude built, in about 24 minutes:**
- A two-stage boot loader that picks a VESA graphics mode and enters 32-bit protected mode
- A kernel with interrupts, timer, PS/2 keyboard and mouse, CMOS clock and ACPI power-off
- Double-buffered graphics, a hand-drawn 5x9 font, pixel-art icons and a mouse cursor
- A window manager with draggable windows, taskbar, start menu and desktop icons
- A procedurally drawn wallpaper of Table Mountain at sunset, tablecloth included
- Seven apps: Terminal, Notepad, Files, Calculator, Paint, Snake and About
- Disk images for QEMU, VirtualBox and VMware

Claude tested it in QEMU by scripting mouse and keyboard input and reading screenshots,
fixing a few things along the way (a hidden sun, a spiky cloud, Ctrl+Esc, scrollback).

**Chris:** booted it on Harriet (Windows 11 laptop) in QEMU, and decided to publish it on GitHub
and keep developing it together.

## Session 2: 28 October 2026, a new name (PrettyBigRock 1.1)

**Chris** chose to publish under GPL-3.0-or-later so the project stays open source, and started
rethinking the name. He'd wondered about "FynbOS", but "fynbos" is hard to search for and is
already a registered software trademark (the Fynbos Money app). Chris has a habit of pointing at
Table Mountain and saying "big rock" or "pretty rock", so he suggested **PrettyBigRock**.

**Claude:**
- Renamed the OS everywhere: boot loader, splash, start button and menu, About, Terminal
  (prompt is now `rock>`), crash and shutdown screens, docs, disk images and launcher
- Drew a new 16x16 pixel-art logo of Table Mountain with its tablecloth, the sun and the sea
- Replaced the protea in the Terminal's `fetch` output with coloured text art of the mountain
  (Chris spotted the leftover protea while test-booting before publishing)
- Hid an Easter egg in the Terminal for Chris and his wife, at Chris's request. It isn't in `help`.
- Kept the original FynbosOS 1.0 safe, as tag `fynbos-1.0` and as Chris's own copy

## Session 3: 28-29 October 2026, publishing, RockFS design, and PrettyBigRock on a tablet (1.2)

**Chris** published the repository on GitHub with releases for FynbosOS 1.0 and PrettyBigRock 1.1.
He chose to build PrettyBigRock's own filesystem, RockFS, rather than use FAT, and reviewed the
design with Claude over three drafts, asking what we might regret in the long run. His points led
to feature flags, 255-character names, safe saving, recorded name rules, a growable inode table,
partition support, 64-bit extents, and a clean failure when there isn't room to save safely.
Then he asked to run PrettyBigRock on Isaac, his Galaxy Tab S10+.

**Claude:**
- Wrote the RockFS spec (`docs/ROCKFS.md`, draft 3). It is not implemented yet.
- Added an absolute pointer driver (the VMware mouse protocol, supported by QEMU, VMware and
  the v86 emulator), with automatic fallback to the PS/2 mouse. QEMU no longer needs to capture
  the mouse, and on a touch screen your finger goes straight to where you touch.
- Built a browser player (`web/player.html`, `tools/mkweb.py`) that runs PrettyBigRock in the v86
  emulator, with touch as the mouse, an on-screen keyboard that copes with predictive text, and
  a row of extra keys. Tested on a simulated tablet; Chris confirmed it works on Isaac.

## Session 4: 29 October 2026, RockFS (1.3)

**Chris** asked Claude to build RockFS while he was at work, following the version 1 design
they had settled together the night before.

**Claude:**
- Wrote `tools/rockfs.py` first: an independent Python implementation of the spec, which is
  both the Windows/Linux/macOS tool for getting files in and out of a RockFS disk and a
  reference to test the OS against. Its own tests run thousands of random operations, a
  fragmented disk with a deep extent tree, a full disk, and 60 simulated power cuts.
- Added a memory allocator that can free memory, an ATA (IDE) disk driver with LBA48 and cache
  flushes, a RAM disk, and a write-through block cache.
- Wrote RockFS in the kernel (`kernel/rockfs.c`): finding volumes on MBR, GPT or whole disks,
  format, mount, the growable inode table, 64-bit extents and extent trees, copy-on-write
  saving, folders, names, rename, and check-and-repair.
- Compiled the kernel's RockFS as an ordinary program (`tools/hosttest/`) and checked it
  against the Python version both ways, plus 40 power cuts at random moments. This found one
  real bug: repairing a disk could overflow a buffer when it had to create `/lost+found`.
  It also showed that the space check was too cautious about very large files.
- Rebuilt the apps on the filesystem: Files has folders, New file, New folder, Rename and
  Delete; Notepad has Open, Save and Save as; Paint saves and opens .bmp pictures; the
  Terminal gained `cd`, `mkdir`, `cp`, `mv`, `disk`, `check` and `format`; small dialog boxes
  ask for names and confirm deletes.
- At start-up PrettyBigRock looks for a data disk. It offers to set up a blank one, checks
  and repairs one that wasn't shut down cleanly, and otherwise keeps files in memory.
  Shutting down or restarting marks the disk clean.
- Tested in QEMU: formatting, saving, restarting, pulling the plug mid-copy, a full disk,
  and swapping files with the Python tool. A picture drawn in Paint came out of the disk
  image as an ordinary .bmp.
- The Windows launcher now makes a 64 MB `data.img` the first time it runs.

## Session 5: 29 October 2026, planning PrettyBigRock 2

**Chris** said that if PrettyBigRock is to become a usable OS, it needs planning with a
long-term view, so that future problems are avoided as early as possible. Over the afternoon
the two of them settled the design:
- 64-bit, on x86-64 and ARM64, with portability to other processors designed in;
- UEFI and BIOS booting;
- a Rust microkernel;
- every program sandboxed with capabilities, managed by a sandbox manager (Chris's idea);
- a native PrettyBigRock interface with a POSIX layer on top ("we don't want to just make
  another Linux");
- multi-core and multi-threaded from the start;
- several filesystems;
- the GUI as a program rather than part of the kernel;
- real hardware;
- everything written ourselves;
- documentation first.

**Claude** wrote it all up as `docs/DESIGN.md` (the decisions, the reasons, and the open
questions) and `docs/ROADMAP.md` (the milestones, from an empty kernel to real hardware).

## Session 5, continued: milestone M0

**Chris** settled the open questions: a linking exception for the app libraries, so that
proprietary apps are possible; 1.x moving into `classic/`; the browser player staying on
1.x; and PrettyBigRock being general purpose. As a desktop that means web browsing, media,
personal documents, software development and music production; as a server, running what
Roxy runs today. He also asked for support for several screens.

**Claude:**
- Added those to the design (draft 2). The uses brought in real-time scheduling, room for
  virtual machines (for running Linux server software such as Docker), GPU-ready display
  buffers, and porting large software as a goal of the POSIX layer. They also extended the
  roadmap to M15.
- Moved the C system into `classic/`. It still builds a byte-identical image, and the
  cross-checks still pass.
- Started PrettyBigRock 2:
  - a Rust workspace, pinned to Rust 1.97.0;
  - the kernel with its architecture layer, building for x86-64 and ARM64;
  - `lib/bootinfo`, the boot information as code, with its layout checked at compile time;
  - `xtask`, the build tool (`build`, `check`, `test`, `ci`, `classic`, `doctor`);
  - a GitHub Actions workflow.
- Wrote the first design notes: the repository layout (0001), coding rules (0002), and the
  boot information with the machine's state at the kernel's entry point (0003).
- Claude's workspace can't download Rust's ready-built targets (static.rust-lang.org is
  blocked), so the build tool can also build Rust's core library from source. It used the
  `library/` folder at the exact 1.97.0 commit, from GitHub. Elsewhere, rustup's normal
  targets are used.

## Session 6: 29 October 2026, milestone M1 (booting)

**Chris** asked Claude to carry on with M1 while he was at work.

**Claude:**
- Wrote design note 0004, on the loaders and the boot disk. Fixed two things in note 0003
  found along the way: the kernel also gets the direct map's address in a register, and the
  EL2 stub's interface is now defined.
- Wrote `boot/common`, which every loader shares, with 14 tests on the host:
  - loading the kernel's ELF file;
  - building the memory map;
  - page tables for x86-64 and ARM64;
  - finding ACPI tables, and reading device trees;
  - the hand-over to the kernel, including dropping from EL2 to EL1 on ARM.
- Wrote the UEFI loader (`boot/uefi`), with our own definitions of the UEFI interfaces. It
  builds for x86-64 and ARM64 and finds every screen, the ACPI, device tree and SMBIOS
  tables, randomness, the time and the serial port.
- Wrote the BIOS loader (`boot/bios`):
  - a 16-bit first stage in the MBR;
  - a second stage that sets the memory map, the graphics mode and 64-bit mode;
  - a Rust third stage sharing everything else with the UEFI loader.

  It's all assembled by Rust itself, with no NASM.
- Gave the kernel its first output: a serial console (PL011 and 16550) and a text console on
  the screen in the 1.x font, plus a start-up report of what the loader handed over.
- Taught the build tool to make the boot disk image (GPT and FAT32 written by our own code,
  with a test that reads the files back) and to boot it in QEMU:
  - `cargo xtask run` starts it in a window;
  - `cargo xtask qemu-test` boots it four ways (x86-64 with UEFI and with BIOS, ARM64 with
    UEFI at EL1 and at EL2) and checks the report each time. GitHub Actions now does too.
- All four boot configurations worked first time, in debug and release builds.
- Added `run-prettybigrock.bat` for trying PrettyBigRock 2 in QEMU on Windows.

## Session 7: 29 October 2026, milestone M2 (the kernel core)

**Chris** got home and booted PrettyBigRock 2 on Harriet all three ways. He pushed
everything to GitHub, where the automatic checks passed first time, and published the v1.2
and v1.3 releases. Then he asked for M2.

**Claude:**
- Wrote design note 0005, on the kernel core, before the code.
- Moved the page-table, ACPI and device-tree code into `lib/platform`, shared by the loaders
  and the kernel, and added readers for ACPI's MADT, HPET, GTDT and FADT tables, with tests.
- Built the kernel core, on both architectures:
  - a physical page allocator;
  - the kernel's own page tables, with stacks behind guard pages and an area for device
    registers;
  - the heap, so the kernel can use `Box`, `Vec` and `Arc`;
  - per-core data;
  - locks, with a lock-order checker in debug builds;
  - the clock and a 1000 Hz timer on every core (HPET/TSC and the local APIC on x86-64,
    the generic timer and the GIC on ARM64);
  - exceptions;
  - starting the other cores: a real-mode trampoline and INIT-SIPI on x86-64, and PSCI with
    its own EL2-to-EL1 drop on ARM64;
  - a scheduler with a run queue per core, priorities, preemption, work stealing, sleep,
    join and wait queues.
- Added a self-test (`selftest` on the command line) and a second disk image that uses it.
  The boot tests now run it on every configuration, with 4 cores.
- Problems found along the way:
  - The lock-order checker caught the heap and page allocator taken in the wrong order, and
    a diagnostic list taking the heap.
  - Secondary ARM cores read their start-up record after turning the MMU on, when it was no
    longer mapped.
  - A thread could be moved to another core halfway through marking itself not preemptible.
  - On x86 without x2APIC, an interrupt in the middle of sending an inter-core interrupt
    could redirect it.
- Stress-tested the result by booting all four configurations 60 times in a row.

## Session 8: 31 October 2026, milestone M3 (capabilities, messages and the first programs)

**Chris** asked for M3, and to be walked through its key decisions one at a time before any
design notes or code, as for the overall design. He settled ten decisions:
- processes that hold the capability tables;
- 32-bit handles, rights, copies that can be revoked;
- memory budgets;
- endpoints with badges (rather than a private channel per client), plus the "last sender
  gone" signal, after asking whether we'd regret it and whether to build both;
- message sizes;
- memory objects, notifications and rings;
- the system page and the list of calls;
- the start-up archive and program files;
- the interface language;
- the licences.

He named the native library: asked what Table Mountain is made of, he chose **granite** for
the bedrock library, keeping **sandstone** for a later layer. He asked that tests stay small
but never at the cost of quality, since everything later is built on this.

**Claude:**
- Wrote design notes 0006 to 0009, which Chris accepted, and draft 3 of DESIGN.md. The
  licences changed from a linking exception to MPL-2.0 for `granite` and MIT for interfaces.
- Built host-tested libraries first:
  - the capability derivation tree (`lib/captree`), with model tests;
  - ELF reading for kernels and programs (`lib/elf`);
  - the start-up archive (`lib/archive`, with `tools/startarc.py` as an independent reader).
- Built the kernel side, on both architectures:
  - user mode, with SMEP, SMAP and PAN on all the time;
  - processes, capability tables, budgets, memory objects and address spaces;
  - endpoints with direct hand-over, replies, notifications;
  - the system page and the system calls;
  - a reaper that finishes ending processes;
  - loading the root program from the start-up archive, which both loaders now bring.
- Built **granite** (programs' start-up, system calls, handles, messages, memory, threads, a
  heap, the program loader, ring buffers) and PrettyBigRock's own Rust targets for programs.
- Built the **interface compiler** (`lib/interface-compiler`) and the generated code
  (`lib/interfaces`). `tools/pbi_check.py` independently works out every message's layout,
  and the two are compared on every test run.
- Added the **program self-test**: the root program runs `echo` and `probe` through:
  - messages and capabilities;
  - an interface's generated code;
  - isolation;
  - four kinds of fault;
  - revocation;
  - the last sender signal;
  - a crashing service;
  - budgets;
  - 1200 calls across 4 threads.

  It passes on all four boot configurations.
- Problems found along the way:
  - revoking was quadratic, so a model test took 4 minutes; it now takes 9 seconds;
  - the debug kernel outgrew the BIOS partition, so the disk now carries stripped files;
  - exiting threads leaked their process;
  - a lock check gave a false alarm;
  - two endpoint races, a deadlock and a lost deadline, were found in review and fixed
    before they could show up;
  - the interface test's exact-bytes check caught options being laid out differently from the
    note, before anything depended on it;
  - the budget check could be confused by earlier test programs still being torn down.
- Updated notes 0001, 0002 and 0007 to 0009 with what building taught us (for example,
  the kernel now copies through programs' mappings instead of switching SMAP off), and added
  `LICENSES/`.

## Session 9: 31 October to 2 November 2026, milestone M4 (devices and drivers)

**Chris** asked for M4, again with the key decisions walked through one at a time before any
design notes or code, and tests kept small but never at the cost of quality. There were eight:
how drivers get hardware access, DMA and the IOMMU, what the kernel keeps and what the device
manager does, how drivers are found and started, the driver framework and class interfaces,
crash and restart, handing over the screen, and the test plan. He asked Claude to go ahead as
it thought best, then approved notes 0010 to 0012 ("if you're happy with the notes, please
build"). Stages 1 to 4 were built with Claude Sonnet 5.5; Chris then switched to Claude Opus
5.5, which reviewed them and did stage 5.

**Claude:**
- Wrote notes 0010 (device access), 0011 (the device manager, drivers and interfaces) and 0012
  (crash and restart, and the tests). They say plainly that until an IOMMU is used, a driver
  for a DMA-capable device is contained when it crashes but not when it is hostile.
- **Stage 1, device access in the kernel:** device memory, interrupts and I/O ports as range
  capabilities (`lib/ranges`, host-tested against a model), DMA memory, I/O APICs and
  message-signalled interrupts on x86-64, GICv2 lines and the GICv2m frame on ARM64, interface
  version 1.1, the machine description, and the hardware misuse tests in `probe`.
- **Stage 2, the device manager and the first driver:** `lib/devices` (PCI configuration
  space, MSI-X, manifests, the device record, all tested with hostile inputs), `lib/virtio`
  (tested against a software device, including one that lies), `lib/driver`,
  `services/devmgr` and `virtio-blk`, with a block test on a generated test disk.
- **Stage 3, crash and restart, M4's "done when":** the device manager revokes, switches the
  device off, zeroes its DMA memory and restarts the driver, backing off and then giving up.
  The crash test crashes the disk driver four ways and stops it from outside, 20 more times to
  look for leaks, ten times under load, and four times quickly. Two kernel bugs turned up: a
  timed wait kept its timer (and a dead driver's whole budget) until its deadline, and emptied
  page tables were never freed.
- **Stage 4, the other drivers:** `virtio-input`, `framebuffer`, `ps2` and `serial16550`, the
  input, display and serial interfaces, key tables, and the device self-test. The test runner
  now types keys and moves the mouse through QEMU's control socket, and reads COM2's output
  from a file.
- **Stage 5, review and documents:**
  - all four configurations pass;
  - review found that the page-table fix freed tables before the TLB flush that made them
    unreachable, which real hardware with cached table walks could trip over; they're now
    freed after it;
  - the register bounds rule had no host tests, because `lib/driver` only builds for
    PrettyBigRock; it moved to `lib/devices` and is tested there;
  - added a Stress workflow for GitHub;
  - brought notes 0001, 0002 and 0005 to 0012, README and ROADMAP up to date.
- **The rare ARM crash.** During stage 3, one ARM boot in about 40 had panicked after the
  crash test, with its report cut off. Stage 5's stress runs caught it twice more:
  - the boot-test runner was taught to ask QEMU for every core's registers and stack when the
    kernel stops;
  - the dumps showed two cores running on the same kernel stack;
  - the cause was a race in the scheduler's wake-up protocol that could queue a thread twice;
  - a per-thread scheduling lock fixes it, and new debug checks catch any thread run on two
    cores at once;
  - with the race's windows deliberately widened, the old code failed within seconds and the
    fixed code passed.

## Session 10: 2 November 2026, milestone M5 (files and sandboxes)

**Chris** asked for M5, starting as earlier milestones did: design notes first (the file layer
and each app's file tree, the block cache, RockFS, the sandbox manager, manifests and users),
then the work broken into stages, with the plan shown to him before any code. He asked that
Claude Opus do the foundational and security-critical work itself (the notes, the file layer,
the block cache, the sandbox manager, manifests, users, and anything that hands out or checks
capabilities), and hand well-defined work that follows a pattern to Sonnet subagents (FAT32,
the text shell, porting RockFS once its design is settled, extra tests), with Haiku only for
trivial jobs such as summarising long test logs, reviewing everything against the tests before
it goes in. Comments are to be written for a reader who knows programming but is new to Rust
and OS internals. RockFS is to be cross-checked against `tools/rockfs.py` and tested with real
disks made by 1.3, including writing and reading back.

**Claude:**
- Added `CLAUDE.md`, the working rules every session reads first (who does which work, how
  subagents are briefed and reviewed, how to comment, building and testing), and the commenting
  rule to note 0002.
- Drafted notes 0013 to 0018:
  - 0013, kernel interface 1.2: replies that hand out a capability derived from the one the
    caller used (so revoking a folder revokes the files opened through it), watched badges (so a
    service is told when an object's last capability goes), tied processes (which end with
    their creator), and the wall clock for programs;
  - 0014, files: file and folder capabilities, two rights, `pbr.file`, durability (an atomic
    save on RockFS), and each program's file tree, kept in its own library;
  - 0015, storage: partitions, volumes, `pbr.storage`, and the shared block cache, with its
    ordering rules;
  - 0016, filesystems: RockFS in Rust with flushes where order matters, FAT32, and four layers
    of checks against `rockfs.py`, 1.3's own code, and a real disk made by booting 1.3;
  - 0017, users, a sandbox manager per session, app manifests and rules;
  - 0018, supervision (including the device manager's death and its DMA memory), the console
    and shell, the tests, and nine stages with who builds each.
- Chris accepted notes 0013 to 0018 ("happy for you to go ahead").
- **Stage 1, kernel interface 1.2** (Opus): watched badges (call 58 and receive kind 3), derived
  capabilities in replies, tied processes, and the wall clock in the system data page; their
  support in `granite` (`mint_watched`, `Event::Gone`, `CapSend::derived`, `Spawn::tied`,
  `time::wall_now`) and in generated code (`Reply::ok` takes `impl Into<OutCap<T>>`). The root
  program's new `kernel12` tests, with `echo`'s new DERIVE and GONE operations and `probe`'s
  `tied` mode, pass on all four configurations. Building it found that the system page's header
  still said interface 1.0 under the 1.1 kernel; it is now written from the kernel's one version
  constant. Notes 0007, 0008, 0013 and 0018 updated.
- **Stage 2, storage** (Opus): `lib/crc`; `lib/partition` (MBR, GPT with its backup, whole-disk
  volumes, identifying RockFS, FAT32 and empty volumes by their contents, damaged tables
  refused), host-tested with every kind of damage and random corruption; `lib/blockcache` (the
  shared cache, with note 0015's ordering rules), host-tested against a simulated disk with its
  own write cache; `services/storage`, serving `pbr.storage`, each volume's `pbr.block`, and
  `pbr.storage.debug` in self-test runs; three test disks made by the build tool and
  `tools/rockfs.py`; and the storage self-test, which passes on all four configurations,
  including a disk driver crashed underneath a volume in use. Building it corrected note 0015:
  partitions that don't start on a 4 KiB boundary do share cache pages, so flushing a volume
  writes every dirty page touching it. Deliberately breaking that rule showed the random cache
  test missed it, so a test aimed at shared pages was added. Not yet: filesystem servers, so
  volumes can't be opened or formatted (stages 3 to 5).
- **Stage 3, the file layer** (Opus): `lib/fs` (the `Filesystem` and `BlockDevice` traits every
  filesystem implements); `pbr.file`, `pbr.fs.host` and `pbr.fs.control`; `lib/fsserve`, the
  half of every filesystem server that deals with capabilities (the object table of watched
  badges, rights that only shrink, paths that only go down, derived capabilities in replies,
  records freed by gone notices, the last writer's close committing), host-tested with
  `memfs`, an in-memory filesystem, and a hostile client; `lib/filetree` (paths, the start-up
  format, finding which entry a path is in) and `lib/files` (each program's file tree and its
  API); `Spawn::file_tree` in `granite`. The root program's files self-test starts `memfs` and
  checks `pbr.file` end to end, that records return to their resting count, and that revoking a
  folder takes what was opened through it; `fileprobe`, started with a tree, checks every handle
  it holds was given to it, that walking its tree finds exactly what it was given, that no path
  (`..` included) gets out, that read-only stays read-only, and that it loses a folder revoked
  while it runs. All pass on all four configurations. Building it moved the program half out
  of `granite` into `lib/files` (the interface code is built on `granite`), and found that a
  tree's description arrives padded to a whole page. Notes 0001, 0014 and 0015 updated. Next:
  RockFS (stage 4a, Sonnet) and its server and the 1.3 data disk (stage 4b).
- **Stage 4a, RockFS in Rust** (Sonnet wrote `lib/rockfs`, `rockfs-rs` and the cross-checks;
  Opus reviewed them, wrote the power-cut tests and `classic-disk`). `lib/rockfs` implements
  ROCKFS.md version 1 behind `pbr_fs::Filesystem`, with a flush wherever order matters, 89 host
  tests including hostile images; `rockfs-rs` has `rockfs.py`'s commands plus `stress` and
  `verify`. Rust, Python and 1.3's C code read and check each other's volumes, including 25
  images cut off mid-write by the C code. The power-cut tests use a disk with a write cache
  that loses a random half of what wasn't flushed: 300 runs in every test (5,000 once), each
  checking the volume holds exactly what it did just before or just after the operation that
  was cut. They found a real gap: a crash while a rename replaced a file could leave that name
  pointing at nothing, because nothing said which of an item's two names a check keeps. Fixed
  in the code and in ROCKFS.md (renaming within a folder is one folder change; across folders
  the item's `parent` decides). Removing either the fix or the flush before an inode write
  makes the tests fail. `cargo xtask classic-disk` made `tests/data/classic-1.3.img.gz` by
  booting 1.3 in QEMU and typing at it: folders three deep, a 70-character name, `write`,
  `append`, `cp`, `mv`, `rm`, a Paint drawing in 28 extents and its copy, a restart and a
  clean shutdown. The Rust code reads it exactly as its manifest says. One of four attempts
  left an empty file in `/Fill` that no folder named (harmless, and repaired by every check);
  the cause in 1.3 wasn't found, and the disk kept checks clean. Next: stage 4b, the RockFS
  server and the boot test with this disk.
- **Stage 4b, the RockFS server** (Opus). `services/rockfs` joins `lib/rockfs` to
  `lib/fsserve`; the storage service now starts one for every RockFS volume, formats volumes in
  memory and empty disks (1.3's MBR layout), hands out root folders with `open`, and shuts down
  by having every server save its volume. The boot tests found two real bugs on the way: a
  deadline set once and used much later (deadlines are moments, not lengths), and a deadlock,
  with the storage service waiting for a server's answer while that server waited to write
  through it. The fix is a rule: the storage service never waits for a server; it signals a
  stop notification bound to the server's endpoint and carries on serving. The boot tests
  attach a fresh, writable copy of the disk 1.3 made: the root program finds every one of its
  35 folders and files exactly as 1.3 left them, changes six things, and shuts down; afterwards
  `rockfs.py` and 1.3's own code both find the disk clean, holding exactly what was expected.
  That is M5's second "done when". Next: stage 5, FAT32 (Sonnet).
- **Stage 5, FAT32** (Sonnet wrote `lib/fat` and `services/fat`; Opus reviewed them and did the
  storage wiring and boot tests). 105 host tests check `lib/fat` against Linux's own tools:
  it reads what `mkfs.fat` and `mtools` write, and what it writes passes `fsck.fat -n` and
  reads back the same with `mtools`. The storage service now serves every FAT32 volume; the
  boot tests read the file the build tool put on the USB test volume, write long and
  non-ASCII names, a folder and a 200 KB file, rename and move, and the runner checks the
  volume afterwards with `fsck.fat -n` and `mtools`. On the way: the build tool's FAT32 writer
  lacked the root folder's label entry (`fsck.fat` objected); the BIOS boot partition grew to
  16 MiB, since a second filesystem server made the debug payload too big; and the RockFS
  server's disk client had a deadline set once at start-up, so every call failed a minute
  later. That was the second deadline bug, so generated clients now also take a timeout
  counted from each call (`set_timeout_ms`), and long-lived clients use it. Next: stage 6,
  users, the sandbox manager and manifests (Opus).
- **Stage 6, users, the sandbox manager and manifests** (Opus). `lib/manifest` reads every
  plain-text settings file with one line reader (driver manifests moved onto it): app
  manifests, `users.txt`, rules files, and the decision of what an app is granted, host-tested
  with ordinary, hostile and randomly damaged files. `services/users` finds the system volume
  (the first RockFS volume with `System/users.txt`; without one, or with a damaged one, a
  volume in memory with an `owner`), and starts a sandbox manager per session with that user's
  tree: `/Home`, their rules at `/System/rules.txt` (read only) and, for administrators, every
  volume under `/Volumes`. `services/sandbox` reads the manifest and the rules at each launch,
  derives a capability of the app's own for each grant and each chosen file, starts the app
  tied to itself, and serves `list`, `grants`, `revoke` and `stop`. The boot test (the root
  program standing in for the shell) launches `tests/programs/sandboxed` from its manifest in
  two sessions, on a system volume the build tool prepares, and the app checks from the inside
  that it holds exactly what it was granted: M5's first "done when" at the level of real apps.
  Decisions the note left open are under its Changes (rules files that can't be read refuse
  every launch; trusted apps also get `pbr.sandbox` and `pbr.users`; `grants` pages). On the
  way: `granite` kept at most 64 start-up capabilities and silently dropped the rest, which a
  trusted app with many volumes would have hit; it now keeps them all. ARM's self-test now
  takes about 330 seconds in this workspace (the new test about 85 of them), so a boot test
  may take 600 seconds instead of 300. Next: stage 7, supervision (Opus).
- **Stage 7, supervision** (Opus). The restart policy moved to `lib/supervise`. The root
  program now supervises the device manager, the storage service and the users service from a
  thread of its own (`services/root/src/supervisor.rs`), serving `pbr.supervisor`: services
  find each other through `lookup`, and the device manager has its DMA memory kept with
  `keep` until the next device manager has switched every device it drives off and called
  `release_kept`. The storage service finds the device manager again after it restarts and
  restarts crashed filesystem servers; the users service finds the storage service again,
  notices lost volumes, and restarts sessions. Two things building it taught: the root program
  had kept a receiving copy of each service's endpoint, so clients would never have seen
  `PEER_GONE` (endpoints are now moved to the services); and a capability to anything a dead
  process made keeps its whole budget taken, so a device manager restart needs room for two
  device managers while the old one's DMA memory is kept (both in note 0018's Changes, the
  second also an open question). Drivers are now tied to the device manager. The new
  supervision self-test crashes the system volume's RockFS server, the storage service and the
  device manager in turn; each comes back with what depends on it, the files read back intact,
  and the kept DMA memory is released only after the new device manager has switched the
  devices off. Next: stage 8, the console and the shell (Sonnet, with Opus on the screen
  hand-over and review).
- **Stage 8, the console and the text shell** (Sonnet wrote `lib/font`, `lib/terminal`, the
  US layout, `services/console`, `lib/shell` and `apps/shell` from self-contained briefs; Opus
  did the screen hand-over, the wiring and test 8, and reviewed). The screen hand-over found
  that `Spawn::log` gave every child the kernel log with all rights, so any service, driver or
  filesystem server could have taken the screen; now only the display driver holds `CONTROL`,
  passed from the root program through the device manager, and it takes the screen when the
  console first asks for the framebuffer. The console is a fourth supervised service; the users
  service gives its terminal to the first administrator's session, whose sandbox manager starts
  the shell on it and starts it again when it ends. The shell has the commands of note 0018
  section 6 (without `check`, left for later), with its logic host-tested in `lib/shell`. Test
  8 types twenty commands into the shell through QEMU's control socket, checks every answer the
  console mirrors to the serial port, and then checks the system volume with the Python tool.
  Review fixes: a failed `choose` left a launch waiting for good, so a few failed `run`s
  blocked every later one (the caller's own oldest launch now makes room); and a shell started
  again while its predecessor's `read_line` waited would have been refused (a newer
  `read_line` now takes over). After `shutdown` the users service no longer takes the closed
  volumes for a crash. Boot tests may now take 1200 seconds: with the shell test, ARM's
  self-test (and x86's, under emulation on a busy 2-CPU machine) takes over 600. A normal boot
  was checked by hand on x86-64 (BIOS): the users service logs `owner` in with the terminal,
  the shell starts, and `whoami`, `help`, `ls /` and `df` typed through QEMU show on the screen.
  (The console's first look for devices can time out while the device manager is still
  starting drivers; its watcher finds them a moment later.) Next: stage 9, the final review of
  M5.
- **Stage 9, documents and review** (Opus; Chris switched the session from Sonnet to Opus for
  it). Read what M5 added since `856e031`, with most care for everything that hands out,
  derives, checks or revokes capabilities: kernel 1.2's derived replies, watched badges and
  tied processes; `lib/fsserve`, `lib/files` and `lib/filetree`; `lib/manifest`'s decision;
  the sandbox manager, the users service, the storage service's volume capabilities, the
  supervisor and the screen hand-over. Two things changed:
  - **every capability given to a client now carries a badge.** The supervisor's lookups for
    the device manager and the console, and the endpoint each driver hands the device manager,
    were unbadged copies that could be copied, and a copy of an unbadged capability can be
    minted with any badge: harmless today, since those services don't tell clients apart, but
    a hole the day one does (the console's terminal reaches apps granted it);
  - **`sync` needs the write right**, so a program that can only read a file can't make another
    program's half-finished save durable (which would break RockFS's atomic save in a crash).

  Questions it raised, for Chris, are in notes 0017 and 0018: the system volume is the first
  RockFS volume with `System/users.txt`, so a USB stick could be taken for it once there is USB
  storage (M7); the sandbox manager answers one request at a time, so a trusted program can
  hold it up or fill its prepared launches; and one client can use all of a filesystem
  server's records. `run-prettybigrock.bat` gained a virtio keyboard on ARM64, since QEMU's USB
  keyboard there is one PrettyBigRock can't read yet (untested: batch files can't run in this
  workspace). Every M5 note is marked built with what building taught, notes 0001, 0006, 0008
  and 0009 have M5's changes, and README and ROADMAP describe M5 as done. Both "done when"s are
  met, as note 0018's Changes says how: test 6 (an app checking from the inside that it holds
  exactly its grants) and test 4 (the disk 1.3 made, compared file by file, changed, and found
  clean afterwards by `rockfs.py` and 1.3's own code). `cargo xtask ci` passed on all four
  configurations with the review's fixes. **M5 is done**; the Stress workflow's results come
  from Chris.

## Session 13, continued: 9 November 2026, a hang the Stress workflow found

- GitHub's CI on `a7e8f09` and `db890a0` failed now and then, and the Stress workflow on
  `d1a274e` failed 9 of its 33 boots, on every configuration, always in the same place: after
  the shell test, the users service didn't finish ending. Here (2 CPUs) about 15 boots never
  failed; GitHub's runners have 4. The supervisor's report (`d1a274e`) showed users' own
  threads had stopped; a new kernel report in self-test boots (`89acee3`) showed users closed
  down, with no thread or tied process of it left anywhere, yet never complete.
- Cause, in kernel 1.2's tied processes: a tied child's link to its creator was weak. Closed
  down in the order users, a sandbox manager, then an app, the sandbox manager was freed while
  waiting for the app (nothing held it once users had been closed down), so the app's
  "complete" went nowhere and users waited for ever. The link is now strong until the child's
  end is complete (note 0013, Changes). GitHub's CI and Stress now also install `dosfstools` and
  `mtools`, which they lacked, so the FAT32 checks run there too.

## Session 14: 9 November 2026, milestone M6 (the desktop, 2.0 alpha): the design

- Chris asked for M6 to start, as M5 did, with the design: clone main (`9345496`), make the
  `m6` branch, read the M5 material, and propose the notes M6 needs, the questions he must
  decide (with recommendations), which of M5's open questions M6 should settle, and the stages
  with their tests and what "done when" means in practice. The plan is in the Project
  (`claude/m6-plan.md`).
- Chris agreed with every recommendation (Q1 to Q16): our own display protocol shaped so
  Wayland can be translated to it later (DESIGN.md Q8); title bars drawn by the display server;
  window buffers allocated by the display server; a system-wide display server with a
  per-session desktop app; the desktop by default, `text` for the console, falling back to it;
  `lib/draw` and `lib/window` beside `granite`, `lib/sandstone` the toolkit; bitmap fonts at 1×
  and 2×; 1.3's look; US, UK and US-International layouts; each app's own folder; power off and
  restart in M6 (PSCI on ARM64, a stopgap `\_S5` scan on x86-64 until M7); virtio-gpu with two
  screens on x86-64 UEFI and ARM64 EL2, the firmware's screen on the other two; a second,
  desktop boot per configuration; `2.0.0-alpha.1`; the clipboard in the display server; only
  Terminal and Files trusted.
- Opus drafted notes 0019 to 0026 from those answers. One detail differs from the plan's Q10 as
  written: an app's own folder is at `/Home/Apps/<app>`, the path the user sees, rather than
  `/App`, to keep note 0014's rule that the same paths mean the same thing (note 0024, section
  4). Next: walking through the notes with Chris; then stage 0.
- Chris accepted notes 0019 to 0026 the same evening without walking through them ("I'm sure
  your recommendations are all fine") and asked for stage 0. DESIGN.md's Q8 is marked settled
  (note 0022, section 12).

### Stage 0 (Opus)
- **QEMU set-ups** (note 0026, section 6): x86-64 UEFI and ARM64 EL2 now also have a virtio-gpu
  with two screens (`max_outputs=2`) and a virtio tablet tied to each screen (`display=gpu2,
  head=0|1`); ARM64 EL1 has a tablet on its `ramfb` screen; x86-64 BIOS keeps PS/2. The
  firmware's screen (standard VGA, `ramfb`) stays in every configuration until the display
  drivers of stage 2: tried by hand first, OVMF and the ARM firmware still hand the loader that
  screen (the kernel and the console draw on it as before), QEMU's `screendump` with `device`
  and `head` takes a picture of each virtio-gpu screen (showing the firmware's text, untouched),
  and the device manager lists the virtio-gpu as having no driver. The tablets are given after
  the virtio mouse, since M4's driver test uses the first virtio pointer; for now
  `virtio-input` takes a tablet for a mouse and ignores its positions (stage 2). `-no-reboot`
  was already there. `cargo xtask run` gained `--two-screens`.
  - Two things the first CI run found: M4's driver test expected exactly two virtio input
    devices (it now tells QEMU's tablets apart by name and expects them on top, at most two;
    stage 2 gives tablets a kind of their own); and on ARM64 EL1 a tablet tied to the same
    screen as the virtio mouse took the mouse's button events (QEMU sends a screen's buttons to
    the last device tied to it), so there the tablet isn't tied to a screen.
- **Driver start-up in a release build** (M5's leftover): one normal boot each, 4 cores, the
  time from a driver's start to its `ready`, as the device manager logs it:

  | | debug | release |
  |--|-------|---------|
  | x86-64 UEFI (`virtio-input` ×2, `ps2`, `framebuffer`) | 1189 to 1370 ms | 12 to 41 ms |
  | ARM64 UEFI (`virtio-blk`, `virtio-input` ×2, `framebuffer`) | 79 to 863 ms | 12 to 28 ms |

  So the second or so that drivers take in test boots is unoptimised code under emulation, not
  something a real start would see; nothing to fix. (The console's first look for devices,
  which times out in debug boots, won't in release ones.)
- **Drawing optimised in test builds**: `lib/font` and `lib/terminal` get `opt-level = 2` in the
  dev profile (debug assertions stay on); `lib/draw`, the display server and the display drivers
  join as they are written.
- `cargo xtask ci` passed on all four configurations (the last runner change, which only
  touches ARM64 EL1, with both ARM64 boots, check and the host tests run again). The whole run
  took **23 minutes** here, not M5's 55: this time the machine was less busy, and the console's
  drawing is now optimised. CLAUDE.md says "about 25 to 55 minutes".

### Stage 1: kernel interface 1.3 (10 November 2026)
- Built by the session's model (Claude Fable 5.2, which Chris switched to), as CLAUDE.md asks
  for kernel work to be done by the main model itself, not a subagent.
- **Receiver watches** (`endpoint_watch_receiver`, call 59): each endpoint keeps a list of
  (capability node, notification, bits, charge), emptied and signalled when its last receiving
  capability goes. The hook that already runs when a capability leaves a table removes that
  capability's watch, which covers closing, revoking, moving and a process ending in one place.
- **The machine capability** (object type 12, right `POWER`, root's role 13) and
  `machine_power` (call 100): `kernel/src/power.rs` decides refusals, stops the other cores
  (counting them as they stop, 100 ms at most), then the architecture does it: PSCI on ARM64;
  on x86-64 the FADT's reset register (new in `lib/platform`, host-tested), port `0xCF9`, the
  keyboard controller, a triple fault. Turning a PC off answers `NOT_SUPPORTED` (the power
  service's job, stage 6).
- `granite`: `Endpoint::watch_receiver`, `machine::{Machine, Power}`, version 1.3.
- **Tests** (`services/root/src/kernel13.rs`, in the program self-test on all four
  configurations): the watch firing when the last receiver is closed, revoked, or its process
  ends, and at once on an endpoint with none; not firing early; its charge taken and given back;
  replacing; three clients; removed with its capability (closed, revoked, moved through the echo
  service and back); a waiting call failing with `PeerGone` as it fires; through a notification
  bound to an endpoint. The machine capability: its type and rights, and every refusal.
- **The self-test now ends by restarting the machine.** After `Program self-test passed` the
  root program calls `machine_power`; QEMU (`-no-reboot`) exits, and the runner accepts the boot
  only if the kernel logged `Restarting` and QEMU's `SHUTDOWN` event says `guest-reset`. So the
  kernel's old last line, the root program "exited with status 0", is no longer expected.
- Two mistakes in the new tests, found by running them (a leftover capability that could still
  receive; a revoke through a capability without the revoke right). QEMU itself crashed
  (SIGSEGV) once on x86-64 UEFI, just after the device manager started, as in session 11; the
  rerun passed. Worth watching now that those configurations have more devices.
- `cargo xtask ci` passed on all four configurations (36 minutes).
- **Stress after stage 1** (10 to 11 November): the first run on `e8eccf0` failed 1 boot of 120.
  ARM64 EL1, in the supervision test: the storage service was killed and started again
  ("supervisor: storage started again (1 restarts)"), and then nothing at all was printed for
  17 minutes, by the new storage service or anything else, until the runner's time limit. Two
  cores were in the kernel with interrupts on; two were idle. Every wait in the storage
  service's start has a time limit and says so when it runs out, so the silence points at the
  kernel, not at storage. The services involved don't use the new calls, and the stage 1
  changes to `endpoint.rs` and `caps.rs` were read again without finding anything that could
  loop, but that doesn't clear them.
  - The dump couldn't be read: the kernel GitHub builds isn't the same as the one built here
    (its loader reports 860 KiB against 1200 KiB here, cause not yet known), so its addresses
    can't be matched afterwards, and artifacts can't be downloaded from this workspace.
  - So the runner now names the kernel function for every address in a hung boot's registers
    and stacks, from the symbol table of the kernel it booted (`xtask/src/symbols.rs`, host
    tests; demangled when `llvm-cxxfilt` or `rustfilt` is there). `8443d13`; `cargo xtask ci`
    passed on all four (41 minutes).
  - Then: Stress on `m6` at `8443d13`, 120 boots, all passed; Stress on `m5` (`9345496`) as a
    comparison, 120 boots, all passed; 12 ARM64 boots here, all passed. So it is 1 hang in 252
    boots with stage 1 and none in 240 without (120 now, 120 on 9 November): too few to say
    whether stage 1 brought it or only met it. **Unexplained.** The next time it happens the
    log will say where each core is.

### Stage 2: screens (11 November 2026)

Built by the session's model (Fable 5.2), with two pieces by Sonnet subagents to written
briefs, both reviewed in full: the virtio-gpu driver and tablets in the virtio-input driver.

- **`pbr.display` version 2** (note 0020): screens with modes; `take`, which answers with a
  capability of its own that the drawing calls must come through; buffers the driver makes;
  `present` with the rectangles that changed; a notification when the picture is on the screen.
  The draft note had no way to tell the taker from any other client; building found that at
  once, and the taker's capability (derived, badged, watched) is the fix.
- **The rules are in `lib/devices/src/display.rs`**, tested on the host: who the taker is,
  which buffers exist, one picture at a time for each screen, rectangles inside the buffer,
  the pixel conversions, and the checked row spans the framebuffer driver copies by.
  `lib/driver/src/display.rs` answers the interface for any driver that implements `Backend`.
- **The framebuffer driver** makes buffers of ordinary memory and copies presented rectangles
  to the screen, converting to its format, so screens of three bytes a pixel work (M5's open
  question). **The console** draws in a buffer and presents the rows that changed.
- **Display buffers are DMA memory of their own**: a manifest key `buffers COUNT SIZE`, kept
  (zeroed) across a driver's restart; the kernel's limit on one piece of DMA memory is 16 MiB.
  Along the way: a driver's ordinary DMA memory is now handed over as a copy of the kept
  original, so revoking the driver's access no longer takes the supervisor's copy too.
- **The virtio-gpu driver** (subagent): two-dimensional, any number of screens, EDID, screens
  plugged in and out. It passed its first boot: every picture on both screens matched.
- **Tablets** (subagent): a virtio device with absolute axes is a tablet; `EVENT_POSITION`.
  The brief was wrong about where y goes in a 16-byte event (the subagent caught it): both
  coordinates are packed into `value`.
- **Tests.** The display self-test shows pictures on every screen and the runner compares
  QEMU's screenshots with them, pixel for pixel: a whole pattern while the kernel prints; one
  changed rectangle; a new client after the driver crashed; and on the virtio-gpu, both
  screens after the second was unplugged and plugged in again. The runner plugs that screen
  by being a VNC client (`xtask/src/vnc.rs`), since QEMU has no command for it. Each tablet is
  pointed with and must report exactly that place.
- **The UEFI and EL2 test machines now have only the virtio-gpu.** Test machines have 1 GiB
  (note 0026's Changes says why).
- **Two bugs found outside stage 2:**
  - *ARM64 at EL2 under newer firmware.* Chris ran the stress script on Impala (QEMU 10.2,
    EDK2 2025.11) and the EL2 boot stopped before the kernel's first line. His register dump
    showed the loader faulting for ever at its write to `HCR_EL2`: that firmware hands over
    with `E2H` on, which makes EL1 register names used at EL2 reach EL2's registers, so the
    loader was reprogramming EL2. Fixed in the loader and for the other cores (`dc6a364`;
    note 0003). Chris confirmed the boot on Impala.
  - *Storage giving up on a disk.* Stress on `7ec222c` failed 1 boot of 120 (ARM64 EL2): after
    the device manager was restarted, the storage service gave up reopening a disk on the
    first unexpected error, and the next write answered `DiskError`. It now retries anything
    but "disabled" for the 30 seconds already allowed (`5d92be4`).
  - The 17-minute hang of 10 November is still unexplained.

## Session 15: 12 November 2026, M6 stage 3 (`lib/draw`)

Chris asked for stage 3 as note 0026 defines it, with the same rules as before. Built by the
session's model (Claude Fable 5.2) with four pieces by Sonnet subagents, each to a written
brief, each reviewed in full.

- **The core, written first** (`lib/draw`: `canvas.rs`, `colour.rs`, `geometry.rs`,
  `damage.rs`): a canvas over `Bgrx` pixels with a clip, a scale and sub-canvases; colours
  mixed with exact rounding; rectangles that can't overflow; the list of changed rectangles.
  The subagents built on its few internal calls (a clipped row, a clipped run, "this
  rectangle changed"), which is what keeps every drawing call inside the clip.
- **`lib/testpng`** (subagent): reference pictures as uncompressed PNG files, read and
  written with our own code, cross-checked against Python's `zlib`. It passed review as
  written.
- **The font** (subagent): the 5 × 11 cell and 239 new characters, drawn as text in
  `lib/font/glyphs.txt`, with tests that every accented letter keeps its base letter's dots
  and that no two characters look alike by accident. Reviewed as pictures; ten glyphs redrawn
  (`Ð`, `Đ`, `ß`, `ð`, `ď`, `Ĳ` and the four curly quotes). The kernel's console and
  `lib/terminal` now use the 11 rows as the whole line.
- **Shapes, lines and flood fill** (subagent), **pictures and text** (subagent), side by
  side in the same checkout on separate files. Each rule is written twice: in the library,
  worked out a row at a time, and in the tests as a per-pixel model; they agree on tens of
  thousands of generated cases. The shapes subagent found a mistake in its brief (the
  shadow's square root must round up, or a few pixels outside each corner get full strength)
  and a faster thin line than asked for (where Bresenham's walk is after *k* steps has a
  closed form, so a line of any length costs only its visible part).
- **20 reference pictures** in `tests/pictures/draw/`, each at 1× and 2×, each looked at:
  rectangles, shapes, gradients, shadows, lines, flood fill, pictures, every glyph of the
  font, text styles, and `look-*`: a window as 1.3 drew it, made with the new calls.
- **What building changed in the notes** is in note 0023's Changes: a canvas is always
  solid; no anti-aliasing; smooth scaling by area; damage joined only when cheap; the font's
  extra punctuation; no heading font yet (sizes 2 and 3 and bold, as 1.3 had), left for Chris
  to judge when the desktop is on screen.
- `lib/draw` is also checked with Clippy for the programs' targets (it is in the build
  tool's list), since no program uses it until stage 5.
- **A flaw in the kernel's own self-test, found by the stage's first CI run.** One ARM64 EL1
  boot failed with "heap: 32 bytes not returned". The heap test (M2) compared the kernel
  heap's bytes in use before and after its own work, but other kernel threads use the heap
  meanwhile: since 9 November a thread wakes every second to watch for slow process ends, and
  a timer tick makes a short list of the threads to wake. The test now tries up to three
  times (a real leak shows every time). Nothing to do with drawing; the other three
  configurations passed that run.
- `cargo xtask ci` passed on all four configurations with that fix (about 55 minutes here);
  GitHub's CI passed on the same commit (`8a6273d`), and Stress was started on it (run
  43206630132), since the font's cell and the self-test both run at every boot. Last
  session's Stress run on `2de1a6c` (43072806182) had passed.

## Session 16: 12 and 13 November 2026, M6 stage 4 (the input service)

- **Stress on stage 3** (run 43206630132, `8a6273d`): 119 of 120 boots passed. The one that
  failed (ARM64 EL1) was the block test giving up on finding its disk: its 30 seconds were
  counted from before the device manager had finished starting, and the device manager's
  first answer took nearly all of them. They now count from that answer (`70e2b3c`). Not a
  hang, and nothing to do with stage 3. Timing that boot showed why the device manager was
  so slow: it checks the start-up archive's checksum over tens of megabytes, unoptimised and
  emulated. `lib/archive` is now built optimised in test builds (`e63c1f5`); drivers report
  running in under a second where they took 2 to 4.
- **New key codes** in `pbr.input`: the keypad, the locks, Print Screen, Pause, Menu, the key
  beside the left Shift, and a sideways wheel. The PS/2 decoder reads Pause's and Print
  Screen's sequences; the keypad's Enter is its own key.
- **`lib/keymap` and three layouts** (`us`, `gb`, `us-intl`), by a Sonnet subagent to a brief
  (it stopped once on a usage limit and was resumed from where it was). I read the library
  and the layouts in full. M5's US table moved out of `lib/devices` into the test that checks
  `us.kbd` against it, key by key. Layout files have their own reader: keys type `#`.
- **`pbr.seat` and `lib/seat`**: the seat's 32-byte events, the merge (modifiers per
  keyboard, Caps Lock and Num Lock for the seat, one dead key waiting for the seat), repeats
  made in one place (half a second, then 30 a second; one key at a time; modifiers don't
  interrupt), and the full-ring rule (drop, count, then a lost event, a reset and what is
  still held). A key still held after a reset is reported as `VALUE_HELD`, not as a press.
  All host-tested, with a clock the tests move.
- **`services/input`**: a watcher thread finds input devices through the device manager and
  opens each (taking it from whoever had it); a reader thread per device; the main thread owns
  the seat and serves `pbr.seat`. `take` revokes the previous consumer's ring and doorbell.
  Badges decide who may do what, and the root program's lookup table decides who gets which
  badge: the console is a consumer, the users service may only set the layout.
- **The console takes the seat** instead of opening keyboards, and hears through a receiver
  watch when the input service goes. `lib/terminal` keeps every character the font has.
- **Settings** (note 0024, section 5, built early): `lib/manifest`'s `settings` module,
  `pbr.users.settings` and `set`, the shell's `settings` and `set KEY VALUE`. The users
  service tells the input service the layout of the user at the keyboard, and again after
  the input service is restarted.
- **Boot tests**: `services/root/src/seattest.rs` (who may do what, a second taker, a key held
  while its keyboard's driver crashes, tablets) and nine more lines in the shell test: the
  settings, a line typed with UK keys, the input service crashed under the console, a line
  typed with US-international dead keys. The runner can now name keys (`{S-3}`, `{G-e}`).
- What building changed in the notes: note 0021's Changes (dead keys exactly, `VALUE_HELD`,
  who may call what, which user's layout), note 0024's and note 0018's.
- `cargo xtask ci` passed on all four configurations here; GitHub's CI passed on `7cac756` and
  `dbddfbf`, and Stress on `7cac756` (run 43375338616) passed all 120 boots.

## Session 17: 13 November 2026, M6 stage 5 (the display server)

Chris asked for stage 5 as note 0026 defines it, with the same rules. Built by the session's
model (Claude Opus 5.5), with two pieces by Sonnet subagents, each to a written brief, each
reviewed in full.

- **The interfaces** (`pbr.window`, `pbr.display.sessions`, `pbr.display.session`), as note
  0022 has them, with three changes found while building (note 0022, Changes): `events` takes
  the app's own notification as its doorbell; a key's second character has the value 4, since
  3 is the seat's "still held"; and sessions are activated by number, since a service can't
  tell which of its own capabilities it has been passed back.
- **`lib/compositor`**, the display server's rules as a host-tested library, written first:
  the space of screens (default arrangement, 2x from 180 dots per inch, a screen going and
  coming back to its remembered place, mirroring, rotation, a tablet's surface mapped onto its
  screen); sessions, clients and windows with every check on what a client asks (which kinds
  each flag allows, parents of its own, serials and their one-second life, configure and
  buffer exchanges, frames held and released, 32 windows and 96 MiB); stacking and the focus
  (who may take it, modal dialogs and system windows over others blocking input, minimising,
  Alt+Tab); input routing (keys only to the focused window, releases where presses went, the
  keys the server keeps, the pointer to the window under it or the one pressed in, moving and
  resizing by the decorations, the window menu); pings and "not responding"; the clipboard;
  and the description lines. 28 rules tests, a hostile client among them.
- **Drawing** (Sonnet subagent): decorations in 1.3's style (focused, unfocused, system,
  trusted, maximised, pressed), the pointer's shapes, the window menu, the farewell, and
  composing a screen straight, turned or mirroring, only where it changed. Ten reference
  pictures in `tests/pictures/compositor`, each looked at. Review moved the menu's shadow into
  `decor` (closing a menu left its shadow behind) and raised the narrowest decorated window to
  160 pixels, so the "trusted" mark always fits.
- **`services/display`**: one endpoint serving all three interfaces by badge; derived, watched
  capabilities for sessions and apps; window buffers made in its own budget and lent; a ring
  of events per client; each screen composed at most 60 times a second where it changed; a
  watcher thread for displays and the seat, a seat thread and a done thread per display.
- **`lib/window`, `wintest` and `windowprobe`** (Sonnet subagent): the client half, a
  well-behaved test window that logs what it is sent (and a test desktop), and the hostile app,
  which tries 31 things and is refused each.
- **The desktop boot** runs from this stage: a third disk image with `desktoptest`; the root
  program stands in for the users service and the sandbox manager until stage 6; the runner
  (`xtask/src/desktop.rs`) drives the machine through QEMU's control socket and reads the
  display server's description. It checks the windows' colours on the screens, the focus,
  typing, the clipboard between two apps, a window dragged onto the 2x screen and redrawn at
  2x, the second screen unplugged and plugged in again, mirroring and the start menu key, the
  close button, a hung app marked not responding while another carries on, the hostile app,
  Ctrl+W, and the display server crashed and started again.
- **Found on the way**, by the desktop boot:
  - the display server's watcher counted "not ready yet" as a failure, so a framebuffer driver
    that took more than five seconds to start (BIOS, emulated: about ten) was given up on;
  - the display server calls its drivers from its main thread, so while the BIOS framebuffer
    was being set up an app's call waited longer than `lib/window`'s five seconds; apps now
    wait thirty (note 0022, Changes, says why that is acceptable for now);
  - QEMU drops input sent to a virtio device whose driver isn't listening yet: the runner now
    waits until the input service uses the keyboard and mouse and the display server knows the
    tablets;
  - a window opened more than two seconds after its launch rightly doesn't take the focus,
    and on the slow BIOS machine Beta didn't: the runner doesn't rely on it (the host tests
    check the rule).
- `cargo xtask ci` passed on all four configurations, both boots each, in about 30 minutes
  here; GitHub's CI passed on `6ebaed1`.
- **Stress found a kernel deadlock** (run 43415528657, on `950cfde`): four of the 30 runs
  hung in the self-test boot, on x86-64 BIOS and UEFI and on ARM64 UEFI, all the same way.
  The runner's dump named it at once: one core in `Endpoint::call` waiting for a capability
  table's lock (checking its capability is `still_held`, which it does under the endpoint's
  lock), another in `Endpoint::cap_removed` waiting for that endpoint's lock, reached from
  `caps::give` moving a capability in a message. `give` called `removed` inside
  `if let Ok(old) = from.table.lock().remove(h) { … }`, and a guard made in an `if let`'s
  condition lives until the end of its block, so the table's lock was still held: the
  opposite order. `close` and `revoke` already let it go first. Fixed (`663c47a`), and note
  0006 now states the order: an object's lock, then a table's; objects are told about added
  and removed capabilities only after the table's lock is let go. Nothing else in the kernel
  holds a table's lock into an object's hook. It may well also have been the unexplained ARM64
  EL1 hang of 10 November. `cargo xtask ci` passed with the fix; Stress was started again
  on it (run 43425586508).
- **Stress on the fix** (run 43425586508, `663c47a`): 28 of 30 runs passed, each run both
  boots on all four configurations; no hangs (four in the run before the fix). The two
  failures:
  - QEMU itself crashed (SIGSEGV) on x86-64 UEFI while the firmware was still looking for the
    disk, before the loader ran, as in sessions 11 and 14.
  - ARM64 EL2 self-test: after the device self-test crashed `virtio-gpu` on purpose, the new
    driver took 11.4 seconds to tell the device manager it was ready (1.4 s on its first
    start, under a second after a crash in every other run), past the test's 5-second limit.
    The driver did come back and worked. Nothing found explains it: the device manager
    answers `ready` on a thread of its own, and the driver's own waits are a second at most.
    That it is about 10 s more than usual suggests a time-out somewhere, but a starved runner
    explains it as well. **Left open**; if it comes back, the device manager's and driver's
    threads at that moment are what to look at.

## Session 18: 13 and 14 November 2026, M6 stage 6 (the session's desktop)

Chris asked for stage 6 as note 0026 defines it, with the same rules. Built by the session's
model (Claude Opus 5.5); the desktop's drawing by a Sonnet subagent to a written brief, reviewed
(its pictures looked at). Paused overnight for Chris's usage limit; carried on the next morning.

- **Manifests** (`lib/manifest`): the keys `windows`, `data`, `picker`, `sysinfo`, `system`,
  `desktop`, `sandbox view`, `hidden`, `icon`, `opens`; rules about `data`; `decide` refuses an
  app that isn't a system app but asks for `system`, `desktop` or `sandbox view`.
- **The sandbox manager**: `pbr.sandbox` capabilities badged with what their holder may do
  (trusted apps, the desktop, the permissions viewer, the picker), watched so that a caller's
  launches go with it; `cancel`, `details`, `apps`; 4 waiting launches per caller and 16 in
  all; a chosen capability's server asked on a helper thread with a 2-second limit, its
  `choose` answered later; each app's windows through its own copy of the session's display
  capability, revoked when it is stopped; apps' own folders, `/Home/Apps/APP`; the desktop kept
  running as the shell is.
- **The users service**: a display session for the user at the screen, shown at once; a
  limited `pbr.users` for the desktop; receiver watches instead of a look every 500 ms;
  `power_off` and `restart`; the console's terminal when there is no display server.
- **The power service** and its parts from the root program; `lib/platform`'s FADT and table
  helpers, and the `_S5_` scan as a stopgap in a file of its own (`s5.rs`).
- **The root program**: the desktop is the default; `text` starts the console instead; the
  console is started in the display server's place if that is given up on; `lookup` answers
  `Stopped` for a service not running in this boot.
- **The display server**: the start-menu key comes with a serial, so the desktop can open its
  menu as a popup of its panel; the "turn it off now" screen; the window menu described with its
  rows.
- **The desktop** (`apps/desktop`, `lib/desktop`): 1.3's wallpaper, icons, taskbar and start
  menu; `screens.txt`; the clock in the user's time zone; launching through the sandbox
  manager; Stop from a window's menu; Restart and Shut down. The shell gains `poweroff` and
  `reboot`.
- **Tests**: `desktopparts.rs` in the self-test (apps' own folders and `deny APP data`, every
  operation through each kind of capability, the limits and `cancel`, a chosen capability that
  never answers, a setting read back, the power service for the users service alone; all passed
  first time). The desktop boot is now three boots (note 0024, Changes): the real desktop with
  stage 5's steps, the start menu, Stop and falling back to the shell, which restarts; the same
  disks again, then Shut down from the start menu; and `text`, then `poweroff`.

Found on the way:
- The taskbar first appeared at the top: a panel's edge is 2 for the bottom, not `pbr.window`'s
  resize `Edge` value.
- The hostile test app's clipboard checks assumed its window didn't have the focus; launched
  as the user's now, it would, so it waits 2.5 s before opening it.
- Sessions ran out of memory with the real desktop and four test apps: 48 MiB now. Restarting a
  session straight after stopping the old one also failed for memory (the old one's budget
  comes back only once it has ended): the users service now waits for it, and retries rather
  than losing the session.
- The power service didn't start: the root program sliced its I/O ports and tables with only
  the rights to pass on, not the rights to pass them on with.
- The debug start-up archive passed 16 MiB: the BIOS boot partition is 32 MiB now (note 0004).
- Stress 43492390969 (on `b36eaaa`): 28 of 30 runs passed; the two failures were the runner
  reading the start menu's places before the desktop had written them all (fixed). No QEMU
  crashes there. Here (QEMU 8.2.2) QEMU crashed with SIGSEGV on x86-64 UEFI in 4 of about 9
  boots in session 18, early, in both kinds of boot: more often than before. **Left open**:
  Stress's QEMU doesn't show it, so it may be this workspace's QEMU.

Chris's questions: the heading font (pictures sent; size 2 until he chooses). A lock-order
checker for plain `SpinLock`s: worth adding before M7, which brings more drivers and more
locks. The `IrqSpinLock` checker's levels and per-core record already exist; plain spin locks
(21 places) would need levels for the object locks (endpoints, notifications, capability
tables, processes, address spaces...), a rule for the few places two locks of one kind are held
together, and the check in debug builds only. About half a session, most of it settling the real
order. The virtio-gpu 11.4 s restart wasn't seen again.

## Session 19: 14 November 2026, M6 stage 7 (sandstone)

Chris asked for stage 7 as note 0026 defines it: sandstone's widgets, the test harness and a
gallery test program, with the core written first by the session's model (Claude Opus 5.5) and
the widgets by Sonnet subagents, one group per brief, each reviewed with its pictures.

- **The core** (`lib/sandstone`): the `App` trait (view and update, with optional title, start,
  shortcuts, close request, clipboard and notification hooks, and other windows); elements as
  widgets behind a `Widget` trait, with `Element::map`; the state tree, matched by kind and
  place or id; layout by limits (`Shrink`, `Fill`, `Portion`, `Fixed`; rows, columns, grids,
  panels); Tab order, shortcuts by character, Enter and Escape for default and cancel buttons;
  popups as windows whose contents their owner gives; sandstone's own dialogs (message,
  question, a line to type); drawing only what changed, by comparing each widget's *look* with
  the last view's; the theme (1.3's), with the heading style one setting the desktop's start
  menu uses too; `Image` for icons; `Event::Resized`; the scroll bar.
- **The harness** (`sandstone::testing`): an app run against a pretend display server (configure
  events, focus, popups only after a recent press, the clipboard only with the last press's
  serial), driven by clicks, keys, the wheel and Shift+clicks, with reference pictures; after
  every step it draws each window whole and compares it with what drawing only the changes
  left, which catches a widget whose look misses something.
- **The widgets**, to six briefs: Icon, IconButton, ToggleButton and CheckBox; TextField (and
  the dialogs' line to type); TextEditor with its `Content` (lines, undo, find); Scroll and
  List; MenuBar, menus, context menus, Toolbar and StatusBar; TerminalView (over a `Cells`
  trait, since `lib/terminal` is GPL) and Canvas. About 240 host tests and 90 reference
  pictures at 1x and 2x.
- **The gallery** (`tests/programs/gallery`): every widget in one window, in the first desktop
  boot beside a second test window; the runner compares it on screen with its host-drawn
  pictures at 1x and 2x (equal pixel for pixel), then drives it (note 0026, Changes).

Found on the way:
- The first list brief's subagent stopped partway; a second finished it, fixing a real bug in
  `Scroll` (a measuring layout pass threw away the offsets).
- Subagents sharing one working tree broke each other's builds (a stray debug line); the later
  briefs each had a git worktree of their own.
- `Event::Resized` was added in one commit whose change to `settle` silently didn't apply (the
  text it replaced had been reformatted): the terminal's subagent found that the event never
  came, and the next commit made it so, with a test that would have caught it.
- A dialog now opens with its line to type, or its default button, focused (Enter on a focused
  button presses that button, so focusing the first button would have answered No).
- Messages that come from a button's release use the last press's serial (releases carry
  none), so a Copy button can copy.
- The gallery's first boot failed: the second test window opened over the gallery's heading,
  where the runner clicked; it is now moved aside first.
- The Screens dialog of note 0024 moves to stage 9 (note 0024, Changes).

- In the first full CI run x86-64 UEFI failed twice: the self-test boot because QEMU 8.2.2
  itself crashed (SIGSEGV in the firmware, before the kernel: the 13 November problem, once in
  this session), and the desktop boot because the start menu didn't open (stage 6's code: the
  desktop handled a screens-changed event first, redrawing both wallpapers, and by the time it
  asked for the start menu's popup the key's serial was more than a second old:
  `Window(BadSerial)`). The runner now presses the key again, up to three times, as a person
  would; the desktop should rather not let wallpaper drawing hold up the start-menu key, left
  for stage 9 with the Screens dialog.

Results: `cargo xtask ci` passed on all four configurations, every boot (on `35bd0d1`). Stress
43602888815 (on `f7038ff`: the gallery in the desktop boot, before the start-menu retry): 30
of 30.

Chris's question still open: the heading font (pictures sent again with the gallery's).

## Session 20: 14 and 15 November 2026, M6 stage 8 (the picker and the permissions viewer)

Chris asked for stage 8 as note 0026, section 9 defines it: the file picker, the permissions
viewer, `lib/browse`, `check`, records per grant and `pbr.sysinfo`, with their tests, ending
with a Stress run. Built by the session's model (Claude Opus 5.5); `lib/browse`'s listing,
sorting, places, kinds of file and icons by a Sonnet subagent to a brief, reviewed with its
pictures.

- **Records per grant** (`lib/fsserve`): `pbr.file`'s `limit(rights, records)`. Each record
  keeps its nearest limit; limits nest and count upwards; a limit goes with its last record.
  Host tests, one against a model. The sandbox manager makes every grant's capability with it
  (4096 records; 16384 for each entry of a trusted app's tree).
- **`pbr.sysinfo`**, served by the users service (one badge for everyone); the memory from the
  root program through a new `pbr.supervisor` operation for the users service only.
- **`check VOLUME [fix]`**: `pbr.storage` and `pbr.users` `check`; the RockFS server's `check`
  mode reports through `pbr.fs.host checked` and ends, and the volume is served again.
- **The sandbox manager**: `grant` (`@10`) for the picker, recorded as `Chosen`, the app's
  capability derived from the one kept; what the app already reaches is answered through its
  own grant. A desktop session keeps `apps/picker` running beside the desktop, and gives apps
  with `picker` a watched capability badged with their number.
- **`lib/browse`** (MPL-2.0): the `Folders` trait (over `lib/files` on PrettyBigRock, `MemTree`
  on the host), natural sorting, filters, places, kinds of file with 16 x 16 icons, paths,
  sizes and dates.
- **The file picker** (`apps/picker`): a receiving thread and a sandstone window over
  `lib/browse`, a `System` window over the asking app's; serials checked as requests arrive;
  one picker per app; what is chosen opened or made, granted and answered. **`sandstone::picker`**
  (`FilePicker`): asks on a helper thread, answers through one of the event loop's own bits.
- **The permissions viewer** (`apps/permissions`): every running app, what it holds and why in
  note 0025's words, Take back and Stop app; from the start menu, or the window menu's "What
  can this app reach?" through the desktop.
- **Tests**: host tests for all of it (picker and viewer with pictures at 1x and 2x); the
  self-test (`pickerparts.rs`: grant, limits, check, sysinfo); the desktop boot drives the
  picker from the gallery (Save as, Replace?, Open, a file on 1.3's disk) and the permissions
  viewer (what the gallery holds against what the sandbox manager says, Take back, Stop), and
  `windowprobe` is refused the picker without a press, for a window it hasn't, and a second
  while one is open.

Found on the way:
- An app's picker capability can't be copied, so it can't be given to the app as a copy (which
  needs the right to copy): it is moved. The same for the picker's receiving end.
- What a covered grant opened through the app's own grant came from a copy without the right
  to be passed on, so the answer couldn't be sent: the copy has it now.
- A system window over a small window near the screen's corner was centred off the screen:
  it is kept on the screen now (a compositor test).
- `Connection::notifier` gives a copy that may only signal, so a helper thread can't get a copy
  of its own: `FilePicker` shares one. (The first guess, the gallery's budget, was wrong; the
  budgets were raised anyway, a session to 64 MiB, now that the picker and the viewer run in
  it too.)
- The first Stress run (43672536716) failed on ARM64 every time: the self-test's check made a
  new volume in memory whose RockFS server took the room the storage service needs to start a
  server again in the supervision test. Checking the storage test's `Scratch` volume instead
  started chris's session again (an administrator holds every volume), and on ARM64 the new
  session couldn't start beside alice's (the users service's budget, which never came back
  within a minute: **left open**, worth a look). It checks a new volume again, and the storage
  service's budget is 144 MiB. The same Stress run caught the limits test needing a record's
  room the instant its capability was closed: the server frees it when the gone notice
  arrives, so that step now tries again for a while.
- QEMU 8.2.2 here crashed with SIGSEGV twice in a row on x86-64 UEFI (once before the input
  devices came up, once after the device manager started, in the text-mode desktop boot): not
  in the firmware this time. The next runs were clean; core dumps are now kept when it happens
  (`ulimit -c unlimited`), for a backtrace.
- At 600 x 400 the picker doesn't fit on the test machine's 2x screen (1024 x 768, so 512 x 384
  logical): it is kept on the screen's top left and runs off its other edges. A system window
  bigger than its screen should be made to fit (stage 9, with the apps' own windows).
- Stress 43678518564 (on `1a648d2`): 29 of 30 runs passed. The one failure was the runner's:
  opening 1.3's `Documents` and then its `letter.txt` clicked the same row twice within the
  double-click time, so the file opened at once and the runner waited for it to be selected.
  The runner accepts that now (`75ace14`).

- Stress 43690338962 (on `75ace14`): 2 of 6 jobs stopped early, both the runner's: a long
  relative pointer move landed in the screen's corner instead of on Beta (ARM64 EL2, x86-64
  BIOS), each right after the hostile app's picker was cancelled. The runner now puts a move
  right from wherever it landed (`4e76fb4`). Why the pointer overshot is **left open**.
- Stress 43692867809 (on `4e76fb4`): 26 of the 27 runs it made passed. The one failure was
  QEMU itself (SIGSEGV, core dumped, just after "Hello from PrettyBigRock!" on x86-64 UEFI):
  **the QEMU crash happens on GitHub too**, not only here. Sixteen early boots in a loop here
  (`ulimit -c unlimited`) didn't crash, so there is no backtrace yet; keeping the Stress
  workflow's core files as artifacts would give one.

Results: `cargo xtask ci` passed on all four configurations, every boot (on `1a648d2`; the
runner's two fixes since passed the desktop boots on x86-64 UEFI). Stress: as above.

Chris's question still open: the heading font (pictures of the picker and the viewer sent).

## 16 November 2026: the PS/2 fix, and the status file moves into the repository

**Chris** ran `m6` on Harriet with `run-prettybigrock.bat` (UEFI and BIOS): the desktop, the
start menu and the apps worked, but the keyboard and mouse stopped after a minute or two.

- The PS/2 driver drained the controller and only then acknowledged its interrupts. The lines
  are edge-triggered and stay masked until acknowledged, so a byte that arrived in between was
  never signalled, and the controller waited for it to be read forever: input stopped while
  everything else carried on. The driver now acknowledges first (`e81a6f0`). Reproduced and
  checked by booting as the batch file does and driving QEMU's PS/2 keyboard and mouse over
  QMP for several minutes. The test boots mostly use virtio input, which is why they never
  caught it.
- To save usage, Chris is moving the long build sessions to Claude Code on Impala. The status
  file and the M6 plan, kept until now in the claude.ai Project, are now `docs/STATUS.md` and
  `docs/m6-plan.md`, and CLAUDE.md says to read and update STATUS.md in every session.


## Session 21: 16 November 2026, M6 stage 9a (Calculator, Snake, Paint, About)

The first session in Claude Code on Impala. Chris asked for stage 9a: the four smaller apps and
their libraries, with their tests, and two fixes left from stage 8.

- **Workspace**: CLAUDE.md now describes Impala (push to `m6` directly, no bundles or toolchain
  workarounds); the cloud workspace's notes are kept short. `cargo xtask qemu-test` never used
  KVM; `PBR_QEMU_KVM=1` now adds `-accel kvm` to the x86-64 machines (opt-in; ARM64 and CI
  unchanged). Under KVM the x86-64 UEFI desktop boot took a few minutes.
- **The apps**, each by a Sonnet subagent in its own worktree, two at a time, reviewed whole
  (diffs, tests, every picture): `lib/calc` and Calculator; `lib/snake` and Snake (with
  sandstone's `App::focus_changed`); `lib/bmp` and Paint; About. Note 0026's Changes have what
  building settled. Review changes: the `[tree]` report added to apps briefed before it
  existed, About's disk asked for every ten seconds, Snake's descriptions framed as the others.
  The brief for Snake wrongly said sandstone had no `Canvas`; it has had one since stage 7.
- **Fixes from stage 8**: system windows bigger than their screen are made to fit it
  (`52a9562`); the desktop draws wallpapers only when no events are waiting (`bed5668`), the
  start menu's `Window(BadSerial)` after a screens change.
- **The `[tree]` lines** (note 0026, section 6) are built: `Files::report`, the root program's
  step following each app, and the runner comparing them with the grants and the manifest.
- **Desktop boot**: the runner launches the four apps from the start menu after the gallery:
  Calculator (12 − 5 = with the keys, C 4 + 5 = with the pointer), Snake (starts, pauses,
  steers to the food, eats, ends at a wall), Paint (colour and size, a stroke, saved through the
  picker as 1.3's 651,654 bytes, cleared, opened again with the same CRC, and 1.3's `rock.bmp`
  opened from 1.3's disk with the CRC the runner works out with `lib/bmp`), About (every fact
  known); 1x and 2x screenshots of each.
- **Under KVM only**: the second desktop boot's Shut down turns the machine off before the
  runner has finished clicking, and the runner fails with `Broken pipe` writing to QEMU.
  Reported to Chris, not worked round.

Results: GitHub's CI passed on all four configurations, every boot, on `64ad2ea` (stage 9a's
last commit). No Stress run in 9a.

## Session 22: 17 November 2026, M6 stage 9b (Notepad, Files, Terminal)

Chris asked for stage 9b: Notepad, Files and Terminal with their tests, the 9a leftovers, the
Screens dialog, the clipboard in the apps and the Notepad and Terminal parts of note 0025's
desktop tests, ending stage 9 with a Stress run.

- **Leftovers**: the maximise button is greyed out on windows that can't be resized;
  `-no-reboot` is passed for boot tests only, so Restart restarts under `cargo xtask run`.
- **The KVM hang**: an NMI now makes the kernel print its scheduler's state, and the runner
  sends one when a boot stops making progress on x86-64. The third KVM run caught the hang
  with it: every core ticking, timers firing, the root program still polling. The root program
  looked every 200 ms for the app launched from the start menu, and under KVM it could open and
  be closed in between; an ended app leaves the list at once, so it was never seen. The root
  program now logs seeing it and the runner waits for that line. Not a kernel bug.
- **The apps**, each by a Sonnet subagent in its own worktree, reviewed whole with every
  picture: Notepad; Files (my part: `pbr.sandbox @12 openers()` and the launch behind Open
  with…); Terminal, with the shell moved into `lib/shell` behind a `Console` trait and shared
  with the text shell, both gaining 1.3's commands; the desktop's Screens dialog. Review
  changes: `about`'s stale "milestone 5", a comment about the window's size, Files logging its
  rows for the runner, Terminal opening at 480 x 320.
- **Display server**: `check_serial` counts a press in the window's own dialog, so Notepad's
  "Save changes?" can ask the picker for a name.
- **Found by the desktop boots** (six KVM runs to pass): the desktop dropped every event
  unless a Screens window was open (a `?` returning `None`); the sandbox manager *panicked*
  when the session ran short copying Notepad's program, taking the session with it (spawning
  now answers `NoMemory`), because the root program held every test app's process, and with
  it its budget, to the end of the test; Terminal's `edit` didn't tell Notepad the file's
  path; the runner clicked a row in the double-click time, matched lines from earlier steps,
  and did the Screens step after the root program had moved on.
- **Session budget**: 64 MiB still runs the test, but not every app at once; for Chris.
- **App names**: Chris approved Rock Art (Paint) and Boomslang (Snake); Slate (Notepad) maybe;
  otherwise the generic names stay.

Results: the x86-64 UEFI and BIOS desktop boots passed under KVM here (all three boots each).
GitHub's CI and Stress (5 runs) were started on `m6`.

## Session 23: 18 November 2026, M6 stage 10a (section 7's table, and the failures)

Chris asked for stage 10, and agreed to split it: 10a fixes what failed on 17 November and
finishes the desktop boot's check of everything 1.3 did; 10b, next, reviews every capability
M6 hands out and releases `2.0.0-alpha.1`.

- **What failed on 17 November**: GitHub's CI on three configurations and all six Stress
  jobs. Mostly an app launched from the start menu never got the focus: note 0022 gave a new
  window the focus only within 2 seconds of its launch, and on GitHub's runners (ARM64 above
  all) apps took longer. Now the window takes the focus if the user has pressed no key or
  button since the launch, within 30 seconds (note 0022's Changes). The hostile probe's
  clipboard checks had relied on its window opening too late for the focus; the probe now
  waits to lose it, and the runner drags the hung window off it. The rest were the runner's:
  after a rename or a delete it read Files' listing from before.
- **Section 7's table**: the second boot now compares each screen with the desktop drawn on
  the host, checks the taskbar's clock, launches Terminal from its desktop icon, finds what
  the first boot saved, types `£€` and `êñ` on the UK and US international layouts, and
  minimises a window from its title bar and its taskbar button. Four apps' first windows are
  compared with their host pictures. Note 0026's Changes have the details.
- **Names**: Paint is Rock Art and Snake Boomslang; Notepad stays (Chris).
- **The session's budget**: Chris chose 96 MiB. I first told him budgets were only limits;
  they are reserved when a service starts, and with the users service at 320 MiB a 1 GiB
  machine had too little left to start the display server again (the desktop boot's step 3
  failed). Chris chose 2 GiB machines: the test machines and `run-prettybigrock.bat`.
- **Double clicks**: the desktop timed them by when it read each click, and after the first it
  redraws its whole wallpaper, which emulated ARM64 can take longer than the half second
  allowed. `lib/window` now keeps the time the display server puts in every event, and the
  desktop and sandstone use it.

Results: under KVM here, all four x86-64 boots passed with 2 GiB. GitHub's CI passed on all
four configurations, every boot, on `5555c63` and on the stage's last commit. Stress (5 runs)
was started; its result is for the next session to check first.

## Session 24: 21 November 2026, M6 stage 10b part 1 (the capability review)

Chris asked for the review on its own, done by Opus without subagents; the release is a
session of its own. Everything STATUS listed (from `git diff 9345496 HEAD`) was read against
its note, looking for rights handed out beyond the note, capabilities that could be derived
into more, checks missing on error paths, restarts and gone notices, and what a hostile app
could do with what it holds. What was checked is in the Changes of notes 0019, 0021, 0022,
0024, 0025 and 0026.

- **Fixed** (sandbox manager, a commit each): (1) an app's `pbr.picker` capability and the
  picker's receiving end were moved into the new process; a spawn that failed first (short of
  memory, as happened in stage 9b) left them in the sandbox manager's table, the app's watched
  badge with them. They are now copies without `DUPLICATE`, as `pbr.sandbox`'s badges already
  were. (2) A failed `watch`, or a failed copy of the process for the caller, after spawning
  left the app running unrecorded, out of reach of `stop` and `revoke`; it is now stopped.
  (3) A `grant` covered by what the app holds is refused if the app ended while it was being
  opened. None has a test of its own: each is on a path (a failed spawn or copy, an app ending
  inside a two-second window) that the boots can't bring about on purpose.
- **Questions for Chris** (in the notes' Changes): chosen files derive from the chooser's
  capability, so taking back the picker's or Files' trusted grant silently takes every file
  chosen through it, and a chosen folder's records count against the chooser's share; the
  desktop can launch `desktop` and `picker`; the chosen-capability checks are limited in all,
  not per caller; `pbr.sysinfo` shows every volume to a standard user's apps, and the users
  service is held up while a volume is checked.
- Nothing wrong found in the kernel's receiver watches and `machine_power`, the power service,
  the supervisor's lookup table and `memory`, the input service's seat, the display server's
  clients, flags, serials and clipboard, `lib/fsserve`'s nested limits, `lib/manifest`, the
  users service's badges, the picker, the permissions viewer and the desktop.

Results: `cargo xtask check` passed; under KVM here the x86-64 UEFI self-test and desktop
boots passed. The other configurations are left to GitHub's CI.

### After the review: Chris's decisions

Chris asked what I'd do about the four questions and agreed to the recommendations. Each is
its own commit with a self-test:

1. **Chosen files come from the session's tree.** For `grant` (the picker) and for `choose`
   from a trusted caller, the capability passed is only checked: its server must answer as a
   filesystem does, with the rights asked. The kept capability is then opened by path in the
   sandbox manager's own tree, with a chosen file's share, and must be the same kind (folder
   or not). The desktop holds no files, so its `choose` still derives from what it passes.
   The picker test grants through a share of 2 records, which only works now (a grant's
   share of 4096 can't be set inside it). Note 0025, section 1, changed.
2. **`prepare` refuses `desktop` and `picker`** from every caller. The kinds test tries both.
3. **4 checks per caller, 16 in all.** The never-answers test now has one caller hold four
   silent checks from four threads. A fifth is refused at once, and another caller's
   `choose` is answered meanwhile. Note 0024, section 9.
4. **`pbr.sysinfo` per session.** The badge is the session's with bit 41. `volumes` filters
   to the system volume for a standard user. `pbr.users.debug.sysinfo` takes a user's name;
   the test sees chris shown every volume and alice one. The users service waiting during a
   `check` is an open question in note 0026.

Results: `cargo xtask check` passed; under KVM here the x86-64 UEFI self-test and desktop
boots passed (the picker, sandbox and sysinfo self-tests are in the first). The other
configurations are left to GitHub's CI.

## Session 25: 22 November 2026, M6 stage 10b part 2 (the release)

Chris asked for stage 10b's remaining items 1 to 4: the docs, the release, Stress, and trying
it on Harriet. Stress (runs=5) was started first, on `5f64280`, since it takes about four
hours.

- **Docs.** Notes 0020 to 0026 marked built. DESIGN.md section 8 says, under the display server,
  input, the picker and clipboard, and fonts, what M6 built and what is still to come, and the
  Wayland bullet gives Q8's answer. README's PrettyBigRock 2 section describes the desktop, the
  apps, the sandboxing the user sees, the desktop boot test and the launcher, with a desktop
  screenshot; its licence table gains the MPL-2.0 libraries M6 added. ROADMAP's Releases
  paragraph says the version is set.
- **Two choices for Chris**, both answered with the recommendation: the version goes on the
  release's files rather than the build tool's image names (note 0026, section 5, said the
  latter; Changes record it), and the release is a draft until Stress passes and Chris has
  tried it.
- **Booting the release images** (`cargo xtask qemu-test --release`, which CI doesn't do)
  found two things. The ordinary image carried every test program, so its desktop listed Test
  window and Gallery: the build tool now packs a second, plain start-up archive for it. And
  the text-mode desktop boot lost the first keys of `poweroff` (release builds reach the
  shell's prompt before the input service has the keyboard): the runner now waits for it.
  Both x86-64 desktop boots then passed on the release images.
- **The launcher** gained `two-screens`, a tablet, and a blank `data.img`. Each of its
  set-ups was booted here headless to the desktop, and `setup 1 chris` in Terminal followed
  by a restart logged chris in from the new system volume.
- **The draft release** `2.0.0-alpha.1` (pre-release) has `prettybigrock-2.0.0-alpha.1.zip`
  (the launcher, LICENSE and both images under `build/release`, 21 MB) and the two images on
  their own.

Results: `cargo xtask check` passed; under KVM here, every x86-64 boot on the release images
passed after the runner fix. ARM64 left to GitHub's CI and Stress. Left open: Stress's result,
Chris's go-ahead after Harriet, then merging into `main`, tagging and publishing.

## Session 25, continued: 22 November 2026, the Welcome window

Chris tried the draft on Harriet: he saved a text file as `owner`, restarted, and it was gone,
because without a system volume files are kept in memory and nothing said so. He asked for a
graphical prompt, then for files to be kept from the start, with a choice of a user of one's
own or carrying on as Owner. Claude kept one thing from the first proposal: the system never
formats a disk unasked (a blank disk on a real computer in M7 may matter to someone), so the
disk comes ready-made instead.

- **Notes first**: 0024 section 6a (the Welcome window and its capability), 0017 (`add_first`),
  0026 (the ready-made disk, and how it is tested), and later 0004 (the ESP grew to 96 MiB
  when the debug archives no longer fitted).
- **The users service** serves a third kind of `pbr.users` capability, for apps whose manifest
  says `users welcome` (system apps only). It may ask `whoami`, `settings`, `set` of `welcome`
  only, `volumes`, `setup`, `add_first` and `restart`; administrators' operations still need an
  administrator. `add_first` adds an administrator who is logged in from the next start. A
  user made by `add_first` or `setup` starts with `welcome done`, so isn't welcomed again.
- **`apps/welcome`**: on a disk, Make my user or Carry on as Owner; in memory, the disks
  `setup` could use and Set up; then Restart now. **The desktop** opens it until answered.
- **`prettybigrock-data.img`**, written by the build tool with `lib/rockfs`; the launcher copies
  it to `data.img`.
- **Tests**: host tests for the window and the disk; the self-test tries everything the
  Welcome capability must refuse; the desktop boot answers Welcome, makes `dana` through it
  and restarts, and a new fourth boot checks dana is logged in.

Results: `cargo xtask check` and the changed crates' host tests passed; under KVM, x86-64
UEFI's self-test and all four desktop boots passed; the release image with the ready-made disk
opens Welcome on "Files", and with a blank disk the in-memory page's Set up and Restart now
logged the new user in from it. Left open: CI and Stress, rebuilding the draft's files, and
Chris trying it again.

## Session 25, finished: 23 November 2026, the release

CI passed on `8c20469` and Stress (5 runs × 6 jobs) on `936e1f6`. The draft's files were
rebuilt with the ready-made disk. Chris tried it on Harriet under Windows twice: making his own
user through Welcome, then, with a fresh `data.img`, carrying on as Owner; both kept files
across restarts and Welcome didn't open again. With his go-ahead `m6` was merged into `main`,
tagged `v2.0.0-alpha.1`, and the release published as a pre-release. M6 is done (ROADMAP).
Next: M7, Roxy, beginning with its design notes.

## Session 26: 23 November 2026, M7 begins

**Chris** asked to start M7. He ran commands on Roxy for its hardware, copied its ACPI tables
to Impala and agreed to keep them in the repository, said he will disconnect Roxy's drives for
every PrettyBigRock boot (perhaps testing with a spare drive), and agreed with the plan's Q1
and Q2 without time to read the rest.

**Claude:**
- Branch `m7` from `main`. `docs/m7-plan.md`, drafted as M6's was: what Roxy is (Foxconn
  H61MX, AMI firmware `BC1F1P08` offering UEFI and BIOS; two EHCI controllers with built-in
  rate-matching hubs and no MSI, so hubs, shared legacy interrupt lines and AML's `_PRT` are
  all needed; ICH9-family AHCI as in QEMU's q35; an RTL8168 QEMU can't model; no IOMMU; COM2
  at `0x2F8`, which today's COM1-only kernel console would miss), notes 0027 to 0031, 14
  questions with recommendations, and a sketch of the stages.
- Q1 and Q2 agreed: Roxy's Ethernet moves to M8 (ROADMAP changed), and the AML interpreter is
  our own.
- Roxy's ACPI tables in `tests/data/acpi/roxy-h61mx/`, with a README saying they are Foxconn's
  and AMI's firmware, kept as test data and not under the project's licence (checked first: no
  product key table, no serial numbers or addresses).
- STATUS: the KVM hang entry still read as unsolved; stage 9b had found it was the test's
  timing.

Next: note 0027, kernel interface 1.4.

## Session 27: 23 November 2026, note 0027 drafted

**Claude** drafted note 0027, kernel interface 1.4, after reading notes 0003, 0005, 0010, 0013,
0019 and the x86-64 code it touches: KPTI with an entry area and an 8 KiB pair of top-level
tables, `VERW` for MDS, all-zero not-present entries for L1TF, `mitigations=auto/on/off`;
shared level-triggered lines with per-process acknowledgements; the loaders choosing the serial
port (`console=` first, then SPCR, then COM1); `boot_partition` in boot information 1.1 and the
machine description 1.1; the 8259's vectors, clock calibration, TSC agreement and console
scrolling; and levels for every spin lock (Q11). Found on the way: write-combining for
framebuffers was already built in M4 (the plan is corrected), the BIOS loader doesn't read the
GPT yet, and Roxy's FADT doesn't set the 8042 flag.

Next: Chris walks through note 0027; notes 0028 to 0031.

## Session 27, continued: 25 November 2026, microcode

**Chris** ran Linux's checks on Roxy: Meltdown, L1TF and MDS affected; the firmware's microcode
is `0x28`, which Linux updates to `0x2F` at start, and only then are buffers cleared for MDS.
He agreed that PrettyBigRock loads Intel's microcode updates.

**Claude:** note 0027 section 1e (the build tool copies `intel-ucode` files from
`PBR_MICROCODE`, the loaders load the boot core's file as module `microcode`, the kernel applies
the newest fitting update on every core before deciding the protections); DESIGN.md section 14
gains a rule for firmware (optional, never in the repository, loaded and checked by our code,
listed). Impala already has Roxy's file, `/lib/firmware/intel-ucode/06-2a-07`, revision `0x2F`.

**Later the same day:** IOMMU support added to M11 in the roadmap (Chris agreed). Note 0027
accepted from a summary. Note 0028 (ACPI) drafted: `lib/aml` behind a `Host` trait, host-tested
on QEMU's and Roxy's tables and against `acpiexec`; `services/acpi` with broad device access but
no DMA, ACPI mode, `\_PIC(1)`, device initialisation, the fixed power button through the SCI;
`pbr.acpi` (`devices`, `route`, `off`, `watch_button`); the device manager's built-in list
replaced by `match acpi`; the power service's `_S5` stopgap removed. Found while drafting:
QEMU's q35 routes PCI lines through links that say active high, while the kernel assumes active
low, so interface 1.4 gains `interrupt_configure` (call 89); note 0027 records the change.

**Then:** Chris asked whether we must tell the firmware we're Windows. Roxy's DSDT shows why:
it asks `_OSI` only about seven Windows names and, told no, behaves as for Windows 2000 (hides
the HPET device, drops the 64-bit PCI window); a name of our own would never be asked about.
Note 0028 records this and was accepted. Note 0029 (USB) drafted: `drivers/ehci` per controller
owning DMA and every hub, class drivers with only a `pbr.usb` capability to their interface;
the device manager takes EHCI controllers from the firmware before switching devices off;
`pbr.usb.host` with changes collected one way; `pbr.devices` version 2 (`watch`, paged `list`,
unclaimed devices, paths and serial numbers); `dma 1M low`; `lib/driver` gains timers. QEMU
can't test hubs or split transactions (its hub is USB 1.1), so `lib/usb` tests them against a
simulated bus and Roxy is the first real test.

**26 November:** Chris asked whether a USB host driver could restart without its devices
looking unplugged. Note 0029 now keeps the class drivers and ids through it: they ask
`pbr.driver.host.reconnect`, and the device manager pairs the re-found interfaces with the old
ones by path, IDs and serial number, which keeps the system stick's volume through a crash.

**Later, 26 November:** note 0029 accepted. Note 0030 drafted: `lib/hid` and `drivers/usb-hid`
(report descriptors, boot protocol as fallback, `decline` for other HID devices);
`drivers/usb-storage` (bulk-only, SCSI, reset recovery; `BlockError::Gone`, `pbr.block.details`);
`drivers/ahci` serving each disk as a child (`pbr.driver.host.child`, class `Controller`); the
storage service watching for disks, volumes `Gone`, identities from GPT GUIDs or the filesystem;
`pbr.storage` version 2; writable disks are the boot disk, the system volume's disk and USB disks,
others read-only; the system volume on the boot disk (boot partition from note 0027), waiting up
to 60 s for it; a live `/Volumes` folder served by the users service, so a stick going no longer
restarts the session; the desktop's message when the system stick is pulled out.

**Then:** note 0030 accepted by Chris from the summary of its decisions.
Note 0031 drafted: the stick image (the boot disk plus the system volume as a third partition,
418 MiB; GUIDs made from the version); the protective MBR left as the UEFI specification says
(not active) unless Roxy's BIOS refuses it, correcting the plan; two disks holding the boot
partition gives `BootDisk::TwoFound` and no system volume, which note 0027 left to 0030 and 0030
hadn't settled; x86-64 BIOS becomes "Roxy-like" (booting from a USB stick on two EHCI
controllers sharing a line, `SandyBridge`, `mitigations=on`, a foreign AHCI disk compared byte
for byte after each boot) and ARM64 EL1 gains EHCI and its system volume on AHCI; Roxy's visits
per stage; stages 0 to 7 with 1 split into 1a (first start) and 1b (kernel 1.4); the release
with `cargo xtask microcode` fetching Intel's files at a pinned tag and SHA-256.

**Then:** note 0031 accepted, so every M7 note is. The serial adapter will go on Impala,
not Harriet; Chris has neither it nor the COM2 cable yet. Note 0030 gains `BootDisk::TwoFound`.

**Stage 1a, 26 November:** the USB stick image. `xtask/src/image.rs` takes an optional system
volume as a third partition (`datadisk::volume` makes it) and makes the disk's and partitions'
GUIDs from the version; images are written sparse; `PBR_CMDLINE` adds words to the sticks'
command lines; the BIOS boot partition grew to 64 MiB for microcode. Host tests read the stick
back through `lib/partition` and RockFS, on a bigger disk too, and check the GUIDs. In QEMU
with KVM the stick starts from USB on EHCI through SeaBIOS and OVMF, reaching the desktop with
files in memory; through virtio its `Files` becomes the system volume. The release self-test
stick passes the kernel's self-test and stops at the program self-test's test disk, as
expected away from QEMU. Release-build sticks zipped for Chris's first try on Roxy.

**Roxy, visit 1a, 26 November:** PrettyBigRock started on Roxy from the stick image (release
build, written with Rufus) and reached the desktop. The keyboard and mouse didn't work: the
firmware's PS/2 emulation of USB devices isn't enough, as expected, so input waits for stage 5.
Then, from the boot menu (F7), through UEFI too: so the first start had been the BIOS route,
which Roxy's firmware tries first. Both reach the desktop; the UEFI one is smaller, since the
UEFI loader keeps the firmware's mode. Roxy's BIOS needs no active mark (notes 0004, 0031).
Chris's UEFI photo: a small mode stretched by the monitor, and the Welcome window off-centre,
over the clock, as if placed for a bigger screen; QEMU at 1024x768 and 1280x720 places it
properly. (At 1366x768 QEMU shows a slanted picture: its VGA refuses widths that aren't a
multiple of 8 while OVMF offers the mode anyway; not ours.) The UEFI loader now chooses the
largest 32-bit mode up to 1920x1080, as the BIOS loader does: OVMF now gives 1920x1080,
ramfb stays at 1024x768.

**Stage 1b, 27 November (kernel interface 1.4, note 0027):** built in small commits.
Boot information 1.1 carries the GUID of the partition the loader read the kernel from (UEFI
from its loaded image's device path; BIOS by reading the GPT in its second stage), and the
machine description 1.1 passes it on; the x86-64 loaders choose the serial console from
`console=`, SPCR, then COM1. Section 5's real-hardware fixes: the 8259 remapped and masked
with LINT0, calibration from the middle of three measurements, a TSC handshake with each new
core (falling back to the HPET without a jump), a text console that keeps its text in memory
(the first version built its 128 KiB grid on the loader's small stack and overran it, which
showed as the page allocator finding no room), and the BIOS payload's destination checked
against `E820`. Shared interrupt lines with owed acknowledgements and `interrupt_configure`
(QEMU's tables make ISA lines 5, 9, 10 and 11 level-triggered, so the edge-triggered test line
is 7). The L1TF rule tested over random sequences. Microcode: `lib/microcode` reads every one
of Ubuntu's files and gives Roxy 0x2f; `cargo xtask microcode` fetches and checks Intel's
release; the FAT32 writer's 8.3 names made the folder `ucode`. KPTI: an entry area with the
entry code mapped a second time, the IDT, and per-core slots; `GS` points at an entry block;
two top-level tables 8 KiB apart; the trampoline's low page set aside first after OVMF ran out
of them. It worked at the first boot under KVM on Impala, whose i7-7700K is affected (1.6 µs a
system call with KPTI and `verw`). The Roxy-like configuration runs QEMU's `SandyBridge`
(GenuineIntel, no SMEP), where `auto` turns everything on, under emulation too. The lock
order for every spin lock came from recording which locks were held when each was taken, in
self-test boots of each configuration, then reading the code: the reaper's wait took a plain
lock inside a wait queue's interrupt-masking one (now an atomic count), and the one pair of
address spaces held at once goes through `SpinLock::lock_pair`.

The first Stress run for 1b (46011402118) failed once, on the BIOS configuration's dana boot:
under emulation with KPTI the desktop took more than 20 seconds to open the start menu, so the
runner's retry pressed the key a second time and closed the menu the slow first press had
opened, then clicked the bare desktop. The kernel was fine (the clock went on ticking). The
runner now goes on only when the menu is open at that moment and still open a second later
(`8fd296d`). Results: CI passed on `8fd296d`; Stress 46038702997 passed, 30 rounds, with no
start-menu retries needed in any of them.

**Stage 2, 28 November (ACPI, note 0028):** Chris asked to continue with stage 2. `lib/aml`
was written first and tested on the host: on Roxy's tables it gave Linux's answers at the
first run once the tests' fake machine imitated Roxy's ITE I/O chip (COM2 at `0x2F8` on line 3,
EHCI on 16 and 23, `\_S5` 7). Two surprises: unoptimised, its recursion took over 20 KiB of
stack a level (built optimised now, 1.1 KiB, and the service has a 4 MiB stack through a new
`granite::stack_size!`); and QEMU writes its tables to fit the machine, so `cargo xtask
acpidump` boots with the tests' second serial port or q35 has no COM2. The ACPI service worked
at its first boot (q35: 299 objects, 50 of 51 devices present; AML's one touch of the HPET
refused and logged). The device manager now finds COM2 and PS/2 through it (COM1 skipped as
the kernel's console), the PS/2 driver takes one or two lines, and the power button goes from
the SCI through the power service to the users service. Once Chris installed `acpica-tools`,
the small ASL programs and the cross-check against `acpiexec` went in: all 389 evaluations of
the three machines' devices agree, and the programs found three differences from ACPICA
(`CreateField` reads as a buffer, `ToHexString` of an integer is `"0x1A"`, `DerefOf` follows a
name in a package), now as ACPICA does them. CI's ACPICA is older (20230628) and still wrote
16 digits, so the programs are compared only with 20251212 or newer. All eight boots passed
locally; CI passed on `48a9345`. Wired lines for PCI functions without MSI move to stage 4,
with EHCI, which first needs and tests them.
Stress 46144837566 passed on `48a9345`: 30 rounds, every configuration.

**Stage 3, 28 November (AHCI and which disks are written, note 0030, sections 4 to 6):** Chris
asked to carry on with stage 3. Three things the notes hadn't settled were decided while
building and recorded in their Changes: virtio disks count as plugged in (else every QEMU test
disk would have become read-only), so `pbr.block`'s new `details` answers a `Bus`; an internal
disk holding the system volume becomes writable when the users service names it through a new
`pbr.storage.system_volume` (the storage service would otherwise have to read a foreign disk's
files itself); and `pbr.devices` version 2 came forward from stage 4, since `child` needs its
fields. `lib/ahci` was written against a fake controller first and passed its 18 tests at the
first run; the driver found QEMU's disks at its first boot. Then three surprises: the device
manager served drivers with no request buffer, which `child`'s strings need; q35's plain
`-drive` is an IDE disk on the AHCI controller's port 0, so the x86-64 boot disk is now seen
(read-only, as an internal disk); and the extra filesystem servers (that boot disk's FAT32
volume and the foreign disk's two) ran the storage service out of memory in the supervision
test, so its budget is 176 MiB. Intel's AHCI registers are 2 KiB, smaller than a page: the
device manager now gives such a BAR its page when nothing else is in it (EHCI needs the same).
The Roxy-like configuration's foreign disk came out of the self-test boot unchanged. On ARM64
EL1, after the supervision test crashed the storage service, the users service chose another
volume with users on it, since the disks were listed in a new order (AHCI's after every PCI
device); it now looks first for the volume with the identity it had.
CI passed on `753e319`. (Stage 3 has no Stress run of its own: note 0031, section 5.)

**Stage 4 begins, 29 November (USB, note 0029): a test that took Impala down.** `lib/usb` was
written first: descriptors, `pbr.usb`'s rules, EHCI's structures, the pools that free nothing
the controller may still read, the periodic schedule's plan, and hubs and finding devices as a
state machine, tested against a simulated bus. At 10:14 its first test run grew to about 26 GB
and Impala ran out of memory: the kernel killed the test, and systemd then stopped the whole
tmux scope, ending the session. (Chris has since set `OOMPolicy=continue` for tmux scopes.)
Chris reran it capped at 8 GB: 38 passed, 2 failed, 8 hung until the cap stopped them.
The cause was the simulator, not the bus logic. When a hub's status endpoint answered, the bus
started the next read at once, but the port's change bits are only cleared by a control
request a millisecond later, so the simulated hub answered the same change again within the
same millisecond, for ever, and each round queued another status read. A real hub answers at
most once per polling interval; the simulator now does too, and its per-millisecond loops stop
at 10,000 events with a failed test. With the hang gone, the bus's own checks found two real
mistakes. First, ports waited for address 0 only after their reset, so two devices reset at once
both answered at address 0; a port now waits its turn before it is reset and keeps it until its
device has its own address (note 0029, Changes). Second, a device that failed was left on an
enabled port, still answering at address 0 during the next port's turn; it is now disabled at
once. One rules test was wrong (a standard request 9 is `SET_CONFIGURATION`, rightly refused).
All 46 tests pass, in under 5 seconds.
So that a runaway test fails instead of taking the machine with it, every test program now
runs through `tools/test-runner.py`, as cargo's runner for Linux (`.cargo/config.toml`), so
for plain `cargo test` and `cargo xtask test` alike; xtask starts its Python tests through it
too. It limits each program's data to 8 GiB (`RLIMIT_DATA`), stops a program whose test is
still running 60 seconds after the harness said it had run for 60, and stops any program after
20 minutes; each is set through the environment (`PBR_TEST_MEMORY_MB`, `PBR_TEST_GRACE_S`,
`PBR_TEST_TIMEOUT_S`). Rust's harness can't stop one test by itself on stable Rust, so a stuck
test stops its whole program, and the runner names the test.

**Stage 4, continued, 29 November (USB, note 0029).** With `lib/usb` passing, the rest was built
in order: the interfaces (`pbr.usb`, `pbr.usb.host`, `pbr.driver.host.reconnect`, and
`pbr.test.usb` for a test class driver); the USB interface record (kind 4) and manifests' `class
usb-host`, `class test`, `match usb VENDOR:PRODUCT` and `match usb class CC[:SS[:PP]]`;
`lib/driver`'s `next_wake` and `wake`; the EHCI hand-over from the firmware in the device
manager's PCI scan; wired lines for PCI functions without MSI, routed through the ACPI service
and configured before anyone binds them; the device manager's USB side (`services/devmgr/src/
usb.rs`: watching host drivers, class drivers started and stopped as interfaces come and go,
`reconnect` after a host driver restart); `drivers/ehci`; and `drivers/usbtest` with the
program self-test's USB part, for which the runner plugs QEMU's `usb-mouse` in and pulls it out
over QMP. On QEMU, SeaBIOS let go of both of the Roxy-like configuration's controllers, and q35
routes 00:1d.0 and 00:1a.0 to the same line (19), as Roxy's share one; ARM64 EL1's controller is
on GIC line 38 through `_PRT`. What QEMU found that the simulator hadn't: the second device on a
bus never got address 0 (address 0's queue head stayed in the schedule; the bus logic now hands
it back after `SET_ADDRESS`, and the simulated controller holds an address until it is
forgotten, so 11 tests fail without the fix); QEMU gives keys "to no screen" to the newest untied
keyboard, which took the PS/2 test's keys, so the USB keyboard and tablet are tied to a
`secondary-vga` until stage 5 (a `ramfb` brought its own video BIOS and took the screen); the test
class driver duplicated a capability it may only send to; QEMU's HID devices stall
`CLEAR_FEATURE(ENDPOINT_HALT)`; and the device manager judged a class driver alive by its host
driver's process. The USB self-test passes on both configurations: the host driver crashed under
the class driver, which reconnected within 0.7 s (KVM) or 1.9 s (emulated), and a mouse pulled
out during a restart was gone after 10.6 s.
Stress then failed now and then on the Roxy-like self-test (and CI once): under GitHub's
emulation, drivers started first waited more than their 10 seconds for `ready` to be answered,
which the device manager does only once it has started every device, and the ACPI service's AML
(routing the EHCI pins, listing the legacy devices) took most of that. Every pin is now routed
before any driver starts, and a driver waits up to 60 seconds (`pbr_driver::READY_MS`). Serving
drivers from the start was tried and undone: the AHCI disks' numbers then depend on timing, and
until stage 6 the storage service finds its disks again after a device manager restart by number.

**Stage 5, 29 November (USB keyboards and mice, note 0030, section 2):** Sonnet wrote `lib/hid`
and `drivers/usb-hid` from the note; I reviewed both. Its QEMU report descriptors were from
memory and wrong (the mouse and tablet have five buttons now), so the test class driver printed
the real ones from QEMU's devices for one experiment boot, and those are in the tests. In review,
usage 0x32 (the `#` key of UK keyboards) was mapped rather than left dead. On QEMU: the tablet
repeated its position with every click, so positions are posted only when they change; on ARM64
EL1 the USB tablet, tied beside the virtio mouse, took the mouse's movement once polled, so it
became that configuration's only tablet, untied; and a window dragged with the tablet ended a
pixel short, because the compositor kept the grab's offset in 1/256 pixels (windows now move by
whole pointer pixels). The Roxy-like desktop boot now runs on its USB keyboard and tablet alone,
and `usb-hid` reconnected through both of the USB self-test's host driver crashes. Stress on
`7d9ceb1` had found, once in six jobs, the storage service refusing to shut down: after the
supervision test restarts the device manager, AHCI disks and USB interfaces had taken numbers in a
different order; USB interfaces now have their own range from 65536 (note 0029, Changes).
Stress on `60e9004` failed once in 30 runs, in the Roxy-like desktop boot after a restart: the
device manager couldn't open the tablet's interface ("timed out"). Its client to a host driver
had one deadline, 5 seconds after the client was made, and one client serves a whole look at the
host driver, which starts class drivers between its calls; on a slow runner, starting the
keyboard's driver used up the tablet's time. Each call now has its own 5 seconds.
Stress 46295240474 on `015aac9`: 29 of 30 runs passed. The one failure was QEMU itself
(SIGSEGV, core dumped) early in the x86-64 UEFI self-test, which has no USB controller: GitHub's
QEMU 8.2.2 crash, seen since M6 and still without a backtrace. **Stages 4 and 5 are done.**

**Stage 6, 30 November (USB storage and disks that come and go, note 0030, sections 3, 5, 7
and 8).** Sonnet wrote `drivers/usb-storage` from section 3 while I built the rest; its
bulk-only transport and SCSI logic is a host-tested library against a simulated stick that
lies about tags and residues, stalls, says "unit attention", takes 8 seconds to be ready and
disappears mid-transfer (41 tests). I reviewed it and took it as written. The storage service
now watches the device manager's list: new disks are scanned and served as they appear, and a
disk that goes has its volumes marked `Gone`, their servers stopped and its cached changes
dropped (logged), each volume leaving the list once its server has ended. After a device
manager restart a disk is recognised by its fingerprint rather than its number. The root
program passes `boot-partition=GUID` from the machine description; the disk holding it is the
boot disk (`lib/partition`'s `BootDisk`, with `TwoFound`), writable, and the users service
looks for the system volume there first. `/Volumes` is one folder the users service serves,
live: the first desktop boot showed that the sandbox manager reduces and limits it and closes
the intermediate capability, so a `/Volumes` capability that goes is forgotten rather than
revoked (note 0030, Changes, for the stage 7 review). Taking the system stick out stops saving
and the desktop says so, with Restart. The Roxy-like configuration now starts from its test
image made into a stick on EHCI; its self-test reads and writes the stick, and both USB
configurations plug a FAT32 stick in, write it, and pull it out during a write; its desktop
boot runs on the stick's system volume and ends by pulling the stick out. Locally (KVM):
x86-64 UEFI both boots and the Roxy-like both boots passed; ARM64 left to CI.
Then, on Chris's go-ahead: a write to a disk taken away now fails with `Gone` rather than
`DiskError` (the storage service answers `Gone` for a disk that has gone, and the filesystem
servers pass it on through a flag their disk sets); the Roxy-like desktop boot pulls its only
keyboard out and plugs it back, and plugs a FAT32 stick in after login, which `/Volumes` and
the file picker then show. Both Roxy-like boots passed locally under KVM.
Stress 46395317869 on the final commit: all 30 runs passed. **Stage 6 is done.**

**Roxy, visit 2, 1 to 3 December (note 0031, section 4).** The first stick started through UEFI
to a desktop with no keyboard or mouse, and through the BIOS not at all: a restart loop after the
firmware's splash. To read the UEFI start without a serial cable I added `logscreen`, a boot word
that leaves the screen to the kernel's log, and read Chris's videos frame by frame. Two causes:
the wireless receiver's mouse interface got no driver, because the device manager picked the
self-test's `usbtest` driver as the best fit and only then left it out; and the stick refused
SYNCHRONIZE CACHE as an illegal request with ASC 0x26, which `usb-storage` read as a failed
flush, so no volume mounted. With both fixed, every step of the checklist passed through UEFI:
the desktop and system volume from the stick, a file kept across a restart, a second stick in
and out, the system stick pulled out and Restart. Chris's use of it found three smaller things,
fixed and tested: the taskbar clock ignored `set timezone`, Files' places didn't follow sticks,
and a second click on the start button reopened the menu (the compositor closes a popup on a
press outside it and then passes the press on to the panel).
The BIOS loop: the microcode was ruled out (a stick without it looped too), and visit 1a's stick
started, so it came from stage 1b. Its loader now reads the ACPI tables to find SPCR; Roxy keeps
them near 3 GiB, and the loader's second stage mapped only 2 GiB. The read faulted, and a fault
before any handler exists restarts the processor. `IdentityMapped`'s comment already said "the
BIOS loader maps the first 4 GiB"; it didn't. QEMU with 2 GiB keeps its tables below 2 GiB, so
the tests never saw it; `-machine pc -m 4096` reproduced it at once (page fault at
`0xBFFE2339`, then a triple fault). The second stage now maps 4 GiB, the loader reads firmware
tables only within that, and the x86-64 test machines have 2560 MiB, so QEMU's tables sit above
2 GiB as a real PC's do.
On 4 December Chris tried `roxy-visit2e.zip`, with all of the visit's fixes: the BIOS start
reached the desktop, and the clock, Files' places and the start button all behaved. He noticed
that resizing Terminal left only the prompt, at the top of a blank window, with the old text in
the scrollback; that was M6's design (`Terminal::resize` started a blank grid). A resize now
carries the old screen's text over (`Grid::carry_from`): what fits stays, ending with the
cursor's row, rows wider than the new screen are split, and only what doesn't fit goes into the
scrollback. The console does the same when its screen changes size.

**Stage 7 begins, 4 December (note 0031, section 5).** Chris has no serial cable yet, so its
visits wait. The review of what M7 added that hands out or checks capabilities found one real
gap: any driver without a parent could list a child of any class through `pbr.driver.host`'s
`child`, and the input service listens to every input device, so a compromised disk driver
could have typed into the desktop. Manifests now name their children's class (`children
block` for AHCI), and the device manager refuses any other. `/Volumes` node numbers no longer
reuse one in use. The rest held: `pbr.usb`'s rules, the EHCI driver's badges (revoked on
`open` and removal, interface numbers never reused), class drivers' plans (one capability,
nothing else), the storage service's access rule, `/Volumes`' rights, the ACPI service's
badges. Chris's decisions from visit 2 followed: a file already open brings its app's window
forward instead of opening twice (the first run caught that Notepad's own Documents grant hid
the chosen file, so chosen files are now remembered either way), and the ready-made `owner` is
removed at the next start once someone else is first, if `owner` saved nothing.
Then three notes from Chris's questions. **Note 0032**, the log kept on disk: the kernel keeps
every line as a record (time, writer, level) in a 256 KiB ring, readable only with a new `READ`
right that the users service alone holds, and the users service writes each start's records to
`System/logs/start-NNNN.jsonl`. Chris asked what logging later versions will need, and the note
was redesigned before anything was built: records and levels rather than bytes, fair shares,
JSON Lines; lines can no longer be forged with an embedded newline. The first desktop run found
`pbr.file`'s 64 KiB write limit (the first save of a start is bigger). **Note 0033**, built to
last, after Chris set the standard of billions of users and servers: rules 14 to 16 (everything
has a bound; the kernel's state can be listed and is versioned; programs never hold kernel
addresses), fuzzing and signed updates in M8, live service updates in M9, and live kernel
updates in M11, with cores handed over one at a time (Chris's idea) so the system never pauses
as a whole. **Note 0034**, being told: rule 12 (nothing polls what can tell it, also Chris's)
replaced the clock's, Files' and the log keeper's timers with `watch_settings`, folder watches
and `log_watch`. Building it found that a folder removed must tell its own watchers too, and
that the kernel can't wake a thread where it prints, so keeping a record sets a flag that the
end of each system call and the idle loop act on.
The bounds review (rule 14) found the one that mattered: a USB device's control queue had no
limit, so a class driver asking faster than its device answered could have taken the EHCI
driver's memory, and every device on the controller with it; class requests past 16 waiting are
now `Busy`. The input service's and the console's lists of failed devices are capped too, and
the users service's sessions' bits are bounded below its own. The version is now
`2.0.0-alpha.2`; Terminal's reference pictures follow it.
Chris was away for the weekend before trying visit 3's stick, and asked for Stress to go ahead:
120 boots of each kind (five runs of 6 jobs × 4, since one run takes about an hour a job and a
GitHub job stops at six). Every self-test passed; of the desktop boots, 22 failed at the clock
check added with note 0034 and one at QEMU's own SIGSEGV. The clock check waited for "one more
clock line" and compared it; on GitHub's slow runners the minute ticking over just before the
new time zone was drawn gave that line in the old zone about one check in twenty. It now waits
for a line in the expected zone. CI had caught the same once on ARM64 at EL2, where only the
job's console showed it: CI's artifact now keeps the desktop boots' logs too. The confirmation run on `86e3549`
(47476160766, 24 boots of each kind) passed. Left open: visit 3 on Roxy, then the release.

### 6 to 7 December: the QEMU crash, Roxy visit 3, Terminal's reflow

Chris asked whether the QEMU crash on GitHub might be PrettyBigRock's. It can't be ruled out:
there has never been a backtrace, and the last one was the first on BIOS (in a fresh boot,
just after the display service started). The Stress workflow now keeps QEMU's core dumps
with a backtrace (`.github/scripts/qemu-backtraces.sh`; `dump-guest-core=off` keeps a core to
megabytes), and can build a newer QEMU (11.1.4) from source. Ten runs, five on each QEMU
(120 boots of each kind on each): every one passed, no crash on either, so no backtrace yet;
any later crash brings its own. PrettyBigRock passes everything on QEMU 11.1.4.

Visit 3 (Chris, on Roxy): the stick starts through BIOS and UEFI; `owner` is gone; the clock,
Places and Files change at once. Two findings. Opening a file Notepad had saved through Save
as… started a second Notepad: the sandbox manager only knows what an app was launched with
(and the reverse is worse: after Open… in the same Notepad, Files would bring forward a
window showing another file). Proposed to Chris: the app tells the sandbox manager which file
it shows, accepted only for a file it holds (a change to note 0025, awaiting his answer).
And Terminal's text wrapped on a narrower window but never unwrapped: Chris asked for it to,
and it now reflows (note 0026, Changes), with the line editor marking the rows a long typed
line covers.

Then, from more of visit 3: Chris agreed to windows saying which file they show
(`pbr.window.set_document`, `pbr.display.session.bring_document_forward`; the sandbox manager
believes a claim only for a file the app holds, whatever its launch arguments, which the old
check also required, so a Notepad from the start menu could never match). Roxy's firmware
listed PBR LOGS as a second UEFI entry: its GPT entry now has bit 1, "no block I/O protocol".
The wheel didn't scroll Notepad: a column lays out a child that fills its width twice, and the
editor took the measuring pass for a resize and scrolled back to the cursor every picture; a
list in a row had the same fault (it stopped four rows short of its end). Layout now only
records geometry; scrolling is settled at draw and event time. The PBR LOGS files read well
in Windows; every record is still "info", even a failure, so a pass giving problems their
level is worth doing. Chris's photo of Table Mountain from Bloubergstrand becomes M8's
wallpaper, with screenshots; the drawn "Table Mountain at dusk" is kept for good, drawn and as
1920x1080 and 1024x768 pictures its test compares with. Visit 4's stick is built. Left open:
visit 4, then the release.

### 7 December: the wallpaper

At 08:52 on Monday 7 December 2026, out for a run on the beach at Bloubergstrand, Chris took
the photo of Table Mountain across Table Bay that becomes PrettyBigRock's wallpaper from M8:
a pretty big rock, a few kilometres from where PrettyBigRock is made. It is in
`art/wallpapers/table-mountain-from-bloubergstrand.jpg`, as it came from his phone with its
place and time kept (his choice), under CC BY-SA 4.0, credited to Christopher Cameron-Dow;
`art/wallpapers/README.md` records the moment. The same day he decided that the drawn "Table
Mountain at dusk", from 1.3, stays in every release, drawn by code (note 0024, Changes).


### 7 December: visits 4 and 5, and the release

Visit 4's stick wouldn't write: Rufus 3.1 stopped at 13.5% with a write error, through a USB
hub. Wiping the stick with diskpart's `clean all`, plugging it in directly and Rufus 4.16 wrote
it; later, Rufus 4.16 wrote through the adapter too, so the release recommends 4.16 and only notes
3.1's failure. Our own image writer joins M8. On Roxy: one UEFI entry now, Notepad scrolls,
Terminal reflows. Two findings. Notepad started from the menu and then Open… could show a file
another Notepad already showed: the picker now asks the sandbox manager first
(`pbr.sandbox.bring_forward_open`, note 0025, Changes), and the other window comes forward
instead ("That file is open in another Notepad window."). And a Terminal scrolled back jumped
to the prompt on a resize; it now keeps the same text at the top. Chris's questions about two
people changing one file led to note 0035 (files that change: versions, refused overwrites,
watching, durability defined, and later snapshots and shared editing), accepted for M8. Visit
4's log also showed Files logging its folder 1,911 times: PBR LOGS' growing log changed the
folder, which Files logged, which grew the log. Files now logs names and kinds only (note 0034,
Changes: a watcher never logs routine refreshes).

Visit 5 (BIOS only) passed every check. The release build's boots then found two races, both
fixed before the release: ARM64's storage service could look for disks before the AHCI
controller had started (it now waits for controllers still starting), and the desktop test
could compare the desktop before the taskbar was drawn. CI passed on `ade2cf9`. Chris asked
that the notes not claim SATA works on real hardware (it's tested in QEMU only), approved them,
and `2.0.0-alpha.2`, "real computers", was published as a pre-release: the first
PrettyBigRock 2 that starts on a real PC from a USB stick, with a USB keyboard and mouse and
its files on the stick. `m7` was merged into `main`; M7 is done, and M8 (networking) is next,
starting with its notes.

### 7 December: M8 begins

Chris asked for M8 to start. Branch `m8` from `bf0d82f`; `docs/m8-plan.md` drafted as M7's
was: the notes M8 needs (0036 to 0043), thirteen questions, and an order of building in which
fuzzing comes before any packet arrives. Chris read Roxy's Ethernet chip from its Ubuntu: it
runs Realtek's own `r8168` driver, installed because Linux's `r8169` often left the link down
at start; `ethtool -d` gave the transmit configuration register, `0x2F200700`, XID `0x2c2`, an
RTL8168E. Roxy has no global IPv6 address. Chris wants the image writer to have a window, after
a command-line version, and agreed with every other recommendation: `cargo fuzz` as a test-only
exception to "no third-party packages", our own cryptography with TLS 1.3 only and Mozilla's
roots, three levels of network capability with DNS in the service, Chris holding the release
key offline, NTP then NTS, updates from a file in M8, and `2.0.0-beta.1` at the end (an
`alpha.3` midway if wanted). Next: the notes.

Note 0036 (kernel interface 1.6, random numbers) drafted and accepted from its key decisions.
Chris then asked whether recent AI progress in cryptanalysis should change the plan: plan Q14
makes TLS's key exchange hybrid post-quantum from the start, signs releases with Ed25519 and
SLH-DSA together, makes algorithms replaceable, uses the highest standard levels for our own
long-lived keys, and adds a stage whose only job is to break our cryptography. Chris agreed.

Notes 0037 (network devices, the RTL8168E with its link retried and logged), 0038 (the stack,
the network as a capability, kernel 1.7's clock adjustment), 0039 (cryptography, TLS 1.3 and
HTTP) and 0040 (PNG and JPEG, screenshots on Print Screen only, the photo wallpaper cropped
around a focal point) drafted and accepted from their key decisions.

Note 0041 (time zones by place from the IANA tzdb, compiled by our own `cargo xtask tzdata`
and checked against `zic`; kinds of file as media types in `lib/mime`) accepted. Chris asked
whether to drop the `+HH:MM` form: kept, typed only, since an offset doesn't name where the user
lives; the dialog and `zones` offer places and UTC, as other systems do.

At Chris's request note 0041 gained clocks for Mars (Mars Coordinated Time and local mean solar
time by NASA's Mars24 method, sols counted by the Mars Sol Date) and a `clocks` setting showing
up to four extra zones of any world on the taskbar; fixed offsets are now also recorded as what
ships at sea keep.

Note 0042 (reproducible builds, a release manifest signed with Ed25519 and SLH-DSA, release
and root keys, verified boot, two slots with one try, Secure Boot with our own key, the image
writer) accepted. At Chris's request the release keys are a passphrase-locked file kept in his
password manager or cloud drive rather than on a USB stick; a hardware security key is an open
question.

Note 0043 (fuzzing first and always, `tools/testnet.py` as a pretend router with a hostile
mode, the configurations' networks, a 72-hour soak, the two reviews, four Roxy and two Harriet
visits, the stages, `2.0.0-beta.1`) accepted. Caught afterwards: Harriet's Secure Boot test must
not enroll the published test key (anyone could sign with it); it gets a key of its own,
removed after the test.

Note 0044 (clocks for other worlds: a sourced catalogue of planets, moons, small bodies,
spacecraft and worlds beyond, showing only what is known) accepted. Every M8 note is now
agreed; building starts with stage 0's log levels.

Stage 0's log levels (note 0032, section 2): every `println!` in the services, drivers, apps and
libraries is now `error!`, `warn!`, `info!` or `debug!` (Sonnet, reviewed by Opus, who raised a
lost settings save to an error). Lines the boot tests read stay at info. Checks, host tests and
the x86-64 UEFI boots pass locally; CI runs the rest.

Stage 1 began: the `fuzz/` workspace with its pinned nightly, `cargo xtask fuzz`, a CI job that
runs every fuzzer for 30 seconds on each push and a nightly workflow that runs each for an hour
(keeping corpora, opening an issue on failure). The first three fuzzers (archive, manifests,
USB descriptors) found nothing in their first runs; the archive's fuzzer builds real archives,
changes bytes and puts the checksum right, which took its coverage from 46 to 359 edges.

Fuzzers for every existing parser (Sonnet, reviewed by Opus): 14 in all, each clean for 30
seconds. The `elf` fuzzer found a real bug within seconds: a segment in the address space's
last page passed `check_segments`, but rounding its end up to a page overflowed in
`Segment::pages`, so a hostile program file crashed `Program::parse`; a test, then the fix
(`a2cfb24`). The interfaces fuzzer's hand-kept list of 334 decoders was replaced by tables the
interface compiler now generates (`DECODERS`, `ROUND_TRIPS`, gathered in `pbr_interfaces::ALL`),
so nothing new goes unfuzzed. The licence check no longer walks build output.

Chris settled compatibility: nothing before 2.0.0 binds PrettyBigRock 2's design, neither its
alphas nor 1.x, which was a test of whether Claude could write an operating system at all.
Matching 1.3 was a yardstick for M5 and M6, never a standard. DESIGN.md (section 17) and
ROCKFS.md say so; what already reads 1.3's disks stays while it costs nothing.

Stage 2, files that change (note 0035, sections 1 to 4), built. RockFS's first feature flag,
`change_counts`, in Rust and Python; versions; drafts as copy-on-write extent lists sharing the
file's blocks, with orphans for blocks a draft still uses (two tests were checked by breaking
that protection on purpose); `pbr.file` 14 to 16 and `Changed`; drafts in memory for FAT32;
file watches. The hostile-client test found a draft that could read through a write-only
capability: drafts now have exactly their maker's rights. Apps save through drafts
(`save`/`overwrite`), and Notepad reloads or warns when the file it shows changes, and asks
Overwrite, Reload or Save a copy. The desktop boot checks it with Terminal's `write`.

Stage 3 built. Kernel interface 1.6 replaces SplitMix64 with a SHA-256 pool and per-core
ChaCha20 generators with fast key erasure, ready before the first program; the report says
`Random: firmware seed, RDSEED, jitter` on Impala, jitter alone on the Roxy-like machine.
`lib/crypto` gained SHA-2, SHA-3/SHAKE, ChaCha20-Poly1305, Ed25519, SLH-DSA-SHAKE-256s, BLAKE2b
and Argon2id. Reading against the standards caught a lost carry in Poly1305 and a reduction
starting one shift too high in Ed25519 before any test ran; a cross-check that silently skipped
(a NUL byte in its script) was found. SLH-DSA and Ed25519 match OpenSSL byte for byte.
`drivers/virtio-rng` (Sonnet, reviewed) feeds QEMU's generator to the pool. Committing a
`Cargo.toml` a subagent was editing broke CI for an hour; while subagents work, only my own files
are staged.

Stage 4, pictures (note 0040), built. `lib/jpeg` (Sonnet, reviewed) decodes to exactly
`djpeg -dct int`'s pixels at every scale; `lib/deflate` and `lib/png` pass PngSuite; all three
are fuzzed. Screenshots break note 0022's "no app sees another's pixels" on purpose and as
narrowly as possible: only the `Capture` flag, only for the last Print Screen press, once, within
5 seconds. The note's Open needed a new sandbox badge, the opener, which may only hand its one
file to an app that opens files. The photo, the screenshot tool and Paint's large pictures took
a session from 96 to 224 MiB and the test machines up by 512 MiB or more, which the self-test's
three sessions at once forced. CI without KVM found two things the KVM runs hid: the desktop made
the photo between events, keeping a click past the second within which a menu may open (now a
thread of its own), and the boot test reading a closed dialog's description (now it waits for the
new one). A test still treating event 104 as unknown broke CI for a day: after changing a shared
library, run all the host tests.

Stage 5, time zones and kinds of file (note 0041), built. `cargo xtask tzdata` compiles IANA's
tzdb 2026f (checked against its signature) into a 79,665-byte table that `lib/tz` reads without
a heap; it agrees with `zic` and `zoneinfo` from 1970 to 2500. Mars's clocks follow Mars24 in
exact integer nanoseconds. `lib/mime` gives 61 kinds their registered names (ours in the `x.`
tree), and manifests' `opens` now names them. Chris asked whether `set timezone` with nothing
after it could clear a setting by accident; it could, so `set KEY` now shows a setting and
`unset KEY` clears it. The desktop (Sonnet, reviewed) shows each clock in its zone and sets its
timer for the next minute any clock shows, so a change of summer time needs no polling; the
dana boot proves it by starting its clock 100 seconds before London's clocks go forward. Review
caught a popup that a second click reopened and log lines that looked like the clock's. Three
lessons: `*.bin` in `.gitignore` kept the zone table out of git, so every CI run failed while
local runs passed (check `git status` for generated files a new crate includes); the fuzzers,
a workspace of their own that `cargo xtask check` doesn't compile, still used a function the
shell had dropped (build them after changing a library's public functions); and a
`PBR_QEMU_ONLY` that matched nothing ran no boot and reported success (now an error). Chris
left proven cryptography as an open question, to decide before stage 8. CI also showed the screenshot
call on two screens taking 34 to 37 seconds against a 30-second limit on its emulated debug
machines, passing once and failing the next time; it now has two minutes. CI is green on
`c191406`.

After stage 5, at Chris's asking: the file picker shows times in the user's time zone and
follows a change while it is open. It has a `pbr.users` of a fourth kind, which the users
service lets call `settings` and `watch_settings` and nothing else, refused before any call's
own checks; settings watches are now kept per kind of capability, so the picker's doesn't
replace the desktop's. Screenshots are drawn on a thread of their own from a snapshot the event
loop copies, so the display server never pauses for one. Writing the snapshot's test showed
that every screenshot since stage 4 had been black (a stride in bytes, which the canvas refused)
and that a 1x screen beside a 2x one filled a quarter of its part; the boot test had checked
only the size. Real screenshots then filled the 4 MiB test Home volume, which grew to 24 MiB;
the self-test, which still expected 4 MiB, failed on CI because only the desktop boot was run
again locally (after changing a test disk, run both boots). CI is green on `6b263a9`. Open for
Chris: whether windows may be left out of screenshots.

Stage 6, network devices (note 0037), built. `pbr.net` is the one interface every network
card's driver serves, and `lib/netdev` both sides of its packet area: four rings and 896 slots of
2 KiB, each side checking every slot number and length the other gives, host-tested against a
hostile other side and fuzzed. The shared server in `lib/driver` hands out the area and doorbells
and takes them back at each `open`, so a second `open` takes the card over rather than being
refused (a crashed network service can always open it again). virtio-net (Sonnet, reviewed)
sends the card's header from the driver's private memory, so the service can't ask the device
for anything. `lib/rtl8168` was written from the data sheets' registers, the IEEE PHY registers
and the patch file's format, not from Linux's driver: only the RTL8168E is driven, and its PHY
patch arrives through a new `firmware PATH` manifest key and `PBR_FIRMWARE` at build time.
Realtek's own patch file loops to poll a register, so the note's "no loops" became "every run
bounded"; the note's 1024 slots didn't fit in 2 MiB beside the rings. The self-test plays the
network service: QEMU's router answers ARP through virtio-net on three configurations, the
driver refuses a hostile service's slots and lengths, and survives four kinds of crash; ARM64 at
EL2 has no card, on purpose. A fresh driver never asked for the doorbell, so the first slots
lent rang nothing (found writing the self-test). Chris, on polling: fine where hardware gives no
event, never where it's lazy; both drivers had fallen back to a 10 ms timer without MSI, though
the device manager gives such a card its wired line, so they now take the line and poll only
when given no interrupt at all, and the Roxy-like configuration's card has no MSI-X so the wired
path is booted. Roxy's visit 1 (`docs/roxy/m8-visit-1.md`) shows the link with the patch and
without; counting received frames moves to visit 2, since until the network service exists
nothing lends the card buffers.

After stage 6, Chris accepted note 0037's changes (open taking over on my recommendation) and
asked whether 896 slots were enough and what other systems do. Enough for a gigabit card: each
card holds only 256 frames at once in its own descriptor ring, and other systems' gigabit rings
are 256 to 512 by default. But the fixed layout would have had to change for faster cards and
jumbo frames once the network service relied on it, so the packet area now describes itself:
the driver's manifest chooses its size, the driver lays it out (982 slots in 2 MiB, the rings
now only as big as they need) and writes a header, and the service accepts only exactly what a
driver would have worked out. The fuzzer now chooses the area's size and rewrites the header.
Chris left the self-tests' waiting to my judgement: they now wait for the device manager to say
the list changed, through a client with a badge of its own (the device manager keeps one watch
per badge, and unbadged ones pile up until the oldest is dropped, which would have pushed out
the USB test's own watch), instead of asking every 2 to 50 ms. The crash test's load threads
still pace themselves on purpose.

Roxy, M8 visit 1a (Chris, 11 and 12 December): ten starts of the patched stick, five through the
BIOS and five through UEFI, with a cable to PItato. Every one declined the network card as XID
0xfcf: all ones. The device manager leaves each device's memory decoding off until its driver
turns it on, and `drivers/rtl8168` read the version register before doing so. QEMU has no
RTL8168 and the simulated chip had no switched-off state, so only real hardware could show it.
Fixed in `ec05b67` (memory on first; a register reading all ones is `NotAnswering`, never an
unknown chip). The rest of the starts were clean; the time zone, Mars clocks and the photo
wallpaper looked right on Roxy. Sticks for visit 1b are built.

Visit 1b's first start (14 December, patched stick, BIOS): the card came up as it should, XID
0x2c2, the PHY patch run (980 instructions, about a second), MSI, and the link at 1000 Mbit/s full
duplex on the first try, 3.8 s after the driver started. The firmware had left ASPM off. The other
nineteen starts are to come.

While Roxy's visit waits, `tools/testnet.py` (note 0043, section 2), which note 0043 lets go ahead
of stage 7: a stand-in home router in Python's standard library, written from the RFCs, with
DHCP, router advertisements with RDNSS, DNS for `test.pbr` over UDP and TCP, NTP, ping and a small
TCP server for HTTP, DNS and echo. It reads frames from QEMU's `-netdev stream` or, as root, from
a real port (PItato's, for visit 2: the docstring says how to keep Linux itself off that port).
The router does no I/O of its own, so 19 tests drive it with their own clock from packets built
byte by byte, through loss and zero windows. Writing them found two of its bugs: TCP's checksum
written at UDP's offset, on top of the sequence number (a ones'-complement checksum adds up
wherever it sits, so the test now checks its field too), and DHCP's `ACK` (5) overwritten by
TCP's `ACK` flag (0x10). The check against Linux's own clients in a network namespace needs root,
which Impala's AppArmor and `sudo` don't give a session, so it runs first on GitHub's runners.

Visit 1b, the rest of the patched stick (16 December): starts 2 to 5 through the BIOS and 6 to 10
through UEFI matched the first exactly. XID 0x2c2, the PHY patch run, MSI, and the link at 1000
Mbit/s full duplex on the first try every time, 3.8 to 4.1 s after the driver started (about 3 s
of it auto-negotiation); no ASPM to switch off. Ten of ten. The unpatched stick's ten starts
decide whether release images need the patch.

Visit 1b, the unpatched stick (16 December): ten of ten as well, five through each way in, the
link at 1000 Mbit/s full duplex on the first try, 3.3 to 3.9 s after the driver started (the
patched stick's 3.8 to 4.1 s includes the second the patch takes to load). Auto-negotiation on
its own was a little slower and less even without the patch: median 3.3 s, up to 3.76 s, against
3.0 s and at most 3.02 s with it. Twenty starts, no warnings. Whether release images carry the
patch (note 0037's open question) is Chris's to decide from these.

Chris decided release images carry the patch (note 0037, Changes): it costs nothing that shows,
and Realtek ships it for faults a test with one cable can't find. Like Intel's microcode, it is
now fetched and checked rather than taken from whatever the building machine has:
`xtask/src/firmware.rs` pins the file by its SHA-256 sum (the same bytes in linux-firmware's
`20261124` tag, in Ubuntu's `/lib/firmware` and on Roxy's sticks), `cargo xtask firmware` fetches
it into `build/firmware`, and a build given `PBR_FIRMWARE` refuses another version or a missing
file. Realtek's licence asks for its notice to go with the file, so it does, in the archive and
on the boot partition as `PBR/firmware/rtl_nic/r8169.txt` (the boot partition keeps 8.3 names
only, which the first try at `LICENSE.r8169` found).

**Stage 7 begins** (16 December; Chris: "Go for it", with PItato as the test network for visit
2 too). `lib/net`, the protocols with no I/O, in layers, each committed with its tests:
- The wire formats (`37355d1`): Ethernet, ARP, IPv4, IPv6 with extension headers, ICMP, ICMPv6
  with neighbour discovery and MLD, UDP, TCP's header and options. Every refusal the RFCs make
  compulsory is made with a reason the stack counts; IPv6's parameter problems say where.
- The stack's core (`799d339`): `receive`, `poll`, `transmit`, `event`. The tables are ordered
  maps, not hash tables keyed with a secret: nothing an attacker chooses can make a lookup slow,
  and there is no secret to keep (note 0038, Changes). Two stacks on a simulated wire ping each
  other and pass a 20,000-byte datagram in fragments both ways. The first try kept only three
  frames waiting for a neighbour's address, losing most of a fragmented datagram; now 64 a
  neighbour and 256 KiB a card.
- DHCP (`ee24a3d`), anonymous by RFC 7844, with three ARP probes before an address is used and
  a defence of it afterwards.
- SLAAC and MLD (`73f83a7`). A timer whose moment had passed (an address's preferred lifetime)
  stayed in `poll`'s answer and made a test spin until the runner's time limit; deadlines now
  count only what is still to come, and the test helper fails on a timer that never clears.
- TCP (`a6352bc`): RFC 9293's machine with RFC 7323, SACK, RFC 6298's timer, CUBIC in whole
  numbers, SACK-guided NewReno recovery, RFC 5961's challenge ACKs, RFC 6528's sequence numbers
  and SYN cookies past 1024 half-open. A connection not yet accepted offers a zero window, so
  nothing is held for it. Its tests found a real gap: with a little room left in the receiver's
  window and nothing in flight, silly-window avoidance held the sender back with nothing to wake
  it; RFC 1122's override timeout (200 ms) now sends what fits. They also found the CUBIC test
  wrong rather than CUBIC: on a 50 ms path the Reno-friendly window leads, as RFC 9438 means it to.
- DNS (`d5dd0f9`) and NTP (`0be6b81`). The NTP tests' first failures were the test bus moving its
  clock before delivering what the client had just sent, which made every answer seem a second
  or two late; the client was right.
- The cross-check (`e22b780`): `lib/net` against `tools/testnet.py` over QEMU's stream link, in
  real time: DHCP, SLAAC, pings both ways, five kinds of name (one over TCP), 10 MiB and 1 MiB
  pages checked byte by byte, NTP's slew. Everything agreed the first time it ran.

17 December: `testnet.py` answers NTP on 192.168.77.1, .2 and .3, DHCP naming all three, so Roxy's
clock can be stepped during visit 2 (PrettyBigRock steps only when three servers agree; Chris
chose this over relaxing the rule or doing without). The three are one clock, which the visit
sheet will say. The `lib/net` cross-check now asks for a five-second step and gets it exactly.
Kernel interface 1.7 (`adf9278`) and granite's byte rings for TCP with `pbr.network` and
`pbr.socket` (`8053db2`) are in; CI is green on both.


17 December, later: **`services/net`**, the network service (note 0038).
- Building it found a hole in the note: the app was to make the TCP rings' memory and give it to
  the service, but whoever holds a memory capability's ancestor can revoke it and unmap it from
  under the service (note 0022 refused app-made window buffers for that reason). Now the app
  *moves* its original, and the service checks it has one: `handle_info` sets bit 32 for a
  capability with nothing above it (folded into kernel 1.7, which hasn't shipped; `c084520`).
- Watched badges can only be minted by an endpoint's receiver, so the sandbox manager can't
  badge `pbr.network` itself: `pbr.network.control`'s `grant` makes them (`49e65c2`). Sockets
  are capabilities derived from the grant they were made through (note 0013), so revoking a
  grant takes every socket in the kernel, and the service hears each go.
- One main thread runs the stack. An endpoint binds one notification, so each card has a small
  thread that waits on the card's doorbell and makes the driver calls; every app's socket rings
  the main thread's notification with a bit for its socket (modulo 60). The driver now hands
  over its doorbell with the right to signal it, for the kernel's "driver gone" and the main
  thread's requests: the first boot found `watch_receiver` refused without it.
- Rings are `2 × (C + 4096)` bytes, not a power of two: a ring's header comes before its
  power-of-two data, so halves of a power of two would each hold a quarter.
- The first boot that got as far as TCP passed 600 KiB each way at once; the last read then
  waited for ever, because `state` said "closing" for a connection both ends had finished. It
  now says "finished" whenever the other end has, which is what a reader needs.
- The debug images no longer fitted: the EFI system partition grew from 96 to 128 MiB, and the
  stick image to 514 MiB (it now needs a 1 GB stick). `lib/net` is built optimised in debug
  builds, for speed in the emulated boot tests.
- Manifests, rules and the sandbox manager grant the network like a place; the shell has it.

17 December, evening: the rest of stage 7's software.
- The shell's `net`, `ping`, `lookup` and `fetch URL`. `fetch` was already the M6 summary, so it
  takes an optional URL. `net` reads `pbr.sysinfo`'s new `network`, which the users service
  answers from `pbr.network.control`'s new `status`.
- The permissions viewer and `grants APP` show an app's network (level, why, listen ports, open
  sockets); `revoke APP network` and the viewer's Take back revoke the grant. For the counts,
  `grant` now answers the grant's number and `sockets` counts under it.
- The stable-address secret: the users service reads or makes `System/network/secret` and gives
  it with `set_secret`; the stack makes its IPv6 addresses again if they came from the start's
  random secret.
- The shell self-test now runs with the network service and types the commands into the
  sandboxed shell, over loopback, ending with `revoke shell network` and a lookup that fails.
  In it, `net` shows no IPv4 router or DNS servers: QEMU's `restrict=on` leaves those options out
  of its DHCP answer (the network service test still pings 10.0.2.2, which is on the link).

17 December, night: stage 7 ends. CI passed on `f64f96c` on all four configurations, both boots.
- Roxy visit 2's stick is built (`build/release/roxy-m8-visit2.zip`, `docs/roxy/m8-visit-2.md`),
  and was first started in QEMU on the Roxy-like machine with `testnet.py --stream` as its
  network: DHCP's 192.168.77.100, link-local and `fd77::` addresses, and the clock stepped by
  +301.8 s against `--ntp-offset 300`. A second start of the same stick kept its stable
  addresses (the saved secret); only the temporary one changed.
- Two small fixes from reading those logs: the clock step's line lost its minus sign under a
  second (`d58bc70`), and a card's addresses were logged twice for one change (`e6907f9`).
- Seen, not fixed: with no NTP offset a start is stepped by about +1.3 s. The loader reads the
  battery clock in whole seconds, a moment before the kernel's clock starts counting, so every
  start begins a second or so behind until NTP corrects it. Reading the clock as its second
  ticks over would make it a few milliseconds; it matters only with no network.
- Still to come in M8's network work: `testnet.py`'s hostile mode (note 0043, section 2) and the
  sandbox's control capability surviving a network service restart.
- CI on `d6790ec` failed once, on ARM64 UEFI's desktop boot: after the file picker was
  cancelled, the runner clicked Notepad's taskbar button from a screen description taken before
  the focus came back to Notepad, and so minimised it (the race `close_app` already waits out).
  The runner now waits for the picker's window to go first.

18 December, small hours: three pieces of M8's network work while Roxy's visit 2 waits.
- **After the network service restarts, apps ask for the network again** (Chris chose this;
  note 0038, Changes, 18 December). An app granted the network also gets, at role 1007, a
  `pbr.sandbox` capability that may only call `network_again`; the sandbox manager answers
  another copy of a live grant or makes a new one, and refuses a grant taken back. It watches
  `pbr.network.control`'s receiver, drops every kept grant when the service goes (the new
  service numbers grants from 1 again, so an old number could name another app's), and asks the
  users service's new `network_control` (through a capability that may call nothing else) at
  once and then after 0.25 s, doubling to every 8 s, until the new service answers; users hands
  over the secret each time. `lib/socket`'s `Network` asks again by itself, once, when a call
  fails because the service went; the shell uses it. The shell self-test crashes the network
  service under the shell before `net`.
- **The test networks of note 0043, section 3**: the runner starts `tools/testnet.py` beside
  QEMU on x86-64 UEFI and (IPv6 only) ARM64 UEFI. The card test now asks for whichever router
  is there; the service test pings the router its routes name, looks up `test.pbr`, fetches a
  1 MiB page and checks every byte, and sees the clock stepped by testnet's NTP (1000 s ahead in
  self-test boots; agreeing with the machine's clock in desktop boots).
- **Hostile mode**: six attacks the self-test asks testnet for over UDP port 7777 (checksums,
  fragments, a flood, forged resets, router advertisements, forged DNS), each followed by a
  ping and the page, over each family; the service's memory settles about 175 KiB above where it
  was after the first attack and stays there. Its first runs stalled a fetch after the forged
  resets: testnet's capture (new `--pcap`, `PBR_TESTNET_PCAP=1`) showed the window shrinking to
  zero and the machine answering nothing more. Two bugs:
  - `granite::ring`'s doorbell handshake had Release stores and Acquire loads only, which let
    a processor look before its own store was seen, so the app could sleep on data the service
    never rang for (the store-buffering race; x86 does it). Full fences now, with a test that
    races the two sides and fails without them (note 0008, Changes). Every ring had it: the
    packet areas, input's outbox, sockets.
  - `lib/net` dropped a zero-window probe's byte without answering it (RFC 9293, 3.8.6.1).

18 December, early morning: stage 8a begins, `lib/crypto`. Chris settled note 0039's open
question: fiat-crypto's proven field arithmetic, vendored, and the rest ours.
- `lib/crypto/src/fiat/`: fiat-crypto 0.3.0's 64-bit fields and scalar fields for curve25519,
  P-256 and P-384, unchanged (crate checksum checked against crates.io), with `ORIGIN.md` and
  `SHA256SUMS`; `cargo xtask check` verifies them instead of a licence line.
- Ed25519 moved onto `field25519` (fiat's curve25519); X25519 (RFC 7748) on the same field.
- HMAC and HKDF over SHA-256/384/512.
- P-256 and P-384: one body of curve code over a `Field` trait, Renes-Costello-Batina complete
  formulas, a constant-time ladder, every incoming point checked; ECDH and ECDSA checking.
- RSA checking, PKCS #1 v1.5 and PSS, 2048 to 8192 bits.
- ML-KEM-768 and -1024 (FIPS 203), with no division of secrets (KyberSlash), checked against true
  division for every input.
- Every one is checked against its RFC's or standard's vectors, taken from the documents' text by
  script where I had first typed them from memory (one X25519 vector I'd typed was wrong; the code
  was right), and against OpenSSL 3.5: signatures, ECDH, ML-KEM keys from the same seed, each side
  decapsulating the other's ciphertexts, and the same implicit-rejection secret.
- A lesson: `cargo xtask check | tail -1 && git commit` commits on a failed check (the pipe's status
  is `tail`'s). `7a960d9` went in with an undocumented enum; fixed in `74f3e54`, and checks now
  gate commits on their own exit status.
- Next: AES-GCM and AES-SIV (bitsliced in software, as note 0039 section 2 says, plus AES-NI and
  ARMv8's AES instructions), then `lib/x509`, `lib/tls`, `lib/http`.

18 December, evening and night: stage 8a carries on.
- `lib/crypto`: AES-128/256 and AES-GCM without tables (the S-box computed on 16 bytes at once
  in a u128, GHASH bit by bit with masks), AES-SIV-CMAC-256 for NTS.
- `lib/x509`: a strict DER reader; certificates read into their parts; signatures through
  `lib/crypto`; path building (bounded, trying alternatives) with dates, CA flags, path length,
  key usage, serverAuth, name constraints, distrust-after and RFC 9525's name matching; fuzzed.
- The root store: NSS 3.135's `certdata.txt` in `data/roots`, `cargo xtask roots` making
  `lib/x509/src/roots.bin` (113 roots for websites; three SHA-1 self-signed ones read as roots
  only; the one P-521 root left out). DESIGN.md section 14 now lists fiat-crypto and the store.
- `lib/tls`: TLS's encoding, the three suites, the key schedule and records, all matching RFC
  8448's trace byte for byte; the client state machine, which completes handshakes with
  `openssl s_server` for RSA-PSS, P-256, P-384 and Ed25519 servers, every suite, and
  X25519MLKEM768, X25519 and P-256 (by HelloRetryRequest), and refuses wrong names, untrusted
  roots, expired certificates and TLS 1.2; fuzzed.
- `TlsStream` (in `lib/tls`, not `lib/socket`: the licence question, note 0039's Changes), and
  the shell's `fetch https://`. `PBR_BUILT` (the last commit's time) tells an unset clock from a
  certificate not yet valid.
- HTTPS in the self-test: `testnet.py` serves TLS 1.3 with a test CA's certificate
  (`tests/data/tls`, the CA's key deleted), and the network service test fetches a page over
  TLS through PrettyBigRock's own stack.
- Open for Chris: the licence of `lib/crypto`, `lib/x509` and `lib/tls` (GPL now; MPL-2.0 would
  let any app use TLS through `lib/socket`).

22 December: HTTP finished for `fetch`, and a fuzzer for it.
- Wycheproof's vectors (18 December) found Ed25519 accepting small-order keys; refused now.
- `lib/http` (HTTP/1.1, every body framing, redirects) replaced the shell's own HTTP/1.0 code.
- Its fuzz target found, within seconds, that a URL's host could hold line breaks, which would
  be written into the request, and then that a chunk line's limit depended on how the line
  arrived. Reading the code around them found interim answers taken for the real one,
  `/login?next=https://...` redirects refused, relative redirects going to the wrong folder,
  and escape codes let through to the terminal. All fixed; 2.5 million runs since, none failing.
- `fetch URL FILE` saves through a draft (`pbr_files::File::rewrite`). The shell self-test
  fetches the test network's 1 MiB page through a redirect, and `check_shell_after.py` compares
  the file on the disk with what was served.
- AES and GHASH with x86-64's own instructions: 993 MB/s against the software's 7. The two are
  compared on every vector, every pair of bits in GF(2^128), and messages of every length to 300.
- The value barrier (`lib/crypto/src/hide.rs`) around every choice a secret makes; no measurable cost.
- CI's BIOS desktop boot failed once on `e6578ad`: the picker's file "couldn't be given",
  `BadCapability`. Two emulated runs on Impala, one under load, got past that step. The sandbox
  manager's limit for a file's server to answer went from 2 s to 8, and the log now says why such
  a check fails.

25 December: stage 8a's last large pieces.
- `lib/crypto`, `lib/x509`, `lib/tls` and `lib/http` are MPL-2.0 (Chris left the choice to Claude).
- Kernel interface 1.8: a word in the system data page says which optional instructions every
  core has. AES on ARM64 uses `AESE`, `AESMC` and `PMULL` through it.
- `cargo xtask timing`, in the style of dudect. It caught Ed25519 signing at once: the compiler
  had made a branch of the one mask that had missed the value barrier, in the reduction of the
  signature's one-time secret. t was up to 267; fixed, it is 2 after three times as long.
- NTS (note 0039, section 7): `Client::export` in `lib/tls`; the formats in `wire/nts.rs`; key
  establishment in `nts.rs`; and votes in `ntp.rs`, where a proved server counts twice and, once
  one has answered, plain servers alone can't step the clock. `testnet.py` has a second
  implementation, and the client worked with Cloudflare's and Netnod's servers first time.
- Lost an x86-64 boot to editing `testnet.py` while it ran: the runner starts it from the source
  tree, so leave `tools/` alone during boots.
- The nightly workflows are on `main` too (Chris agreed), testing `m8`: GitHub runs schedules
  only from the default branch, so they had never run.

25 December, stage 8b, round 1: seven separate Claude sessions, a part each, told to break it.
- They found about seventy things, from serious to trifling, nearly all proved with a failing test.
  Nobody could forge a signature, pass as a server or read a connection. The ones that mattered:
  - **the kernel could give two threads the same random bytes**, if one was interrupted at the
    wrong moment just after a reseed (note 0036);
  - **any version 1 certificate worked as a CA**, so an old server certificate's owner could have
    made one for any site;
  - **a stranger's certificates could keep a caller busy for half a minute**, by an RSA exponent
    as long as the key: two sessions found it separately;
  - **an HTTPS page cut short looked whole**, and `fetch` would have saved it;
  - **one dishonest NTS operator could move the clock ten seconds a day**, which the note's own
    rules allowed. Section 7's rules are new;
  - private keys and connection keys left behind in memory, in a dozen places.
- All are fixed, each with its test: `xtask/tests/kernel_rng.rs`, `lib/x509/tests/review.rs`,
  `lib/tls/tests/` (a server that can send anything), `lib/crypto/tests/`,
  `lib/net/src/ntp_hostile_tests.rs`, `lib/http/tests/hostile.rs`. None of it was in a release.
- What made the difference: a separate session starts from "how do I break this", not from
  "this is how it works". The clock's rules were mine, with tests that passed.
- `wipe::Secret`: moving a value in Rust copies its bytes and forgets the old ones, so a key type
  with `Drop` isn't enough. Keys now live on the heap, and only the pointer moves.
- A rule of RFC 5280 (dates before 2050 in the short form) had to go: one of Mozilla's roots breaks it.
- The nightly timing workflow, started by hand from `main`, tested `m8` and passed on both kinds
  of processor.

25 December, stage 8b, rounds 2 to 4.
- **Round 2** (four sessions, on the fixed code): no way in from outside. A simulator of the clock,
  85,000 days of it, found that my new rules still let one dishonest operator outvote the only
  plain server that contradicted it, and lost the clock for good on some honest networks. Secrets
  were still on dead stacks in other forms, which no wiping of variables reaches: hence
  `wipe::clearing_stack`. Two of round 1's stricter rules refused honest certificates and sites.
- **Round 3** (two): only small things, except that round 2 had broken the clock on networks without
  IPv6. The logic was in `services/net`, where nothing tests it; it is now `lib/net`'s `Timekeeper`.
- **Round 4** (one, the clock): its rules held. It joined the two simulators, and found two old
  faults below them: IPv6 addresses made without end by one router advertisement, and DNS over TCP
  asked for without limit.
- **Worth keeping in mind**: each round's worst finding was in the fixes of the one before. Code in a
  service has no host tests, so logic belongs in a library, with the service only driving it.
- **CI failed once** on `28c8a40`, on the runner: it read the serial log while QEMU was in the middle
  of writing a "—", `read_to_string` refused the whole file, and the log seemed empty.
- The self-test's clock check had a fixed limit of 1,000 ns, too little for an emulated machine that
  is slow between two calls; it now works out how much is right.

25 December, the network stack's own review, round 1 (Chris agreed to it before stage 9): four
sessions, on the local network, IP and names, TCP, and the service with its cards.
- About ninety findings, listed in note 0038's Changes. This code had 130 host tests, a cross-check
  against `testnet.py`, fuzzers and a hostile mode, and still lost connections every day the
  temporary address changed. **What the tests had in common**: one card, one address of each kind,
  a server that broadcasts, a reader that keeps up, and runs of a few minutes.
- The simulation of whole connections (seeded loss, reordering, slow readers) was the reviewer's idea
  and found a fault between two honest stacks in seconds. It stays, 60 connections with the tests.
- **Two findings only made sense together**: the service heard that an app had lost the network
  through the same endpoint the app's doorbell led to, and the kernel always brought rings first.
  Kernel receives now take turns (note 0008).
- A connection we open is `held` until the service has heard that it is open: whoever drives
  `lib/net` must call `tcp_ready` on `TcpConnected`, or nothing is sent.
- The logic of `services/net` still has no host tests. The limits per app went into `lib/net` so
  that they do.

25 December, stage 9 begun while the reviewers worked (note 0042): builds are **reproducible**. Two
release builds on Impala, in different folders with different toolchain and Cargo folders, time
zone, language and umask, are the same in every file (`cargo xtask compare A B`). The data disk's
clock and ID were the only things in the way. `lib/release` reads and checks signed manifests.

25 December, the network stack's review, round 2 (two sessions, on round 1's fixes).
- **The pattern held**: round 1's worst fault was in a fix. TCP was right by every test and up to
  twice as slow as before on clean paths, because nothing measured time. `PBR_PATH=n PBR_TRACE=1 cargo
  test --release -p pbr-net --lib how_long -- --ignored --nocapture` shows what one path does.
- What the traces showed, in order: a lost retransmission found only by the one-second timer; a
  recovery that fell silent with a whole window lost behind it; a second cut taken from the paced
  window instead of from the target.
- The kernel could put a service to sleep for good if a call to it couldn't be copied. It was older
  than this review; the reviewer found it by compiling `endpoint.rs` for the host.
- One more session looks at the reworked recovery.

25 December, the network stack's review, round 3 (one session): six faults, all in round 2's new code
but one, each small to fix. The kernel's and the service's changes held.
- **Three rounds, seven sessions, about 115 findings.** Rounds 2 and 3 found fewer and smaller faults
  each time, but always in the newest code. What helped most was new kinds of test: whole connections
  over bad paths, paths with a speed and a queue, weeks of ordinary networks, the kernel's endpoint
  on the host, and paths that pause.
- The fuzzer never got past the handshake of the connection it opens, once connections had to be told
  to go on; it does now.

26 December, stage 9: verified boot in the UEFI loader (note 0042, Changes).
- The network review's last code passed everything on Impala (host tests, four self-test boots, both
  x86-64 desktop boots), and CI's `reproduce` job passed twice: two users, two days, the same bytes.
- The loader now has a heap, from the firmware's pool, because `lib/release` needs one.
- **The BIOS loader is next, and harder**: its second stage copies the payload to memory in 16-bit
  code before any Rust runs, so it can't choose a slot or fall back. The plan: a way for the 64-bit
  code to call the BIOS (back to real mode for one `int 13h`, and forward again), so that Rust reads
  the disk, checks the slot and writes the boot state, and the assembly does less than now.
- The boot state's two copies should be 4 KiB apart at the end of the BIOS boot partition, not in
  neighbouring sectors: a stick may rewrite 4 KiB at a time, and lose both with one power cut.

26 December, stage 9: verified boot in the BIOS loader, by the plan above but simpler. Once Rust could
call the BIOS it could read the EFI system partition, so the second copy of the system went.
- `bios_call` leaves 64-bit mode in four steps and comes back in one; it worked on the first start.
- The loader takes a stack of its own (512 KiB): 32 KiB below 0x80000 is too little to check an SLH-DSA
  signature unoptimised. Its pages are taken only from what the memory map calls usable and nothing
  else claims, and are handed over stretch by stretch, where one range from 1 MiB up used to be.
- **To try on Roxy**: a real BIOS's `int 13h` from a stick, thousands of times, and how long it takes.

26 December, stage 9: the boot state in both loaders (note 0042, Changes; boot information 1.2).
- An update gets one try, written down and read back before it is made. `verified.rs` has two new cases
  and starts the disk a second time as the first left it: an update stopped before a good start goes
  back to slot A, and one that isn't whole never starts.
- I pushed `f5ebd62` with a failing host test (the stick image's sizes were in the test too): its result
  was lost among a page of numbers printed by another failure. Fixed in `85466d6`. A failing `assert_ne!`
  on a large buffer prints all of it; compare first, then assert.
- Next: `services/update`, which writes a slot, sets the try, and records a good start.

26 December, stage 9: the partition the machine starts from is read-only (note 0042, Changes).
- Until now an administrator's session, and any app given its whole tree, could write to the loaders.
  Found while working out how the update service would reach the disk, not by a test; the self-test
  now tries five ways to write there.
- `pbr.storage.boot` is the only way in, for the update service, which comes next.

26 December, stage 9: `lib/update` (note 0042, Changes), with the power cut at every write in the tests.
- Next, `services/update` around it: the kernel's machine description has to say which slot runs, the
  root program has to judge a good start (the login screen drawn, and a minute without a service
  restarting), and `pbr.users` hands `pbr.update` to administrators for the shell's `update FILE`.

26 December: the first nightly runs, and three failures to look into before the update service.
- **Fuzzing found a real one**: a table whose `_HID` is kept in its own device's configuration space ran
  the ACPI service out of stack. Looking for others like it found two more (note 0028, Changes). Each was
  first made a test that overflowed.
- **The timing test reported P-256's range check on ARM64.** The test treated its two classes of key
  differently; it doesn't now. Whether that was the cause waits for a long run (note 0039, Changes).
- **CI on `574537a`**: a desktop start on x86-64 with UEFI stopped between the loader's last line and the
  kernel's first, and QEMU's control socket answered nothing for 40 seconds. QEMU answers it whatever
  the machine inside does, so QEMU itself was stuck; why isn't known. It is the first time. The runner
  now writes down what QEMU's own threads are doing when that happens (`host_threads`).

26 December, stage 9: **the update service** (note 0042, Changes). `update FILE` in the shell installs a
signed update to the other slot; it has its one try at the next start, and stays after a good start.
- "A good start" is the user at the screen being able to work, then a minute with no service
  restarting. If any was given up on it is never good, so an update that breaks the desktop goes back
  even though the text shell comes up in its place. Boot tests install a good update and keep it, and
  start a broken one and take it back.
- A host test caught that a start could be found good twice. I had started the long check without
  running the host tests alone first; run them first.
- Next: replacing the loaders, only after a good start. FAT32 can now replace a file in one step
  (`replace`), and the BIOS first stage finds the second through six bytes of one sector.

26 December, stage 9: **an update's loaders replace the old ones** after its good start (note 0042,
Changes): `lib/update/src/loaders.rs`, `lib/slots/src/bios.rs`, and two operations in
`pbr.storage.boot`. The storage service refuses to write to the BIOS loader's place in use.
- The boot test caught that a BIOS loader in the second place didn't know which disk it had started
  from. Host tests couldn't: each half was right by itself.
- **To try on Roxy**: a replaced BIOS loader, on a real BIOS.

26 December, stage 9: three things found while looking into failed boots, and **updates that bring new
keys** (note 0042, Changes).
- **An NMI could restart the machine silently** (note 0027, Changes). For days the runner had reported
  "QEMU itself doesn't answer" for stuck x86-64 machines, and I took it for QEMU's fault. It was ours:
  asking for the state reset the machine. One NMI to the exact machine showed it in a minute, where
  15,000 to a simpler one had not: whether it happened depended on where a page landed.
- **CI failed on three commits** because an update took over 15 minutes to install from a USB stick. The
  block cache wrote every 4 KiB page by itself (note 0015, Changes). A trace of the stick's requests
  (`-trace usb_msd_cmd_submit`) showed it at once.
- ChaCha20-Poly1305's timing signal didn't come back in 12 new processes on each processor (note 0039).
- A test left over from the network review had been running on Impala for 21 hours, from a folder long
  deleted. When a session is done with a worktree, look for what still runs from it.

26 December, stage 9: **the UEFI loaders are signed for Secure Boot** (note 0042, Changes): RSA keys and
signatures in `lib/crypto`, Microsoft's Authenticode format and the certificate in
`xtask/src/authenticode.rs`, both checked against `sbverify` and OpenSSL.

26 December, stage 9: **the release step** (note 0042, Changes; `xtask/src/release.rs`): parts anyone can
build again, compared before anything is signed, and builds for a release that trust only the release
keys. Everything else now says that it is a development build.

26 December, stage 9: **the image writer** (note 0042, Changes; `tools/writer`), on Linux and
Windows. Its tests pull the
drive out after every single write, and it has written only to files and memory so far: no real stick.

26 December: **ARM64 starts that stopped in QEMU's firmware** (note 0043, Changes). About one short start in
150 said nothing after the firmware's first line. It was the firmware's random number driver: a second
request from a timer moves the count of answers past the number the first one waits for. The boot tests
now keep the firmware off the network card, which is what asked from the timer.
- What settled it was QEMU's own account of the device's queue (28 requests, 28 answers) beside the
  register that held what the firmware waited for (27). The runner now saves both for any stuck machine.

27 December, stage 9: **the image writer's window on Windows** (note 0042, Changes). It was written on
Linux, where it can be checked but neither linked nor run: CI presses its buttons and takes pictures of it.
- The firmware fix held: 40 rounds of the ARM64 loader starts without a stop, where one in about 150
  starts had stopped before.
- **The pictures found what the tests hadn't**: started by itself, it couldn't read its own key list. Git
  for Windows had changed how the file's lines end (`.gitattributes` forbids it now), the tests use keys of
  their own, and the check that a window had come up was content with the box that said so. Look at
  what a program shows, not only at what a check says of it.
- Both writers are now built on Linux with nothing but Rust's own downloads, and are in the release.
- **`keys new` would have failed at its very end**, after both sheets of paper were written, since
  `keys/release` doesn't exist yet. It now makes its folders and tries its files first. A trial from a
  fresh copy, with throwaway keys, found it; the earlier trial had made the folder by hand.
- The writer's CI jobs really wrote to their disks, on both systems (seen in their logs).

27 December: **a slow start could pick the wrong disk's users** (note 0030, Changes). One CI run failed on
x86-64 BIOS: Dana, just added, wasn't there after the restart. The runner was so slow that the minute
allowed for the stick to appear ran out just before the storage service noticed it, and another disk's
`Home` was used instead. Giving up now needs a fresh look, and quiet, not only a minute.

27 December, stage 9: **a stick for trying Secure Boot on a real PC** (note 0043, Changes): `cargo xtask
secure-boot-trial`, with a key made for it and written nowhere. The visit is optional, and Chris's to choose.

27 December: **checksums copied their whole table for every byte.** One CI run failed on ARM64 at EL2:
Paint took over two minutes to open a screenshot (runs that passed took up to 110 seconds of the 120
allowed). The registers showed a core copying 1,024 bytes to the stack: CRC-32's table was a `const`,
which a debug build writes out afresh at each use. It's a `static` now, and the crate is optimised in
debug builds, as the other byte-by-byte code is.

27 December, **stage 10 begins: clocks for other worlds** (note 0044). The catalogue is in `data/worlds`: 48
worlds, each with its sources, compiled by `cargo xtask worlds` into `lib/worlds`, which says where each is,
how long its light takes, and the time of day there. Its answers were compared with 557 from JPL Horizons and
agreed at the first try, to within two minutes. The comparison also showed that JPL uses finer spin rates
for Ceres and Vesta than the IAU's report. A comment's claim that a spacecraft's path holds for 25 years
was false for New Horizons until its path was taken in steps; it is a test now.

27 December, stage 10: **the clocks can be seen.** Titan's time, Voyager 1's distance (light from it takes 24
hours and 3 minutes) or a TRAPPIST-1 planet's year beside the taskbar's clock, chosen in the Time zone…
dialog; the card over the clocks says more; `date Titan/Huygens` and `worlds` in the shell. A world that can't
tell the time can be an extra clock but not the time zone.

27 December, **stage 11 begins: the soak test** (note 0043, section 4a). With `soak` on its command line the
system counts itself (pages, handles, every kind of kernel object, sockets, volumes), and `cargo xtask soak`
uses the desktop meanwhile and judges the counts.
- **The first plan would have hidden what it was for.** It stopped a service every half hour, all day; each
  restart gives back everything a service holds, so a service's own slow leak could never have shown. The
  stops now come in one stretch a day, with eighteen quiet hours after.
- **The trial found that the desktop's Terminal has no network.** Only the text shell's manifest asks for it,
  and no desktop boot had ever typed `fetch`, though section 2 of the note says that one does. Roxy's second
  visit would have run into it. Whether Terminal gets the network is Chris's to say.
- An 80-minute trial passed: 17 rounds, every service stopped at least once, then an update that lost its power
  before it had proved itself, and the old system back.

27 December, stage 11: **the planted leak was caught, and so was a fault nobody planted.**
- Six hours with a handle leaked every minute: the root program's handles rose by exactly 40 in every 40
  minutes, and the run failed as it should.
- The root program's budget jumped by 176 MiB, once, at storage's first restart. The users service still held
  the kept log's file from the dead service: **the log had not been kept since**, in this or any earlier
  version, after a storage restart. No test had ever looked. One does now.
- Ten rounds failed with `rite: no such command`. That was the test: `cd Documents` is typed every round, and
  the runner took an earlier round's line for this one's, so it typed on while the command still ran.
- The capability review found that the boot stick, pulled out and put back, had its loaders' partition opened
  for writing: the rule asked which disk had been started from, not what the disk holds.
- **The kept log was never synced.** The self-test for the fix above passed, but said "from record 0" each
  time: nothing had been on the disk. A start that ended in a hang or a power cut had left an empty log since
  the log was first kept. Each burst is synced now, and the self-test fails on "record 0". Read what a test
  that passes says.
- An 80-minute soak run then passed, and its log was whole across storage's restart (15,110 records, none
  missing). Its counts, read by eye, showed what the rule for growth can't: **each restart of the network
  service cost 64 MiB until the session ended**. The soak stops the display server next, which ends the
  session and hides it. The sandbox manager now takes back the dead service's grants, and the shell
  self-test checks that the budget returns.

28 December, stage 11: **CI has passed with every fix**, all eight boots. The first run of `fb1b495` had failed in one
boot, because QEMU itself crashed (the fault known since M6); CI keeps such a crash's core dump and backtrace
from now on. README, ROADMAP, DESIGN.md and the notes' Status lines now say what M8 built, and what is left:
the 72-hour run, a page fetched on Roxy, the release keys, and the release.

30 December, stage 11: **the desktop's Terminal has the network** (Chris agreed), and the desktop boot fetches a page at
last: it had been in the note's list of steps since the start and nobody had written it. Its shell's thread got a
bigger stack, since TLS alone needs more than half of the usual one. The first boots failed as they should: the
root program checks what each app is given, and its list still said that Terminal had no network.

1 January 2027, stage 11: **the soak run's leak, and another behind it.** The 72-hour run had shown the display server
growing by 148 KB a screenshot. The cause read from the code was right: a thread that nobody joins never gave
its stack back. A self-test written first showed 64 such threads keeping 9,612 KiB, and with the fix 876. That was
still too much, and the test's limit stayed where it was: the kernel had been leaving every ended thread's
message page mapped, with the page tables for it. With both fixed, 144 KiB, about one stack.
- On a busy Impala the same runs failed twice for reasons of the tests' own. The desktop's runner read a line of
  the log before its end was written (fixed). The flooded input ring was read while movements were still
  arriving: the test allows them half a second (not changed; it passed when run again).
- CI then passed on all four configurations, and so did a soak of three hours: 37 rounds, with the display server
  at 18.7 MB from the first count to the last, where it used to grow by about 300 KB between counts.
