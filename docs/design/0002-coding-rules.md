# 0002: Coding rules, the toolchain, and testing

Status: Accepted · 29 October 2026 · Related: DESIGN.md sections 13 and 15; D8, D13, D14

## The problem

A large codebase written over many sessions, by an AI that doesn't remember the previous
session, needs firm, written rules. Otherwise each session drifts a little and the code
becomes inconsistent. The rules have to be checkable by the build tool wherever possible,
so they don't depend on anyone remembering them.

## The design

### The toolchain

- **The Rust version is pinned** in `rust-toolchain.toml`, currently **1.97.0** (a stable
  release). With rustup installed, the right version and components are installed
  automatically the first time you build. The build tool refuses to run with any other
  version.
- **Changing the version** is done on purpose, in its own commit, with the reason recorded in
  the DEVLOG.
- **Kernel targets**: `x86_64-unknown-none` and `aarch64-unknown-none-softfloat`, Rust's
  built-in targets for code with no operating system underneath. "Softfloat" means the
  kernel never uses the floating-point registers, so it doesn't have to save them on every
  entry.
- **Program targets**: `x86_64-unknown-prettybigrock` and `aarch64-unknown-prettybigrock`,
  described by the JSON files in `targets/` (note 0009). Programs may use the floating-point
  and vector registers, which Rust's no-OS x86-64 target can't turn on.
- **No third-party packages** (D13). Only Rust's built-in `core` and `alloc`, and for host
  tools, `std`. `Cargo.lock` should only ever list our own crates.
- **No unstable Rust features** in our code. If one becomes unavoidable, it's listed here
  with a plan to stop needing it. The list:
  - **Custom targets** (`-Zjson-target-spec`) and **building `core` and `alloc` from source**
    (`-Zbuild-std`), for programs. Rust has no PrettyBigRock target of its own, so programs
    can't be built any other way. The build tool sets `RUSTC_BOOTSTRAP=1` for program builds
    only; no unstable feature is used in the code itself. The plan to stop needing them is
    to add PrettyBigRock as an official Rust target, with the Rust standard library work in
    M9 (note 0009, section 5).

#### The fallback: building `core` from source

Normally rustup downloads the kernel targets' core library ready-built. Where that's
impossible (Claude's workspace can't reach `static.rust-lang.org`), the build tool instead has
Cargo build the core library from Rust's own source:
- The source is the `library/` folder of the `rust-lang/rust` repository at tag `1.97.0`
  (commit `2d8144b7880597b6e6d3dfd63a9a9efae3f533d3`), installed where rustup would put the
  `rust-src` component.
- This uses Cargo's `build-std` feature, which is unstable, so the build tool sets
  `RUSTC_BOOTSTRAP=1` for those builds only.

`cargo xtask doctor` shows which way each target is being built. The result is the same code
built a different way, so the fallback can be dropped at any time without changing anything
else.

### Code rules

1. **Every file starts with an SPDX licence line** and the copyright line. The licence is
   the one its folder has (note 0001): `GPL-3.0-or-later` unless the folder is one of the
   MPL-2.0 or MIT ones. `cargo xtask check` enforces both.
2. **Formatting is automatic**: `cargo fmt`, with the settings in `rustfmt.toml`. `cargo xtask
   check` fails on unformatted code.
3. **Lints are errors.** Clippy runs with warnings treated as errors, for every architecture.
4. **`unsafe` is explained.** Every `unsafe` block has a `// SAFETY:` comment saying why it's
   sound (enforced by Clippy), and `unsafe` operations inside `unsafe fn` still need their own
   block (enforced by the compiler). Unsafe code is kept in small, well-named functions.
5. **Everything public is documented** (warned by the compiler). Comments say *why*, not what.
   They are written for a reader who knows how to program but is new to Rust and to
   operating-system internals: an OS idea (a capability, a page table, DMA, a block cache) or
   a Rust feature that isn't obvious from other languages (ownership, lifetimes, traits,
   `?`, `unsafe`, `Drop`) is explained in a sentence where it first appears in a file, once
   per file, with a pointer to the design note that goes deeper. `CLAUDE.md` has an example.
6. **Panics are bugs.** Kernel code returns errors rather than panicking on anything a program
   or device can cause. A panic in the kernel stops the system with a message.
7. **No processor-specific code outside `arch/`, `board/` and `boot/`** (note 0001).
8. **Sizes are explicit** in anything shared between programs or stored on disk: `u32` or
   `u64`, never `usize`, and `#[repr(C)]` with the layout checked at compile time, as
   `lib/bootinfo` does.
