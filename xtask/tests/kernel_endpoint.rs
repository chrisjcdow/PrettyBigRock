// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The kernel's endpoints and notifications (`kernel/src/obj/endpoint.rs` and `notification.rs`, the
//! files themselves) on the host, over stand-ins for the scheduler (real threads), locks and
//! capability tables: that a service is never left asleep with something to do, whatever happens
//! while a call is being copied to it, and that rings, notices and calls each get their turn
//! (note 0008, Changes, 25 December 2026).

#![allow(dead_code, unused, missing_docs, clippy::all, clippy::undocumented_unsafe_blocks)]

extern crate alloc;
extern crate self as pbr_captree;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NodeId(pub u64);

/// The census's counters (`kernel/src/census.rs`), which count nothing here.
pub mod census {
    pub enum Kind {
        Endpoint,
        Notification,
        Reply,
    }
    pub struct Counted;
    impl Counted {
        pub fn new(_: Kind) -> Counted {
            Counted
        }
    }
}
pub mod sync {
    use std::sync::{Mutex, MutexGuard};
    pub enum Level {
        ReplyCaller,
        EndpointInner,
        EndpointCharge,
        NotificationWaiters,
        NotificationBound,
        Space,
    }
    pub struct SpinLock<T>(Mutex<T>);
    impl<T> SpinLock<T> {
        pub fn new(_: Level, _: &'static str, t: T) -> Self {
            SpinLock(Mutex::new(t))
        }
        pub fn lock(&self) -> MutexGuard<'_, T> {
            self.0.lock().unwrap()
        }
        pub fn get_mut(&mut self) -> &mut T {
            self.0.get_mut().unwrap()
        }
        pub fn lock_pair<'a>(a: &'a Self, b: &'a Self) -> (MutexGuard<'a, T>, MutexGuard<'a, T>) {
            (a.lock(), b.lock())
        }
    }
}
pub mod mem {
    pub mod space {
        use crate::obj::Error;
        pub mod perm {
            pub const READ: u32 = 1;
            pub const WRITE: u32 = 2;
        }
        pub struct Space;
        impl Space {
            pub fn check(&self, _: u64, _: u64, _: u32) -> Result<(), Error> {
                Ok(())
            }
            pub fn copy_between(_: &Space, _: u64, _: &Space, _: u64, _: u64) -> Result<(), Error> {
                Ok(())
            }
        }
    }
}
pub mod sched {
    use crate::obj::{Error, endpoint::Phase, process::Process};
    use crate::sync::{Level, SpinLock};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Woken {
        Ready,
        Stopped,
        TimedOut,
    }
    pub struct Msg {
        pub page: Mutex<Vec<u8>>,
        pub hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }
    impl Msg {
        pub fn read(&self, at: usize, out: &mut [u8]) -> Result<(), Error> {
            let h = self.hook.lock().unwrap().take();
            if let Some(h) = h {
                h()
            }
            out.copy_from_slice(&self.page.lock().unwrap()[at..at + out.len()]);
            Ok(())
        }
        pub fn write(&self, at: usize, d: &[u8]) -> Result<(), Error> {
            self.page.lock().unwrap()[at..at + d.len()].copy_from_slice(d);
            Ok(())
        }
    }
    pub struct User {
        pub ipc: SpinLock<Phase>,
        pub msg: Msg,
        pub process: Arc<Process>,
    }
    pub struct Thread {
        pub user: Option<User>,
        pub priority: u8,
        token: Mutex<bool>,
        cv: Condvar,
    }
    impl Thread {
        pub fn new() -> Arc<Thread> {
            Arc::new(Thread {
                user: Some(User {
                    ipc: SpinLock::new(Level::Space, "", Phase::Idle),
                    msg: Msg { page: Mutex::new(vec![0; 4096]), hook: Mutex::new(None) },
                    process: Arc::new(Process {
                        table: SpinLock::new(Level::Space, "", Default::default()),
                        space: SpinLock::new(Level::Space, "", crate::mem::space::Space),
                        budget: crate::obj::budget::Budget,
                    }),
                }),
                priority: 1,
                token: Mutex::new(false),
                cv: Condvar::new(),
            })
        }
    }
    thread_local!(static ME: std::cell::RefCell<Option<Arc<Thread>>> = const { std::cell::RefCell::new(None) });
    pub fn current() -> Arc<Thread> {
        ME.with(|m| m.borrow().clone().unwrap())
    }
    pub fn be(t: &Arc<Thread>) {
        ME.with(|m| *m.borrow_mut() = Some(t.clone()))
    }
    pub fn wake(t: &Arc<Thread>) {
        *t.token.lock().unwrap() = true;
        t.cv.notify_all();
    }
    pub fn yield_now() {
        std::thread::yield_now()
    }
    pub fn start() -> Instant {
        static S: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *S.get_or_init(Instant::now)
    }
    pub fn now() -> u64 {
        start().elapsed().as_nanos() as u64
    }
    /// As the kernel's: `ready` is looked at once when the wait starts and after each wake.
    pub fn wait_event(deadline: u64, mut ready: impl FnMut() -> bool) -> Woken {
        let me = current();
        loop {
            *me.token.lock().unwrap() = false;
            if ready() {
                return Woken::Ready;
            }
            if deadline != u64::MAX && now() >= deadline {
                return Woken::TimedOut;
            }
            let mut g = me.token.lock().unwrap();
            while !*g {
                if deadline == u64::MAX {
                    g = me.cv.wait(g).unwrap();
                    continue;
                }
                let n = now();
                if n >= deadline {
                    break;
                }
                g = me.cv.wait_timeout(g, Duration::from_nanos(deadline - n)).unwrap().0;
            }
        }
    }
}
#[path = "."]
pub mod obj {
    use std::sync::Arc;
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Error {
        InvalidArgument,
        NoRight,
        PeerGone,
        Revoked,
        TimedOut,
        TooBig,
        BadState,
        AlreadyExists,
        BadHandle,
        NoMemory,
    }
    #[derive(Clone)]
    pub enum Object {
        Endpoint(Arc<endpoint::Endpoint>),
        Reply(Arc<endpoint::Reply>),
    }
    pub fn require(r: u32, n: u32) -> Result<(), Error> {
        if r & n == n { Ok(()) } else { Err(Error::NoRight) }
    }
    pub mod charge {
        pub const NOTIFICATION: u64 = 1;
    }
    pub mod rights {
        pub const DUPLICATE: u32 = 1;
        pub const TRANSFER: u32 = 2;
        pub const SEND: u32 = 1 << 8;
        pub const RECEIVE: u32 = 1 << 9;
    }
    pub mod budget {
        pub struct Charge;
        pub struct Budget;
        impl Budget {
            pub fn charge(&self, _: u64) -> Result<Charge, super::Error> {
                Ok(Charge)
            }
        }
    }
    pub mod process {
        use crate::sync::SpinLock;
        pub struct Process {
            pub table: SpinLock<super::table::Table>,
            pub space: SpinLock<crate::mem::space::Space>,
            pub budget: super::budget::Budget,
        }
    }
    pub mod table {
        use super::*;
        use crate::NodeId;
        #[derive(Clone)]
        pub struct Entry {
            pub object: Object,
            pub rights: u32,
            pub badge: u64,
            pub watch: Option<Arc<endpoint::Watch>>,
            pub node: NodeId,
        }
        #[derive(Default)]
        pub struct Table(pub Vec<Entry>);
        impl Table {
            pub fn reserve(&mut self, _: usize) -> Result<(), Error> {
                Ok(())
            }
        }
    }
    pub mod caps {
        use super::*;
        use super::{process::Process, table::Entry};
        use crate::NodeId;
        pub struct CapTree;
        static TREE: std::sync::Mutex<CapTree> = std::sync::Mutex::new(CapTree);
        pub fn lock() -> std::sync::MutexGuard<'static, CapTree> {
            TREE.lock().unwrap()
        }
        pub fn lookup(p: &Process, h: u32) -> Result<Entry, Error> {
            p.table.lock().0.get(h as usize).cloned().ok_or(Error::BadHandle)
        }
        pub fn insert(
            t: &mut CapTree,
            p: &Arc<Process>,
            o: Object,
            r: u32,
            b: u64,
            n: Option<NodeId>,
        ) -> Result<u32, Error> {
            insert_entry(t, p, o, r, b, None, n)
        }
        pub fn insert_entry(
            _: &mut CapTree,
            p: &Arc<Process>,
            object: Object,
            rights: u32,
            badge: u64,
            watch: Option<Arc<endpoint::Watch>>,
            _: Option<NodeId>,
        ) -> Result<u32, Error> {
            let mut t = p.table.lock();
            t.0.push(Entry { object, rights, badge, watch, node: NodeId(0) });
            Ok(t.0.len() as u32 - 1)
        }
        pub fn give(
            _: &mut CapTree,
            _: &Arc<Process>,
            _: u32,
            _: &Arc<Process>,
            _: u32,
            _: bool,
        ) -> Result<(u32, u32), Error> {
            Err(Error::BadHandle)
        }
    }
    #[path = "../../kernel/src/obj/endpoint.rs"]
    pub mod endpoint;
    #[path = "../../kernel/src/obj/notification.rs"]
    pub mod notification;
}

