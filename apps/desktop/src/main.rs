// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The session's desktop (docs/design/0024-the-session-desktop.md, section 6): 1.3's desktop,
//! as an app. The session's sandbox manager starts it when the session has the screens, and
//! starts it again if it ends.
//!
//! It shows, through the display server (note 0022):
//! - on each screen a `Background` window with the wallpaper, Table Mountain at dusk, and on
//!   the main screen the app icons (a double click launches one);
//! - on the main screen a `Panel` along the bottom: the start button, a button for each window
//!   (click to focus it, again to minimise it), and the clock, in the user's time zone;
//! - the start menu (the start button, the Windows key or Ctrl+Esc), a popup of the panel: the
//!   user's name, every app that has windows and isn't hidden, then Restart and Shut down;
//! - a right click on a wallpaper opens a small menu with Screens…, a window for arranging the
//!   screens, scales, rotations, mirroring, the pointer and the tablets ([`screens_window`]), and
//!   Wallpaper…, a window for choosing the wallpaper ([`wallpaper_window`]).
//!
//! What it holds is little (note 0024, section 6): its window capability, with the `Desktop`
//! flag; its own folder, where it keeps `screens.txt`, the screens' arrangement; a `pbr.sandbox`
//! capability that may launch and stop apps and list them; and a `pbr.users` capability that may
//! only ask who the user is, their settings, and to restart or turn off. None of the user's
//! files: launching needs only the sandbox manager.
//!
//! The drawing and the arrangement file are `lib/desktop`, built and tested on the host; this is
//! the program around them. Each line it logs starts `desktop: `; the desktop boot's test runner
//! reads some of them (note 0026, section 6).

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use granite::endpoint::Endpoint;
use granite::interface::CallError;
use granite::lock::Lock;
use granite::time;
use pbr_desktop::arrange::{self, Request};
use pbr_desktop::clockmenu::{ClockInfo, ClockMenu};
use pbr_desktop::confirm::{self, Confirm, Notice, Power};
use pbr_desktop::icons::Icon;
use pbr_desktop::menu::{Choice, Item, StartMenu};
use pbr_desktop::screens::Arrangement;
use pbr_desktop::screens_window::{self, Pending, SETTLED, ScreensWindow};
use pbr_desktop::shortcuts::{self, Shortcut};
use pbr_desktop::taskbar::{self, Extra, Part, TaskButton, Taskbar};
use pbr_desktop::timezone_window::{self, TimezoneWindow};
use pbr_desktop::wallmenu::{WallItem, WallMenu};
use pbr_desktop::wallpaper_window::{self, WallpaperWindow};
use pbr_desktop::wallpapers::{self, Kind};
use pbr_desktop::{clock, wallpaper};
use pbr_draw::Damage;
use pbr_files::{Files, READ, READ_WRITE};
use pbr_interfaces::pbr_sandbox::{self as sandbox, Available};
use pbr_interfaces::pbr_users as users;
use pbr_interfaces::pbr_window::{ScreenPlace, WindowError, WindowInfo};
use pbr_sandstone::{App, Runtime, WindowId};
use pbr_window::{Connection, Event, PointerEvent, PointerKind, Win, WindowFlags, WindowKind};

granite::main!(main);

/// Where the sandbox manager gives it `pbr.sandbox` and `pbr.users` (note 0024, section 10).
const SANDBOX_ROLE: u32 = 1000;
const USERS_ROLE: u32 = 1001;
/// This app's name, for its own folder.
const NAME: &str = "desktop";
/// What `act` does to a window (`lib/compositor`'s `act`).
const ACT_FOCUS: u32 = 1;
const ACT_MINIMISE: u32 = 3;
/// A window menu choice (note 0022, section 10): the permissions viewer, or stopping the app.
const CHOICE_PERMISSIONS: u32 = 1;
const CHOICE_STOP: u32 = 2;
/// The edge a panel goes along, as `create`'s `at` gives it (`lib/compositor`: 1 top, 2
/// bottom, 3 left, 4 right).
const BOTTOM: i32 = 2;
/// The clock's timer. Sandstone numbers the timers of the apps it runs from 1, and the
/// question asked before Shut down runs here as one ([`confirm`]), so the desktop's own timer
/// is numbered far from them.
const CLOCK: u32 = 0x4000_0000;
/// How soon after the start menu is closed by a press elsewhere a press on the start button
/// counts as that same press (nanoseconds; the two arrive one after the other).
const DISMISS_NS: u64 = 250_000_000;
/// The bit the users service signals on this app's wake-up notification when where the files
/// are kept changes (`pbr.users`' `watch_system`): the start-up disk taken out, say.
const SYSTEM_CHANGED: u64 = 1 << 40;
/// The bit the users service signals when this user's settings change (`pbr.users`'
/// `watch_settings`, note 0034): a `set timezone` in the terminal, say.
const SETTINGS_CHANGED: u64 = 1 << 41;
/// The bit the photo's worker thread signals when it has made a photo wallpaper.
const PHOTO_MADE: u64 = 1 << 42;
/// What a screen shows while its photo is being made: the photo's sea and sky, more or less.
const PHOTO_WAITING: u32 = 0xFF5A_7A90;
/// Two clicks on the same icon within this long are a double click (nanoseconds).
const DOUBLE_CLICK: u64 = 500_000_000;
/// The start menu's heading: the theme's heading style, which sandstone's dialogs use too, so
/// the two always match (note 0023; Chris is still to choose it).
const HEADING: pbr_draw::TextStyle = pbr_sandstone::theme::HEADING;
/// The left button, and the right.
const LEFT: u16 = 1;
const RIGHT: u16 = 2;

/// Logs a line with the program's prefix.
macro_rules! say {
    ($($arg:tt)*) => {
        granite::info!("desktop: {}", format_args!($($arg)*))
    };
}

