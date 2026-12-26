// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The writer's window on Windows (note 0042, section 8): one dialog to choose the image and the
//! drive in, and to watch. What is checked and written is the same code as the command line's.
//!
//! A window on Windows is driven by **messages**: a button was pressed, a drive was put in, the
//! window should close. Windows calls a function of ours, `procedure`, with each one, always on the
//! thread that made the window, and until that function returns the window can do nothing else: it
//! doesn't even redraw. So whatever may take long (checking an image, asking about drives, writing)
//! runs on a thread of its own, and tells the window about it through a channel (`Event`), with an
//! empty message to wake it.
//!
//! The functions are declared here by hand, as in `windows.rs`.

use crate::system::OpenDrive;
use crate::{DONE, Found, Image, Step, holds, take};
use pbr_release::KeyList;
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::PathBuf;
use std::process::ExitCode;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

/// Windows' name for a window or for a control in one (an `HWND`), kept as a number so that other
/// threads may hold it.
type Handle = isize;

#[link(name = "user32")]
unsafe extern "system" {
    fn DialogBoxIndirectParamW(
        program: *mut c_void,
        template: *const u32,
        owner: Handle,
        procedure: unsafe extern "system" fn(Handle, u32, usize, isize) -> isize,
        ours: isize,
    ) -> isize;
    fn EndDialog(window: Handle, result: isize) -> i32;
    fn GetDlgItem(window: Handle, id: i32) -> Handle;
    fn SendDlgItemMessageW(window: Handle, id: i32, message: u32, w: usize, l: isize) -> isize;
    fn SetDlgItemTextW(window: Handle, id: i32, text: *const u16) -> i32;
    fn EnableWindow(window: Handle, enable: i32) -> i32;
    fn MessageBoxW(owner: Handle, text: *const u16, title: *const u16, kind: u32) -> i32;
    fn PostMessageW(window: Handle, message: u32, w: usize, l: isize) -> i32;
    fn SetWindowLongPtrW(window: Handle, what: i32, value: isize) -> isize;
    fn GetWindowLongPtrW(window: Handle, what: i32) -> isize;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn FreeConsole() -> i32;
    fn GetConsoleProcessList(list: *mut u32, len: u32) -> u32;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn SetThreadExecutionState(state: u32) -> u32;
}
#[link(name = "comctl32")]
unsafe extern "system" {
    fn InitCommonControlsEx(which: *const [u32; 2]) -> i32;
}
#[link(name = "comdlg32")]
unsafe extern "system" {
    fn GetOpenFileNameW(question: *mut OpenFileName) -> i32;
}
#[link(name = "shell32")]
unsafe extern "system" {
    fn IsUserAnAdmin() -> i32;
    fn ShellExecuteW(
        owner: Handle,
        verb: *const u16,
        file: *const u16,
        arguments: *const u16,
        folder: *const u16,
        show: i32,
    ) -> isize;
}

/// What Windows should know about the window: how to draw it, above all.
// The linker joins the parts of a section in the order of what is after the `$`.
#[used]
#[unsafe(link_section = ".rsrc$02")]
static MANIFEST: [u8; include_bytes!("../writer.manifest").len()] =
    *include_bytes!("../writer.manifest");

// Windows looks for it in the program's **resources**, a section of the file called `.rsrc` laid out
// as folders in folders: the kind of thing (24, a manifest), its number (1, the program's own), and
// its language (0, none), and then where it is and how long. A tool of Microsoft's usually makes
// this, but it is only these few numbers. `.rva` is a place counted from the program's start.
std::arch::global_asm!(
    ".pushsection .rsrc$01, \"dr\"",
    ".balign 4",
    ".long 0, 0, 0, 0x10000, 24, 0x80000018",
    ".long 0, 0, 0, 0x10000, 1, 0x80000030",
    ".long 0, 0, 0, 0x10000, 0, 0x48",
    ".rva {manifest}",
    ".long {len}, 0, 0",
    ".popsection",
    manifest = sym MANIFEST,
    len = const MANIFEST.len(),
);

