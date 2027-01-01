// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The program self-test (docs/design/0009-programs-and-granite.md, section 9): M3's "done
//! when", checked from inside running programs. Two programs exchange messages and
//! capabilities, a program can't reach anything it wasn't given, and revocation works.

use crate::supervisor::{Kind, Supervisor};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use granite::endpoint::Endpoint;
use granite::machine::{Machine, Power};
use granite::memory::Memory;
use granite::message::Outgoing;
use granite::notification::Notification;
use granite::process::{self, Grant, Spawn, Spawned, State};
use granite::sys::{Error, perm, rights};
use granite::time;
use pbr_archive::Archive;
use pbr_test_protocol::{op, role};

pub(crate) const MIB: u64 = 1024 * 1024;
pub(crate) const MEMORY_FAULT: u64 = 1;
const INSTRUCTION_FAULT: u64 = 2;
/// Rights a client's endpoint capability gets.
const CLIENT: u32 = rights::SEND | rights::TRANSFER | rights::DUPLICATE;

pub(crate) type Outcome = Result<(), String>;

pub(crate) struct Files<'a> {
    pub echo: &'a [u8],
    pub probe: &'a [u8],
}

/// Runs every test; returns the process's exit status (0 if all passed).
pub fn run(archive: &Archive<'static>, archive_mem: u32, start: &mut granite::Start) -> i32 {
    let (Some(echo), Some(probe)) = (archive.find("echo"), archive.find("probe")) else {
        granite::println!("Program self-test FAILED: the test programs aren't in the archive");
        return 1;
    };
    let f = Files { echo: echo.data, probe: probe.data };
    match all(archive, archive_mem, &f, start) {
        Ok(summary) => {
            granite::println!("Program self-test passed: {summary}");
            // The last test is the one nothing can follow: restarting the machine through
            // the machine capability (docs/design/0019-kernel-1.3.md, section 5). Everything
            // on the disks was saved when the storage service was stopped. The test runner
            // has told QEMU to stop instead of restarting, and checks that it stopped for
            // that reason; coming back from `power` at all means the restart didn't happen.
            let Some(h) = start.take(granite::process::role::POWER) else {
                granite::println!("Program self-test FAILED: restarting: no machine capability");
                return 1;
            };
            let e = Machine(h).power(Power::Restart);
            granite::println!("Program self-test FAILED: restarting: {e}");
            1
        }
        Err(e) => {
            granite::println!("Program self-test FAILED: {e}");
            1
        }
    }
}

