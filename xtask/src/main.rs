// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! PrettyBigRock's build tool. Run it through Cargo:
//!
//! ```text
//! cargo xtask build [--release]               build everything, and the boot disk image
//! cargo xtask run [--arch NAME] [--bios] [--el2] [--two-screens] [--release]
//!                                             start PrettyBigRock in QEMU, in a window
//! cargo xtask qemu-test [--release]           boot every configuration and check the kernel starts
//! cargo xtask check                           formatting and lints, everywhere
//! cargo xtask test                            unit tests that run on this computer
//! cargo xtask ci                              all of the above, as GitHub Actions runs it
//! cargo xtask compare A B                     find where two builds differ (note 0042)
//! cargo xtask keys ...                        make and check the release keys (note 0042)
//! cargo xtask sign MANIFEST FILE LIST         sign a release manifest
//! cargo xtask release FILE PARTS              make a signed release (note 0042)
//! cargo xtask classic                         build and test PrettyBigRock 1.x (classic/)
//! cargo xtask tzdata                          compile the time zone database into lib/tz (note 0041)
//! cargo xtask worlds                          compile the catalogue of worlds into lib/worlds (note 0044)
//! cargo xtask roots                           Mozilla's root store into lib/x509 (note 0039)
//! cargo xtask writer                          the image writer for Windows and Linux (note 0042)
//! cargo xtask microcode                       fetch Intel's microcode updates (note 0027)
//! cargo xtask firmware                        fetch the RTL8168E's PHY patch (note 0037)
//! cargo xtask acpidump                        save QEMU's ACPI tables for the AML tests (note 0028)
//! cargo xtask doctor                          explain how the Rust toolchain was found
//! ```
//!
//! It uses nothing outside Rust's standard library, so it builds anywhere Rust does.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

mod acpidump;
mod authenticode;
mod classicdisk;
mod datadisk;
mod desktop;
mod elf;
mod firmware;
mod fuzz;
mod image;
mod keys;
mod microcode;
mod pictures;
mod qemu;
mod release;
mod repeat;
mod roots;
mod secureboot;
mod slot;
mod soak;
mod symbols;
mod testdisks;
mod tzdata;
mod verified;
mod vnc;
mod worlds;
mod writers;

/// A processor family PrettyBigRock is built for.
struct Arch {
    /// Our name for it, as used in `kernel/src/arch/<name>` and `build/<name>`.
    name: &'static str,
    /// The Rust target the kernel is built with.
    kernel_target: &'static str,
    /// The Rust target the UEFI loader is built with.
    uefi_target: &'static str,
    /// The UEFI loader's file name on the EFI system partition.
    uefi_file: &'static str,
    /// The ELF machine number the kernel and programs must have.
    elf_machine: u16,
    /// The target description file programs are built with (in `targets/`).
    program_target: &'static str,
}

/// Every architecture. Adding one starts here (docs/design/0001-repository-layout.md).
const ARCHES: &[Arch] = &[
    Arch {
        name: "x86_64",
        kernel_target: "x86_64-unknown-none",
        uefi_target: "x86_64-unknown-uefi",
        uefi_file: "BOOTX64.EFI",
        elf_machine: elf::EM_X86_64,
        program_target: "x86_64-unknown-prettybigrock",
    },
    Arch {
        name: "aarch64",
        kernel_target: "aarch64-unknown-none-softfloat",
        uefi_target: "aarch64-unknown-uefi",
        uefi_file: "BOOTAA64.EFI",
        elf_machine: elf::EM_AARCH64,
        program_target: "aarch64-unknown-prettybigrock",
    },
];

/// The programs in the start-up archive: (package, program name). The root program must be
/// first (docs/design/0009-programs-and-granite.md).
const PROGRAMS: &[(&str, &str, &str)] = &[
    ("pbr-root", "root", "root"),
    ("pbr-acpi", "acpi", "acpi"),
    ("pbr-devmgr", "devmgr", "devmgr"),
    ("pbr-storage", "storage", "storage"),
    ("pbr-input", "input", "input"),
    ("pbr-netservice", "net", "net"),
    ("pbr-power", "power", "power"),
    ("pbr-updateservice", "update", "update"),
    ("pbr-console", "console", "console"),
    ("pbr-display-server", "display", "display"),
    ("pbr-rockfs-server", "rockfs", "rockfs"),
    ("pbr-fat-server", "fat", "fat"),
    ("pbr-users", "users", "users"),
    ("pbr-sandbox", "sandbox", "sandbox"),
    ("pbr-driver-ahci", "ahci", "drivers/ahci"),
    ("pbr-driver-ehci", "ehci", "drivers/ehci"),
    ("pbr-driver-usbtest", "usbtest", "drivers/usbtest"),
    ("pbr-driver-usb-hid", "usb-hid", "drivers/usb-hid"),
    ("pbr-driver-usb-storage", "usb-storage", "drivers/usb-storage"),
    ("pbr-driver-framebuffer", "framebuffer", "drivers/framebuffer"),
    ("pbr-driver-ps2", "ps2", "drivers/ps2"),
    ("pbr-driver-serial16550", "serial16550", "drivers/serial16550"),
    ("pbr-driver-virtio-blk", "virtio-blk", "drivers/virtio-blk"),
    ("pbr-driver-virtio-gpu", "virtio-gpu", "drivers/virtio-gpu"),
    ("pbr-driver-virtio-input", "virtio-input", "drivers/virtio-input"),
    ("pbr-driver-virtio-net", "virtio-net", "drivers/virtio-net"),
    ("pbr-driver-rtl8168", "rtl8168", "drivers/rtl8168"),
    ("pbr-driver-virtio-rng", "virtio-rng", "drivers/virtio-rng"),
    ("pbr-test-echo", "echo", "echo"),
    ("pbr-test-probe", "probe", "probe"),
    ("pbr-test-memfs", "memfs", "memfs"),
    ("pbr-test-fileprobe", "fileprobe", "fileprobe"),
    ("pbr-test-sandboxed", "sandboxed", "apps/sandboxed"),
    ("pbr-shell-app", "shell", "apps/shell"),
    ("pbr-desktop-app", "desktop", "apps/desktop"),
    ("pbr-test-wintest", "wintest", "apps/wintest"),
    ("pbr-test-windowprobe", "windowprobe", "apps/windowprobe"),
    ("pbr-test-gallery", "gallery", "apps/gallery"),
    ("pbr-picker", "picker", "apps/picker"),
    ("pbr-permissions", "permissions", "apps/permissions"),
    ("pbr-calculator", "calculator", "apps/calculator"),
    ("pbr-snake-app", "snake", "apps/snake"),
    ("pbr-about", "about", "apps/about"),
    ("pbr-screenshot", "screenshot", "apps/screenshot"),
    ("pbr-welcome", "welcome", "apps/welcome"),
    ("pbr-paint", "paint", "apps/paint"),
    ("pbr-notepad", "notepad", "apps/notepad"),
    ("pbr-files-app", "files", "apps/files"),
    ("pbr-terminal-app", "terminal", "apps/terminal"),
];

/// Text files in the start-up archive: (name in the archive, path from the repository root).
/// Drivers' manifests sit beside their programs (note 0011, section 5).
const ARCHIVE_FILES: &[(&str, &str)] = &[
    ("drivers/ahci.drv", "drivers/ahci.drv"),
    ("drivers/ehci.drv", "drivers/ehci.drv"),
    ("drivers/usbtest.drv", "drivers/usbtest.drv"),
    ("drivers/usb-hid.drv", "drivers/usb-hid.drv"),
    ("drivers/usb-storage.drv", "drivers/usb-storage.drv"),
    ("drivers/framebuffer.drv", "drivers/framebuffer.drv"),
    ("drivers/ps2.drv", "drivers/ps2.drv"),
    ("drivers/serial16550.drv", "drivers/serial16550.drv"),
    ("drivers/virtio-blk.drv", "drivers/virtio-blk.drv"),
    ("drivers/virtio-gpu.drv", "drivers/virtio-gpu.drv"),
    ("drivers/virtio-input.drv", "drivers/virtio-input.drv"),
    ("drivers/virtio-net.drv", "drivers/virtio-net.drv"),
    ("drivers/rtl8168.drv", "drivers/rtl8168.drv"),
    ("drivers/virtio-rng.drv", "drivers/virtio-rng.drv"),
    // Apps' manifests sit beside them too (note 0017, section 4).
    ("apps/sandboxed.app", "tests/programs/sandboxed/sandboxed.app"),
    ("apps/broken.app", "tests/programs/sandboxed/broken.app"),
    ("apps/shell.app", "apps/shell/shell.app"),
    ("apps/desktop.app", "apps/desktop/desktop.app"),
    ("apps/wintest.app", "tests/programs/wintest/wintest.app"),
    ("apps/windowprobe.app", "tests/programs/windowprobe/windowprobe.app"),
    ("apps/gallery.app", "tests/programs/gallery/gallery.app"),
    ("apps/picker.app", "apps/picker/picker.app"),
    ("apps/permissions.app", "apps/permissions/permissions.app"),
    ("apps/calculator.app", "apps/calculator/calculator.app"),
    ("apps/snake.app", "apps/snake/snake.app"),
    ("apps/about.app", "apps/about/about.app"),
    ("apps/screenshot.app", "apps/screenshot/screenshot.app"),
    ("apps/welcome.app", "apps/welcome/welcome.app"),
    ("apps/paint.app", "apps/paint/paint.app"),
    ("apps/notepad.app", "apps/notepad/notepad.app"),
    ("apps/files.app", "apps/files/files.app"),
    ("apps/terminal.app", "apps/terminal/terminal.app"),
    // Keyboard layouts, which the input service reads (note 0021, section 4).
    ("layouts/us.kbd", "services/input/layouts/us.kbd"),
    ("layouts/gb.kbd", "services/input/layouts/gb.kbd"),
    ("layouts/us-intl.kbd", "services/input/layouts/us-intl.kbd"),
];