/// `OPENFILENAMEW`: what the window for choosing a file is asked. `repr(C)` lays it out in memory as
/// a C compiler would, which is how Windows reads it.
#[repr(C)]
struct OpenFileName {
    len: u32,
    owner: Handle,
    program: *mut c_void,
    filter: *const u16,
    custom_filter: *mut u16,
    custom_filter_len: u32,
    filter_index: u32,
    file: *mut u16,
    file_len: u32,
    title_of_file: *mut u16,
    title_of_file_len: u32,
    folder: *const u16,
    title: *const u16,
    flags: u32,
    name_at: u16,
    extension_at: u16,
    extension: *const u16,
    ours: isize,
    hook: *const c_void,
    template: *const u16,
    reserved: *const c_void,
    reserved_too: u32,
    more_flags: u32,
}

// Messages (from Windows' `winuser.h`).
const INIT_DIALOG: u32 = 0x110;
const COMMAND: u32 = 0x111;
const NEXT_CONTROL: u32 = 0x28;
/// Something was plugged in or taken out.
const DEVICE_CHANGE: u32 = 0x219;
/// The first number that is free for a program's own messages: "there are events".
const EVENTS: u32 = 0x8000;
// What the list and the bar are told.
const LIST_ADD: u32 = 0x180;
const LIST_CLEAR: u32 = 0x184;
const LIST_CHOOSE: u32 = 0x186;
const LIST_CHOSEN: u32 = 0x188;
const BAR_SET: u32 = 0x402;

/// Where a dialog keeps a number for its owner (`DWLP_USER` on 64-bit Windows).
const OURS: i32 = 16;

// Kinds of message box, and the answer "yes".
const PROBLEM: u32 = 0x10;
const INFORMATION: u32 = 0x40;
/// Yes and no with a warning sign, where "no" is what Enter gives.
const REALLY: u32 = 0x4 | 0x30 | 0x100;
const YES: i32 = 6;

// The controls. Windows itself uses 1 for the button that Enter presses, and 2 for the one that Esc
// and the cross in the corner do.
const WRITE: u16 = 1;
const CLOSE: u16 = 2;
const PATH: u16 = 10;
const CHOOSE: u16 = 11;
const IMAGE: u16 = 12;
const DRIVES: u16 = 13;
const DRIVE: u16 = 14;
const BAR: u16 = 15;
const STATUS: u16 = 16;
const PLAIN: u16 = 17;

const TITLE: &str = "PrettyBigRock image writer";

/// What the window works with.
pub struct Setup {
    /// Lists the drives to offer. (The test, whose disk is no USB stick, gives its own.)
    pub drives: fn() -> Result<Vec<Found>, String>,
    /// Whose images are good.
    pub keys: KeyList,
    /// The image to begin with, if any.
    pub image: Option<PathBuf>,
}

/// Shows the window, if that is how the program was started, and gives its exit code. `None` means
/// that this is for the command line.
///
/// A program that writes text is given a **console**, the black window with text in it. Started from a
/// Terminal, it shares the Terminal's; started from the desktop, it gets one of its own, with nobody
/// else in it: that is how to tell. Dropping an image onto the program's icon starts it with the image
/// as its argument.
pub fn start(args: &[String]) -> Option<ExitCode> {
    let (again, rest) = match args {
        [first, rest @ ..] if first == "--window" => (true, rest),
        _ => (false, args),
    };
    let image = match rest {
        [] => None,
        [image] if !image.starts_with('-') => {
            Some(std::path::absolute(image).unwrap_or_else(|_| image.into()))
        }
        _ => return None,
    };
    let mut others = [0; 2];
    // SAFETY: the list is as long as is said.
    if !again && unsafe { GetConsoleProcessList(others.as_mut_ptr(), 2) } != 1 {
        return None;
    }
    // SAFETY: nothing here writes text from now on.
    unsafe { FreeConsole() };
    // A program that stops on a fault in itself would vanish without a word.
    std::panic::set_hook(Box::new(|fault| {
        say(0, &format!("This program has a fault, and stopped.\n\n{fault}"), PROBLEM);
    }));
    let done = if is_administrator() {
        KeyList::parse(pbr_release::TRUSTED)
            .map_err(|e| format!("this program's keys: {e}"))
            .and_then(|keys| show(Setup { drives: crate::system::drives, keys, image }))
    } else if again {
        Err("Only an administrator can write to a drive.".into())
    } else {
        start_as_administrator(image)
    };
    Some(match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            say(0, &e, PROBLEM);
            ExitCode::FAILURE
        }
    })
}

