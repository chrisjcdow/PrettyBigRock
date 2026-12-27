// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! `cargo xtask soak`: the system left running for days under a light, steady load
//! (docs/design/0043-m8-tests-stages-and-release.md, section 4a).
//!
//! The machine is the Roxy-like one (x86-64 BIOS, started from a USB stick) on the test network,
//! under KVM. Inside, `soak` on the command line has the system count what it holds and stop its
//! own services now and then; this is the person at the machine, using the same steps as the
//! desktop boot's test. Afterwards `crate::soak` judges the counts.
//!
//! Everything is in `build/soak/`: `kept.txt` (the counts, warnings and errors, all of them),
//! `screen.txt` and `screen.previous.txt` (the last of what the machine wrote), and a folder
//! `failed-N` for each round that went wrong.

use super::{Run, last_view};
use crate::qemu::{self, Config, Net, Qmp};
use crate::soak::{read, report};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a round is, with the waiting that fills most of it.
const ROUND: Duration = Duration::from_secs(300);
/// How often an update is installed.
const UPDATE_EVERY: Duration = Duration::from_secs(6 * 3600);
/// The log is cut back once it is this long, to its last [`TAIL`] bytes: the steps read all of
/// it several times a second.
const LONG: u64 = 1 << 20;
const TAIL: usize = 256 << 10;
/// The most `kept.txt` may hold. Three days of counts are about 2 MB.
const KEPT_MAX: u64 = 100 << 20;
/// Rounds that may go wrong one after another before the run is given up.
const FAILURES: u32 = 3;
/// The stick plugged in and pulled out.
const STICK: &str = "soak-stick.img";
/// A name in `/Home/Documents` for the file each round makes.
const FILE: &str = "soak.txt";

/// What `cargo xtask soak` was asked for.
pub struct Options {
    /// How long to run.
    pub hours: f64,
    /// The words for the machine's command line, besides `desktoptest`.
    pub words: String,
}

impl Options {
    /// Reads `[--hours N] [--every SECONDS] [--leak]`.
    pub fn parse(args: &[String]) -> Result<Options, String> {
        let (mut hours, mut soak, mut leak) = (72.0, String::from("soak"), "");
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let mut value = || it.next().ok_or(format!("{a} needs a number"));
            match a.as_str() {
                "--hours" => {
                    hours = value()?.parse().map_err(|_| "--hours needs a number")?;
                    if !(hours > 0.0 && hours <= 1000.0) {
                        return Err("--hours must be more than 0 and at most 1000".into());
                    }
                }
                "--every" => {
                    let s: u64 = value()?.parse().map_err(|_| "--every needs whole seconds")?;
                    if !(60..=600).contains(&s) {
                        return Err("--every must be from 60 to 600 seconds".into());
                    }
                    soak = format!("soak={s}");
                }
                "--leak" => leak = " soakleak",
                other => return Err(format!("unknown option `{other}`")),
            }
        }
        Ok(Options { hours, words: format!("{soak}{leak}") })
    }
}

/// Where what the machine writes goes. QEMU's serial port is a pipe here, not a file: a file QEMU
/// has open can't be cut back without losing something, and three days of the desktop describing
/// itself would be gigabytes.
struct Keeper {
    log: PathBuf,
    out: fs::File,
    kept: fs::File,
    kept_bytes: u64,
    /// The start of a line whose end hasn't come yet.
    part: Vec<u8>,
}

/// Whether a line is kept for good.
fn matters(line: &str) -> bool {
    [
        "Census",
        "Soak: ",
        "warning: ",
        "error: ",
        "Exception on core",
        "The kernel stopped",
        "Slow end",
    ]
    .iter()
    .any(|w| line.contains(w))
}

impl Keeper {
    fn new(work: &Path) -> Result<Keeper, String> {
        let create = |p: &Path| fs::File::create(p).map_err(|e| format!("{}: {e}", p.display()));
        let log = work.join("screen.txt");
        Ok(Keeper {
            out: create(&log)?,
            log,
            kept: create(&work.join("kept.txt"))?,
            kept_bytes: 0,
            part: Vec::new(),
        })
    }

    /// Takes what the machine wrote.
    fn take(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.out.write_all(bytes)?;
        for &b in bytes {
            if b != b'\n' {
                self.part.push(b);
                continue;
            }
            let line = String::from_utf8_lossy(&self.part).replace('\r', "");
            self.part.clear();
            if matters(&line) && self.kept_bytes < KEPT_MAX {
                self.kept_bytes += line.len() as u64 + 1;
                writeln!(self.kept, "{line}")?;
            }
        }
        Ok(())
    }