mod endpoint_tests {
    use super::*;
    use obj::{Error, endpoint::*, notification::Notification, rights};
    use sched::Thread;
    use std::sync::{Arc, Weak, mpsc};
    use std::time::Duration;

    fn through() -> CallerCap {
        CallerCap { process: Weak::new(), handle: 0, node: NodeId(0) }
    }
    /// Says in `t`'s page that `len` bytes are attached (its receive room is 0).
    fn attach(t: &Thread, len: u32) {
        t.user.as_ref().unwrap().msg.page.lock().unwrap()[56..60]
            .copy_from_slice(&len.to_le_bytes());
    }
    fn endpoint() -> (Arc<Endpoint>, Arc<Notification>) {
        let ep = Endpoint::new(None);
        ep.cap_added(rights::RECEIVE);
        let n = Notification::new(None);
        ep.bind(n.clone()).unwrap();
        (ep, n)
    }
    /// A service's thread, receiving; answers what its receives bring.
    fn service(
        ep: &Arc<Endpoint>,
        deadline: u64,
    ) -> (Arc<Thread>, mpsc::Receiver<Result<Received, Error>>) {
        let (tx, rx) = mpsc::channel();
        let t = Thread::new();
        let (ep, me) = (ep.clone(), t.clone());
        std::thread::spawn(move || {
            sched::be(&me);
            loop {
                let r = ep.receive(&me, deadline, || true);
                if tx.send(r).is_err() || r.is_err() {
                    return;
                }
            }
        });
        std::thread::sleep(Duration::from_millis(50)); // until it waits
        (t, rx)
    }
    /// A call whose attached buffer the receiver has no room for, with `meanwhile` happening just as
    /// it is being copied (on another core, or in an interrupt).
    fn refused_call(
        ep: &Arc<Endpoint>,
        service: &Arc<Thread>,
        meanwhile: impl FnOnce() + Send + 'static,
    ) {
        let me = Thread::new();
        attach(&me, 100);
        sched::be(&me);
        *service.user.as_ref().unwrap().msg.hook.lock().unwrap() = Some(Box::new(meanwhile));
        assert_eq!(ep.call(&me, 7, u64::MAX, through(), || true), Err(Error::TooBig));
    }