/// A screen's wallpaper window.
struct Background {
    screen: u32,
    win: Win,
    /// The photo, made to cover this window (note 0040, section 6): which wallpaper, its size,
    /// and the pixels. Made once, and again only when the size or the wallpaper changes.
    photo: Option<(&'static str, u32, u32, Vec<u32>)>,
    /// Its size in device pixels when last drawn.
    size: (u32, u32),
}

/// What the photo's thread makes: the pixels, or why not.
type Made = Result<Vec<u32>, pbr_desktop::photo::Error>;

/// A photo wallpaper being made on a thread of its own (note 0040, section 6). Decoding the
/// photo and shrinking it to a screen takes a moment on a fast machine and seconds on a slow
/// one; done here, between events, it would keep a click waiting, and the display server opens
/// a menu only within a second of the press that asked for it. One at a time, as the desktop's
/// budget holds one decoding.
struct PhotoJob {
    name: &'static str,
    width: u32,
    height: u32,
    /// Where the thread leaves what it made. `Arc` is a shared value counted by its owners, so
    /// the thread and the desktop can both hold it; the `Lock` lets one at a time look inside.
    made: Arc<Lock<Option<Made>>>,
    _thread: granite::thread::JoinHandle,
}

/// The start menu, while it is open.
struct Menu {
    win: Win,
    hovered: Option<Choice>,
}

/// The menu of a right click on the wallpaper, while it is open.
struct WallPopup {
    win: Win,
    hovered: Option<WallItem>,
}

/// The Screens window while it is open: a sandstone app run inside this one, as the question
/// before Shut down is, and what it last wrote to the log (so that only changes are written).
struct Arranging {
    rt: Runtime<ScreensWindow>,
    last: Vec<String>,
    views: u32,
}

/// The Wallpaper window while it is open, run as the Screens window is.
struct Choosing {
    rt: Runtime<WallpaperWindow>,
    last: Vec<String>,
    views: u32,
}

/// The Time zone window while it is open, run as the Wallpaper window is (note 0041).
struct Zoning {
    rt: Runtime<TimezoneWindow>,
    last: Vec<String>,
    views: u32,
}

/// What a click on the taskbar's clock opened, while it is open: the right-click menu with
/// Time zone…, or the left-click list of every clock's full text.
enum ClockPopup {
    Menu { win: Win, hovered: bool },
    Info { win: Win, lines: Vec<String> },
}

impl ClockPopup {
    fn win(&self) -> Win {
        match self {
            ClockPopup::Menu { win, .. } | ClockPopup::Info { win, .. } => *win,
        }
    }
}

struct Desktop {
    conn: Connection,
    sandbox: Option<sandbox::Client>,
    users: Option<users::Client>,
    files: Files,
    /// The user's display name, for the start menu.
    name: String,
    /// The time zone the clock shows (the `timezone` setting; UTC if there is none).
    timezone: pbr_tz::Zone,
    /// The extra clocks (the `clocks` setting), in order.
    clocks: Vec<pbr_tz::Zone>,
    /// The two settings as written, for the Time zone window.
    timezone_text: Option<String>,
    clocks_text: Vec<String>,
    /// The `wallpaper` setting (none: the default, the photo).
    wallpaper: Option<String>,
    /// The Welcome window hasn't been answered: it is opened at start.
    welcome: bool,
    /// The apps the start menu and the icons list.
    apps: Vec<Available>,
    /// The screens, as the display server last said.
    screens: Vec<ScreenPlace>,
    backgrounds: Vec<Background>,
    /// Wallpapers configured but not yet drawn. Drawing one takes long on a slow machine (a
    /// whole screen, at 2x four times the pixels), so it waits until no events are queued:
    /// a start-menu key behind it would otherwise be handled after its serial had expired,
    /// and the display server would refuse the menu (`Window(BadSerial)`).
    undrawn: Vec<Win>,
    /// The users service has been told that the user can work (`pbr.users`, `ready`).
    said_ready: bool,
    /// The question asked before Shut down or Restart, while its window is open: a small
    /// sandstone app run inside this one ([`confirm`]), and whether its button's place has been
    /// written to the log yet (for the desktop boot's runner).
    asking: Option<(Runtime<Confirm>, bool)>,
    /// The notice about the start-up disk last shown (note 0030, section 8), so it is shown
    /// once (and again only if a removed disk's notice is closed).
    noticed: Option<Notice>,
    /// The Screens window, while it is open (one at a time).
    arranging: Option<Arranging>,
    /// The Wallpaper window, while it is open (one at a time).
    choosing: Option<Choosing>,
    /// The Time zone window, while it is open (one at a time).
    zoning: Option<Zoning>,
    /// The popup a click on the clock opened.
    clock_popup: Option<ClockPopup>,
    /// When the display server last closed the clock's popup itself, as `menu_dismissed`
    /// does for the start menu: the press on the clock that closed it doesn't open it again.
    clock_dismissed: Option<u64>,
    /// The taskbar, and the screen it is on.
    panel: Option<(u32, Win)>,
    menu: Option<Menu>,
    /// The right-click menu on a wallpaper.
    wall_menu: Option<WallPopup>,
    /// The windows for the taskbar, and each app's icon by its number.
    windows: Vec<WindowInfo>,
    icons: Vec<(u32, Icon)>,
    /// The selected icon, and the last click on one: (which, when).
    selected: Option<usize>,
    last_click: Option<(usize, u64)>,
    /// When the display server last closed the start menu because of a press elsewhere
    /// (`time::now`). A press on the start button closes it that way first; without this, the
    /// same press would then open it again.
    menu_dismissed: Option<u64>,
    /// What the taskbar's clocks last showed, as written to the log.
    clock_said: String,
    /// The extra clocks didn't fit, and are in the main clock's list instead (last logged).
    extras_folded: bool,
    /// The photo wallpaper being made, if one is.
    photo_job: Option<PhotoJob>,
}

impl Arranging {
    /// Writes what the Screens window shows to the log when it has changed, for the desktop
    /// boot's test runner: each widget as the other sandstone apps' test boots do, and what
    /// the choices come to.
    fn report(&mut self) {
        let mut lines = Vec::new();
        for (id, win) in self.rt.windows() {
            lines.push(format!("window {} is {}", id.0, win.number()));
            for d in self.rt.describe(id) {
                lines.push(format!("widget {} {}", id.0, d.line()));
            }
        }
        lines.extend(self.rt.app().plan_lines());
        if lines != self.last {
            self.views += 1;
            say!("screens view {}", self.views);
            for l in &lines {
                say!("screens {l}");
            }
            say!("screens view {} done", self.views);
            self.last = lines;
        }
    }
}

impl Choosing {
    /// Writes what the Wallpaper window shows to the log when it has changed, as the Screens
    /// window does, for the desktop boot's test runner.
    fn report(&mut self) {
        let mut lines = Vec::new();
        for (id, win) in self.rt.windows() {
            lines.push(format!("window {} is {}", id.0, win.number()));
            for d in self.rt.describe(id) {
                lines.push(format!("widget {} {}", id.0, d.line()));
            }
        }
        lines.extend(self.rt.app().lines());
        if lines != self.last {
            self.views += 1;
            say!("wallpaper view {}", self.views);
            for l in &lines {
                say!("wallpaper {l}");
            }
            say!("wallpaper view {} done", self.views);
            self.last = lines;
        }
    }
}

impl Zoning {
    /// Writes what the Time zone window shows to the log when it has changed, as the Wallpaper
    /// window does, for the desktop boot's test runner.
    fn report(&mut self) {
        let mut lines = Vec::new();
        for (id, win) in self.rt.windows() {
            lines.push(format!("window {} is {}", id.0, win.number()));
            for d in self.rt.describe(id) {
                lines.push(format!("widget {} {}", id.0, d.line()));
            }
        }
        lines.extend(self.rt.app().lines());
        if lines != self.last {
            self.views += 1;
            say!("timezone view {}", self.views);
            for l in &lines {
                say!("timezone {l}");
            }
            say!("timezone view {} done", self.views);
            self.last = lines;
        }
    }
}

/// The window an event is for, if it is for one.
fn window_of(event: &Event) -> Option<Win> {
    match event {
        Event::Configure { window, .. } | Event::CloseRequested { window } => Some(*window),
        Event::Pointer(p) => Some(p.window),
        Event::Key(k) => Some(k.window),
        _ => None,
    }
}

/// What a refusal from the display server comes to, in words.
fn refusal(e: &CallError<WindowError>) -> String {
    match e {
        CallError::Service(w) => String::from(arrange::refusal(w)),
        other => format!("{other}"),
    }
}

fn main(mut start: granite::Start) -> i32 {
    let conn = match Connection::from_start(&mut start) {
        Ok(c) => c,
        Err(e) => {
            say!("can't reach the display server: {e:?}");
            return 2;
        }
    };
    let sandbox = start.take(SANDBOX_ROLE).map(|h| {
        let mut c = sandbox::Client::new(Endpoint(h));
        c.set_timeout_ms(10_000);
        c
    });
    let users = start.take(USERS_ROLE).map(|h| {
        let mut c = users::Client::new(Endpoint(h));
        c.set_timeout_ms(60_000);
        c
    });
    let files = Files::from_start(&mut start);
    let mut d = Desktop {
        conn,
        sandbox,
        users,
        files,
        name: String::new(),
        timezone: pbr_tz::utc(),
        clocks: Vec::new(),
        timezone_text: None,
        clocks_text: Vec::new(),
        wallpaper: None,
        welcome: false,
        apps: Vec::new(),
        screens: Vec::new(),
        backgrounds: Vec::new(),
        undrawn: Vec::new(),
        said_ready: false,
        asking: None,
        noticed: None,
        arranging: None,
        choosing: None,
        zoning: None,
        clock_popup: None,
        clock_dismissed: None,
        panel: None,
        menu: None,
        wall_menu: None,
        windows: Vec::new(),
        icons: Vec::new(),
        selected: None,
        last_click: None,
        menu_dismissed: None,
        clock_said: String::new(),
        extras_folded: false,
        photo_job: None,
    };
    d.who();
    d.find_apps();
    d.arrange();
    d.make_windows();
    d.say_icons();
    d.tick();
    d.watch_system();
    d.watch_settings();
    say!("ready, {} apps, {} screens.", d.apps.len(), d.screens.len());
    d.check_system();
    // The Welcome window, until the user has answered it (note 0024, section 6a).
    if d.welcome && d.apps.iter().any(|a| a.app == "welcome") {
        d.launch("welcome");
    }
    if d.screens.is_empty() {
        d.say_ready();
    }
    let mut code = 0;
    loop {
        // With wallpapers waiting, only look for events; when there are none, draw one
        // wallpaper and look again, so that input is never kept waiting behind more than one.
        let deadline = if d.undrawn.is_empty() { time::FOREVER } else { time::NOW };
        let Some(event) = d.conn.next_event(deadline) else {
            if !d.undrawn.is_empty() {
                let win = d.undrawn.remove(0);
                d.draw_background(win);
            }
            d.say_ready();
            continue;
        };
        // What happens in the question's window is the question's.
        let event = match d.for_question(event) {
            Some(e) => e,
            None => continue,
        };
        let event = match d.for_screens(event) {
            Some(e) => e,
            None => continue,
        };
        let event = match d.for_wallpapers(event) {
            Some(e) => e,
            None => continue,
        };
        let event = match d.for_timezone(event) {
            Some(e) => e,
            None => continue,
        };
        if !d.handle(event, &mut code) {
            break;
        }
    }
    code
}

impl Desktop {
    /// Once every screen has its first picture, says that the user can work: until then, a new
    /// version of the system hasn't shown that it starts (note 0042, Changes).
    fn say_ready(&mut self) {
        if self.said_ready || !self.undrawn.is_empty() {
            return;
        }
        self.said_ready = true;
        if let Some(u) = &self.users
            && let Err(e) = u.ready()
        {
            say!("saying it is ready: {e}");
        }
    }

    /// Who the user is, their time zone, and whether the Welcome window is still to be
    /// answered.
    fn who(&mut self) {
        let Some(u) = &self.users else { return };
        match u.whoami() {
            Ok(user) => self.name = user.display,
            Err(e) => say!("whoami: {e}"),
        }
        if let Ok(list) = u.settings() {
            self.read_clock_settings(&list);
            self.wallpaper = list
                .iter()
                .find(|s| s.key == pbr_manifest::settings::WALLPAPER)
                .map(|s| s.value.clone());
            use pbr_manifest::settings::{WELCOME, WELCOME_DONE};
            self.welcome = !list.iter().any(|s| s.key == WELCOME && s.value == WELCOME_DONE);
        }
    }

    /// The apps the start menu lists: those that have windows and aren't hidden.
    fn find_apps(&mut self) {
        let Some(s) = &self.sandbox else { return };
        match s.apps() {
            Ok(list) => self.apps = list.into_iter().filter(|a| a.windows && !a.hidden).collect(),
            Err(e) => say!("listing the apps: {e}"),
        }
    }

    // ---- The screens ---------------------------------------------------------------------

