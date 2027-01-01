// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The desktop boot (docs/design/0026-apps-m6-tests-and-stages.md, section 6): the machine is
//! started with `desktoptest` on the kernel's command line, the root program starts the display
//! server and windowed test programs (`services/root/src/desktoptest.rs`), and this runner is
//! the person at the machine. It moves the pointer, clicks and types through QEMU's control
//! socket, plugs the second screen out and in, takes screenshots, and checks what happened by
//! what the display server and the test programs write to the serial port:
//!
//! - the display server's **description** of its screens (note 0022, section 13): after each
//!   change a block of lines, `view N` to `view N done`, one per screen and per window, then
//!   the clipboard and the pointer. [`View`] reads the last whole block.
//! - the test programs' lines: `wintest NAME: key 8 'h'` and the like (`tests/programs/wintest`).
//!
//! The steps are the stage-5 part of section 7's table: windows drawn where they open; the
//! focus, keys only to the focused window, the pointer only to the one under it; the clipboard
//! between two apps; a window dragged onto a 2x screen redrawn at 2x; a screen unplugged moving
//! its windows; mirroring and the start menu key; a title bar's close button; a hung app marked
//! not responding while the others carry on; a hostile app refused everything; Ctrl+W; and the
//! display server crashed and started again.

pub mod soak;

use crate::pictures;
use crate::qemu::{self, Config, Net, Qmp, Screens};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

/// How long each step may take to show what it should.
const STEP: Duration = Duration::from_secs(120);
/// The moment London's clocks next go forward after these tests were written: 28 March 2027,
/// 01:00 UTC, when 01:00 GMT becomes 02:00 BST. The dana boot's clock starts [`CLOCK_LEAD`]
/// before it, so the taskbar's clock can be seen to change by itself (note 0041, Testing).
const LONDON_SPRING: u64 = 1_806_195_600;
/// How long before [`LONDON_SPRING`] the dana boot's clock starts. That boot reaches its
/// desktop 17 to 34 seconds after QEMU starts on GitHub's machines, and opening Terminal and
/// typing takes a few more; the wait for the change must stay under [`STEP`].
const CLOCK_LEAD: u64 = 100;
/// How long the colours on a screen may take to be right after the description says so.
const PICTURE: Duration = Duration::from_secs(20);

/// One screen as the description gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenLine {
    pub number: u32,
    pub x: i32,
    pub y: i32,
    /// Logical pixels.
    pub width: i32,
    pub height: i32,
    pub scale: u32,
    pub mirrors: u32,
}

/// One window as the description gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowLine {
    /// The screen holding most of it (0 for none).
    pub screen: u32,
    /// The window's number, which its app knows it by (each app counts its own).
    pub number: u32,
    /// The app's number.
    pub app: u32,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale: u32,
    /// The words after the scale: `drawn`, `focused`, `not-responding`...
    pub words: Vec<String>,
}

impl WindowLine {
    fn is(&self, word: &str) -> bool {
        self.words.iter().any(|w| w == word)
    }

    /// The middle of its content.
    fn centre(&self) -> (i32, i32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }
}

/// The window menu, as the description gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuLine {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    /// Its rows' words, top to bottom.
    pub rows: Vec<String>,
}

impl MenuLine {
    /// The middle of the row that says `row`: rows are 22 pixels high, from 2 below the top
    /// (`lib/compositor`'s `MENU_ROW`).
    fn row(&self, row: &str) -> Option<(i32, i32)> {
        let i = self.rows.iter().position(|r| r == row)? as i32;
        Some((self.x + self.width / 2, self.y + 2 + i * 22 + 11))
    }
}

/// The last whole description.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub screens: Vec<ScreenLine>,
    pub windows: Vec<WindowLine>,
    pub pointer: Option<(i32, i32)>,
    pub menu: Option<MenuLine>,
}

impl View {
    /// The window whose title bar says `name`: as the whole title, the manifest's part (the
    /// app's own part follows after a dash), or the app's own part (`Test window — Alpha` is
    /// found as `Alpha`).
    fn window(&self, name: &str) -> Option<&WindowLine> {
        self.windows.iter().find(|w| {
            // (The display server adds this to a hung app's title.)
            let title = w.title.strip_suffix(" (not responding)").unwrap_or(&w.title);
            title == name
                || title.strip_prefix(name).is_some_and(|r| r.starts_with(" \u{2014}"))
                || title.strip_suffix(name).is_some_and(|r| r.ends_with("\u{2014} "))
        })
    }

    fn screen(&self, number: u32) -> Option<&ScreenLine> {
        self.screens.iter().find(|s| s.number == number)
    }
}

/// A point in the content of the window titled `title` that no window above it covers (the
/// description lists windows from the bottom up), with room for their frames.
fn visible_point(v: &View, title: &str) -> Option<(i32, i32)> {
    let at = v.windows.iter().position(|w| v.window(title) == Some(w))?;
    let w = &v.windows[at];
    let above = &v.windows[at + 1..];
    let covered = |x: i32, y: i32| {
        above.iter().any(|o| {
            x >= o.x - 8 && x < o.x + o.width + 8 && y >= o.y - 32 && y < o.y + o.height + 8
        })
    };
    for fy in [2, 1, 3] {
        for fx in [2, 1, 3] {
            let (x, y) = (w.x + w.width * fx / 4, w.y + w.height * fy / 4);
            if !covered(x, y) {
                return Some((x, y));
            }
        }
    }
    None
}

/// What the display server writes in front of each description line (the kernel puts the
/// program's name in front of each line it logs).
const PREFIX: &str = "[display] ";

fn num<T: std::str::FromStr>(s: &str) -> Option<T> {
    s.parse().ok()
}

fn pair(s: &str, sep: char) -> Option<(i32, i32)> {
    let (a, b) = s.split_once(sep)?;
    Some((num(a)?, num(b)?))
}

/// Reads the last description in `text` that has its `done` line.
pub fn last_view(text: &str) -> Option<View> {
    let lines: Vec<&str> =
        text.lines().filter_map(|l| l.trim_end_matches('\r').strip_prefix(PREFIX)).collect();
    let end = lines.iter().rposition(|l| l.starts_with("view ") && l.ends_with(" done"))?;
    let n = lines[end].strip_prefix("view ")?.strip_suffix(" done")?;
    let start = lines[..end].iter().rposition(|l| *l == format!("view {n}"))?;
    let mut view = View::default();
    for l in &lines[start + 1..end] {
        if let Some(rest) = l.strip_prefix("pointer at ") {
            view.pointer = pair(rest.split_whitespace().next()?, ',');
        } else if l.starts_with("menu for window ") {
            view.menu = menu_line(l);
        } else if l.starts_with("screen ") && l.contains(" window ") {
            view.windows.push(window_line(l)?);
        } else if l.starts_with("screen ") {
            view.screens.push(screen_line(l)?);
        }
    }
    Some(view)
}

/// `menu for window W of app A at X,Y size WxH: Row|Row|...`
fn menu_line(l: &str) -> Option<MenuLine> {
    let (head, rows) = l.split_once(": ")?;
    let words: Vec<&str> = head.split_whitespace().collect();
    let at = words.iter().position(|w| *w == "at")?;
    let (x, y) = pair(words.get(at + 1)?, ',')?;
    let (width, _) = pair(words.get(at + 3)?, 'x')?;
    Some(MenuLine { x, y, width, rows: rows.split('|').map(String::from).collect() })
}

/// `screen 1 "Virtual-1" 1280x800 at 0,0 scale 100 [rotation R] [mirrors M] [main]`
fn screen_line(l: &str) -> Option<ScreenLine> {
    let mut words = l.split_whitespace();
    words.next();
    let number = num(words.next()?)?;
    // The connector's name is in quotes and has no spaces.
    words.next();
    let (width, height) = pair(words.next()?, 'x')?;
    words.next();
    let (x, y) = pair(words.next()?, ',')?;
    let rest: Vec<&str> = words.collect();
    let after = |w: &str| rest.iter().position(|x| *x == w).and_then(|i| rest.get(i + 1));
    Some(ScreenLine {
        number,
        x,
        y,
        width,
        height,
        scale: num(after("scale")?)?,
        mirrors: after("mirrors").and_then(|m| num(m)).unwrap_or(0),
    })
}

/// `screen S window W "TITLE" app A at X,Y size WxH scale S words...`
fn window_line(l: &str) -> Option<WindowLine> {
    let (head, rest) = l.split_once(" \"")?;
    let (title, tail) = rest.rsplit_once("\" app ")?;
    let h: Vec<&str> = head.split_whitespace().collect();
    let t: Vec<&str> = tail.split_whitespace().collect();
    // t: A at X,Y size WxH scale S words...
    let (x, y) = pair(t.get(2)?, ',')?;
    let (width, height) = pair(t.get(4)?, 'x')?;
    Some(WindowLine {
        screen: num(h.get(1)?)?,
        number: num(h.get(3)?)?,
        app: num(t.first()?)?,
        title: title.to_string(),
        x,
        y,
        width,
        height,
        scale: num(t.get(6)?)?,
        words: t[7..].iter().map(|w| w.to_string()).collect(),
    })
}

/// One widget of the gallery, as `tests/programs/gallery` describes it in the log (sandstone's
/// `Description::line`): `gallery: widget W ROLE "LABEL" at X,Y size WxH [id KEY] [focused]
/// [disabled] [checked|unchecked] [value "VALUE"]`, positions in window W's logical pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WidgetLine {
    /// The gallery's own number for the window (0 is its main window).
    pub window: u32,
    pub role: String,
    pub label: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub key: Option<String>,
    pub focused: bool,
    pub checked: Option<bool>,
    pub value: String,
}

/// A sandstone program's last whole description (the gallery's, the file picker's, the
/// permissions viewer's): its windows (its own number and the display server's), their
/// widgets, and any other lines the program adds (what the picker's lists hold, what the
/// viewer shows an app holds).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GalleryView {
    pub windows: Vec<(u32, u32)>,
    pub widgets: Vec<WidgetLine>,
    pub other: Vec<String>,
}

impl GalleryView {
    /// The widget with id `name`, or else the one labelled `name` (not a plain label), or else a
    /// label saying it, or else the first of that role (`status bar`).
    fn widget(&self, name: &str) -> Option<&WidgetLine> {
        let w = &self.widgets;
        w.iter()
            .find(|w| w.key.as_deref() == Some(name))
            .or_else(|| w.iter().find(|w| w.label == name && w.role != "label"))
            .or_else(|| w.iter().find(|w| w.label == name))
            .or_else(|| w.iter().find(|w| w.role == name && w.window == 0))
    }

    /// The focused widget of the main window.
    fn focused(&self) -> Option<&WidgetLine> {
        self.widgets.iter().find(|w| w.window == 0 && w.focused)
    }

    /// The display server's number for the gallery's window `window`.
    fn display(&self, window: u32) -> Option<u32> {
        self.windows.iter().find(|(g, _)| *g == window).map(|(_, d)| *d)
    }

    /// The rest of the other line that starts with `start`.
    fn other(&self, start: &str) -> Option<&str> {
        self.other.iter().find_map(|l| l.strip_prefix(start))
    }

    /// The names a picker line lists (`folder PATH: a|b|c`, `places a|b`), if `start` is there.
    fn names(&self, start: &str) -> Option<Vec<String>> {
        let rest = self.other(start)?;
        Some(if rest.is_empty() { Vec::new() } else { rest.split('|').map(String::from).collect() })
    }
}

/// Undoes Rust's `escape_debug` for the characters the gallery's labels and values may hold.
fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The text between a quote at the start of `s` and the next quote that isn't escaped, and
/// what follows it.
fn quoted(s: &str) -> Option<(String, &str)> {
    let s = s.strip_prefix('"')?;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        match c {
            '\\' if !escaped => escaped = true,
            '"' if !escaped => return Some((unescape(&s[..i]), &s[i + 1..])),
            _ => escaped = false,
        }
    }
    None
}

fn widget_line(rest: &str) -> Option<WidgetLine> {
    let (window, rest) = rest.split_once(' ')?;
    let q = rest.find('"')?;
    let role = rest[..q].trim().to_string();
    let (label, tail) = quoted(&rest[q..])?;
    let (tail, value) = match tail.find(" value \"") {
        Some(at) => (&tail[..at], quoted(&tail[at + 7..]).map(|(v, _)| v).unwrap_or_default()),
        None => (tail, String::new()),
    };
    let t: Vec<&str> = tail.split_whitespace().collect();
    // t: at X,Y size WxH words...
    let (x, y) = pair(t.get(1)?, ',')?;
    let (width, height) = pair(t.get(3)?, 'x')?;
    let words = &t[4..];
    let key =
        words.iter().position(|w| *w == "id").and_then(|i| words.get(i + 1)).map(|k| k.to_string());
    let checked = if words.contains(&"checked") {
        Some(true)
    } else if words.contains(&"unchecked") {
        Some(false)
    } else {
        None
    };
    Some(WidgetLine {
        window: num(window)?,
        role,
        label,
        x,
        y,
        width,
        height,
        key,
        focused: words.contains(&"focused"),
        checked,
        value,
    })
}

/// Reads the last whole description the gallery wrote: `gallery: view N` to `gallery: view N
/// done`.
pub fn last_gallery_view(text: &str) -> Option<GalleryView> {
    last_program_view(text, "gallery")
}

/// Reads the last whole description `program` wrote: `[program] program: view N` to `...
/// view N done`.
///
/// `screens` is the desktop's Screens window, whose lines the desktop writes as
/// `desktop: screens …`.
pub fn last_program_view(text: &str, program: &str) -> Option<GalleryView> {
    let prefix = if matches!(program, "screens" | "wallpaper" | "timezone") {
        format!("[desktop] desktop: {program} ")
    } else {
        format!("[{program}] {program}: ")
    };
    let lines: Vec<&str> =
        text.lines().filter_map(|l| l.split_once(prefix.as_str()).map(|(_, r)| r)).collect();
    let end = lines.iter().rposition(|l| l.starts_with("view ") && l.ends_with(" done"))?;
    let n = lines[end].strip_prefix("view ")?.strip_suffix(" done")?;
    let start = lines[..end].iter().rposition(|l| *l == format!("view {n}"))?;
    let mut view = GalleryView::default();
    for l in &lines[start + 1..end] {
        if let Some(rest) = l.strip_prefix("window ") {
            let (g, d) = rest.split_once(" is ")?;
            view.windows.push((num(g)?, num(d)?));
        } else if let Some(rest) = l.strip_prefix("widget ") {
            view.widgets.push(widget_line(rest)?);
        } else {
            view.other.push(l.to_string());
        }
    }
    Some(view)
}

/// Reads the desktop's line for an app's icon, `[desktop] desktop: icon APP "TITLE" ICON at
/// X,Y`: (the app, its title, its icon, the middle of the icon in the space).
fn icon_line(l: &str) -> Option<(String, String, pbr_desktop::icons::Icon, (i32, i32))> {
    let rest = l.split_once("desktop: icon ")?.1;
    let (app, rest) = rest.split_once(" \"")?;
    let (title, rest) = rest.split_once("\" ")?;
    let (icon, at) = rest.split_once(" at ")?;
    let icon = pbr_desktop::icons::Icon::from_name(icon);
    Some((app.to_string(), title.to_string(), icon, pair(at.trim(), ',')?))
}

/// `seconds` after 1970 as QEMU's `-rtc base=` takes it, `2027-03-28T00:58:20` (UTC).
fn iso_utc(seconds: u64) -> String {
    let (days, of_day) = (seconds / 86_400, seconds % 86_400);
    let (y, m, d) = pbr_desktop::clock::date(days as i64);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

/// The host's clock, in seconds since 1970 (the guest's starts from it).
fn host_seconds() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The zone a setting's value names (`+02:00`, `Europe/London`).
fn zone_of(value: &str) -> Result<pbr_tz::Zone, String> {
    pbr_tz::setting(value).ok_or(format!("{value} is not a time zone"))
}

/// Whether the desktop's `TIME DATE ABBREVIATION` was what `zone`'s clock showed within the
/// last few minutes of the host's time (the desktop writes the line only when it changes).
fn shown_lately(shown: &str, zone: &pbr_tz::Zone) -> bool {
    let now = host_seconds();
    (0..=5u64).any(|m| {
        let s = pbr_desktop::clock::local(now.saturating_sub(m * 60), zone);
        format!("{} {} {}", s.time, s.date, s.abbreviation) == shown
    })
}

/// A running desktop boot.
struct Run<'a> {
    cfg: &'a Config,
    image: &'a Path,
    log: std::path::PathBuf,
    child: Child,
    qmp: Qmp,
    vnc: Option<crate::vnc::Vnc>,
    started: Instant,
    limit: Duration,
    /// The test network, if the configuration is on one: it runs as long as this boot does.
    _testnet: Option<qemu::Testnet>,
}

/// Which of the desktop boot's four boots (note 0024, section 11; note 0026, Changes).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Boot {
    /// On fresh disks: the Welcome window, answered; the desktop, its windows and menu, ending
    /// in falling back to the shell, which restarts the machine.
    First,
    /// The same disks again: what was saved is there; the Welcome window makes the user
    /// `dana`, and restarts the machine.
    Second,
    /// The same disks again: dana is logged in; the start menu shuts the machine down.
    Dana,
    /// From the `text desktoptest` image: the shell, which installs an update and restarts the
    /// machine (note 0042, section 6).
    Text,
    /// The same disks again: the update has its one try, and comes to a good start.
    Tried,
    /// The same disks again: the update starts as the system in use, and the shell turns the
    /// machine off.
    Kept,
}

/// Boots `cfg` six times (note 0024, section 11): from `image` (made with `desktoptest` on
/// its command line) on fresh disks, then on the same disks twice again, then from a copy of
/// `text_image` (`text desktoptest`), three times on the same disks. Returns what the machines wrote to their serial ports.
pub fn test(
    cfg: &Config,
    image: &Path,
    text_image: &Path,
    work: &Path,
    limit: Duration,
) -> Result<String, String> {
    let mut all = String::new();
    // (A copy, since an update is written to it.)
    let text_copy = &work.join("update.img");
    fs::copy(text_image, text_copy).map_err(|e| format!("{}: {e}", text_copy.display()))?;
    for (boot, img, name) in [
        (Boot::First, image, "desktop"),
        (Boot::Second, image, "desktop-again"),
        (Boot::Dana, image, "desktop-dana"),
        (Boot::Text, text_copy, "desktop-text"),
        (Boot::Tried, text_copy, "update-tried"),
        (Boot::Kept, text_copy, "update-kept"),
    ] {
        // `PBR_DESKTOP_ONLY=text` runs just the text-mode boots, and the update they install.
        let text = matches!(boot, Boot::Text | Boot::Tried | Boot::Kept);
        if !text && std::env::var("PBR_DESKTOP_ONLY").is_ok_and(|v| v == "text") {
            continue;
        }
        eprintln!("  ({name})");
        let mut run = Run::start(cfg, img, work, limit, boot, name)?;
        let result = run.steps(boot);
        let text = run.text();
        run.stop();
        all.push_str(&text);
        if let Err(e) = result {
            return Err(format!("{name}: {e}\n--- serial output ---\n{text}"));
        }
    }
    Ok(all)
}

impl<'a> Run<'a> {
    /// Starts QEMU for one boot, on fresh disks unless it follows another on the same ones.
    fn start(
        cfg: &'a Config,
        image: &'a Path,
        work: &Path,
        limit: Duration,
        boot: Boot,
        name: &str,
    ) -> Result<Run<'a>, String> {
        let tag = qemu::tag(cfg);
        let log = work.join(format!("{name}-{tag}.txt"));
        let _ = fs::remove_file(&log);
        let fresh = matches!(boot, Boot::First | Boot::Text);
        // The dana boot's clock (the guest's real-time clock, which the kernel reads at start)
        // begins just before London's clocks change, not at the host's time; the others' at the
        // host's time, which the taskbar's clock is checked against. The test network's NTP is
        // told the same time either way, so it doesn't step the clock away from it.
        let clock = if boot == Boot::Dana { LONDON_SPRING - CLOCK_LEAD } else { host_seconds() };
        let (mut cmd, testnet) =
            qemu::command_on(cfg, image, work, true, fresh, true, Some(clock))?;
        if matches!(boot, Boot::Text | Boot::Tried | Boot::Kept) {
            cmd = qemu::keeping(&cmd, image);
        }
        cmd.args(["-display", "none", "-monitor", "none"]);
        let two = cfg.screens == Screens::TwoVirtioGpu;
        let vnc_path = work.join(format!("vnc-desktop-{tag}.sock"));
        let _ = fs::remove_file(&vnc_path);
        if two {
            cmd.arg("-vnc").arg(format!("unix:{},display=gpu2,head=1", vnc_path.display()));
        }
        cmd.arg("-serial").arg(format!("file:{}", log.display()));
        if boot == Boot::Dana {
            cmd.arg("-rtc").arg(format!("base={}", iso_utc(clock)));
        }
        if cfg.arch == "x86_64" {
            cmd.args(["-serial", "null"]);
        }
        let qmp_path = work.join(format!("qmp-desktop-{tag}.sock"));
        let _ = fs::remove_file(&qmp_path);
        cmd.arg("-qmp").arg(format!("unix:{},server=on,wait=off", qmp_path.display()));
        cmd.stdout(Stdio::null()).stderr(Stdio::piped());
        let child = cmd.spawn().map_err(|e| format!("couldn't start QEMU: {e}"))?;
        let mut run = Run {
            cfg,
            image,
            log,
            child,
            qmp: Qmp::new(qmp_path, qemu::input_screen(cfg, true)),
            vnc: None,
            started: Instant::now(),
            limit,
            _testnet: testnet,
        };
        if two {
            match qemu::plug(&vnc_path) {
                Ok(v) => run.vnc = Some(v),
                Err(e) => {
                    run.stop();
                    return Err(format!("plugging in the second screen: {e}"));
                }
            }
        }
        Ok(run)
    }
}