    #[test]
    fn control_a_signal_alone_is_heard() {
        let (ep, n) = endpoint();
        let (_t, rx) = service(&ep, u64::MAX);
        n.signal(4);
        assert!(matches!(rx.recv_timeout(Duration::from_secs(2)), Ok(Ok(Received::Bits(4)))));
    }

    #[test]
    fn a_signal_during_a_refused_call_is_heard() {
        let (ep, n) = endpoint();
        let (t, rx) = service(&ep, u64::MAX);
        refused_call(&ep, &t, move || n.signal(4));
        let got = rx.recv_timeout(Duration::from_secs(2));
        assert!(
            matches!(got, Ok(Ok(Received::Bits(4)))),
            "the service sleeps with a bit set: {got:?}"
        );
    }

    #[test]
    fn a_call_during_a_refused_call_is_received() {
        let (ep, _n) = endpoint();
        let (t, rx) = service(&ep, u64::MAX);
        let ep2 = ep.clone();
        refused_call(&ep, &t, move || {
            std::thread::spawn(move || {
                let me = Thread::new();
                sched::be(&me);
                let _ = ep2.call(&me, 9, u64::MAX, through(), || true);
            });
            std::thread::sleep(Duration::from_millis(100));
        });
        let got = rx.recv_timeout(Duration::from_secs(2));
        assert!(
            matches!(got, Ok(Ok(Received::Message(_)))),
            "the service sleeps with a caller queued: {got:?}"
        );
    }

