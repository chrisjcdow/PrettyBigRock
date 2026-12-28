# PrettyBigRock

An operating system written from scratch, named after Table Mountain, a pretty big rock.

This repository holds two generations:

- **PrettyBigRock 1.x** ([`classic/`](classic/)): a small 32-bit x86 system with a graphical
  desktop, written in C. Boot loader, kernel, drivers, bitmap font, icons, window manager, its
  own filesystem, and apps. Table Mountain is its wallpaper, drawn procedurally at boot, at
  dusk, tablecloth and all. It works today; everything from "What's inside" below is about it.
- **PrettyBigRock 2** (everything else): a new design, meant to grow into an operating system
  you'd actually use, on real computers. It's a 64-bit microkernel written in Rust, for x86-64
  and ARM64 (including the Raspberry Pi 5), where every app and every driver runs in its own
  sandbox. Its first alpha, **2.0.0-alpha.1**, did what 1.3 does, with a desktop, files, users
  and the 1.x apps rewritten, every app sandboxed, in QEMU. The second, **2.0.0-alpha.2**,
  starts on real PCs from a USB stick, with USB keyboards, mice and storage, its own ACPI
  interpreter, and a log kept on the stick. The first beta, **2.0.0-beta.1**, now being
  finished, adds the network, web pages over TLS, screenshots, and signed updates. The design is
  in [docs/DESIGN.md](docs/DESIGN.md), the plan is in [docs/ROADMAP.md](docs/ROADMAP.md), and
  the detailed design notes are in [docs/design/](docs/design/).

![PrettyBigRock desktop](screenshot.png)

## How this was made

