// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Several receivers, calls that can't be copied among those that can, and
//! receivers whose capability goes while a call is being copied to them.

use super::*;
use obj::{Error, endpoint::*, notification::Notification, rights};
use sched::Thread;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Weak, mpsc};
use std::time::{Duration, Instant};

fn through() -> CallerCap {
    CallerCap { process: Weak::new(), handle: 0, node: NodeId(0) }
}
fn attach(t: &Thread, len: u32) {
    t.user.as_ref().unwrap().msg.page.lock().unwrap()[56..60].copy_from_slice(&len.to_le_bytes());
}

/// While one receiver is being copied a call it can't take, others come and go: every good call is
/// answered, every bad one refused, and every bit heard by someone.
#[test]
fn refused_calls_among_good_ones_with_many_receivers() {
    let ep = Endpoint::new(None);
    ep.cap_added(rights::RECEIVE);
    let n = Notification::new(None);
    ep.bind(n.clone()).unwrap();
    let (calls, bits) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    for k in 0..4u64 {
        let (ep, calls, bits) = (ep.clone(), calls.clone(), bits.clone());
        std::thread::spawn(move || {
            let me = Thread::new();
            sched::be(&me);
            loop {
                let dl = if k % 2 == 0 { u64::MAX } else { sched::now() + 200_000 };
                match ep.receive(&me, dl, || true) {
                    Ok(Received::Message(_)) => {
                        let e = me.user.as_ref().unwrap().process.table.lock().0.pop().unwrap();
                        calls.fetch_add(1, SeqCst);
                        drop(e);
                    }
                    Ok(Received::Bits(b)) => _ = bits.fetch_or(b, SeqCst),
                    _ => {}
                }
            }
        });
    }
    let hs: Vec<_> = (0..6u64)
        .map(|k| {
            let (ep, n) = (ep.clone(), n.clone());
            std::thread::spawn(move || {
                let me = Thread::new();
                sched::be(&me);
                for i in 0..6000u64 {
                    let bad = (i + k) % 3 == 0;
                    attach(&me, if bad { 100 } else { 0 });
                    let r = ep.call(&me, 1, u64::MAX, through(), || true);
                    assert_eq!(r, Err(if bad { Error::TooBig } else { Error::PeerGone }));
                    n.signal(1 << (i % 60));
                }
            })
        })
        .collect();
    let end = Instant::now() + Duration::from_secs(40);
    while !hs.iter().all(|h| h.is_finished()) {
        assert!(Instant::now() < end, "stuck after {calls:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    hs.into_iter().for_each(|h| h.join().unwrap());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!((calls.load(SeqCst), bits.load(SeqCst)), (24000, (1 << 60) - 1));
}

/// The receiver's capability goes while a call that will be refused is being copied to it.
#[test]
fn a_receiver_revoked_during_a_refused_call_hears_of_it() {
    let ep = Endpoint::new(None);
    ep.cap_added(rights::RECEIVE);
    ep.cap_added(rights::RECEIVE);
    let held = Arc::new(AtomicBool::new(true));
    let (tx, rx) = mpsc::channel();
    let t = Thread::new();
    let (ep2, me, held2) = (ep.clone(), t.clone(), held.clone());
    std::thread::spawn(move || {
        sched::be(&me);
        tx.send(ep2.receive(&me, u64::MAX, || held2.load(SeqCst))).unwrap();
    });
    std::thread::sleep(Duration::from_millis(50));
    let me = Thread::new();
    attach(&me, 100);
    sched::be(&me);
    let ep2 = ep.clone();
    *t.user.as_ref().unwrap().msg.hook.lock().unwrap() = Some(Box::new(move || {
        held.store(false, SeqCst);
        ep2.cap_removed(rights::RECEIVE);
    }));
    assert_eq!(ep.call(&me, 7, u64::MAX, through(), || true), Err(Error::TooBig));
    let got = rx.recv_timeout(Duration::from_secs(2));
    assert!(matches!(got, Ok(Err(Error::Revoked))), "{got:?}");
}