/// Crates built for the programs' targets, checked with Clippy there.
const PROGRAM_CRATES: &[&str] = &[
    "pbr-acpi",
    "pbr-aml",
    "pbr-compositor",
    "pbr-desktop",
    "pbr-devmgr",
    "pbr-display-server",
    "pbr-draw",
    "pbr-driver",
    "pbr-driver-ahci",
    "pbr-driver-ehci",
    "pbr-driver-usbtest",
    "pbr-driver-usb-hid",
    "pbr-driver-usb-storage",
    "pbr-driver-framebuffer",
    "pbr-driver-ps2",
    "pbr-driver-serial16550",
    "pbr-driver-virtio-blk",
    "pbr-driver-virtio-gpu",
    "pbr-driver-virtio-input",
    "pbr-driver-virtio-net",
    "pbr-driver-rtl8168",
    "pbr-driver-virtio-rng",
    "pbr-fat-server",
    "pbr-files",
    "pbr-granite",
    "pbr-interfaces",
    "pbr-root",
    "pbr-storage",
    "pbr-console",
    "pbr-input",
    "pbr-netservice",
    "pbr-power",
    "pbr-rockfs-server",
    "pbr-users",
    "pbr-sandbox",
    "pbr-sandstone",
    "pbr-shell-app",
    "pbr-desktop-app",
    "pbr-picker",
    "pbr-permissions",
    "pbr-calculator",
    "pbr-calc",
    "pbr-snake",
    "pbr-snake-app",
    "pbr-about",
    "pbr-screenshot",
    "pbr-welcome",
    "pbr-paint",
    "pbr-notepad",
    "pbr-files-app",
    "pbr-bmp",
    "pbr-browse",
    "pbr-shell",
    "pbr-terminal",
    "pbr-update",
    "pbr-terminal-app",
    "pbr-test-echo",
    "pbr-test-fileprobe",
    "pbr-test-gallery",
    "pbr-test-memfs",
    "pbr-test-probe",
    "pbr-test-protocol",
    "pbr-test-sandboxed",
    "pbr-test-windowprobe",
    "pbr-test-wintest",
    "pbr-window",
];

/// Crates tested on this computer.
const HOST_CRATES: &[&str] = &[
    "pbr-ahci",
    "pbr-usb",
    "pbr-hid",
    "pbr-driver-usb-storage",
    "pbr-archive",
    "pbr-blockcache",
    "pbr-bmp",
    "pbr-bootinfo",
    "pbr-boot-common",
    "pbr-calc",
    "pbr-aml",
    "pbr-calculator",
    "pbr-captree",
    "pbr-compositor",
    "pbr-crc",
    "pbr-crypto",
    "pbr-deflate",
    "pbr-desktop",
    "pbr-devices",
    "pbr-draw",
    "pbr-elf",
    "pbr-fat",
    "pbr-filetree",
    "pbr-font",
    "pbr-fs",
    "pbr-fsserve",
    "pbr-granite",
    "pbr-interface-compiler",
    "pbr-interfaces",
    "pbr-jpeg",
    "pbr-keymap",
    "pbr-logring",
    "pbr-manifest",
    "pbr-microcode",
    "pbr-supervise",
    "pbr-terminal",
    "pbr-test-gallery",
    "pbr-picker",
    "pbr-permissions",
    "pbr-snake",
    "pbr-snake-app",
    "pbr-about",
    "pbr-screenshot",
    "pbr-welcome",
    "pbr-paint",
    "pbr-notepad",
    "pbr-files-app",
    "pbr-browse",
    "pbr-testpng",
    "pbr-partition",
    "pbr-platform",
    "pbr-png",
    "pbr-mime",
    "pbr-net",
    "pbr-netdev",
    "pbr-tz",
    "pbr-worlds",
    "pbr-worlds-compiler",
    "pbr-ranges",
    "pbr-release",
    "pbr-rockfs",
    "pbr-rtl8168",
    "pbr-sandstone",
    "pbr-seat",
    "pbr-shell",
    "pbr-slots",
    "pbr-terminal-app",
    "pbr-virtio",
    "pbr-window",
    "pbr-http",
    "pbr-tls",
    "pbr-x509",
    "rockfs-rs",
    "pbr-writer",
    "xtask",
];

/// The BIOS loader's Rust target (x86-64 only).
const BIOS_TARGET: &str = "x86_64-unknown-none";

/// Where the kernel is linked (see kernel/src/arch/*/linker.ld).
const KERNEL_BASE: u64 = 0xFFFF_FFFF_8000_0000;

/// How long a boot test may take. Emulating ARM on a PC is slow, so this is generous: with M5's
/// supervision and shell tests, ARM's self-test takes over 600 seconds on a 2-CPU machine.
const BOOT_TEST_LIMIT: Duration = Duration::from_secs(1200);

type Result<T = ()> = std::result::Result<T, String>;

/// Cargo arguments, and environment variables, for building programs.
type ProgramArgs = (Vec<String>, Vec<(&'static str, &'static str)>);

/// The environment variable Cargo takes the flags of [`repeat::flags`] from.
const RUSTFLAGS: &str = "CARGO_ENCODED_RUSTFLAGS";

