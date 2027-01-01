// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Threads. Each thread's thread pointer (`FS` base on x86-64, `TPIDR_EL0` on AArch64) points
//! at a small block of `granite`'s own, holding where its message page is.

use crate::handle::Handle;
use crate::notification::Notification;
use crate::sys::{self, Result, num};
#[cfg(target_os = "prettybigrock")]
use crate::{lock::Lock, memory::Mapping};
#[cfg(target_os = "prettybigrock")]
use alloc::{boxed::Box, vec::Vec};

/// A thread capability.
#[derive(Debug)]
pub struct Thread(pub Handle);

impl Thread {
    /// Starts it.
    pub fn start(&self) -> Result<()> {
        sys::call(num::THREAD_START, [self.0.raw().into(), 0, 0, 0, 0, 0]).map(|_| ())
    }

    /// Asks it to stop.
    pub fn stop(&self) -> Result<()> {
        sys::call(num::THREAD_STOP, [self.0.raw().into(), 0, 0, 0, 0, 0]).map(|_| ())
    }

    /// Asks for `bits` on `n` when it exits.
    pub fn watch(&self, n: &Notification, bits: u64) -> Result<()> {
        sys::call(num::THREAD_WATCH, [self.0.raw().into(), n.0.raw().into(), bits, 0, 0, 0])
            .map(|_| ())
    }
}

/// Gives the processor to another thread, if one is ready.
pub fn yield_now() {
    let _ = sys::call(num::THREAD_YIELD, [0; 6]);
}

/// Ends the calling thread.
pub fn exit() -> ! {
    sys::thread_exit()
}

/// Each thread's own block, which its thread pointer points at.
#[cfg(target_os = "prettybigrock")]
#[repr(C)]
pub(crate) struct Tcb {
    this: *const Tcb,
    msg: *mut u8,
}

/// The calling thread's message page.
#[cfg(target_os = "prettybigrock")]
pub(crate) fn message_page() -> *mut u8 {
    let t: *const Tcb;
    // SAFETY: the thread pointer was set by `install` before any message is sent, to a block
    // that lives as long as the thread.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        core::arch::asm!("mov {}, fs:[0]", out(reg) t, options(nostack, readonly, preserves_flags));
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!("mrs {}, tpidr_el0", out(reg) t, options(nostack, nomem, preserves_flags));
        (*t).msg
    }
}

/// Outside PrettyBigRock (host tests) there is no message page.
#[cfg(not(target_os = "prettybigrock"))]
pub(crate) fn message_page() -> *mut u8 {
    core::ptr::null_mut()
}

/// Points the thread pointer at `tcb`, recording `msg` as the thread's message page.
///
/// # Safety
/// `tcb` must live as long as the thread.
#[cfg(target_os = "prettybigrock")]
pub(crate) unsafe fn install(tcb: *mut Tcb, msg: u64) {
    // SAFETY: as the caller promises.
    unsafe {
        (*tcb).this = tcb;
        (*tcb).msg = msg as *mut u8;
    }
    let _ = sys::call(num::THREAD_SET_POINTER, [tcb as u64, 0, 0, 0, 0, 0]);
}

#[cfg(target_os = "prettybigrock")]
pub(crate) static mut MAIN_TCB: Tcb = Tcb { this: core::ptr::null(), msg: core::ptr::null_mut() };

/// The stack a new thread gets, unless it asks for another ([`spawn_with_stack`]).
pub const STACK_SIZE: u64 = 128 * 1024;

#[cfg(target_os = "prettybigrock")]
struct Launch {
    tcb: Tcb,
    run: Option<Box<dyn FnOnce() + Send>>,
}

/// What a started thread uses until it ends: its stack and its block. The thread can't give
/// them back itself, since it runs on them to its last instruction, so another thread has to.
#[cfg(target_os = "prettybigrock")]
struct Workspace {
    /// Signalled by the kernel when the thread has left this program for good.
    done: Notification,
    /// Allocated by `spawn_with_stack` with `Box::into_raw`, and freed only by `free`.
    launch: *mut Launch,
    stack: Mapping,
}

// SAFETY: `Send` says that a value may move to another thread, which Rust doesn't assume of a
// struct with a raw pointer in it. Nothing looks at what `launch` points to until the thread it
// was made for has ended, and the closure that may still be in it is `Send` itself.
#[cfg(target_os = "prettybigrock")]
unsafe impl Send for Workspace {}

#[cfg(target_os = "prettybigrock")]
impl Workspace {
    /// Whether the thread has ended, without waiting. This takes the signal, so it says so once.
    fn ended(&self) -> bool {
        self.done.wait(crate::time::NOW).is_ok()
    }

    /// Gives the stack and the block back.
    ///
    /// # Safety
    /// The thread must have ended, or never have started.
    unsafe fn free(self) {
        // SAFETY: allocated with Box::into_raw, and the thread no longer uses it, as the caller
        // promises. (The stack is unmapped as `self` is dropped.)
        drop(unsafe { Box::from_raw(self.launch) });
    }
}

