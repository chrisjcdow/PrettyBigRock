// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Commands: turning the words of a line into a [`Command`] with its arguments checked.
//!
//! Nothing here touches the system. A line goes in; out comes either a typed command (a Rust
//! `enum`, a value that is exactly one of several named variants, each holding its own
//! arguments), or an error saying what was wrong in words the user can act on, with the
//! command's usage line.
//!
//! The rules, for every command:
//! - options (`-a`, `-r`) may come anywhere among the arguments; `--` ends them, so a name that
//!   begins with `-` can still be used; a command without options refuses anything that looks
//!   like one rather than treat it as a name;
//! - too few and too many arguments are both errors, naming what is missing or unexpected;
//! - text-taking commands (`echo`, `write`, `append`, the end of `adduser`, the end of `run`)
//!   take the rest of the words as they are and join them with single spaces;
//! - sizes the services limit (names, labels, arguments) are checked here, because the services
//!   would only refuse an over-long one as "malformed", which tells the user nothing.

use crate::help;
use crate::network::{MAX_HOST, MAX_PING_COUNT, MAX_URL, PING_COUNT};
use crate::words::{self, WordsError};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use pbr_interfaces::pbr_users::UserKind;

/// The longest app name `pbr.sandbox` accepts, in bytes.
pub const MAX_APP: usize = 64;
/// The longest arguments for an app `pbr.sandbox` accepts, in bytes.
pub const MAX_APP_ARGS: usize = 3072;
/// The longest user name `pbr.users` accepts, in bytes.
pub const MAX_USER_NAME: usize = 32;
/// The longest setting name `pbr.users` accepts, in bytes.
pub const MAX_SETTING_KEY: usize = 32;
/// The longest setting value `pbr.users` accepts, in bytes.
pub const MAX_SETTING_VALUE: usize = 128;
/// The longest display name `pbr.users` accepts, in bytes.
pub const MAX_DISPLAY_NAME: usize = 128;
/// The longest volume label `pbr.users` accepts, in bytes.
pub const MAX_LABEL: usize = 64;

/// Which app a command means: its number, or its name (then the most recently started running
/// app of that name).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppRef {
    /// An app's number, as `apps` shows it.
    Id(u32),
    /// An app's name.
    Name(String),
}

impl fmt::Display for AppRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppRef::Id(n) => write!(f, "{n}"),
            AppRef::Name(name) => f.write_str(name),
        }
    }
}

/// One command, with its arguments. Paths are as typed: the shell makes them absolute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// `help`
    Help,
    /// `about`
    About,
    /// `clear`
    Clear,
    /// `echo TEXT…`: the words joined by single spaces.
    Echo(String),
    /// `ls [-a] [PATH]`
    Ls {
        /// Show names beginning with `.` too.
        all: bool,
        /// The folder, or the current one.
        path: Option<String>,
    },
    /// `cd [PATH]`: `/Home` if there is no path.
    Cd(Option<String>),
    /// `pwd`
    Pwd,
    /// `cat FILE`
    Cat(String),
    /// `info PATH`
    Info(String),
    /// `mkdir PATH`
    Mkdir(String),
    /// `write FILE TEXT…`
    Write {
        /// The file.
        file: String,
        /// The words joined by single spaces (the shell adds the final `\n`).
        text: String,
    },
    /// `append FILE TEXT…`
    Append {
        /// The file.
        file: String,
        /// The words joined by single spaces (the shell adds the final `\n`).
        text: String,
    },
    /// `cp [-r] FROM TO`
    Cp {
        /// Copy a folder and everything in it.
        recursive: bool,
        /// What to copy.
        from: String,
        /// Where to: a new name, or a folder to copy into.
        to: String,
    },
    /// `mv FROM TO`
    Mv {
        /// What to move.
        from: String,
        /// Where to: a new name, or a folder to move into.
        to: String,
    },
    /// `rm [-r] PATH`
    Rm {
        /// Remove a folder and everything in it.
        recursive: bool,
        /// What to remove.
        path: String,
    },
    /// `volumes`
    Volumes,
    /// `df`
    Df,
    /// `format VOLUME LABEL`
    Format {
        /// The volume's number, from `volumes`.
        volume: u32,
        /// The label to give it.
        label: String,
    },
    /// `setup VOLUME NAME`
    Setup {
        /// The volume's number, from `volumes`.
        volume: u32,
        /// The first administrator's name.
        name: String,
    },
    /// `whoami`
    Whoami,
    /// `settings`
    Settings,
    /// `set KEY VALUE`
    Set {
        /// The setting's name (`layout`, `timezone`).
        key: String,
        /// What to set it to (never empty: clearing is `unset`).
        value: String,
    },
    /// `set KEY` with no value: shows that one setting, and how to change it. It changes
    /// nothing, so a `set timezone` typed to look can't lose the zone.
    ShowSetting(String),
    /// `unset KEY`: takes a setting away, back to its default (`timezone`, `clocks` and
    /// `wallpaper` can be; the users service refuses the others).
    Unset(String),
    /// `users`
    Users,
    /// `adduser NAME [admin|standard] [DISPLAY NAME…]`
    AddUser {
        /// The new user's name.
        name: String,
        /// Administrator or standard (standard if not said).
        kind: UserKind,
        /// The name people see (the user name if not said).
        display: String,
    },
    /// `run APP [FILE…] [-- ARGS…]`
    Run {
        /// The app.
        app: String,
        /// The files to give it, as typed.
        files: Vec<String>,
        /// The arguments after `--`, joined by single spaces.
        args: String,
    },
    /// `apps`
    Apps,
    /// `grants APP`
    Grants(AppRef),
    /// `revoke APP PATH`
    Revoke {
        /// The app.
        app: AppRef,
        /// The path to take back, as typed.
        path: String,
    },
    /// `stop APP`
    Stop(AppRef),
    /// `shutdown`
    Shutdown,
    /// `poweroff`: 1.3's name, turning the computer off (note 0024, section 7)
    PowerOff,
    /// `reboot`: restarting it
    Reboot,
    /// `update [FILE]`: installs that update of the system (note 0042, section 6), or says what is
    /// running and what is waiting.
    Update(Option<String>),
    /// `potato`
    Potato,
    /// `date [ZONE]` (and `time`): the wall clock in the user's time zone, or in ZONE (any name
    /// the `timezone` setting takes; whether it is one is checked when it runs).
    Date(Option<String>),
    /// `zones [TEXT]`: the time zones whose name or note has TEXT in it.
    Zones(String),
    /// `worlds [TEXT]`: the other worlds there are clocks for (note 0044).
    Worlds(String),
    /// `tz`, which is gone: it says what to use instead (note 0041).
    Tz,
    /// `uptime`
    Uptime,
    /// `mem`
    Mem,
    /// `fetch` (and `neofetch`): the system summary.
    Fetch,
    /// `fetch URL [FILE]`: that web page, shown or saved in FILE (note 0039, section 5).
    FetchUrl {
        /// What to fetch.
        url: String,
        /// Where to save it.
        file: Option<String>,
    },
    /// `net`: the network's cards, addresses, routes and DNS servers.
    Net,
    /// `ping HOST [COUNT]`
    Ping {
        /// A name or an address, as typed.
        host: String,
        /// How many echo requests to send.
        count: u32,
    },
    /// `lookup NAME`: a name's addresses.
    Lookup(String),
    /// `calc EXPR…`: the words joined by single spaces.
    Calc(String),
    /// `edit [FILE]`: Notepad, with the file if there is one, as typed.
    Edit(Option<String>),
    /// `open APP`
    Open(String),
    /// `disk`
    Disk,
    /// `check [VOLUME] [fix]` (and `fsck`)
    Check {
        /// The volume's number, from `volumes`; `None` for the system volume.
        volume: Option<u32>,
        /// Repair what can be repaired.
        fix: bool,
    },
    /// `fortune`
    Fortune,
}