/// Extra `cargo` arguments, and environment variables, needed for one target.
type CargoExtras = (Vec<&'static str>, Vec<(&'static str, &'static str)>);

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result {
    let root = repo_root()?;
    let (command, rest) = args.split_first().map(|(c, r)| (c.as_str(), r)).unwrap_or(("help", &[]));
    // (Those with arguments of their own.)
    match command {
        "compare" => return repeat::compare(rest),
        "soak" => {
            let options = desktop::soak::Options::parse(rest)?;
            let roxy = qemu::TESTS.iter().find(|c| c.bios).ok_or("no Roxy-like machine")?;
            // As a release is built, but trusting the test keys, which sign the update installed.
            let imgs = build_all(&root, &Toolchain::find(&root)?, true, &cmdline_words())?;
            let work = root.join("build/soak");
            fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
            let image = desktop::soak::image(&imgs.text, &work, &options.words)?;
            return desktop::soak::soak(roxy, &image, &work, &options);
        }
        "soak-check" => return soak::check(rest),
        "keys" => return keys::run(rest),
        "sign" => return keys::sign(rest),
        "release" => return release::run(&root, &mut Toolchain::find(&root)?, rest),
        _ => {}
    }
    let opts = Options::parse(rest)?;
    match command {
        "build" if opts.for_release => {
            release::build(&root, &mut Toolchain::find(&root)?).map(|_| ())
        }
        "build" => {
            build_all(&root, &Toolchain::find(&root)?, opts.release, &cmdline_words()).map(|_| ())
        }
        "microcode" => microcode::fetch(&root),
        "firmware" => firmware::fetch(&root),
        "fuzz" => fuzz::run(&root),
        "timing" => timing(&root),
        "tzdata" => tzdata::run(&root),
        "worlds" => worlds::run(&root),
        "roots" => roots::run(&root),
        "writer" => writers::run(&root, &Toolchain::find(&root)?),
        "secure-boot-trial" => {
            let pc = qemu::TESTS.iter().find(|c| c.arch == "x86_64" && !c.bios);
            let pc = pc.ok_or("no x86-64 UEFI machine to try it on")?;
            release::trial(&root, &Toolchain::find(&root)?, pc, &work_dir(&root)?)
        }
        "acpidump" => {
            let imgs = build_all(&root, &Toolchain::find(&root)?, false, "acpidump")?;
            acpidump::run(&root, &imgs.stick, &work_dir(&root)?)
        }
        "run" => {
            let imgs = build_all(&root, &Toolchain::find(&root)?, opts.release, &cmdline_words())?;
            let img = if opts.selftest { imgs.selftest } else { imgs.normal };
            let want = opts.arch.as_deref().unwrap_or("x86_64");
            let arch = ARCHES.iter().map(|a| a.name).find(|n| *n == want).unwrap_or("x86_64");
            let cores = opts.cores.unwrap_or(4);
            let cfg = qemu::Config {
                name: "by hand",
                arch,
                bios: opts.bios,
                el2: opts.el2,
                cores,
                cpu: None,
                expect: &[],
                screens: if opts.two_screens {
                    qemu::Screens::TwoVirtioGpu
                } else {
                    qemu::Screens::FirmwareWithTablet
                },
                ahci: qemu::Ahci::None,
                usb: qemu::Usb::None,
                // The test network, as the boot tests' x86-64 UEFI machine has: its pages and
                // names are there to try by hand (`fetch http://www.test.pbr/`).
                net: qemu::Net::Testnet,
                secure_boot: false,
            };
            qemu::run(&cfg, &img, &work_dir(&root)?)
        }
        "qemu-test" => {
            let imgs = build_all(&root, &Toolchain::find(&root)?, opts.release, &cmdline_words())?;
            qemu_test(&root, &imgs)
        }
        "check" => check(&root, &Toolchain::find(&root)?),
        "test" => test(&root),
        "ci" => {
            let tc = Toolchain::find(&root)?;
            check(&root, &tc)?;
            test(&root)?;
            build_all(&root, &tc, true, &cmdline_words())?;
            let imgs = build_all(&root, &tc, false, &cmdline_words())?;
            qemu_test(&root, &imgs)?;
            println!("ci: all passed");
            Ok(())
        }
        "classic" => classic(&root),
        "classic-disk" => classicdisk::run(&root),
        "interfaces" => interfaces(&root),
        "doctor" => Toolchain::find(&root).map(|tc| tc.report()),
        "help" | "--help" | "-h" => {
            println!("{}", HELP.trim());
            Ok(())
        }
        other => Err(format!("unknown command `{other}`\n\n{}", HELP.trim())),
    }
}

const HELP: &str = "
PrettyBigRock build tool

  cargo xtask build [--release]          build everything, and the boot disk image
                                         (PBR_MICROCODE=<folder> adds Intel's microcode;
                                         PBR_FIRMWARE=<folder> adds the RTL8168E's PHY patch)
  cargo xtask build --for-release        build the parts of a release, not signed: what anyone
                                         can build again and compare (note 0042)
  cargo xtask run [--arch NAME] [--bios] [--el2] [--selftest] [--two-screens] [--cores N]
                  [--release]
                                         start PrettyBigRock in QEMU, in a window
  cargo xtask soak [--hours N] [--every SECONDS] [--leak]
                                         leave the system running under a light load, 72 hours
                                         unless told otherwise, and look for what keeps growing
                                         (needs KVM; --leak plants a leak it must find)
  cargo xtask soak-check FILE            the same judgement, of a log from a soak test elsewhere
  cargo xtask qemu-test [--release]      boot every configuration; check the kernel starts
                                         (PBR_QEMU_ONLY=<text> picks configurations by name;
                                         PBR_QEMU_KVM=1 runs x86-64 under KVM)
  cargo xtask check                      formatting and lints
  cargo xtask test                       unit tests on this computer
  cargo xtask ci                         check, test, build and boot everything
  cargo xtask fuzz                       run every fuzzer in fuzz/ for a while
                                         (PBR_FUZZ_SECONDS=<s>, 30; PBR_FUZZ_ONLY=<text>;
                                         needs `cargo install cargo-fuzz --locked`)
  cargo xtask timing                     check that how long lib/crypto takes doesn't depend on
                                         its secrets; needs a machine doing nothing else
                                         (PBR_TIMING_SECONDS=<s for each function>, 6;
                                         PBR_TIMING_ONLY=<text>)
  cargo xtask interfaces                 print the code generated from interfaces/
  cargo xtask tzdata                     check data/tzdata's SHA-512s and compile it into
                                         lib/tz/src/zones.bin (note 0041), saying what changed
  cargo xtask worlds                     compile data/worlds into lib/worlds/src/table.rs (note 0044)
  cargo xtask roots                      check data/roots's SHA-256 and turn Mozilla's roots for
                                         websites into lib/x509/src/roots.bin (note 0039)
  cargo xtask writer                     build the image writer as people download it, for Windows
                                         and Linux, in build/writer/
  cargo xtask compare A B                say where two builds' files, or two folders of them,
                                         first differ (note 0042: builds must be repeatable)
  cargo xtask keys new FILE LIST         make the keys that sign releases (note 0042, section 3):
                                         FILE keeps the release keys, locked with a passphrase;
                                         LIST is the public list; the root keys go on paper
  cargo xtask keys check FILE LIST       check that the passphrase opens FILE
  cargo xtask keys check-root LIST       check the root keys' words, typed from the paper
  cargo xtask keys replace LIST FILE NEWLIST
                                         new release keys, in FILE, for lost or stolen ones;
                                         NEWLIST names them, signed with the root keys
  cargo xtask sign MANIFEST FILE LIST    sign a release manifest, into MANIFEST.sig
  cargo xtask release FILE PARTS         make a release, signed with the keys locked in FILE, if
                                         what is built here is the same as PARTS, the parts
                                         built somewhere else
  cargo xtask secure-boot-trial          make a stick image and a certificate for trying Secure
                                         Boot on a real PC, with a key made for it and forgotten
  cargo xtask classic                    build and test PrettyBigRock 1.x
  cargo xtask classic-disk               make tests/data/classic-1.3.img.gz with 1.3 itself
  cargo xtask microcode                  fetch Intel's microcode updates, checked, into
                                         build/microcode/intel-ucode
  cargo xtask firmware                   fetch the RTL8168E's PHY patch, checked, into
                                         build/firmware
  cargo xtask acpidump                   boot QEMU's machines and save their ACPI tables in
                                         tests/data/acpi (for lib/aml's tests)
  cargo xtask doctor                     show how the Rust toolchain was found

Architectures: x86_64 (the default for `run`), aarch64
";

#[derive(Default)]
struct Options {
    arch: Option<String>,
    release: bool,
    /// `build`: the parts of a release, which trust the release keys (`release.rs`).
    for_release: bool,
    bios: bool,
    el2: bool,
    selftest: bool,
    /// `run` with a virtio-gpu of two screens beside the firmware's (`--two-screens`).
    two_screens: bool,
    cores: Option<u32>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self> {
        let mut opts = Options::default();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--release" => opts.release = true,
                "--for-release" => opts.for_release = true,
                "--bios" => opts.bios = true,
                "--el2" => opts.el2 = true,
                "--selftest" => opts.selftest = true,
                "--two-screens" => opts.two_screens = true,
                "--cores" => {
                    let n = it.next().ok_or("--cores needs a number")?;
                    let n: u32 = n.parse().map_err(|_| format!("`{n}` isn't a number of cores"))?;
                    if !(1..=64).contains(&n) {
                        return Err("--cores must be between 1 and 64".into());
                    }
                    opts.cores = Some(n);
                }
                "--arch" => {
                    let name = it.next().ok_or("--arch needs a name")?;
                    if !ARCHES.iter().any(|x| x.name == name) {
                        return Err(format!("unknown architecture `{name}`"));
                    }
                    opts.arch = Some(name.clone());
                }
                other => return Err(format!("unknown option `{other}`")),
            }
        }
        if opts.arch.as_deref() == Some("aarch64") && opts.cores.is_some_and(|n| n > 8) {
            return Err("ARM64 PrettyBigRock can use at most 8 cores for now (GICv2)".into());
        }
        if opts.bios && opts.arch.as_deref() == Some("aarch64") {
            return Err("BIOS booting is for x86-64 only".into());
        }
        Ok(opts)
    }
}

/// Where QEMU's working files go.
fn work_dir(root: &Path) -> Result<PathBuf> {
    let d = root.join("build").join("qemu");
    fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    Ok(d)
}

/// The repository's top folder: the parent of this crate.
fn repo_root() -> Result<PathBuf> {
    let manifest = env::var("CARGO_MANIFEST_DIR").map_err(|_| "run this through `cargo xtask`")?;
    Path::new(&manifest)
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "can't find the repository".to_string())
}

// ------------------------------------------------------------------------------------------
// The toolchain

/// The Rust toolchain, and how each kernel target's core library will be provided.
struct Toolchain {
    version: String,
    sysroot: PathBuf,
    /// The library source, if installed (the `rust-src` component).
    source: Option<PathBuf>,
    /// Whether what is built trusts the release keys, and only them (`--for-release`, note 0042,
    /// decision 11).
    for_release: bool,
}

impl Toolchain {
    /// Finds the toolchain and checks it's the pinned version.
    fn find(root: &Path) -> Result<Self> {
        let pinned = pinned_version(root)?;
        let version = output(Command::new("rustc").arg("--version"))?;
        if !version.starts_with(&format!("rustc {pinned} ")) {
            return Err(format!(
                "PrettyBigRock is built with Rust {pinned} (rust-toolchain.toml), but `rustc` is: \
                 {version}\nInstall it with `rustup toolchain install {pinned}`."
            ));
        }
        let sysroot = PathBuf::from(output(Command::new("rustc").args(["--print", "sysroot"]))?);
        let src = sysroot.join("lib/rustlib/src/rust/library");
        let source = src.join("core/Cargo.toml").is_file().then_some(src);
        Ok(Toolchain { version, sysroot, source, for_release: false })
    }

    /// True if the core library for `target` came ready-built with the toolchain.
    fn has_prebuilt(&self, target: &str) -> bool {
        self.sysroot.join("lib/rustlib").join(target).join("lib").is_dir()
    }