fn is_administrator() -> bool {
    // SAFETY: it only answers.
    unsafe { IsUserAnAdmin() != 0 }
}

/// Starts this program again with an administrator's rights: Windows asks the user first.
fn start_as_administrator(image: Option<PathBuf>) -> Result<(), String> {
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut arguments = "--window".to_string();
    if let Some(i) = image {
        // (No name on Windows can have a quotation mark in it.)
        arguments += &format!(" \"{}\"", i.display());
    }
    let (verb, program) = (wide("runas"), wide(&program.to_string_lossy()));
    let arguments = wide(&arguments);
    // SAFETY: the texts end in 0 and outlive the call.
    let code =
        unsafe { ShellExecuteW(0, verb.as_ptr(), program.as_ptr(), arguments.as_ptr(), null(), 1) };
    // Windows' old rule: more than 32 is good.
    if code > 32 {
        Ok(())
    } else {
        Err("Only an administrator can write to a drive, and Windows didn't allow it.".into())
    }
}

/// A text as Windows takes it: 16 bits a character, with 0 at its end.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// A box with a text and a button or two, until it is answered.
fn say(owner: Handle, text: &str, kind: u32) -> i32 {
    // With no window yet, the box is all there is to see of this program: say that it isn't it.
    let title = if owner == 0 { format!("{TITLE}: a problem") } else { TITLE.into() };
    let (text, title) = (wide(text), wide(&title));
    // SAFETY: the texts end in 0 and outlive the call.
    unsafe { MessageBoxW(owner, text.as_ptr(), title.as_ptr(), kind) }
}

/// What the other threads tell the window.
enum Event {
    Drives(Result<Vec<Found>, String>),
    /// The image was checked.
    Checked(Result<Image, String>),
    /// The drive was opened, and this is what is on it.
    Opened(Result<(OpenDrive, String), String>),
    /// This step is so many percent done.
    Progress(Step, u64),
    /// The writing is over, and here is the image back.
    Written(Image, Result<(), String>),
}

/// A thread's way to the window.
#[derive(Clone)]
struct Tell {
    events: Sender<Event>,
    window: Handle,
}

impl Tell {
    fn tell(&self, event: Event) {
        // Neither can fail while there is a window, and without one nobody needs to know.
        let _ = self.events.send(event);
        // SAFETY: the message carries nothing, and a window that is gone is an error, not a fault.
        unsafe { PostMessageW(self.window, EVENTS, 0, 0) };
    }
}

/// What is going on. Only one thing at a time.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Doing {
    Nothing,
    Checking,
    /// The drive is being opened, or its owner is being asked.
    Opening,
    Writing,
}

/// The window's own knowledge.
///
/// While a message box is open Windows goes on delivering messages, so `procedure` can be called
/// again from inside itself. Rust allows one changer at a time, so instead of `&mut` everything is
/// in `Cell`s, which are read and replaced whole, and `RefCell`s, which check at run time that
/// nobody changes what another is using: none may stay borrowed across a box.
struct State {
    window: Handle,
    drives_now: fn() -> Result<Vec<Found>, String>,
    keys: KeyList,
    doing: Cell<Doing>,
    image: RefCell<Option<Image>>,
    drives: RefCell<Vec<Found>>,
    /// Asks the thread that lists drives to do it again.
    look: Sender<()>,
    /// Set to stop the writing.
    stop: Arc<AtomicBool>,
    tell: Tell,
    events: Receiver<Event>,
}

