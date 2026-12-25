// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Checking a system before it is started: **verified boot** (note 0042, decision 5).
//!
//! A slot's manifest lists its files with their hashes, and two signatures say who made the
//! manifest. The public keys they are checked with are built into this loader. So nothing runs
//! that wasn't signed: if a file was changed, by a failing disk or by someone, its hash is
//! wrong; if the manifest was changed to match, its signatures are.
//!
//! Each file is read into memory once, checked there, and used from there: reading it again
//! afterwards would let a disk that lies give something else the second time.

use crate::efi::{File, LOADER_DATA, is_error};
use crate::{Firmware, SYSTEM, arch, say};
use alloc::format;
use alloc::string::{String, ToString};
use core::alloc::{GlobalAlloc, Layout};
use core::ptr::null_mut;
use core::sync::atomic::Ordering;
use pbr_release::{KeyList, MAX_SIGNATURES, MAX_TEXT, Manifest};

/// The keys that are trusted: the public test keys, in everything built from the repository.
static KEYS: &[u8] = include_bytes!("../../../keys/test/keys.txt");

/// A file in memory: its physical address and size.
type Loaded = (u64, u64);

/// A system read from a slot, every file of it checked.
pub struct System {
    pub kernel: Loaded,
    pub startup: Option<Loaded>,
    pub microcode: Option<Loaded>,
}

/// Loads the system in slot `name`, or says what is wrong with it.
pub fn load(fw: &Firmware, root: *mut File, name: &str) -> Result<System, String> {
    let read = |path: &str, most: usize| {
        let path = format!("\\PBR\\{name}\\{path}");
        fw.read_file(root, &path, most as u64).ok_or_else(|| format!("{path} can't be read"))
    };
    // SAFETY: `read_file` filled the bytes it answers, in pages of their own that nothing frees or
    // changes while this loader runs.
    let bytes =
        |(at, len): Loaded| unsafe { core::slice::from_raw_parts(at as *const u8, len as usize) };
    let text = read("manifest", MAX_TEXT)?;
    let signatures = read("manifest.sig", MAX_SIGNATURES)?;
    let keys = KeyList::parse(KEYS).map_err(|e| format!("this loader's own keys: {e}"))?;
    let manifest = keys
        .check_manifest(bytes(text), bytes(signatures))
        .map_err(|e| format!("its manifest: {e}"))?;

    // A file the manifest lists has to be there, and right; one it doesn't list isn't used.
    let file = |path: &str| -> Result<Option<Loaded>, String> {
        let Some(entry) = manifest.file(path) else { return Ok(None) };
        let size = usize::try_from(entry.size).unwrap_or(usize::MAX);
        let loaded = read(&path.replace('/', "\\"), size)?;
        manifest.check_file(path, bytes(loaded)).map_err(|e| format!("{path}: {e}"))?;
        Ok(Some(loaded))
    };
    let arch = arch::NAME;
    let kernel = file(&format!("{arch}/kernel.elf"))?;
    let system = System {
        kernel: kernel.ok_or("it has no kernel for this processor".to_string())?,
        // (The start-up archive, note 0009: the kernel says so if there is none.)
        startup: file(&format!("{arch}/startup.arc"))?,
        microcode: microcode(&manifest, file)?,
    };
    say!("Slot {name}: PrettyBigRock {}, signed and whole.", manifest.version);
    Ok(system)
}

/// This processor's microcode update, if the system has Intel's file for it (note 0027, section
/// 1e).
#[cfg(target_arch = "x86_64")]
fn microcode(
    _: &Manifest,
    file: impl Fn(&str) -> Result<Option<Loaded>, String>,
) -> Result<Option<Loaded>, String> {
    let name = pbr_microcode::file_name(core::arch::x86_64::__cpuid(1).eax);
    file(&format!("x86_64/ucode/{}", core::str::from_utf8(&name).unwrap_or("")))
}

#[cfg(not(target_arch = "x86_64"))]
fn microcode(
    _: &Manifest,
    _: impl Fn(&str) -> Result<Option<Loaded>, String>,
) -> Result<Option<Loaded>, String> {
    Ok(None)
}

/// The heap, for `lib/release`, out of the firmware's own pool: Rust's `alloc` library takes its
/// memory from whatever is declared `#[global_allocator]`.
struct Pool;

#[global_allocator]
static POOL: Pool = Pool;

/// The firmware's pool aligns to this.
const ALIGNED: usize = 8;

// SAFETY: memory comes from the firmware's `AllocatePool`, aligned to 8 bytes; anything needing more
// is refused with a null pointer, as is everything once the firmware is gone.
unsafe impl GlobalAlloc for Pool {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let st = SYSTEM.load(Ordering::Relaxed);
        let mut p = null_mut();
        if st.is_null() || l.align() > ALIGNED {
            return p;
        }
        // SAFETY: boot services are running (SYSTEM isn't null).
        let s = unsafe { ((*(*st).boot_services).allocate_pool)(LOADER_DATA, l.size(), &mut p) };
        if is_error(s) { null_mut() } else { p }
    }

    unsafe fn dealloc(&self, p: *mut u8, _: Layout) {
        let st = SYSTEM.load(Ordering::Relaxed);
        if !st.is_null() {
            // SAFETY: `p` came from `alloc` above, and boot services are running.
            unsafe { ((*(*st).boot_services).free_pool)(p) };
        }
    }
}