    /// Extra `cargo` arguments and environment for building for `target`.
    ///
    /// Normally the toolchain has the target ready-built. Where it can't be downloaded (as in
    /// Claude's workspace, whose network blocks static.rust-lang.org), Cargo builds the core
    /// library from the Rust source instead. That needs an unstable Cargo feature, enabled with
    /// RUSTC_BOOTSTRAP on this exact stable compiler. See docs/design/0002-coding-rules.md.
    fn target_args(&self, target: &str) -> Result<CargoExtras> {
        if self.has_prebuilt(target) {
            Ok((vec![], vec![]))
        } else if self.source.is_some() {
            Ok((
                vec![
                    "-Zbuild-std=core,alloc,compiler_builtins",
                    "-Zbuild-std-features=compiler-builtins-mem",
                ],
                vec![("RUSTC_BOOTSTRAP", "1")],
            ))
        } else {
            Err(format!(
                "the Rust toolchain has no core library for {target}, and no library source to \
                 build one from.\nInstall it with `rustup target add {target}`."
            ))
        }
    }

    /// The compiler flags for building something of ours ([`repeat::flags`]), and `extra`.
    fn flags(&self, root: &Path, extra: &str) -> String {
        let release = if self.for_release { " --cfg pbr_release_build" } else { "" };
        repeat::flags(root, &self.sysroot, &format!("{extra}{release}"))
    }

    fn report(&self) {
        println!("toolchain: {}", self.version);
        println!("sysroot:   {}", self.sysroot.display());
        for target in ARCHES.iter().flat_map(|a| [a.kernel_target, a.uefi_target]) {
            let how = if self.has_prebuilt(target) {
                "ready-built core library".to_string()
            } else if let Some(src) = &self.source {
                format!("core library built from source ({}), via RUSTC_BOOTSTRAP", src.display())
            } else {
                "MISSING: run `rustup target add`".to_string()
            };
            println!("  {target:<32} {how}");
        }
    }
}

/// The `channel` from rust-toolchain.toml.
fn pinned_version(root: &Path) -> Result<String> {
    let text = fs::read_to_string(root.join("rust-toolchain.toml"))
        .map_err(|e| format!("rust-toolchain.toml: {e}"))?;
    parse_channel(&text).ok_or_else(|| "rust-toolchain.toml has no `channel`".to_string())
}

fn parse_channel(toml: &str) -> Option<String> {
    toml.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "channel").then(|| value.trim().trim_matches('"').to_string())
    })
}

// ------------------------------------------------------------------------------------------
// The commands

/// Builds one binary for one target and returns its bytes.
fn build_artifact(
    root: &Path,
    tc: &Toolchain,
    package: &str,
    bin: &str,
    target: &str,
    release: bool,
) -> Result<Vec<u8>> {
    let (extra, envs) = tc.target_args(target)?;
    let mut cmd = cargo(root);
    cmd.args(["build", "--package", package, "--target", target]);
    if release {
        cmd.arg("--release");
    }
    cmd.args(&extra).envs(envs.iter().copied());
    // UEFI programs are Windows-style executables. Their debug information goes in a separate
    // file whose details (and the timestamp) end up inside them, so leave it out and ask the
    // linker for a timestamp derived from the contents: then they're repeatable too.
    let pe = if target.ends_with("-uefi") {
        "-C debuginfo=0 -C link-arg=/Brepro -C link-arg=/DEBUG:NONE"
    } else {
        ""
    };
    cmd.env(RUSTFLAGS, tc.flags(root, pe));
    status(&mut cmd)?;
    let profile = if release { "release" } else { "debug" };
    let built = root.join("target").join(target).join(profile).join(bin);
    fs::read(&built).map_err(|e| format!("{}: {e}", built.display()))
}

/// Cargo arguments and environment for building for a program target (`targets/*.json`). A
/// target of our own always needs `core` and `alloc` built from source (note 0009, section 5).
fn program_args(root: &Path, tc: &Toolchain, arch: &Arch) -> Result<ProgramArgs> {
    if tc.source.is_none() {
        return Err(
            "building programs needs the Rust library source: run `rustup component add rust-src`"
                .into(),
        );
    }
    let target = root.join("targets").join(format!("{}.json", arch.program_target));
    Ok((
        vec![
            "--target".into(),
            target.display().to_string(),
            "--target-dir".into(),
            "target/programs".into(),
            "-Zjson-target-spec".into(),
            "-Zbuild-std=core,alloc,compiler_builtins".into(),
            "-Zbuild-std-features=compiler-builtins-mem".into(),
        ],
        vec![("RUSTC_BOOTSTRAP", "1")],
    ))
}

/// Builds one program for `arch`, checks it against the rules for programs (note 0009,
/// section 2), and returns its bytes.
fn build_program(
    root: &Path,
    tc: &Toolchain,
    arch: &Arch,
    package: &str,
    bin: &str,
    release: bool,
) -> Result<Vec<u8>> {
    let (args, envs) = program_args(root, tc, arch)?;
    let mut cmd = cargo(root);
    cmd.args(["build", "--package", package]).args(&args).envs(envs.iter().copied());
    if release {
        cmd.arg("--release");
    }
    cmd.env(RUSTFLAGS, tc.flags(root, ""));
    cmd.env("PBR_BUILT", repeat::source_time().to_string());
    status(&mut cmd)?;
    let profile = if release { "release" } else { "debug" };
    let built = root.join("target/programs").join(arch.program_target).join(profile).join(bin);
    let bytes = fs::read(&built).map_err(|e| format!("{}: {e}", built.display()))?;
    pbr_elf::Program::parse(&bytes, arch.elf_machine).map_err(|e| {
        format!("the {} program `{bin}` breaks the rules for programs: {e}", arch.name)
    })?;
    Ok(bytes)
}

/// The two start-up archives [`build_archive`] makes for an architecture.
struct Archives {
    /// Everything, test programs included: for the boot tests' images.
    tests: Vec<u8>,
    /// Without the test programs and their manifests: for the ordinary image, which is what
    /// a release holds, so that its desktop doesn't list the test windows (`Test window`,
    /// `Gallery`).
    plain: Vec<u8>,
}

impl Archives {
    /// The archive for an image with this command line: the ordinary image (an empty one)
    /// gets the plain archive, the boot tests' images the one with the tests.
    fn for_cmdline(&self, cmdline: &[u8]) -> &[u8] {
        if cmdline.is_empty() { &self.plain } else { &self.tests }
    }
}

/// Whether an archive entry is only there for the boot tests: a `pbr-test-` program, or a
/// manifest from `tests/programs`.
fn only_for_tests(package_or_path: &str) -> bool {
    package_or_path.starts_with("pbr-test-") || package_or_path.starts_with("tests/")
}

/// Builds every program for `arch` and packs the start-up archives (note 0009, section 1).
fn build_archive(
    root: &Path,
    tc: &Toolchain,
    arch: &Arch,
    release: bool,
    fw: &firmware::Firmware,
) -> Result<Archives> {
    let profile = if release { "release" } else { "debug" };
    // Each file, with whether it is only for the tests.
    let mut files = Vec::new();
    for (package, bin, name) in PROGRAMS {
        let full = build_program(root, tc, arch, package, bin, release)?;
        write_out(root, &format!("build/{}/{profile}/{bin}", arch.name), &full)?;
        let stripped = elf::strip(&full).map_err(|e| format!("{bin}: {e}"))?;
        // Stripping must leave a valid program.
        pbr_elf::Program::parse(&stripped, arch.elf_machine)
            .map_err(|e| format!("{bin} after stripping: {e}"))?;
        files.push((*name, stripped, only_for_tests(package)));
    }
    for (name, path) in ARCHIVE_FILES {
        let bytes = fs::read(root.join(path)).map_err(|e| format!("{path}: {e}"))?;
        files.push((*name, bytes, only_for_tests(path)));
    }
    for (name, bytes) in &fw.archive {
        files.push((name.as_str(), bytes.clone(), false));
    }
    let archive = |with_tests: bool| -> Result<Vec<u8>> {
        let refs: Vec<(&str, &[u8])> = files
            .iter()
            .filter(|(_, _, test)| with_tests || !test)
            .map(|(n, d, _)| (*n, d.as_slice()))
            .collect();
        pbr_archive::build(&refs).map_err(|e| format!("the start-up archive: {e}"))
    };
    let (tests, plain) = (archive(true)?, archive(false)?);
    write_out(root, &format!("build/{}/{profile}/startup.arc", arch.name), &tests)?;
    write_out(root, &format!("build/{}/{profile}/startup-plain.arc", arch.name), &plain)?;
    Ok(Archives { tests, plain })
}

fn build_kernel(root: &Path, tc: &Toolchain, arch: &Arch, release: bool) -> Result<Vec<u8>> {
    let bytes = build_artifact(root, tc, "pbr-kernel", "kernel", arch.kernel_target, release)?;
    let header =
        elf::Header::parse(&bytes).map_err(|e| format!("the {} kernel: {e}", arch.name))?;
    if header.machine != arch.elf_machine {
        return Err(format!(
            "the {} kernel was built for the wrong machine ({})",
            arch.name, header.machine
        ));
    }
    if header.entry < KERNEL_BASE {
        return Err(format!(
            "the {} kernel's entry point {:#x} isn't in the kernel's range",
            arch.name, header.entry
        ));
    }
    Ok(bytes)
}