    /// Asks where the screens are, and arranges them as `screens.txt` says, if it says
    /// anything about them.
    fn arrange(&mut self) {
        self.screens = match self.conn.client().screens() {
            Ok(s) => s,
            Err(e) => {
                say!("asking for the screens: {e}");
                return;
            }
        };
        for s in &self.screens {
            say!("screen {} is \"{}\".", s.screen, s.identity);
        }
        let Some(saved) = self.saved_arrangement() else { return };
        if let Some(new) = saved.apply(&self.screens) {
            match self.conn.client().arrange(&new) {
                Ok(()) => {
                    say!("arranged {} screens from screens.txt.", new.len());
                    if let Ok(s) = self.conn.client().screens() {
                        self.screens = s;
                    }
                }
                Err(e) => say!("the display server refused screens.txt's arrangement: {e}"),
            }
        }
        self.apply_pointer(&saved);
    }

    /// The pointer's speed and the tablets' ties from `screens.txt`, if it says anything about
    /// them. A tie to a screen that isn't there is left out (it is tied again when the screen
    /// comes back: this is asked again whenever the screens change).
    fn apply_pointer(&mut self, saved: &Arrangement) {
        if saved.speed.is_none() && saved.tablets.is_empty() {
            return;
        }
        let speed = saved
            .speed
            .unwrap_or(arrange::SPEED_DEFAULT)
            .clamp(arrange::SPEED_MIN, arrange::SPEED_MAX);
        let ties = Request {
            places: Vec::new(),
            speed,
            ties: saved.tablets.iter().map(|(n, s)| (n.clone(), Some(s.clone()))).collect(),
        }
        .wire_ties(&self.screens);
        match self.conn.client().pointer(speed, &ties) {
            Ok(()) => say!("pointer speed {speed}, {} tablets tied, from screens.txt.", ties.len()),
            Err(e) => say!("the display server refused screens.txt's pointer: {e}"),
        }
    }

    /// `screens.txt` from its own folder, if it is there and can be read.
    fn saved_arrangement(&self) -> Option<Arrangement> {
        let path = format!("{}/screens.txt", Files::data_folder(NAME));
        let f = self.files.open(&path, READ).ok()?;
        let size = f.info().ok()?.size;
        if size > pbr_desktop::screens::MAX_SIZE as u64 {
            say!("screens.txt is too big; ignored.");
            return None;
        }
        let text = f.read_all().ok()?;
        match Arrangement::parse(&text) {
            Ok(a) => Some(a),
            Err((e, line)) => {
                say!("screens.txt is ignored: {e:?} on line {line}.");
                None
            }
        }
    }

    /// The screens in the space (not mirroring another), and the main one.
    fn shown(&self) -> impl Iterator<Item = &ScreenPlace> {
        self.screens.iter().filter(|s| s.mirrors == 0)
    }

    fn main_screen(&self) -> Option<&ScreenPlace> {
        self.shown().find(|s| s.main).or_else(|| self.shown().next())
    }

    /// Makes a wallpaper for each screen that hasn't one and the taskbar on the main screen,
    /// and closes those whose screen has gone (or now mirrors another).
    fn make_windows(&mut self) {
        let shown: Vec<(u32, u32, u32)> =
            self.shown().map(|s| (s.screen, s.size.width, s.size.height)).collect();
        let gone: Vec<Win> = self
            .backgrounds
            .iter()
            .filter(|b| !shown.iter().any(|(n, ..)| *n == b.screen))
            .map(|b| b.win)
            .collect();
        for w in gone {
            let _ = self.conn.destroy(w);
            self.backgrounds.retain(|b| b.win != w);
            self.undrawn.retain(|u| *u != w);
        }
        for (screen, w, h) in shown {
            if self.backgrounds.iter().any(|b| b.screen == screen) {
                continue;
            }
            let at = (screen as i32, 0);
            match self.conn.create_child(
                WindowKind::Background,
                Win(0),
                "Desktop",
                (w.max(1), h.max(1)),
                WindowFlags::default(),
                at,
                0,
            ) {
                Ok(win) => {
                    self.backgrounds.push(Background { screen, win, photo: None, size: (0, 0) })
                }
                Err(e) => say!("a wallpaper for screen {screen}: {e:?}"),
            }
        }
        // The taskbar belongs on the main screen.
        let main = self.main_screen().map(|s| (s.screen, s.size.width));
        if let Some((screen, _)) = self.panel
            && main.is_none_or(|(m, _)| m != screen)
        {
            self.close_menu();
            if let Some((_, w)) = self.panel.take() {
                let _ = self.conn.destroy(w);
            }
        }
        if self.panel.is_none()
            && let Some((screen, width)) = main
        {
            match self.conn.create_child(
                WindowKind::Panel,
                Win(0),
                "Taskbar",
                (width.max(1), taskbar::HEIGHT as u32),
                WindowFlags::default(),
                (screen as i32, BOTTOM),
                0,
            ) {
                Ok(win) => self.panel = Some((screen, win)),
                Err(e) => say!("the taskbar: {e:?}"),
            }
        }
    }

    // ---- Drawing -------------------------------------------------------------------------

    /// The usable height of the main screen, above the taskbar.
    fn usable_height(&self) -> i32 {
        self.main_screen().map_or(0, |s| s.size.height as i32 - taskbar::HEIGHT)
    }

    fn draw_background(&mut self, win: Win) {
        let Some(screen) = self.backgrounds.iter().find(|b| b.win == win).map(|b| b.screen) else {
            return;
        };
        let main = self.main_screen().map(|s| s.screen) == Some(screen);
        let height = self.usable_height();
        let labels: Vec<(Icon, String)> = if main {
            self.apps.iter().map(|a| (Icon::from_name(&a.icon), a.title.clone())).collect()
        } else {
            Vec::new()
        };
        let selected = self.selected;
        let chosen = wallpapers::named(self.wallpaper.as_deref());
        let Some(bg) = self.backgrounds.iter_mut().find(|b| b.win == win) else { return };
        let photo = &mut bg.photo;
        // The size a photo is still needed at, found while drawing.
        let mut needed = None;
        let mut size = bg.size;
        let r = self.conn.draw(win, |canvas| {
            let scale = canvas.scale();
            let (pixels, w, h, stride) = canvas.whole();
            size = (w, h);
            match chosen.kind {
                Kind::Drawn => wallpaper::draw(pixels, w, h, stride, scale),
                Kind::Photo(p) => {
                    let made = photo
                        .as_ref()
                        .is_some_and(|(n, pw, ph, _)| *n == chosen.name && (*pw, *ph) == (w, h));
                    match photo {
                        Some((_, _, _, px)) if made => {
                            for (row, src) in px.chunks_exact(w as usize).enumerate() {
                                let at = row * stride as usize;
                                pixels[at..at + w as usize].copy_from_slice(src);
                            }
                        }
                        // A photo that couldn't be made: the drawn wallpaper instead.
                        Some((name, 0, 0, _)) if *name == chosen.name => {
                            wallpaper::draw(pixels, w, h, stride, scale)
                        }
                        _ => {
                            for row in pixels.chunks_mut(stride as usize).take(h as usize) {
                                row[..w as usize].fill(PHOTO_WAITING);
                            }
                            needed = Some((p, w, h));
                        }
                    }
                }
            }
            let list: Vec<Shortcut<'_>> =
                labels.iter().map(|(icon, label)| Shortcut { icon: *icon, label }).collect();
            shortcuts::draw(canvas, &list, selected, height);
            Damage::new()
        });
        bg.size = size;
        if let Err(e) = r {
            say!("drawing a wallpaper: {e:?}");
        }
        if let Some((p, w, h)) = needed {
            self.make_photo(chosen.name, p, w, h);
        }
    }

    /// Starts making `photo` at `width` x `height` on a thread, unless one is being made
    /// already (when it is done, the screens still waiting ask again).
    fn make_photo(
        &mut self,
        name: &'static str,
        photo: pbr_desktop::photo::Photo,
        width: u32,
        height: u32,
    ) {
        if self.photo_job.is_some() {
            return;
        }
        let Some(notifier) = self.conn.notifier().ok() else {
            say!("the photo wallpaper: no way to hear when it is made");
            return;
        };
        let made = Arc::new(Lock::new(None));
        let theirs = made.clone();
        // `move` gives the closure its own copies of what it uses, for the other thread.
        let thread = granite::thread::spawn(move || {
            let result = pbr_desktop::photo::cover(&photo, width, height);
            *theirs.lock() = Some(result);
            let _ = notifier.signal(PHOTO_MADE);
        });
        match thread {
            Ok(t) => self.photo_job = Some(PhotoJob { name, width, height, made, _thread: t }),
            Err(e) => say!("the photo wallpaper: a thread: {e:?}"),
        }
    }

    /// The photo's thread is done: every screen of that size takes the photo (or, if it
    /// couldn't be made, a mark that it can't), and the screens are drawn again.
    fn photo_made(&mut self) {
        let Some(job) = self.photo_job.take() else { return };
        let Some(result) = job.made.lock().take() else {
            // Not finished after all (a signal left from before): keep waiting.
            self.photo_job = Some(job);
            return;
        };
        let cover = match result {
            Ok(px) => (job.name, job.width, job.height, px),
            Err(e) => {
                say!("the photo wallpaper: {e:?}; drawing Table Mountain at dusk");
                (job.name, 0, 0, Vec::new())
            }
        };
        // Only screens of its size take it (a copy each): one of another size keeps what it
        // has, and asks for its own when drawn.
        for bg in &mut self.backgrounds {
            let fits = bg.size == (cover.1, cover.2) || cover.1 == 0;
            let has = bg
                .photo
                .as_ref()
                .is_some_and(|(n, w, h, _)| (*n, *w, *h) == (cover.0, cover.1, cover.2));
            if fits && !has {
                bg.photo = Some((cover.0, cover.1, cover.2, cover.3.clone()));
            }
        }
        for bg in &self.backgrounds {
            if !self.undrawn.contains(&bg.win) {
                self.undrawn.push(bg.win);
            }
        }
    }