/// The workspaces of threads that nobody will join. Each [`spawn`] first gives back those whose
/// threads have ended ([`free_ended`]), so a program that goes on starting threads never holds
/// more than the running ones' and those that ended since it last started one.
#[cfg(target_os = "prettybigrock")]
static UNJOINED: Lock<Vec<Workspace>> = Lock::new(Vec::new());

/// Gives back the workspaces of the unjoined threads that have ended.
#[cfg(target_os = "prettybigrock")]
fn free_ended() {
    // The list is taken out while it is gone through, so that the lock isn't held meanwhile:
    // freeing a block can drop a closure that never ran, and that may itself drop a `JoinHandle`,
    // which needs the lock.
    let mut list = core::mem::take(&mut *UNJOINED.lock());
    let mut i = 0;
    while i < list.len() {
        if list[i].ended() {
            // SAFETY: its thread has ended.
            unsafe { list.swap_remove(i).free() };
        } else {
            i += 1;
        }
    }
    // Back it goes, with any that were added by other threads meanwhile.
    let mut shared = UNJOINED.lock();
    core::mem::swap(&mut *shared, &mut list);
    shared.append(&mut list);
}

/// A thread started with [`spawn`]. Dropping it without [`join`](JoinHandle::join) lets the
/// thread run on; its stack is given back at the first `spawn` after it has ended.
#[cfg(target_os = "prettybigrock")]
pub struct JoinHandle {
    thread: Thread,
    /// `None` once the thread has been joined.
    workspace: Option<Workspace>,
}

#[cfg(target_os = "prettybigrock")]
impl JoinHandle {
    /// Waits for the thread to exit.
    pub fn join(mut self) -> Result<()> {
        if let Some(w) = &self.workspace {
            w.done.wait(crate::time::FOREVER)?;
        }
        if let Some(w) = self.workspace.take() {
            // SAFETY: the thread has ended: the wait above said so.
            unsafe { w.free() };
        }
        Ok(())
    }

    /// The thread's capability.
    pub fn thread(&self) -> &Thread {
        &self.thread
    }
}

// `Drop` runs when a value goes out of use. Here it means that nobody can join the thread now.
#[cfg(target_os = "prettybigrock")]
impl Drop for JoinHandle {
    fn drop(&mut self) {
        if let Some(w) = self.workspace.take() {
            // The thread may still be running on its stack, so that can't go yet.
            UNJOINED.lock().push(w);
        }
    }
}

/// Starts a new thread in this process running `f`.
#[cfg(target_os = "prettybigrock")]
pub fn spawn(f: impl FnOnce() + Send + 'static) -> Result<JoinHandle> {
    spawn_with_stack(STACK_SIZE, f)
}

/// The same, with a stack of `bytes` (a multiple of 4096), for a thread whose work goes deep: a
/// *stack* is where a thread keeps the variables of every function it is in the middle of, and
/// one that runs off its end is stopped.
#[cfg(target_os = "prettybigrock")]
pub fn spawn_with_stack(bytes: u64, f: impl FnOnce() + Send + 'static) -> Result<JoinHandle> {
    free_ended();
    let stack = crate::memory::Memory::create(bytes)?.map(sys::perm::READ_WRITE)?;
    let done = Notification::create()?;
    let launch = Box::into_raw(Box::new(Launch {
        tcb: Tcb { this: core::ptr::null(), msg: core::ptr::null_mut() },
        run: Some(Box::new(f)),
    }));
    let w = Workspace { done, launch, stack };
    let a = [
        crate::process::self_handle().into(),
        pbr_thread_start as *const () as u64,
        w.stack.addr() + w.stack.len(),
        launch as u64,
        1,
        0,
    ];
    let started = sys::call(num::THREAD_CREATE, a).and_then(|(t, _)| {
        let t = Thread(Handle::from_raw(t as u32));
        t.watch(&w.done, 1)?;
        t.start()?;
        Ok(t)
    });
    match started {
        Ok(thread) => Ok(JoinHandle { thread, workspace: Some(w) }),
        Err(e) => {
            // SAFETY: the thread never started. (Its closure is dropped here, with all it owns.)
            unsafe { w.free() };
            Err(e)
        }
    }
}

#[cfg(all(target_os = "prettybigrock", target_arch = "x86_64"))]
core::arch::global_asm!(
    ".global pbr_thread_start",
    "pbr_thread_start:",
    "and rsp, -16",
    "call {main}",
    "ud2",
    main = sym thread_main,
);

#[cfg(all(target_os = "prettybigrock", target_arch = "aarch64"))]
core::arch::global_asm!(
    ".global pbr_thread_start",
    "pbr_thread_start:",
    "mov x9, sp",
    "and x9, x9, #~15",
    "mov sp, x9",
    "bl {main}",
    "brk #1",
    main = sym thread_main,
);

#[cfg(target_os = "prettybigrock")]
unsafe extern "C" {
    fn pbr_thread_start();
}

#[cfg(target_os = "prettybigrock")]
extern "C" fn thread_main(launch: u64, _sys: u64, msg: u64) -> ! {
    let l = launch as *mut Launch;
    // SAFETY: `spawn` made this block for this thread, and frees it only after it exits.
    unsafe {
        install(&raw mut (*l).tcb, msg);
        if let Some(f) = (*l).run.take() {
            f();
        }
    }
    exit()
}