fn write_out(root: &Path, rel: &str, bytes: &[u8]) -> Result<PathBuf> {
    let out = root.join(rel);
    if let Some(dir) = out.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    fs::write(&out, bytes).map_err(|e| format!("{}: {e}", out.display()))?;
    println!("built {rel} ({} KiB)", bytes.len().div_ceil(1024));
    Ok(out)
}

/// Everything a system is put together from, before anything is signed. The same source always
/// gives the same parts (note 0042, section 1), whoever builds them: signing comes after.
struct Parts {
    /// For each of [`ARCHES`], the kernel, without what only debuggers need.
    kernels: Vec<Vec<u8>>,
    archives: Vec<Archives>,
    /// The UEFI loaders, not signed.
    loaders: Vec<Vec<u8>>,
    /// The BIOS loader's first stage, for the disk's first sector, and the rest of it.
    mbr: Vec<u8>,
    bios: Vec<u8>,
    ucode: Option<microcode::Microcode>,
    fw: firmware::Firmware,
    /// The image writer for each system, by name: only in a release.
    writers: Vec<(String, Vec<u8>)>,
}

impl Parts {
    fn build(root: &Path, tc: &Toolchain, release: bool) -> Result<Parts> {
        let profile = if release { "release" } else { "debug" };
        let (mut kernels, mut loaders, mut archives) = (Vec::new(), Vec::new(), Vec::new());
        let fw = firmware::from_env(root)?;
        for arch in ARCHES {
            archives.push(build_archive(root, tc, arch, release, &fw)?);
            let full = build_kernel(root, tc, arch, release)?;
            write_out(root, &format!("build/{}/{profile}/kernel.elf", arch.name), &full)?;
            kernels.push(elf::strip(&full).map_err(|e| format!("the {} kernel: {e}", arch.name))?);
            let (package, bin) = ("pbr-boot-uefi", "pbr-boot-uefi.efi");
            loaders.push(build_artifact(root, tc, package, bin, arch.uefi_target, release)?);
        }
        let ucode = microcode::from_env(root)?;
        if let Some(m) = &ucode {
            println!("microcode: {} of Intel's files on every image", m.files.len());
        }
        let (mbr, bios) = bios_loader(root, tc, release)?;
        let writers = if tc.for_release { writers::build(root, tc)? } else { Vec::new() };
        Ok(Parts { kernels, archives, loaders, mbr, bios, ucode, fw, writers })
    }

    /// The files of a slot (note 0042, section 5): the system, and the loaders, to be put in place
    /// when it is an update. `cmdline` is the image's command line, which decides whether it has
    /// the test programs; `loaders` are the signed ones.
    fn system<'a>(&'a self, cmdline: &str, loaders: &'a [Vec<u8>]) -> slot::Files<'a> {
        let mut system: slot::Files<'a> = Vec::new();
        for (i, arch) in ARCHES.iter().enumerate() {
            system.push((format!("{}/kernel.elf", arch.name), &self.kernels[i]));
            let archive = self.archives[i].for_cmdline(cmdline.as_bytes());
            system.push((format!("{}/startup.arc", arch.name), archive));
        }
        if let Some(m) = &self.ucode {
            system.extend(microcode::esp_files(m));
        }
        for (arch, loader) in ARCHES.iter().zip(loaders) {
            system.push((format!("loader/{}", arch.uefi_file), loader));
        }
        system.push(("loader/bios.bin".into(), &self.bios));
        system.extend(self.fw.esp.iter().map(|(p, d)| (p.clone(), &d[..])));
        system
    }
}

/// Builds the kernels and loaders for every architecture, and the boot disk image
/// (docs/design/0004-loaders-and-boot-disk.md). Returns the image's path.
fn build_all(root: &Path, tc: &Toolchain, release: bool, extra: &str) -> Result<Images> {
    let profile = if release { "release" } else { "debug" };
    let parts = Parts::build(root, tc, release)?;
    let archives = &parts.archives;
    // Signed for Secure Boot with the public test key (note 0042, section 7). The key takes a moment to
    // make, and is made once.
    let key = keys::test_secure_boot_key();
    let sign = |l: &[u8]| authenticode::signed(l, &key, secureboot::TEST_NAME);
    let loaders: Vec<Vec<u8>> = parts.loaders.iter().map(|l| sign(l)).collect::<Result<_>>()?;
    for (arch, l) in ARCHES.iter().zip(&loaders) {
        write_out(root, &format!("build/{}/{profile}/{}", arch.name, arch.uefi_file), l)?;
    }
    // Six images: the ordinary one, without the test programs, and three whose command lines
    // ask for the boot tests: the self-test, the desktop test (note 0026, section 6), and the
    // desktop test in text mode (note 0024, section 11). Then the USB stick images (note 0031,
    // section 1): the ordinary image with the system volume as a third partition, and the same
    // with the self-test, both with the words in `PBR_CMDLINE` added to their command lines
    // (for Roxy, `console=0x2f8`), since `cmdline.txt` can't be edited on a stick from Windows.
    // They come from `PBR_CMDLINE`, or from the command (`acpidump` gives its own word).
    let version = pbr_manifest::VERSION;
    let system_volume = datadisk::volume(image::SYSTEM_SECTORS * 512)?;
    fs::create_dir_all(root.join(format!("build/{profile}"))).map_err(|e| e.to_string())?;
    let broken: Vec<Vec<u8>> =
        archives.iter().map(|a| without_a_display(&a.plain)).collect::<Result<_>>()?;
    // The test update's loaders: the same programs with a sector more at the end, which neither the
    // firmware nor the first stage minds, so that there is something to replace.
    let longer = |l: &[u8]| [l, &[0x55; 512][..]].concat();
    let mut other_loaders = std::collections::BTreeMap::new();
    for (arch, l) in ARCHES.iter().zip(&parts.loaders) {
        other_loaders.insert(format!("loader/{}", arch.uefi_file), sign(&longer(l))?);
    }
    other_loaders.insert("loader/bios.bin".to_string(), longer(&parts.bios));
    let mut paths = Vec::new();
    for (name, base, stick) in [
        ("prettybigrock.img", "", false),
        ("prettybigrock-selftest.img", "selftest", false),
        ("prettybigrock-desktoptest.img", "desktoptest", false),
        ("prettybigrock-texttest.img", "text desktoptest", false),
        ("prettybigrock-stick.img", "", true),
        ("prettybigrock-stick-selftest.img", "selftest", true),
        // For the test that a broken update is taken back.
        (BROKEN_UPDATE, "", false),
    ] {
        let words: Vec<&str> =
            base.split_whitespace().chain(extra.split_whitespace().filter(|_| stick)).collect();
        let joined = words.join(" ");
        let cmdline = joined.as_bytes();
        // The system, in slot A. (Its programs follow the test words only: extra words such as
        // `console=` don't make an image a test image.)
        let system = parts.system(base, &loaders);
        // The ordinary system also as an update file, and in the text-mode test image one to install
        // (as a version of its own, so that it can be told from the one that is there, and signed
        // with new keys, whose list it brings).
        if name == "prettybigrock.img" {
            let update = slot::update(root, version, &system, false)?;
            write_out(root, &format!("build/{profile}/prettybigrock-{version}.pbu"), &update)?;
        }
        let next = if name == "prettybigrock-texttest.img" {
            let mut next = system.clone();
            for (path, data) in &mut next {
                if let Some(changed) = other_loaders.get(path.as_str()) {
                    *data = changed;
                }
            }
            Some(slot::update(root, &format!("{version}{TEST_UPDATE}"), &next, true)?)
        } else {
            None
        };
        let update = if name == BROKEN_UPDATE {
            let mut b = system.clone();
            for (arch, bad) in ARCHES.iter().zip(&broken) {
                let path = format!("{}/startup.arc", arch.name);
                b.iter_mut().filter(|(p, _)| *p == path).for_each(|(_, d)| *d = bad);
            }
            Some(slot::signed(root, &format!("{version}+broken"), &b)?)
        } else {
            None
        };
        let (system, manifest, signatures) = slot::signed(root, version, &system)?;
        let mut files: Vec<(String, &[u8])> = vec![
            ("PBR/A/manifest".into(), manifest.as_bytes()),
            ("PBR/A/manifest.sig".into(), signatures.as_bytes()),
            ("PBR/cmdline.txt".into(), cmdline),
        ];
        files.extend(system.iter().map(|(p, d)| (format!("PBR/A/{p}"), *d)));
        if let Some((system, manifest, signatures)) = &update {
            files.push(("PBR/B/manifest".into(), manifest.as_bytes()));
            files.push(("PBR/B/manifest.sig".into(), signatures.as_bytes()));
            files.extend(system.iter().map(|(p, d)| (format!("PBR/B/{p}"), *d)));
        }
        if let Some(next) = &next {
            files.push(("UPDATE.PBU".into(), next));
        }
        for (arch, loader) in ARCHES.iter().zip(&loaders) {
            files.push((format!("EFI/BOOT/{}", arch.uefi_file), loader));
        }
        let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, d)| (p.as_str(), *d)).collect();
        let mut img = image::build(&image::Contents {
            mbr_code: &parts.mbr,
            bios_partition: &parts.bios,
            esp_files: &refs,
            system_volume: stick.then_some(&system_volume[..]),
            version,
        })?;
        if update.is_some() {
            image::write_state(&mut img, &pbr_slots::State::new().installed());
        }
        let rel = format!("build/{profile}/{name}");
        image::write_sparse(&root.join(&rel), &img)?;
        println!("built {rel} ({} MiB)", img.len() >> 20);
        paths.push(root.join(rel));
    }
    // And the disk the release's launcher attaches, already set up for `owner`.
    let data = root.join(format!("build/{profile}/prettybigrock-data.img"));
    datadisk::write(&data)?;
    Ok(Images {
        normal: paths.remove(0),
        selftest: paths.remove(0),
        desktop: paths.remove(0),
        text: paths.remove(0),
        stick: paths.remove(0),
        broken: paths.remove(1),
    })
}