    /// The taskbar's buttons, for the windows there are: (icon, title, the window).
    fn buttons(&self) -> Vec<(Icon, String, WindowInfo)> {
        self.windows
            .iter()
            .map(|w| {
                let icon =
                    self.icons.iter().find(|(a, _)| *a == w.app).map_or(Icon::App, |(_, i)| *i);
                (icon, w.title.clone(), w.clone())
            })
            .collect()
    }

    fn taskbar_width(&self) -> i32 {
        let screen = self.panel.map(|(s, _)| s);
        self.screens.iter().find(|s| Some(s.screen) == screen).map_or(0, |s| s.size.width as i32)
    }

    /// The height of the screen the taskbar is on, in logical pixels.
    fn taskbar_screen_height(&self) -> i32 {
        let screen = self.panel.map(|(s, _)| s);
        self.screens.iter().find(|s| Some(s.screen) == screen).map_or(0, |s| s.size.height as i32)
    }

    fn draw_panel(&mut self) {
        let Some((_, win)) = self.panel else { return };
        let now = time::wall_seconds();
        let shown = clock::local(now, &self.timezone);
        let (time, date) = (shown.time.as_str(), shown.date.as_str());
        let extra_shown: Vec<(String, clock::Shown)> =
            self.clocks.iter().map(|z| (clock::label(z), clock::local(now, z))).collect();
        let extras: Vec<Extra<'_>> =
            extra_shown.iter().map(|(label, s)| Extra { label, time: &s.time }).collect();
        // For the desktop boot's runner, which checks the clock shows the time. The extra
        // clocks are said on lines of their own, and whether they fit.
        let said = self.clocks_said(&shown, &extra_shown);
        if said != self.clock_said {
            say!("clock {} {} {}", shown.time, shown.date, shown.abbreviation);
            for (label, s) in &extra_shown {
                say!("extra clock {label} {} {}", s.time, s.abbreviation);
            }
            self.clock_said = said;
        }
        let width = self.taskbar_width();
        let start_open = self.menu.is_some();
        let made = self.buttons();
        let buttons: Vec<TaskButton<'_>> = made
            .iter()
            .map(|(icon, title, w)| TaskButton {
                icon: *icon,
                title,
                focused: w.focused,
                minimised: w.minimised,
                attention: w.attention,
                not_responding: w.not_responding,
            })
            .collect();
        let bar = Taskbar { width, start_open, buttons: &buttons, time, date, extras: &extras };
        let folded = !extras.is_empty() && !bar.extras_shown();
        if folded != self.extras_folded {
            self.extras_folded = folded;
            say!("extra clocks {}", if folded { "folded into the clock's hover" } else { "shown" });
        }
        let r = self.conn.draw(win, |canvas| {
            bar.draw(canvas);
            Damage::new()
        });
        if let Err(e) = r {
            say!("drawing the taskbar: {e:?}");
        }
    }

    fn menu_items(&self) -> Vec<(Icon, String)> {
        self.apps.iter().map(|a| (Icon::from_name(&a.icon), a.title.clone())).collect()
    }

    fn draw_menu(&mut self) {
        let Some(m) = &self.menu else { return };
        let (win, hovered) = (m.win, m.hovered);
        let made = self.menu_items();
        let items: Vec<Item<'_>> =
            made.iter().map(|(icon, label)| Item { icon: *icon, label }).collect();
        let menu = StartMenu { heading: &self.name, style: HEADING, apps: &items, hovered };
        let r = self.conn.draw(win, |canvas| {
            menu.draw(canvas);
            Damage::new()
        });
        if let Err(e) = r {
            say!("drawing the start menu: {e:?}");
        }
    }

    /// The extra clocks' labels and times, as the taskbar draws them.
    fn extra_texts(&self) -> Vec<(String, String)> {
        let now = time::wall_seconds();
        self.clocks.iter().map(|z| (clock::label(z), clock::local(now, z).time)).collect()
    }

    /// Everything the clocks show, as one line to tell whether it has changed.
    fn clocks_said(&self, main: &clock::Shown, extras: &[(String, clock::Shown)]) -> String {
        let mut said = format!("{} {} {}", main.time, main.date, main.abbreviation);
        for (label, s) in extras {
            said.push_str(&format!("|{label} {} {}", s.time, s.abbreviation));
        }
        said
    }

    /// Redraws the clocks when what they show has changed, and sets the timer again for the
    /// earliest moment any of them shows a new minute: the next whole minute, a change of summer
    /// time, or a Mars clock's own minute (note 0041, decision 4). Nothing polls. A change of
    /// time zone comes as [`SETTINGS_CHANGED`] instead, which ends here too.
    fn tick(&mut self) {
        let now = time::wall_seconds();
        let main = clock::local(now, &self.timezone);
        let extras: Vec<(String, clock::Shown)> =
            self.clocks.iter().map(|z| (clock::label(z), clock::local(now, z))).collect();
        if self.clocks_said(&main, &extras) != self.clock_said {
            self.draw_panel();
        }
        let zones: Vec<pbr_tz::Zone> =
            core::iter::once(self.timezone).chain(self.clocks.iter().copied()).collect();
        // Seconds from now; at least one, so a clock that is a moment early isn't asked again
        // at once. (`next_change` is always later than `now`.)
        let at = clock::next_change(now, &zones).unwrap_or(i64::MAX);
        let seconds = u64::try_from(at).unwrap_or(0).saturating_sub(now).max(1);
        self.conn.set_timer(CLOCK, time::after_ms(seconds.saturating_mul(1000)));
    }

    /// The user's settings changed: the time zone is read again, and the clock redrawn if it
    /// now says something else.
    fn settings_changed(&mut self) {
        if let Some(u) = &self.users
            && let Ok(list) = u.settings()
        {
            self.read_clock_settings(&list);
            let wallpaper = list
                .iter()
                .find(|s| s.key == pbr_manifest::settings::WALLPAPER)
                .map(|s| s.value.clone());
            if wallpaper != self.wallpaper {
                self.wallpaper = wallpaper;
                self.redraw_backgrounds();
            }
        }
        self.tell_timezone_window();
        self.tick();
    }

    /// Reads `timezone` and `clocks` from the user's settings (through `pbr_tz::setting`, which
    /// understands a place's name and a fixed offset alike; a value it doesn't know is as if
    /// there were none, which is UTC and no extra clocks). `clocks` is zone names separated by
    /// spaces.
    fn read_clock_settings(&mut self, list: &[users::Setting]) {
        use pbr_manifest::settings::{CLOCKS, MAX_CLOCKS, TIMEZONE};
        let value = |key: &str| list.iter().find(|s| s.key == key).map(|s| s.value.clone());
        self.timezone_text = value(TIMEZONE);
        self.timezone =
            self.timezone_text.as_deref().and_then(pbr_tz::setting).unwrap_or_else(pbr_tz::utc);
        self.clocks_text =
            value(CLOCKS).map(|v| v.split(' ').map(String::from).collect()).unwrap_or_default();
        self.clocks =
            self.clocks_text.iter().filter_map(|c| pbr_tz::clock(c)).take(MAX_CLOCKS).collect();
    }

    /// Asks the users service to signal [`SETTINGS_CHANGED`] when this user's settings change
    /// (note 0034).
    fn watch_settings(&mut self) {
        let Some(u) = &self.users else { return };
        let r =
            self.conn.notifier_to_send().map_err(|e| alloc::format!("{e:?}")).and_then(|n| {
                u.watch_settings(n, SETTINGS_CHANGED).map_err(|e| alloc::format!("{e}"))
            });
        if let Err(e) = r {
            say!("can't watch the settings: {e}");
        }
    }

    // ---- The start menu ------------------------------------------------------------------

    /// Opens the start menu over the taskbar, with the serial of the key or click that asked
    /// for it (a popup needs one), or closes it if it is open.
    fn toggle_menu(&mut self, serial: u32) {
        if self.menu.is_some() {
            self.close_menu();
            return;
        }
        self.close_wall_menu();
        let Some((_, panel)) = self.panel else { return };
        let made = self.menu_items();
        let items: Vec<Item<'_>> =
            made.iter().map(|(icon, label)| Item { icon: *icon, label }).collect();
        let menu = StartMenu { heading: &self.name, style: HEADING, apps: &items, hovered: None };
        let (w, h) = menu.size();
        // 1.3 put it 4 pixels from the left, just above the taskbar.
        let at = (4, -h);
        match self.conn.create_child(
            WindowKind::Popup,
            panel,
            "Start",
            (w as u32, h as u32),
            WindowFlags::default(),
            at,
            serial,
        ) {
            Ok(win) => {
                self.menu = Some(Menu { win, hovered: None });
                say!("start menu open, {} apps.", self.apps.len());
                self.say_menu_places(&menu, at);
                self.draw_panel();
            }
            Err(e) => say!("the start menu: {e:?}"),
        }
    }

    /// Says where each choice of the start menu is on the screens (the middle of its row), for
    /// the desktop boot's test runner, which clicks them.
    fn say_menu_places(&self, menu: &StartMenu<'_>, at: (i32, i32)) {
        let Some(main) = self.main_screen() else { return };
        let (w, h) = menu.size();
        let top = main.y + main.size.height as i32 - taskbar::HEIGHT + at.1;
        let x = main.x + at.0 + w * 2 / 3;
        let mut y = 0;
        while y < h {
            let Some(choice) = menu.choice_at(w * 2 / 3, y) else {
                y += 1;
                continue;
            };
            let first = y;
            while y < h && menu.choice_at(w * 2 / 3, y) == Some(choice) {
                y += 1;
            }
            let what = match choice {
                Choice::App(i) => self.apps.get(i).map_or("?", |a| a.app.as_str()),
                Choice::Restart => "Restart",
                Choice::ShutDown => "Shut down",
            };
            say!("menu {what} at {x},{}", top + (first + y) / 2);
        }
    }