impl Command {
    /// The word that typed this command, for messages (`ls: …`).
    pub fn name(&self) -> &'static str {
        match self {
            Command::Help => "help",
            Command::About => "about",
            Command::Clear => "clear",
            Command::Echo(_) => "echo",
            Command::Ls { .. } => "ls",
            Command::Cd(_) => "cd",
            Command::Pwd => "pwd",
            Command::Cat(_) => "cat",
            Command::Info(_) => "info",
            Command::Mkdir(_) => "mkdir",
            Command::Write { .. } => "write",
            Command::Append { .. } => "append",
            Command::Cp { .. } => "cp",
            Command::Mv { .. } => "mv",
            Command::Rm { .. } => "rm",
            Command::Volumes => "volumes",
            Command::Df => "df",
            Command::Format { .. } => "format",
            Command::Setup { .. } => "setup",
            Command::Whoami => "whoami",
            Command::Settings => "settings",
            Command::Set { .. } | Command::ShowSetting(_) => "set",
            Command::Unset(_) => "unset",
            Command::Users => "users",
            Command::AddUser { .. } => "adduser",
            Command::Run { .. } => "run",
            Command::Apps => "apps",
            Command::Grants(_) => "grants",
            Command::Revoke { .. } => "revoke",
            Command::Stop(_) => "stop",
            Command::Shutdown => "shutdown",
            Command::PowerOff => "poweroff",
            Command::Reboot => "reboot",
            Command::Update(_) => "update",
            Command::Potato => "potato",
            Command::Date(_) => "date",
            Command::Zones(_) => "zones",
            Command::Worlds(_) => "worlds",
            Command::Tz => "tz",
            Command::Uptime => "uptime",
            Command::Mem => "mem",
            Command::Fetch | Command::FetchUrl { .. } => "fetch",
            Command::Net => "net",
            Command::Ping { .. } => "ping",
            Command::Lookup(_) => "lookup",
            Command::Calc(_) => "calc",
            Command::Edit(_) => "edit",
            Command::Open(_) => "open",
            Command::Disk => "disk",
            Command::Check { .. } => "check",
            Command::Fortune => "fortune",
        }
    }
}

/// What is wrong with a command's arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// An option the command doesn't have (`-x`, or `--long`).
    UnknownOption(String),
    /// A required argument is missing: its name.
    Missing(&'static str),
    /// An argument too many: the first extra one.
    Extra(String),
    /// A number was needed.
    NotANumber {
        /// What the number is (`VOLUME`).
        what: &'static str,
        /// What was typed.
        text: String,
    },
    /// A number outside what the command takes (which starts at 1).
    OutOfRange {
        /// What the number is (`COUNT`).
        what: &'static str,
        /// The largest allowed.
        max: u32,
    },
    /// Longer than a service accepts.
    TooLong {
        /// What it is.
        what: &'static str,
        /// The most bytes allowed.
        max: usize,
    },
}

/// Why a line isn't a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// No command by that name.
    UnknownCommand(String),
    /// A command, with arguments that don't fit.
    Bad {
        /// The command's name.
        command: &'static str,
        /// What is wrong.
        problem: Problem,
    },
}

/// Cuts a long argument down so that an error message stays a line.
fn shorten(text: &str) -> String {
    match text.char_indices().nth(40) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => String::from(text),
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::UnknownCommand(word) => {
                write!(f, "{}: no such command. Type help for the commands.", shorten(word))
            }
            ParseError::Bad { command, problem } => {
                write!(f, "{command}: ")?;
                match problem {
                    Problem::UnknownOption(o) => write!(f, "unknown option {}", shorten(o))?,
                    Problem::Missing(what) => write!(f, "{what} is missing")?,
                    Problem::Extra(x) => {
                        write!(f, "too many arguments (didn't expect \"{}\")", shorten(x))?;
                    }
                    Problem::NotANumber { what, text } => {
                        write!(f, "{what} must be a number, not \"{}\"", shorten(text))?;
                    }
                    Problem::OutOfRange { what, max } => {
                        write!(f, "{what} must be from 1 to {max}")?;
                    }
                    Problem::TooLong { what, max } => {
                        write!(f, "{what} is too long ({max} bytes at most)")?;
                    }
                }
                write!(f, ". Usage: {}", help::usage(command))
            }
        }
    }
}

/// Why a line couldn't be turned into a command: the words, or the arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineError {
    /// The line couldn't be split into words.
    Words(WordsError),
    /// The words aren't a command.
    Parse(ParseError),
}

impl fmt::Display for LineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LineError::Words(e) => write!(f, "shell: {e}"),
            LineError::Parse(e) => e.fmt(f),
        }
    }
}

/// Reads one line typed at the prompt: `Ok(None)` for an empty line, which does nothing.
pub fn parse_line(line: &str) -> Result<Option<Command>, LineError> {
    let words = words::split(line).map_err(LineError::Words)?;
    parse(&words).map_err(LineError::Parse)
}

/// The command that 1.3's name for it means: `dir` is `ls`, `cls` is `clear`, and so on. A name
/// that is no one's other name is given back as it is. (Errors are then about the command by
/// its own name: `del` with nothing after it says `rm: PATH is missing`.)
pub fn alias(name: &str) -> &str {
    match name {
        "?" => "help",
        "ver" => "about",
        "neofetch" => "fetch",
        "cls" => "clear",
        "time" => "date",
        "dir" => "ls",
        "type" => "cat",
        "md" => "mkdir",
        "copy" => "cp",
        "move" | "ren" => "mv",
        "del" | "rmdir" => "rm",
        "fsck" => "check",
        other => other,
    }
}