/// An image whose waiting update is one that has no working display server.
const BROKEN_UPDATE: &str = "prettybigrock-broken-update.img";

/// The start-up archive with another program in the display server's place, which ends at once each
/// time it is started: as an update that breaks the desktop would be.
fn without_a_display(archive: &[u8]) -> Result<Vec<u8>> {
    let a = pbr_archive::Archive::parse(archive).map_err(|e| format!("the archive: {e}"))?;
    let shell = a.find("apps/shell").ok_or("the archive has no shell")?.data;
    let files: Vec<(&str, &[u8])> =
        a.entries().map(|e| (e.name, if e.name == "display" { shell } else { e.data })).collect();
    pbr_archive::build(&files).map_err(|e| format!("the start-up archive: {e}"))
}

/// What the version of the update on the text-mode test image has after this one's.
const TEST_UPDATE: &str = "+update";

/// The boot disk images [`build_all`] makes.
struct Images {
    /// The ordinary image.
    normal: PathBuf,
    /// The same, with `selftest` on the kernel's command line.
    selftest: PathBuf,
    /// The same, with `desktoptest`.
    desktop: PathBuf,
    /// The same, with `text desktoptest`.
    text: PathBuf,
    /// The USB stick image, with the extra command-line words.
    stick: PathBuf,
    /// The ordinary image with a broken update waiting ([`BROKEN_UPDATE`]).
    broken: PathBuf,
}

/// The words `PBR_CMDLINE` adds to the stick images' command lines.
fn cmdline_words() -> String {
    env::var("PBR_CMDLINE").unwrap_or_default()
}

/// The BIOS loader: its first stage (for the MBR, with where to find the rest filled in) and
/// what goes in the BIOS boot partition (the rest of the loader).
fn bios_loader(root: &Path, tc: &Toolchain, release: bool) -> Result<(Vec<u8>, Vec<u8>)> {
    // The BIOS loader lives at low addresses, so it needs the "small" code model rather than
    // the kernel target's default. It builds in its own target folder so the different flags
    // don't make Cargo rebuild the kernel's dependencies every time.
    let (extra, envs) = tc.target_args(BIOS_TARGET)?;
    let mut cmd = cargo(root);
    cmd.args([
        "build",
        "--package",
        "pbr-boot-bios",
        "--target",
        BIOS_TARGET,
        "--target-dir",
        "target/bios",
    ]);
    if release {
        cmd.arg("--release");
    }
    cmd.args(&extra).envs(envs.iter().copied());
    cmd.env(RUSTFLAGS, tc.flags(root, "-C code-model=small -C relocation-model=static"));
    status(&mut cmd)?;
    let profile = if release { "release" } else { "debug" };
    let path = root.join("target/bios").join(BIOS_TARGET).join(profile).join("pbr-boot-bios");
    let file = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let flat = elf::flat_binary(&file, 0x7C00).map_err(|e| format!("the BIOS loader: {e}"))?;
    if flat.len() <= 0x400 {
        return Err("the BIOS loader has no second stage".into());
    }
    let rest = &flat[0x400..]; // from 0x8000
    let sectors = rest.len().div_ceil(512);
    if sectors > pbr_slots::bios::MAX_SECTORS as usize {
        return Err(format!("the BIOS loader is too big: {sectors} sectors"));
    }
    let mut mbr = flat[..432.min(flat.len())].to_vec();
    mbr.resize(440, 0);
    mbr[432..436].copy_from_slice(&(image::BIOS_PARTITION_LBA as u32).to_le_bytes());
    mbr[436..438].copy_from_slice(&(sectors as u16).to_le_bytes());

    let mut part = rest.to_vec();
    part.resize(sectors * 512, 0);
    Ok((mbr, part))
}

fn qemu_test(root: &Path, imgs: &Images) -> Result {
    let work = work_dir(root)?;
    let mut failed = Vec::new();
    // PBR_QEMU_ONLY=<text> runs only the configurations whose name contains it (to save time
    // while working on one).
    let only = std::env::var("PBR_QEMU_ONLY").unwrap_or_default();
    // 1.3's RockFS code, to check the disk 1.3 made after each boot. It needs a C compiler;
    // without one, only the Python tool checks it.
    let host = match build_rfs_host(root) {
        Ok(h) => Some(h),
        Err(e) => {
            println!("boot test: 1.3's code won't check the disk 1.3 made ({e})");
            None
        }
    };
    // PBR_QEMU_BOOT=selftest or =desktop runs only that boot of each configuration, and =loader
    // only the short starts of the self-test's that are about the loader.
    let boot = std::env::var("PBR_QEMU_BOOT").unwrap_or_default();
    let chosen: Vec<&qemu::Config> =
        qemu::TESTS.iter().filter(|c| c.name.contains(&only)).collect();
    // A name that matches nothing would otherwise run nothing and report success.
    if chosen.is_empty() {
        let names: Vec<&str> = qemu::TESTS.iter().map(|c| c.name).collect();
        return Err(format!("PBR_QEMU_ONLY={only:?} matches none of: {}", names.join("; ")));
    }
    for cfg in chosen.iter().copied() {
        if boot == "desktop" {
            desktop_boot(cfg, imgs, &work, &mut failed);
            continue;
        }
        print!("boot test: {} ... ", cfg.name);
        use std::io::Write as _;
        let _ = std::io::stdout().flush();
        let system = || {
            qemu::test(cfg, &imgs.selftest, &work, BOOT_TEST_LIMIT)
                .and_then(|_| qemu::check_classic(cfg, &work, host.as_deref()))
                .and_then(|_| qemu::check_fat(&work))
                .and_then(|_| qemu::check_shell(cfg, &work))
                .and_then(|_| after_ahci(cfg, &work))
        };
        match if boot == "loader" { Ok(()) } else { system() }
            // (At EL2 it is the same loader as at EL1.)
            .and_then(|_| match cfg.el2 {
                true => Ok(()),
                false => verified::test(cfg, &imgs.selftest, &work),
            })
            .and_then(|_| match cfg.el2 {
                true => Ok(()),
                false => verified::written(cfg, &imgs.desktop, &work),
            })
            // Secure Boot is the firmware's, and tested on PCs' alone.
            .and_then(|_| match cfg.arch == "x86_64" && !cfg.bios {
                true => secureboot::test(cfg, &imgs.selftest, &work),
                false => Ok(()),
            }) {
            Ok(_) => println!("ok"),
            Err(e) => {
                println!("FAILED");
                eprintln!("{e}");
                failed.push(format!("{} (self-test)", cfg.name));
            }
        }
        if boot.is_empty() {
            desktop_boot(cfg, imgs, &work, &mut failed);
        }
    }
    if failed.is_empty() {
        let what = match boot.as_str() {
            "selftest" => "the self-test boot",
            "loader" => "the loader's starts",
            "desktop" => "the desktop boot",
            _ => "both boots",
        };
        println!(
            "qemu-test: {} of {} configurations passed {what}",
            chosen.len(),
            qemu::TESTS.len()
        );
        Ok(())
    } else {
        Err(format!("boot tests failed: {}", failed.join(", ")))
    }
}

/// After a boot of a configuration with the foreign disk: it must be unchanged.
fn after_ahci(cfg: &qemu::Config, work: &Path) -> Result {
    match cfg.ahci {
        qemu::Ahci::Foreign => testdisks::check_foreign(work),
        _ => Ok(()),
    }
}

/// The desktop boot of one configuration (note 0026, section 6), noting a failure.
fn desktop_boot(cfg: &qemu::Config, imgs: &Images, work: &Path, failed: &mut Vec<String>) {
    use std::io::Write as _;
    print!("desktop test: {} ... ", cfg.name);
    let _ = std::io::stdout().flush();
    match desktop::test(cfg, &imgs.desktop, &imgs.text, work, BOOT_TEST_LIMIT)
        .and_then(|_| after_ahci(cfg, work))
        // (On one configuration: it is the same code on all of them, and takes two starts.)
        .and_then(|()| match cfg.arch == "x86_64" && !cfg.bios {
            true => verified::broken_update(cfg, &imgs.broken, work),
            false => Ok(()),
        }) {
        Ok(_) => println!("ok"),
        Err(e) => {
            println!("FAILED");
            eprintln!("{e}");
            failed.push(format!("{} (desktop)", cfg.name));
        }
    }
}