    fn close_menu(&mut self) {
        if let Some(m) = self.menu.take() {
            let _ = self.conn.destroy(m.win);
            say!("start menu closed.");
            self.draw_panel();
        }
    }

    fn choose(&mut self, choice: Choice) {
        self.close_menu();
        match choice {
            Choice::App(i) => {
                if let Some(app) = self.apps.get(i).map(|a| a.app.clone()) {
                    self.launch(&app);
                }
            }
            Choice::Restart => self.ask(Power::Restart),
            Choice::ShutDown => self.ask(Power::ShutDown),
        }
    }

    // ---- Asking before Shut down and Restart -------------------------------------------

    /// Opens the question for `power` (note 0024, section 7): only its button goes on. One at a
    /// time: choosing again while it is open does nothing more.
    fn ask(&mut self, power: Power) {
        if self.asking.is_some() {
            return;
        }
        if self.open_question(Confirm::new(power)) {
            say!("asking: {}?", power.verb());
        } else {
            // Without the question there is no going on: nothing is turned off unasked.
            say!("couldn't ask before {}.", power.verb());
        }
    }

    /// Opens `question`'s window and gives it the keyboard. Answers whether it opened.
    fn open_question(&mut self, question: Confirm) -> bool {
        let mut rt = Runtime::new(question, confirm::settings());
        if !rt.open(&mut self.conn) {
            return false;
        }
        if let Some((_, win)) = rt.windows().first().copied() {
            let title = rt.app().title();
            self.give_keyboard(win, &title);
        }
        self.asking = Some((rt, false));
        true
    }

    // ---- Where the files are kept (note 0030, section 8) --------------------------------

    /// Asks the users service to signal [`SYSTEM_CHANGED`] when where the files are kept
    /// changes.
    fn watch_system(&mut self) {
        let Some(u) = &self.users else { return };
        let r = self
            .conn
            .notifier_to_send()
            .map_err(|e| alloc::format!("{e:?}"))
            .and_then(|n| u.watch_system(n, SYSTEM_CHANGED).map_err(|e| alloc::format!("{e}")));
        if let Err(e) = r {
            say!("can't watch the system disk: {e}");
        }
    }

    /// Shows a notice if the start-up disk was taken out, or two disks look like it: over
    /// everything, in place of any question, offering Restart.
    fn check_system(&mut self) {
        let Some(u) = &self.users else { return };
        let notice = match u.system() {
            Ok(users::SystemState::SystemDiskGone) => Notice::DiskRemoved,
            Ok(users::SystemState::TwoBootDisks) => Notice::TwoBootDisks,
            Ok(_) => return,
            Err(e) => {
                say!("asking where the files are kept: {e}");
                return;
            }
        };
        if self.noticed == Some(notice) {
            return;
        }
        self.show_notice(notice);
    }

    fn show_notice(&mut self, notice: Notice) {
        if let Some((rt, _)) = self.asking.take() {
            for (_, win) in rt.windows() {
                let _ = self.conn.destroy(win);
            }
        }
        self.close_menu();
        self.noticed = Some(notice);
        let title = Confirm::notice(notice).title();
        if self.open_question(Confirm::notice(notice)) {
            say!("notice: {title}");
        } else {
            say!("couldn't show the notice: {title}");
        }
    }

    /// Gives `event` to the question if it is for the question's window, and deals with its
    /// answer; returns the event if it is the desktop's.
    fn for_question(&mut self, event: Event) -> Option<Event> {
        let Some((rt, _)) = &mut self.asking else { return Some(event) };
        let window = window_of(&event);
        // Events lost in the ring: both draw everything again.
        if let Event::Lost(_) = event {
            rt.handle(&mut self.conn, event);
            return Some(event);
        }
        let ours = window.is_some_and(|w| rt.windows().iter().any(|(_, win)| *win == w));
        if !ours {
            return Some(event);
        }
        rt.handle(&mut self.conn, event);
        let Some((rt, placed)) = &mut self.asking else { return None };
        for line in rt.app_mut().take_log() {
            say!("{line}");
        }
        // Where its button is, from the window's corner, once it is laid out: the runner
        // clicks it there.
        if !*placed
            && let Some(d) =
                rt.describe(WindowId::MAIN).into_iter().find(|d| d.key.as_deref() == Some("yes"))
        {
            let (x, y) = (d.rect.x + d.rect.width / 2, d.rect.y + d.rect.height / 2);
            say!("question button at {x},{y}");
            *placed = true;
        }
        if rt.finished() {
            let (rt, _) = self.asking.take()?;
            for (_, win) in rt.windows() {
                let _ = self.conn.destroy(win);
            }
            let power = rt.app().power();
            let notice = rt.app().notice_of();
            match rt.app().answer() {
                Some(true) => self.power(power == Power::Restart),
                Some(false) => {}
                // With the start-up disk gone there is nothing to do but restart: closed, the
                // notice comes back.
                None if notice == Some(Notice::DiskRemoved) => {
                    self.show_notice(Notice::DiskRemoved)
                }
                None => say!("{} cancelled", power.verb().to_lowercase()),
            }
        }
        None
    }

    // ---- The right-click menu and the Screens window ---------------------------------

    /// Gives the window `win` (one of this app's, titled `title`) the keyboard. The display
    /// server gives a new window the keyboard only if its app has it or was just launched
    /// (note 0022, section 4), and the desktop's own windows never have it. The user asked for
    /// this one (the start menu, the wallpaper's menu), so the desktop gives it the keyboard
    /// itself, as its taskbar buttons do for other windows.
    fn give_keyboard(&mut self, win: Win, title: &str) {
        if let Ok(list) = self.conn.client().windows()
            && let Some(w) =
                list.iter().find(|w| w.window as u32 == win.0 && w.title.ends_with(title))
            && let Err(e) = self.conn.client().act(w.window, ACT_FOCUS)
        {
            say!("giving {title} the keyboard: {e}");
        }
    }

    /// Opens the wallpaper's menu where the right button went down on a wallpaper window,
    /// with that press's serial (a popup needs one).
    fn open_wall_menu(&mut self, p: PointerEvent) {
        let Some(screen) = self.backgrounds.iter().find(|b| b.win == p.window).map(|b| b.screen)
        else {
            return;
        };
        let Some((sw, sh)) = self
            .screens
            .iter()
            .find(|s| s.screen == screen)
            .map(|s| (s.size.width as i32, s.size.height as i32))
        else {
            return;
        };
        let (w, h) = WallMenu::size();
        // At the pointer, but all of it on the screen.
        let x = p.x.min(sw - w).max(0);
        let y = p.y.min(sh - h).max(0);
        match self.conn.create_child(
            WindowKind::Popup,
            p.window,
            "Screens menu",
            (w as u32, h as u32),
            WindowFlags::default(),
            (x, y),
            p.serial,
        ) {
            Ok(win) => {
                self.wall_menu = Some(WallPopup { win, hovered: None });
                say!("wallpaper menu open.");
            }
            Err(e) => say!("the wallpaper's menu: {e:?}"),
        }
    }

    fn draw_wall_menu(&mut self) {
        let Some(m) = &self.wall_menu else { return };
        let (win, menu) = (m.win, WallMenu { hovered: m.hovered });
        let r = self.conn.draw(win, |canvas| {
            menu.draw(canvas);
            Damage::new()
        });
        if let Err(e) = r {
            say!("drawing the wallpaper's menu: {e:?}");
        }
    }

    fn close_wall_menu(&mut self) {
        if let Some(m) = self.wall_menu.take() {
            let _ = self.conn.destroy(m.win);
            say!("wallpaper menu closed.");
        }
        // The clock's popups close wherever the wallpaper's menu does: only one popup is open.
        self.close_clock_popup();
    }

    /// A pointer event in the wallpaper's menu: an item is chosen when the button is let
    /// go over it, as in the start menu.
    fn wall_menu_pointer(&mut self, p: PointerEvent) {
        let Some(m) = &mut self.wall_menu else { return };
        let over = WallMenu::hits(p.x, p.y);
        match p.what {
            PointerKind::Moved if over != m.hovered => {
                m.hovered = over;
                self.draw_wall_menu();
            }
            PointerKind::Left if m.hovered.is_some() => {
                m.hovered = None;
                self.draw_wall_menu();
            }
            PointerKind::Button { button: LEFT, pressed: false } if over.is_some() => {
                self.close_wall_menu();
                match over {
                    Some(WallItem::Screens) => self.open_screens(),
                    Some(WallItem::Wallpaper) => self.open_wallpapers(),
                    None => {}
                }
            }
            _ => {}
        }
    }

    // ---- The clock's popups and the Time zone window ---------------------------------------

    /// The part of the taskbar at (`x`, `y`), as it is drawn now (the extra clocks take room
    /// from the window buttons, so the geometry needs them).
    fn panel_part(&self, x: i32, y: i32) -> Option<Part> {
        let made = self.buttons();
        let buttons: Vec<TaskButton<'_>> = made
            .iter()
            .map(|(icon, title, w)| TaskButton {
                icon: *icon,
                title,
                focused: w.focused,
                minimised: w.minimised,
                attention: w.attention,
                not_responding: w.not_responding,
            })
            .collect();
        let texts = self.extra_texts();
        let extras: Vec<Extra<'_>> =
            texts.iter().map(|(label, time)| Extra { label, time }).collect();
        Taskbar {
            width: self.taskbar_width(),
            start_open: false,
            buttons: &buttons,
            time: "",
            date: "",
            extras: &extras,
        }
        .part_at(x, y)
    }