9. **Text is UTF-8**, and names are compared byte for byte unless a specification says
   otherwise.
10. **Plain English** in names, comments, messages and documents. Messages a user might see are
    written for people, not programmers.
11. **Foundations over quick fixes.** When something has a quick fix and a proper design, build
    the proper design, changing a note first if one is accepted, unless there is a real reason
    not to yet (then the quick fix is called temporary and the proper one goes on the stage's
    list). Everything here is built on again and again.
12. **Nothing polls what can tell it.** A program that needs to know when something changes
    asks to be told (a notification, a `watch` call) rather than looking again on a timer.
    Timers are for time itself, for batching on purpose, and for hardware that can't interrupt.
13. **Logs hold no secrets** (note 0032): no file contents, nothing typed, no passwords or keys
    in the log in ordinary starts. Self-test and desktop-test runs, on QEMU's test disks, may
    log more.
14. **Everything has a bound** (note 0033): every queue, table, list and buffer has a limit,
    written next to it as a constant, and a defined, tested behaviour at the limit (refuse with
    an error, drop the oldest and count, or wait).
15. **The kernel's state can be listed and is versioned** (note 0033): every kernel object is
    reachable from the process list and the capability tree, and every structure the kernel
    keeps has a layout version, so a live kernel update can walk and translate all of it.
16. **Programs never hold kernel addresses** (note 0033): they reach the kernel through the
    system page and hold capabilities, never pointers.

### Testing

- **Unit tests** run on the computer doing the build: `cargo xtask test`. Anything that can be
  written as ordinary logic (formats, data structures, parsers) lives in a library that
  builds both for the kernel and for the host, so it can be tested here. The same goes for
  programs and the libraries only programs use (`lib/driver`, drivers, services), which build
  only for PrettyBigRock: their checks and parsers go in a host-built library such as
  `lib/devices`, and the program keeps only the code that has to touch the system. A rule that
  only exists in a crate the host can't build has no unit tests.
- **Hardware is hostile input.** Whatever a device or the firmware says (configuration space,
  a virtqueue's indices, ACPI tables) is tested with corrupted and lying versions, not only
  with what QEMU happens to produce.
- **QEMU tests** (from M1) boot the real system on every architecture and check what it prints
  to the serial port.
- **Cross-checks**: every format gets a second, independent implementation (usually in Python,
  in `tools/`), and the two are tested against each other, as RockFS is.
- **`cargo xtask ci`** runs all of it, and GitHub Actions runs `cargo xtask ci` on every change.
  A change isn't finished until it passes.
- **Stress runs** boot every configuration many times, to catch what only happens now and then.
  The Stress workflow on GitHub (`.github/workflows/stress.yml`, started by hand) runs six jobs
  in parallel; locally, `PBR_QEMU_ONLY` picks configurations for a loop of `cargo xtask
  qemu-test`. Each milestone ends with one. When the kernel stops or a boot times out, the
  runner saves every core's registers and stack as QEMU sees them, next to the serial log
  (`build/qemu/serial-*.registers.txt`).

### Commits and the DEVLOG

- Each commit does one thing, with a message saying what and why.
- Commits made by Claude carry a `Co-Authored-By` line for Claude.
- Each session adds an entry to `DEVLOG.md`: who asked for what, and what was done.

## Alternatives considered

- **Tracking Rust's nightly releases** for unstable features. Kernels often do this, but it
  means frequent breakage and a moving target. Stable Rust can now do almost everything a
  kernel needs, including inline assembly.
- **Using third-party crates** for common things (page tables, ELF parsing, UEFI). They'd
  speed up the start, but they're exactly the dependency D13 rules out.

## Changes
- 29 October 2026: first version.
- 31 October 2026: program targets, and the two unstable build features they need; licence
  lines per folder.
- 2 November 2026, after M4: logic in program-only crates goes in host-built libraries (the
  register bounds check had no tests until it moved); hardware as hostile input; stress
  runs.
- 2 November 2026, M5: comments are written for a newcomer to Rust and OS internals (rule 5);
  `CLAUDE.md` in the repository root holds the working rules for Claude sessions, including
  which work is done by which model.
- 4 December 2026, M7: rules 11 (foundations over quick fixes) and 12 (nothing polls what can
  tell it), Chris's, after the quick polling fixes of Roxy's visit 2; rule 13 (logs hold no
  secrets), from note 0032.
- 4 December 2026, M7: rules 14 to 16, from note 0033 (built to last).
