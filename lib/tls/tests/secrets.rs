// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Secrets must be wiped before their memory is given back (note 0039, section 1: "keys are
//! types of their own that wipe themselves when dropped"). This program's memory allocator looks
//! through every block as it is freed for the secrets of a connection run once before (the test
//! server's random numbers are fixed, so every run has the same).

mod server;

use pbr_crypto::ml_kem;
use pbr_tls::keys;
use pbr_tls::record::content::HANDSHAKE;
use pbr_tls::suite::Suite;
use server::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Watching;

static ON: AtomicBool = AtomicBool::new(false);
static FOUND: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];
static mut SECRETS: [(usize, [u8; 32]); 16] = [(0, [0; 32]); 16];

// SAFETY: every call is passed on to the system's allocator as it is; a block is only read
// before it is freed, while it is still ours.
unsafe impl GlobalAlloc for Watching {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // SAFETY: the caller's promises are the system allocator's. (Zeroed, so that what is
        // read below is never memory nobody has written.)
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if ON.load(Ordering::SeqCst) {
            // SAFETY: the block is the caller's, `l.size()` long, and was zeroed when made; the
            // secrets are written before `ON` is set, by the only thread there is.
            let (block, secrets) =
                unsafe { (std::slice::from_raw_parts(p, l.size()), &*std::ptr::addr_of!(SECRETS)) };
            for (i, (n, s)) in secrets.iter().enumerate() {
                if *n > 0 && block.windows(*n).any(|w| w == &s[..*n]) {
                    FOUND[i].fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        // SAFETY: as for `alloc`.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Watching = Watching;

#[test]
fn secrets_are_wiped_before_their_memory_is_freed() {
    let suite = Suite::Aes128GcmSha256;
    let run = || {
        let (c, mut s) = begin(suite, HYBRID);
        let m = s.hello().message();
        s.said_hello(&m);
        let flight = s.flight();
        (c, s, m, flight)
    };
    let (mut c, s, m, flight) = run();
    let hs = keys::handshake_secret(suite, &s.shared);
    let empty = pbr_crypto::sha2::Sha256::digest(b"");
    let names: Vec<(&str, Vec<u8>)> = vec![
        ("the ML-KEM shared secret", s.shared[..32].to_vec()),
        ("the X25519 shared secret", s.shared[32..].to_vec()),
        ("the handshake secret", hs.to_vec()),
        (
            "the salt of the master secret",
            keys::derive_secret(suite, &hs, b"derived", &empty).to_vec(),
        ),
        ("the master secret", keys::master_secret(suite, &hs).to_vec()),
        ("the server's application traffic secret", s.s_ap.clone()),
        ("the client's application traffic secret", s.c_ap.clone()),
        ("the server's application key", keys::traffic_keys(suite, &s.s_ap).0.to_vec()),
        ("the client's application key", keys::traffic_keys(suite, &s.c_ap).0.to_vec()),
        ("the server's handshake key", keys::traffic_keys(suite, &s.s_hs).0.to_vec()),
        (
            "the client's finished key",
            keys::expand_label(suite, &s.c_hs, b"finished", b"", 32).to_vec(),
        ),
    ];
    for (i, (_, v)) in names.iter().enumerate() {
        // SAFETY: `ON` isn't set yet, so nothing else looks at `SECRETS`.
        unsafe {
            let slot = &mut (*std::ptr::addr_of_mut!(SECRETS))[i];
            slot.0 = v.len();
            slot.1[..v.len()].copy_from_slice(v);
        }
    }
    let hello = plain(HANDSHAKE, &m);
    let _ = ml_kem::ML_KEM_768;
    // Only the client runs while the allocator watches.
    ON.store(true, Ordering::SeqCst);
    let (a, b) = (c.receive(&hello), c.receive(&flight));
    let connected = c.is_connected();
    drop(c);
    ON.store(false, Ordering::SeqCst);
    assert!(a.is_ok() && b.is_ok() && connected);
    let left: Vec<String> = names
        .iter()
        .zip(&FOUND)
        .filter(|(_, n)| n.load(Ordering::SeqCst) > 0)
        .map(|((name, _), n)| format!("{name} ({} times)", n.load(Ordering::SeqCst)))
        .collect();
    assert!(left.is_empty(), "left in freed memory: {left:#?}");
}