    /// Cuts the log back to its last part if it is long, keeping the whole of it as
    /// `screen.previous.txt` until the next time.
    fn cut(&mut self) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("cutting back the log: {e}");
        if fs::metadata(&self.log).map_err(failed)?.len() < LONG {
            return Ok(());
        }
        let all = fs::read(&self.log).map_err(failed)?;
        let from = all.len().saturating_sub(TAIL);
        // From the start of a line.
        let from = all[from..].iter().position(|&b| b == b'\n').map_or(from, |n| from + n + 1);
        fs::rename(&self.log, self.log.with_extension("previous.txt")).map_err(failed)?;
        self.out = fs::File::create(&self.log).map_err(failed)?;
        self.out.write_all(&all[from..]).map_err(failed)
    }
}

/// The service that is about to be stopped, or is being started again, by the last `Soak: ...`
/// lines: from the warning until it is started again, or the root program says it isn't coming.
fn stopping(text: &str) -> bool {
    let warned = text.rfind("Soak: stopping ");
    let after = [text.rfind(" was started again after "), text.rfind("error: Soak: ")];
    warned.is_some() && after.iter().all(|a| *a < warned)
}

/// Runs the soak test on `image`, whose command line asks for it.
pub fn soak(cfg: &Config, image: &Path, work: &Path, options: &Options) -> Result<(), String> {
    let cfg = &Config { net: Net::Testnet, ..*cfg };
    let end = Instant::now() + Duration::from_secs_f64(options.hours * 3600.0);
    // What an earlier run left there would be taken for this one's.
    for n in 1.. {
        if fs::remove_dir_all(work.join(format!("failed-{n}"))).is_err() {
            break;
        }
    }
    let keeper = Arc::new(Mutex::new(Keeper::new(work)?));
    let stick = work.join(STICK);
    qemu::plugged_stick(&stick)?;
    let mut run = start(cfg, image, work, &keeper, true)?;
    let driven = run.rounds(&keeper, work, end);
    // The counts are judged whatever happened to the driving.
    let kept = fs::read_to_string(work.join("kept.txt")).map_err(|e| e.to_string())?;
    let (text, good) = report(&read(&kept));
    let ended = driven.and_then(|failed| {
        eprintln!("  (the last part: an update that doesn't come to a good start)");
        // (Like the updates on the way: not into a service being stopped.)
        run.calm()?;
        run.update()?;
        run.restart_from_terminal()?;
        fallback(cfg, image, work, &keeper)?;
        Ok(failed)
    });
    run.stop();
    println!("{text}");
    match ended {
        Err(e) => Err(format!("the soak test's driving stopped: {e}")),
        Ok(n) if n > 0 => {
            Err(format!("rounds that went wrong: {n}: see {}/failed-*", work.display()))
        }
        Ok(_) if !good => Err("the soak test failed: see above".into()),
        Ok(_) => {
            println!("soak: passed");
            Ok(())
        }
    }
}

/// Starts the machine, on fresh disks or on those of the start before.
fn start<'a>(
    cfg: &'a Config,
    image: &'a Path,
    work: &Path,
    keeper: &Arc<Mutex<Keeper>>,
    fresh: bool,
) -> Result<Run<'a>, String> {
    let (mut cmd, testnet) =
        qemu::command_on(cfg, image, work, true, fresh, true, Some(super::host_seconds()))?;
    if !qemu::kvm_wanted() {
        cmd.args(["-accel", "kvm"]);
    }
    // A disk of its own kind (`-blockdev`): QEMU forgets one made with `-drive` when the device
    // using it is unplugged, and this one is plugged in again and again.
    cmd.arg("-blockdev").arg(format!(
        "driver=raw,node-name=soakstick,file.driver=file,file.filename={}",
        work.join(STICK).display()
    ));
    cmd.args(["-display", "none", "-monitor", "none", "-serial", "stdio", "-serial", "null"]);
    let qmp_path = work.join("qmp.sock");
    let _ = fs::remove_file(&qmp_path);
    cmd.arg("-qmp").arg(format!("unix:{},server=on,wait=off", qmp_path.display()));
    let errors = fs::File::create(work.join("qemu.txt")).map_err(|e| format!("qemu.txt: {e}"))?;
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(errors);
    let mut child = cmd.spawn().map_err(|e| format!("couldn't start QEMU: {e}"))?;
    let mut serial = child.stdout.take().ok_or("QEMU has no serial port")?;
    let to = keeper.clone();
    // Ends by itself when QEMU does, and its end of the pipe closes.
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 << 10];
        while let Ok(n) = serial.read(&mut buf) {
            // (`lock` fails only if a thread panicked while holding it.)
            let Ok(mut k) = to.lock() else { return };
            if n == 0 {
                return;
            }
            if let Err(e) = k.take(&buf[..n]) {
                eprintln!("  (couldn't keep the log: {e})");
                return;
            }
        }
    });
    let log = keeper.lock().map_err(|e| e.to_string())?.log.clone();
    Ok(Run {
        cfg,
        image,
        log,
        child,
        qmp: Qmp::new(qmp_path, qemu::input_screen(cfg, true)),
        vnc: None,
        started: Instant::now(),
        // (Each step has a limit of its own; the whole run has none.)
        limit: Duration::MAX,
        _testnet: testnet,
    })
}