/// Reads a command from its words: `Ok(None)` if there are none.
pub fn parse(words: &[String]) -> Result<Option<Command>, ParseError> {
    let Some((name, args)) = words.split_first() else { return Ok(None) };
    let name = alias(name);
    let command = match name {
        "help" => no_arguments("help", args, Command::Help)?,
        "about" => no_arguments("about", args, Command::About)?,
        "clear" => no_arguments("clear", args, Command::Clear)?,
        "pwd" => no_arguments("pwd", args, Command::Pwd)?,
        "volumes" => no_arguments("volumes", args, Command::Volumes)?,
        "df" => no_arguments("df", args, Command::Df)?,
        "whoami" => no_arguments("whoami", args, Command::Whoami)?,
        "settings" => no_arguments("settings", args, Command::Settings)?,
        "users" => no_arguments("users", args, Command::Users)?,
        "apps" => no_arguments("apps", args, Command::Apps)?,
        "shutdown" => no_arguments("shutdown", args, Command::Shutdown)?,
        "poweroff" => no_arguments("poweroff", args, Command::PowerOff)?,
        "reboot" => no_arguments("reboot", args, Command::Reboot)?,
        "update" => {
            let (_, operands) = scan("update", args, "")?;
            Command::Update(at_most_one("update", &operands)?.map(String::from))
        }
        "potato" => no_arguments("potato", args, Command::Potato)?,
        "uptime" => no_arguments("uptime", args, Command::Uptime)?,
        "mem" => no_arguments("mem", args, Command::Mem)?,
        "fetch" => {
            let operands: Vec<&str> = args.iter().map(String::as_str).collect();
            let (url, file) = match operands.as_slice() {
                [] => return Ok(Some(Command::Fetch)),
                [url] => (url, None),
                [url, file] => (url, Some(String::from(*file))),
                [_, _, extra, ..] => return Err(bad("fetch", Problem::Extra((*extra).into()))),
            };
            Command::FetchUrl { url: limited("fetch", "URL", url, MAX_URL)?, file }
        }
        "net" => no_arguments("net", args, Command::Net)?,
        "lookup" => {
            let operands: Vec<&str> = args.iter().map(String::as_str).collect();
            let [name] = fixed("lookup", &operands, ["NAME"])?;
            Command::Lookup(limited("lookup", "NAME", name, MAX_HOST)?)
        }
        "ping" => {
            let operands: Vec<&str> = args.iter().map(String::as_str).collect();
            let (host, count) = match operands.as_slice() {
                [] => return Err(bad("ping", Problem::Missing("HOST"))),
                [host] => (*host, PING_COUNT),
                [host, count] => (*host, number("ping", "COUNT", count)?),
                [_, _, extra, ..] => return Err(bad("ping", Problem::Extra((*extra).into()))),
            };
            if !(1..=MAX_PING_COUNT).contains(&count) {
                return Err(bad(
                    "ping",
                    Problem::OutOfRange { what: "COUNT", max: MAX_PING_COUNT },
                ));
            }
            Command::Ping { host: limited("ping", "HOST", host, MAX_HOST)?, count }
        }
        "disk" => no_arguments("disk", args, Command::Disk)?,
        "fortune" => no_arguments("fortune", args, Command::Fortune)?,
        // `tz` took hours; it is gone, and whatever follows it, it says what to use now.
        "tz" => Command::Tz,
        "date" => {
            // No options here either: a zone's name never starts with `-`.
            let operands: Vec<&str> = args.iter().map(String::as_str).collect();
            let zone = at_most_one("date", &operands)?;
            Command::Date(zone.map(|z| limited("date", "ZONE", z, MAX_SETTING_VALUE)).transpose()?)
        }
        "zones" => {
            let text = args.join(" ");
            Command::Zones(limited("zones", "TEXT", &text, MAX_SETTING_VALUE)?)
        }
        "worlds" => {
            let text = args.join(" ");
            Command::Worlds(limited("worlds", "TEXT", &text, MAX_SETTING_VALUE)?)
        }
        // Like `echo`, the rest of the line is the sum, so `calc -3+5` and `calc 2 + 3` work.
        "calc" => {
            if args.is_empty() {
                return Err(bad("calc", Problem::Missing("EXPR")));
            }
            Command::Calc(args.join(" "))
        }
        "edit" => {
            let (_, operands) = scan("edit", args, "")?;
            Command::Edit(at_most_one("edit", &operands)?.map(String::from))
        }
        "open" => {
            let (_, operands) = scan("open", args, "")?;
            let [app] = fixed("open", &operands, ["APP"])?;
            Command::Open(limited("open", "APP", app, MAX_APP)?)
        }
        "check" => check(args)?,
        "echo" => Command::Echo(args.join(" ")),
        "ls" => {
            let (flags, operands) = scan("ls", args, "a")?;
            let path = at_most_one("ls", &operands)?.map(String::from);
            Command::Ls { all: flags.contains(&'a'), path }
        }
        "cd" => {
            let (_, operands) = scan("cd", args, "")?;
            Command::Cd(at_most_one("cd", &operands)?.map(String::from))
        }
        "cat" => Command::Cat(one_path("cat", "FILE", args)?),
        "info" => Command::Info(one_path("info", "PATH", args)?),
        "mkdir" => Command::Mkdir(one_path("mkdir", "PATH", args)?),
        "write" | "append" => {
            let command = if name == "write" { "write" } else { "append" };
            let Some((file, text)) = args.split_first() else {
                return Err(bad(command, Problem::Missing("FILE")));
            };
            let (file, text) = (file.clone(), text.join(" "));
            if command == "write" {
                Command::Write { file, text }
            } else {
                Command::Append { file, text }
            }
        }
        "cp" => {
            let (flags, operands) = scan("cp", args, "r")?;
            let [from, to] = fixed("cp", &operands, ["FROM", "TO"])?;
            Command::Cp { recursive: flags.contains(&'r'), from: from.into(), to: to.into() }
        }
        "mv" => {
            let (_, operands) = scan("mv", args, "")?;
            let [from, to] = fixed("mv", &operands, ["FROM", "TO"])?;
            Command::Mv { from: from.into(), to: to.into() }
        }
        "rm" => {
            let (flags, operands) = scan("rm", args, "r")?;
            let [path] = fixed("rm", &operands, ["PATH"])?;
            Command::Rm { recursive: flags.contains(&'r'), path: path.into() }
        }
        "format" => {
            let (_, operands) = scan("format", args, "")?;
            let [volume, label] = fixed("format", &operands, ["VOLUME", "LABEL"])?;
            Command::Format {
                volume: number("format", "VOLUME", volume)?,
                label: limited("format", "LABEL", label, MAX_LABEL)?,
            }
        }
        "setup" => {
            let (_, operands) = scan("setup", args, "")?;
            let [volume, user] = fixed("setup", &operands, ["VOLUME", "NAME"])?;
            Command::Setup {
                volume: number("setup", "VOLUME", volume)?,
                name: limited("setup", "NAME", user, MAX_USER_NAME)?,
            }
        }
        "set" => {
            // Not `scan`: a value such as `-05:00` begins with `-` and is no option. Only the
            // key could be one.
            let Some((key, values)) = args.split_first() else {
                return Err(bad("set", Problem::Missing("KEY")));
            };
            if is_option(key) {
                return Err(bad("set", Problem::UnknownOption(key.clone())));
            }
            let key = limited("set", "KEY", key, MAX_SETTING_KEY)?;
            // `clocks` takes up to four zones, each a word; the others take one. With nothing
            // after the key, the setting is shown, not changed: clearing one takes `unset`, a
            // word nobody types by accident.
            let value = match (key.as_str(), values) {
                (_, []) => return Ok(Some(Command::ShowSetting(key))),
                ("clocks", _) => values.join(" "),
                (_, [one]) => one.clone(),
                (_, [_, extra, ..]) => return Err(bad("set", Problem::Extra(extra.clone()))),
            };
            Command::Set { key, value: limited("set", "VALUE", &value, MAX_SETTING_VALUE)? }
        }
        "unset" => {
            let (_, operands) = scan("unset", args, "")?;
            let [key] = fixed("unset", &operands, ["KEY"])?;
            Command::Unset(limited("unset", "KEY", key, MAX_SETTING_KEY)?)
        }
        "adduser" => add_user(args)?,
        "run" => run(args)?,
        "grants" => {
            let (_, operands) = scan("grants", args, "")?;
            let [app] = fixed("grants", &operands, ["APP"])?;
            Command::Grants(app_ref("grants", app)?)
        }
        "revoke" => {
            let (_, operands) = scan("revoke", args, "")?;
            let [app, path] = fixed("revoke", &operands, ["APP", "PATH"])?;
            Command::Revoke { app: app_ref("revoke", app)?, path: path.into() }
        }
        "stop" => {
            let (_, operands) = scan("stop", args, "")?;
            let [app] = fixed("stop", &operands, ["APP"])?;
            Command::Stop(app_ref("stop", app)?)
        }
        other => return Err(ParseError::UnknownCommand(other.into())),
    };
    Ok(Some(command))
}