The first version was written by **Claude** (Anthropic's AI model) from a single prompt by Chris:
*"Could you write me an operating system that I could boot in a VM. This OS should have a GUI.
Try not to plagiarise too much."* Claude wrote every line of code, the font and the icons.
It was called **FynbosOS** at first; that original is kept in this repository's history under
the tag `fynbos-1.0`, and was renamed to PrettyBigRock in version 1.1.
From here on, Chris and Claude are developing it together, and [DEVLOG.md](DEVLOG.md)
records who did what in each session. Chris directs; Claude writes the code and the documents.

## PrettyBigRock 2: building and running it

![The PrettyBigRock 2 desktop, Table Mountain at dusk again](docs/screenshot-pbr2-desktop.png)

PrettyBigRock 2 (milestones M6 to M8) starts on x86-64 PCs with UEFI or a
BIOS, and on ARM64 machines with UEFI, all from the same disk image, in QEMU or from a USB stick
on a real PC. The kernel then:
- takes over memory management;
- handles interrupts and exceptions;
- keeps time;
- starts every processor core;
- runs threads across them all;
- runs programs, each in its own process with its own memory and its own capabilities (the
  only way a program can reach anything), talking to each other by messages;
- starts the first program, `root`, from an archive the loader brings along;
- lets programs reach hardware only through capabilities for a device's own registers,
  interrupts and I/O ports;
- protects programs from each other against Meltdown-style attacks (separate page tables for
  programs, and clearing the processor's buffers on the way back to them), and loads Intel's
  microcode updates;
- keeps a log of everything printed, each line stamped with the program that wrote it, which
  the users service saves to the system volume, a file for each start (`System/logs`).

`root` starts the **device manager**, which finds the devices (PCI Express, and through
PrettyBigRock's own **ACPI** interpreter the serial ports, the PS/2 controller and the power
button), and starts a driver program for each, giving it only that device: virtio disk, keyboard
and mouse, network cards (virtio and Realtek's RTL8168), the framebuffer, PS/2 keyboard and
mouse, a 16550 serial port, **SATA** disks (AHCI), and **USB 2** (EHCI) with its hubs,
keyboards, mice and USB sticks, each USB device's driver reaching only its own device. When a
driver crashes, the device manager switches its device off, cleans up, and starts it again,
while everything else keeps running.

Then come **files**. The **storage service** finds the disks' partitions and volumes, keeps
one block cache for them all, and starts a filesystem server for each volume: **RockFS**,
PrettyBigRock's own filesystem (the Rust version reads and writes the disks 1.3 made), or
**FAT32**. A program never sees a disk or a whole filesystem: it gets capabilities for just
the folders and files it is given, which it sees as one tree of paths (`/Home/Documents`),
and nothing outside them exists for it. Disks come and go: a USB stick plugged in appears under
`/Volumes`, in Files and in the file picker, and one pulled out goes; disks inside the computer
are only read, unless PrettyBigRock lives on them.

The **users service** finds the system volume (or, without one, keeps an `owner`'s files in
memory) and starts a **session** for each user, with their home folder and, for
administrators, every volume. Each session's **sandbox manager** launches apps from their
**manifests**: an app gets only the folders its manifest asks for, cut down by the user's
rules, plus any file the user chose for it, and the sandbox manager can take any of it back
while the app runs. The **shell** has `ls`, `cd`, `cat`, `write`, `mkdir`, `mv`, `rm`, `run`, `grants`,
`revoke`, `volumes`, `shutdown` and more (`help` lists them); it runs in the desktop's
Terminal, or on the **console** (the screen and keyboard as a terminal) in text mode.

Then the **network**. The **network service** gets the computer its addresses (IPv4 and IPv6),
looks names up, and sets the clock, from servers that prove their time when it can reach them.
The network is a capability like everything else: an app without one can't connect anywhere, and
one that has it can lose it while it runs. Encryption is PrettyBigRock's own **TLS 1.3**, with
key exchange meant to stand up to quantum computers, inside the app that uses it. In text mode
the shell has `net`, `ping`, `lookup` and `fetch`, which saves a web page or a file.

The **update service** installs a new release (`update FILE`, for administrators) beside the one
that is running. Releases are signed, and the loaders check the signatures at each start. A new
release gets one try: if it doesn't start well, the old one comes back by itself.

Then the **desktop**. The **input service** owns the keyboards and pointers (US, UK and US
international layouts, chosen per user). The **display server** puts every screen together into
one desktop, side by side or mirrored, at 1× or 2×, with screens plugged in and out while it
runs; it draws each window's title bar and frame itself, so no app can pass itself off as
another, and holds the clipboard. Each session's **desktop app** shows a photo of Table
Mountain, or draws it at dusk again if you choose that, with icons, a taskbar and a start menu.
Beside the taskbar's clock there can be more clocks, for other places or other worlds, such as
Mars or Titan. It launches the apps: **Files**, **Notepad**, **Terminal**, **Calculator**,
**Rock Art** (Paint), **Boomslang** (Snake) and **About**. An app starts with nothing but its
own folder and what its manifest asks for; to open anything else it asks the **file picker**,
which runs outside the app, and gets just the file the user chose. Print Screen saves a
screenshot to `Pictures`. The **permissions viewer** shows what each app holds, and takes it
back. Apps are written with **sandstone**, PrettyBigRock's widget toolkit.

Services are **supervised**: when the device manager, the storage service, a filesystem
server, the console or a session ends, it is started again, with what depends on it.

Programs are written in Rust against **granite**, PrettyBigRock's native library, and
services describe what they offer in small interface files (`interfaces/*.pbi`), from which
the code for both sides is generated.

It reports what it found on the serial port, and on the screen until the console takes it
over. With `selftest` on its command line, it tests
all of that too, which is what the automatic boot tests do: the kernel tests itself, then
`root` runs test programs that check messages, isolation, faults, revocation, memory budgets
and calls under load; the devices, with a disk driver crashed on purpose dozens of times;
storage, files, RockFS (on a disk 1.3 itself made, checked afterwards by 1.3's own code) and
FAT32 (checked with `fsck.fat`); an app that must find exactly what it was granted; the
storage service, a filesystem server and the device manager crashed and coming back; and
the shell, with commands typed into it and the disk checked afterwards. A second boot, the
**desktop test**, is driven from outside like a person would: it types, clicks and drags
through every app, the picker, the clipboard and the permissions viewer, compares the screens
with pictures drawn on the host, and restarts the machine to see that what was saved is still
there.

Building needs [rustup](https://rustup.rs); the right Rust version installs itself the first
time. Booting it needs QEMU, with its UEFI firmware (on Debian or Ubuntu: `qemu-system-x86
qemu-system-arm ovmf qemu-efi-aarch64`).

```
cargo xtask build --release      # build/release/prettybigrock.img: kernels, loaders, disk image
cargo xtask run                  # start it in QEMU (add --bios, --arch aarch64, --el2, --selftest,
                                 #   --two-screens, --cores 8)
cargo xtask qemu-test            # boot all four ways, with 4 cores: the self-test, then the desktop test
cargo xtask ci                   # formatting, lints, tests, builds and boot tests: what GitHub runs
cargo xtask writer               # the image writer, for Windows and Linux
cargo xtask interfaces           # print the code generated from interfaces/
cargo xtask doctor               # how the toolchain was found
```

On Windows, install [QEMU](https://qemu.weilnetz.de/w64/) and either build an image or
download the zip from the **Releases** page and unpack it (it has `run-prettybigrock.bat`, and
the images in `build\release` beside it). Double-click the batch file, or add any of `bios`, `arm`,
`two-screens`, `selftest` and a number of cores after its name, for example
`run-prettybigrock.bat two-screens 8`. With `two-screens`, QEMU's View menu shows the second
screen.

Either way the desktop appears once everything has started. `cargo xtask run` attaches the
boot tests' disks too, one of them a system volume with two users, so the desktop starts as
`chris`, an administrator, with real files. `run-prettybigrock.bat` attaches `data.img`, a
copy of `prettybigrock-data.img` made beside it the first time: a disk already set up for the
user `owner`, so your files are kept from the start. The **Welcome** window says so, and offers
a user of your own (it restarts as you). Delete `data.img` to start afresh. Without a set-up
disk (the image on its own), files are kept in memory until QEMU stops, and the Welcome window
offers to set a blank disk up instead, as Terminal's `setup VOLUME NAME` does.

For real PCs there is a **USB stick image**, `prettybigrock-stick.img`. From 2.0.0-beta.1,
releases come with PrettyBigRock's own **image writer** for Windows and Linux: it offers only
drives that can be taken out, checks the release's signatures, and reads the stick back
afterwards. The alphas' images are written with Rufus on Windows (choose Cancel if Windows
offers to format the stick). The stick starts a PC with UEFI (Secure Boot off) or a BIOS,
without touching the computer's own disks, and keeps your files on the stick itself. It has been
tried on Roxy, a 2011 PC (an Intel Core i5-2300 on a Foxconn H61MX), where the desktop runs with
a USB keyboard and mouse. Other PCs may well show surprises; the log of each start, in
`System/logs` on the stick, says what happened.

# PrettyBigRock 1.x (classic)

## What's inside

- **Boot loader** (`classic/boot/`): a 512-byte MBR that loads the rest with BIOS LBA reads, then a
  second stage that scans the VESA mode list for the best linear-framebuffer mode
  (1024x768x32 preferred, falls back to 800x600 or 640x480, 32- or 24-bit), enables A20
  and switches to protected mode.
- **Kernel** (`classic/kernel/`): IDT and remapped PICs, 100 Hz PIT timer, PS/2 keyboard and mouse,
  CMOS clock, ACPI soft power-off (parses the FADT and DSDT `\_S5`), reboot, and a crash screen.
- **Graphics**: double-buffered drawing with clipping and dirty-rectangle updates, alpha
  blending, gradients, rounded shapes, and a hand-drawn 5x9 font.
- **Window manager**: overlapping draggable windows with shadows, focus, minimise/close,
  taskbar with clock, start menu (Windows key or Ctrl+Esc), desktop icons.
- **Storage**: an ATA (IDE) disk driver and **RockFS**, PrettyBigRock's own filesystem, with
  folders, long names, copy-on-write saving that survives power cuts, and a check-and-repair
  routine. The design is in [docs/ROCKFS.md](docs/ROCKFS.md). Without a data disk, files are
  kept on a RAM disk instead.
- **Mouse**: PS/2, plus the absolute pointer used by QEMU, VMware and browser emulators, so
  the mouse doesn't need capturing and touch screens work.
- **Apps**: Terminal (about 30 commands, folders, history, scrollback), Notepad, Files,
  Calculator, Paint (saves and opens .bmp pictures), Snake and About.
- **Browser player** (`classic/web/`): runs PrettyBigRock in a web page using the v86 emulator, with
  touch as the mouse and an on-screen keyboard, so it works on tablets.

## Running it

Download the disk image for your hypervisor from the **Releases** page (or build it yourself,
below), and put it in a `classic/build/` folder:

| Hypervisor | File | Notes |
|---|---|---|
| QEMU / Proxmox | `prettybigrock.img` | `qemu-system-i386 -m 128 -drive file=prettybigrock.img,format=raw,index=0 -drive file=data.img,format=raw,index=1`, or on Windows double-click `classic/run-prettybigrock.bat` |
| VirtualBox | `prettybigrock.vdi` | New VM, type *Other*, version *Other/Unknown*, 64 MB+ RAM, attach as the hard disk |
| VMware | `prettybigrock.vmdk` | New VM, guest *Other*, use an existing disk, BIOS firmware |

**Your files** need a second, blank virtual disk; PrettyBigRock offers to set it up the first
time it sees one. On Windows, `classic/run-prettybigrock.bat` makes one for you (`classic/data.img`, 64 MB).
In VirtualBox or VMware, add a second hard disk to the VM. Without one, files are kept in
memory and disappear when you restart.

![Paint reopening a drawing saved on the data disk](docs/screenshot-rockfs.png)

**Getting files in and out**: `tools/rockfs.py` reads and writes RockFS disks from Windows,
Linux or macOS (Python 3, nothing else to install). Shut PrettyBigRock down first, then:

```
python tools/rockfs.py classic/data.img ls -R
python tools/rockfs.py classic/data.img get "/Pictures/Drawing 1.bmp"
python tools/rockfs.py classic/data.img put notes.txt /Documents/notes.txt
python tools/rockfs.py classic/data.img check
```

Requirements: **legacy BIOS boot** (not UEFI) and a **PS/2 mouse**. In VirtualBox set
System > Pointing Device to *PS/2 Mouse*; with the default USB tablet the pointer won't move.
The VM captures the mouse when you click inside it (host key releases it).

The clock shows the VM's hardware time, which is usually UTC. In the Terminal, `tz 2` switches it to SAST.

## Building

Needs `gcc` (with `-m32` support), `nasm`, `ld`, `objcopy` and Python 3; `qemu-img` is optional
(for the .vdi/.vmdk conversions).

```
classic/build.sh
```

## Testing

`tools/test_rockfs.py` runs the Python RockFS through thousands of random operations, a
fragmented disk, a full disk and simulated power cuts. `classic/tools/hosttest/` builds the kernel's
own RockFS code as an ordinary program and checks it against the Python version in both
directions, including 40 power cuts at random moments:

```
cargo xtask classic        # builds 1.x and runs the cross-checks
python3 tools/test_rockfs.py
```

# Licence

Copyright (C) 2026 Christopher Cameron-Dow

PrettyBigRock is free software: you can redistribute it and/or modify it under the terms of the
GNU General Public License as published by the Free Software Foundation, either version 3
of the License, or (at your option) any later version. It is distributed in the hope that it
will be useful, but WITHOUT ANY WARRANTY. See [LICENSE](LICENSE) for the full text.

So that programs for PrettyBigRock 2 can be written under any licence, the parts that end up
inside them use more permissive licences (DESIGN.md section 9.1, decision D16):

| Licence | What |
|---|---|
| [MPL-2.0](LICENSES/MPL-2.0.txt) | `lib/granite` (the native library), `lib/window`, `lib/sandstone` (the widget toolkit), `lib/draw`, `lib/font`, `lib/browse`, `lib/bmp`, `lib/elf`, `lib/archive`, `lib/filetree`, `lib/files`, `lib/tz`, `lib/worlds`, `lib/mime`, `lib/socket`, `lib/crypto`, `lib/x509`, `lib/tls`, `lib/http`, `targets/` |
| [MIT](LICENSES/MIT.txt) | `interfaces/` (interface files), `lib/interfaces` and all code generated from interfaces |
| [GPL-3.0-or-later](LICENSES/GPL-3.0-or-later.txt) | everything else: the kernel, loaders, services, tools and PrettyBigRock 1.x |
| [CC-BY-SA-4.0](LICENSES/CC-BY-SA-4.0.txt) | photographs in `art/` (each says so in the `.license` file beside it): Table Mountain from Bloubergstrand, by Christopher Cameron-Dow |

Every source file says which applies on its first lines, and `cargo xtask check` checks it.

# Known limits of 1.x

Single-tasking, no networking, US keyboard layout, no mouse wheel, and the apps can only type
plain English (ASCII) text, although RockFS itself stores any Unicode name.
