// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Stand-ins for the parts of the kernel `kernel/src/rng.rs` uses, so the real file runs in a
//! host test. A lock can run a "preempting thread" as it is released, and remembers where its
//! value is, so a test can read it as someone with a copy of the kernel's memory would.

#![allow(dead_code)]

pub mod sync {
    use std::cell::{RefCell, UnsafeCell};
    use std::sync::{Mutex, MutexGuard, OnceLock};

    pub enum Level {
        Random,
    }
    type Hook = Box<dyn FnMut(&'static str)>;
    thread_local! { static ON_UNLOCK: RefCell<Option<Hook>> = const { RefCell::new(None) }; }
    /// Where every lock's value taken so far is: name, address, size.
    pub static MEMORY: Mutex<Vec<(&'static str, usize, usize)>> = Mutex::new(Vec::new());

    pub fn on_unlock(h: Option<Hook>) {
        ON_UNLOCK.with(|o| *o.borrow_mut() = h);
    }

    /// The bytes of every lock's value called `name`.
    pub fn memory(name: &str) -> Vec<Vec<u8>> {
        let all = MEMORY.lock().unwrap();
        // SAFETY: only ever given the address and size of a lock's value, in a static or in the
        // cores' list, which live as long as the program. (Read while nothing changes them.)
        let one =
            |a: usize, n| (0..n).map(move |i| unsafe { ((a + i) as *const u8).read_volatile() });
        all.iter().filter(|m| m.0 == name).map(|m| one(m.1, m.2).collect()).collect()
    }

    pub struct SpinLock<T> {
        real: Mutex<()>,
        name: &'static str,
        value: UnsafeCell<T>,
    }
    // SAFETY: the value is reached only through a `Guard`, which holds `real`.
    unsafe impl<T: Send> Sync for SpinLock<T> {}
    pub struct Guard<'a, T> {
        lock: &'a SpinLock<T>,
        held: Option<MutexGuard<'a, ()>>,
    }
    impl<T> SpinLock<T> {
        pub const fn new(_: Level, name: &'static str, value: T) -> Self {
            SpinLock { real: Mutex::new(()), name, value: UnsafeCell::new(value) }
        }
        pub fn lock(&self) -> Guard<'_, T> {
            let held = Some(self.real.lock().unwrap());
            let at = (self.name, self.value.get() as usize, size_of::<T>());
            let mut all = MEMORY.lock().unwrap();
            if !all.contains(&at) {
                all.push(at);
            }
            Guard { lock: self, held }
        }
    }
    impl<T> std::ops::Deref for Guard<'_, T> {
        type Target = T;
        fn deref(&self) -> &T {
            // SAFETY: this guard holds the lock.
            unsafe { &*self.lock.value.get() }
        }
    }
    impl<T> std::ops::DerefMut for Guard<'_, T> {
        fn deref_mut(&mut self) -> &mut T {
            // SAFETY: this guard holds the lock, and is borrowed exclusively.
            unsafe { &mut *self.lock.value.get() }
        }
    }
    impl<T> Drop for Guard<'_, T> {
        fn drop(&mut self) {
            drop(self.held.take());
            // (Taken out while it runs: the preempting thread isn't itself preempted.)
            if let Some(mut h) = ON_UNLOCK.with(|o| o.borrow_mut().take()) {
                h(self.lock.name);
                on_unlock(Some(h));
            }
        }
    }

    pub struct Once<T>(OnceLock<T>);
    impl<T> Once<T> {
        pub const fn new() -> Self {
            Once(OnceLock::new())
        }
        pub fn set(&self, v: T) {
            assert!(self.0.set(v).is_ok());
        }
        pub fn get(&self) -> Option<&T> {
            self.0.get()
        }
    }
}

pub mod percpu {
    pub struct PerCpu {
        pub index: u32,
    }
    static CORE0: PerCpu = PerCpu { index: 0 };
    pub fn try_this() -> Option<&'static PerCpu> {
        Some(&CORE0)
    }
}

pub mod time {
    use std::sync::atomic::{AtomicU64, Ordering};
    pub static NOW: AtomicU64 = AtomicU64::new(1_000_000_000);
    pub fn now_ns() -> u64 {
        NOW.load(Ordering::SeqCst)
    }
    pub fn pass(seconds: u64) {
        NOW.fetch_add(seconds * 1_000_000_000, Ordering::SeqCst);
    }
}

pub mod arch {
    pub mod random {
        pub fn cycles() -> u64 {
            // SAFETY: every x86-64 processor has it, and it only reads a counter.
            unsafe { core::arch::x86_64::_rdtsc() }
        }
        pub fn hardware_source() -> Option<&'static str> {
            None
        }
        pub fn hardware_word() -> Option<u64> {
            None
        }
    }
}

pub fn boot_seeded() -> bool {
    false
}
