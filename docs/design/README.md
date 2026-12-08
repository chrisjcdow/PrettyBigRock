# Design notes

Every major part of PrettyBigRock 2 gets a design note here **before** it's built. The
top-level map is [../DESIGN.md](../DESIGN.md), and the order of work is in
[../ROADMAP.md](../ROADMAP.md).

The notes are how the project remembers. Claude starts every session without memory of the
last one, and anyone reading the code on GitHub is in the same position, so the notes are
written to be read cold.

## The notes

| Note | What it covers | Status |
|------|----------------|--------|
| [0001](0001-repository-layout.md) | Repository layout, and adding an architecture | Accepted |
| [0002](0002-coding-rules.md) | Coding rules, the toolchain, and testing | Accepted |
| [0003](0003-boot-information.md) | Boot information, and the machine's state when the kernel starts | Accepted (version 1.0) |
| [0004](0004-loaders-and-boot-disk.md) | The UEFI and BIOS loaders, and the boot disk image | Accepted |
| [0005](0005-kernel-core.md) | The kernel core: memory, interrupts, time, cores, scheduler, locks | Accepted |
| [0006](0006-objects-and-capabilities.md) | Kernel objects, capabilities and budgets | Accepted |
| [0007](0007-system-calls.md) | System calls (interface version 1.0) | Accepted |
| [0008](0008-messages-and-interfaces.md) | Messages, rings and the interface language | Accepted |
| [0009](0009-programs-and-granite.md) | Programs, the start-up archive, the root program and `granite` | Accepted |
| [0010](0010-device-access.md) | Device access: device memory, interrupts, I/O ports and DMA | Accepted |
| [0011](0011-device-manager-and-drivers.md) | The device manager, drivers and their interfaces | Accepted |
| [0012](0012-driver-restart-and-m4-tests.md) | Crashing and restarting drivers, and how M4 is tested | Accepted |
| [0013](0013-kernel-1.2.md) | Kernel interface 1.2: derived capabilities, watched badges, tied processes, the wall clock | Accepted |
| [0014](0014-files-and-file-trees.md) | Files: file capabilities, `pbr.file`, and each program's file tree | Accepted |
| [0015](0015-storage-and-the-block-cache.md) | Storage: disks, partitions, volumes and the shared block cache | Accepted |
| [0016](0016-filesystems.md) | Filesystems: RockFS in Rust, FAT32, and checking them against 1.3 | Accepted |
| [0017](0017-users-sandbox-manager-and-manifests.md) | Users, the sandbox manager and app manifests | Accepted |
| [0018](0018-supervision-shell-and-m5-tests.md) | Supervising services, the console and text shell, and how M5 is tested | Accepted |
| [0019](0019-kernel-1.3.md) | Kernel interface 1.3: turning the machine off, and noticing a service has gone | Accepted |
| [0020](0020-screens-and-virtio-gpu.md) | Screens: `pbr.display` version 2, the framebuffer driver and virtio-gpu | Accepted |
| [0021](0021-input-and-keyboard-layouts.md) | Input: the input service and keyboard layouts | Accepted |
| [0022](0022-display-server.md) | The display server and compositor | Accepted |
| [0023](0023-draw-window-and-sandstone.md) | Drawing, windows and sandstone: the libraries apps are built with | Accepted |
| [0024](0024-the-session-desktop.md) | The session's desktop: windows for sessions, app folders, settings, the desktop app and power | Accepted |
| [0025](0025-picker-clipboard-permissions.md) | The file picker, the clipboard and the permissions viewer | Accepted |
| [0026](0026-apps-m6-tests-and-stages.md) | The 1.x apps rewritten, how M6 is tested, and the order of building | Accepted |
| [0027](0027-kernel-1.4.md) | Kernel interface 1.4: real hardware (Meltdown, MDS and L1TF; shared interrupt lines; the serial port; the boot partition) | Accepted |
| [0028](0028-acpi.md) | ACPI: the AML interpreter and the ACPI service | Accepted |
| [0029](0029-usb.md) | USB: the EHCI driver, hubs, `pbr.usb` and devices that come and go | Accepted |
| [0030](0030-usb-devices-and-disks.md) | USB keyboards, mice and storage; SATA; disks that come and go | Accepted |
| [0031](0031-stick-tests-and-stages.md) | The USB stick image, how M7 is tested, and the order of building | Accepted |
| [0032](0032-the-log-kept-on-disk.md) | The log kept on disk | Accepted |
| [0033](0033-built-to-last.md) | Built to last: robustness at scale, and updates without restarting | Accepted |
| [0034](0034-being-told.md) | Being told: watching folders, settings and the log | Accepted |
| [0035](0035-files-that-change.md) | Files that change: versions, refused overwrites, durability, and beyond one computer | Accepted |
| [0036](0036-kernel-1.6-random-numbers.md) | Kernel interface 1.6: random numbers | Accepted |
| [0037](0037-network-devices.md) | Network devices: `pbr.net`, virtio-net and the RTL8168 | Accepted |
| [0038](0038-network-stack.md) | The network stack, and the network as a capability (kernel interface 1.7: setting the clock) | Accepted |
| [0039](0039-cryptography-tls-http.md) | Cryptography, TLS 1.3 and HTTP | Accepted |
| [0040](0040-pictures-screenshots-wallpapers.md) | Pictures: PNG, JPEG, screenshots and photo wallpapers | Accepted |
| [0041](0041-time-zones-and-kinds-of-file.md) | Time zones by place, and kinds of file | Accepted |
| [0042](0042-releases-people-can-trust.md) | Releases people can trust: reproducible builds, signing, updates that fall back, Secure Boot and the image writer | Accepted |
| [0043](0043-m8-tests-stages-and-release.md) | How M8 is tested, the order of building, and the release | Accepted |
| [0044](0044-clocks-for-other-worlds.md) | Clocks for other worlds | Accepted |

## Writing a note

Copy the template below into `NNNN-short-name.md`, using the next free number. Numbers are
never reused, even if a note is withdrawn.

A note's status is one of:
- **Draft**: being written or discussed.
- **Accepted**: agreed, and the code follows it.
- **Replaced by NNNN**: superseded; kept for the record.
- **Withdrawn**: abandoned; kept for the record.

Formats and interfaces (disk layouts, the boot information, system calls, messages) are
**specifications**, and must be exact enough that someone could write a compatible
implementation from the note alone, as `tools/rockfs.py` was written from
[../ROCKFS.md](../ROCKFS.md). When code and a specification disagree, the specification is
right and the code has a bug, unless the note is deliberately changed (with a new version
number where the format demands it).

```markdown
# NNNN: Title

Status: Draft · Date · Related: DESIGN.md section N, notes NNNN

## The problem
What needs deciding or designing, and why now.

## The design
What we'll do, precisely enough to build from.

## Alternatives considered
What else we could have done, and why we didn't.

## Open questions
What's still undecided.

## Changes
- Date: what changed.
```