    #[test]
    fn a_deadline_passing_during_a_refused_call_is_kept() {
        let (ep, _n) = endpoint();
        let (t, rx) = service(&ep, sched::now() + 200_000_000);
        refused_call(&ep, &t, || std::thread::sleep(Duration::from_millis(400)));
        let got = rx.recv_timeout(Duration::from_secs(2));
        assert!(matches!(got, Ok(Err(Error::TimedOut))), "the service's timer is lost: {got:?}");
    }

    /// Bits, notices and calls all supplied without end: each gets its share.
    #[test]
    fn all_three_take_turns() {
        let (ep, n) = endpoint();
        let me = Thread::new();
        for b in 0..60 {
            let w = Watch::new(&ep, b, obj::budget::Charge);
            w.cap_added();
            w.cap_removed();
        }
        for _ in 0..60 {
            let ep = ep.clone();
            std::thread::spawn(move || {
                let me = Thread::new();
                sched::be(&me);
                let _ = ep.call(&me, 1, u64::MAX, through(), || true);
            });
        }
        std::thread::sleep(Duration::from_millis(200));
        sched::be(&me);
        let mut c = [0; 3];
        for _ in 0..90 {
            n.signal(1);
            match ep.receive(&me, 0, || true).unwrap() {
                Received::Bits(_) => c[0] += 1,
                Received::Gone(_) => c[1] += 1,
                Received::Message(_) => c[2] += 1,
            }
        }
        assert_eq!(c, [30, 30, 30]);
    }
    #[test]
    fn hammered_by_many_nothing_is_lost() {
        let (ep, n) = endpoint();
        let calls = Arc::new(std::sync::atomic::AtomicU64::new(0));
        for _ in 0..3 {
            let (ep, calls) = (ep.clone(), calls.clone());
            std::thread::spawn(move || {
                let me = Thread::new();
                sched::be(&me);
                loop {
                    match ep.receive(&me, u64::MAX, || true) {
                        Ok(Received::Message(_)) => {
                            let e = me.user.as_ref().unwrap().process.table.lock().0.pop().unwrap();
                            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            drop(e);
                        }
                        _ => {}
                    }
                }
            });
        }
        let hs: Vec<_> = (0..6)
            .map(|_| {
                let (ep, n) = (ep.clone(), n.clone());
                std::thread::spawn(move || {
                    let me = Thread::new();
                    sched::be(&me);
                    for _ in 0..3000 {
                        let _ = ep.call(&me, 1, u64::MAX, through(), || true);
                        n.signal(1);
                    }
                })
            })
            .collect();
        let end = std::time::Instant::now() + Duration::from_secs(30);
        while !hs.iter().all(|h| h.is_finished()) {
            assert!(std::time::Instant::now() < end, "stuck after {calls:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 18000);
    }
}

#[path = "kernel_endpoint/many_receivers.rs"]
mod many_receivers;