fn check(root: &Path, tc: &Toolchain) -> Result {
    status(cargo(root).args(["fmt", "--all", "--check"]))?;
    // The fuzzers are a workspace of their own (fuzz/), so `--all` doesn't reach them.
    status(cargo(root).args(["fmt", "--check", "--manifest-path", "fuzz/Cargo.toml"]))?;
    let mut host = cargo(root);
    host.arg("clippy");
    for c in HOST_CRATES {
        host.args(["--package", c]);
    }
    status(host.args(["--all-targets", "--", "-D", "warnings"]))?;
    for arch in ARCHES {
        let (args, envs) = program_args(root, tc, arch)?;
        let mut cmd = cargo(root);
        cmd.arg("clippy");
        for c in PROGRAM_CRATES {
            cmd.args(["--package", c]);
        }
        cmd.args(&args).envs(envs.iter().copied()).env(RUSTFLAGS, tc.flags(root, ""));
        status(cmd.args(["--", "-D", "warnings"]))?;
    }
    let (extra, envs) = tc.target_args(BIOS_TARGET)?;
    status(
        cargo(root)
            .args([
                "clippy",
                "--package",
                "pbr-boot-bios",
                "--target",
                BIOS_TARGET,
                "--target-dir",
                "target/bios",
            ])
            .args(&extra)
            .envs(envs.iter().copied())
            .env(RUSTFLAGS, tc.flags(root, "-C code-model=small -C relocation-model=static"))
            .args(["--", "-D", "warnings"]),
    )?;
    for arch in ARCHES {
        for (package, target) in
            [("pbr-kernel", arch.kernel_target), ("pbr-boot-uefi", arch.uefi_target)]
        {
            let (extra, envs) = tc.target_args(target)?;
            status(
                cargo(root)
                    .args(["clippy", "--package", package, "--target", target])
                    .args(&extra)
                    .envs(envs.iter().copied())
                    .env(
                        RUSTFLAGS,
                        tc.flags(
                            root,
                            if target.ends_with("-uefi") {
                                "-C debuginfo=0 -C link-arg=/Brepro -C link-arg=/DEBUG:NONE"
                            } else {
                                ""
                            },
                        ),
                    )
                    .args(["--", "-D", "warnings"]),
            )?;
        }
    }
    check_licence_headers(root)?;
    check_vendored(root)?;
    repeat::check_no_hash_maps(root)?;
    println!("check: all passed");
    Ok(())
}

fn test(root: &Path) -> Result {
    let mut cmd = cargo(root);
    cmd.arg("test");
    for c in HOST_CRATES {
        cmd.args(["--package", c]);
    }
    // Cargo runs each test program through `tools/test-runner.py` (`.cargo/config.toml`),
    // which limits its memory and time; the Python tests go through it too.
    status(&mut cmd)?;
    status(limited(root).args(["python3", "tools/test_rockfs.py"]))?;
    // The test network's router (note 0043): on its own, and against Linux's clients where
    // `sudo -n` works (GitHub's runners), in a network namespace.
    status(limited(root).args(["python3", "tools/test_testnet.py"]))?;
    rockfs_cross(root, None)?;
    println!("test: all passed");
    Ok(())
}

/// The timing tests (note 0039, section 6; `lib/crypto/tests/timing.rs`), built with
/// optimisation, as releases are: what is measured is the machine code people will run.
fn timing(root: &Path) -> Result {
    let seconds = env::var("PBR_TIMING_SECONDS").unwrap_or_else(|_| "6".into());
    let each: f64 =
        seconds.parse().map_err(|_| format!("PBR_TIMING_SECONDS={seconds} isn't a number"))?;
    // It is one long test, so the usual limits (`tools/test-runner.py`) would stop it. Up to 40
    // functions, and as long again for making their secrets, is far more than it has.
    let limit = (each * 80.0) as u64 + 600;
    let mut cmd = cargo(root);
    cmd.args(["test", "--release", "--package", "pbr-crypto", "--test", "timing"])
        .args(["--", "--ignored", "--nocapture"])
        .env("PBR_TEST_GRACE_S", limit.to_string())
        .env("PBR_TEST_TIMEOUT_S", limit.to_string());
    status(&mut cmd)
}

/// A command that runs a test program with the memory and time limits of
/// `tools/test-runner.py`, which says what they are; the program and its arguments follow.
fn limited(root: &Path) -> Command {
    let mut cmd = Command::new(root.join("tools").join("test-runner.py"));
    cmd.current_dir(root).arg("--any");
    cmd
}

/// Builds `rockfs-rs` and runs `tools/rockfs_cross.py`: the Rust RockFS against the Python tool
/// and, when `rfs_host` (the C code, built by `classic`) is given, against the C code too.
fn rockfs_cross(root: &Path, rfs_host: Option<&Path>) -> Result {
    status(cargo(root).args(["build", "--release", "--package", "rockfs-rs"]))?;
    let work = env::temp_dir().join("pbr-rockfs-cross");
    let mut cmd = limited(root);
    cmd.arg("python3")
        .arg("tools/rockfs_cross.py")
        .arg(root.join("target").join("release").join("rockfs-rs"))
        .arg(&work);
    if let Some(host) = rfs_host {
        cmd.arg(host);
    }
    status(&mut cmd)
}

/// The interface files in `interfaces/`, in order.
fn interface_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = fs::read_dir(root.join("interfaces"))
        .map_err(|e| format!("interfaces/: {e}"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "pbi"))
        .collect();
    files.sort();
    Ok(files)
}

/// Prints the Rust generated from every interface file (formatted, if `rustfmt` is there), to
/// review what `lib/interfaces` builds.
fn interfaces(root: &Path) -> Result {
    let mut out = pbr_interface_compiler::rust::header();
    for f in interface_files(root)? {
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let src = fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?;
        let code = pbr_interface_compiler::compile(&src, &name)
            .map_err(|d| format!("interfaces/{name}:{d}"))?;
        out.push('\n');
        out.push_str(&code);
    }
    let formatted = Command::new("rustfmt")
        .args(["--edition", "2024", "--emit", "stdout", "--quiet"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .ok()
        .and_then(|mut child| {
            use std::io::Write as _;
            child.stdin.take()?.write_all(out.as_bytes()).ok()?;
            let o = child.wait_with_output().ok()?;
            o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
        });
    print!("{}", formatted.unwrap_or(out));
    Ok(())
}

/// Builds `rfs_host`: 1.3's RockFS code (`classic/kernel/rockfs.c`) as a host program, for the
/// cross-checks.
fn build_rfs_host(root: &Path) -> Result<PathBuf> {
    let host = root.join("target").join("rfs_host");
    fs::create_dir_all(root.join("target")).map_err(|e| e.to_string())?;
    status(
        Command::new("gcc")
            .current_dir(root.join("classic"))
            .args(["-O1", "-Ikernel", "-include", "stdlib.h", "-o"])
            .arg(&host)
            .args(["tools/hosttest/rfs_host.c", "kernel/rockfs.c", "kernel/disk.c"]),
    )?;
    Ok(host)
}

fn classic(root: &Path) -> Result {
    let dir = root.join("classic");
    status(Command::new("sh").current_dir(&dir).arg("build.sh"))?;
    let host = build_rfs_host(root)?;
    let work = env::temp_dir().join("pbr-crosscheck");
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    status(
        Command::new("python3")
            .current_dir(&dir)
            .arg("tools/hosttest/crosscheck.py")
            .arg(&host)
            .arg(&work),
    )?;
    rockfs_cross(root, Some(&host))?;
    println!("classic: built and cross-checked");
    Ok(())
}

/// Every source file must start with an SPDX licence line, and it must be the licence its
/// folder has (docs/design/0009-programs-and-granite.md, section 7; note 0002).
fn check_licence_headers(root: &Path) -> Result {
    let mut problems = Vec::new();
    for dir in
        ["boot", "fuzz", "interfaces", "kernel", "lib", "services", "tests", "tools", "xtask"]
    {
        walk(&root.join(dir), &mut |path| {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if !matches!(ext, "rs" | "ld" | "toml" | "s" | "py" | "pbi") {
                return;
            }
            let rel = path.strip_prefix(root).unwrap_or(path);
            // Vendored files keep their own licence and are checked by `check_vendored`.
            if is_vendored(rel) {
                return;
            }
            let text = fs::read_to_string(path).unwrap_or_default();
            let found = text
                .lines()
                .take(3)
                .find_map(|l| l.split_once("SPDX-License-Identifier:").map(|(_, id)| id.trim()));
            let want = licence_for(rel);
            match found {
                None => problems.push(format!("{}: no SPDX licence line", rel.display())),
                Some(id) if id != want => {
                    problems.push(format!("{}: says {id}, but its folder is {want}", rel.display()))
                }
                Some(_) => {}
            }
        });
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("licence lines are wrong:\n  {}", problems.join("\n  ")))
    }
}

/// The folders holding code copied from elsewhere, unchanged, each with a `SHA256SUMS` listing
/// every file of it that is code, and an `ORIGIN.md` saying where it came from (note 0039,
/// Changes, 18 December 2026: fiat-crypto's proven field arithmetic).
const VENDORED: &[&str] = &["lib/crypto/src/fiat/"];

/// Whether `rel` is vendored code (not the folder's own `mod.rs`, which is ours).
fn is_vendored(rel: &Path) -> bool {
    let s = rel.to_string_lossy().replace('\\', "/");
    VENDORED.iter().any(|v| s.starts_with(v)) && !s.ends_with("/mod.rs")
}

/// Every vendored file is exactly as it was copied: its SHA-256 is the one `SHA256SUMS` records,
/// and no code file in the folder is missing from it.
fn check_vendored(root: &Path) -> Result {
    let mut problems = Vec::new();
    for v in VENDORED {
        let dir = root.join(v);
        let sums = fs::read_to_string(dir.join("SHA256SUMS"))
            .map_err(|e| format!("{v}SHA256SUMS: {e}"))?;
        let mut listed = Vec::new();
        for line in sums.lines().filter(|l| !l.trim().is_empty()) {
            let Some((hash, name)) = line.split_once("  ") else {
                problems.push(format!("{v}SHA256SUMS: a line that isn't \"HASH  FILE\": {line}"));
                continue;
            };
            listed.push(name.to_string());
            let bytes = fs::read(dir.join(name)).unwrap_or_default();
            let got: String = pbr_crypto::sha2::Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if got != hash {
                problems.push(format!("{v}{name}: changed (or missing) since it was vendored"));
            }
        }
        for entry in fs::read_dir(&dir).map_err(|e| format!("{v}: {e}"))?.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if entry.path().is_dir() {
                problems.push(format!("{v}{name}: a folder, which SHA256SUMS can't answer for"));
            }
            if name.ends_with(".rs") && name != "mod.rs" && !listed.contains(&name) {
                problems.push(format!("{v}{name}: not in SHA256SUMS"));
            }
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("vendored code is wrong:\n  {}", problems.join("\n  ")))
    }
}