    /// Opens the popup over the clock, with the serial of the click that asked for it: the menu
    /// with Time zone… (`menu`), or each clock's full text (the hover text of note 0041,
    /// decision 10: the display server has no tooltips, so a click shows it). It sits just above
    /// the taskbar at its right end. A second left click on the clock closes the list.
    fn open_clock_popup(&mut self, p: PointerEvent, menu: bool) {
        let Some((_, panel)) = self.panel else { return };
        // A press on the clock while its popup is open only closes it. The display server
        // closes a popup on a press outside it before passing the press on, so the popup is
        // usually gone by now: `clock_dismissed` says it went a moment ago.
        let dismissed =
            self.clock_dismissed.take().is_some_and(|t| time::now().saturating_sub(t) < DISMISS_NS);
        if self.clock_popup.is_some() || dismissed {
            self.close_clock_popup();
            return;
        }
        let now = time::wall_seconds();
        let zones: Vec<pbr_tz::Zone> =
            core::iter::once(self.timezone).chain(self.clocks.iter().copied()).collect();
        let (room, most) = ClockInfo::room(self.taskbar_width(), self.taskbar_screen_height());
        let lines = clock::hover_card(now, &zones, room, most);
        let (w, h) = if menu { ClockMenu::size() } else { ClockInfo { lines: &lines }.size() };
        let at = (self.taskbar_width().saturating_sub(w + 4), -h);
        let title = if menu { "Clock menu" } else { "Clocks" };
        match self.conn.create_child(
            WindowKind::Popup,
            panel,
            title,
            (w as u32, h as u32),
            WindowFlags::default(),
            at,
            p.serial,
        ) {
            Ok(win) if menu => {
                self.clock_popup = Some(ClockPopup::Menu { win, hovered: false });
                say!("the clock's menu open.");
            }
            Ok(win) => {
                say!("the clock's hover open, {} lines.", lines.len());
                for l in &lines {
                    say!("the clock's hover: {l}");
                }
                self.clock_popup = Some(ClockPopup::Info { win, lines });
            }
            Err(e) => say!("the clock's popup: {e:?}"),
        }
    }

    fn draw_clock_popup(&mut self) {
        let Some(c) = &self.clock_popup else { return };
        let r = match c {
            ClockPopup::Menu { win, hovered } => {
                let menu = ClockMenu { hovered: *hovered };
                self.conn.draw(*win, |canvas| {
                    menu.draw(canvas);
                    Damage::new()
                })
            }
            ClockPopup::Info { win, lines } => {
                let info = ClockInfo { lines };
                self.conn.draw(*win, |canvas| {
                    info.draw(canvas);
                    Damage::new()
                })
            }
        };
        if let Err(e) = r {
            say!("drawing the clock's popup: {e:?}");
        }
    }

    fn close_clock_popup(&mut self) {
        if let Some(c) = self.clock_popup.take() {
            let _ = self.conn.destroy(c.win());
            say!("the clock's popup closed.");
        }
    }

    /// A pointer event in the clock's popup: Time zone… is chosen when the button is let go
    /// over it, as in the other menus.
    fn clock_popup_pointer(&mut self, p: PointerEvent) {
        let Some(ClockPopup::Menu { hovered, .. }) = &mut self.clock_popup else { return };
        let over = ClockMenu::hits(p.x, p.y);
        match p.what {
            PointerKind::Moved if over != *hovered => {
                *hovered = over;
                self.draw_clock_popup();
            }
            PointerKind::Left if *hovered => {
                *hovered = false;
                self.draw_clock_popup();
            }
            PointerKind::Button { button: LEFT, pressed: false } if over => {
                self.close_clock_popup();
                self.open_timezone();
            }
            _ => {}
        }
    }

    /// Opens the Time zone window, or brings the one that is open forward.
    fn open_timezone(&mut self) {
        if let Some(z) = &self.zoning {
            if let Some((_, win)) = z.rt.windows().first().copied() {
                self.give_keyboard(win, "Time zone");
            }
            return;
        }
        let window = TimezoneWindow::new(self.timezone_text.as_deref(), &self.clocks_text);
        let mut rt = Runtime::new(window, timezone_window::settings());
        if !rt.open(&mut self.conn) {
            say!("couldn't open the time zone window.");
            return;
        }
        say!("timezone window open");
        if let Some((_, win)) = rt.windows().first().copied() {
            self.give_keyboard(win, "Time zone");
        }
        let mut z = Zoning { rt, last: Vec::new(), views: 0 };
        z.report();
        self.zoning = Some(z);
    }

    /// Gives `event` to the Time zone window if it is for that window, carries out what it
    /// asked for (the `timezone` or `clocks` setting), and closes it when it ends; returns the
    /// event if it is the desktop's.
    fn for_timezone(&mut self, event: Event) -> Option<Event> {
        let Some(z) = self.zoning.as_ref() else { return Some(event) };
        let lost = matches!(event, Event::Lost(_));
        let ours =
            window_of(&event).is_some_and(|w| z.rt.windows().iter().any(|(_, win)| *win == w));
        if !lost && !ours {
            return Some(event);
        }
        let mut z = self.zoning.take()?;
        z.rt.handle(&mut self.conn, event);
        let mut answered = false;
        while let Some(request) = z.rt.app_mut().take_request() {
            let done = match &request {
                timezone_window::Request::Timezone(zone) => self.set_timezone(zone),
                timezone_window::Request::Clocks(zones) => self.set_clocks(zones),
            };
            match done {
                Ok(()) => z.rt.app_mut().accepted(&request),
                Err(why) => z.rt.app_mut().refused(&why),
            }
            answered = true;
        }
        if answered {
            z.rt.handle(&mut self.conn, Event::Notified(timezone_window::SETTLED));
        }
        for line in z.rt.app_mut().take_log() {
            say!("timezone {line}");
        }
        if z.rt.finished() {
            for (_, win) in z.rt.windows() {
                let _ = self.conn.destroy(win);
            }
            say!("timezone window closed");
        } else {
            z.report();
            self.zoning = Some(z);
        }
        lost.then_some(event)
    }

    /// Sets the user's `timezone` setting through the users service and shows the new time.
    fn set_timezone(&mut self, zone: &str) -> Result<(), String> {
        let Some(u) = &self.users else { return Err(String::from("there is no users service")) };
        if let Err(e) = u.set(pbr_manifest::settings::TIMEZONE, zone) {
            say!("timezone not set: {e}");
            return Err(format!("{e}"));
        }
        say!("timezone set {zone}");
        self.timezone = pbr_tz::setting(zone).unwrap_or_else(pbr_tz::utc);
        self.timezone_text = Some(String::from(zone));
        self.tick();
        Ok(())
    }

    /// Sets the user's `clocks` setting (the zones, separated by spaces) and shows them. None
    /// at all is a request to remove the setting, which the users service does for an empty
    /// value: it is then as if there had never been one.
    fn set_clocks(&mut self, zones: &[String]) -> Result<(), String> {
        let Some(u) = &self.users else { return Err(String::from("there is no users service")) };
        let value = zones.join(" ");
        if let Err(e) = u.set(pbr_manifest::settings::CLOCKS, &value) {
            say!("clocks not set: {e}");
            return Err(format!("{e}"));
        }
        say!("clocks set {}", if zones.is_empty() { "none" } else { &value });
        self.clocks_text = zones.to_vec();
        self.clocks = zones.iter().filter_map(|c| pbr_tz::clock(c)).collect();
        self.tick();
        Ok(())
    }

    /// The settings were changed from elsewhere: the Time zone window, if open, shows them.
    fn tell_timezone_window(&mut self) {
        let Some(z) = &mut self.zoning else { return };
        z.rt.app_mut().settings_changed(self.timezone_text.as_deref(), &self.clocks_text);
        z.rt.handle(&mut self.conn, Event::Notified(timezone_window::SETTLED));
        z.report();
    }

    /// Opens the Screens window, or brings the one that is open forward.
    fn open_screens(&mut self) {
        if let Some(a) = &self.arranging {
            if let Some((_, win)) = a.rt.windows().first().copied() {
                self.give_keyboard(win, "Screens");
            }
            return;
        }
        let places = match self.conn.client().screens() {
            Ok(s) => s,
            Err(e) => {
                say!("asking for the screens: {e}");
                return;
            }
        };
        // The pointer's speed and the tablets known are what screens.txt keeps: the display
        // server has no way to say which tablets there are (note 0022, Changes).
        let saved = self.saved_arrangement().unwrap_or_default();
        let window = ScreensWindow::new(&places, saved.speed, &saved.tablets);
        let mut rt = Runtime::new(window, screens_window::settings());
        if !rt.open(&mut self.conn) {
            say!("couldn't open the screens window.");
            return;
        }
        say!("screens window open");
        if let Some((_, win)) = rt.windows().first().copied() {
            self.give_keyboard(win, "Screens");
        }
        self.arranging = Some(Arranging { rt, last: Vec::new(), views: 0 });
    }

    /// Opens the Wallpaper window, or brings the one that is open forward.
    fn open_wallpapers(&mut self) {
        if let Some(c) = &self.choosing {
            if let Some((_, win)) = c.rt.windows().first().copied() {
                self.give_keyboard(win, "Wallpaper");
            }
            return;
        }
        let window = WallpaperWindow::new(self.wallpaper.as_deref());
        let mut rt = Runtime::new(window, wallpaper_window::settings());
        if !rt.open(&mut self.conn) {
            say!("couldn't open the wallpaper window.");
            return;
        }
        say!("wallpaper window open");
        if let Some((_, win)) = rt.windows().first().copied() {
            self.give_keyboard(win, "Wallpaper");
        }
        let mut c = Choosing { rt, last: Vec::new(), views: 0 };
        c.report();
        self.choosing = Some(c);
    }