impl Run<'_> {
    fn text(&self) -> String {
        qemu::read_log(&self.log).replace('\r', "")
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// The registers of every core, with the kernel's functions named: for a boot that hung.
    fn registers(&mut self) -> String {
        let regs = self.qmp.registers(self.cfg.cores);
        qemu::name_addresses(regs, self.cfg, self.image)
    }

    /// Waits until `ready` says the serial output shows what it should. Fails at once if the
    /// test failed, the kernel stopped or QEMU ended, and after `STEP` (or the whole boot's
    /// limit) if it never shows.
    fn wait(&mut self, what: &str, ready: impl Fn(&str) -> bool) -> Result<String, String> {
        self.wait_up_to(STEP, what, ready)
    }

    /// Waits for a line containing `line` that may take longer than a step.
    fn wait_for(&mut self, line: &str, limit: Duration) -> Result<(), String> {
        eprintln!("  (waiting for: {line})");
        self.wait_up_to(limit, line, |t| t.contains(line)).map(|_| ())
    }

    fn wait_up_to(
        &mut self,
        limit: Duration,
        what: &str,
        ready: impl Fn(&str) -> bool,
    ) -> Result<String, String> {
        let end = Instant::now() + limit;
        loop {
            let text = self.text();
            if ready(&text) {
                return Ok(text);
            }
            if let Some(at) = text.find("Desktop test FAILED") {
                let line = text[at..].lines().next().unwrap_or_default();
                return Err(format!("waiting for {what}: {line}"));
            }
            if text.contains("\nException on core") || text.contains("The kernel stopped because") {
                std::thread::sleep(Duration::from_secs(3));
                let regs = self.registers();
                return Err(format!("waiting for {what}: the kernel stopped\n{regs}"));
            }
            if let Ok(Some(st)) = self.child.try_wait() {
                return Err(format!("waiting for {what}: QEMU stopped ({st})"));
            }
            if Instant::now() > end || self.started.elapsed() > self.limit {
                // The scheduler's state goes to the serial log, before the registers.
                self.qmp.ask_for_state(self.cfg);
                let regs = self.registers();
                let _ = fs::write(self.log.with_extension("registers.txt"), &regs);
                return Err(format!("waiting for {what}: it didn't happen\n{regs}"));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Waits for a line containing `line`.
    fn line(&mut self, line: &str) -> Result<String, String> {
        eprintln!("  (waiting for: {line})");
        self.wait(line, |t| t.contains(line))
    }

    /// Waits for `line` to have been written at least `n` times.
    fn lines(&mut self, line: &str, n: usize) -> Result<(), String> {
        eprintln!("  (waiting for: {line} x{n})");
        self.wait(line, |t| t.matches(line).count() >= n).map(|_| ())
    }

    /// Waits for a description that `ok` accepts, and returns it.
    fn view(&mut self, what: &str, ok: impl Fn(&View) -> bool) -> Result<View, String> {
        eprintln!("  (waiting for the screens to show: {what})");
        let text = self.wait(what, |t| last_view(t).is_some_and(|v| ok(&v)))?;
        last_view(&text).ok_or_else(|| "no description".into())
    }

    /// Moves the pointer to (`x`, `y`) in the space with the mouse, from where the
    /// description says it is, and waits for it to get there.
    ///
    /// A relative move can land somewhere else now and then (seen once in Stress: a long move
    /// ran into the screen's corner), so it is put right from wherever it landed, a few times.
    fn move_to(&mut self, x: i32, y: i32) -> Result<View, String> {
        if self.cfg.usb_desktop() {
            return self.tablet_to(x, y);
        }
        let rel = |axis: &str, v: i32| {
            format!(r#"{{"type":"rel","data":{{"axis":"{axis}","value":{v}}}}}"#)
        };
        for _ in 0..4 {
            let at = last_view(&self.text()).and_then(|v| v.pointer).unwrap_or((0, 0));
            let (dx, dy) = (x - at.0, y - at.1);
            if (dx, dy) == (0, 0) {
                break;
            }
            self.qmp.send(true, &[rel("x", dx), rel("y", dy)])?;
            // Until the description shows the pointer somewhere new (or a few seconds pass).
            let end = Instant::now() + Duration::from_secs(5);
            while Instant::now() < end {
                let now = last_view(&self.text()).and_then(|v| v.pointer);
                if now.is_some_and(|p| p != at) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            // Give a move split in parts time to finish before judging where it landed.
            std::thread::sleep(Duration::from_millis(300));
        }
        self.view(&format!("the pointer at {x},{y}"), |v| v.pointer == Some((x, y)))
    }

    /// [`move_to`](Self::move_to) with the USB tablet (the Roxy-like configuration, which has no
    /// mouse in its desktop boot): an absolute position on the screen showing (`x`, `y`), which
    /// lands exactly.
    fn tablet_to(&mut self, x: i32, y: i32) -> Result<View, String> {
        let view = last_view(&self.text()).ok_or("no description of the screens yet")?;
        let s = view
            .screens
            .iter()
            .find(|s| x >= s.x && y >= s.y && x < s.x + s.width && y < s.y + s.height)
            .ok_or_else(|| format!("no screen shows {x},{y}"))?;
        // QEMU's tablets measure 0 to 32767 across the screen; aim at the middle of the pixel.
        let at = |v: i32, len: i32| {
            ((2 * i64::from(v) + 1) * 32767 / (2 * i64::from(len.max(1)))) as u32
        };
        let abs = |axis: &str, v: u32| {
            format!(r#"{{"type":"abs","data":{{"axis":"{axis}","value":{v}}}}}"#)
        };
        let (ax, ay) = (at(x - s.x, s.width), at(y - s.y, s.height));
        self.qmp.send(true, &[abs("x", ax), abs("y", ay)])?;
        self.view(&format!("the pointer at {x},{y}"), |v| v.pointer == Some((x, y)))
    }

    fn button(&mut self, down: bool) -> Result<(), String> {
        let b = format!(r#"{{"type":"btn","data":{{"button":"left","down":{down}}}}}"#);
        self.qmp.send(true, &[b])?;
        std::thread::sleep(Duration::from_millis(150));
        Ok(())
    }

    fn click_at(&mut self, x: i32, y: i32) -> Result<(), String> {
        self.move_to(x, y)?;
        self.button(true)?;
        self.button(false)
    }

    /// A click of the right button at (`x`, `y`): a right-click menu.
    fn right_click_at(&mut self, x: i32, y: i32) -> Result<(), String> {
        self.move_to(x, y)?;
        for down in [true, false] {
            let b = format!(r#"{{"type":"btn","data":{{"button":"right","down":{down}}}}}"#);
            self.qmp.send(true, &[b])?;
            std::thread::sleep(Duration::from_millis(150));
        }
        Ok(())
    }

    /// Presses keys in order and lets them go the other way round (QEMU's names for them).
    fn chord(&mut self, keys: &[&str]) -> Result<(), String> {
        let key = |name: &str, down: bool| {
            format!(
                r#"{{"type":"key","data":{{"down":{down},"key":{{"type":"qcode","data":"{name}"}}}}}}"#
            )
        };
        for k in keys {
            self.qmp.send(true, &[key(k, true)])?;
            std::thread::sleep(Duration::from_millis(40));
        }
        for k in keys.iter().rev() {
            self.qmp.send(true, &[key(k, false)])?;
            std::thread::sleep(Duration::from_millis(40));
        }
        Ok(())
    }

    /// Clicks with the tablet tied to the first screen, at (`x`, `y`) on it (logical pixels;
    /// `screen` is that screen's line).
    fn tablet_click(&mut self, screen: &ScreenLine, x: i32, y: i32) -> Result<(), String> {
        let target = match self.cfg.screens {
            Screens::TwoVirtioGpu => r#""device":"gpu2","head":0,"#,
            _ => "",
        };
        // QEMU's tablets measure 0 to 32767 across the screen; aim at the middle of the
        // logical pixel.
        let at = |v: i32, len: i32| {
            ((2 * i64::from(v) + 1) * 32767 / (2 * i64::from(len.max(1)))) as u32
        };
        let abs = |axis: &str, v: u32| {
            format!(r#"{{"type":"abs","data":{{"axis":"{axis}","value":{v}}}}}"#)
        };
        let button =
            |down: bool| format!(r#"{{"type":"btn","data":{{"button":"left","down":{down}}}}}"#);
        let (ax, ay) = (at(x - screen.x, screen.width), at(y - screen.y, screen.height));
        for events in [vec![abs("x", ax), abs("y", ay)], vec![button(true)], vec![button(false)]] {
            self.qmp.command(&format!(
                r#"{{"execute":"input-send-event","arguments":{{{target}"events":[{}]}}}}"#,
                events.join(",")
            ))?;
            std::thread::sleep(Duration::from_millis(150));
        }
        Ok(())
    }

    /// QEMU's name and head for screen `number` of the description.
    fn qemu_screen(&self, view: &View, number: u32) -> Result<(&'static str, u32), String> {
        match self.cfg.screens {
            Screens::TwoVirtioGpu => {
                // The screens are numbered in device order; the first is head 0. A screen
                // plugged in again gets a new number, but is still the second.
                let i = view.screens.iter().position(|s| s.number == number).ok_or("no screen")?;
                Ok(("gpu2", i as u32))
            }
            _ => Ok(("gpu", 0)),
        }
    }

    /// Waits until the screen showing point (`x`, `y`) of the space has `colour` there.
    fn colour_at(&mut self, view: &View, x: i32, y: i32, colour: u32) -> Result<(), String> {
        let s = view
            .screens
            .iter()
            .find(|s| {
                s.mirrors == 0 && x >= s.x && y >= s.y && x < s.x + s.width && y < s.y + s.height
            })
            .ok_or(format!("no screen shows {x},{y}"))?
            .clone();
        let (device, head) = self.qemu_screen(view, s.number)?;
        let factor = (s.scale / 100).max(1) as i32;
        let (px, py) = ((x - s.x) * factor, (y - s.y) * factor);
        let file = self.log.with_extension(format!("{device}-{head}.ppm"));
        let end = Instant::now() + PICTURE;
        loop {
            let _ = fs::remove_file(&file);
            self.qmp.screendump(device, head, &file)?;
            let bytes = fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let shot = pictures::read_ppm(&bytes)?;
            let got = shot.pixels.get((py as u32 * shot.width + px as u32) as usize).copied();
            if got == Some(colour) {
                let _ = fs::remove_file(&file);
                return Ok(());
            }
            if Instant::now() > end {
                return Err(format!(
                    "screen {} at {px},{py} is {got:06x?}, not {colour:06x} (screenshot kept: {})",
                    s.number,
                    file.display()
                ));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Plugs the second screen in (`true`) or out.
    fn plug(&mut self, on: bool) -> Result<(), String> {
        let (w, h) = if on { qemu::SECOND_SCREEN } else { (0, 0) };
        self.vnc.as_mut().ok_or("no second screen")?.set_size(w, h)
    }

    fn steps(&mut self, boot: Boot) -> Result<(), String> {
        match boot {
            Boot::First => self.first(),
            Boot::Second => self.second(),
            Boot::Dana => self.dana(),
            Boot::Text => self.text_mode(),
            Boot::Tried => self.update_tried(),
            Boot::Kept => self.update_kept(),
        }
    }

    /// Waits for the input devices, and the desktop drawn (with the screens arranged as its
    /// `screens.txt` says, on two screens): QEMU drops input sent to a device whose driver
    /// isn't listening yet.
    fn desktop_ready(&mut self, times: usize) -> Result<(), String> {
        self.desktop_up(times)?;
        if self.cfg.screens == Screens::TwoVirtioGpu {
            self.lines("desktop: arranged 2 screens from screens.txt", times)?;
            self.view("the second screen at 2x", |v| v.screens.iter().any(|s| s.scale == 200))?;
        }
        Ok(())
    }

    /// Waits for the input service to be using the keyboard and pointer: USB ones on the
    /// Roxy-like configuration, virtio ones elsewhere.
    fn inputs_up(&mut self) -> Result<(), String> {
        if self.cfg.usb_desktop() {
            self.line("input: using QEMU USB Keyboard")?;
            self.line("input: using QEMU USB Tablet").map(|_| ())
        } else {
            self.line("input: using QEMU Virtio Keyboard")?;
            self.line("input: using QEMU Virtio Mouse").map(|_| ())
        }
    }

    /// Waits for the input devices and the desktop, without the screens arranged (a user with
    /// no `screens.txt`, such as dana).
    fn desktop_up(&mut self, times: usize) -> Result<(), String> {
        self.inputs_up()?;
        // (Only now: QEMU makes its control socket a moment after it starts.)
        self.qmp.connect()?;
        match self.cfg.screens {
            Screens::TwoVirtioGpu => self.lines("display: 2 tablets.", times)?,
            Screens::FirmwareWithTablet => self.lines("display: 1 tablets.", times)?,
            Screens::Firmware => {}
        }
        self.lines("desktop: ready", times)
    }

    /// Keeps a screenshot of every screen beside the log, as `NAME-<what>-<screen>.ppm`: what
    /// the desktop looks like, for people (they aren't compared with anything).
    fn keep_screens(&mut self, what: &str) -> Result<(), String> {
        std::thread::sleep(Duration::from_secs(2));
        let heads = if self.cfg.screens == Screens::TwoVirtioGpu { 2 } else { 1 };
        let device = if self.cfg.screens == Screens::TwoVirtioGpu { "gpu2" } else { "gpu" };
        for head in 0..heads {
            let file = self.log.with_extension(format!("{what}-{head}.ppm"));
            self.qmp.screendump(device, head, &file)?;
        }
        Ok(())
    }

    /// Opens the start menu with the Windows key and clicks `item` in it (the desktop says
    /// where each is).
    fn choose_from_start_menu(&mut self, item: &str, times: usize) -> Result<(), String> {
        // The desktop opens the menu as a popup, which needs the key's serial within a second;
        // a desktop still busy redrawing its wallpapers (the screens changed just before)
        // can miss that, and the menu doesn't open. A person presses the key again, and so
        // does the runner, up to four times. But a press may only be slow, not lost (under
        // emulation with KPTI, a busy desktop can take more than the 20 seconds): then the
        // press after it closes the menu it opened. So the runner goes on only when the menu
        // is open now, and has stayed open for a moment.
        let open_now = |text: &str| {
            let opened = text.rfind("desktop: start menu open");
            opened.is_some() && opened > text.rfind("desktop: start menu closed")
        };
        let mut tries = 0;
        loop {
            self.chord(&["meta_l"])?;
            tries += 1;
            let ready =
                |t: &str| t.matches("desktop: start menu open").count() >= times && open_now(t);
            let end = Instant::now() + Duration::from_secs(20);
            while !ready(&self.text()) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(200));
            }
            if ready(&self.text()) {
                std::thread::sleep(Duration::from_secs(1));
                if open_now(&self.text()) {
                    break;
                }
                eprintln!("  (the start menu closed again: a late press)");
            } else {
                eprintln!("  (the start menu didn't open: pressing the key again)");
            }
            if tries == 4 {
                return Err("the start menu didn't stay open".into());
            }
        }
        self.lines("desktop: start menu open", times)?;
        // The desktop says where each choice is after it says the menu is open, Shut down
        // last: wait for all of them.
        self.lines("desktop: menu Shut down at ", times)?;
        if times == 2 {
            self.keep_screens("start-menu")?;
        }
        let text = self.text();
        let want = format!("desktop: menu {item} at ");
        let at = text
            .lines()
            .rev()
            .find_map(|l| l.split_once(want.as_str()).map(|(_, r)| r.trim().to_string()))
            .ok_or(format!("the start menu has no {item}"))?;
        let (x, y) = pair(&at, ',').ok_or(format!("the start menu's {item} at {at}"))?;
        self.click_at(x, y)
    }

    /// Waits for QEMU to stop by itself, for `reason` (`guest-reset`: told not to restart, it
    /// stops; `guest-shutdown`: turned off).
    fn stopped(&mut self, reason: &str) -> Result<(), String> {
        let end = Instant::now() + Duration::from_secs(120);
        while !matches!(self.child.try_wait(), Ok(Some(_))) {
            if Instant::now() > end {
                return Err(format!("the machine didn't stop ({reason}) in 2 minutes"));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        match self.qmp.shutdown_reason().as_deref() {
            Some(r) if r == reason => Ok(()),
            other => Err(format!("QEMU stopped for the reason {other:?}, not {reason}")),
        }
    }

    /// Waits for the shell's prompt (the console mirrors what it shows to the serial port),
    /// then types `line` into it.
    fn shell(&mut self, line: &str) -> Result<(), String> {
        self.line("[console] [console:read] ")?;
        self.qmp.connect()?;
        std::thread::sleep(Duration::from_millis(500));
        self.qmp.type_line(line)
    }

    /// The second boot, on the same disks: the note saved in the first is found, the screens are
    /// where `screens.txt` says, the Welcome window doesn't open again, and through it the user
    /// `dana` is made, which restarts the machine.
    fn second(&mut self) -> Result<(), String> {
        self.desktop_ready(1)?;
        self.line("Desktop test: after restarting")?;
        self.line("Desktop test passed")?;
        // Answered in the first boot, the Welcome window doesn't open again.
        if self.count("welcome: open.") != 0 {
            return Err("the Welcome window opened again after it was answered".into());
        }
        self.after_restarting()?;
        self.welcome_make_user()
    }

    /// The third boot on the same disks: dana, made in the second, is logged in (not chris),
    /// isn't welcomed again, and the start menu's Shut down turns the machine off (on x86-64
    /// UEFI, the power button does).
    fn dana(&mut self) -> Result<(), String> {
        // Dana has no `screens.txt`: the screens are as the display server first puts them.
        self.desktop_up(1)?;
        self.line("users: dana (administrator) is logged in")?;
        self.line("Desktop test: as dana")?;
        self.line("Desktop test passed")?;
        if self.count("users: chris (") != 0 {
            return Err("chris was logged in as well as dana".into());
        }
        std::thread::sleep(Duration::from_secs(2));
        if self.count("welcome: open.") != 0 {
            return Err("the Welcome window opened for dana, who was made through it".into());
        }
        self.clock_change()?;
        // On the Roxy-like configuration the USB keyboard, its only one, is pulled out and
        // plugged back in (note 0031, section 3): typing carries on, as the keys below show.
        if self.cfg.usb_desktop() {
            let seen = self.count("input: using QEMU USB Keyboard");
            self.qmp.command(r#"{"execute":"device_del","arguments":{"id":"usbkbd"}}"#)?;
            self.line("devmgr: usb 0000:00:1d.0-1:0: unplugged.")?;
            self.qmp.command(
                r#"{"execute":"device_add","arguments":{"driver":"usb-kbd","id":"usbkbd","bus":"ehci.0","port":"1","display":"gpu"}}"#,
            )?;
            self.lines("input: using QEMU USB Keyboard", seen + 1)?;
        }
        // Shut down asks first (note 0024, Changes); Escape says no, and nothing happens.
        self.choose_from_start_menu("Shut down", 1)?;
        self.line("desktop: asking: Shut down?")?;
        self.view("the question", |v| v.window("Shut down").is_some_and(|w| w.is("focused")))?;
        self.chord(&["esc"])?;
        self.line("desktop: shut down cancelled")?;
        self.view("the question gone", |v| v.window("Shut down").is_none())?;
        // A row is chosen only when the button is let go over it: pressed on Shut down and let
        // go off the menu, nothing is asked.
        self.chord(&["meta_l"])?;
        self.lines("desktop: start menu open", 2)?;
        self.lines("desktop: menu Shut down at ", 2)?;
        let text = self.text();
        let at = text
            .lines()
            .rev()
            .find_map(|l| l.split_once("desktop: menu Shut down at ").map(|(_, r)| r.trim()))
            .and_then(|r| pair(r, ','))
            .ok_or("no Shut down in the start menu")?;
        let first = self.view("a screen", |v| v.screen(1).is_some())?;
        let first = first.screen(1).cloned().ok_or("no screen 1")?;
        self.move_to(at.0, at.1)?;
        self.button(true)?;
        self.move_to(first.x + first.width / 2, first.y + first.height / 3)?;
        self.button(false)?;
        std::thread::sleep(Duration::from_secs(2));
        if self.count("desktop: asking: Shut down?") != 1 {
            return Err("Shut down was chosen by a press let go off the menu".into());
        }
        let closed = self.count("desktop: start menu closed");
        self.chord(&["meta_l"])?;
        self.lines("desktop: start menu closed", closed + 1)?;
        // On x86-64 UEFI the power button turns it off (note 0031, section 3): QEMU's
        // `system_powerdown` presses it, the ACPI service sees the SCI, and the users service
        // does what Shut down does. Elsewhere the menu's is used.
        if self.cfg.arch == "x86_64" && !self.cfg.bios {
            self.qmp.command(r#"{"execute": "system_powerdown"}"#)?;
            self.line("acpi: the power button was pressed.")?;
            self.line("users: the power button asked to turn the computer off")?;
            return self.stopped("guest-shutdown");
        }
        // On the Roxy-like configuration, the stick it started from is pulled out instead (note
        // 0030, section 8; note 0031, section 3): the desktop says nothing more can be saved,
        // with Restart, which Enter chooses. That boot has nothing to check after it.
        if self.cfg.usb_desktop() {
            self.qmp.command(r#"{"execute":"device_del","arguments":{"id":"stickdev"}}"#)?;
            self.line("The disk PrettyBigRock started from was removed")?;
            self.line("desktop: notice: The start-up disk was removed")?;
            std::thread::sleep(Duration::from_secs(1));
            self.chord(&["ret"])?;
            self.line("users: dana asked to restart")?;
            return self.stopped("guest-reset");
        }
        // And asked again, its button says yes.
        self.choose_from_start_menu("Shut down", 3)?;
        self.lines("desktop: asking: Shut down?", 2)?;
        self.lines("desktop: question button at ", 2)?;
        let text = self.text();
        let (bx, by) = text
            .lines()
            .rev()
            .find_map(|l| l.split_once("desktop: question button at ").map(|(_, r)| r.trim()))
            .and_then(|r| pair(r, ','))
            .ok_or("no place for the question's button")?;
        let v = self.view("the question", |v| v.window("Shut down").is_some())?;
        let q = v.window("Shut down").cloned().ok_or("no question")?;
        self.click_ending(q.x + bx, q.y + by)?;
        self.line("users: dana asked to turn the computer off")?;
        self.stopped("guest-shutdown")
    }

    /// The Welcome window as the first boot finds it (note 0024, section 6a): opened by the
    /// desktop at start, saying the files are on the system volume (the test disk's `Home`) and
    /// who is using it; Carry on answers it, and it closes.
    fn welcome_carry_on(&mut self) -> Result<(), String> {
        // The Roxy-like configuration's system volume is the stick's, chosen because the
        // machine started from it, over the test GPT disk's own `Home` (note 0030, section 7).
        if self.cfg.usb_desktop() {
            self.line("users: the system volume is \"Home\", with 2 users, on the disk the machine started from.")?;
        }
        self.line("welcome: page disk")?;
        self.line("welcome: open.")?;
        let g = self.program_view("welcome", "its words", |g| g.widget("words").is_some())?;
        let words = g.widget("words").map(|w| w.label.clone()).unwrap_or_default();
        if !words.contains("the disk \"Home\"") || !words.contains("as Chris.") {
            return Err(format!("the Welcome window says {words:?}"));
        }
        self.view("Welcome drawn and focused", |v| {
            v.window("Welcome").is_some_and(|w| w.is("drawn") && w.is("focused"))
        })?;
        self.click_program_widget("welcome", "Welcome", "carry")?;
        self.line("welcome: answered")?;
        self.line("welcome: closing")?;
        self.line("Desktop test: Welcome answered")?;
        self.view("Welcome gone", |v| v.window("Welcome").is_none()).map(|_| ())
    }

    /// Opens the Welcome window from the start menu, types "Dana" (the name box has the
    /// keyboard), presses Make my user, and then Restart now: the users service adds dana,
    /// first, and the machine restarts.
    fn welcome_make_user(&mut self) -> Result<(), String> {
        self.launch_app("Welcome", "welcome")?;
        self.line("welcome: page disk")?;
        self.program_view("welcome", "the name box focused", |g| {
            g.focused().is_some_and(|w| w.key.as_deref() == Some("name"))
        })?;
        self.type_typed("Dana")?;
        self.program_view("welcome", "Dana typed", |g| {
            g.widget("name").is_some_and(|w| w.value == "Dana")
        })?;
        self.click_program_widget("welcome", "Welcome", "make")?;
        self.line("users: added dana, who is logged in from the next start.")?;
        self.line("welcome: answered")?;
        self.line("welcome: page done")?;
        self.click_program_widget("welcome", "Welcome", "restart")?;
        self.line("users: chris asked to restart")?;
        self.stopped("guest-reset")
    }

    /// What the second boot checks of note 0026 section 7's table before shutting down, with
    /// the root program's test done: the desktop as drawn on the host, the taskbar's clock,
    /// an app launched from its icon, what the first boot saved, keyboard layouts, and
    /// minimising from the title bar and the taskbar.
    fn after_restarting(&mut self) -> Result<(), String> {
        self.desktop_pictures()?;
        self.clock()?;
        // Terminal, from its icon on the desktop.
        let w = self.icon_launch("terminal", "Terminal")?;
        self.line("terminal: [console:read] ")?;
        // The system volume's name under `/Volumes`: on the Roxy-like configuration both the
        // test GPT disk and the stick (the system volume) are "Home", and the stick's comes
        // second.
        let system = if self.cfg.usb_desktop() { "Home 2" } else { "Home" };
        let logs = format!("ls \"/Volumes/{system}/System/logs\"");
        let next = format!("cat \"/Volumes/{system}/System/logs/next.txt\"");
        // What the first boot saved through Notepad and Paint is still there.
        for (line, shows) in [
            ("ls Documents", "terminal: [console] rock notes.txt"),
            ("ls Pictures", "terminal: [console] Drawing 1.png"),
            // The first start's log was kept on the system volume, and this is the second
            // (note 0032): the next to be numbered is the third.
            (logs.as_str(), "terminal: [console] start-0001.jsonl"),
            (next.as_str(), "terminal: [console] 3"),
        ] {
            self.terminal_line(line)?;
            self.line(shows)?;
        }
        // On a stick, a copy for Windows on the FAT32 partition `PBR LOGS` (note 0031,
        // Changes).
        if self.cfg.usb_desktop() {
            let listed = "terminal: [console] start-0001.jsonl";
            let before = self.count(listed);
            self.terminal_line("ls \"/Volumes/PBR LOGS\"")?;
            self.lines(listed, before + 1)?;
        }
        // A new time zone shows on the taskbar's clock at once: the desktop is told the
        // setting changed (note 0034), rather than reading it again on a timer. Then back.
        for zone in ["+02:00", "+00:00"] {
            let drawn = self.count("desktop: clock ");
            self.terminal_line(&format!("set timezone {zone}"))?;
            self.clock_in(&zone_of(zone)?, drawn + 1)?;
        }
        self.layouts()?;
        self.minimise(&w)?;
        self.close_app("Terminal", "terminal")
    }

    /// Compares each screen of the desktop just started, with no windows open, with the
    /// desktop drawn on the host by the desktop's own drawing code (`lib/desktop`): the
    /// wallpaper, on the main screen the icons and the taskbar. The clock is left out (and the
    /// pointer is put on it).
    fn desktop_pictures(&mut self) -> Result<(), String> {
        self.desktop_pictures_of(None)
    }

    /// As [`Run::desktop_pictures`], with the wallpaper the `wallpaper` setting names (none:
    /// the default).
    fn desktop_pictures_of(&mut self, wallpaper: Option<&str>) -> Result<(), String> {
        // The taskbar too: when the screens come after the desktop has started (they can, after
        // a restart), the wallpaper's window is made before the taskbar's, and a view between
        // the two isn't the finished desktop.
        let v = self.view("only the desktop's windows, the taskbar among them", |v| {
            v.window("Desktop \u{2014} Taskbar").is_some()
                && v.windows.iter().all(|w| w.title.starts_with("Desktop"))
        })?;
        let shown: Vec<ScreenLine> = v.screens.iter().filter(|s| s.mirrors == 0).cloned().collect();
        let bar = v.window("Desktop \u{2014} Taskbar").cloned().ok_or("no taskbar")?;
        let main =
            shown.iter().find(|s| s.number == bar.screen).cloned().ok_or("no main screen")?;
        let height = main.height - pbr_desktop::taskbar::HEIGHT;
        let empty = pbr_desktop::taskbar::Taskbar {
            width: main.width,
            start_open: false,
            buttons: &[],
            time: "",
            date: "",
            extras: &[],
        };
        let c = empty.clock_rect();
        let clock = pbr_draw::Rect::new(c.x, height + c.y, c.width, c.height);
        self.move_to(main.x + clock.x + clock.width / 2, main.y + clock.y + clock.height / 2)?;
        // The icons, in the desktop's order: the last of its `icon` lines, one per app.
        let text = self.text();
        let apps: usize = text
            .lines()
            .rev()
            .find_map(|l| l.split_once("desktop: ready, ").and_then(|(_, r)| r.split_once(' ')))
            .and_then(|(n, _)| num(n))
            .ok_or("the desktop didn't say how many apps")?;
        let mut icons: Vec<(pbr_desktop::icons::Icon, String)> = text
            .lines()
            .rev()
            .filter_map(|l| icon_line(l).map(|(_, title, icon, _)| (icon, title)))
            .take(apps)
            .collect();
        icons.reverse();
        for s in &shown {
            let f = (s.scale / 100).max(1);
            let (pw, ph) = (s.width as u32 * f, s.height as u32 * f);
            // The default wallpaper, the photo (note 0040, section 6), made by the same code
            // the desktop uses, so every pixel must match.
            use pbr_desktop::wallpapers::{self, Kind};
            let mut want = match wallpapers::named(wallpaper).kind {
                Kind::Photo(p) => pbr_desktop::photo::cover(&p, pw, ph)
                    .map_err(|e| format!("the photo wallpaper on the host: {e:?}"))?,
                Kind::Drawn => {
                    let mut px = vec![0u32; (pw * ph) as usize];
                    pbr_desktop::wallpaper::draw(&mut px, pw, ph, pw, f);
                    px
                }
            };
            let mut skip = None;
            if s.number == main.number {
                let mut canvas =
                    pbr_draw::Canvas::new(&mut want, pw, ph, pw).ok_or("no canvas")?.with_scale(f);
                let list: Vec<pbr_desktop::shortcuts::Shortcut<'_>> = icons
                    .iter()
                    .map(|(icon, label)| pbr_desktop::shortcuts::Shortcut { icon: *icon, label })
                    .collect();
                pbr_desktop::shortcuts::draw(&mut canvas, &list, None, height);
                let r = pbr_draw::Rect::new(0, height, s.width, pbr_desktop::taskbar::HEIGHT);
                empty.draw(&mut canvas.sub(r));
                skip = Some(clock);
            }
            self.compare_screen(&v, s, &want, skip, &format!("desktop-{}", s.number))?;
        }
        Ok(())
    }

    /// Compares what screen `s` shows with `want` (its pixels, `0xRRGGBB`, the spare byte
    /// ignored), but for the rectangle `skip` (in logical pixels, from the screen's corner),
    /// trying again for a while: the desktop draws its wallpapers when it has nothing else to
    /// do. The screenshot is kept beside the log as `NAME.png` either way.
    fn compare_screen(
        &mut self,
        v: &View,
        s: &ScreenLine,
        want: &[u32],
        skip: Option<pbr_draw::Rect>,
        name: &str,
    ) -> Result<(), String> {
        let (device, head) = self.qemu_screen(v, s.number)?;
        let f = (s.scale / 100).max(1) as i32;
        let shot_file = self.log.with_extension(format!("{name}.ppm"));
        let kept = self.log.with_extension(format!("{name}.png"));
        let skipped = |x: i32, y: i32| {
            skip.is_some_and(|r| {
                x >= r.x * f && x < (r.x + r.width) * f && y >= r.y * f && y < (r.y + r.height) * f
            })
        };
        let end = Instant::now() + PICTURE;
        loop {
            let _ = fs::remove_file(&shot_file);
            self.qmp.screendump(device, head, &shot_file)?;
            let bytes =
                fs::read(&shot_file).map_err(|e| format!("{}: {e}", shot_file.display()))?;
            let _ = fs::remove_file(&shot_file);
            let shot = pictures::read_ppm(&bytes)?;
            if shot.pixels.len() != want.len() {
                return Err(format!(
                    "screen {} is {}x{} pixels, not {}x{}",
                    s.number,
                    shot.width,
                    shot.height,
                    s.width * f,
                    s.height * f
                ));
            }
            let w = shot.width as i32;
            let differ = shot.pixels.iter().zip(want).enumerate().find_map(|(i, (p, r))| {
                let (x, y) = (i as i32 % w, i as i32 / w);
                ((p & 0xFF_FFFF) != (r & 0xFF_FFFF) && !skipped(x, y)).then_some((x, y, *p, *r))
            });
            let png = pbr_testpng::Picture {
                width: shot.width,
                height: shot.height,
                pixels: shot.pixels.iter().map(|p| p | 0xFF00_0000).collect(),
            };
            if let Ok(png) = pbr_testpng::encode(&png) {
                let _ = fs::write(&kept, png);
            }
            match differ {
                None => return Ok(()),
                Some((x, y, p, r)) if Instant::now() > end => {
                    return Err(format!(
                        "screen {} differs from the desktop drawn on the host at {x},{y}: \
                         {:06x}, not {:06x} (the screenshot is kept: {})",
                        s.number,
                        p & 0xFF_FFFF,
                        r & 0xFF_FFFF,
                        kept.display()
                    ));
                }
                Some(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        }
    }

    /// The taskbar's clock shows the time and date: the guest's clock is the host's (QEMU
    /// starts it from the host's, in UTC), and the test user's time zone is UTC (none set).
    fn clock(&mut self) -> Result<(), String> {
        self.clock_in(&pbr_tz::utc(), 1)
    }

    /// Waits for the clock to have been drawn at least `n` times, the last time showing the
    /// host's time (up to a few minutes ago: the line is written only when the clock changes)
    /// in `zone`: the time, the day and the zone's abbreviation, as the desktop's line
    /// `clock TIME DATE ABBREVIATION` gives them. It waits for that, rather than checking the
    /// `n`th line: the minute may tick over just before a change of time zone is drawn, which
    /// on a slow machine (ARM64 emulated) adds a line in the old zone first.
    fn clock_in(&mut self, zone: &pbr_tz::Zone, n: usize) -> Result<(), String> {
        let shows_the_time =
            |t: &str| {
                let Some(shown) = t.lines().rev().find_map(|l| {
                    l.split_once("desktop: clock ").map(|(_, r)| r.trim().to_string())
                }) else {
                    return false;
                };
                t.matches("desktop: clock ").count() >= n && shown_lately(&shown, zone)
            };
        let s = pbr_desktop::clock::local(host_seconds(), zone);
        self.wait(
            &format!("the taskbar's clock to show {} {} {}", s.time, s.date, s.abbreviation),
            shows_the_time,
        )
        .map(|_| ())
    }

    /// London's clocks going forward, seen on the taskbar with no key pressed (note 0041,
    /// Testing). This boot's clock starts [`CLOCK_LEAD`] seconds before 01:00 UTC on 28 March
    /// 2027: dana's time zone is set to Europe/London in Terminal, the clock shows a minute
    /// before 01:00 GMT, and then, with nothing sent to the machine, 02:00 BST: the desktop's
    /// timer went off at the change by itself. `date` then says BST, and the file picker,
    /// opened from Notepad, shows times in Europe/London, then in Africa/Johannesburg when
    /// Terminal sets that while the picker is open.
    fn clock_change(&mut self) -> Result<(), String> {
        self.icon_launch("terminal", "Terminal")?;
        self.line("terminal: [console:read] ")?;
        let drawn = self.count("desktop: clock ");
        self.terminal_line("set timezone Europe/London")?;
        // The first clock line in London's time (one in UTC may come first, if a minute
        // ticked over while the setting was typed).
        let london = |t: &str| {
            t.lines()
                .filter_map(|l| l.split_once("desktop: clock ").map(|(_, r)| r.trim()))
                .skip(drawn)
                .find(|r| r.ends_with(" GMT") || r.ends_with(" BST"))
                .map(String::from)
        };
        let text = self.wait("the clock on Europe/London", |t| london(t).is_some())?;
        let first = london(&text).unwrap_or_default();
        if !(first.starts_with("00:5") && first.ends_with("28 Mar 2027 GMT")) {
            return Err(format!(
                "the clock showed {first} on Europe/London, not a moment before 01:00 GMT on \
                 28 March 2027 (if the change has passed, the boot was slower than CLOCK_LEAD)"
            ));
        }
        // Nothing is sent to the machine from here until the clock has changed.
        self.line("desktop: clock 02:00 28 Mar 2027 BST")?;
        self.terminal_line("date")?;
        self.wait("date to say BST", |t| {
            t.lines().any(|l| {
                l.contains("[console]")
                    && l.contains("28 Mar 2027 02:0")
                    && l.trim_end().ends_with(" BST")
            })
        })?;
        // The file picker shows times in the user's zone too: it reads `timezone` through a
        // `pbr.users` that can do nothing but read and watch the settings, and says which
        // zone it used.
        self.icon_launch("notepad", "Notepad")?;
        let opened = self.count("picker: open for app");
        let cancelled = self.count("cancelled.");
        self.chord(&["ctrl", "o"])?;
        self.lines("picker: open for app", opened + 1)?;
        let text = self.text();
        let line = text.lines().rev().find(|l| l.contains("picker: open for app")).unwrap_or("");
        if !line.trim_end().ends_with("times in Europe/London.") || text.contains("picker: can't") {
            return Err(format!("the picker didn't use dana's time zone: {line}"));
        }
        // While it is open, the time zone changes in Terminal: the picker is told (note 0034)
        // and shows its times in the new one, without being opened again.
        self.focus_window("Terminal")?;
        self.terminal_line("set timezone Africa/Johannesburg")?;
        self.line("picker: times in Africa/Johannesburg now.")?;
        self.click_program_widget("picker", "File picker", "cancel")?;
        self.lines("cancelled.", cancelled + 1)?;
        // Until the picker's window has gone, for the reason in `close_app`: the focus passes
        // back to Notepad as it goes, and a description from before that would have the
        // runner click Notepad's taskbar button, minimising it (seen once on ARM64).
        self.view("the picker gone", |v| v.window("File picker").is_none())?;
        self.close_app("Notepad", "notepad")?;
        self.close_app("Terminal", "terminal")
    }

    /// Launches `app` with a double click on its desktop icon, and waits for its window,
    /// titled `title`, drawn and with the focus.
    fn icon_launch(&mut self, app: &str, title: &str) -> Result<WindowLine, String> {
        let text = self.line(&format!("desktop: icon {app} "))?;
        let (x, y) = text
            .lines()
            .rev()
            .filter_map(icon_line)
            .find(|(a, ..)| a == app)
            .map(|(.., at)| at)
            .ok_or(format!("no icon for {app}"))?;
        self.move_to(x, y)?;
        // The two clicks quickly (the desktop's double click is within half a second).
        for down in [true, false, true, false] {
            let b = format!(r#"{{"type":"btn","data":{{"button":"left","down":{down}}}}}"#);
            self.qmp.send(true, &[b])?;
            std::thread::sleep(Duration::from_millis(60));
        }
        self.line(&format!("desktop: launched {app} as app "))?;
        let v = self.view(&format!("{title} drawn and focused"), |v| {
            v.window(title).is_some_and(|w| w.is("drawn") && w.is("focused"))
        })?;
        v.window(title).cloned().ok_or(format!("no {title}"))
    }

    /// Keyboard layouts (note 0021), changed in Terminal with `set layout`: on the UK layout
    /// Shift+3 types £ and AltGr+4 €; on US international a circumflex then e types ê, and
    /// AltGr+n ñ. The keys are pressed by name (QEMU's), whatever they type.
    fn layouts(&mut self) -> Result<(), String> {
        let tries: [(&str, &[&[&str]], &str); 2] = [
            ("gb", &[&["shift", "3"], &["alt_r", "4"]], "\u{a3}\u{20ac}"),
            ("us-intl", &[&["shift", "6"], &["e"], &["alt_r", "n"]], "\u{ea}\u{f1}"),
        ];
        for (layout, keys, shows) in tries {
            self.terminal_line(&format!("set layout {layout}"))?;
            self.wait("Terminal's prompt", |t| {
                t.lines()
                    .rev()
                    .find(|l| l.contains("terminal: [console"))
                    .is_some_and(|l| l.contains("terminal: [console:read] "))
            })?;
            self.type_typed("echo ")?;
            for k in keys {
                self.chord(k)?;
            }
            self.chord(&["ret"])?;
            self.line(&format!("terminal: [console] {shows}"))?;
        }
        self.terminal_line("set layout us")
    }

    /// Minimises window `w` with its title bar's button and brings it back from the taskbar,
    /// then minimises and restores it with its taskbar button alone.
    fn minimise(&mut self, w: &WindowLine) -> Result<(), String> {
        let title = w.title.clone();
        let is = |state: &'static str| {
            let title = title.clone();
            move |v: &View| v.window(&title).is_some_and(|w| w.is(state))
        };
        // The minimise button: third from the right of the frame (`lib/compositor`'s
        // `decor.rs`: 22 apart, 16 across, 5 down from the frame's top).
        let v = self.view("the window", |v| v.window(&title).is_some())?;
        let w = v.window(&title).cloned().ok_or("no window")?;
        self.click_at(w.x + w.width + 1 - 3 * 22 + 8, w.y - 27 + 5 + 8)?;
        self.view(&format!("{title} minimised"), is("minimised"))?;
        self.taskbar_click(&title)?;
        self.view(&format!("{title} back"), is("focused"))?;
        self.taskbar_click(&title)?;
        self.view(&format!("{title} minimised from the taskbar"), is("minimised"))?;
        self.taskbar_click(&title)?;
        self.view(&format!("{title} back again"), is("focused")).map(|_| ())
    }

    /// Clicks the taskbar button of the window titled `title`, where the desktop last said it
    /// was.
    fn taskbar_click(&mut self, title: &str) -> Result<(), String> {
        let want = format!("desktop: taskbar \"{title}\" at ");
        let text = self.line(&want)?;
        let at = text
            .lines()
            .rev()
            .find_map(|l| l.split_once(want.as_str()).map(|(_, r)| r))
            .and_then(|r| pair(r.split_whitespace().next()?, ','))
            .ok_or(format!("no taskbar button for {title}"))?;
        self.click_at(at.0, at.1)
    }

    /// Clicks at (`x`, `y`) where the click turns the machine off: QEMU may stop before the
    /// button is let go (it is acted on when let go, but a fast machine, KVM's, is done before
    /// the runner's next message), so a refused write then is not a failure; whether the
    /// machine turned itself off is checked after, by why QEMU stopped.
    fn click_ending(&mut self, x: i32, y: i32) -> Result<(), String> {
        self.move_to(x, y)?;
        self.button(true)?;
        match self.button(false) {
            Err(e) if matches!(self.child.try_wait(), Ok(Some(_))) || e.contains("Broken pipe") => {
                eprintln!("  (QEMU stopped as the button was let go: {e})");
                Ok(())
            }
            other => other,
        }
    }

    /// The text-mode boot: the console instead of the display server, and the shell on it, which
    /// refuses to install what isn't an update, and installs what is.
    fn text_mode(&mut self) -> Result<(), String> {
        self.text_up()?;
        self.shell("update \"/Volumes/PBR BOOT/PBR/cmdline.txt\"")?;
        self.line("that file isn't an update, or part of it is missing")?;
        self.shell("update \"/Volumes/PBR BOOT/UPDATE.PBU\"")?;
        // Over 100 MiB written and read back, on an emulated machine.
        self.wait_for("+update is installed", Duration::from_secs(900))?;
        self.shell("update")?;
        self.line("+update starts at the next restart")?;
        self.shell("reboot")?;
        self.stopped("guest-reset")
    }

    /// The update's one try: it is kept after a minute of nothing going wrong.
    fn update_tried(&mut self) -> Result<(), String> {
        self.line("Slot B: PrettyBigRock")?;
        self.line("an update, signed and whole; trying it once")?;
        self.text_up()?;
        self.shell("update")?;
        self.line("It is new here, and being tried")?;
        self.wait_for("the system in slot B is now the one in use", Duration::from_secs(300))?;
        // Its loaders are put in place only now, and the next start is from them.
        for name in ["BOOTX64.EFI", "BOOTAA64.EFI", "the BIOS loader"] {
            self.wait_for(&format!("update: {name} has been replaced."), Duration::from_secs(120))?;
        }
        self.shell("reboot")?;
        self.stopped("guest-reset")
    }

    /// The start after that: slot B, and nothing to try.
    fn update_kept(&mut self) -> Result<(), String> {
        let text = self.line("Slot B: PrettyBigRock")?;
        // These are the update's own loaders (note 0042, Changes); they must know where they are.
        self.line("Started from:")?;
        if self.text().contains("Started from:  an unknown partition") {
            return Err("the new loader doesn't know which partition it is in".into());
        }
        if text.contains("trying it once") {
            return Err("the update is being tried again, after a good start".into());
        }
        self.text_up()?;
        self.shell("update")?;
        self.line("+update, from slot B.")?;
        let text = self.line("No update is waiting.")?;
        if text.contains("being tried") {
            return Err("the update is still being tried, after a good start".into());
        }
        self.shell("poweroff")?;
        self.line("users: chris asked to turn the computer off")?;
        self.stopped("guest-shutdown")
    }

    /// Waits for the shell in text mode, and the keyboard the runner types on.
    fn text_up(&mut self) -> Result<(), String> {
        self.line("Desktop test: text mode")?;
        // The shell's prompt can come before the input service has the keyboard the runner
        // types on (seen with release builds, whose shell starts sooner): keys sent before then
        // go nowhere.
        let keyboard =
            if self.cfg.usb_desktop() { "QEMU USB Keyboard" } else { "QEMU Virtio Keyboard" };
        self.line(&format!("input: using {keyboard}")).map(|_| ())
    }

    /// Waits for a description from the gallery that `ok` accepts, and returns it.
    fn gallery_view(
        &mut self,
        what: &str,
        ok: impl Fn(&GalleryView) -> bool,
    ) -> Result<GalleryView, String> {
        eprintln!("  (waiting for the gallery to show: {what})");
        let text = self.wait(what, |t| last_gallery_view(t).is_some_and(|v| ok(&v)))?;
        last_gallery_view(&text).ok_or_else(|| "no description from the gallery".into())
    }

    /// The display server's line for the gallery's window `window` (`main` is the line of its
    /// main window: windows are numbered by each app, so the app's number tells them apart).
    fn gallery_window(
        v: &View,
        g: &GalleryView,
        main: &WindowLine,
        window: u32,
    ) -> Option<WindowLine> {
        let number = g.display(window)?;
        v.windows.iter().find(|w| w.app == main.app && w.number == number).cloned()
    }

    /// Clicks the middle of the gallery's widget `name` (an id or a label), in whichever of its
    /// windows it is.
    fn click_widget(&mut self, name: &str) -> Result<(), String> {
        let g = self.gallery_view(&format!("a widget {name}"), |g| g.widget(name).is_some())?;
        let w = g.widget(name).cloned().ok_or(format!("no widget {name}"))?;
        let v = self.view("the gallery", |v| v.window("Gallery").is_some())?;
        let main = v.window("Gallery").cloned().ok_or("no Gallery")?;
        let win = Self::gallery_window(&v, &g, &main, w.window)
            .ok_or(format!("the display server doesn't show the gallery's window {}", w.window))?;
        self.click_at(win.x + w.x + w.width / 2, win.y + w.y + w.height / 2)
    }

    /// Turns the wheel `steps` towards the user where the pointer is.
    fn wheel(&mut self, steps: u32) -> Result<(), String> {
        for _ in 0..steps {
            for down in [true, false] {
                let b =
                    format!(r#"{{"type":"btn","data":{{"button":"wheel-down","down":{down}}}}}"#);
                self.qmp.send(true, &[b])?;
                std::thread::sleep(Duration::from_millis(60));
            }
        }
        Ok(())
    }

    /// Compares what the screen shows of window `w` with the reference picture `picture`
    /// (`tests/pictures/PICTURE.png`, drawn on the host by the tests of the gallery or the
    /// app), pixel for pixel, over the part of the window that is on its screen. The
    /// screenshot is kept beside the log as a PNG either way, for people to look at.
    fn compare_window(&mut self, v: &View, w: &WindowLine, picture: &str) -> Result<(), String> {
        let name = picture.rsplit('/').next().unwrap_or(picture);
        let s = v.screen(w.screen).cloned().ok_or(format!("no screen holds {}", w.title))?;
        let (device, head) = self.qemu_screen(v, s.number)?;
        let f = (s.scale / 100).max(1) as i32;
        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../tests/pictures/{picture}.png"));
        let want =
            pbr_testpng::decode(&fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?)?;
        let shot_file = self.log.with_extension(format!("{name}.ppm"));
        let kept = self.log.with_extension(format!("{name}.png"));
        let end = Instant::now() + PICTURE;
        loop {
            let _ = fs::remove_file(&shot_file);
            self.qmp.screendump(device, head, &shot_file)?;
            let bytes =
                fs::read(&shot_file).map_err(|e| format!("{}: {e}", shot_file.display()))?;
            let shot = pictures::read_ppm(&bytes)?;
            let _ = fs::remove_file(&shot_file);
            // The window's content in the screenshot's pixels, and the part of it on the screen.
            let (ox, oy) = ((w.x - s.x) * f, (w.y - s.y) * f);
            let (cw, ch) = (
                (w.width * f).min(shot.width as i32 - ox),
                (w.height * f).min(shot.height as i32 - oy),
            );
            if ox < 0 || oy < 0 || cw <= 0 || ch <= 0 || want.width as i32 != w.width * f {
                return Err(format!(
                    "{} isn't where a picture of it can be taken ({w:?})",
                    w.title
                ));
            }
            let mut got =
                pbr_testpng::Picture { width: cw as u32, height: ch as u32, pixels: Vec::new() };
            let mut differ = None;
            for y in 0..ch {
                for x in 0..cw {
                    let p = shot.pixels[((oy + y) as u32 * shot.width + (ox + x) as u32) as usize]
                        | 0xFF00_0000;
                    let r = want.pixels[(y as u32 * want.width + x as u32) as usize] | 0xFF00_0000;
                    if p != r && differ.is_none() {
                        differ = Some((x, y, p, r));
                    }
                    got.pixels.push(p);
                }
            }
            if let Ok(png) = pbr_testpng::encode(&got) {
                let _ = fs::write(&kept, png);
            }
            match differ {
                None => return Ok(()),
                Some((x, y, p, r)) if Instant::now() > end => {
                    return Err(format!(
                        "{} on screen differs from {picture}.png at {x},{y}: {:06x}, not {:06x} \
                         (the screenshot is kept: {})",
                        w.title,
                        p & 0xFF_FFFF,
                        r & 0xFF_FFFF,
                        kept.display()
                    ));
                }
                Some(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        }
    }

    /// Waits for a description from `program` (`picker`, `permissions`) that `ok` accepts.
    fn program_view(
        &mut self,
        program: &str,
        what: &str,
        ok: impl Fn(&GalleryView) -> bool,
    ) -> Result<GalleryView, String> {
        eprintln!("  (waiting for the {program} to show: {what})");
        let text = self.wait(what, |t| last_program_view(t, program).is_some_and(|v| ok(&v)))?;
        last_program_view(&text, program)
            .ok_or_else(|| format!("no description from the {program}"))
    }

    /// The display server's line for `program`'s window `window`, given the line of its main
    /// window (titled `title`).
    fn program_window(
        &mut self,
        g: &GalleryView,
        title: &str,
        window: u32,
    ) -> Result<(View, WindowLine), String> {
        let number = g.display(window).ok_or(format!("{title} has no window {window}"))?;
        let v = self.view(&format!("{title}'s window {window}"), |v| {
            v.window(title).is_some_and(|main| {
                v.windows.iter().any(|w| w.app == main.app && w.number == number)
            })
        })?;
        let main = v.window(title).cloned().ok_or(format!("no {title}"))?;
        let w = v
            .windows
            .iter()
            .find(|w| w.app == main.app && w.number == number)
            .cloned()
            .ok_or(format!("no window {number} of {title}"))?;
        Ok((v, w))
    }

    /// Clicks the middle of `program`'s widget `name`, in whichever of its windows it is; its
    /// main window is titled `title`.
    fn click_program_widget(
        &mut self,
        program: &str,
        title: &str,
        name: &str,
    ) -> Result<(), String> {
        let g =
            self.program_view(program, &format!("a widget {name}"), |g| g.widget(name).is_some())?;
        let w = g.widget(name).cloned().ok_or(format!("no widget {name}"))?;
        let (_, win) = self.program_window(&g, title, w.window)?;
        self.click_at(win.x + w.x + w.width / 2, win.y + w.y + w.height / 2)
    }

    /// Clicks row `row` of `program`'s list `list` (in its main window, titled `title`): one
    /// pixel of edge, the heading's 21, then rows of 20 (sandstone's `List`).
    fn click_row(
        &mut self,
        program: &str,
        title: &str,
        list: &str,
        row: usize,
    ) -> Result<(), String> {
        let g =
            self.program_view(program, &format!("the list {list}"), |g| g.widget(list).is_some())?;
        let l = g.widget(list).cloned().ok_or(format!("no list {list}"))?;
        let (_, win) = self.program_window(&g, title, l.window)?;
        let y = l.y + 1 + 21 + 20 * row as i32 + 10;
        if y > l.y + l.height - 4 {
            return Err(format!("row {row} of {list} is out of sight"));
        }
        self.click_at(win.x + l.x + 40, win.y + y)
    }

    /// Keeps a picture of what the screen shows of window `w` beside the log, as
    /// `NAME.png`: for people to look at (it isn't compared with anything).
    fn keep_window(&mut self, v: &View, w: &WindowLine, name: &str) -> Result<(), String> {
        let s = v.screen(w.screen).cloned().ok_or(format!("no screen holds {}", w.title))?;
        let (device, head) = self.qemu_screen(v, s.number)?;
        let f = (s.scale / 100).max(1) as i32;
        // Give the window a moment to finish drawing.
        std::thread::sleep(Duration::from_secs(2));
        let shot_file = self.log.with_extension(format!("{name}.ppm"));
        self.qmp.screendump(device, head, &shot_file)?;
        let bytes = fs::read(&shot_file).map_err(|e| format!("{}: {e}", shot_file.display()))?;
        let _ = fs::remove_file(&shot_file);
        let shot = pictures::read_ppm(&bytes)?;
        // The window with its frame: the title bar (27) above, and a few pixels round it.
        let (ox, oy) = (((w.x - s.x - 4) * f).max(0), ((w.y - s.y - 31) * f).max(0));
        let cw = ((w.width + 8) * f).min(shot.width as i32 - ox);
        let ch = ((w.height + 35) * f).min(shot.height as i32 - oy);
        if cw <= 0 || ch <= 0 {
            return Err(format!("{} isn't on its screen ({w:?})", w.title));
        }
        let mut got =
            pbr_testpng::Picture { width: cw as u32, height: ch as u32, pixels: Vec::new() };
        for y in 0..ch {
            for x in 0..cw {
                got.pixels.push(
                    shot.pixels[((oy + y) as u32 * shot.width + (ox + x) as u32) as usize]
                        | 0xFF00_0000,
                );
            }
        }
        let png = pbr_testpng::encode(&got)?;
        fs::write(self.log.with_extension(format!("{name}.png")), png).map_err(|e| e.to_string())
    }

    /// Drags window `w` by its title bar so that its content's corner is at (`x`, `y`).
    fn drag_window(&mut self, w: &WindowLine, x: i32, y: i32) -> Result<(), String> {
        self.move_to(w.x + 60, w.y - 13)?;
        self.button(true)?;
        self.move_to(x + 60, y - 13)?;
        self.button(false)
    }

    /// Types `text` (lower-case letters and digits) one key at a time.
    /// Types `text` as a person would on a US keyboard: capitals and the like with Shift, and
    /// a line break as Enter.
    fn type_typed(&mut self, text: &str) -> Result<(), String> {
        for c in text.chars() {
            if c == '\n' {
                self.chord(&["ret"])?;
                continue;
            }
            let (key, shift) = qemu::qcode(c).ok_or(format!("can't type {c:?}"))?;
            if shift { self.chord(&["shift", &key])? } else { self.chord(&[&key])? }
        }
        Ok(())
    }

    fn type_text(&mut self, text: &str) -> Result<(), String> {
        for c in text.chars() {
            self.chord(&[&c.to_string()])?;
        }
        Ok(())
    }

    /// How many times `line` has been written so far.
    fn count(&self, line: &str) -> usize {
        self.text().matches(line).count()
    }

    /// Gives the gallery the keyboard, with a click on its status bar.
    fn focus_gallery(&mut self) -> Result<(), String> {
        self.click_widget("status bar")?;
        self.view("the gallery focused", |v| v.window("Gallery").is_some_and(|w| w.is("focused")))
            .map(|_| ())
    }

    /// The gallery asks the picker (Ctrl+S, Ctrl+O): waits for its window, over the gallery's.
    fn ask_picker(
        &mut self,
        keys: &[&str],
        what: &str,
    ) -> Result<(GalleryView, WindowLine), String> {
        let opened = self.count("picker: open for app");
        self.focus_gallery()?;
        self.chord(keys)?;
        self.lines("picker: open for app", opened + 1)?;
        let g = self.program_view("picker", what, |g| {
            g.windows.len() == 1 && g.other("places ").is_some()
        })?;
        let title = "File picker";
        let v = self.view("the picker's window", |v| {
            v.window(title).is_some_and(|w| w.is("drawn") && w.is("system"))
        })?;
        let w = v.window(title).cloned().ok_or("no picker window")?;
        Ok((g, w))
    }

    /// Saves the gallery's text through the picker as `name` (`.txt` is added): typed over the
    /// name offered, then Enter. With `replace`, the file is there already, and the picker asks
    /// first.
    fn save_as(
        &mut self,
        name: &str,
        replace: bool,
        pictures: bool,
        first: &ScreenLine,
    ) -> Result<(), String> {
        let given = self.count(&format!("was given /Home/Documents/{name}.txt"));
        let saved = self.count(&format!("to /Home/Documents/{name}.txt"));
        let (_, w) = self.ask_picker(&["ctrl", "s"], "saving")?;
        self.program_view("picker", "the name field focused", |g| {
            g.widget("name").is_some_and(|w| w.focused && w.value == "Gallery.txt")
        })?;
        if pictures {
            // For people: the picker as it opened, at 1x and, dragged there, at 2x. The pointer
            // is moved off it first, so that it hovers nothing.
            self.move_to(first.x + first.width - 8, first.y + 8)?;
            let v = self.view("the picker", |v| v.window("File picker").is_some())?;
            self.keep_window(&v, &w, "picker-1x")?;
            if self.cfg.screens == Screens::TwoVirtioGpu {
                let second =
                    v.screens.iter().find(|s| s.number != 1).cloned().ok_or("no screen 2")?;
                self.drag_window(&w, second.x + 20, second.y + 40)?;
                self.move_to(first.x + first.width - 8, first.y + 8)?;
                let v = self.view("the picker at 2x", |v| {
                    v.window("File picker")
                        .is_some_and(|p| p.scale == 200 && p.screen == second.number)
                })?;
                let w2 = v.window("File picker").cloned().ok_or("no picker")?;
                self.keep_window(&v, &w2, "picker-2x")?;
                self.drag_window(&w2, w.x, w.y)?;
                self.view("the picker back", |v| {
                    v.window("File picker").is_some_and(|p| p.scale == 100)
                })?;
            }
        }
        // Select what is offered, type over it, Enter.
        self.chord(&["ctrl", "a"])?;
        self.type_text(name)?;
        self.program_view("picker", "the name typed", |g| {
            g.widget("name").is_some_and(|w| w.value == name)
        })?;
        self.chord(&["ret"])?;
        if replace {
            self.program_view("picker", "Replace?", |g| {
                g.widget("Replace").is_some_and(|w| w.window != 0)
            })?;
            self.chord(&["ret"])?;
        }
        self.lines(&format!("was given /Home/Documents/{name}.txt"), given + 1)?;
        self.lines(&format!("to /Home/Documents/{name}.txt"), saved + 1)
    }

    /// In the open picker, opens folder or file `name` of the folder `folder` shown: a click on
    /// its row, then Enter.
    fn pick_row(&mut self, folder: &str, name: &str) -> Result<(), String> {
        let start = format!("folder {folder}: ");
        let g = self
            .program_view("picker", &format!("{folder} listed"), |g| g.other(&start).is_some())?;
        let names = g.names(&start).unwrap_or_default();
        let row = names
            .iter()
            .position(|n| n == name)
            .ok_or(format!("no {name} in {folder}: {names:?}"))?;
        // A click on the same row as the last click, soon after it, is a double click, which
        // opens the row at once (the folder before had its row in the same place): then there
        // is nothing to press Enter for.
        let given = format!("was given {folder}/{name}.");
        let inside = format!("folder {folder}/{name}: ");
        let was_given = self.count(&given);
        self.click_row("picker", "File picker", "files", row)?;
        let picked = format!("{name}|");
        let text = self.wait(&format!("{name} picked"), |t| {
            t.matches(&given).count() > was_given
                || last_program_view(t, "picker").is_some_and(|g| {
                    g.other(&inside).is_some()
                        || g.widget("files").is_some_and(|w| w.value.starts_with(&picked))
                })
        })?;
        let opened = text.matches(&given).count() > was_given
            || last_program_view(&text, "picker").is_some_and(|g| g.other(&inside).is_some());
        if opened { Ok(()) } else { self.chord(&["ret"]) }
    }

    /// The file picker (note 0025, section 5), from the gallery: Save as (with pictures of the
    /// picker), saving again over the same name (it asks first), opening what was saved, and
    /// opening a file on 1.3's disk (an administrator has every volume among the places).
    fn picker(&mut self, first: &ScreenLine) -> Result<(), String> {
        self.save_as("saved", false, true, first)?;
        self.save_as("saved", true, false, first)?;
        // Open: Documents is where it saved last, and the file is there.
        let read = self.count("gallery: read ");
        self.ask_picker(&["ctrl", "o"], "opening")?;
        self.pick_row("/Home/Documents", "saved.txt")?;
        self.lines("gallery: read ", read + 1)?;
        self.line("gallery: read 5 bytes from /Home/Documents/saved.txt")?;
        // 1.3's disk: a volume labelled Data (the storage self-test's disk has a volume called
        // Data too, so `Data 2` may be 1.3's): the one with 1.3's Documents in it.
        let (g, _) = self.ask_picker(&["ctrl", "o"], "opening again")?;
        let name = self.classic_volume(&g, "Documents")?;
        self.pick_row(&format!("/Volumes/{name}"), "Documents")?;
        self.pick_row(&format!("/Volumes/{name}/Documents"), "letter.txt")?;
        self.line(&format!("gallery: read 76 bytes from /Volumes/{name}/Documents/letter.txt"))?;
        Ok(())
    }

    /// In the open picker (`g` its description), the volume on 1.3's disk: one labelled Data
    /// with `folder` in it. (The storage self-test's disk has a volume called Data too, so
    /// `Data 2` may be 1.3's.) Leaves the picker showing it.
    fn classic_volume(&mut self, g: &GalleryView, folder: &str) -> Result<String, String> {
        let places = g.names("places ").unwrap_or_default();
        for (row, name) in places.iter().enumerate().filter(|(_, p)| p.starts_with("Data")) {
            self.click_row("picker", "File picker", "places", row)?;
            let start = format!("folder /Volumes/{name}: ");
            let g = self
                .program_view("picker", &format!("{name} listed"), |g| g.other(&start).is_some())?;
            if g.names(&start).unwrap_or_default().iter().any(|n| n == folder) {
                return Ok(name.clone());
            }
        }
        Err(format!("no volume with 1.3's {folder} among {places:?}"))
    }

    /// The permissions viewer (note 0025, sections 4 and 5), from the gallery's window menu:
    /// what it shows the gallery holds is what the sandbox manager says; Take back takes the
    /// file the gallery saved; Stop stops the gallery.
    fn permissions(&mut self, first: &ScreenLine) -> Result<(), String> {
        let v = self.view("the gallery", |v| v.window("Gallery").is_some())?;
        let g = v.window("Gallery").cloned().ok_or("no Gallery")?;
        let app = g.app;
        self.move_to(g.x + 40, g.y - 13)?;
        let right =
            |down: bool| format!(r#"{{"type":"btn","data":{{"button":"right","down":{down}}}}}"#);
        self.qmp.send(true, &[right(true)])?;
        std::thread::sleep(Duration::from_millis(150));
        self.qmp.send(true, &[right(false)])?;
        let reach = "What can this app reach?";
        let v = self.view("the gallery's window menu", |v| {
            v.menu.as_ref().is_some_and(|m| m.rows.iter().any(|r| r == reach))
        })?;
        let (mx, my) = v.menu.as_ref().and_then(|m| m.row(reach)).ok_or("no row for the viewer")?;
        self.click_at(mx, my)?;
        self.line(&format!("permissions: open on app {app}"))?;
        // What it shows is what the sandbox manager says (the root program logs each change).
        let holds = format!("app {app} holds ");
        let text = self.line(&format!("Desktop test: app {app} grants: "))?;
        let grants_line = text
            .lines()
            .rev()
            .find_map(|l| {
                l.split_once(&format!("Desktop test: app {app} grants: "))
                    .map(|(_, r)| r.to_string())
            })
            .unwrap_or_default();
        let wanted: Vec<(String, bool)> = grants_line
            .split("; ")
            .filter(|g| !g.is_empty())
            .filter_map(|g| {
                let mut w = g.rsplitn(3, ' ');
                let (_, rights, path) = (w.next()?, w.next()?, w.next()?);
                Some((path.to_string(), rights == "rw"))
            })
            .collect();
        let pv = self.program_view("permissions", "what the gallery holds", |p| {
            p.other.iter().filter(|l| l.starts_with(&holds)).count() == wanted.len() + 2
        })?;
        let shown: Vec<&str> =
            pv.other.iter().filter_map(|l| l.strip_prefix(holds.as_str())).collect();
        for (path, rw) in &wanted {
            let words = if *rw { "read and change" } else { "read" };
            let line = format!("{path}: {words}, you chose it");
            if !shown.contains(&line.as_str()) {
                return Err(format!("the viewer doesn't show \"{line}\": it shows {shown:?}"));
            }
        }
        for service in ["Windows", "The file picker"] {
            if !shown.contains(&service) {
                return Err(format!("the viewer doesn't show {service}: it shows {shown:?}"));
            }
        }
        // For people: the viewer at 1x and, dragged there, at 2x.
        let v =
            self.view("the viewer", |v| v.window("Permissions").is_some_and(|w| w.is("system")))?;
        let w = v.window("Permissions").cloned().ok_or("no viewer")?;
        self.move_to(first.x + first.width - 8, first.y + 8)?;
        self.keep_window(&v, &w, "permissions-1x")?;
        if self.cfg.screens == Screens::TwoVirtioGpu {
            let second = v.screens.iter().find(|s| s.number != 1).cloned().ok_or("no screen 2")?;
            self.drag_window(&w, second.x + 20, second.y + 40)?;
            self.move_to(first.x + first.width - 8, first.y + 8)?;
            let v = self.view("the viewer at 2x", |v| {
                v.window("Permissions").is_some_and(|p| p.scale == 200 && p.screen == second.number)
            })?;
            let w2 = v.window("Permissions").cloned().ok_or("no viewer")?;
            self.keep_window(&v, &w2, "permissions-2x")?;
            self.drag_window(&w2, w.x, w.y)?;
            self.view("the viewer back", |v| {
                v.window("Permissions").is_some_and(|p| p.scale == 100)
            })?;
        }
        // Take back the file it saved: it goes from the sandbox manager's record.
        let saved = "/Home/Documents/saved.txt: read and change, you chose it";
        let row = shown.iter().position(|l| *l == saved).ok_or("no row for the saved file")?;
        self.click_row("permissions", "Permissions", "held", row)?;
        self.click_program_widget("permissions", "Permissions", "takeback")?;
        self.line("permissions: took /Home/Documents/saved.txt back from gallery")?;
        self.line("took /Home/Documents/saved.txt back from gallery.")?;
        self.wait("the grant gone from the sandbox manager's record", |t| {
            t.lines()
                .rev()
                .find_map(|l| {
                    l.split_once(&format!("Desktop test: app {app} grants: "))
                        .map(|(_, r)| r.to_string())
                })
                .is_some_and(|r| !r.contains("/Home/Documents/saved.txt"))
        })?;
        // Stop the gallery.
        self.click_program_widget("permissions", "Permissions", "stop")?;
        self.line("permissions: stopped gallery")?;
        self.line("sandbox (chris): stopped gallery.")?;
        self.click_program_widget("permissions", "Permissions", "close")?;
        self.line("permissions: closing")?;
        Ok(())
    }

    /// The gallery (note 0023, section 6; `tests/programs/gallery`): every sandstone widget in
    /// one window, beside a test window `Other` for the clipboard. Its look is compared with the
    /// pictures its host tests drew, at 1x and (on two screens) at 2x; then it is driven: a
    /// click, typing, Tab, a menu, a dialog, the clipboard both ways, the wheel; then both
    /// windows are closed.
    fn gallery(&mut self, first: ScreenLine) -> Result<(), String> {
        let two = self.cfg.screens == Screens::TwoVirtioGpu;
        self.line("Desktop test: the gallery")?;
        let v = self.view("the gallery and Other drawn", |v| {
            v.window("Gallery").is_some_and(|w| w.is("drawn"))
                && v.window("Other").is_some_and(|w| w.is("drawn"))
        })?;
        self.gallery_view("its widgets", |g| g.widget("field").is_some())?;
        // Other opened over the gallery's corner: it is dragged by its title bar to the bottom
        // right of the first screen, clear of the gallery, for the clipboard later.
        let o = v.window("Other").cloned().ok_or("no Other")?;
        let (tx, ty) =
            (first.x + first.width - o.width - 20, first.y + first.height - o.height - 70);
        self.move_to(o.x + 60, o.y - 13)?;
        self.button(true)?;
        self.move_to(tx + 60, ty - 13)?;
        self.button(false)?;
        let v = self
            .view("Other moved", |v| v.window("Other").is_some_and(|w| (w.x, w.y) == (tx, ty)))?;
        let g = v.window("Gallery").cloned().ok_or("no Gallery")?;

        // As it opened, on top and with the keyboard (Other, launched after it, opened over its
        // corner and took the keyboard: a click on its status bar, which Other never covers,
        // gives both back without focusing a widget), and the pointer out of the way (it is
        // drawn on the screen, and would hover a widget).
        self.click_widget("status bar")?;
        self.view("the gallery focused", |v| v.window("Gallery").is_some_and(|w| w.is("focused")))?;
        self.move_to(first.x + first.width - 8, first.y + 8)?;
        let v = self.view("the gallery", |v| v.window("Gallery").is_some())?;
        self.compare_window(&v, &g, "sandstone/gallery-1x")?;

        // On the 2x screen: dragged by its title bar, it is told the new scale and draws itself
        // twice as fine.
        if two {
            let second =
                v.screens.iter().find(|s| s.number != 1).cloned().ok_or("no second screen")?;
            self.move_to(g.x + 60, g.y - 13)?;
            self.button(true)?;
            self.move_to(second.x + 60, second.y + 14)?;
            self.button(false)?;
            self.line("gallery: configure 560x380 scale 200")?;
            self.move_to(first.x + first.width - 8, first.y + 8)?;
            let v = self.view("the gallery on the 2x screen", |v| {
                v.window("Gallery").is_some_and(|w| w.scale == 200 && w.screen == second.number)
            })?;
            let g2 = v.window("Gallery").cloned().ok_or("no Gallery")?;
            self.compare_window(&v, &g2, "sandstone/gallery-2x")?;
            // And back where it was.
            self.move_to(g2.x + 60, g2.y - 13)?;
            self.button(true)?;
            self.move_to(g.x + 60, g.y - 13)?;
            self.button(false)?;
            self.lines("gallery: configure 560x380 scale 100", 2)?;
        }

        // A click.
        self.click_widget("click")?;
        self.line("gallery: message Clicked")?;
        // Typing into the text field.
        self.click_widget("field")?;
        for k in ["h", "e", "l", "l", "o"] {
            self.chord(&[k])?;
        }
        self.gallery_view("hello typed", |g| {
            g.widget("field").is_some_and(|w| w.value == "hello" && w.focused)
        })?;
        // Tab and Shift+Tab move the focus in order; Space ticks the check box.
        self.chord(&["tab"])?;
        self.gallery_view("the check box focused", |g| {
            g.focused().is_some_and(|w| w.key.as_deref() == Some("wrap"))
        })?;
        self.chord(&["tab"])?;
        self.gallery_view("the toggle focused", |g| {
            g.focused().is_some_and(|w| w.key.as_deref() == Some("pen"))
        })?;
        self.chord(&["shift", "tab"])?;
        self.gallery_view("the check box focused again", |g| {
            g.focused().is_some_and(|w| w.key.as_deref() == Some("wrap"))
        })?;
        self.chord(&["spc"])?;
        self.line("gallery: message Wrap(true)")?;

        // A menu: F10 opens File, Right moves to Edit, and Copy (clicked) copies the field.
        self.chord(&["f10"])?;
        self.gallery_view("the File menu", |g| g.widget("New").is_some_and(|w| w.window != 0))?;
        self.chord(&["right"])?;
        self.gallery_view("the Edit menu", |g| g.widget("Copy").is_some_and(|w| w.window != 0))?;
        self.click_widget("Copy")?;
        self.line("gallery: message Copy")?;
        self.view("the clipboard holding text", |v| {
            v.windows.iter().all(|w| !w.words.iter().any(|x| x == "popup"))
        })?;

        // The clipboard, to the other window and back.
        let v = self.view("Other", |v| v.window("Other").is_some())?;
        let o = v.window("Other").cloned().ok_or("no Other")?;
        self.click_at(o.x + 10, o.y + o.height - 10)?;
        self.view("Other focused", |v| v.window("Other").is_some_and(|w| w.is("focused")))?;
        self.chord(&["ctrl", "v"])?;
        self.line("wintest Other: pasted hello")?;
        self.chord(&["ctrl", "c"])?;
        self.line("wintest Other: copied")?;
        self.click_widget("field")?;
        self.chord(&["ctrl", "a"])?;
        self.chord(&["ctrl", "v"])?;
        self.gallery_view("Other pasted", |g| {
            g.widget("field").is_some_and(|w| w.value == "Other")
        })?;

        // A dialog: a question, answered with a click.
        self.click_widget("ask")?;
        self.gallery_view("the question", |g| g.widget("Yes").is_some_and(|w| w.window != 0))?;
        self.click_widget("Yes")?;
        self.line("gallery: message Answer(true)")?;

        // The wheel over the scrolled column.
        let gv = self.gallery_view("the scroll area", |g| g.widget("scroll").is_some())?;
        let sc = gv.widget("scroll").cloned().ok_or("no scroll area")?;
        let v = self.view("the gallery", |v| v.window("Gallery").is_some())?;
        let g = v.window("Gallery").cloned().ok_or("no Gallery")?;
        self.move_to(g.x + sc.x + sc.width / 2, g.y + sc.y + sc.height / 2)?;
        self.wheel(3)?;
        self.gallery_view("scrolled", |g| g.widget("scroll").is_some_and(|w| w.value != "0,0"))?;

        // Keep a picture of it as the user left it.
        self.keep_screens("gallery")?;

        // ---- The file picker and the permissions viewer (note 0025). ----
        self.picker(&first)?;
        self.permissions(&first)?;

        // The gallery was stopped from the permissions viewer; Other is closed with Ctrl+W.
        let v = self.view("Other", |v| v.window("Other").is_some())?;
        let o = v.window("Other").cloned().ok_or("no Other")?;
        self.click_at(o.x + 10, o.y + o.height - 10)?;
        self.view("Other focused", |v| v.window("Other").is_some_and(|w| w.is("focused")))?;
        self.chord(&["ctrl", "w"])?;
        self.line("wintest Other: closing")?;
        Ok(())
    }

    /// The first boot: the desktop, two windows the runner drives, a hung and a hostile app,
    /// the display server's crash, the start menu, and falling back to the shell.
    fn first(&mut self) -> Result<(), String> {
        let two = self.cfg.screens == Screens::TwoVirtioGpu;
        let tablet = self.cfg.screens != Screens::Firmware;

        // ---- Step 0: the Welcome window, which opens at start until it is answered. ----
        self.desktop_ready(1)?;
        self.keep_screens("desktop")?;
        self.welcome_carry_on()?;
        // On the Roxy-like configuration a FAT32 stick is plugged in now, with chris logged in:
        // it appears in `/Volumes` (note 0030, section 8), and the file picker offers it.
        if self.cfg.usb_desktop() {
            self.qmp.command(
                r#"{"execute":"device_add","arguments":{"driver":"usb-storage","id":"pluggeddev","bus":"ehci.0","port":"4","drive":"plugged"}}"#,
            )?;
            self.wait("/Volumes with the stick", |t| {
                t.lines().any(|l| l.contains("users: /Volumes has") && l.contains("PLUGGED"))
            })?;
        }

        // ---- Step 1: two windows, which the runner drives. ----
        self.line("Desktop test: drive the windows")?;
        // (Beta, opened last, is on top, and has the focus: nothing was pressed since it was
        // launched. The host tests check that rule; the runner clicks before it relies on it.)
        let v = self.view("Alpha and Beta drawn", |v| {
            let drawn = |t: &str| v.window(t).is_some_and(|w| w.is("drawn"));
            drawn("Alpha") && drawn("Beta") && (!two || v.screens.iter().any(|s| s.scale == 200))
        })?;
        let alpha = v.window("Alpha").cloned().ok_or("no Alpha")?;
        let beta = v.window("Beta").cloned().ok_or("no Beta")?;
        // Windows open where they should: cascading on the main screen, Beta after Alpha.
        if (beta.x - alpha.x, beta.y - alpha.y) != (24, 24) || alpha.screen != 1 {
            return Err(format!("Alpha and Beta opened at {alpha:?} and {beta:?}"));
        }
        // And are drawn: Alpha's corner (which Beta doesn't cover) and Beta's middle.
        self.colour_at(&v, alpha.x + 5, alpha.y + 5, 0xc04040)?;
        self.colour_at(&v, beta.centre().0, beta.centre().1, 0x4060c0)?;

        // Clicking Alpha gives it the focus; keys then go to it alone.
        if tablet {
            let first = v.screen(1).cloned().ok_or("no screen 1")?;
            self.tablet_click(&first, alpha.x + 5, alpha.y + 5)?;
        } else {
            self.click_at(alpha.x + 5, alpha.y + 5)?;
        }
        self.line("wintest Alpha: button 1 pressed")?;
        self.view("Alpha focused", |v| v.window("Alpha").is_some_and(|w| w.is("focused")))?;
        self.chord(&["h"])?;
        self.chord(&["i"])?;
        self.line("wintest Alpha: key 9 'i'")?;
        let text = self.line("wintest Alpha: key 8 'h'")?;
        if text.contains("wintest Beta: key") {
            return Err("Beta got keys typed into Alpha".into());
        }

        // The clipboard: Ctrl+C in Alpha, Ctrl+V in Beta.
        self.chord(&["ctrl", "c"])?;
        self.line("wintest Alpha: copied")?;
        // Alpha is on top now, over Beta's middle: Beta's bottom right corner is uncovered.
        self.click_at(beta.x + beta.width - 10, beta.y + beta.height - 10)?;
        self.view("Beta focused", |v| v.window("Beta").is_some_and(|w| w.is("focused")))?;
        self.chord(&["ctrl", "v"])?;
        self.line("wintest Beta: pasted Alpha")?;

        // The pointer goes to the window under it: out of Beta onto the desktop.
        let first = self
            .view("a screen", |v| v.screen(1).is_some())?
            .screen(1)
            .cloned()
            .ok_or("no screen 1")?;
        self.move_to(first.x + first.width - 8, first.y + first.height - 8)?;
        self.line("wintest Beta: pointer out")?;

        // Beta, dragged by its title bar onto the 2x screen, is told the new scale and
        // redraws sharply; with the screen unplugged it comes back to the first screen.
        if two {
            let v = self.view("two screens", |v| v.screens.len() == 2)?;
            let second = v.screens.iter().find(|s| s.number != 1).cloned().ok_or("no screen 2")?;
            self.move_to(beta.x + 60, beta.y - 13)?;
            self.button(true)?;
            self.move_to(second.x + 150, second.y + 120)?;
            self.button(false)?;
            self.line("wintest Beta: configure 300x200 scale 200")?;
            let v = self.view("Beta on the 2x screen", |v| {
                v.window("Beta").is_some_and(|w| w.screen == second.number && w.scale == 200)
            })?;
            let b = v.window("Beta").cloned().ok_or("no Beta")?;
            self.colour_at(&v, b.centre().0, b.centre().1, 0x4060c0)?;
            self.plug(false)?;
            let v = self.view("Beta back on screen 1", |v| {
                v.screens.len() == 1
                    && v.window("Beta").is_some_and(|w| w.screen == 1 && w.scale == 100)
            })?;
            let b = v.window("Beta").cloned().ok_or("no Beta")?;
            self.lines("wintest Beta: configure 300x200 scale 100", 1)?;
            self.colour_at(&v, b.centre().0, b.centre().1, 0x4060c0)?;
            self.plug(true)?;
            // It comes back where it was, 2x, right of the first.
            self.view("the second screen back", |v| {
                v.screens.len() == 2
                    && v.screens
                        .iter()
                        .any(|s| s.number != 1 && s.scale == 200 && s.x == first.width)
            })?;
        }

        // The start menu key goes to the desktop, not to the app with the focus: it opens the
        // start menu, and closes it again.
        self.chord(&["meta_l"])?;
        self.line("desktop: start menu open")?;
        self.chord(&["meta_l"])?;
        self.line("desktop: start menu closed")?;
        if self.text().contains("wintest Beta: key 82")
            || self.text().contains("wintest Beta: key 83")
        {
            return Err("the start menu key reached Beta".into());
        }
        // The start button does the same: a second click closes the menu. (The display server
        // closes the popup on that press before the desktop hears it; the desktop must not
        // take it for a press that opens the menu again, as it did on Roxy.)
        let v = self.view("the taskbar", |v| v.window("Desktop \u{2014} Taskbar").is_some())?;
        let bar = v.window("Desktop \u{2014} Taskbar").cloned().ok_or("no taskbar")?;
        let empty = pbr_desktop::taskbar::Taskbar {
            width: bar.width,
            start_open: false,
            buttons: &[],
            time: "",
            date: "",
            extras: &[],
        };
        let start = empty.start_rect();
        let scale = bar.scale as i32;
        let (x, y) = (
            bar.x + (start.x + start.width / 2) * scale / 100,
            bar.y + (start.y + start.height / 2) * scale / 100,
        );
        let opened = self.count("desktop: start menu open");
        let closed = self.count("desktop: start menu closed");
        self.click_at(x, y)?;
        self.lines("desktop: start menu open", opened + 1)?;
        std::thread::sleep(Duration::from_secs(1));
        self.click_at(x, y)?;
        self.lines("desktop: start menu closed", closed + 1)?;
        std::thread::sleep(Duration::from_secs(2));
        if self.count("desktop: start menu open") != opened + 1 {
            return Err("a second click on the start button opened the menu again".into());
        }

        // Beta out of Alpha's way, then Alpha closed with its title bar's close button.
        let v = self.view("Alpha and Beta", |v| {
            v.window("Alpha").is_some() && v.window("Beta").is_some()
        })?;
        let (a, b) = (
            v.window("Alpha").cloned().ok_or("no Alpha")?,
            v.window("Beta").cloned().ok_or("no Beta")?,
        );
        self.move_to(b.x + 60, b.y - 13)?;
        self.button(true)?;
        // (Above the taskbar.)
        let (tx, ty) = (first.x + first.width - 300 - 20, first.y + first.height - 200 - 70);
        self.move_to(tx + 60, ty)?;
        self.button(false)?;
        self.view("Beta moved", |v| v.window("Beta").is_some_and(|w| w.x == tx && w.y == ty + 13))?;
        // The close button: 22 pixels in from the frame's right edge, 5 down from its top
        // (`lib/compositor/src/decor.rs`), 16 across.
        self.click_at(a.x + a.width + 1 - 22 + 8, a.y - 27 + 5 + 8)?;
        self.line("wintest Alpha: closing")?;

        // ---- Step 2: a hung app, and a hostile one. ----
        self.line("Desktop test: the hung window")?;
        // Both were launched with nothing pressed since, so each window took the focus as it
        // opened (note 0022, section 4). Dragging Hung by its title bar gives it the focus
        // (the display server pings only the app with the focus, and the probe checks what it
        // can't do without it) and moves it off the probe's window, which the runner clicks
        // next.
        let v = self.view("Hung and the probe", |v| {
            v.window("Hung").is_some_and(|w| w.is("drawn")) && v.window("probe").is_some()
        })?;
        let h = v.window("Hung").cloned().ok_or("no Hung")?;
        self.drag_window(&h, 420, h.y)?;
        self.view("Hung moved and focused", |v| {
            v.window("Hung").is_some_and(|w| w.x == 420 && w.is("focused"))
        })?;
        self.view("Hung not responding", |v| {
            v.window("Hung").is_some_and(|w| w.is("not-responding"))
        })?;
        // The hostile app tries the file picker (note 0025): asks without a press, then, once
        // clicked, a second while the first is open; the first is cancelled with Escape.
        self.line("windowprobe: click me")?;
        let v = self.view("the probe's window", |v| v.window("probe").is_some())?;
        let (px, py) = visible_point(&v, "probe").ok_or("the probe's window is covered")?;
        let opened = self.count("picker: open for app");
        self.click_at(px, py)?;
        self.lines("picker: open for app", opened + 1)?;
        self.line("windowprobe: refused: a second picker while one is open (Busy)")?;
        self.view("the picker over the probe", |v| {
            v.window("File picker").is_some_and(|w| w.is("drawn") && w.is("focused"))
        })?;
        self.chord(&["esc"])?;
        self.line("windowprobe: the first picker was cancelled")?;

        // The rest carry on: Beta takes a click and keys.
        let v = self.view("Beta", |v| v.window("Beta").is_some())?;
        let b = v.window("Beta").cloned().ok_or("no Beta")?;
        self.click_at(b.centre().0, b.centre().1)?;
        self.view("Beta focused", |v| v.window("Beta").is_some_and(|w| w.is("focused")))?;
        self.chord(&["o"])?;
        self.chord(&["k"])?;
        self.line("wintest Beta: key 11 'k'")?;
        self.line("windowprobe: all")?;
        // Ctrl+W closes the focused window.
        self.chord(&["ctrl", "w"])?;
        self.line("wintest Beta: closing")?;
        // The hung app is stopped from its window menu (a right click on its title bar): the
        // display server leaves Stop to the desktop, which asks the sandbox manager.
        let v = self.view("Hung", |v| v.window("Hung").is_some())?;
        let h = v.window("Hung").cloned().ok_or("no Hung")?;
        self.move_to(h.x + 40, h.y - 13)?;
        let right =
            |down: bool| format!(r#"{{"type":"btn","data":{{"button":"right","down":{down}}}}}"#);
        self.qmp.send(true, &[right(true)])?;
        std::thread::sleep(Duration::from_millis(150));
        self.qmp.send(true, &[right(false)])?;
        let v = self.view("Hung's window menu with Stop", |v| {
            v.menu.as_ref().is_some_and(|m| m.rows.iter().any(|r| r == "Stop"))
        })?;
        let (sx, sy) = v.menu.as_ref().and_then(|m| m.row("Stop")).ok_or("no Stop")?;
        self.click_at(sx, sy)?;
        self.line("desktop: stopping app")?;

        // ---- Step 3: the display server crashed and started again, and the desktop. ----
        self.line("Desktop test: after the restart")?;
        self.desktop_ready(2)?;
        self.view("Again drawn and focused", |v| {
            v.window("Again").is_some_and(|w| w.is("drawn") && w.is("focused"))
        })?;
        // The guest may finish the test and restart the machine before the keys are let go,
        // and QEMU then closes its control socket: the next lines are what count.
        self.chord(&["ctrl", "w"])?;
        self.line("wintest Again: closing")?;

        // ---- Step 4: the start menu launches the test window, focused. ----
        self.line("Desktop test: the start menu")?;
        self.choose_from_start_menu("wintest", 2)?;
        self.view("the window from the start menu, focused", |v| {
            v.window("test").is_some_and(|w| w.is("drawn") && w.is("focused"))
        })?;
        // The root program must see it running before it goes (it looks every 200 ms).
        self.line("launched from the start menu")?;
        self.chord(&["ctrl", "w"])?;
        self.line("wintest test: closing")?;

        // ---- Step 4b: the widget gallery (note 0023, section 6). ----
        self.gallery(first.clone())?;

        // ---- Step 4c: stage 9's apps (note 0026, sections 1 and 7). ----
        self.apps(&first)?;

        if self.cfg.usb_desktop()
            && !self.text().lines().any(|l| l.contains("picker: places") && l.contains("PLUGGED"))
        {
            return Err("the file picker never offered the stick plugged in after login".into());
        }

        // ---- Step 5: falling back to the shell, which restarts the machine. ----
        self.line("Desktop test: falling back")?;
        self.line("Desktop test passed")?;
        self.shell("reboot")?;
        self.line("users: chris asked to restart")?;
        self.stopped("guest-reset")
    }
}

/// Where Paint's toolbar has colour `n` (`colour`) or brush size `n`, from the toolbar's
/// corner (apps/paint's `tool_centre`, written here again so the runner needn't build Paint).
fn pbr_paint_tool(n: i32, colour: bool) -> (i32, i32) {
    if colour { (8 + n * 23 + 10, 19) } else { (8 + 13 * 23 + 8 + n * 27 + 13, 19) }
}

/// The CRC Paint says 1.3's `rock.bmp` has once opened: CRC-32 of its pixels, each as four
/// bytes, as apps/paint's `picture_line` works it out.
fn rock_crc() -> Result<String, String> {
    let bytes =
        fs::read("tests/data/classic-1.3-rock.bmp").map_err(|e| format!("rock.bmp: {e}"))?;
    let picture = pbr_bmp::decode(&bytes).map_err(|e| format!("rock.bmp: {e}"))?;
    let crc = picture.pixels().iter().fold(0, |crc, p| pbr_crc::update(crc, &p.to_le_bytes()));
    Ok(format!("{crc:08x}"))
}

/// What Snake last said of its game (`snake: playing score 10 best 10 head 9,10 food 3,4
/// heading right length 5`; apps/snake): its state, score, head, food and heading.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SnakeLine {
    state: String,
    score: u32,
    head: (i32, i32),
    food: Option<(i32, i32)>,
    heading: String,
}

fn snake_line(l: &str) -> Option<SnakeLine> {
    let rest = l.split_once("snake: ")?.1;
    let w: Vec<&str> = rest.split_whitespace().collect();
    let state = *w.first()?;
    if !["ready", "playing", "paused", "over"].contains(&state) {
        return None;
    }
    let after = |key: &str| w.iter().position(|x| *x == key).and_then(|i| w.get(i + 1)).copied();
    Some(SnakeLine {
        state: state.to_string(),
        score: num(after("score")?)?,
        head: pair(after("head")?, ',')?,
        food: after("food").and_then(|f| pair(f, ',')),
        heading: after("heading")?.to_string(),
    })
}

/// The last thing Snake said of its game.
fn last_snake(text: &str) -> Option<SnakeLine> {
    text.lines().rev().find_map(snake_line)
}

/// Which way to steer from `at`, heading `heading`, towards `to`: straight at it along one
/// axis, then the other, never straight back (which the game ignores), and away from a wall
/// rather than into it when the food is behind.
fn steer(at: (i32, i32), heading: &str, to: (i32, i32)) -> &'static str {
    let (dx, dy) = (to.0 - at.0, to.1 - at.1);
    let reverse = |h: &str| match h {
        "right" => "left",
        "left" => "right",
        "up" => "down",
        _ => "up",
    };
    let want = if dx > 0 {
        "right"
    } else if dx < 0 {
        "left"
    } else if dy > 0 {
        "down"
    } else {
        "up"
    };
    if want != reverse(heading) {
        return want;
    }
    // The food is behind: turn across first (towards the middle of the board, 28 x 20).
    match heading {
        "right" | "left" => {
            if at.1 < 10 {
                "down"
            } else {
                "up"
            }
        }
        _ => {
            if at.0 < 14 {
                "right"
            } else {
                "left"
            }
        }
    }
}

/// Stage 9's apps (note 0026, sections 1 and 7), each launched from the start menu, checked,
/// pictured and closed.
impl Run<'_> {
    /// The apps, in the order the root program expects them (`services/root/src/desktoptest.rs`,
    /// `APPS`).
    fn apps(&mut self, first: &ScreenLine) -> Result<(), String> {
        self.line("Desktop test: the apps")?;
        // First, while the root program waits for Calculator: after the last app it goes on to
        // its next step, which stops the display server.
        self.screens_dialog(first)?;
        self.wallpaper_dialog(first)?;
        self.timezone_dialog(first)?;
        self.calculator(first)?;
        self.snake(first)?;
        self.paint(first)?;
        // After Paint's own step, which checks the tree of the Paint it starts (one Paint
        // started from the screenshot's note would add its lines), and with no app running: a
        // session's memory (224 MiB) holds the desktop, the picker, the screenshot tool (56) and
        // Paint opening its picture (80) at once.
        self.screenshot()?;
        self.about(first)?;
        self.notepad(first)?;
        self.files(first)?;
        self.terminal(first)?;
        Ok(())
    }

    /// Launches `title` from the start menu and waits for `program` to say it is open and its
    /// window to be drawn and focused.
    fn launch_app(&mut self, title: &str, program: &str) -> Result<WindowLine, String> {
        let menus = self.count("desktop: start menu open");
        let opened = self.count(&format!("{program}: open."));
        // The desktop names its menu's rows by app in the log (`desktop: menu paint at`).
        self.choose_from_start_menu(program, menus + 1)?;
        self.lines(&format!("{program}: open."), opened + 1)?;
        let v = self.view(&format!("{title} drawn and focused"), |v| {
            v.window(title).is_some_and(|w| w.is("drawn") && w.is("focused"))
        })?;
        v.window(title).cloned().ok_or(format!("no {title}"))
    }

    /// The app's own `[tree]` lines (what its capabilities can do, note 0026, section 6) are
    /// what the sandbox manager says it granted (the root program's line), and what its
    /// manifest gives (`want`: path and whether read and write).
    fn check_tree(&mut self, program: &str, want: &[(&str, bool)]) -> Result<(), String> {
        let (tree, grants) = self.tree_and_grants(program)?;
        let mut wanted: Vec<(String, bool)> =
            want.iter().map(|(p, rw)| (p.to_string(), *rw)).collect();
        wanted.sort();
        if tree != grants || grants != wanted {
            return Err(format!(
                "{program}'s tree is {tree:?}, its grants {grants:?}, its manifest gives {wanted:?}"
            ));
        }
        Ok(())
    }

    /// For a trusted app: its `[tree]` lines are what the sandbox manager says it granted, which
    /// the root program has checked are the session's whole tree, each entry `Trusted`.
    fn check_trusted_tree(&mut self, program: &str) -> Result<(), String> {
        let (tree, grants) = self.tree_and_grants(program)?;
        if tree != grants || tree.is_empty() || !tree.iter().any(|(p, _)| p == "/Home") {
            return Err(format!("{program}'s tree is {tree:?}, its grants {grants:?}"));
        }
        Ok(())
    }

    /// The app's own `[tree]` lines and the root program's line of what it was granted, each
    /// as (path, read and write), sorted.
    #[allow(clippy::type_complexity)] // two lists of the same simple pairs
    fn tree_and_grants(
        &mut self,
        program: &str,
    ) -> Result<(Vec<(String, bool)>, Vec<(String, bool)>), String> {
        let grants_at = format!("({program}) grants: ");
        let tree_at = format!("[tree] {program} ");
        let text = self.wait(&format!("{program}'s tree and grants"), |t| {
            t.contains(&grants_at) && t.contains(&tree_at)
        })?;
        let mut tree: Vec<(String, bool)> = text
            .lines()
            .filter_map(|l| l.split_once(tree_at.as_str()).map(|(_, r)| r.trim()))
            .filter(|r| *r != "empty")
            .filter_map(|r| r.rsplit_once(' ').map(|(p, rights)| (p.to_string(), rights == "rw")))
            .collect();
        let line = text
            .lines()
            .find_map(|l| l.split_once(grants_at.as_str()).map(|(_, r)| r.trim().to_string()))
            .unwrap_or_default();
        let mut grants: Vec<(String, bool)> = line
            .split("; ")
            .filter(|g| !g.is_empty())
            .filter_map(|g| {
                let mut w = g.rsplitn(3, ' ');
                let (_, rights, path) = (w.next()?, w.next()?, w.next()?);
                Some((path.to_string(), rights == "rw"))
            })
            .collect();
        tree.sort();
        grants.sort();
        Ok((tree, grants))
    }

    /// Pictures of window `w` (titled `title`) for people, as `NAME-1x.png` and, dragged to
    /// the 2x screen and back, `NAME-2x.png`; the pointer is moved off it first.
    fn app_pictures(
        &mut self,
        w: &WindowLine,
        title: &str,
        name: &str,
        first: &ScreenLine,
    ) -> Result<(), String> {
        // Calculator, Notepad, Paint and Terminal open the same every time, and are compared
        // with the pictures their host tests draw (Paint only at 1x: at 2x it is wider than
        // the small second screen). Snake's food, About's facts and Files' dates differ from
        // boot to boot, so theirs are only kept, for people to look at.
        let same = |scale: &str| {
            ["calculator", "notepad", "terminal"].contains(&name)
                || (name == "paint" && scale == "1x")
        };
        let picture = |run: &mut Self, v: &View, w: &WindowLine, scale: &str| {
            let shot = format!("{name}-{scale}");
            if same(scale) {
                run.compare_window(v, w, &format!("{name}/{shot}"))
            } else {
                run.keep_window(v, w, &shot)
            }
        };
        self.move_to(first.x + first.width - 8, first.y + 8)?;
        let v = self.view(title, |v| v.window(title).is_some())?;
        picture(self, &v, w, "1x")?;
        if self.cfg.screens == Screens::TwoVirtioGpu {
            let second = v.screens.iter().find(|s| s.number != 1).cloned().ok_or("no screen 2")?;
            self.drag_window(w, second.x + 20, second.y + 40)?;
            self.move_to(first.x + first.width - 8, first.y + 8)?;
            let v = self.view(&format!("{title} at 2x"), |v| {
                v.window(title).is_some_and(|p| p.scale == 200 && p.screen == second.number)
            })?;
            let w2 = v.window(title).cloned().ok_or(format!("no {title}"))?;
            picture(self, &v, &w2, "2x")?;
            self.drag_window(&w2, w.x, w.y)?;
            self.view(&format!("{title} back"), |v| {
                v.window(title).is_some_and(|p| p.scale == 100 && p.is("focused"))
            })?;
        }
        Ok(())
    }

    /// Calculator: a sum typed with the keys, one clicked with the pointer.
    fn calculator(&mut self, first: &ScreenLine) -> Result<(), String> {
        let w = self.launch_app("Calculator", "calculator")?;
        self.check_tree("calculator", &[])?;
        self.app_pictures(&w, "Calculator", "calculator", first)?;
        // 12 - 5 = with the keys (keys that need no Shift on every layout).
        for k in ["1", "2", "minus", "5", "equal"] {
            self.chord(&[k])?;
        }
        self.line("calculator: display 7")?;
        // C 4 + 5 = with the pointer.
        for key in ["clear", "4", "plus", "5", "equals"] {
            self.click_program_widget("calculator", "Calculator", key)?;
        }
        self.line("calculator: display 9")?;
        self.chord(&["ctrl", "w"])?;
        self.line("calculator: closing").map(|_| ())
    }

    /// Snake: it starts, pauses, turns towards the food and eats it, and ends against a wall.
    fn snake(&mut self, first: &ScreenLine) -> Result<(), String> {
        let w = self.launch_app("Boomslang", "snake")?;
        self.check_tree("snake", &[("/Home/Apps/snake", true)])?;
        self.app_pictures(&w, "Boomslang", "snake", first)?;
        self.chord(&["spc"])?;
        self.wait("the game started", |t| last_snake(t).is_some_and(|s| s.state == "playing"))?;
        self.chord(&["p"])?;
        self.wait("the game paused", |t| last_snake(t).is_some_and(|s| s.state == "paused"))?;
        self.chord(&["p"])?;
        self.wait("the game going again", |t| last_snake(t).is_some_and(|s| s.state == "playing"))?;
        // Steer to the food, reading where the head is after every step.
        let end = Instant::now() + Duration::from_secs(90);
        let mut sent: Option<&str> = None;
        let mut turned = false;
        loop {
            let s = last_snake(&self.text()).ok_or("Snake says nothing of its game")?;
            if s.score > 0 {
                break;
            }
            if s.state != "playing" {
                return Err(format!("the snake died before eating: {s:?}"));
            }
            if Instant::now() > end {
                return Err(format!("the snake didn't reach the food in 90 seconds: {s:?}"));
            }
            let food = s.food.ok_or("no food")?;
            let way = steer(s.head, &s.heading, food);
            if way != s.heading && sent != Some(way) {
                self.chord(&[way])?;
                sent = Some(way);
                turned = true;
            } else if way == s.heading {
                sent = None;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        if !turned {
            return Err("the snake reached the food without turning".into());
        }
        self.wait("10 points", |t| last_snake(t).is_some_and(|s| s.score == 10))?;
        // Left alone, it goes straight into a wall.
        self.wait("the game over", |t| last_snake(t).is_some_and(|s| s.state == "over"))?;
        self.chord(&["ctrl", "w"])?;
        self.line("snake: closing").map(|_| ())
    }

    /// The CRC Paint last said its picture has (`paint: picture 600x362 crc 1a2b3c4d`), and
    /// how many times it has said one.
    fn paint_picture(&self) -> (usize, Option<String>) {
        let text = self.text();
        let crc = text.lines().rev().find_map(|l| {
            l.split_once("paint: picture 600x362 crc ").map(|(_, c)| c.trim().to_string())
        });
        (text.matches("paint: picture ").count(), crc)
    }

    /// Waits for Paint to say its picture changed, after it had said so `before` times.
    fn paint_changed(&mut self, before: usize, what: &str) -> Result<String, String> {
        self.wait(what, |t| t.matches("paint: picture ").count() > before)?;
        self.paint_picture().1.ok_or(format!("no picture line from Paint ({what})"))
    }

    /// Gives the app's window `title` the keyboard (a click on its title bar, which draws
    /// nothing), then asks the picker with `keys`; waits for the picker's window.
    fn app_picker(
        &mut self,
        title: &str,
        keys: &[&str],
        what: &str,
    ) -> Result<GalleryView, String> {
        let v = self.view(title, |v| v.window(title).is_some())?;
        let w = v.window(title).cloned().ok_or(format!("no {title}"))?;
        self.click_at(w.x + 120, w.y - 13)?;
        self.view(&format!("{title} focused"), |v| {
            v.window(title).is_some_and(|w| w.is("focused"))
        })?;
        let opened = self.count("picker: open for app");
        self.chord(keys)?;
        self.lines("picker: open for app", opened + 1)?;
        let g = self.program_view("picker", what, |g| {
            g.windows.len() == 1 && g.other("places ").is_some()
        })?;
        self.view("the picker's window", |v| {
            v.window("File picker").is_some_and(|w| w.is("drawn") && w.is("system"))
        })?;
        Ok(g)
    }

    /// Paint: chooses a colour and a size, draws, saves through the picker, starts a new
    /// picture, opens what it saved (the same picture), and opens the picture 1.3's Paint saved on 1.3's disk.
    fn paint(&mut self, first: &ScreenLine) -> Result<(), String> {
        let w = self.launch_app("Rock Art", "paint")?;
        self.check_tree("paint", &[("/Home/Apps/paint", true), ("/Home/Pictures", true)])?;
        self.app_pictures(&w, "Rock Art", "paint", first)?;
        // Red (the fourth colour) and the third brush size, from the toolbar.
        let g = self.program_view("paint", "the toolbar and the picture", |g| {
            g.widget("tools").is_some() && g.widget("picture").is_some()
        })?;
        let tools = g.widget("tools").cloned().ok_or("no toolbar")?;
        let picture = g.widget("picture").cloned().ok_or("no picture")?;
        let (_, win) = self.program_window(&g, "Rock Art", tools.window)?;
        for (tool, line) in [
            (pbr_paint_tool(3, true), "paint: colour 3 size "),
            (pbr_paint_tool(2, false), "paint: colour 3 size 2"),
        ] {
            self.click_at(win.x + tools.x + tool.0, win.y + tools.y + tool.1)?;
            self.line(line)?;
        }
        // A stroke across the picture.
        let (before, _) = self.paint_picture();
        let (px, py) = (win.x + picture.x, win.y + picture.y);
        self.move_to(px + 100, py + 100)?;
        self.button(true)?;
        for (x, y) in [(200, 160), (300, 100), (400, 180)] {
            self.move_to(px + x, py + y)?;
        }
        self.button(false)?;
        let drawn = self.paint_changed(before, "the stroke drawn")?;
        // Saved through the picker, in Pictures, as the name it offers.
        let saved = self.count("paint: saved ");
        self.app_picker("Rock Art", &["ctrl", "s"], "saving a picture")?;
        self.program_view("picker", "Drawing N.png offered", |g| {
            g.widget("name").is_some_and(|w| w.focused && w.value.starts_with("Drawing "))
        })?;
        self.chord(&["ret"])?;
        let text =
            self.lines("paint: saved /Home/Pictures/Drawing ", saved + 1).map(|_| self.text())?;
        let line = text
            .lines()
            .rev()
            .find_map(|l| l.split_once("paint: saved ").map(|(_, r)| r.to_string()))
            .unwrap_or_default();
        let (path, size) = line.rsplit_once(" (").ok_or(format!("Paint saved {line}"))?;
        // A PNG (note 0040): its size depends on the drawing, so only the name is checked.
        if !path.ends_with(".png") || size == "0 bytes)" {
            return Err(format!("Paint saved {path} as {size}, not a .png with something in it"));
        }
        let name = path.rsplit_once('/').map(|(_, n)| n.to_string()).unwrap_or_default();
        // New (1.3's Clear, now File > New), then open what was saved: the same picture.
        let (before, _) = self.paint_picture();
        self.chord(&["ctrl", "n"])?;
        self.line("paint: new")?;
        let white = self.paint_changed(before, "the picture cleared")?;
        if white == drawn {
            return Err("New left the picture as it was".into());
        }
        let (before, _) = self.paint_picture();
        self.app_picker("Rock Art", &["ctrl", "o"], "opening a picture")?;
        self.pick_row("/Home/Pictures", &name)?;
        self.line(&format!("paint: opened {path}"))?;
        let opened = self.paint_changed(before, "the saved picture opened")?;
        if opened != drawn {
            return Err(format!("{path} opened as crc {opened}, drawn as {drawn}"));
        }
        // 1.3's picture, on 1.3's disk: the volume with Pictures/rock.bmp.
        let rock = rock_crc()?;
        let (before, _) = self.paint_picture();
        let g = self.app_picker("Rock Art", &["ctrl", "o"], "opening 1.3's picture")?;
        let place = self.classic_volume(&g, "Pictures")?;
        self.pick_row(&format!("/Volumes/{place}"), "Pictures")?;
        self.pick_row(&format!("/Volumes/{place}/Pictures"), "rock.bmp")?;
        self.line(&format!("paint: opened /Volumes/{place}/Pictures/rock.bmp"))?;
        let got = self.paint_changed(before, "1.3's picture opened")?;
        if got != rock {
            return Err(format!("1.3's rock.bmp opened as crc {got}, not {rock}"));
        }
        self.chord(&["ctrl", "w"])?;
        self.line("paint: closing").map(|_| ())
    }

    /// Notepad's text in the log (`notepad: text 2 lines 37 bytes crc …`) for `text`.
    fn notepad_text(text: &str) -> String {
        let lines = text.split('\n').count();
        let crc = pbr_crc::crc32(text.as_bytes());
        format!("notepad: text {lines} lines {} bytes crc {crc:08x}", text.len())
    }

    /// Notepad: typing, saving through the picker as a new name in Documents, New, opening what
    /// was saved, 1.3's letter from 1.3's disk, and the question before unsaved work is lost.
    fn notepad(&mut self, first: &ScreenLine) -> Result<(), String> {
        let w = self.launch_app("Notepad", "notepad")?;
        self.check_tree("notepad", &[("/Home/Documents", true)])?;
        self.app_pictures(&w, "Notepad", "notepad", first)?;
        let typed = "Hello from Notepad\nA pretty big rock.";
        self.type_typed(typed)?;
        self.line(&Self::notepad_text(typed))?;
        // Ctrl+S on a text with no file: the picker offers Untitled.txt; a name of our own,
        // to which it adds .txt.
        let crc = format!("{:08x}", pbr_crc::crc32(typed.as_bytes()));
        self.app_picker("Notepad", &["ctrl", "s"], "saving a text")?;
        self.program_view("picker", "Untitled.txt offered", |g| {
            g.widget("name").is_some_and(|w| w.focused && w.value == "Untitled.txt")
        })?;
        self.chord(&["ctrl", "a"])?;
        self.type_typed("rock notes")?;
        self.chord(&["ret"])?;
        let path = "/Home/Documents/rock notes.txt";
        self.line(&format!("notepad: saved {path} ({} bytes, crc {crc})", typed.len()))?;
        // New, then open what was saved: the same text.
        self.chord(&["ctrl", "n"])?;
        self.line("notepad: new")?;
        self.app_picker("Notepad", &["ctrl", "o"], "opening a text")?;
        self.pick_row("/Home/Documents", "rock notes.txt")?;
        self.line(&format!("notepad: opened {path} ({} bytes, crc {crc})", typed.len()))?;
        // 1.3's letter, on 1.3's disk (its size and CRC are in tests/data/classic-1.3.manifest).
        let g = self.app_picker("Notepad", &["ctrl", "o"], "opening 1.3's letter")?;
        let place = self.classic_volume(&g, "Documents")?;
        self.pick_row(&format!("/Volumes/{place}"), "Documents")?;
        self.pick_row(&format!("/Volumes/{place}/Documents"), "letter.txt")?;
        self.line(&format!(
            "notepad: opened /Volumes/{place}/Documents/letter.txt (76 bytes, crc 672be5ea)"
        ))?;
        // A change, then Ctrl+W: Notepad asks first; Escape (Cancel) keeps it open, then
        // Don't save lets it close.
        self.type_typed("x")?;
        let asked = self.count("notepad: asked save changes");
        self.chord(&["ctrl", "w"])?;
        self.lines("notepad: asked save changes", asked + 1)?;
        self.view("the question", |v| v.window("Notepad").is_some_and(|w| !w.is("focused")))?;
        self.chord(&["esc"])?;
        self.view("Notepad focused again", |v| {
            v.window("Notepad").is_some_and(|w| w.is("focused"))
        })?;
        self.chord(&["ctrl", "w"])?;
        self.lines("notepad: asked save changes", asked + 2)?;
        self.click_program_widget("notepad", "Notepad", "Don't save")?;
        self.line("notepad: closing").map(|_| ())
    }

    /// Clicks the row `name` in Files' folder list while it shows `folder`, and waits for it
    /// to be selected. (Enter then opens it: the runner doesn't double-click rows, whose timing
    /// a slow machine can spoil.)
    fn files_select(&mut self, folder: &str, name: &str) -> Result<(), String> {
        let start = format!("folder {folder}: ");
        // Wait for a listing with the name in it: just after a rename the last listing Files
        // wrote may be the one from before.
        let g = self.program_view("files", &format!("{name} in {folder}"), |g| {
            g.names(&start).is_some_and(|n| n.iter().any(|n| n == name))
        })?;
        let names = g.names(&start).unwrap_or_default();
        let row = names
            .iter()
            .position(|n| n == name)
            .ok_or(format!("no {name} in {folder}: {names:?}"))?;
        // A click on the row where the last click was, within the double-click time (half a
        // second), would open it at once, and the Enter that follows would go to whatever it
        // opened in. Wait that out first.
        std::thread::sleep(Duration::from_millis(600));
        self.click_row("files", "Files", "files", row)?;
        let picked = format!("{name}|");
        self.program_view("files", &format!("{name} selected"), |g| {
            g.widget("files").is_some_and(|w| w.value.starts_with(&picked) || w.value == name)
        })
        .map(|_| ())
    }

    /// Selects `name` in Files' `folder` and opens it with Enter: a folder in Files itself.
    fn files_enter(&mut self, folder: &str, name: &str) -> Result<(), String> {
        self.files_select(folder, name)?;
        self.chord(&["ret"])?;
        self.program_view("files", &format!("{folder}/{name} in Files"), |g| {
            g.other(&format!("folder {folder}/{name}: ")).is_some()
        })
        .map(|_| ())
    }

    /// Clicks `name`, a button of one of Files' dialogs (not its toolbar's, which may have the
    /// same words).
    fn files_dialog_button(&mut self, name: &str) -> Result<(), String> {
        let g = self.program_view("files", &format!("a dialog's {name}"), |g| {
            g.widgets.iter().any(|w| w.label == name && w.window != 0)
        })?;
        let w = g
            .widgets
            .iter()
            .find(|w| w.label == name && w.window != 0)
            .cloned()
            .ok_or(format!("no dialog button {name}"))?;
        let (_, win) = self.program_window(&g, "Files", w.window)?;
        self.click_at(win.x + w.x + w.width / 2, win.y + w.y + w.height / 2)
    }

    /// One of Files' toolbar buttons, then a name typed in the dialog it opens (over the name
    /// it offers).
    fn files_named(&mut self, button: &str, name: &str) -> Result<(), String> {
        self.click_program_widget("files", "Files", button)?;
        self.program_view("files", &format!("{button}'s dialog"), |g| {
            g.widgets.iter().any(|w| w.window != 0 && w.focused)
        })?;
        self.chord(&["ctrl", "a"])?;
        self.type_typed(name)?;
        self.chord(&["ret"])
    }

    /// Closes the window titled `title` (`program` the app's name): gives it the keyboard
    /// with a click on its title bar, then Ctrl+W.
    fn close_app(&mut self, title: &str, program: &str) -> Result<(), String> {
        let closing = format!("{program}: closing");
        let before = self.count(&closing);
        // Through its taskbar button: its title bar may be under another window, depending on
        // how many windows the session has opened before it.
        self.focus_window(title)?;
        let v = self.view(title, |v| v.window(title).is_some())?;
        let app = v.window(title).map(|w| w.app).ok_or(format!("no {title}"))?;
        self.chord(&["ctrl", "w"])?;
        self.lines(&closing, before + 1)?;
        // Until the screens no longer show its windows. The next step looks at which window
        // has the focus, and a description from before the close would mislead it: on a slow
        // machine the runner once saw Files not focused (Paint still up), clicked its taskbar
        // button to bring it forward, and so minimised it, as the focus had already passed back
        // to Files.
        self.view(&format!("{title} gone"), |v| v.windows.iter().all(|w| w.app != app)).map(|_| ())
    }

    /// Files: Open, Up, New folder, New file (which opens it in Notepad, as 1.3 did), Rename,
    /// Delete, Open with… (Notepad), a text file on 1.3's disk opened in Notepad (which is
    /// given that one file), and a picture opened in Paint.
    fn files(&mut self, first: &ScreenLine) -> Result<(), String> {
        let w = self.launch_app("Files", "files")?;
        self.check_trusted_tree("files")?;
        self.app_pictures(&w, "Files", "files", first)?;
        let docs = "/Home/Documents";
        // Open and Up.
        self.files_enter("/Home", "Documents")?;
        self.click_program_widget("files", "Files", "Up")?;
        self.program_view("files", "/Home again", |g| g.other("folder /Home: ").is_some())?;
        self.files_enter("/Home", "Documents")?;
        // New folder, New file.
        self.files_named("New folder", "Rocks")?;
        self.line(&format!("files: made {docs}/Rocks"))?;
        self.files_named("New file", "pebble.txt")?;
        self.line(&format!("files: made {docs}/pebble.txt"))?;
        self.line(&format!("files: opened {docs}/pebble.txt with notepad as app "))?;
        self.line(&format!("notepad: opened {docs}/pebble.txt (0 bytes, crc 00000000)"))?;
        self.close_app("Notepad", "notepad")?;
        // Rename, then Delete (asking first).
        self.files_select(docs, "pebble.txt")?;
        self.files_named("Rename", "boulder.txt")?;
        self.line(&format!("files: renamed {docs}/pebble.txt to {docs}/boulder.txt"))?;
        self.files_select(docs, "boulder.txt")?;
        self.click_program_widget("files", "Files", "Delete")?;
        self.files_dialog_button("Delete")?;
        self.line(&format!("files: deleted {docs}/boulder.txt"))?;
        // The rows below it move up once Files has listed the folder again.
        let start = format!("folder {docs}: ");
        self.program_view("files", "boulder.txt gone", |g| {
            g.names(&start).is_some_and(|n| !n.iter().any(|n| n == "boulder.txt"))
        })?;
        // Open with…, from the right-click menu: Notepad is offered first for a .txt.
        let saved = "rock notes.txt";
        // Notepad opened this file in its own step: count the lines that say so.
        let opened = format!("notepad: opened {docs}/{saved} (37 bytes, crc ");
        let before = self.count(&opened);
        self.files_select(docs, saved)?;
        let g = self.program_view("files", "the list", |g| g.widget("files").is_some())?;
        let list = g.widget("files").cloned().ok_or("no list")?;
        let (_, win) = self.program_window(&g, "Files", list.window)?;
        let names = g.names(&format!("folder {docs}: ")).unwrap_or_default();
        let row = names.iter().position(|n| n == saved).ok_or("rock notes.txt went")? as i32;
        self.right_click_at(win.x + list.x + 40, win.y + list.y + 1 + 21 + 20 * row + 10)?;
        self.click_program_widget("files", "Files", "Open with\u{2026}")?;
        self.program_view("files", "the Open with… list", |g| g.widget("apps").is_some())?;
        self.click_program_widget("files", "Files", "withopen")?;
        let as_app = format!("files: opened {docs}/{saved} with notepad as app ");
        let text = self.line(&as_app)?;
        self.lines(&opened, before + 1)?;
        // Opened again while Notepad has it (Alt+Tab back to Files, where it is still
        // selected, and Enter): Notepad's window comes forward instead of a second Notepad
        // starting (note 0025, Changes). Files is answered with the same app.
        let app = app_after(&text, &as_app)?;
        let launches = self.count(&as_app);
        self.chord(&["alt", "tab"])?;
        self.chord(&["ret"])?;
        self.lines(&as_app, launches + 1)?;
        let again = app_after(&self.text(), &as_app)?;
        if again != app {
            return Err(format!("opened again as app {again}, not brought forward to app {app}"));
        }
        self.line(&format!("has {docs}/{saved} open already (app {app}): brought forward."))?;
        if self.count(&opened) != before + 1 {
            return Err("a second Notepad opened the file".into());
        }
        // Save as… a copy, then open the copy from Files: the same Notepad comes forward,
        // though it was launched with the other file, since its window says what it shows
        // now (Roxy, visit 3: a second Notepad started).
        let copy = "rock copy.txt";
        self.app_picker("Notepad", &["ctrl", "shift", "s"], "saving a copy")?;
        self.program_view("picker", "a name to save as", |g| {
            g.widget("name").is_some_and(|w| w.focused)
        })?;
        self.chord(&["ctrl", "a"])?;
        self.type_typed("rock copy")?;
        self.chord(&["ret"])?;
        self.line(&format!("notepad: saved {docs}/{copy} (37 bytes, crc "))?;
        let copy_as_app = format!("files: opened {docs}/{copy} with notepad as app ");
        // Back to Files (Notepad's window covers its list), with Alt+Tab as above.
        self.chord(&["alt", "tab"])?;
        self.view("Files focused", |v| v.window("Files").is_some_and(|w| w.is("focused")))?;
        self.files_select(docs, copy)?;
        self.chord(&["ret"])?;
        self.line(&copy_as_app)?;
        let again = app_after(&self.text(), &copy_as_app)?;
        if again != app {
            return Err(format!(
                "the copy opened as app {again}, not brought forward to app {app}"
            ));
        }
        self.line(&format!("has {docs}/{copy} open already (app {app}): brought forward."))?;
        // A second Notepad, with the notes, then its Open… choosing the copy, which the first
        // shows: the first comes forward, and the second keeps its notes (Roxy, visit 4: the
        // copy opened twice).
        self.chord(&["alt", "tab"])?;
        self.view("Files focused", |v| v.window("Files").is_some_and(|w| w.is("focused")))?;
        let launches = self.count(&as_app);
        self.files_select(docs, saved)?;
        self.chord(&["ret"])?;
        self.lines(&as_app, launches + 1)?;
        let second = app_after(&self.text(), &as_app)?;
        if second == app {
            return Err(format!("the notes came forward in app {app}, which shows the copy"));
        }
        self.app_picker(saved, &["ctrl", "o"], "opening the copy in the second Notepad")?;
        self.pick_row(docs, copy)?;
        self.line(&format!(
            "picker: app {second} (notepad) chose {docs}/{copy}, open in another copy: brought \
             forward."
        ))?;
        self.line("notepad: open elsewhere")?;
        self.view("the copy's Notepad focused", |v| {
            v.window(copy).is_some_and(|w| w.is("focused"))
        })?;
        self.close_app(saved, "notepad")?;
        self.close_app(copy, "notepad")?;
        // The copy goes, so the steps after this see Documents as before.
        self.files_select(docs, copy)?;
        self.click_program_widget("files", "Files", "Delete")?;
        self.files_dialog_button("Delete")?;
        self.line(&format!("files: deleted {docs}/{copy}"))?;
        // 1.3's letter, from 1.3's disk: Notepad is given that one file to open.
        let g = self.program_view("files", "the places", |g| g.other("places ").is_some())?;
        let places = g.names("places ").unwrap_or_default();
        let mut found = None;
        for (row, name) in places.iter().enumerate().filter(|(_, p)| p.starts_with("Data")) {
            self.click_row("files", "Files", "places", row)?;
            let start = format!("folder /Volumes/{name}: ");
            let g = self
                .program_view("files", &format!("{name} listed"), |g| g.other(&start).is_some())?;
            if g.names(&start).unwrap_or_default().iter().any(|n| n == "Documents") {
                found = Some(name.clone());
                break;
            }
        }
        let place = found.ok_or(format!("no volume with 1.3's Documents among {places:?}"))?;
        let classic = format!("/Volumes/{place}/Documents");
        self.files_enter(&format!("/Volumes/{place}"), "Documents")?;
        self.files_select(&classic, "letter.txt")?;
        self.chord(&["ret"])?;
        self.line(&format!("notepad: opened {classic}/letter.txt (76 bytes, crc 672be5ea)"))?;
        self.line(&format!("[tree] notepad {classic}/letter.txt "))?;
        self.close_app("Notepad", "notepad")?;
        // A picture, in Paint: the drawing Paint saved in Pictures.
        let pictures = places.iter().position(|p| p == "Pictures").ok_or("no Pictures place")?;
        self.click_row("files", "Files", "places", pictures)?;
        let start = "folder /Home/Pictures: ";
        let g = self.program_view("files", "Pictures listed", |g| g.other(start).is_some())?;
        let names = g.names(start).unwrap_or_default();
        let drawing = names
            .iter()
            .find(|n| n.starts_with("Drawing ") && n.ends_with(".png"))
            .cloned()
            .ok_or(format!("no drawing in Pictures: {names:?}"))?;
        // Paint opened this drawing in its own step: count the lines that say so.
        let opened = format!("paint: opened /Home/Pictures/{drawing}");
        let before = self.count(&opened);
        self.files_select("/Home/Pictures", &drawing)?;
        self.chord(&["ret"])?;
        self.lines(&opened, before + 1)?;
        self.close_app("Rock Art", "paint")?;
        self.close_app("Files", "files")
    }

    /// The desktop's Screens dialog (note 0024, section 6), on the machines with two screens:
    /// the live mirroring check (note 0026, section 6). A right click on the wallpaper,
    /// Screens…, the second screen made to show the first's picture and applied (the display
    /// server then says it mirrors), then Cancel, which puts it back.
    fn screens_dialog(&mut self, first: &ScreenLine) -> Result<(), String> {
        if self.cfg.screens != Screens::TwoVirtioGpu {
            return Ok(());
        }
        // Somewhere on the main screen's wallpaper with no icon or window: its top right.
        let (x, y) = (first.x + first.width - 120, first.y + 60);
        let menus = self.count("desktop: wallpaper menu open.");
        self.right_click_at(x, y)?;
        self.lines("desktop: wallpaper menu open.", menus + 1)?;
        // The menu opens at the pointer; its one row is chosen when the button comes up on it.
        self.click_at(x + 30, y + 10)?;
        self.line("desktop: screens window open")?;
        self.program_view("screens", "two screens", |g| {
            g.other("screen 2 ").is_some() && g.widget("screens").is_some()
        })?;
        self.click_row("screens", "Screens", "screens", 1)?;
        self.program_view("screens", "the second screen picked", |g| {
            g.widget("mirror").is_some_and(|w| w.label.starts_with("Its own"))
        })?;
        self.click_program_widget("screens", "Screens", "mirror")?;
        self.program_view("screens", "the second screen mirroring the first", |g| {
            g.other("screen 2 ").is_some_and(|l| l.contains("mirrors 1"))
        })?;
        let arranged = self.count("desktop: screens arranged ");
        self.click_program_widget("screens", "Screens", "apply")?;
        self.lines("desktop: screens arranged ", arranged + 1)?;
        self.view("the second screen mirroring", |v| {
            v.screens.iter().any(|s| s.number == 2 && s.mirrors == 1)
        })?;
        self.click_program_widget("screens", "Screens", "Cancel")?;
        self.line("desktop: screens put back ")?;
        self.line("desktop: screens window closed")?;
        self.view("the screens side by side again", |v| {
            v.screens.len() == 2 && v.screens.iter().all(|s| s.mirrors == 0)
        })
        .map(|_| ())
    }

    /// The desktop's Wallpaper dialog (note 0040, section 6): a right click on the wallpaper,
    /// Wallpaper…, Table Mountain at dusk chosen (the desktop sets the `wallpaper` setting and
    /// the screens show the drawn wallpaper, compared with the host's drawing), then the photo
    /// chosen again and the screens compared with it. It leaves the photo chosen, so that the
    /// second boot, after a restart, still shows the photo.
    fn wallpaper_dialog(&mut self, first: &ScreenLine) -> Result<(), String> {
        use pbr_desktop::wallpapers::{DRAWN, PHOTO};
        for (name, entry) in [(DRAWN, 1), (PHOTO, 0)] {
            // Somewhere on the main screen's wallpaper with no icon or window: its top right.
            let (x, y) = (first.x + first.width - 120, first.y + 60);
            let menus = self.count("desktop: wallpaper menu open.");
            // Each time the dialog opens its descriptions count from 1 again; until its first is
            // complete, the last one in the log is the previous dialog's, naming a window that
            // has gone (a race seen only without KVM).
            let firsts = self.count("desktop: wallpaper view 1 done");
            self.right_click_at(x, y)?;
            self.lines("desktop: wallpaper menu open.", menus + 1)?;
            // The menu's second row (4 of room above, rows of 26).
            self.click_at(x + 30, y + 4 + 26 + 13)?;
            self.lines("desktop: wallpaper view 1 done", firsts + 1)?;
            let other = if entry == 1 { PHOTO } else { DRAWN };
            self.program_view("wallpaper", "the wallpapers listed", |g| {
                g.widget("gallery").is_some() && g.other(&format!("{other} chosen")).is_some()
            })?;
            let g =
                self.program_view("wallpaper", "the gallery", |g| g.widget("gallery").is_some())?;
            let gallery = g.widget("gallery").cloned().ok_or("no gallery")?;
            let (_, win) = self.program_window(&g, "Wallpaper", gallery.window)?;
            let set = format!("desktop: wallpaper set {name}");
            let before = self.count(&set);
            // Each entry is 106 high (a 90 picture and 8 above and below).
            self.click_at(win.x + gallery.x + 40, win.y + gallery.y + 106 * entry + 50)?;
            self.lines(&set, before + 1)?;
            self.program_view("wallpaper", "the new one in use", |g| {
                g.other(&format!("{name} chosen")).is_some()
            })?;
            let closed = self.count("desktop: wallpaper window closed");
            self.click_program_widget("wallpaper", "Wallpaper", "Close")?;
            self.lines("desktop: wallpaper window closed", closed + 1)?;
            // Every screen shows it, as the host draws it.
            self.desktop_pictures_of(Some(name))?;
        }
        Ok(())
    }

    /// The desktop's Time zone dialog (note 0041, section 3): a right click on the taskbar's
    /// clock, Time zone…, a search for London, Europe/London chosen and used (the clock shows
    /// London's time and abbreviation), Mars's Jezero and Titan added under Also show (the taskbar
    /// says it shows them, and the clock's card tells of them), then everything put back: the
    /// extra clocks removed (after the last one the desktop sets `clocks` to nothing, which
    /// removes the setting) and UTC used.
    fn timezone_dialog(&mut self, first: &ScreenLine) -> Result<(), String> {
        use pbr_desktop::timezone_window as tzw;
        const TITLE: &str = "Time zone";
        let bar = pbr_desktop::taskbar::Taskbar {
            width: first.width,
            start_open: false,
            buttons: &[],
            time: "",
            date: "",
            extras: &[],
        };
        let c = bar.clock_rect();
        let top = first.y + first.height - pbr_desktop::taskbar::HEIGHT;
        let (x, y) = (first.x + c.x + c.width / 2, top + c.y + c.height / 2);
        let menus = self.count("desktop: the clock's menu open.");
        // Each time the dialog opens its descriptions count from 1 again; until its first is
        // complete, the last one in the log is the previous dialog's (see `wallpaper_dialog`).
        let firsts = self.count("desktop: timezone view 1 done");
        self.right_click_at(x, y)?;
        self.lines("desktop: the clock's menu open.", menus + 1)?;
        // The menu's one item: the menu is 132 wide and 34 high (4 of room round a row of 26),
        // just above the taskbar at its right end, 4 from the edge.
        let (menu_w, menu_h) = pbr_desktop::clockmenu::ClockMenu::size();
        self.click_at(first.x + first.width - 4 - menu_w / 2, top - menu_h + menu_h / 2)?;
        self.lines("desktop: timezone view 1 done", firsts + 1)?;
        self.program_view("timezone", "the dialog", |g| {
            g.widget("search").is_some() && g.widget("places").is_some()
        })?;

        // Search for London: one place is found; pick it, and Use it.
        self.click_program_widget("timezone", TITLE, "search")?;
        self.type_typed("london")?;
        self.program_view("timezone", "London found", |g| {
            g.other("query ") == Some("[london]") && g.other("shown ") == Some("1")
        })?;
        self.click_row("timezone", TITLE, "places", 0)?;
        self.program_view("timezone", "London picked", |g| {
            g.other("selected ") == Some("Europe/London")
        })?;
        let london = zone_of("Europe/London")?;
        let drawn = self.count("desktop: clock ");
        let set = self.count("desktop: timezone set Europe/London");
        self.click_program_widget("timezone", TITLE, "use")?;
        self.lines("desktop: timezone set Europe/London", set + 1)?;
        // The clock shows London's time and abbreviation (GMT or BST), at once.
        self.clock_in(&london, drawn + 1)?;
        self.program_view("timezone", "London in use", |g| {
            g.other("current ") == Some("Europe/London")
        })?;

        // Add Mars's Jezero and Titan's Huygens. Picking the Solar System's region ends the
        // search before, and then each is searched for.
        let regions = tzw::regions();
        let solar = regions.iter().position(|r| r == tzw::SOLAR_REGION).ok_or("no region")?;
        let mut clocks: Vec<&str> = Vec::new();
        for (zone, label, word) in
            [("Mars/Jezero", "Jezero", "jezero"), ("Titan/Huygens", "Titan", "huygens")]
        {
            self.click_row("timezone", TITLE, "regions", solar)?;
            self.program_view("timezone", "the Solar System", |g| {
                g.other("region ") == Some(tzw::SOLAR_REGION) && g.other("query ") == Some("[]")
            })?;
            self.click_program_widget("timezone", TITLE, "search")?;
            self.type_typed(word)?;
            self.program_view("timezone", &format!("{label} found"), |g| {
                g.other("query ") == Some(&format!("[{word}]")) && g.other("shown ") == Some("1")
            })?;
            self.click_row("timezone", TITLE, "places", 0)?;
            self.program_view("timezone", &format!("{label} picked"), |g| {
                g.other("selected ") == Some(zone)
            })?;
            clocks.push(zone);
            let extra_line = format!("desktop: extra clock {label} ");
            let set_line = format!("desktop: clocks set {}", clocks.join(" "));
            let (extra, set) = (self.count(&extra_line), self.count(&set_line));
            self.click_program_widget("timezone", TITLE, "add")?;
            self.lines(&set_line, set + 1)?;
            // The taskbar draws it: its line is `extra clock Jezero TIME LMST`, the time on
            // that clock within the last few minutes.
            self.lines(&extra_line, extra + 1)?;
            let text = self.text();
            let line = text
                .lines()
                .rev()
                .find_map(|l| l.split_once(&extra_line).map(|(_, r)| r.trim()))
                .ok_or("no extra clock line")?
                .to_string();
            let clock = zone_of(zone)?;
            let now = host_seconds();
            let shows = (0..=5u64).any(|m| {
                let s = pbr_desktop::clock::local(now.saturating_sub(m * 60), &clock);
                format!("{} {}", s.time, s.abbreviation) == line
            });
            if !shows {
                return Err(format!("the taskbar's {label} clock shows {line}, not its time"));
            }
            self.program_view("timezone", &format!("{label} among the extra clocks"), |g| {
                g.other("extra ") == Some(&format!("[{}]", clocks.join("|")))
            })?;
        }

        // A click on the clock opens its card, which says more of other worlds (note 0044); a
        // second one closes it.
        let cards = self.count("desktop: the clock's hover open, ");
        self.click_at(x, y)?;
        self.lines("desktop: the clock's hover open, ", cards + 1)?;
        self.lines("desktop: the clock's hover: Titan, Huygens: day ", 1)?;
        self.lines("Light from Titan takes", 1)?;
        let v =
            self.view("the clock's card", |v| v.window("Clocks").is_some_and(|w| w.is("drawn")))?;
        let card = v.window("Clocks").cloned().ok_or("no card")?;
        self.keep_window(&v, &card, "clocks")?;
        let closed = self.count("desktop: the clock's popup closed.");
        self.click_at(x, y)?;
        self.lines("desktop: the clock's popup closed.", closed + 1)?;

        // Back to how it was: remove the extra clocks, then use UTC.
        while clocks.pop().is_some() {
            // The last in the list goes first, so its row is how many are left.
            let left = if clocks.is_empty() { "none".into() } else { clocks.join(" ") };
            let line = format!("desktop: clocks set {left}");
            let set = self.count(&line);
            self.click_row("timezone", TITLE, "clocks", clocks.len())?;
            self.click_program_widget("timezone", TITLE, "remove")?;
            self.lines(&line, set + 1)?;
            self.program_view("timezone", "one clock fewer", |g| {
                g.other("extra ") == Some(&format!("[{}]", clocks.join("|")))
            })?;
        }
        let utc = regions.iter().position(|r| r == tzw::UTC_REGION).ok_or("no UTC region")?;
        self.click_row("timezone", TITLE, "regions", utc)?;
        self.click_row("timezone", TITLE, "places", 0)?;
        self.program_view("timezone", "UTC picked", |g| g.other("selected ") == Some("UTC"))?;
        let drawn = self.count("desktop: clock ");
        let set = self.count("desktop: timezone set UTC");
        self.click_program_widget("timezone", TITLE, "use")?;
        self.lines("desktop: timezone set UTC", set + 1)?;
        self.clock_in(&zone_of("UTC")?, drawn + 1)?;

        let closed = self.count("desktop: timezone window closed");
        self.click_program_widget("timezone", TITLE, "Close")?;
        self.lines("desktop: timezone window closed", closed + 1)
    }

    /// Types `line` into Terminal and presses Enter, after waiting for its prompt; waits until
    /// Terminal's mirror shows it was entered.
    fn terminal_line(&mut self, line: &str) -> Result<(), String> {
        // The shell is reading when the last thing Terminal's mirror says is a prompt.
        self.wait("Terminal's prompt", |t| {
            t.lines()
                .rev()
                .find(|l| l.contains("terminal: [console"))
                .is_some_and(|l| l.contains("terminal: [console:read] "))
        })?;
        // One more such line than before: the same line may have been typed earlier, and taking
        // that for this one would go on while the command still runs, when keys are dropped.
        let entered = format!("> {line}");
        let times = |t: &str| {
            let is = |l: &&str| l.contains("terminal: [console] ") && l.ends_with(&entered);
            t.lines().filter(is).count()
        };
        let before = times(&self.text());
        self.type_typed(line)?;
        self.chord(&["ret"])?;
        self.wait(&format!("{line} entered in Terminal"), |t| times(t) > before).map(|_| ())
    }

    /// Types `line` into Terminal and waits for its answer to hold `answer`.
    fn says(&mut self, line: &str, answer: &str) -> Result<(), String> {
        let answer = format!("terminal: [console] {answer}");
        let before = self.count(&answer);
        self.terminal_line(line)?;
        self.lines(&answer, before + 1)
    }

    /// Gives the keyboard to the window titled `title`, through its taskbar button (its title
    /// bar may be under another window), unless it has it already: a focused window's button
    /// would minimise it.
    fn focus_window(&mut self, title: &str) -> Result<(), String> {
        let v = self.view(title, |v| v.window(title).is_some())?;
        let w = v.window(title).cloned().ok_or(format!("no {title}"))?;
        if w.is("focused") {
            return Ok(());
        }
        self.taskbar_click(&w.title)?;
        self.view(&format!("{title} focused"), |v| v.window(title).is_some_and(|w| w.is("focused")))
            .map(|_| ())
    }

    /// Print Screen (docs/design/0040-pictures-screenshots-wallpapers.md, Testing): the display
    /// server keeps the key and tells the desktop, which starts the screenshot tool; the tool
    /// takes one picture of the whole desktop, saves it in Pictures as a PNG and shows a note,
    /// "Screenshot saved to Pictures", with Open. (That only the tool may, once for each press
    /// within 5 seconds, is the compositor's rule tests' part.)
    ///
    /// The first note is answered with a click on Open within its 5 seconds: Paint must open
    /// the picture whole (its size is the screen's), and the note goes. A second note is left
    /// alone, and must close by itself.
    fn screenshot(&mut self) -> Result<(), String> {
        let saved_line = "screenshot: saved /Home/Pictures/Screenshot ";
        let note = "screenshot: note Screenshot saved to Pictures";
        let before = self.count(saved_line);
        let notes = self.count(note);
        self.chord(&["print"])?;
        self.lines("display: captured ", 1)?;
        self.lines(saved_line, before + 1)?;
        // What was saved, and how big the picture is: `saved PATH (3584x1600, N bytes)`. On a
        // busy machine the line's start can be read before its end is written, so wait for that.
        let text = self.wait("the end of the saved line", |t| {
            t.rsplit_once(saved_line).is_some_and(|(_, rest)| rest.contains('\n'))
        })?;
        let line = text.lines().rev().find(|l| l.contains(saved_line)).unwrap_or_default();
        let after = line.split_once("screenshot: saved ").map(|(_, r)| r).unwrap_or_default();
        let (path, rest) = after.split_once(" (").ok_or(format!("odd saved line: {line}"))?;
        let size = rest.split(',').next().unwrap_or_default().to_string();
        let name = path.rsplit_once('/').map(|(_, n)| n.to_string()).unwrap_or_default();
        // The picture shows the desktop, not one colour: a PNG of one colour is tiny (a black
        // 3584x1600 one, which every screenshot was until 9 December 2026, is 16,776 bytes),
        // while the desktop with the photo wallpaper takes at least a byte for every 16 pixels.
        let (w, h) = size.split_once('x').ok_or(format!("odd size in: {line}"))?;
        let pixels = w.parse::<u64>().unwrap_or(0) * h.parse::<u64>().unwrap_or(0);
        let bytes: u64 = rest
            .split(", ")
            .nth(1)
            .and_then(|b| b.strip_suffix(" bytes)"))
            .and_then(|b| b.parse().ok())
            .ok_or(format!("no size in bytes in: {line}"))?;
        if bytes < pixels / 16 {
            return Err(format!("the screenshot is too small to show the desktop: {line}"));
        }
        // The note: a window of its own, with the words.
        self.lines(note, notes + 1)?;
        let v = self.view("the screenshot note", |v| {
            v.window("Screenshot").is_some_and(|w| w.is("drawn"))
        })?;
        let w = v.window("Screenshot").cloned().ok_or("no screenshot note")?;
        // Open is the left of its two buttons at the bottom right (settings in the app: 12
        // from the edges, 80 wide, 8 apart, 22 high).
        let opened = self.count("paint: opened /Home/Pictures/Screenshot ");
        let pictures = self.count("paint: picture ");
        self.click_at(w.x + w.width - 140, w.y + w.height - 23)?;
        self.lines(&format!("screenshot: opened {path}"), 1)?;
        self.lines("paint: opened /Home/Pictures/Screenshot ", opened + 1)?;
        let v = self.view(&format!("Paint showing {name}"), |v| v.window(&name).is_some())?;
        if v.window("Screenshot").is_some() {
            return Err("the note stayed open after Open".into());
        }
        // Paint says the size of what it opened: the screenshot, whole.
        self.wait("Paint's picture", |t| t.matches("paint: picture ").count() > pictures)?;
        let text = self.text();
        let picture = text.lines().rev().find_map(|l| {
            l.split_once("paint: picture ").and_then(|(_, r)| r.split_whitespace().next())
        });
        if picture != Some(size.as_str()) {
            return Err(format!(
                "Paint opened {name} as {picture:?}, but the screenshot is {size}"
            ));
        }
        self.close_app(&name, "paint")?;
        self.view("the note gone", |v| v.window("Screenshot").is_none())?;
        // A second note, left alone, closes by itself.
        let before = self.count(saved_line);
        let timed_out = self.count("screenshot: note timed out");
        self.chord(&["print"])?;
        self.lines(saved_line, before + 1)?;
        self.view("the second note", |v| v.window("Screenshot").is_some())?;
        self.lines("screenshot: note timed out", timed_out + 1)?;
        self.view("the second note gone", |v| v.window("Screenshot").is_none()).map(|_| ())
    }

    /// Files that change (docs/design/0035-files-that-change.md, Testing): Terminal's `write`
    /// changes a file Notepad shows. With nothing unsaved Notepad shows the new version; with
    /// a change unsaved it says so, and its save asks, and Overwrite keeps Notepad's text.
    fn files_that_change(&mut self) -> Result<(), String> {
        let path = "/Home/Documents/changing.txt";
        self.terminal_line("write changing.txt one")?;
        let opened = format!("notepad: opened {path} (");
        let before = self.count(&opened);
        self.terminal_line("edit changing.txt")?;
        self.lines(&opened, before + 1)?;
        // Terminal has the keyboard again for the next line; Notepad keeps showing the file.
        self.focus_window("Terminal")?;
        self.terminal_line("write changing.txt two")?;
        self.line(&format!("notepad: {path} was changed by something else; reloading"))?;
        // A change in Notepad, not saved; then Terminal writes again.
        self.focus_window("Notepad")?;
        self.type_typed("mine ")?;
        self.focus_window("Terminal")?;
        self.terminal_line("write changing.txt three")?;
        self.line(&format!("notepad: {path} was changed by something else, with changes unsaved"))?;
        // Notepad's save asks instead of overwriting; Overwrite keeps Notepad's text.
        self.focus_window("Notepad")?;
        self.chord(&["ctrl", "s"])?;
        self.line(&format!("notepad: {path} was changed by something else; asking"))?;
        self.click_program_widget("notepad", "Notepad", "Overwrite")?;
        self.line(&format!("notepad: saved {path} ("))?;
        self.close_app("Notepad", "notepad")?;
        self.focus_window("Terminal")
    }

    /// Terminal: a set of commands typed in the window (note 0026, section 7), `edit` opening
    /// Notepad, and the clipboard from Notepad to Terminal (note 0025, section 5): Notepad
    /// copies its text, Terminal pastes it into a line, its line break turned into a space.
    fn terminal(&mut self, first: &ScreenLine) -> Result<(), String> {
        let w = self.launch_app("Terminal", "terminal")?;
        self.check_trusted_tree("terminal")?;
        self.line("terminal: [console:read] ")?;
        self.app_pictures(&w, "Terminal", "terminal", first)?;
        // Give it the keyboard again: the pictures moved the pointer and the window.
        let v = self.view("Terminal", |v| v.window("Terminal").is_some())?;
        let w = v.window("Terminal").cloned().ok_or("no Terminal")?;
        self.click_at(w.x + 120, w.y - 13)?;
        let ver = format!("terminal: [console] PrettyBigRock {}", pbr_manifest::VERSION);
        for (line, shows) in [
            ("pwd", "terminal: [console] /Home"),
            ("calc (2+3)*4^2", "terminal: [console] = 80"),
            ("potato", "terminal: [console] Hello, potato. <3"),
            ("ver", ver.as_str()),
            ("mem", "terminal: [console] Installed memory: "),
            ("uptime", "terminal: [console] Up "),
            ("ls Documents", "terminal: [console] rock notes.txt"),
            ("cd Documents", "terminal: [console:read] chris:/Home/Documents> "),
            ("fetch", "Memory: "),
        ] {
            let before = self.count(shows);
            self.terminal_line(line)?;
            self.lines(shows, before + 1)?;
        }
        self.network()?;
        // `edit` launches Notepad with the file; Notepad copies all of it.
        let text = "Hello from Notepad\nA pretty big rock.";
        let opened =
            format!("notepad: opened /Home/Documents/rock notes.txt ({} bytes, crc ", text.len());
        // Notepad opened this file before (Files' Open with…): this must be a new line.
        let before = self.count(&opened);
        self.terminal_line("edit \"rock notes.txt\"")?;
        self.lines(&opened, before + 1)?;
        let v = self.view("Notepad", |v| v.window("Notepad").is_some())?;
        let n = v.window("Notepad").cloned().ok_or("no Notepad")?;
        self.click_at(n.x + 120, n.y - 13)?;
        self.view("Notepad focused", |v| v.window("Notepad").is_some_and(|w| w.is("focused")))?;
        self.chord(&["ctrl", "a"])?;
        self.chord(&["ctrl", "c"])?;
        // The display server says the clipboard holds text (it may have since the gallery's
        // step: what is pasted below is what shows it is Notepad's).
        self.wait("text on the clipboard", |t| {
            t.lines()
                .rev()
                .find(|l| l.contains("[display] clipboard "))
                .is_some_and(|l| l.ends_with("clipboard text"))
        })?;
        self.close_app("Notepad", "notepad")?;
        // Terminal pastes it into a line, with Ctrl+Shift+V.
        let v = self.view("Terminal", |v| v.window("Terminal").is_some())?;
        let w = v.window("Terminal").cloned().ok_or("no Terminal")?;
        self.click_at(w.x + 120, w.y - 13)?;
        self.view("Terminal focused", |v| v.window("Terminal").is_some_and(|w| w.is("focused")))?;
        self.type_typed("echo ")?;
        self.chord(&["ctrl", "shift", "v"])?;
        self.chord(&["ret"])?;
        self.line(&format!("terminal: [console] {}", text.replace('\n', " ")))?;
        self.files_that_change()?;
        self.close_app("Terminal", "terminal")
    }

    /// The network in Terminal (note 0043, section 2): `net` shows this computer's address and, on
    /// the test network, a page is fetched and kept. Over HTTPS the same site must be *refused*: its
    /// certificate is from the test's own authority, which no app trusts (that a page comes over
    /// HTTPS from a site that is trusted is the self-test's part, `services/root`).
    fn network(&mut self) -> Result<(), String> {
        let (address, web) = match self.cfg.net {
            Net::Testnet => ("  192.168.77.", true),
            Net::Testnet6 => ("  fd77:", true),
            Net::Slirp => ("  10.0.2.15/", false),
            Net::None => ("This computer has no network card", false),
        };
        self.says("net", address)?;
        if !web {
            return Ok(());
        }
        self.says("fetch http://www.test.pbr/hello.txt page.txt", "Saved 29 bytes in ")?;
        self.says("cat page.txt", "Hello from the test network.")?;
        self.terminal_line("rm page.txt")?;
        self.says("fetch https://www.test.pbr/", "fetch: the site's certificate isn't trusted")
    }

    /// About: the facts, from pbr.sysinfo.
    fn about(&mut self, first: &ScreenLine) -> Result<(), String> {
        let title = "About PrettyBigRock";
        let w = self.launch_app(title, "about")?;
        self.check_tree("about", &[])?;
        let version = format!("version {}", pbr_manifest::VERSION);
        for fact in [version.as_str(), "display ", "memory ", "uptime ", "disk "] {
            let text = self.line(&format!("about: {fact}"))?;
            let value = text
                .lines()
                .rev()
                .find_map(|l| l.split_once(&format!("about: {fact}")).map(|(_, r)| r.to_string()))
                .unwrap_or_default();
            if value.contains('\u{2014}') {
                return Err(format!("About doesn't know its {fact}"));
            }
        }
        // The wallpaper photo's credit (note 0040, decision 10), as the window's own widget says.
        self.line("Wallpaper photo by Christopher Cameron-Dow, CC BY-SA 4.0")?;
        self.app_pictures(&w, title, "about", first)?;
        self.chord(&["ctrl", "w"])?;
        self.line("about: closing").map(|_| ())
    }
}

/// The app number written after the last `prefix` in `text` (`… as app 12`).
fn app_after(text: &str, prefix: &str) -> Result<u32, String> {
    let rest = text.rsplit(prefix).next().filter(|_| text.contains(prefix));
    let digits: String = rest.unwrap_or("").chars().take_while(char::is_ascii_digit).collect();
    digits.parse().map_err(|_| format!("no app number after \"{prefix}\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_that_ends_inside_a_character_is_still_read() {
        let path = std::env::temp_dir().join(format!("pbr-half-log-{}", std::process::id()));
        let whole = "[display] view 1\r\n[display] view 1 done\r\n[desktop] Test window —";
        std::fs::write(&path, &whole.as_bytes()[..whole.len() - 1]).unwrap();
        let text = qemu::read_log(&path);
        let _ = std::fs::remove_file(&path);
        assert!(last_view(&text).is_some(), "{text:?}");
    }

    #[test]
    fn reading_the_desktops_icon_lines() {
        let l = "[desktop] desktop: icon paint \"Rock Art\" paint at 58,382";
        let (app, title, icon, at) = icon_line(l).unwrap();
        assert_eq!((app.as_str(), title.as_str(), at), ("paint", "Rock Art", (58, 382)));
        assert_eq!(icon, pbr_desktop::icons::Icon::Paint);
        assert!(icon_line("[desktop] desktop: icon paint at 58,382").is_none());
        assert!(icon_line("[desktop] desktop: ready, 7 apps, 2 screens.").is_none());
    }

    #[test]
    fn reading_snakes_game_and_steering() {
        let text = "[snake] snake: view 1\n\
            [snake] snake: playing score 10 best 20 head 9,10 food 3,4 heading right length 5\n\
            [snake] snake: widget 0 canvas \"Snake board\" at 0,0 size 420x330\n";
        let s = last_snake(text).unwrap();
        assert_eq!(
            (s.state.as_str(), s.score, s.head, s.food),
            ("playing", 10, (9, 10), Some((3, 4)))
        );
        assert_eq!(s.heading, "right");
        assert_eq!(last_snake("[snake] snake: open."), None);
        // Towards the food, never straight back.
        assert_eq!(steer((5, 5), "right", (9, 2)), "right");
        assert_eq!(steer((9, 5), "right", (9, 2)), "up");
        assert_eq!(steer((9, 5), "right", (3, 5)), "down");
        assert_eq!(steer((9, 15), "right", (3, 5)), "up");
        assert_eq!(steer((9, 5), "down", (9, 2)), "right");
    }

    #[test]
    fn reading_the_gallerys_description() {
        let text = "[gallery] gallery: view 1\n[gallery] gallery: window 0 is 7\n\
            [gallery] gallery: widget 0 text field \"Type \\\"here\\\"\" at 8,40 size 200x24 id field focused value \"a \\\"b\\\"\"\n\
            [gallery] gallery: widget 0 check box \"Wrap\" at 8,70 size 60x24 id wrap unchecked\n\
            [gallery] gallery: view 1 done\n[gallery] gallery: view 2\n";
        let g = last_gallery_view(text).expect("a view");
        assert_eq!(g.windows, vec![(0, 7)]);
        let f = g.widget("field").unwrap();
        assert_eq!(
            (f.role.as_str(), f.label.as_str(), f.value.as_str()),
            ("text field", "Type \"here\"", "a \"b\"")
        );
        assert_eq!((f.x, f.y, f.width, f.height, f.focused), (8, 40, 200, 24, true));
        assert_eq!(g.widget("Wrap").unwrap().checked, Some(false));
        assert_eq!(g.focused().unwrap().key.as_deref(), Some("field"));
    }

    #[test]
    fn reading_the_last_whole_description() {
        let text = "\
[display] view 1
[display] screen 1 \"Virtual-1\" 1280x800 at 0,0 scale 100 main
[display] view 1 done
[wintest] wintest Alpha: window 1
[display] view 2
[display] screen 1 \"Virtual-1\" 1280x800 at 0,0 scale 100 main
[display] screen 3 \"Virtual-2\" 512x384 at 1280,0 scale 200 mirrors 1
[display] screen 1 window 1 \"Alpha \u{2014} a \"b\" c\" app 2 at 33,51 size 300x200 scale 100 drawn focused
[display] clipboard empty
[display] pointer at 5,6 screen 1
[display] view 2 done
[display] view 3
[display] screen 1 \"Virtual-1\" 1280x800 at 0,0 scale 100 main
";
        let v = last_view(text).unwrap();
        assert_eq!(v.screens.len(), 2);
        assert_eq!(
            v.screens[1],
            ScreenLine {
                number: 3,
                x: 1280,
                y: 0,
                width: 512,
                height: 384,
                scale: 200,
                mirrors: 1
            }
        );
        let w = &v.windows[0];
        assert_eq!(w.title, "Alpha \u{2014} a \"b\" c");
        assert_eq!(
            (w.screen, w.number, w.x, w.y, w.width, w.height, w.scale),
            (1, 1, 33, 51, 300, 200, 100)
        );
        assert!(w.is("drawn") && w.is("focused") && !w.is("minimised"));
        assert_eq!(v.pointer, Some((5, 6)));
    }
}