fn bad(command: &'static str, problem: Problem) -> ParseError {
    ParseError::Bad { command, problem }
}

/// Whether a word is an option: it starts with `-` and is more than a lone `-` (which is
/// an ordinary argument, by convention meaning "standard input" elsewhere).
fn is_option(word: &str) -> bool {
    word.len() > 1 && word.starts_with('-')
}

/// Separates `args` into the single-letter options in `allowed` (the flags found) and the other
/// arguments. A `--` ends the options. Anything else that looks like an option is an error.
///
/// The `'a` in the signature is a *lifetime*: it says the returned `&str`s borrow from `args`
/// and can't outlive it, so no text is copied.
fn scan<'a>(
    command: &'static str,
    args: &'a [String],
    allowed: &str,
) -> Result<(Vec<char>, Vec<&'a str>), ParseError> {
    let mut flags = Vec::new();
    let mut operands = Vec::new();
    let mut options_over = false;
    for arg in args {
        if options_over || !is_option(arg) {
            operands.push(arg.as_str());
        } else if arg == "--" {
            options_over = true;
        } else if arg.starts_with("--") {
            return Err(bad(command, Problem::UnknownOption(arg.clone())));
        } else {
            for c in arg[1..].chars() {
                if !allowed.contains(c) {
                    return Err(bad(command, Problem::UnknownOption(format!("-{c}"))));
                }
                if !flags.contains(&c) {
                    flags.push(c);
                }
            }
        }
    }
    Ok((flags, operands))
}

/// A command that takes nothing: `command` itself if `args` is empty.
fn no_arguments(
    name: &'static str,
    args: &[String],
    command: Command,
) -> Result<Command, ParseError> {
    match args.first() {
        None => Ok(command),
        Some(extra) if is_option(extra) => Err(bad(name, Problem::UnknownOption(extra.clone()))),
        Some(extra) => Err(bad(name, Problem::Extra(extra.clone()))),
    }
}

/// Exactly `N` arguments, called `names`. (`N` is a *const generic*: a number that is part of
/// the function's type, so the answer is an array with exactly `N` places and the caller can
/// unpack it with `let [from, to] = …`.)
fn fixed<'a, const N: usize>(
    command: &'static str,
    operands: &[&'a str],
    names: [&'static str; N],
) -> Result<[&'a str; N], ParseError> {
    if operands.len() < N {
        return Err(bad(command, Problem::Missing(names[operands.len()])));
    }
    if operands.len() > N {
        return Err(bad(command, Problem::Extra(operands[N].into())));
    }
    Ok(core::array::from_fn(|i| operands[i]))
}

/// No argument or one.
fn at_most_one<'a>(
    command: &'static str,
    operands: &[&'a str],
) -> Result<Option<&'a str>, ParseError> {
    match operands {
        [] => Ok(None),
        [one] => Ok(Some(one)),
        [_, extra, ..] => Err(bad(command, Problem::Extra((*extra).into()))),
    }
}

/// A command whose only argument is one path, with no options.
fn one_path(
    command: &'static str,
    what: &'static str,
    args: &[String],
) -> Result<String, ParseError> {
    let (_, operands) = scan(command, args, "")?;
    let [path] = fixed(command, &operands, [what])?;
    Ok(path.into())
}

/// A whole number: only digits, and it fits in 32 bits.
fn number(command: &'static str, what: &'static str, text: &str) -> Result<u32, ParseError> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    match text.parse::<u32>() {
        Ok(n) if digits => Ok(n),
        _ => Err(bad(command, Problem::NotANumber { what, text: text.into() })),
    }
}

/// `text`, if it is at most `max` bytes.
fn limited(
    command: &'static str,
    what: &'static str,
    text: &str,
    max: usize,
) -> Result<String, ParseError> {
    if text.len() > max {
        return Err(bad(command, Problem::TooLong { what, max }));
    }
    Ok(text.into())
}

/// An app: all digits means its number, anything else its name.
fn app_ref(command: &'static str, text: &str) -> Result<AppRef, ParseError> {
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        return number(command, "APP", text).map(AppRef::Id);
    }
    limited(command, "APP", text, MAX_APP).map(AppRef::Name)
}

/// `check [VOLUME] [fix]`: the two may come in either order, each once.
fn check(args: &[String]) -> Result<Command, ParseError> {
    let (_, operands) = scan("check", args, "")?;
    let (mut volume, mut fix) = (None, false);
    for operand in operands {
        if operand == "fix" && !fix {
            fix = true;
        } else if volume.is_none() && operand != "fix" {
            volume = Some(number("check", "VOLUME", operand)?);
        } else {
            return Err(bad("check", Problem::Extra(operand.into())));
        }
    }
    Ok(Command::Check { volume, fix })
}