    /// Gives `event` to the Wallpaper window if it is for that window, carries out what it
    /// chose, and closes it when it ends; returns the event if it is the desktop's.
    fn for_wallpapers(&mut self, event: Event) -> Option<Event> {
        let Some(c) = self.choosing.as_ref() else { return Some(event) };
        let lost = matches!(event, Event::Lost(_));
        let ours =
            window_of(&event).is_some_and(|w| c.rt.windows().iter().any(|(_, win)| *win == w));
        if !lost && !ours {
            return Some(event);
        }
        let mut c = self.choosing.take()?;
        c.rt.handle(&mut self.conn, event);
        let mut answered = false;
        while let Some(name) = c.rt.app_mut().take_choice() {
            match self.set_wallpaper(name) {
                Ok(()) => c.rt.app_mut().accepted(name, Ok(())),
                Err(why) => c.rt.app_mut().refused(&why),
            }
            answered = true;
        }
        if answered {
            c.rt.handle(&mut self.conn, Event::Notified(wallpaper_window::SETTLED));
        }
        for line in c.rt.app_mut().take_log() {
            say!("wallpaper {line}");
        }
        if c.rt.finished() {
            for (_, win) in c.rt.windows() {
                let _ = self.conn.destroy(win);
            }
            say!("wallpaper window closed");
        } else {
            c.report();
            self.choosing = Some(c);
        }
        lost.then_some(event)
    }

    /// Sets the user's `wallpaper` setting through the users service (which keeps it in their
    /// settings file, so it survives a restart) and draws every screen's wallpaper again.
    fn set_wallpaper(&mut self, name: &str) -> Result<(), String> {
        let Some(u) = &self.users else { return Err(String::from("there is no users service")) };
        if let Err(e) = u.set(pbr_manifest::settings::WALLPAPER, name) {
            say!("wallpaper not set: {e}");
            return Err(format!("{e}"));
        }
        say!("wallpaper set {name}");
        self.wallpaper = Some(String::from(name));
        self.redraw_backgrounds();
        Ok(())
    }

    /// Draws every screen's wallpaper again.
    fn redraw_backgrounds(&mut self) {
        let wins: Vec<Win> = self.backgrounds.iter().map(|b| b.win).collect();
        for w in wins {
            self.draw_background(w);
        }
    }

    /// Gives `event` to the Screens window if it is for that window, answers what the window
    /// asked for, and closes it when it ends; returns the event if it is the desktop's.
    fn for_screens(&mut self, event: Event) -> Option<Event> {
        // No Screens window: every event is the desktop's. (Not `?`, which would answer `None`,
        // "the window took it", and the desktop would hear nothing.)
        let Some(a) = self.arranging.as_ref() else { return Some(event) };
        let lost = matches!(event, Event::Lost(_));
        let ours =
            window_of(&event).is_some_and(|w| a.rt.windows().iter().any(|(_, win)| *win == w));
        if !lost && !ours {
            return Some(event);
        }
        let mut a = self.arranging.take()?;
        a.rt.handle(&mut self.conn, event);
        while let Some(pending) = a.rt.app_mut().take_request() {
            self.arrange_for(&mut a, pending);
        }
        for line in a.rt.app_mut().take_log() {
            say!("screens {line}");
        }
        if a.rt.finished() {
            self.close_screens(&a);
        } else {
            a.report();
            self.arranging = Some(a);
        }
        // Lost events are everyone's: the desktop draws again too.
        lost.then_some(event)
    }

    /// Does what Apply or OK asked: asks the display server, and if it accepts, keeps the
    /// arrangement in `screens.txt`. The window is told what happened either way.
    fn arrange_for(&mut self, a: &mut Arranging, pending: Pending) {
        let n = pending.request.places.len();
        match self.arrange_to(&pending.request) {
            Ok(()) => {
                say!("screens arranged {n}");
                let saved = self.save_arrangement(&pending.request);
                if let Err(e) = &saved {
                    say!("screens.txt couldn't be kept: {e}");
                }
                a.rt.app_mut().accepted(pending.close, n, saved);
            }
            Err(why) => {
                say!("screens refused: {why}");
                a.rt.app_mut().refused(&why);
            }
        }
        // The window draws what the answer says (and ends, after OK).
        a.rt.handle(&mut self.conn, Event::Notified(SETTLED));
    }

    /// Asks the display server for the screens' places and the pointer, all or nothing: if the
    /// pointer is refused after the screens were accepted, the screens go back as they were.
    fn arrange_to(&mut self, request: &Request) -> Result<(), String> {
        let before = self.screens.clone();
        if let Err(e) = self.conn.client().arrange(&request.places) {
            return Err(refusal(&e));
        }
        let ties = request.wire_ties(&request.places);
        if let Err(e) = self.conn.client().pointer(request.speed, &ties) {
            let _ = self.conn.client().arrange(&before);
            return Err(refusal(&e));
        }
        if let Ok(s) = self.conn.client().screens() {
            self.screens = s;
        }
        Ok(())
    }

    /// Writes `request` to `screens.txt`, keeping what it said about screens and tablets that
    /// aren't here now.
    fn save_arrangement(&self, request: &Request) -> Result<(), String> {
        let old = self.saved_arrangement().unwrap_or_default();
        let text = request.arrangement(&old).to_text();
        let path = format!("{}/screens.txt", Files::data_folder(NAME));
        let file = match self.files.open(&path, READ_WRITE) {
            Ok(f) => f,
            Err(_) => self.files.create(&path, false, READ_WRITE).map_err(pbr_files::describe)?,
        };
        // The desktop's own file: replaced whole, in one step (note 0035).
        file.overwrite(text.as_bytes()).map(|_| ()).map_err(pbr_files::describe)
    }

    /// The Screens window has ended: closes its windows, and if it ended any way but OK after
    /// Apply had gone through, puts back what was there when it opened.
    fn close_screens(&mut self, a: &Arranging) {
        for (_, win) in a.rt.windows() {
            let _ = self.conn.destroy(win);
        }
        say!("screens window closed");
        let app = a.rt.app();
        if app.is_done() || !app.has_applied() {
            return;
        }
        let opened = app.plan().opened();
        match self.arrange_to(opened) {
            Ok(()) => {
                say!("screens put back {}", opened.places.len());
                if let Err(e) = self.save_arrangement(opened) {
                    say!("screens.txt couldn't be put back: {e}");
                }
            }
            Err(why) => say!("screens couldn't be put back: {why}"),
        }
    }

    // ---- What it asks of others --------------------------------------------------------

    /// Launches an app through the sandbox manager, which tells the display server that the
    /// user launched it (so its first window takes the focus).
    fn launch(&mut self, app: &str) {
        self.launch_with(app, "");
    }

    /// Launches an app with arguments.
    fn launch_with(&mut self, app: &str, args: &str) {
        let Some(s) = &self.sandbox else { return };
        say!("launching {app}.");
        let started = s.prepare(app, args).map_err(|e| format!("{e}")).and_then(|launch| {
            s.start(launch).map_err(|e| {
                let _ = s.cancel(launch);
                format!("{e}")
            })
        });
        match started {
            Ok(r) => say!("launched {app} as app {}.", r.app),
            Err(e) => say!("can't launch {app}: {e}"),
        }
    }

    fn power(&mut self, restart: bool) {
        let Some(u) = &self.users else { return };
        say!("{}.", if restart { "restarting" } else { "shutting down" });
        // On success this never answers: everything has stopped.
        let r = if restart { u.restart() } else { u.power_off() };
        if let Err(e) = r {
            say!("couldn't {}: {e}", if restart { "restart" } else { "shut down" });
        }
    }

    /// The window list changed: the taskbar again, and each app's icon.
    fn windows_changed(&mut self) {
        match self.conn.client().windows() {
            Ok(list) => self.windows = list,
            Err(e) => say!("asking for the windows: {e}"),
        }
        let unknown = self.windows.iter().any(|w| !self.icons.iter().any(|(a, _)| *a == w.app));
        if unknown
            && let Some(s) = &self.sandbox
            && let Ok(running) = s.list()
        {
            self.icons = running
                .iter()
                .map(|r| {
                    let icon = self
                        .apps
                        .iter()
                        .find(|a| a.app == r.app)
                        .map_or(Icon::App, |a| Icon::from_name(&a.icon));
                    (r.id, icon)
                })
                .collect();
        }
        self.draw_panel();
        self.say_taskbar();
    }

    /// Writes where each taskbar button is to the log, for the desktop boot's runner: the
    /// middle of each, in the space, with the window's title and state.
    fn say_taskbar(&self) {
        let Some((screen, _)) = self.panel else { return };
        let Some(s) = self.screens.iter().find(|s| s.screen == screen) else { return };
        let buttons: Vec<TaskButton<'_>> = self
            .windows
            .iter()
            .map(|w| TaskButton {
                icon: Icon::App,
                title: &w.title,
                focused: w.focused,
                minimised: w.minimised,
                attention: w.attention,
                not_responding: w.not_responding,
            })
            .collect();
        let width = s.size.width as i32;
        let texts = self.extra_texts();
        let extras: Vec<Extra<'_>> =
            texts.iter().map(|(label, time)| Extra { label, time }).collect();
        let bar = Taskbar {
            width,
            start_open: false,
            buttons: &buttons,
            time: "",
            date: "",
            extras: &extras,
        };
        let top = s.y + s.size.height as i32 - taskbar::HEIGHT;
        for (i, b) in buttons.iter().enumerate() {
            let Some(r) = bar.button_rect(i) else { continue };
            let state = match (b.minimised, b.focused) {
                (true, _) => " minimised",
                (false, true) => " focused",
                _ => "",
            };
            let (x, y) = (s.x + r.x + r.width / 2, top + r.y + r.height / 2);
            say!("taskbar \"{}\" at {x},{y}{state}", b.title);
        }
    }