/// The update that was installed has its one try, and the power goes before it has come to a good
/// start: the start after that must be the system before it (note 0042, section 5).
fn fallback(
    cfg: &Config,
    image: &Path,
    work: &Path,
    keeper: &Arc<Mutex<Keeper>>,
) -> Result<(), String> {
    for (wanted, then) in [
        ("an update, signed and whole; trying it once", ""),
        ("didn't come to a good start", "Slot A: PrettyBigRock"),
    ] {
        // Each start's words are looked for in what that start wrote.
        {
            let mut k = keeper.lock().map_err(|e| e.to_string())?;
            k.out = fs::File::create(&k.log).map_err(|e| e.to_string())?;
        }
        let mut run = start(cfg, image, work, keeper, false)?;
        let seen = run.line(wanted).and_then(|_| run.line(then)).and_then(|_| run.desktop_up(1));
        run.stop();
        seen?;
    }
    Ok(())
}

impl Run<'_> {
    /// Drives the machine until `end`. Returns how many rounds went wrong.
    fn rounds(
        &mut self,
        keeper: &Arc<Mutex<Keeper>>,
        work: &Path,
        end: Instant,
    ) -> Result<u32, String> {
        self.desktop_ready(1)?;
        self.welcome()?;
        let (mut failed, mut in_a_row) = (0, 0);
        let mut update_at = Instant::now() + UPDATE_EVERY;
        for round in 1.. {
            if Instant::now() >= end {
                eprintln!("  ({round} rounds, {failed} went wrong)");
                break;
            }
            let next = (Instant::now() + ROUND).min(end);
            self.calm()?;
            keeper.lock().map_err(|e| e.to_string())?.cut()?;
            eprintln!("soak: round {round}");
            let mut done = self.round(round);
            if done.is_ok() && Instant::now() >= update_at {
                update_at += UPDATE_EVERY;
                // (Not into a service being stopped: this takes longer than the warning.)
                done = self.calm().and_then(|()| self.update());
            }
            if let Err(e) = done {
                (failed, in_a_row) = (failed + 1, in_a_row + 1);
                eprintln!("soak: round {round} went wrong: {}", e.lines().next().unwrap_or(""));
                self.keep_failure(&work.join(format!("failed-{failed}")), round, &e)?;
                if in_a_row == FAILURES {
                    return Err(format!("{FAILURES} rounds in a row went wrong, the last: {e}"));
                }
                self.clear_up();
            } else {
                in_a_row = 0;
            }
            // Mostly this: other things run on the same computer.
            while Instant::now() < next {
                self.alive()?;
                std::thread::sleep(Duration::from_secs(2));
            }
        }
        Ok(failed)
    }

    /// Fails if QEMU or the kernel inside it has stopped.
    fn alive(&mut self) -> Result<(), String> {
        let text = self.text();
        if text.contains("\nException on core") || text.contains("The kernel stopped because") {
            return Err("the kernel stopped".into());
        }
        match self.child.try_wait() {
            Ok(Some(st)) => Err(format!("QEMU stopped ({st})")),
            _ => Ok(()),
        }
    }

    /// The Welcome window, answered with Carry on.
    fn welcome(&mut self) -> Result<(), String> {
        self.line("welcome: open.")?;
        self.view("Welcome drawn and focused", |v| {
            v.window("Welcome").is_some_and(|w| w.is("drawn") && w.is("focused"))
        })?;
        self.click_program_widget("welcome", "Welcome", "carry")?;
        self.line("welcome: closing")?;
        self.view("Welcome gone", |v| v.window("Welcome").is_none()).map(|_| ())
    }

    /// Waits while a service is about to be stopped or is starting again, and then until the
    /// machine has had nothing to say for a while: stopping the display server, storage or the
    /// device manager starts the user's session again, desktop and all.
    fn calm(&mut self) -> Result<(), String> {
        if !stopping(&self.text()) {
            return Ok(());
        }
        eprintln!("  (a service is being stopped: waiting)");
        self.wait_up_to(Duration::from_secs(600), "the service back", |t| !stopping(t))?;
        let limit = Instant::now() + Duration::from_secs(300);
        let mut quiet = Instant::now();
        let mut last = self.text().len();
        while quiet.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_secs(1));
            let now = self.text().len();
            if now != last {
                (last, quiet) = (now, Instant::now());
            }
            if Instant::now() > limit {
                return Err("the machine never settled after a service was stopped".into());
            }
        }
        Ok(())
    }

    /// One round of ordinary use, about a minute of it.
    fn round(&mut self, number: u64) -> Result<(), String> {
        // An app, another each time.
        let apps = [
            ("Calculator", "calculator"),
            ("Notepad", "notepad"),
            ("Files", "files"),
            ("About PrettyBigRock", "about"),
        ];
        let (title, program) = apps[number as usize % apps.len()];
        self.launch_app(title, program)?;
        self.close_app(title, program)?;
        // The stick in.
        self.plug_stick(true)?;
        // A file made, changed and removed.
        self.launch_app("Terminal", "terminal")?;
        self.terminal_line("cd Documents")?;
        self.terminal_line(&format!("write {FILE} round {number}"))?;
        self.terminal_line(&format!("write {FILE} round {number} again"))?;
        self.says(&format!("cat {FILE}"), &format!("round {number} again"))?;
        self.terminal_line(&format!("rm {FILE}"))?;
        // A screenshot taken, its note left to close, and removed.
        let saved = "screenshot: saved ";
        let (before, closed) = (self.count(saved), self.count("screenshot: note timed out"));
        self.chord(&["print"])?;
        self.lines(saved, before + 1)?;
        self.lines("screenshot: note timed out", closed + 1)?;
        self.view("the note gone", |v| v.window("Screenshot").is_none())?;
        let text = self.text();
        let path = text
            .lines()
            .rev()
            .find_map(|l| l.split_once(saved)?.1.split_once(" ("))
            .map(|(p, _)| p.to_string())
            .ok_or("no path in the screenshot's line")?;
        self.focus_window("Terminal")?;
        self.terminal_line(&format!("rm \"{path}\""))?;
        self.says("pwd", "/Home/Documents")?;
        self.close_app("Terminal", "terminal")?;
        // And the stick out.
        self.plug_stick(false)
    }

    /// Types `line` into Terminal and waits for its answer to hold `answer`.
    fn says(&mut self, line: &str, answer: &str) -> Result<(), String> {
        let answer = format!("terminal: [console] {answer}");
        let before = self.count(&answer);
        self.terminal_line(line)?;
        self.lines(&answer, before + 1)
    }

    /// Plugs the stick in, or pulls it out, and waits for `/Volumes` to show it.
    fn plug_stick(&mut self, on: bool) -> Result<(), String> {
        self.qmp.command(if on {
            r#"{"execute":"device_add","arguments":{"driver":"usb-storage","id":"soakdev","bus":"ehci.0","port":"4","drive":"soakstick"}}"#
        } else {
            r#"{"execute":"device_del","arguments":{"id":"soakdev"}}"#
        })?;
        let what = if on { "the stick in /Volumes" } else { "the stick gone from /Volumes" };
        self.wait(what, |t| {
            let shown = t.lines().rev().find(|l| l.contains("users: /Volumes has"));
            shown.is_some_and(|l| l.contains("PLUGGED") == on)
        })
        .map(|_| ())
    }

    /// Installs the update on the boot partition, through Terminal. It waits for a restart, and
    /// is installed over itself the next time.
    fn update(&mut self) -> Result<(), String> {
        eprintln!("soak: installing the update");
        self.launch_app("Terminal", "terminal")?;
        let done = "+update is installed";
        let before = self.count(done);
        self.terminal_line("update \"/Volumes/PBR BOOT/UPDATE.PBU\"")?;
        self.wait_up_to(Duration::from_secs(900), "the update installed", |t| {
            t.matches(done).count() > before
        })?;
        self.close_app("Terminal", "terminal")
    }

    /// Restarts the machine from Terminal, which stops QEMU.
    fn restart_from_terminal(&mut self) -> Result<(), String> {
        self.launch_app("Terminal", "terminal")?;
        self.terminal_line_typed("reboot")?;
        self.stopped("guest-reset")
    }

    /// Types `line` into Terminal without waiting to see it there: the machine may go first.
    fn terminal_line_typed(&mut self, line: &str) -> Result<(), String> {
        self.line("terminal: [console:read] ")?;
        std::thread::sleep(Duration::from_secs(2));
        self.type_typed(line)?;
        self.chord(&["ret"])
    }

    /// Keeps what there is to see of a round that went wrong: why, the log, and the screen.
    fn keep_failure(&mut self, to: &Path, round: u64, why: &str) -> Result<(), String> {
        fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
        let _ = fs::write(to.join("why.txt"), format!("round {round}: {why}\n"));
        let _ = fs::copy(&self.log, to.join("screen.txt"));
        let _ = self.qmp.screendump("gpu", 0, &to.join("screen.ppm"));
        Ok(())
    }

    /// Puts the desktop back to nothing open after a round that went wrong, as far as it goes:
    /// the next round shows whether it worked.
    fn clear_up(&mut self) {
        let _ = self.calm();
        // (An error if the stick isn't in, which is what is wanted.)
        let _ = self.qmp.command(r#"{"execute":"device_del","arguments":{"id":"soakdev"}}"#);
        let _ = self.chord(&["esc"]);
        for _ in 0..8 {
            let Some(v) = last_view(&self.text()) else { return };
            // (The desktop and the taskbar are windows too.)
            let app = |w: &&super::WindowLine| !w.is("background") && !w.is("panel");
            let Some(w) = v.windows.iter().find(app) else { return };
            let title = w.title.clone();
            if self.focus_window(&title).is_err() || self.chord(&["ctrl", "w"]).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    }
}

/// Makes the soak test's image in `work` from the text-mode test's, which has an update file
/// beside the system: the same with `desktoptest` and `words` as its command line. (That is a file
/// of its own on the boot partition, which isn't part of what is signed.)
pub fn image(from: &Path, work: &Path, words: &str) -> Result<PathBuf, String> {
    let to = work.join("soak.img");
    fs::copy(from, &to).map_err(|e| format!("{}: {e}", to.display()))?;
    let line = work.join("cmdline.txt");
    fs::write(&line, format!("desktoptest {words}")).map_err(|e| e.to_string())?;
    let at = crate::image::ESP_START * 512;
    let done = Command::new("mcopy")
        .args(["-o", "-i"])
        .arg(format!("{}@@{at}", to.display()))
        .arg(&line)
        .arg("::/PBR/cmdline.txt")
        .status()
        .map_err(|e| format!("couldn't run mcopy (install `mtools`): {e}"))?;
    if done.success() { Ok(to) } else { Err("mcopy couldn't change the command line".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_is_being_stopped_from_the_warning_until_it_is_back() {
        assert!(!stopping("nothing yet"));
        let mut t = String::from("[root] Soak: stopping input in 180 s\n");
        assert!(stopping(&t));
        t.push_str("[root] Soak: input was started again after 40 ms\n");
        assert!(!stopping(&t));
        t.push_str("[root] Soak: stopping network in 180 s\n");
        assert!(stopping(&t));
        t.push_str("[root] error: Soak: network wasn't started again in 120 seconds\n");
        assert!(!stopping(&t));
    }

    #[test]
    fn the_options() {
        let o = |a: &[&str]| Options::parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(o(&[]).map(|o| (o.hours, o.words)), Ok((72.0, "soak".into())));
        assert_eq!(
            o(&["--hours", "6", "--every", "60", "--leak"]).map(|o| (o.hours, o.words)),
            Ok((6.0, "soak=60 soakleak".into()))
        );
        assert!(o(&["--hours", "NaN"]).is_err());
        assert!(o(&["--every", "5"]).is_err());
        assert!(o(&["--what"]).is_err());
    }

    #[test]
    fn the_log_is_cut_back_at_a_line_and_what_matters_is_kept() {
        let work = std::env::temp_dir().join(format!("pbr-soak-test-{}", std::process::id()));
        fs::create_dir_all(&work).unwrap();
        let mut k = Keeper::new(&work).unwrap();
        // A line can come in two pieces.
        k.take(b"Census 1: up 60").unwrap();
        k.take(b"0 s\r\n").unwrap();
        for _ in 0..40_000 {
            k.take(b"[display] view 1, nothing to keep\n").unwrap();
        }
        k.cut().unwrap();
        k.take(b"[root] Soak: after\n").unwrap();
        let log = fs::read_to_string(work.join("screen.txt")).unwrap();
        assert!(log.len() <= TAIL + 100 && log.starts_with("[display]"));
        assert!(log.ends_with("[root] Soak: after\n"));
        let kept = fs::read_to_string(work.join("kept.txt")).unwrap();
        assert_eq!(kept, "Census 1: up 600 s\n[root] Soak: after\n");
        let _ = fs::remove_dir_all(&work);
    }
}