/// Shows the window until it is closed.
pub fn show(setup: Setup) -> Result<(), String> {
    // The bar is among the controls that have to be asked for (0x20: progress bars).
    // SAFETY: the structure is two numbers, the first its own length.
    unsafe { InitCommonControlsEx(&[8, 0x20]) };
    let template = template();
    // It goes to `procedure` through Windows, which knows only numbers: the address of this.
    let setup = Cell::new(Some(setup));
    // SAFETY: the template is laid out as Windows wants (see there), and `setup` is here until the
    // window has closed.
    let result = unsafe {
        DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            template.as_ptr(),
            0,
            procedure,
            &raw const setup as isize,
        )
    };
    if result == -1 {
        return Err(format!("Windows won't show the window: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

/// What Windows calls with every message. It gives 1 for one that was dealt with, and 0 to leave it to
/// Windows.
unsafe extern "system" fn procedure(window: Handle, message: u32, w: usize, l: isize) -> isize {
    if message == INIT_DIALOG {
        // SAFETY: this message comes once, first, with the address `show` gave, and `show` is still
        // waiting for the window.
        let setup = unsafe { &*(l as *const Cell<Option<Setup>>) };
        let Some(setup) = setup.take() else { return 0 };
        let state = Box::new(State::new(window, setup));
        state.update();
        // The state lives as long as the program: a box may still be open on top of the window, with
        // a call of this function under it, when the window goes. `leak` says that this is meant.
        // SAFETY: the window is ours, and has room for this number.
        unsafe { SetWindowLongPtrW(window, OURS, &raw const *Box::leak(state) as isize) };
        return 1;
    }
    // SAFETY: as above.
    let state = unsafe { GetWindowLongPtrW(window, OURS) } as *const State;
    // SAFETY: it is 0 until the line above that sets it, and then a state that is never freed.
    let Some(state) = (unsafe { state.as_ref() }) else { return 0 };
    match message {
        COMMAND => state.command(w as u16, (w >> 16) as u16),
        DEVICE_CHANGE => {
            let _ = state.look.send(());
        }
        EVENTS => {
            while let Ok(e) = state.events.try_recv() {
                state.happened(e);
            }
        }
        _ => return 0,
    }
    1
}

impl State {
    fn new(window: Handle, setup: Setup) -> State {
        let (send, events) = channel();
        let tell = Tell { events: send, window };
        let (look, asked) = channel();
        let (drives_now, to_window) = (setup.drives, tell.clone());
        // Lists the drives each time it is asked. One stick put in is several messages, so those that
        // came meanwhile are answered together.
        std::thread::spawn(move || {
            while asked.recv().is_ok() {
                while asked.try_recv().is_ok() {}
                to_window.tell(Event::Drives(drives_now()));
            }
        });
        let _ = look.send(());
        let state = State {
            window,
            drives_now,
            keys: setup.keys,
            doing: Cell::new(Doing::Nothing),
            image: RefCell::new(None),
            drives: RefCell::new(Vec::new()),
            look,
            stop: Arc::new(AtomicBool::new(false)),
            tell,
            events,
        };
        if pbr_manifest::DEVELOPMENT {
            state.text(
                PLAIN,
                "This is a development build: it accepts images that anyone may have made.",
            );
        }
        match setup.image {
            Some(i) => state.check(i),
            None => state.text(IMAGE, "Choose the PrettyBigRock image you downloaded."),
        }
        state
    }

    /// A button was pressed, or something was chosen in the list (`what` is 1 then).
    fn command(&self, id: u16, what: u16) {
        match id {
            CHOOSE if self.doing.get() == Doing::Nothing => {
                if let Some(path) = self.choose() {
                    self.check(path);
                }
            }
            DRIVES if what == 1 => self.update(),
            WRITE if self.ready().is_some() => self.open(),
            CLOSE => self.close(),
            _ => {}
        }
    }

    fn close(&self) {
        if self.doing.get() != Doing::Writing {
            // SAFETY: the window is ours; it closes when `procedure` returns.
            unsafe { EndDialog(self.window, 0) };
            return;
        }
        let question = "Stop writing?\n\nThe drive will be left empty.";
        // It may have finished while the question was open.
        if say(self.window, question, REALLY) == YES && self.doing.get() == Doing::Writing {
            self.stop.store(true, Ordering::Relaxed);
            self.text(STATUS, "Stopping…");
        }
    }

    /// Asks for the image's file.
    fn choose(&self) -> Option<PathBuf> {
        // Pairs of a name and what it matches, each ending in 0, and another 0 after the last.
        let filter = wide("PrettyBigRock images\0*.img;*.img.zip\0All files\0*.*\0");
        let title = wide("Choose an image");
        let mut file = vec![0u16; 32768];
        let mut question = OpenFileName {
            len: size_of::<OpenFileName>() as u32,
            owner: self.window,
            program: null_mut(),
            filter: filter.as_ptr(),
            custom_filter: null_mut(),
            custom_filter_len: 0,
            filter_index: 1,
            file: file.as_mut_ptr(),
            file_len: file.len() as u32,
            title_of_file: null_mut(),
            title_of_file_len: 0,
            folder: null(),
            title: title.as_ptr(),
            // Only files that exist, no box for "read-only", and leave our own folder alone.
            flags: 0x1000 | 0x800 | 0x4 | 0x8,
            name_at: 0,
            extension_at: 0,
            extension: null(),
            ours: 0,
            hook: null(),
            template: null(),
            reserved: null(),
            reserved_too: 0,
            more_flags: 0,
        };
        // SAFETY: the structure is as Windows declares it, and every text in it ends in 0, or comes
        // with its length, and outlives the call.
        if unsafe { GetOpenFileNameW(&mut question) } == 0 {
            return None;
        }
        let end = file.iter().position(|c| *c == 0)?;
        use std::os::windows::ffi::OsStringExt;
        Some(std::ffi::OsString::from_wide(&file[..end]).into())
    }

    fn check(&self, path: PathBuf) {
        *self.image.borrow_mut() = None;
        self.doing.set(Doing::Checking);
        self.text(PATH, &path.to_string_lossy());
        self.text(IMAGE, "Checking that it is what was released…");
        self.text(STATUS, "");
        self.bar(0);
        self.update();
        let (keys, tell) = (self.keys.clone(), self.tell.clone());
        std::thread::spawn(move || tell.tell(Event::Checked(Image::check_with(&path, &keys))));
    }

    /// The first half of writing: what is on the drive?
    fn open(&self) {
        let Some(drive) = self.ready() else { return };
        self.doing.set(Doing::Opening);
        self.text(STATUS, "Looking at the drive…");
        self.bar(0);
        self.update();
        let (drives, tell) = (self.drives_now, self.tell.clone());
        std::thread::spawn(move || {
            let opened = take(&drive, drives).map(|mut open| {
                let holds = holds(&mut open);
                (open, format!("{drive}\n{holds}"))
            });
            tell.tell(Event::Opened(opened));
        });
    }

    /// The second half, once the drive's owner has been asked.
    fn opened(&self, drive: OpenDrive, what: &str) {
        let question = format!(
            "Everything on this drive will be lost:\n\n{what}\n\nWrite PrettyBigRock to it?"
        );
        if say(self.window, &question, REALLY) != YES {
            self.idle("Nothing was written.");
            return;
        }
        // The thread that writes has the image meanwhile, and gives it back at the end.
        let Some(mut image) = self.image.borrow_mut().take() else { return };
        self.doing.set(Doing::Writing);
        self.stop.store(false, Ordering::Relaxed);
        self.update();
        // The button that was pressed can't be now, so the keyboard moves to the one that can.
        // SAFETY: both are ours.
        unsafe {
            PostMessageW(self.window, NEXT_CONTROL, self.control(CLOSE) as usize, 1);
        }
        let (stop, tell) = (self.stop.clone(), self.tell.clone());
        std::thread::spawn(move || {
            // Keep the computer from going to sleep while this thread runs.
            // SAFETY: it only sets this thread's wishes.
            unsafe { SetThreadExecutionState(0x8000_0001) };
            let written = image.put(drive, |step, percent| {
                tell.tell(Event::Progress(step, percent));
                !stop.load(Ordering::Relaxed)
            });
            tell.tell(Event::Written(image, written));
        });
    }

    fn happened(&self, event: Event) {
        match event {
            Event::Drives(found) => self.list(found),
            Event::Checked(Ok(image)) => {
                self.text(IMAGE, &format!("PrettyBigRock {}, signed and whole.", image.version));
                *self.image.borrow_mut() = Some(image);
                self.idle("");
            }
            Event::Checked(Err(e)) => {
                self.text(IMAGE, "This image can't be used.");
                self.idle("");
                say(self.window, &e, PROBLEM);
            }
            Event::Opened(Ok((drive, what))) => self.opened(drive, &what),
            Event::Opened(Err(e)) => {
                self.idle("Nothing was written.");
                let _ = self.look.send(());
                say(self.window, &e, PROBLEM);
            }
            Event::Progress(step, percent) => {
                self.bar(percent);
                if !self.stop.load(Ordering::Relaxed) {
                    let what = match step {
                        Step::Writing => "Writing",
                        Step::Checking => "Reading it back, to be sure",
                    };
                    self.text(STATUS, &format!("{what}: {percent}%"));
                }
            }
            Event::Written(image, result) => {
                *self.image.borrow_mut() = Some(image);
                let (text, kind) = match result {
                    Ok(()) => (DONE.to_string(), INFORMATION),
                    Err(e) => (format!("It didn't work: {e}."), PROBLEM),
                };
                self.idle(&text);
                let _ = self.look.send(());
                say(self.window, &text, kind);
            }
        }
    }

    fn idle(&self, status: &str) {
        self.doing.set(Doing::Nothing);
        self.text(STATUS, status);
        self.update();
    }

    /// Shows the drives there are now. The chosen one stays chosen if it is still there; none is ever
    /// chosen for the user.
    fn list(&self, found: Result<Vec<Found>, String>) {
        let chosen = self.chosen();
        let (found, problem) = match found {
            Ok(f) => (f, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        if problem.is_none() && *self.drives.borrow() == found && !found.is_empty() {
            return;
        }
        self.send(DRIVES, LIST_CLEAR, 0, 0);
        for d in &found {
            let line = wide(&d.to_string());
            self.send(DRIVES, LIST_ADD, 0, line.as_ptr() as isize);
        }
        if let Some(at) = found.iter().position(|d| Some(d) == chosen.as_ref()) {
            self.send(DRIVES, LIST_CHOOSE, at, 0);
        }
        *self.drives.borrow_mut() = found;
        self.update();
        if let Some(p) = problem {
            self.text(DRIVE, &p);
        }
    }

    /// The drive chosen in the list.
    fn chosen(&self) -> Option<Found> {
        // (-1 for none, which is no place in any list.)
        let at = usize::try_from(self.send(DRIVES, LIST_CHOSEN, 0, 0)).ok()?;
        self.drives.borrow().get(at).cloned()
    }

    /// The drive to write to, if everything is there to do it.
    fn ready(&self) -> Option<Found> {
        let ready = self.doing.get() == Doing::Nothing && self.image.borrow().is_some();
        self.chosen().filter(|d| ready && d.problem.is_none())
    }

    /// Which controls can be used now, and what is said of the drive.
    fn update(&self) {
        let idle = self.doing.get() == Doing::Nothing;
        for (id, on) in [(CHOOSE, idle), (DRIVES, idle), (WRITE, self.ready().is_some())] {
            // SAFETY: the control is ours.
            unsafe { EnableWindow(self.control(id), i32::from(on)) };
        }
        self.text(CLOSE, if self.doing.get() == Doing::Writing { "Stop" } else { "Close" });
        let about = match self.chosen() {
            Some(d) => d.problem.map(|p| format!("It can't be written to: {p}.")),
            None if self.drives.borrow().is_empty() => {
                Some("Put in a USB stick or a card, and it will appear here.".into())
            }
            None => Some("Choose the drive to write to. Everything on it will be lost.".into()),
        };
        self.text(DRIVE, &about.unwrap_or_default());
    }

    fn control(&self, id: u16) -> Handle {
        // SAFETY: the window is ours.
        unsafe { GetDlgItem(self.window, id.into()) }
    }

    fn send(&self, id: u16, message: u32, w: usize, l: isize) -> isize {
        // SAFETY: the window is ours, and the one message with an address in it (`LIST_ADD`) has a
        // text that ends in 0, which the list copies before this returns.
        unsafe { SendDlgItemMessageW(self.window, id.into(), message, w, l) }
    }

    fn text(&self, id: u16, text: &str) {
        let text = wide(text);
        // SAFETY: the window is ours; the text ends in 0 and is copied.
        unsafe { SetDlgItemTextW(self.window, id.into(), text.as_ptr()) };
    }

    fn bar(&self, percent: u64) {
        self.send(BAR, BAR_SET, percent as usize, 0);
    }
}

/// The window as Windows wants it described: a header, then each control with its kind, place and
/// text, all in 16-bit pieces, each control starting at a multiple of four bytes (hence `u32`).
/// Places are in "dialog units", a quarter of a letter's width and an eighth of its height, so the
/// window grows with the user's text size.
fn template() -> Vec<u32> {
    // Styles every control here has: it is in the window, and visible.
    const HERE: u32 = 0x5000_0000;
    // One that the Tab key stops at.
    const TAB: u32 = 0x0001_0000;
    // A text in which `&` is only an `&`.
    const TEXT: u32 = 0x80;
    // Windows' numbers for the oldest kinds of control; newer ones go by name.
    let (button, label, list) = (Ok(0x80), Ok(0x82), Ok(0x83));
    // An `&` in a label underlines the letter that, with Alt, goes to the control after it.
    type Kind = Result<u16, &'static str>;
    type Control = (u16, Kind, u32, [u16; 4], &'static str);
    let controls: [Control; 12] = [
        (0, label, 0, [7, 7, 200, 9], "Image:"),
        // Sunken, and with the middle of a long path left out.
        (PATH, label, TEXT | 0x1000 | 0x8000, [7, 18, 224, 12], ""),
        (CHOOSE, button, TAB, [237, 17, 56, 14], "&Choose…"),
        (IMAGE, label, TEXT, [7, 34, 286, 18], ""),
        (0, label, 0, [7, 56, 200, 9], "&Drive:"),
        // With a border and a scroll bar, any height, and telling us when one is chosen.
        (DRIVES, list, TAB | 0x0080_0000 | 0x0020_0000 | 0x100 | 0x1, [7, 67, 286, 52], ""),
        (DRIVE, label, TEXT, [7, 122, 286, 18], ""),
        (BAR, Err("msctls_progress32"), 0, [7, 145, 286, 10], ""),
        (STATUS, label, TEXT, [7, 159, 286, 26], ""),
        (PLAIN, label, TEXT, [7, 191, 168, 18], ""),
        (WRITE, button, TAB | 1, [181, 192, 53, 14], "&Write"),
        (CLOSE, button, TAB, [240, 192, 53, 14], "Close"),
    ];
    let mut out: Vec<u16> = Vec::new();
    let long = |out: &mut Vec<u16>, v: u32| out.extend([v as u16, (v >> 16) as u16]);
    // A window with a title, a cross and a way to minimise it, in the middle of the screen, and
    // with a font of its own.
    long(&mut out, 0x8000_0000 | 0x00C0_0000 | 0x0008_0000 | 0x0002_0000 | 0x800 | 0x80 | 0x40);
    long(&mut out, 0);
    out.push(controls.len() as u16);
    out.extend([0, 0, 300, 213]);
    // No menu, and the usual kind of window.
    out.extend([0, 0]);
    out.extend(wide(TITLE));
    out.push(9);
    out.extend(wide("Segoe UI"));
    for (id, kind, style, place, text) in controls {
        out.resize(out.len().next_multiple_of(2), 0);
        long(&mut out, HERE | style);
        long(&mut out, 0);
        out.extend(place);
        out.push(id);
        match kind {
            Ok(number) => out.extend([0xFFFF, number]),
            Err(name) => out.extend(wide(name)),
        }
        out.extend(wide(text));
        out.push(0);
    }
    out.resize(out.len().next_multiple_of(2), 0);
    out.chunks_exact(2).map(|p| u32::from(p[0]) | u32::from(p[1]) << 16).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::signed_image;
    use std::time::{Duration, Instant};

    #[link(name = "user32")]
    unsafe extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> Handle;
        fn GetWindow(window: Handle, which: u32) -> Handle;
        fn IsWindowEnabled(window: Handle) -> i32;
    }

    #[test]
    fn windows_structures_have_windows_sizes() {
        assert_eq!(size_of::<OpenFileName>(), 152);
    }

    /// Waits for `what` to be there.
    fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(t) = f() {
                return t;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "waited too long for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Our window, or the box on top of it: both have the same title, but the box belongs to the
    /// window.
    fn find(a_box: bool) -> Option<Handle> {
        let (class, title) = (wide("#32770"), wide(TITLE));
        // SAFETY: the texts end in 0. (4 asks for the owner, 6 for the active box over it.)
        unsafe {
            let first = FindWindowW(class.as_ptr(), title.as_ptr());
            if first == 0 {
                return None;
            }
            let owner = GetWindow(first, 4);
            let main = if owner == 0 { first } else { owner };
            if !a_box {
                return Some(main);
            }
            Some(GetWindow(main, 6)).filter(|b| *b != 0 && *b != main)
        }
    }

    fn enabled(window: Handle, id: u16) -> Option<()> {
        // SAFETY: a window that is gone is an error, not a fault.
        unsafe { IsWindowEnabled(GetDlgItem(window, id.into())) != 0 }.then_some(())
    }

    fn press(window: Handle, id: u16) {
        // SAFETY: as above.
        unsafe { PostMessageW(window, COMMAND, id.into(), 0) };
    }

    /// Keeps a picture of the screen, to be looked at by a person.
    fn picture(name: &str) {
        let Ok(folder) = std::env::var("PBR_WRITER_PICTURES") else { return };
        std::thread::sleep(Duration::from_millis(500));
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms, System.Drawing; \
             $s = [Windows.Forms.Screen]::PrimaryScreen.Bounds; \
             $b = New-Object Drawing.Bitmap $s.Width, $s.Height; \
             [Drawing.Graphics]::FromImage($b).CopyFromScreen(0, 0, 0, 0, $b.Size); \
             $b.Save('{folder}\\{name}.png')"
        );
        let done = std::process::Command::new("powershell").args(["-Command", &script]).status();
        assert!(done.unwrap().success());
    }

    fn the_disk() -> Result<Vec<Found>, String> {
        let var = |n| std::env::var(n).map_err(|e| format!("{n}: {e}"));
        Ok(vec![
            Found {
                path: r"\\.\PhysicalDrive63".into(),
                size: 4_000_000_000,
                model: "Pretend".into(),
                problem: Some("it is only here for the picture".into()),
            },
            Found {
                path: var("PBR_WRITER_DISK")?,
                size: var("PBR_WRITER_BYTES")?.parse().map_err(|_| "not a number")?,
                model: "The test's disk".into(),
                problem: None,
            },
        ])
    }

    /// The whole of it, as a person would do it, on the disk that `PBR_WRITER_DISK` names.
    #[test]
    #[ignore = "it overwrites the disk that PBR_WRITER_DISK names"]
    fn the_window_writes_a_disk() {
        let folder = std::env::temp_dir().join(format!("pbr-writer-window-{}", std::process::id()));
        let (image, keys) = signed_image(&folder);
        let setup = Setup { drives: the_disk, keys, image: Some(image) };
        let window = std::thread::spawn(move || show(setup));

        let main = until("the window", || find(false));
        until("the list", || enabled(main, DRIVES));
        assert_eq!(enabled(main, WRITE), None, "no drive is chosen for the user");
        let choose = |at| {
            // SAFETY: neither message has an address in it.
            unsafe { SendDlgItemMessageW(main, DRIVES.into(), LIST_CHOOSE, at, 0) };
            // A list says nothing when a program chooses, so this does.
            // SAFETY: as above.
            unsafe { PostMessageW(main, COMMAND, usize::from(DRIVES) | 1 << 16, 0) };
        };
        // (The drives come from another thread, so choosing may have to wait for them.)
        until("the second drive", || {
            choose(1);
            enabled(main, WRITE)
        });
        picture("ready");
        press(main, WRITE);
        let question = until("the question", || find(true));
        picture("question");
        press(question, YES as u16);
        let answer = until("the end", || find(true).filter(|b| *b != question));
        picture("done");
        press(answer, CLOSE);
        until("the window again", || enabled(main, WRITE));
        choose(0);
        until("a drive with a problem", || enabled(main, WRITE).is_none().then_some(()));
        picture("problem");
        press(main, CLOSE);
        window.join().unwrap().unwrap();

        let found = the_disk().unwrap().remove(1);
        let mut drive = OpenDrive::open(&found.path, found.size).unwrap();
        assert!(holds(&mut drive).starts_with("with partitions: "));
        let _ = std::fs::remove_dir_all(folder);
    }
}