    /// Writes where each app's icon is to the log, for the desktop boot's runner: the app, its
    /// title and icon (so the runner can draw the desktop too), and the middle of the icon, in
    /// the space.
    fn say_icons(&self) {
        let Some(main) = self.main_screen() else { return };
        let height = self.usable_height();
        for (i, a) in self.apps.iter().enumerate() {
            let c = shortcuts::cell(i, height);
            let (x, y) = (main.x + c.x + c.width / 2, main.y + c.y + c.height / 2);
            say!("icon {} \"{}\" {} at {x},{y}", a.app, a.title, a.icon);
        }
    }

    /// A choice from a window's menu, which the display server leaves to the desktop.
    fn window_menu(&mut self, window: u64, choice: u32) {
        let Some(app) = self.windows.iter().find(|w| w.window == window).map(|w| w.app) else {
            return;
        };
        match choice {
            CHOICE_STOP => {
                say!("stopping app {app}.");
                if let Some(s) = &self.sandbox
                    && let Err(e) = s.stop(app)
                {
                    say!("can't stop app {app}: {e}");
                }
            }
            CHOICE_PERMISSIONS => {
                // The permissions viewer, open on that app (note 0025, section 4).
                say!("what can app {app} reach?");
                self.launch_with("permissions", &alloc::format!("{app}"));
            }
            _ => {}
        }
    }

    // ---- Input ---------------------------------------------------------------------------

    fn pointer(&mut self, p: PointerEvent) {
        let pressed = matches!(p.what, PointerKind::Button { button: LEFT, pressed: true });
        if let Some(m) = &self.menu
            && p.window == m.win
        {
            let made = self.menu_items();
            let items: Vec<Item<'_>> =
                made.iter().map(|(icon, label)| Item { icon: *icon, label }).collect();
            let menu =
                StartMenu { heading: &self.name, style: HEADING, apps: &items, hovered: None };
            let at = menu.choice_at(p.x, p.y);
            match p.what {
                PointerKind::Moved if at != m.hovered => {
                    if let Some(m) = &mut self.menu {
                        m.hovered = at;
                    }
                    self.draw_menu();
                }
                PointerKind::Left => {
                    if let Some(m) = &mut self.menu {
                        m.hovered = None;
                    }
                    self.draw_menu();
                }
                // A row is chosen when the button is let go over it, as in other menus: pressing
                // and moving off before letting go chooses nothing (Shut down can be taken
                // back).
                PointerKind::Button { button: LEFT, pressed: false } => {
                    if let Some(c) = at {
                        self.choose(c);
                    }
                }
                _ => {}
            }
            return;
        }
        if let Some(m) = &self.wall_menu
            && p.window == m.win
        {
            self.wall_menu_pointer(p);
            return;
        }
        if let Some(c) = &self.clock_popup
            && p.window == c.win()
        {
            self.clock_popup_pointer(p);
            return;
        }
        // A right click on the clock opens the menu with Time zone…; on a wallpaper (any
        // screen's), the one with Screens… and Wallpaper….
        if matches!(p.what, PointerKind::Button { button: RIGHT, pressed: true }) {
            self.close_menu();
            self.close_wall_menu();
            if self.panel.is_some_and(|(_, w)| w == p.window) {
                if self.panel_part(p.x, p.y) == Some(Part::Clock) {
                    self.open_clock_popup(p, true);
                }
            } else {
                self.open_wall_menu(p);
            }
            return;
        }
        if !pressed {
            return;
        }
        if let Some((_, panel)) = self.panel
            && p.window == panel
        {
            let made = self.buttons();
            let buttons: Vec<TaskButton<'_>> = made
                .iter()
                .map(|(icon, title, w)| TaskButton {
                    icon: *icon,
                    title,
                    focused: w.focused,
                    minimised: w.minimised,
                    attention: w.attention,
                    not_responding: w.not_responding,
                })
                .collect();
            let texts = self.extra_texts();
            let extras: Vec<Extra<'_>> =
                texts.iter().map(|(label, time)| Extra { label, time }).collect();
            let bar = Taskbar {
                width: self.taskbar_width(),
                start_open: self.menu.is_some(),
                buttons: &buttons,
                time: "",
                date: "",
                extras: &extras,
            };
            // The press that just closed the menu (the display server closes a popup on a press
            // outside it, before passing the press on) only closes it, as the Windows key does.
            let dismissed = self
                .menu_dismissed
                .take()
                .is_some_and(|t| time::now().saturating_sub(t) < DISMISS_NS);
            match bar.part_at(p.x, p.y) {
                Some(Part::Start) if dismissed => {}
                Some(Part::Start) => self.toggle_menu(p.serial),
                // The clocks' full text, where a hover would show it (see `clockmenu`).
                Some(Part::Clock) => self.open_clock_popup(p, false),
                Some(Part::Button(i)) => {
                    let Some(w) = self.windows.get(i) else { return };
                    // A click on the focused window's button minimises it; on any other, it
                    // comes forward.
                    let action = if w.focused && !w.minimised { ACT_MINIMISE } else { ACT_FOCUS };
                    if let Err(e) = self.conn.client().act(w.window, action) {
                        say!("acting on a window: {e}");
                    }
                }
                _ => {}
            }
            return;
        }
        // The wallpaper of the main screen: the icons.
        let main = self.main_screen().map(|s| s.screen);
        let on_main = self.backgrounds.iter().any(|b| b.win == p.window && Some(b.screen) == main);
        self.close_menu();
        self.close_wall_menu();
        if !on_main {
            return;
        }
        let hit = shortcuts::at(self.apps.len(), self.usable_height(), p.x, p.y);
        // When the click happened, not when it is read: after the first click the wallpaper is
        // drawn again with the icon selected, which can take longer than a double click's
        // half second on a slow machine.
        let now = p.time;
        let double = hit.is_some()
            && self.last_click.is_some_and(|(i, t)| Some(i) == hit && now - t < DOUBLE_CLICK);
        self.last_click = hit.map(|i| (i, now));
        if self.selected != hit {
            self.selected = hit;
            let win = p.window;
            self.draw_background(win);
        }
        if double && let Some(app) = hit.and_then(|i| self.apps.get(i)).map(|a| a.app.clone()) {
            self.last_click = None;
            self.launch(&app);
        }
    }

    /// Deals with one event. Returns false when the desktop should end, with `code` its status.
    fn handle(&mut self, event: Event, code: &mut i32) -> bool {
        match event {
            Event::Configure { window, .. } => {
                if self.backgrounds.iter().any(|b| b.win == window) {
                    if !self.undrawn.contains(&window) {
                        self.undrawn.push(window);
                    }
                } else if self.panel.is_some_and(|(_, w)| w == window) {
                    self.draw_panel();
                } else if self.menu.as_ref().is_some_and(|m| m.win == window) {
                    self.draw_menu();
                } else if self.wall_menu.as_ref().is_some_and(|m| m.win == window) {
                    self.draw_wall_menu();
                } else if self.clock_popup.as_ref().is_some_and(|c| c.win() == window) {
                    self.draw_clock_popup();
                }
            }
            // A popup closed by the display server (a click elsewhere): it is the app's to
            // destroy.
            Event::CloseRequested { window } => {
                if self.menu.as_ref().is_some_and(|m| m.win == window) {
                    self.close_menu();
                    self.menu_dismissed = Some(time::now());
                } else if self.wall_menu.as_ref().is_some_and(|m| m.win == window) {
                    self.close_wall_menu();
                } else if self.clock_popup.as_ref().is_some_and(|c| c.win() == window) {
                    self.close_clock_popup();
                    self.clock_dismissed = Some(time::now());
                }
            }
            Event::Pointer(p) => self.pointer(p),
            Event::StartMenu { serial } => self.toggle_menu(serial),
            // Print Screen (note 0040, section 4): the screenshot tool takes the picture itself,
            // since only it may; it is started with what the press asked for.
            Event::Screenshot { window } => {
                // The local time names the file; the desktop knows the time zone, so the tool
                // needn't ask the users service.
                let stamp = clock::stamp(time::wall_seconds(), &self.timezone);
                let kind = if window { "window" } else { "desktop" };
                self.launch_with("screenshot", &alloc::format!("{kind} {stamp}"));
            }
            Event::Windows => self.windows_changed(),
            Event::WindowMenu { window, choice } => self.window_menu(window, choice),
            Event::Screens => {
                self.close_menu();
                self.close_wall_menu();
                self.arrange();
                self.make_windows();
                self.say_icons();
                // Sizes may have changed: everything is drawn again as it is configured.
            }
            Event::Timer(CLOCK) => self.tick(),
            // (Both may come in one signal.)
            Event::Notified(bits) => {
                if bits & SYSTEM_CHANGED != 0 {
                    self.check_system();
                }
                if bits & SETTINGS_CHANGED != 0 {
                    self.settings_changed();
                }
                if bits & PHOTO_MADE != 0 {
                    self.photo_made();
                }
            }
            Event::Disconnected => {
                say!("the display server has gone.");
                *code = 3;
                return false;
            }
            _ => {}
        }
        true
    }
}