fn all(
    archive: &Archive<'static>,
    archive_mem: u32,
    f: &Files<'_>,
    start: &mut granite::Start,
) -> Result<String, String> {
    let echo_ep = Endpoint::create().map_err(|e| format!("creating an endpoint: {e}"))?;
    let echo = spawn(
        f.echo,
        "echo",
        "threads=4",
        &[(role::ENDPOINT, echo_ep.0.raw(), rights::RECEIVE, false)],
        16 * MIB,
    )?;
    let mut done: Vec<&str> = Vec::new();

    step("messages and capabilities", messages(f, &echo_ep))?;
    done.push("messages and capabilities");
    step("an interface", interface(f, &echo_ep))?;
    done.push("an interface's generated code");
    step("isolation", isolation(f, &echo_ep))?;
    done.push("isolation");
    let faults = faults(f);
    step("faults", faults.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("4 kinds of fault");
    step("revoking an endpoint", revoke_endpoint(f, &echo_ep))?;
    step("revoking memory", revoke_memory(f))?;
    done.push("revocation of endpoints and memory");
    step("the last sender signal", last_sender(f))?;
    done.push("the last sender signal");
    step("a crashing service", crashing_service(f))?;
    done.push("a crashing service");
    step("budgets", budgets(f))?;
    done.push("budgets");
    step("threads nobody joins", crate::threadtest::run())?;
    done.push("threads nobody joins");
    step("kernel interface 1.2", crate::kernel12::run(f, &echo_ep))?;
    done.push("watched badges, derived replies, tied processes and the wall clock");
    step(
        "kernel interface 1.3",
        crate::kernel13::run(f, &echo_ep, start.peek(granite::process::role::POWER)),
    )?;
    done.push("receiver watches and the machine capability");
    step("kernel interface 1.6", crate::kernel16::run(start.peek(granite::process::role::POWER)))?;
    step("kernel interface 1.7", crate::kernel17::run(start.peek(granite::process::role::POWER)))?;
    step("kernel interface 1.8", crate::kernel18::run())?;
    done.push("random numbers");
    call_cost();
    let files = crate::filestest::run(archive);
    if let Ok(summary) = &files {
        granite::println!("Files self-test passed: {summary}");
    }
    step("files", files.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("files and file trees");
    // The supervisor starts the services from here on. It copies the device capabilities
    // first, for every device manager it starts; the device tests then take the root program's
    // own.
    let sup = Supervisor::new(*archive, archive_mem, start, true)?;
    let (caps, args) = crate::acpicaps::caps(start);
    sup.set_acpi(caps, args);
    sup.start(Kind::Acpi, "")?;
    let acpi = crate::acpitest::run(&sup);
    if let Ok(summary) = &acpi {
        granite::println!("ACPI self-test passed: {summary}");
    }
    step("the ACPI service", acpi.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("the ACPI service");
    sup.start(Kind::Devmgr, "")?;
    let devmgr = crate::blocktest::connect(&sup)?;
    let copies = crate::drivertest::copy_inputs(start)?;
    let devices = crate::devtest::run(f, start);
    step("device access", devices.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("device access");
    let block = crate::blocktest::run(&devmgr);
    step("block device", block.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("a block device (2048 sectors, reads, writes and refusals)");
    let other = crate::drivertest::run(&devmgr, &copies);
    if let Ok(summary) = &other {
        granite::println!("Device self-test passed: {summary}");
    }
    step("other drivers", other.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("the other drivers");
    let crash = crate::crashtest::run(&devmgr);
    if let Ok(summary) = &crash {
        granite::println!("Crash test: {summary}");
    }
    step("crash and restart", crash.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("a driver crashed and restarted");
    let usb = crate::usbtest::run(&devmgr);
    if let Ok(summary) = &usb {
        granite::println!("USB self-test passed: {summary}");
    }
    step("USB", usb.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("USB devices coming and going");
    let network = crate::nettest::run(&devmgr);
    if let Ok(summary) = &network {
        granite::println!("Network card self-test passed: {summary}");
    }
    step("network card", network.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("a network card");
    // The network service takes the card over now that its own test has finished with it.
    sup.start(Kind::Network, &crate::netservicetest::nts_args())?;
    let card = network.as_ref().is_ok_and(|s| s != "no network card");
    let service = crate::netservicetest::run(&sup, card);
    if let Ok(summary) = &service {
        granite::println!("Network service self-test passed: {summary}");
    }
    step("the network service", service.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("the network service");
    // Its budget is needed for the sessions the sandbox test starts.
    sup.retire(Kind::Network).map_err(|e| format!("stopping the network service: {e}"))?;
    sup.start(Kind::Storage, "")?;
    let storage = crate::storagetest::connect(&sup)?;
    let st = crate::storagetest::run(&storage, &devmgr);
    if let Ok(summary) = &st {
        granite::println!("Storage self-test passed: {summary}");
    }
    step("storage", st.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("storage (partitions, volumes, the block cache, RockFS servers)");
    let fat = crate::fattest::run(&storage.admin);
    if let Ok(summary) = &fat {
        granite::println!("FAT32 self-test passed: {summary}");
    }
    step("FAT32", fat.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("FAT32");
    let sandboxes = crate::sandboxtest::run(&sup, &storage);
    if let Ok(summary) = &sandboxes {
        granite::println!("Sandbox self-test passed: {summary}");
    }
    step("users and sandboxes", sandboxes.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("users and sandboxed apps");
    // The supervision test crashes these services. Capabilities to an instance that has ended
    // (its process, or anything it made) keep its whole budget taken from the root program's
    // (note 0006, section 9), so the old ones are let go of first, and new ones made after.
    drop(storage);
    drop(devmgr);
    let supervision = crate::supervisetest::run(&sup);
    if let Ok(summary) = &supervision {
        granite::println!("Supervision self-test passed: {summary}");
    }
    step("supervision", supervision.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("services crashed and restarted");
    // The input service is started here and stays for the shell test, whose console takes
    // the seat from this test.
    let seat = crate::seattest::run(&sup);
    if let Ok(summary) = &seat {
        granite::println!("Input self-test passed: {summary}");
    }
    step("the input service", seat.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("the input service");
    // The shell's last command shuts the storage service down; the test starts it again after.
    // The network service is running for it, so that the shell's session gives it its grant
    // of the network and the network commands typed there go through it; it is let go of
    // afterwards, as before, for the memory.
    sup.start(Kind::Network, &crate::netservicetest::nts_args())?;
    let shell = crate::shelltest::run(&sup);
    sup.retire(Kind::Network).map_err(|e| format!("stopping the network service: {e}"))?;
    if let Ok(summary) = &shell {
        granite::println!("Shell self-test passed: {summary}");
    }
    step("the shell", shell.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("the console and the shell");
    // The services were restarted: connect to the new ones.
    let storage = crate::storagetest::connect(&sup)?;
    let classic = crate::classictest::run(&storage.admin);
    if let Ok(summary) = &classic {
        granite::println!("The disk 1.3 made: {summary}");
    }
    step("the disk 1.3 made", classic.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("a data disk made by 1.3");
    let calls = load(f, &echo_ep);
    step("load", calls.as_ref().map(|_| ()).map_err(Clone::clone))?;
    done.push("calls on 4 threads to a service with 4 threads");

    drop(storage);
    sup.retire(Kind::Input).map_err(|e| format!("stopping the input service: {e}"))?;
    sup.retire(Kind::Storage).map_err(|e| format!("stopping storage: {e}"))?;
    sup.retire(Kind::Devmgr).map_err(|e| format!("stopping devmgr: {e}"))?;
    echo.process.stop(0).map_err(|e| format!("stopping echo: {e}"))?;
    match wait(&echo, 30)? {
        State::Stopped(0) => {}
        other => return Err(format!("echo ended {other:?} instead of being stopped")),
    }
    Ok(format!("{} ({} calls)", done.join(", "), calls.unwrap_or(0)))
}

fn step(name: &str, r: Outcome) -> Outcome {
    r.map_err(|e| format!("{name}: {e}"))
}

/// What a system call costs (note 0027, section 9): 100,000 of the cheapest, `handle_info` on a
/// handle that doesn't exist, timed. With KPTI each one switches page tables twice, so this is
/// how we decide whether PCID is worth having. It's reported, not checked.
fn call_cost() {
    const CALLS: u64 = 100_000;
    let bad = granite::Handle::from_raw(0x00FF_FFFF);
    let start = granite::time::now();
    for _ in 0..CALLS {
        let _ = bad.info();
    }
    let ns = granite::time::now().saturating_sub(start);
    granite::println!(
        "System calls: {CALLS} in {} ms, {} ns each (see the kernel's Meltdown and MDS lines)",
        ns / 1_000_000,
        ns / CALLS
    );
}

pub(crate) fn spawn(
    file: &[u8],
    name: &str,
    args: &str,
    caps: &[Grant],
    budget: u64,
) -> Result<Spawned, String> {
    process::spawn(&Spawn {
        name,
        program: file,
        budget,
        priority: 1,
        caps,
        log: true,
        args,
        tied: false,
        file_tree: &[],
    })
    .map_err(|e| format!("starting {name} ({args}): {e}"))
}

/// Waits up to `secs` seconds for a process to end.
pub(crate) fn wait(s: &Spawned, secs: u64) -> Result<State, String> {
    let n = Notification::create().map_err(|e| format!("{e}"))?;
    s.process.watch(&n, 1).map_err(|e| format!("{e}"))?;
    match n.wait(time::after_ms(secs * 1000)) {
        Ok(_) => s.process.info().map(|i| i.state).map_err(|e| format!("{e}")),
        Err(Error::TimedOut) => {
            let _ = s.process.stop(999);
            Err(format!("still running after {secs} seconds"))
        }
        Err(e) => Err(format!("{e}")),
    }
}

/// Runs a probe and expects it to exit with status 0.
fn probe(f: &Files<'_>, args: &str, caps: &[Grant]) -> Outcome {
    let s = spawn(f.probe, "probe", args, caps, 8 * MIB)?;
    match wait(&s, 60)? {
        State::Exited(0) => Ok(()),
        State::Exited(n) => Err(format!("probe {args}: check {n} failed")),
        other => Err(format!("probe {args} ended {other:?}")),
    }
}

fn mint(ep: &Endpoint, badge: u64) -> Result<Endpoint, String> {
    ep.mint(badge, CLIENT | rights::REVOKE).map_err(|e| format!("minting: {e}"))
}

fn messages(f: &Files<'_>, ep: &Endpoint) -> Outcome {
    let (a, b) = (mint(ep, 11)?, mint(ep, 22)?);
    probe(
        f,
        "messages 11 22",
        &[
            (role::ENDPOINT, a.0.into_raw(), CLIENT, true),
            (role::ENDPOINT2, b.0.into_raw(), CLIENT, true),
        ],
    )
}

/// The probe calls echo through the code generated from `interfaces/pbr.test.echo.pbi`.
fn interface(f: &Files<'_>, ep: &Endpoint) -> Outcome {
    let a = mint(ep, 33)?;
    probe(f, "interface", &[(role::ENDPOINT, a.0.into_raw(), CLIENT, true)])
}

fn isolation(f: &Files<'_>, ep: &Endpoint) -> Outcome {
    let m = Memory::create(4096).map_err(|e| format!("{e}"))?;
    let no_send =
        ep.0.duplicate(rights::TRANSFER | rights::DUPLICATE).map_err(|e| format!("{e}"))?;
    probe(
        f,
        "isolation",
        &[
            (
                role::MEMORY_NO_MAP,
                m.0.raw(),
                rights::READ | rights::DUPLICATE | rights::TRANSFER,
                false,
            ),
            (role::NO_SEND, no_send.into_raw(), rights::TRANSFER | rights::DUPLICATE, true),
        ],
    )
}

fn faults(f: &Files<'_>) -> Outcome {
    for (mode, kind) in [
        ("fault-readonly", MEMORY_FAULT),
        ("fault-kernel", MEMORY_FAULT),
        ("fault-null", MEMORY_FAULT),
        ("fault-instruction", INSTRUCTION_FAULT),
    ] {
        let s = spawn(f.probe, "probe", mode, &[], 8 * MIB)?;
        match wait(&s, 60)? {
            State::Faulted(fault) if fault.kind == kind => {}
            other => {
                return Err(format!(
                    "probe {mode} ended {other:?}, not with a fault of kind {kind}"
                ));
            }
        }
    }
    Ok(())
}

fn revoke_endpoint(f: &Files<'_>, ep: &Endpoint) -> Outcome {
    let r = mint(ep, 44)?;
    let ready = Notification::create().map_err(|e| format!("{e}"))?;
    let s = spawn(
        f.probe,
        "probe",
        "revoke-endpoint",
        &[
            (role::ENDPOINT, r.0.raw(), CLIENT, false),
            (role::READY, ready.0.raw(), rights::SIGNAL, false),
        ],
        8 * MIB,
    )?;
    ready.wait(time::after_ms(30_000)).map_err(|e| format!("the probe never got going: {e}"))?;
    r.0.revoke().map_err(|e| format!("revoking: {e}"))?;
    match wait(&s, 60)? {
        State::Exited(0) => {}
        other => return Err(format!("the probe ended {other:?}")),
    }
    // The root program's own capability still works.
    let reply = r.call(&Outgoing::new(op::BADGE, &[]), &mut [], 0, time::after_ms(10_000));
    match reply {
        Ok(m) if m.data() == 44u64.to_le_bytes() => Ok(()),
        Ok(_) => Err("the kept capability has the wrong badge".into()),
        Err(e) => Err(format!("the kept capability stopped working: {e}")),
    }
}

fn revoke_memory(f: &Files<'_>) -> Outcome {
    let m = Memory::create(4096).map_err(|e| format!("{e}"))?;
    let ready = Notification::create().map_err(|e| format!("{e}"))?;
    let s = spawn(
        f.probe,
        "probe",
        "revoke-memory",
        &[
            (role::MEMORY, m.0.raw(), rights::READ | rights::WRITE | rights::MAP, false),
            (role::READY, ready.0.raw(), rights::SIGNAL, false),
        ],
        8 * MIB,
    )?;
    ready.wait(time::after_ms(30_000)).map_err(|e| format!("the probe never got going: {e}"))?;
    m.0.revoke().map_err(|e| format!("revoking: {e}"))?;
    match wait(&s, 60)? {
        State::Faulted(fault) if fault.kind == MEMORY_FAULT => {}
        other => return Err(format!("the probe ended {other:?}, not with a memory fault")),
    }
    // The memory, and what the probe wrote, are still there for the root program.
    let page = m.map(perm::READ).map_err(|e| format!("mapping it again: {e}"))?;
    for i in 0..4096u64 {
        // SAFETY: inside the mapping just made.
        let b = unsafe { core::ptr::read_volatile(page.as_ptr().add(i as usize)) };
        if b != (i * 13) as u8 {
            return Err(format!("byte {i} is {b}, not {}", (i * 13) as u8));
        }
    }
    Ok(())
}

fn last_sender(f: &Files<'_>) -> Outcome {
    let l = Endpoint::create().map_err(|e| format!("{e}"))?;
    let gone = Notification::create().map_err(|e| format!("{e}"))?;
    l.watch(&gone, 1).map_err(|e| format!("watching: {e}"))?;
    let s = mint(&l, 55)?;
    let _receiving = l.0.duplicate(rights::RECEIVE).map_err(|e| format!("{e}"))?;
    drop(l); // now the only sender is `s`
    if gone.wait(time::NOW) != Err(Error::TimedOut) {
        return Err("the signal came while a sender was left".into());
    }
    let ready = Notification::create().map_err(|e| format!("{e}"))?;
    let p = spawn(
        f.probe,
        "probe",
        "sender",
        &[
            (role::ENDPOINT, s.0.into_raw(), CLIENT, true),
            (role::READY, ready.0.raw(), rights::SIGNAL, false),
        ],
        8 * MIB,
    )?;
    ready.wait(time::after_ms(30_000)).map_err(|e| format!("the probe never got going: {e}"))?;
    if gone.wait(time::NOW) != Err(Error::TimedOut) {
        return Err("the signal came while the probe still held its capability".into());
    }
    match wait(&p, 60)? {
        State::Exited(0) => {}
        other => return Err(format!("the probe ended {other:?}")),
    }
    gone.wait(time::after_ms(10_000)).map(|_| ()).map_err(|e| format!("no signal: {e}"))
}

fn crashing_service(f: &Files<'_>) -> Outcome {
    let e = Endpoint::create().map_err(|e| format!("{e}"))?;
    let client = mint(&e, 66)?;
    // The service gets the only capability that can receive.
    let svc = spawn(
        f.echo,
        "echo",
        "threads=1",
        &[(role::ENDPOINT, e.0.into_raw(), rights::RECEIVE, true)],
        4 * MIB,
    )?;
    probe(f, "crash-service", &[(role::ENDPOINT, client.0.into_raw(), CLIENT, true)])?;
    match wait(&svc, 30)? {
        State::Faulted(fault) if fault.kind == MEMORY_FAULT => Ok(()),
        other => Err(format!("the service ended {other:?}, not with a memory fault")),
    }
}

fn budgets(f: &Files<'_>) -> Outcome {
    let me = process::self_handle();
    let used = || process::info(me).map(|i| i.used).map_err(|e| format!("{e}"));
    let budget = 512 * 1024;
    // Processes from earlier steps are torn down by the kernel in the background, giving
    // their memory back as they go: wait until that's finished, so it isn't mistaken for
    // anything this step does.
    let until = time::after_ms(5_000);
    let mut before = used()?;
    loop {
        time::sleep_ms(20);
        let now = used()?;
        if now == before {
            break;
        }
        if time::now() > until {
            return Err(format!("memory use never settled ({before}, then {now})"));
        }
        before = now;
    }
    let s = spawn(f.probe, "probe", &format!("budget {budget}"), &[], budget)?;
    let during = used()?;
    if during < before + budget {
        return Err(format!(
            "the child's budget wasn't taken from this one ({before} then {during})"
        ));
    }
    match wait(&s, 60)? {
        State::Exited(0) => {}
        State::Exited(n) => return Err(format!("probe budget: check {n} failed")),
        other => return Err(format!("the probe ended {other:?}")),
    }
    drop(s); // its process and thread capabilities: the last references to its budget
    // Everything comes back: the child's budget and the memory made for it. (This program's
    // own allocator may have taken a little more meanwhile.)
    let until = time::after_ms(5_000);
    loop {
        let after = used()?;
        if after + budget <= during && after <= before + 128 * 1024 {
            return Ok(());
        }
        if time::now() > until {
            return Err(format!(
                "not all memory came back: {before} before, {during} during, {after} after"
            ));
        }
        time::sleep_ms(10);
    }
}

/// Returns how many calls the probe made.
fn load(f: &Files<'_>, ep: &Endpoint) -> Result<u64, String> {
    const THREADS: u64 = 4;
    const CALLS: u64 = 300;
    let mine = mint(ep, 88)?;
    let count = || -> Result<u64, String> {
        let m = mine
            .call(&Outgoing::new(op::COUNT, &[]), &mut [], 0, time::after_ms(10_000))
            .map_err(|e| format!("{e}"))?;
        Ok(u64::from_le_bytes(m.data().try_into().map_err(|_| "a short reply")?))
    };
    let c0 = count()?;
    let theirs = mint(ep, 99)?;
    probe(
        f,
        &format!("load {THREADS} {CALLS}"),
        &[(role::ENDPOINT, theirs.0.into_raw(), CLIENT, true)],
    )?;
    let c1 = count()?;
    // Every call is accounted for: the probe's, and this program's second COUNT.
    if c1 - c0 != THREADS * CALLS + 1 {
        return Err(format!("the service answered {} calls, not {}", c1 - c0 - 1, THREADS * CALLS));
    }
    Ok(THREADS * CALLS)
}