/// `adduser NAME [admin|standard] [DISPLAY NAME…]`.
fn add_user(args: &[String]) -> Result<Command, ParseError> {
    let Some((name, rest)) = args.split_first() else {
        return Err(bad("adduser", Problem::Missing("NAME")));
    };
    let name = limited("adduser", "NAME", name, MAX_USER_NAME)?;
    // The kind is optional, so the first word after the name is the kind only if it says so;
    // otherwise it is the start of the display name.
    let (kind, rest) = match rest.split_first() {
        Some((word, tail)) if word == "admin" => (UserKind::Admin, tail),
        Some((word, tail)) if word == "standard" => (UserKind::Standard, tail),
        _ => (UserKind::Standard, rest),
    };
    let display = if rest.is_empty() { name.clone() } else { rest.join(" ") };
    let display = limited("adduser", "DISPLAY NAME", &display, MAX_DISPLAY_NAME)?;
    Ok(Command::AddUser { name, kind, display })
}

/// `run APP [FILE…] [-- ARGS…]`.
fn run(args: &[String]) -> Result<Command, ParseError> {
    let Some((app, rest)) = args.split_first() else {
        return Err(bad("run", Problem::Missing("APP")));
    };
    if app == "--" {
        return Err(bad("run", Problem::Missing("APP")));
    }
    if is_option(app) {
        return Err(bad("run", Problem::UnknownOption(app.clone())));
    }
    let app = limited("run", "APP", app, MAX_APP)?;
    let (files, app_args) = match rest.iter().position(|w| w == "--") {
        Some(at) => (&rest[..at], &rest[at + 1..]),
        None => (rest, &rest[rest.len()..]),
    };
    if let Some(option) = files.iter().find(|w| is_option(w)) {
        return Err(bad("run", Problem::UnknownOption(option.clone())));
    }
    let args = limited("run", "the arguments", &app_args.join(" "), MAX_APP_ARGS)?;
    Ok(Command::Run { app, files: files.to_vec(), args })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    fn ok(line: &str) -> Command {
        parse_line(line).unwrap().unwrap()
    }

    fn err(line: &str) -> String {
        match parse_line(line) {
            Err(e) => e.to_string(),
            other => panic!("{line:?} should be refused, got {other:?}"),
        }
    }

    fn s(text: &str) -> String {
        text.to_string()
    }

    #[test]
    fn empty_lines_do_nothing() {
        assert_eq!(parse_line(""), Ok(None));
        assert_eq!(parse_line("    "), Ok(None));
        assert_eq!(parse(&[]), Ok(None));
    }

    #[test]
    fn simple_commands() {
        assert_eq!(ok("help"), Command::Help);
        assert_eq!(ok("  about  "), Command::About);
        assert_eq!(ok("clear"), Command::Clear);
        assert_eq!(ok("pwd"), Command::Pwd);
        assert_eq!(ok("volumes"), Command::Volumes);
        assert_eq!(ok("df"), Command::Df);
        assert_eq!(ok("whoami"), Command::Whoami);
        assert_eq!(ok("settings"), Command::Settings);
        assert_eq!(
            ok("set layout us-intl"),
            Command::Set { key: "layout".into(), value: "us-intl".into() }
        );
        assert_eq!(
            ok("set timezone +02:00"),
            Command::Set { key: "timezone".into(), value: "+02:00".into() }
        );
        assert!(err("set").contains("KEY is missing"));
        assert_eq!(ok("set layout"), Command::ShowSetting(s("layout")));
        assert!(err("set layout gb us").contains("too many"));
        assert_eq!(ok("users"), Command::Users);
        assert_eq!(ok("apps"), Command::Apps);
        assert_eq!(ok("shutdown"), Command::Shutdown);
        assert_eq!(ok("poweroff"), Command::PowerOff);
        assert_eq!(ok("reboot"), Command::Reboot);
        assert_eq!(ok("potato"), Command::Potato);
    }

    #[test]
    fn echo_joins_words() {
        assert_eq!(ok("echo"), Command::Echo(s("")));
        assert_eq!(ok("echo  a   b  "), Command::Echo(s("a b")));
        assert_eq!(ok(r#"echo "a  b" -n --"#), Command::Echo(s("a  b -n --")));
    }

    #[test]
    fn ls_and_cd() {
        assert_eq!(ok("ls"), Command::Ls { all: false, path: None });
        assert_eq!(ok("ls -a"), Command::Ls { all: true, path: None });
        assert_eq!(ok("ls /Home -a"), Command::Ls { all: true, path: Some(s("/Home")) });
        assert_eq!(ok("ls -aa x"), Command::Ls { all: true, path: Some(s("x")) });
        assert_eq!(ok("ls -- -a"), Command::Ls { all: false, path: Some(s("-a")) });
        assert_eq!(ok("ls -"), Command::Ls { all: false, path: Some(s("-")) });
        assert_eq!(ok(r#"ls "My Files""#), Command::Ls { all: false, path: Some(s("My Files")) });
        assert_eq!(ok("cd"), Command::Cd(None));
        assert_eq!(ok("cd .."), Command::Cd(Some(s(".."))));
        assert!(err("cd a b").contains("didn't expect \"b\""));
        assert!(err("cd -x").contains("unknown option -x"));
    }

    #[test]
    fn update_takes_a_file_or_nothing() {
        assert_eq!(ok("update"), Command::Update(None));
        assert_eq!(ok("update new.pbu"), Command::Update(Some(s("new.pbu"))));
        assert!(err("update a b").starts_with("update: too many arguments"));
        assert!(err("update -f a").starts_with("update: unknown option -f"));
    }

    #[test]
    fn one_path_commands() {
        assert_eq!(ok("cat a.txt"), Command::Cat(s("a.txt")));
        assert_eq!(ok("info /x"), Command::Info(s("/x")));
        assert_eq!(ok("mkdir new"), Command::Mkdir(s("new")));
        assert_eq!(err("cat"), "cat: FILE is missing. Usage: cat FILE");
        assert_eq!(err("mkdir"), "mkdir: PATH is missing. Usage: mkdir PATH");
        assert!(err("info a b").starts_with("info: too many arguments"));
        assert!(err("cat -n a").starts_with("cat: unknown option -n"));
    }

    #[test]
    fn write_and_append() {
        assert_eq!(
            ok("write a.txt hello world"),
            Command::Write { file: s("a.txt"), text: s("hello world") }
        );
        assert_eq!(
            ok(r#"write a.txt "two  words" -x"#),
            Command::Write { file: s("a.txt"), text: s("two  words -x") }
        );
        assert_eq!(ok("write a.txt"), Command::Write { file: s("a.txt"), text: s("") });
        assert_eq!(ok(r#"append log "" """#), Command::Append { file: s("log"), text: s(" ") });
        assert_eq!(err("write"), "write: FILE is missing. Usage: write FILE TEXT...");
        assert_eq!(err("append"), "append: FILE is missing. Usage: append FILE TEXT...");
    }

    #[test]
    fn copy_move_remove() {
        assert_eq!(ok("cp a b"), Command::Cp { recursive: false, from: s("a"), to: s("b") });
        assert_eq!(ok("cp -r a b"), Command::Cp { recursive: true, from: s("a"), to: s("b") });
        assert_eq!(ok("cp a b -r"), Command::Cp { recursive: true, from: s("a"), to: s("b") });
        assert_eq!(ok("cp -- -r b"), Command::Cp { recursive: false, from: s("-r"), to: s("b") });
        assert_eq!(ok("mv a b"), Command::Mv { from: s("a"), to: s("b") });
        assert_eq!(ok("rm a"), Command::Rm { recursive: false, path: s("a") });
        assert_eq!(ok("rm -r a"), Command::Rm { recursive: true, path: s("a") });
        assert_eq!(err("cp a"), "cp: TO is missing. Usage: cp [-r] FROM TO");
        assert_eq!(err("cp"), "cp: FROM is missing. Usage: cp [-r] FROM TO");
        assert!(err("cp a b c").contains("didn't expect \"c\""));
        assert!(err("mv -r a b").contains("unknown option -r"));
        assert!(err("rm -rf a").contains("unknown option -f"));
        assert!(err("rm --recursive a").contains("unknown option --recursive"));
        assert!(err("rm").contains("PATH is missing"));
        assert!(err("rm a b").contains("too many"));
        assert!(err("rm -r").contains("PATH is missing"));
    }

    #[test]
    fn disks() {
        assert_eq!(ok("format 3 Data"), Command::Format { volume: 3, label: s("Data") });
        assert_eq!(
            ok(r#"format 12 "My Disk""#),
            Command::Format { volume: 12, label: s("My Disk") }
        );
        assert_eq!(ok("setup 1 chris"), Command::Setup { volume: 1, name: s("chris") });
        assert!(err("format x Data").contains("VOLUME must be a number, not \"x\""));
        assert!(err("format -1 Data").contains("unknown option -1"));
        assert!(err("format +1 Data").contains("must be a number"));
        assert!(err("format 99999999999 Data").contains("must be a number"));
        assert!(err("format 3").contains("LABEL is missing"));
        assert!(err("format").contains("VOLUME is missing"));
        assert!(
            err(&format!("format 1 {}", "x".repeat(65)))
                .contains("LABEL is too long (64 bytes at most)")
        );
        assert!(parse_line(&format!("format 1 {}", "x".repeat(64))).is_ok());
        assert!(err(&format!("setup 1 {}", "x".repeat(33))).contains("NAME is too long"));
        assert!(err("setup 1").contains("NAME is missing"));
        assert!(err("setup 1 a b").contains("too many"));
    }

    #[test]
    fn users() {
        let add = |name: &str, kind, display: &str| Command::AddUser {
            name: s(name),
            kind,
            display: s(display),
        };
        assert_eq!(ok("adduser alice"), add("alice", UserKind::Standard, "alice"));
        assert_eq!(ok("adduser alice admin"), add("alice", UserKind::Admin, "alice"));
        assert_eq!(ok("adduser alice standard"), add("alice", UserKind::Standard, "alice"));
        assert_eq!(
            ok("adduser alice Alice Brown"),
            add("alice", UserKind::Standard, "Alice Brown")
        );
        assert_eq!(
            ok("adduser alice admin Alice Brown"),
            add("alice", UserKind::Admin, "Alice Brown")
        );
        assert_eq!(
            ok(r#"adduser alice admin "Alice  B""#),
            add("alice", UserKind::Admin, "Alice  B")
        );
        // Only the exact words choose a kind.
        assert_eq!(ok("adduser alice Admin"), add("alice", UserKind::Standard, "Admin"));
        assert_eq!(
            err("adduser"),
            "adduser: NAME is missing. Usage: adduser NAME [admin|standard] [DISPLAY NAME...]"
        );
        assert!(err(&format!("adduser {}", "a".repeat(33))).contains("NAME is too long"));
        assert!(
            err(&format!("adduser a {}", "x".repeat(129))).contains("DISPLAY NAME is too long")
        );
        assert!(parse_line(&format!("adduser a {}", "x".repeat(128))).is_ok());
    }

    #[test]
    fn run_command() {
        let run = |app: &str, files: &[&str], args: &str| Command::Run {
            app: s(app),
            files: files.iter().map(|f| s(f)).collect(),
            args: s(args),
        };
        assert_eq!(ok("run notes"), run("notes", &[], ""));
        assert_eq!(ok("run notes a.txt b.txt"), run("notes", &["a.txt", "b.txt"], ""));
        assert_eq!(ok("run notes a.txt -- x y"), run("notes", &["a.txt"], "x y"));
        assert_eq!(ok("run notes -- x  y"), run("notes", &[], "x y"));
        assert_eq!(ok("run notes --"), run("notes", &[], ""));
        assert_eq!(ok(r#"run notes "a b.txt""#), run("notes", &["a b.txt"], ""));
        // Everything after the first `--` is an argument, options and all.
        assert_eq!(ok("run notes -- -a -- -b"), run("notes", &[], "-a -- -b"));
        assert_eq!(err("run"), "run: APP is missing. Usage: run APP [FILE...] [-- ARGS...]");
        assert!(err("run --").contains("APP is missing"));
        assert!(err("run -x").contains("unknown option -x"));
        assert!(err("run notes -x").contains("unknown option -x"));
        assert!(err(&format!("run {}", "a".repeat(65))).contains("APP is too long"));
        assert!(
            err(&format!("run a -- {}", "x".repeat(3073))).contains("the arguments is too long")
        );
        assert!(parse_line(&format!("run a -- {}", "x".repeat(3072))).is_ok());
    }

    #[test]
    fn apps_and_permissions() {
        assert_eq!(ok("grants 7"), Command::Grants(AppRef::Id(7)));
        assert_eq!(ok("grants notes"), Command::Grants(AppRef::Name(s("notes"))));
        assert_eq!(ok("stop 12"), Command::Stop(AppRef::Id(12)));
        assert_eq!(
            ok("revoke notes /Home/Documents"),
            Command::Revoke { app: AppRef::Name(s("notes")), path: s("/Home/Documents") }
        );
        assert_eq!(ok("revoke 3 x"), Command::Revoke { app: AppRef::Id(3), path: s("x") });
        // An app called by a number that doesn't fit is an error, not a name.
        assert!(err("grants 99999999999").contains("APP must be a number"));
        // A name that merely starts with digits is a name.
        assert_eq!(ok("stop 7zip"), Command::Stop(AppRef::Name(s("7zip"))));
        assert!(err("grants").contains("APP is missing"));
        assert!(err("revoke 3").contains("PATH is missing"));
        assert!(err("stop").contains("APP is missing"));
        assert!(err("stop 1 2").contains("too many"));
        assert!(err(&format!("stop {}", "a".repeat(65))).contains("APP is too long"));
    }

    #[test]
    fn commands_without_arguments_refuse_them() {
        for line in [
            "help x",
            "about x",
            "clear x",
            "pwd x",
            "volumes x",
            "df x",
            "whoami x",
            "settings x",
            "users x",
            "apps x",
            "shutdown x",
            "potato x",
        ] {
            let e = err(line);
            assert!(e.contains("too many arguments"), "{line}: {e}");
        }
        assert!(err("shutdown -f").contains("unknown option -f"));
        assert_eq!(err("pwd x"), "pwd: too many arguments (didn't expect \"x\"). Usage: pwd");
        // Options anywhere count as options.
        assert!(err("df -h").contains("unknown option -h"));
    }

    #[test]
    fn unknown_commands() {
        assert_eq!(
            err("frobnicate now"),
            "frobnicate: no such command. Type help for the commands."
        );
        assert_eq!(err("LS"), "LS: no such command. Type help for the commands.");
        assert_eq!(err("??"), "??: no such command. Type help for the commands.");
        assert_eq!(err("/bin/ls"), "/bin/ls: no such command. Type help for the commands.");
        // A huge word doesn't make a huge message.
        let long = err(&"x".repeat(4000));
        assert!(long.len() < 100, "{long}");
        assert!(long.contains("..."));
    }

    #[test]
    fn the_commands_1_3_added_to_m5s() {
        assert_eq!(ok("time"), Command::Date(None));
        assert_eq!(ok("uptime"), Command::Uptime);
        assert_eq!(ok("mem"), Command::Mem);
        assert_eq!(ok("fetch"), Command::Fetch);
        assert_eq!(ok("disk"), Command::Disk);
        assert_eq!(ok("fortune"), Command::Fortune);
        for no_args in ["uptime", "mem", "disk", "fortune", "net"] {
            assert!(err(&format!("{no_args} x")).contains("too many arguments"), "{no_args}");
            assert!(err(&format!("{no_args} -x")).contains("unknown option -x"), "{no_args}");
        }
    }

    #[test]
    fn the_network_commands() {
        assert_eq!(ok("net"), Command::Net);
        assert_eq!(
            ok("fetch example.com"),
            Command::FetchUrl { url: s("example.com"), file: None }
        );
        assert_eq!(
            ok(r#"fetch https://example.com/a "my page.html""#),
            Command::FetchUrl { url: s("https://example.com/a"), file: Some(s("my page.html")) }
        );
        assert!(err("fetch a b c").contains("too many arguments"));
        assert!(err(&format!("fetch {}", "a".repeat(MAX_URL + 1))).contains("URL is too long"));
        assert_eq!(ok("lookup localhost"), Command::Lookup(s("localhost")));
        assert!(err("lookup").contains("NAME is missing"));
        assert!(err(&format!("lookup {}", "a".repeat(254))).contains("NAME is too long"));
        assert_eq!(ok("ping 10.0.2.2"), Command::Ping { host: s("10.0.2.2"), count: 4 });
        assert_eq!(ok("ping ::1 1"), Command::Ping { host: s("::1"), count: 1 });
        assert_eq!(err("ping"), "ping: HOST is missing. Usage: ping HOST [COUNT]");
        assert_eq!(err("ping a 0"), "ping: COUNT must be from 1 to 100. Usage: ping HOST [COUNT]");
        assert!(err("ping a 101").contains("from 1 to 100"));
        assert!(err("ping a x").contains("COUNT must be a number"));
        assert!(err("ping a 1 b").contains("too many arguments"));
    }

    #[test]
    fn date_takes_a_zone_and_zones_a_search() {
        assert_eq!(ok("date"), Command::Date(None));
        assert_eq!(ok("time"), Command::Date(None));
        assert_eq!(ok("date Europe/London"), Command::Date(Some(s("Europe/London"))));
        assert_eq!(ok("date -05:00"), Command::Date(Some(s("-05:00"))));
        assert!(err("date a b").contains("too many arguments"));
        assert_eq!(ok("zones"), Command::Zones(s("")));
        assert_eq!(ok("zones mars"), Command::Zones(s("mars")));
        assert_eq!(ok("zones new york"), Command::Zones(s("new york")));
        assert_eq!(ok("worlds"), Command::Worlds(s("")));
        assert_eq!(ok("worlds jupiter"), Command::Worlds(s("jupiter")));
        assert!(err(&format!("zones {}", "a".repeat(200))).contains("TEXT is too long"));
    }

    #[test]
    fn tz_is_gone_whatever_follows_it() {
        for line in ["tz", "tz 2", "tz -5", "tz 1 2", "tz --"] {
            assert_eq!(ok(line), Command::Tz, "{line}");
        }
    }

    #[test]
    fn set_takes_clocks_as_a_list_and_only_unset_clears() {
        let set = |k: &str, v: &str| Command::Set { key: s(k), value: s(v) };
        assert_eq!(
            ok("set clocks Europe/London Mars/Jezero"),
            set("clocks", "Europe/London Mars/Jezero")
        );
        assert_eq!(ok("set timezone -05:00"), set("timezone", "-05:00"));
        assert_eq!(ok("set timezone Europe/London"), set("timezone", "Europe/London"));
        // Nothing after the key shows it; it never clears it.
        for key in ["clocks", "timezone", "wallpaper", "layout"] {
            assert_eq!(ok(&format!("set {key}")), Command::ShowSetting(s(key)), "{key}");
            assert_eq!(ok(&format!("unset {key}")), Command::Unset(s(key)), "{key}");
        }
        assert!(err("unset").contains("KEY is missing"));
        assert!(err("unset clocks timezone").contains("too many"));
        assert!(err("set timezone a b").contains("too many"));
        assert!(err("set -x y").contains("unknown option -x"));
    }

    #[test]
    fn calc_takes_the_rest_of_the_line() {
        assert_eq!(ok("calc (2+3)*4^2"), Command::Calc(s("(2+3)*4^2")));
        assert_eq!(ok("calc 2 +  3"), Command::Calc(s("2 + 3")));
        assert_eq!(ok("calc -3+5"), Command::Calc(s("-3+5")));
        assert_eq!(ok(r#"calc "1 + 2" * 3"#), Command::Calc(s("1 + 2 * 3")));
        assert_eq!(err("calc"), "calc: EXPR is missing. Usage: calc EXPR...");
    }

    #[test]
    fn edit_and_open_start_apps() {
        assert_eq!(ok("edit"), Command::Edit(None));
        assert_eq!(ok("edit notes.txt"), Command::Edit(Some(s("notes.txt"))));
        assert_eq!(ok(r#"edit "My Notes.txt""#), Command::Edit(Some(s("My Notes.txt"))));
        assert!(err("edit a b").contains("didn't expect \"b\""));
        assert!(err("edit -x").contains("unknown option -x"));
        assert_eq!(ok("open paint"), Command::Open(s("paint")));
        assert_eq!(err("open"), "open: APP is missing. Usage: open APP");
        assert!(err("open a b").contains("too many"));
        assert!(err(&format!("open {}", "x".repeat(65))).contains("too long"));
    }

    #[test]
    fn check_takes_a_volume_and_fix_in_either_order() {
        assert_eq!(ok("check"), Command::Check { volume: None, fix: false });
        assert_eq!(ok("check fix"), Command::Check { volume: None, fix: true });
        assert_eq!(ok("check 2"), Command::Check { volume: Some(2), fix: false });
        assert_eq!(ok("check 2 fix"), Command::Check { volume: Some(2), fix: true });
        assert_eq!(ok("check fix 2"), Command::Check { volume: Some(2), fix: true });
        assert_eq!(ok("check 0"), Command::Check { volume: Some(0), fix: false });
        assert!(err("check Home").contains("VOLUME must be a number, not \"Home\""));
        assert!(err("check 1 2").contains("didn't expect \"2\""));
        assert!(err("check fix fix").contains("didn't expect \"fix\""));
        assert!(err("check -x").contains("unknown option -x"));
        assert!(err("check 99999999999").contains("must be a number"));
    }

    #[test]
    fn the_other_names_1_3_had() {
        for (other, line, command) in [
            ("?", "?", Command::Help),
            ("ver", "ver", Command::About),
            ("neofetch", "neofetch", Command::Fetch),
            ("cls", "cls", Command::Clear),
            ("time", "time", Command::Date(None)),
            ("dir", "dir", Command::Ls { all: false, path: None }),
            ("dir", "dir /Home", Command::Ls { all: false, path: Some(s("/Home")) }),
            ("type", "type a.txt", Command::Cat(s("a.txt"))),
            ("md", "md new", Command::Mkdir(s("new"))),
            ("copy", "copy a b", Command::Cp { recursive: false, from: s("a"), to: s("b") }),
            ("move", "move a b", Command::Mv { from: s("a"), to: s("b") }),
            ("ren", "ren a b", Command::Mv { from: s("a"), to: s("b") }),
            ("del", "del a", Command::Rm { recursive: false, path: s("a") }),
            ("rmdir", "rmdir a", Command::Rm { recursive: false, path: s("a") }),
            ("fsck", "fsck", Command::Check { volume: None, fix: false }),
            ("fsck", "fsck fix", Command::Check { volume: None, fix: true }),
        ] {
            assert_eq!(ok(line), command, "{other}");
            assert_ne!(alias(other), other, "{other} is another name");
        }
        // A name that is nobody's other name stays as it is.
        assert_eq!(alias("ls"), "ls");
        assert_eq!(alias("dirs"), "dirs");
        // Errors are about the command, by its own name.
        assert_eq!(err("del"), "rm: PATH is missing. Usage: rm [-r] PATH");
        assert_eq!(err("ren a"), "mv: TO is missing. Usage: mv FROM TO");
        assert!(err("ver x").starts_with("about: too many arguments"));
        // The other names are no other command's: they don't need to be told apart from
        // anything else, and capitals still aren't commands.
        assert!(err("DIR").contains("no such command"));
    }

    #[test]
    fn every_command_has_a_name_and_a_usage_where_it_is_listed() {
        // The name a command reports is one `help` lists (potato is the one that isn't).
        for line in [
            "help",
            "about",
            "fetch",
            "clear",
            "date",
            "uptime",
            "mem",
            "echo x",
            "calc 1",
            "ls",
            "cd",
            "pwd",
            "cat a",
            "info a",
            "mkdir a",
            "write a",
            "append a",
            "cp a b",
            "mv a b",
            "rm a",
            "edit",
            "volumes",
            "df",
            "disk",
            "check",
            "format 1 x",
            "setup 1 x",
            "whoami",
            "settings",
            "set a b",
            "users",
            "adduser x",
            "run x",
            "open x",
            "apps",
            "grants x",
            "revoke x y",
            "stop x",
            "fortune",
            "shutdown",
            "poweroff",
            "reboot",
            "update",
        ] {
            let name = ok(line).name();
            assert!(
                help::COMMANDS.iter().any(|(u, _)| u.split(' ').next() == Some(name)),
                "{line}: {name} is not in help"
            );
            assert!(line.starts_with(name), "{line} is the command {name}");
        }
        assert_eq!(ok("potato").name(), "potato");
        assert_eq!(ok("tz").name(), "tz");
    }

    #[test]
    fn broken_lines() {
        assert_eq!(err(r#"echo "oops"#), "shell: a quote was opened but never closed");
        assert!(err(&"x ".repeat(2049)).contains("too long"));
        // The longest allowed line, as one word and as many.
        assert!(matches!(
            parse_line(&"x".repeat(4096)),
            Err(LineError::Parse(ParseError::UnknownCommand(_)))
        ));
        assert_eq!(ok(&format!("echo {}", "ab ".repeat(1363))).name(), "echo");
    }

    #[test]
    fn hostile_input_never_panics() {
        // A spread of odd lines: whatever they are, they give a command or an error.
        let pieces = [
            "",
            " ",
            "-",
            "--",
            "---",
            "-a",
            "-r",
            "\"",
            "\"\"",
            "\\",
            "\\\"",
            "..",
            "/",
            "//",
            "é",
            "ls",
            "cp",
            "rm",
            "run",
            "adduser",
            "format",
            "revoke",
            "99999999999999999999",
            "\u{0}",
        ];
        for a in pieces {
            for b in pieces {
                for c in pieces {
                    let _ = parse_line(&format!("{a} {b} {c}"));
                    let _ = parse_line(&format!("ls {a} {b} {c}"));
                    let _ = parse_line(&format!("run {a} {b} {c}"));
                    let _ = parse_line(&format!("adduser {a} {b} {c}"));
                    let _ = parse_line(&format!("revoke {a} {b} {c}"));
                }
            }
        }
    }

    #[test]
    fn every_command_name_matches_its_help_entry() {
        for line in [
            "help",
            "about",
            "clear",
            "echo",
            "ls",
            "cd",
            "pwd",
            "cat a",
            "info a",
            "mkdir a",
            "write a",
            "append a",
            "cp a b",
            "mv a b",
            "rm a",
            "volumes",
            "df",
            "format 1 a",
            "setup 1 a",
            "whoami",
            "settings",
            "set a b",
            "users",
            "adduser a",
            "run a",
            "apps",
            "grants 1",
            "revoke 1 a",
            "stop 1",
            "shutdown",
            "poweroff",
            "reboot",
            "potato",
        ] {
            let name = ok(line).name();
            assert_eq!(line.split(' ').next(), Some(name));
            // Everything but `potato` is in `help`.
            let listed = help::COMMANDS.iter().any(|(u, _)| u.split(' ').next() == Some(name));
            assert_eq!(listed, name != "potato", "{name}");
        }
        assert_eq!(vec![ok("help")].len(), 1);
    }
}