/// The licence a file must have, by where it is (DESIGN.md D16).
fn licence_for(rel: &Path) -> &'static str {
    let s = rel.to_string_lossy().replace('\\', "/");
    let under = |p: &str| s.starts_with(p);
    if under("lib/granite/")
        || under("lib/elf/")
        || under("lib/archive/")
        || under("lib/filetree/")
        || under("lib/files/")
        || under("lib/font/")
        || under("lib/draw/")
        || under("lib/window/")
        || under("lib/sandstone/")
        || under("lib/browse/")
        || under("lib/bmp/")
        || under("lib/tz/")
        || under("lib/worlds/")
        || under("lib/mime/")
        || under("lib/socket/")
        || under("lib/crypto/")
        || under("lib/x509/")
        || under("lib/tls/")
        || under("lib/http/")
        || under("targets/")
    {
        "MPL-2.0"
    } else if under("interfaces/") || under("lib/interfaces/") {
        "MIT"
    } else {
        "GPL-3.0-or-later"
    }
}

/// Calls `f` for every file under `dir`, leaving out what builds and fuzzers make: `target`
/// folders anywhere (the fuzz workspace has its own), and the fuzzers' `corpus`, `artifacts`
/// and `coverage` (which aren't ours to check, and are outside git).
fn walk(dir: &Path, f: &mut dyn FnMut(&Path)) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = entry.file_name();
            let in_fuzz = dir.file_name().is_some_and(|d| d == "fuzz");
            if name == "target"
                || (in_fuzz && ["corpus", "artifacts", "coverage"].iter().any(|n| name == *n))
            {
                continue;
            }
            walk(&path, f);
        } else {
            f(&path);
        }
    }
}

// ------------------------------------------------------------------------------------------
// Running things

fn cargo(root: &Path) -> Command {
    let mut cmd = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cmd.current_dir(root);
    cmd
}

fn status(cmd: &mut Command) -> Result {
    let shown = format!("{cmd:?}");
    let st = cmd.status().map_err(|e| format!("couldn't run {shown}: {e}"))?;
    if st.success() { Ok(()) } else { Err(format!("failed: {shown}")) }
}

fn output(cmd: &mut Command) -> Result<String> {
    let out = cmd.output().map_err(|e| format!("couldn't run {cmd:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{cmd:?} failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_channel() {
        let toml = "[toolchain]\n# a comment\nchannel = \"1.97.0\"\ncomponents = []\n";
        assert_eq!(parse_channel(toml).as_deref(), Some("1.97.0"));
        assert_eq!(parse_channel("[toolchain]\n"), None);
    }

    #[test]
    fn every_arch_has_a_kernel_module_and_linker_script() {
        let root = repo_root().unwrap();
        for arch in ARCHES {
            let dir = root.join("kernel/src/arch").join(arch.name);
            assert!(dir.join("mod.rs").is_file(), "{} has no mod.rs", arch.name);
            assert!(dir.join("linker.ld").is_file(), "{} has no linker.ld", arch.name);
        }
    }

    #[test]
    fn licences_by_folder() {
        assert_eq!(licence_for(Path::new("lib/granite/src/lib.rs")), "MPL-2.0");
        assert_eq!(licence_for(Path::new("lib/elf/Cargo.toml")), "MPL-2.0");
        assert_eq!(licence_for(Path::new("lib/font/src/lib.rs")), "MPL-2.0");
        assert_eq!(licence_for(Path::new("lib/draw/src/canvas.rs")), "MPL-2.0");
        assert_eq!(licence_for(Path::new("lib/window/src/lib.rs")), "MPL-2.0");
        assert_eq!(licence_for(Path::new("lib/sandstone/src/lib.rs")), "MPL-2.0");
        assert_eq!(licence_for(Path::new("lib/bmp/src/lib.rs")), "MPL-2.0");
        assert_eq!(licence_for(Path::new("lib/tls/src/lib.rs")), "MPL-2.0");
        assert_eq!(licence_for(Path::new("lib/testpng/src/lib.rs")), "GPL-3.0-or-later");
        assert_eq!(licence_for(Path::new("interfaces/echo.pbi")), "MIT");
        assert_eq!(licence_for(Path::new("lib/interfaces/build.rs")), "MIT");
        assert_eq!(licence_for(Path::new("kernel/src/main.rs")), "GPL-3.0-or-later");
        assert_eq!(licence_for(Path::new("lib/captree/src/lib.rs")), "GPL-3.0-or-later");
    }

    /// An archive written by `lib/archive` is read the same by `tools/startarc.py`, which was
    /// written from the specification alone; and a damaged one is refused by both.
    #[test]
    fn archive_cross_check() {
        let root = repo_root().unwrap();
        let big: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let files: [(&str, &[u8]); 3] =
            [("root", b"one"), ("drivers/serial", &big), ("empty", b"")];
        let arc = pbr_archive::build(&files).unwrap();
        let dir = env::temp_dir().join(format!("pbr-archive-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.arc");
        fs::write(&path, &arc).unwrap();
        let out = Command::new("python3")
            .arg(root.join("tools/startarc.py"))
            .args(["extract".as_ref(), path.as_os_str(), dir.join("out").as_os_str()])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        for (name, data) in files {
            assert_eq!(fs::read(dir.join("out").join(name)).unwrap(), data, "{name}");
        }
        let mut bad = arc.clone();
        bad[100] ^= 1;
        fs::write(&path, &bad).unwrap();
        let out = Command::new("python3")
            .arg(root.join("tools/startarc.py"))
            .args(["list".as_ref(), path.as_os_str()])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(pbr_archive::Archive::parse(&bad).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    /// The interface compiler's layouts agree with `tools/pbi_check.py`, which was written
    /// from note 0008 alone, for every interface file and the compiler's own awkward cases.
    #[test]
    fn interface_cross_check() {
        let root = repo_root().unwrap();
        let mut files = interface_files(&root).unwrap();
        files.push(root.join("lib/interface-compiler/tests/layouts.pbi"));
        let mut ours = String::new();
        for f in &files {
            let src = fs::read_to_string(f).unwrap();
            let i = pbr_interface_compiler::load(&src)
                .unwrap_or_else(|d| panic!("{}:{d}", f.display()));
            ours.push_str(&pbr_interface_compiler::layout_report(&i));
        }
        let out = Command::new("python3")
            .arg(root.join("tools/pbi_check.py"))
            .args(&files)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), ours);
        assert!(ours.lines().filter(|l| l.starts_with("op ")).count() >= 12);
    }

    #[test]
    fn options() {
        let o = Options::parse(&["--arch".into(), "aarch64".into(), "--release".into()]).unwrap();
        assert!(o.release);
        assert_eq!(o.arch.as_deref(), Some("aarch64"));
        assert!(Options::parse(&["--arch".into(), "z80".into()]).is_err());
        assert!(Options::parse(&["--nonsense".into()]).is_err());
        assert!(Options::parse(&["--arch".into(), "aarch64".into(), "--bios".into()]).is_err());
        assert_eq!(Options::parse(&["--cores".into(), "8".into()]).unwrap().cores, Some(8));
        assert!(Options::parse(&["--cores".into(), "0".into()]).is_err());
        assert!(Options::parse(&["--cores".into(), "lots".into()]).is_err());
        let arm9 = ["--arch".into(), "aarch64".into(), "--cores".into(), "9".into()];
        assert!(Options::parse(&arm9).is_err());
    }
}
