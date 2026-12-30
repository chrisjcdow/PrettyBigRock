// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The shell itself, over any terminal (docs/design/0018-supervision-shell-and-m5-tests.md,
//! section 6; docs/design/0026-apps-m6-tests-and-stages.md, section 1).
//!
//! The rest of this library is plain computation, tested on the host. This module is the part
//! that needs the system: it reads a line from a [`Console`], runs the command through the
//! services the program was given, and prints what came back. It is built only for
//! PrettyBigRock, and the two programs that run it are only glue: `apps/shell` supplies the
//! console's terminal (`pbr.terminal`), `apps/terminal` a window.
//!
//! The shell is *trusted* (note 0017, section 4): its manifest asks for the session's whole
//! tree, and it is given the session's sandbox manager and users service, so it can launch apps,
//! show what they hold and take it back. It has no powers beyond its session's: whatever its
//! file tree holds is all it can reach. With `sysinfo` in its manifest it is also given
//! `pbr.sysinfo`, which answers `mem`, `fetch`, `disk` and `net` (and `about`'s version). With
//! `network` in its manifest it is given its grant of the network, `pbr.network`, for `ping`,
//! `lookup` and `fetch URL` (note 0038, sections 5 and 10).
//!
//! What it is started with (a *start-up role* is a number a launcher gives each capability it
//! hands to a new program, so the program can find it; note 0009):
//! - its file tree: the session's tree (`pbr_files::Files::from_start`);
//! - role 1000, `pbr.sandbox` (with this app's own badge: a number the service stamps on a
//!   capability to know who is calling, note 0008); role 1001, `pbr.users`; role 1005,
//!   `pbr.sysinfo`; role 1006, `pbr.network`.
//!
//! A service the program wasn't given is `None`, and a command that needs it says so. Calls to
//! the services have a time limit, so nothing waits for ever.

use crate::command::AppRef;
use crate::console::{Console, Gone};
use crate::format::{self, MAX_WRITE};
use crate::network as net;
use crate::{
    Command, Failure, FileShell, Fs, Item, Reason, SandboxOp, Space, Stat, UsersOp, apps, clock,
    facts, file_reason, help, network_error, network_reason, parse_line, sandbox_reason,
    socket_error, sysinfo_reason, update_reason, users_reason,
};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::IpAddr;
use granite::endpoint::Endpoint;
use granite::interface::CallError;
use granite::time;
use pbr_files::{Error as FilesError, FileError, Files, READ, READ_WRITE};
use pbr_interfaces::pbr_file as file;
use pbr_interfaces::pbr_network::{self as network, NetworkError};
use pbr_interfaces::pbr_sandbox as sandbox;
use pbr_interfaces::pbr_sysinfo as sysinfo;
use pbr_interfaces::pbr_update as update;
use pbr_interfaces::pbr_users::{self as users, User, UserKind};
use pbr_tls::stream::{StreamError, TlsStream};

/// The start-up roles of the session's `pbr.sandbox`, `pbr.users` and `pbr.sysinfo`
/// capabilities (the sandbox manager gives trusted apps the first two, and the third to apps
/// whose manifest asks for `sysinfo`; `services/sandbox` uses the same numbers).
const ROLE_SANDBOX: u32 = 1000;
const ROLE_USERS: u32 = 1001;
const ROLE_SYSINFO: u32 = 1005;
/// What a call through the grant answers when there is no grant to call through and asking
/// for one again failed: as if the network service had gone (which it may have), which
/// `network_reason` puts in words.
const NO_GRANT: granite::interface::CallError<NetworkError> =
    granite::interface::CallError::Call(granite::Error::PeerGone);

/// How long a call to the users service or the sandbox manager may take before the shell gives
/// up on it. (Checking a volume is one of them.)
const SERVICE_TIMEOUT_MS: u64 = 60_000;
/// Installing an update writes a whole system and reads it back: half an hour, for a very slow
/// stick, in milliseconds.
const UPDATE_TIMEOUT_MS: u64 = 1_800_000;
/// And for `pbr.sysinfo`, which only reports what the system already knows.
const SYSINFO_TIMEOUT_MS: u64 = 5_000;
/// The stack the thread running a [`Shell`] needs. `fetch https://...` goes deepest: TLS's handshake
/// and its certificates took between 64 and 96 KiB in a debug build when measured (30 December
/// 2026), which a thread's usual 128 KiB leaves too little beside.
pub const STACK: u64 = 512 * 1024;

/// The longest a call to `pbr.network` may take: a lookup asks DNS servers in turn.
const NETWORK_TIMEOUT_MS: u64 = 30_000;
/// How long `ping` waits for each answer, and how long it leaves between requests.
const PING_WAIT_MS: u32 = 1_000;
/// How long `fetch` may take to connect, and may wait for the next part of the page.
const FETCH_CONNECT_MS: u32 = 10_000;
const FETCH_IDLE_MS: u64 = 30_000;

// ---- The file tree, as the library's `Fs` ----

/// The shell's file tree, for the library to work on. (A wrapper of our own, because Rust only
/// lets a crate implement a trait for a type if the crate owns one of the two, and this crate
/// owns neither `Fs` nor `Files`.)
struct Disk(Files);

/// A `pbr_files` error in the library's words.
fn files_reason(e: FilesError) -> Reason {
    match e {
        FilesError::NotFound => Reason::NotFound,
        FilesError::BadPath => Reason::BadPath,
        FilesError::Above => Reason::Virtual,
        FilesError::File(e) => Reason::from(e),
        FilesError::Call(e) => Reason::from(e),
        FilesError::Malformed => Reason::Garbled,
    }
}

impl Disk {
    /// Opens the file at `path` for writing, making it if it isn't there.
    fn open_or_create(&self, path: &str) -> pbr_files::Result<pbr_files::File> {
        match self.0.create(path, false, READ_WRITE) {
            Err(FilesError::File(FileError::AlreadyExists)) => self.0.open(path, READ_WRITE),
            other => other,
        }
    }
}

impl Fs for Disk {
    fn stat(&self, path: &str) -> Result<Stat, Reason> {
        self.0.info(path).map(|info| Stat::from(&info)).map_err(files_reason)
    }

    fn list(&self, path: &str) -> Result<Vec<Item>, Reason> {
        let listing = self.0.list(path).map_err(files_reason)?;
        Ok(listing
            .into_iter()
            .map(|l| Item { name: l.name, folder: l.folder, size: l.size })
            .collect())
    }

    fn read_at(&self, path: &str, offset: u64, max: u32) -> Result<Vec<u8>, Reason> {
        let read = || self.0.open(path, READ)?.read_at(offset, max);
        read().map_err(files_reason)
    }

    fn replace(&self, path: &str, data: &[u8]) -> Result<(), Reason> {
        // `write` says it replaces the file, whatever it holds now: `overwrite` does, in one
        // step and durably, and a program showing the file is told (note 0035).
        let save = || self.open_or_create(path)?.overwrite(data).map(|_| ());
        save().map_err(files_reason)
    }

    fn append(&self, path: &str, data: &[u8]) -> Result<(), Reason> {
        let append = || {
            let file = self.open_or_create(path)?;
            file.write_at(file.info()?.size, data)?;
            file.sync()
        };
        append().map_err(files_reason)
    }

    fn mkdir(&self, path: &str) -> Result<(), Reason> {
        // The new folder's own capability isn't needed; it is closed when dropped.
        self.0.create(path, true, READ).map(drop).map_err(files_reason)
    }

    fn remove(&self, path: &str) -> Result<(), Reason> {
        self.0.remove(path).map_err(files_reason)
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), Reason> {
        self.0.rename(from, to).map_err(files_reason)
    }

    fn space(&self, path: &str) -> Result<Space, Reason> {
        // `pbr_files` doesn't wrap `space`, so ask the volume directly through a fresh,
        // derived capability for the folder.
        let folder = self.0.open(path, READ).map_err(files_reason)?;
        let mut client = file::Client::new(Endpoint(folder.into_handle()));
        client.set_timeout_ms(SERVICE_TIMEOUT_MS);
        client.space().map(|s| Space::from(&s)).map_err(|e| file_reason(&e))
    }
}

/// Why a connection failed, in plain English.
fn connection_reason(e: pbr_socket::Error) -> Reason {
    match e {
        pbr_socket::Error::Network(e) => network_error(e),
        pbr_socket::Error::Socket(e) => socket_error(e),
        pbr_socket::Error::Call(e) => Reason::from(e),
        pbr_socket::Error::Broken => {
            Reason::text("the network service broke the connection's rings")
        }
        pbr_socket::Error::TimedOut => Reason::text("nothing arrived in time"),
        pbr_socket::Error::BadSize => Reason::text("the connection's rings are the wrong size"),
    }
}

/// Why a TLS connection failed, in words (note 0039: the clock not being set is said as such).
fn tls_reason(e: StreamError) -> Reason {
    use pbr_tls::client::Error as Tls;
    use pbr_x509::path::Error as Path;
    let certificate =
        |why: &str| Reason::Text(format!("the site's certificate isn't trusted: {why}"));
    match e {
        StreamError::Socket(e) => connection_reason(e),
        StreamError::Truncated => Reason::text(
            "the connection was cut before the site said it was done, so what came may not be \
             the whole page",
        ),
        StreamError::Tls(Tls::ClockNotSet) => Reason::text(
            "this computer's clock isn't set yet, so the site's certificate can't be checked \
             (it is set from the network a few seconds after starting)",
        ),
        StreamError::Tls(Tls::Certificate(p)) => certificate(match p {
            Path::Expired => "it has expired",
            Path::NotYetValid => "it isn't valid yet",
            Path::UnknownIssuer => "it wasn't issued by an authority this computer trusts",
            Path::NameMismatch => "it is for another name",
            Path::BadSignature => "a signature on it is wrong",
            Path::NotForServers => "it isn't for websites",
            Path::Distrusted => "its authority is no longer trusted for certificates this new",
            Path::NameConstraints => "its name is outside what its authority may vouch for",
            Path::NotCa | Path::PathTooLong | Path::BadEndEntity => {
                "an authority in its chain isn't allowed to issue it"
            }
            Path::BadChain | Path::TooMuchWork => "its chain of authorities is too long or tangled",
            Path::Certificate(_) => "it couldn't be read",
            Path::ClockNotSet => "this computer's clock isn't set",
        }),
        StreamError::Tls(Tls::Version) => Reason::text("the site doesn't speak TLS 1.3"),
        StreamError::Tls(Tls::Protocol(a)) => {
            Reason::Text(format!("the site broke the TLS protocol (we sent alert {a})"))
        }
        StreamError::Tls(Tls::PeerAlert(40)) => {
            Reason::text("the site refused the connection: it has nothing in common with us")
        }
        StreamError::Tls(Tls::PeerAlert(70)) => {
            Reason::text("the site refused the connection: it doesn't speak TLS 1.3")
        }
        StreamError::Tls(Tls::PeerAlert(a)) => {
            Reason::Text(format!("the site refused the connection (TLS alert {a})"))
        }
        StreamError::Tls(Tls::Closed) => Reason::text("the site closed the connection"),
    }
}

/// Why a response couldn't be read, in words.
fn http_reason(e: pbr_http::Error) -> Reason {
    Reason::text(match e {
        pbr_http::Error::HeadTooLarge => "the response's head is too long",
        pbr_http::Error::BadHead => "that isn't an HTTP response",
        pbr_http::Error::BadFraming => "the response's length can't be told (its framing is wrong)",
        pbr_http::Error::Truncated => "the connection ended before the page did",
    })
}

/// What `fetch` reads a page over: plain TCP, or TLS over it.
enum Fetching {
    Plain(pbr_socket::Connection),
    Tls(alloc::boxed::Box<TlsStream>),
}

impl Fetching {
    fn write_all(&mut self, data: &[u8], deadline: u64) -> Result<(), Reason> {
        match self {
            Fetching::Plain(c) => c.write_all(data, deadline).map_err(connection_reason),
            Fetching::Tls(t) => t.write_all(data, deadline).map_err(tls_reason),
        }
    }

    /// Says we are done, where there is a way to (TLS's close_notify).
    fn close(&mut self) {
        if let Fetching::Tls(t) = self {
            t.close();
        }
    }

    fn read(&mut self, out: &mut [u8], deadline: u64) -> Result<usize, Reason> {
        match self {
            Fetching::Plain(c) => c.read(out, deadline).map_err(connection_reason),
            Fetching::Tls(t) => t.read(out, deadline).map_err(tls_reason),
        }
    }
}

/// Where an answer redirects to (RFC 9110, 15.4), if it does.
fn redirects_to(head: &pbr_http::Head) -> Option<&str> {
    let moved = matches!(head.status, 301 | 302 | 303 | 307 | 308);
    head.header("location").filter(|_| moved)
}

/// Whether an answer is the page asked for (RFC 9110, 15.3), not a redirect or an error's page:
/// 200, or 203 (the page, changed by something on the way that says so). The other successes
/// aren't a whole page: 206 is a part, and 204 is nothing, which mustn't replace a file.
fn is_page(head: &pbr_http::Head) -> bool {
    matches!(head.status, 200 | 203)
}

/// A page being saved as it arrives (`fetch URL FILE`), through a draft of the file, so this
/// program's memory stays fixed and the file changes in one step at the end. If the fetch fails first, the file
/// is left as it was; one that wasn't there isn't there afterwards either (`Drop`, which Rust
/// runs whichever way this ends, sees to that).
struct Saving<'f> {
    files: &'f Files,
    /// Absolute.
    path: String,
    draft: Option<pbr_files::Draft>,
    /// The file was made for this, and nothing has been published in it yet.
    made: bool,
}

impl<'f> Saving<'f> {
    /// Nothing is opened or made until the page starts to arrive.
    fn new(files: &'f Files, path: String) -> Saving<'f> {
        Saving { files, path, draft: None, made: false }
    }

    /// The draft, begun the first time.
    fn draft(&mut self) -> Result<&mut pbr_files::Draft, Reason> {
        if self.draft.is_none() {
            let file = match self.files.create(&self.path, false, READ_WRITE) {
                Ok(f) => {
                    self.made = true;
                    f
                }
                Err(FilesError::File(FileError::AlreadyExists)) => {
                    self.files.open(&self.path, READ_WRITE).map_err(files_reason)?
                }
                Err(e) => return Err(files_reason(e)),
            };
            self.draft = Some(file.rewrite().map_err(files_reason)?);
        }
        self.draft.as_mut().ok_or(Reason::text("the file couldn't be written"))
    }

    fn write(&mut self, data: &[u8]) -> Result<(), Reason> {
        self.draft()?.append(data).map_err(files_reason)
    }

    /// The page is all here (perhaps an empty one): it becomes the file's contents.
    fn finish(&mut self) -> Result<(), Reason> {
        self.draft()?;
        if let Some(d) = self.draft.take() {
            d.publish().map_err(files_reason)?;
        }
        self.made = false;
        Ok(())
    }
}

impl Drop for Saving<'_> {
    fn drop(&mut self) {
        self.draft = None;
        // (Only if it is still empty: another program may have written there meanwhile.)
        if self.made && self.files.info(&self.path).is_ok_and(|i| i.size == 0) {
            let _ = self.files.remove(&self.path);
        }
    }
}

/// Opens `path` to give to an app: with read and write if the shell has both, with read if
/// that is all it has. Choosing a file is granting it (note 0017, section 6), and a grant can
/// never be more than the shell holds.
fn open_to_grant(files: &Files, path: &str) -> Result<pbr_files::File, Reason> {
    match files.open(path, READ_WRITE) {
        Err(FilesError::File(FileError::NoRight | FileError::ReadOnly)) => {
            files.open(path, READ).map_err(files_reason)
        }
        other => other.map_err(files_reason),
    }
}

// ---- The shell ----

/// The shell: a terminal to talk to, the file tree, and the services (`None` for one the
/// program wasn't given).
pub struct Shell<C: Console> {
    console: C,
    files: FileShell<Disk>,
    /// This session's user name, for the prompt.
    user: String,
    /// `None` if this shell wasn't given the capability (it always is, when started by a
    /// session's sandbox manager); commands that need it say so.
    users: Option<users::Client>,
    sandbox: Option<sandbox::Client>,
    sysinfo: Option<sysinfo::Client>,
    /// This app's grant of the network, asked for again by itself if the network service
    /// restarts (`pbr_socket::Network`).
    network: pbr_socket::Network,
}

impl<C: Console> Shell<C> {
    /// A shell over `console`, with `files` (the program's tree, `Files::from_start`) and the
    /// services in `start`'s roles. Asks the users service who this is, for the prompt.
    pub fn from_start(start: &mut granite::Start, files: Files, console: C) -> Shell<C> {
        let entries = files.entries();
        let mut users = start.take(ROLE_USERS).map(|h| users::Client::new(Endpoint(h)));
        let mut sandbox = start.take(ROLE_SANDBOX).map(|h| sandbox::Client::new(Endpoint(h)));
        let mut sysinfo = start.take(ROLE_SYSINFO).map(|h| sysinfo::Client::new(Endpoint(h)));
        let network = pbr_socket::Network::from_start(start, NETWORK_TIMEOUT_MS);
        // Nothing the shell asks of these may wait for ever.
        if let Some(c) = &mut users {
            c.set_timeout_ms(SERVICE_TIMEOUT_MS);
        }
        if let Some(c) = &mut sandbox {
            c.set_timeout_ms(SERVICE_TIMEOUT_MS);
        }
        if let Some(c) = &mut sysinfo {
            c.set_timeout_ms(SYSINFO_TIMEOUT_MS);
        }
        let user = match users.as_ref().map(users::Client::whoami) {
            Some(Ok(u)) => u.name,
            Some(Err(e)) => {
                granite::warn!("shell: can't ask who this is: {e}");
                String::from("unknown")
            }
            None => {
                granite::warn!("shell: it was not given the users service.");
                String::from("unknown")
            }
        };
        Shell {
            console,
            files: FileShell::new(Disk(files), &entries),
            user,
            users,
            sandbox,
            sysinfo,
            network,
        }
    }

    /// The system's name and version (`PrettyBigRock`, `2.0.0-alpha.1`), if the shell was given
    /// `pbr.sysinfo` and it answers; and whether it is a development build.
    pub fn version(&self) -> Option<(String, String, bool)> {
        let v = self.sysinfo.as_ref()?.version().ok()?;
        Some((v.name, v.version, v.development))
    }

    /// Reads and runs lines until the terminal is gone.
    pub fn run(&mut self) -> Result<(), Gone> {
        loop {
            let prompt = format::prompt(&self.user, self.files.cwd());
            let line = self.console.read_line(&prompt)?;
            match parse_line(&line) {
                Ok(None) => {}
                Ok(Some(command)) => self.execute(command)?,
                Err(e) => self.say(&format!("{e}\n"))?,
            }
        }
    }

    /// Shows `text` (which should end each line with `\n`), in pieces the terminal accepts.
    pub fn say(&self, text: &str) -> Result<(), Gone> {
        for piece in format::pieces(text, MAX_WRITE) {
            self.console.write(piece)?;
        }
        Ok(())
    }

    /// Shows the outcome of a command that has a path to blame: its text, or
    /// `<command>: <path>: <reason>`.
    fn show(&self, command: &str, outcome: Result<String, Failure>) -> Result<(), Gone> {
        match outcome {
            Ok(text) => self.say(&text),
            Err(failure) => self.say(&format!("{command}: {failure}\n")),
        }
    }

    /// Shows the outcome of a command with no path to blame: its text, or `<command>: <reason>`.
    fn show_plain(&self, command: &str, outcome: Result<String, Reason>) -> Result<(), Gone> {
        match outcome {
            Ok(text) => self.say(&text),
            Err(reason) => self.say(&format!("{command}: {reason}\n")),
        }
    }

    fn users_service(&self) -> Result<&users::Client, Reason> {
        self.users
            .as_ref()
            .ok_or_else(|| Reason::text("this shell was not given the users service"))
    }

    fn sandbox_service(&self) -> Result<&sandbox::Client, Reason> {
        self.sandbox
            .as_ref()
            .ok_or_else(|| Reason::text("this shell was not given the sandbox manager"))
    }

    fn sysinfo_service(&self) -> Result<&sysinfo::Client, Reason> {
        self.sysinfo
            .as_ref()
            .ok_or_else(|| Reason::text("this shell was not given the system information service"))
    }

    /// This app's grant, if it has one (`pbr_socket::Network` asks for it again by itself
    /// after the network service restarted).
    fn network_grant(&self) -> Result<&pbr_socket::Network, Reason> {
        if self.network.granted() {
            Ok(&self.network)
        } else {
            Err(Reason::text("this app was not given the network"))
        }
    }

    fn execute(&mut self, command: Command) -> Result<(), Gone> {
        let name = command.name();
        match command {
            Command::Help => self.say(&help::help()),
            Command::About => {
                let version = self.version();
                let version = version.as_ref().map(|(n, v, d)| (n.as_str(), v.as_str(), *d));
                self.say(&help::about_with(version))
            }
            Command::Clear => self.console.clear(),
            Command::Echo(text) => self.say(&format!("{text}\n")),
            Command::Potato => self.say(&help::potato()),
            Command::Fortune => self.say(&help::fortune(time::now())),
            Command::Date(zone) => self.show_plain(name, self.date(zone.as_deref())),
            Command::Zones(text) => self.say(&clock::zones_text(&text)),
            Command::Worlds(text) => self.say(&clock::worlds_text(&text)),
            Command::Tz => self.say(clock::TZ_GONE),
            Command::Uptime => self.say(&clock::uptime_line(time::now() / 1_000_000_000)),
            Command::Mem => self.show_plain(name, self.mem()),
            Command::Fetch => self.say(&self.fetch()),
            Command::FetchUrl { url, file: None } => {
                let outcome = self.fetch_url(&url, None);
                self.show_plain(name, outcome)
            }
            Command::FetchUrl { url, file: Some(file) } => match self.files.to_write(&file) {
                Ok(path) => {
                    let mut saving = Saving::new(&self.files.fs().0, path);
                    let outcome = self.fetch_url(&url, Some(&mut saving));
                    self.show_plain(name, outcome)
                }
                Err(e) => self.show(name, Err(e)),
            },
            Command::Net => self.show_plain(name, self.net()),
            Command::Ping { host, count } => self.ping(&host, count),
            Command::Lookup(host) => self.show_plain(name, self.lookup(&host)),
            Command::Calc(expr) => self.show_plain(name, facts::calc(&expr).map_err(Reason::text)),
            Command::Disk => self.show_plain(name, self.disks()),
            Command::Check { volume, fix } => self.check(volume, fix),
            Command::Edit(file) => {
                // Notepad is given the file, and told its path as its argument: that is how an
                // app launched with a file knows which it is (note 0025, section 3).
                let outcome = match file.as_deref() {
                    Some(typed) => self
                        .files
                        .absolute(typed)
                        .and_then(|p| apps::sandbox_path(p).map_err(|r| Failure::new(typed, r)))
                        .and_then(|path| self.run_app("notepad", file.as_slice(), &path)),
                    None => self.run_app("notepad", &[], ""),
                };
                self.show(name, outcome)
            }
            Command::Open(app) => {
                let outcome = self.run_app(&app, &[], "");
                self.show(name, outcome)
            }
            Command::Pwd => self.say(&format!("{}\n", self.files.cwd())),
            Command::Ls { all, path } => self.show(name, self.files.ls(all, path.as_deref())),
            Command::Cd(path) => {
                let outcome = self.files.cd(path.as_deref()).map(|()| String::new());
                self.show(name, outcome)
            }
            Command::Cat(path) => self.show(name, self.files.cat(&path)),
            Command::Info(path) => self.show(name, self.files.info(&path)),
            Command::Mkdir(path) => self.show(name, quiet(self.files.mkdir(&path))),
            Command::Write { file, text } => self.show(name, quiet(self.files.write(&file, &text))),
            Command::Append { file, text } => {
                self.show(name, quiet(self.files.append(&file, &text)))
            }
            Command::Cp { recursive, from, to } => {
                self.show(name, quiet(self.files.cp(recursive, &from, &to)))
            }
            Command::Mv { from, to } => self.show(name, quiet(self.files.mv(&from, &to))),
            Command::Rm { recursive, path } => {
                self.show(name, quiet(self.files.rm(recursive, &path)))
            }
            Command::Df => {
                let (text, failures) = self.files.df();
                self.say(&text)?;
                for failure in failures {
                    self.say(&format!("{name}: {failure}\n"))?;
                }
                Ok(())
            }
            Command::Volumes => self.show_plain(name, self.volumes()),
            Command::Format { volume, label } => {
                self.show_plain(name, self.format_volume(volume, &label))
            }
            Command::Setup { volume, name: user } => {
                self.show_plain(name, self.setup_volume(volume, &user))
            }
            Command::Whoami => self.say(&format!("{}\n", self.user)),
            Command::Users => self.show_plain(name, self.list_users()),
            Command::Settings => self.show_plain(name, self.settings()),
            Command::Set { key, value } => self.show_plain(name, self.set(&key, &value)),
            Command::ShowSetting(key) => self.show_plain(name, self.show_setting(&key)),
            // The users service takes an empty value to mean "back to the default", and
            // refuses it for the settings that have none to go back to.
            Command::Unset(key) => self.show_plain(name, self.unset(&key)),
            Command::AddUser { name: user, kind, display } => {
                self.show_plain(name, self.add_user(user, kind, display))
            }
            Command::Run { app, files, args } => {
                let outcome = self.run_app(&app, &files, &args);
                self.show(name, outcome)
            }
            Command::Apps => self.show_plain(name, self.list_apps()),
            Command::Grants(app) => {
                let outcome = self.grants(&app).map_err(|r| Failure::new(app.to_string(), r));
                self.show(name, outcome)
            }
            Command::Revoke { app, path } => {
                let outcome = self.revoke(&app, &path);
                self.show(name, outcome)
            }
            Command::Stop(app) => {
                let outcome = self.stop(&app).map_err(|r| Failure::new(app.to_string(), r));
                self.show(name, outcome)
            }
            Command::Shutdown => self.shutdown(),
            Command::PowerOff => self.power(false),
            Command::Reboot => self.power(true),
            Command::Update(None) => self.show_plain(name, self.update_status()),
            Command::Update(Some(file)) => {
                let outcome = self.update(&file)?;
                self.show(name, outcome)
            }
        }
    }

    // ---- Time, memory, disks (pbr.sysinfo, and the time zone from pbr.users) ----

    /// The `timezone` setting as written (a place or an offset), if the settings can be had
    /// and it is set.
    fn timezone(&self) -> Option<String> {
        let list = self.users_service().ok()?.settings().ok()?;
        list.into_iter().find(|s| s.key == pbr_manifest::settings::TIMEZONE).map(|s| s.value)
    }

    /// `date [ZONE]`: the wall clock in ZONE, or in the user's time zone. If the settings
    /// can't be had, the time is shown as UTC, and says so (`UTC`).
    fn date(&self, zone: Option<&str>) -> Result<String, Reason> {
        let now = time::wall_now()
            .ok_or_else(|| Reason::text("this computer didn't say what time it is"))?;
        let seconds = i64::try_from(now / 1_000_000_000).unwrap_or(i64::MAX);
        clock::date_text(zone, self.timezone().as_deref(), seconds).map_err(Reason::text)
    }

    /// `mem`.
    fn mem(&self) -> Result<String, Reason> {
        let m = self.sysinfo_service()?.memory().map_err(|e| sysinfo_reason(&e))?;
        Ok(facts::mem(m.total, m.available))
    }

    /// `disk`.
    fn disks(&self) -> Result<String, Reason> {
        let list = self.sysinfo_service()?.volumes().map_err(|e| sysinfo_reason(&e))?;
        Ok(facts::disk(&list))
    }

    /// `fetch`: asks for everything it shows; what can't be had is `unknown` in the picture.
    fn fetch(&self) -> String {
        let service = self.sysinfo.as_ref();
        let version = self.version();
        let memory = service.and_then(|s| s.memory().ok()).map(|m| (m.total, m.available));
        let screens = service.and_then(|s| s.screens().ok());
        let volumes = service.and_then(|s| s.volumes().ok());
        facts::fetch(&facts::Summary {
            version: version.as_ref().map(|(n, v, _)| (n.as_str(), v.as_str())),
            arch: if cfg!(target_arch = "x86_64") { "x86-64" } else { "ARM64" },
            screens: screens.as_deref(),
            memory,
            uptime: time::now() / 1_000_000_000,
            disk: volumes.as_deref().and_then(facts::system_volume),
        })
    }

    // ---- The network (pbr.sysinfo's `network`, and this app's grant, pbr.network) ----

    /// `net`.
    fn net(&self) -> Result<String, Reason> {
        let n = self.sysinfo_service()?.network().map_err(|e| sysinfo_reason(&e))?;
        Ok(net::net(&n.cards, &n.addresses, &n.routes, &n.dns))
    }

    /// `lookup NAME`.
    fn lookup(&self, name: &str) -> Result<String, Reason> {
        let found = self
            .network_grant()?
            .call(|c| c.resolve(name), NO_GRANT)
            .map_err(|e| network_reason(&e))?;
        let found: Vec<IpAddr> = found.iter().map(|a| net::ip(a.v6, a.bytes)).collect();
        Ok(net::lookup(name, &found))
    }

    /// The address `host` means: itself, if it is one; otherwise the first its name has.
    fn address_of(&self, host: &str) -> Result<IpAddr, Reason> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(ip);
        }
        let found = self
            .network_grant()?
            .call(|c| c.resolve(host), NO_GRANT)
            .map_err(|e| network_reason(&e))?;
        found
            .first()
            .map(|a| net::ip(a.v6, a.bytes))
            .ok_or(Reason::text("that name has no addresses"))
    }

    /// `ping HOST [COUNT]`: a line for each answer as it comes, a request a second, then how
    /// it went. It stops early if the network refuses outright (rather than not answering).
    fn ping(&self, host: &str, count: u32) -> Result<(), Gone> {
        let to = match self.address_of(host) {
            Ok(a) => a,
            Err(reason) => return self.say(&format!("ping: {host}: {reason}\n")),
        };
        if to.to_string() != host {
            self.say(&format!("{host} is {to}.\n"))?;
        }
        let Ok(grant) = self.network_grant() else { return Ok(()) };
        let (v6, bytes) = net::bytes(to);
        let address = network::Address { v6, bytes, scope: 0 };
        let mut times = Vec::new();
        let mut sent = 0;
        for i in 0..count {
            let started = time::now();
            sent += 1;
            match grant.call(|c| c.ping(&address, PING_WAIT_MS), NO_GRANT) {
                Ok(ns) => {
                    times.push(ns);
                    self.say(&net::ping_line(to, Ok(ns)))?;
                }
                Err(granite::interface::CallError::Service(
                    e @ (NetworkError::TimedOut | NetworkError::Unreachable),
                )) => {
                    let why = network_error(e).to_string();
                    self.say(&net::ping_line(to, Err(&why)))?;
                }
                Err(e) => {
                    self.say(&format!("ping: {host}: {}\n", network_reason(&e)))?;
                    break;
                }
            }
            // A request a second, counting from when the last was sent.
            if i + 1 < count {
                let next = started + u64::from(PING_WAIT_MS) * 1_000_000;
                if let Some(wait) = next.checked_sub(time::now()) {
                    time::sleep_ms(wait / 1_000_000);
                }
            }
        }
        self.say(&net::ping_summary(sent, &times))
    }

    /// `fetch URL [FILE]` (note 0039, section 5): the page over HTTP or HTTPS, following
    /// redirects, shown or saved by `saving`.
    fn fetch_url(&self, typed: &str, mut saving: Option<&mut Saving>) -> Result<String, Reason> {
        let mut url = net::url(typed).map_err(Reason::text)?;
        let mut redirects = 0;
        loop {
            let (head, body, total, ns) = self.fetch_once(&url, saving.as_deref_mut())?;
            // A redirect (RFC 9110, 15.4) is followed, up to ten times, never from https to
            // plain http (note 0039, section 5).
            if let Some(location) = redirects_to(&head) {
                let Some(next) = pbr_http::redirect(&url, location) else {
                    return Err(Reason::Text(format!(
                        "the site redirects to {location}, which isn't followed (from https to \
                         plain http, to an unusual port, or not a URL)"
                    )));
                };
                redirects += 1;
                if redirects > pbr_http::MAX_REDIRECTS {
                    return Err(Reason::text("the site redirected more than 10 times"));
                }
                let _ = self.say(&format!("Redirected to {}.\n", next.text()));
                url = next;
                continue;
            }
            let Some(saving) = saving else {
                return Ok(net::fetched(&head, &body, total, ns));
            };
            if !is_page(&head) {
                return Err(Reason::Text(format!(
                    "the site answered {} {}; nothing was saved",
                    head.status, head.reason
                )));
            }
            saving.finish()?;
            return Ok(net::saved(&saving.path, total, ns));
        }
    }

    /// One request for `url` and its response: the head, the start of the body (as much as
    /// `fetched` may show), the body's whole length, and how long it took. If the answer is the
    /// page asked for, all of its body goes to `saving` too, as it arrives.
    fn fetch_once(
        &self,
        url: &pbr_http::Url,
        mut saving: Option<&mut Saving>,
    ) -> Result<(pbr_http::Head, Vec<u8>, u64, u64), Reason> {
        let mut connection = if url.secure {
            // The TCP connection, the handshake and the certificate's check, all at once.
            let t =
                TlsStream::connect(self.network_grant()?, &url.host, url.port, FETCH_CONNECT_MS)
                    .map_err(tls_reason)?;
            let _ = self.say(&format!(
                "Connected to {} port {}, with TLS 1.3 ({}).\n",
                url.host,
                url.port,
                t.suite().map_or("?", pbr_tls::suite::Suite::name)
            ));
            Fetching::Tls(alloc::boxed::Box::new(t))
        } else {
            let (c, remote) = self
                .network_grant()?
                .connect(&url.host, url.port, FETCH_CONNECT_MS)
                .map_err(connection_reason)?;
            let _ = self.say(&format!(
                "Connected to {} port {}.\n",
                net::ip(remote.v6, remote.bytes),
                url.port
            ));
            Fetching::Plain(c)
        };
        let started = time::now();
        let deadline = || time::after_ms(FETCH_IDLE_MS);
        // The head has to come whole within one such wait: a byte at a time, each just in time,
        // it could take weeks (note 0039, section 5).
        let head_by = deadline();
        connection.write_all(pbr_http::request(url, false).as_bytes(), deadline())?;
        // The response is read as it arrives (lib/http knows where its body ends); of the
        // body, only what `fetched` may show is kept, and the rest is counted.
        let mut response = pbr_http::Response::new(false);
        let mut body = Vec::new();
        // The body's bytes in what has just arrived, for the file: written once the parser is
        // done with them, since writing can fail and the parser's callback can't say so.
        let mut arrived = Vec::new();
        let mut buf = alloc::vec![0u8; 16 * 1024];
        while !response.done() {
            let by = if response.head().is_none() { head_by } else { deadline() };
            let n = connection.read(&mut buf, by)?;
            if n == 0 {
                response.end().map_err(http_reason)?;
                break;
            }
            response
                .receive(&buf[..n], &mut |piece| {
                    let room = (net::SHOW_BODY + 1).saturating_sub(body.len());
                    body.extend_from_slice(&piece[..piece.len().min(room)]);
                    if saving.is_some() {
                        arrived.extend_from_slice(piece);
                    }
                })
                .map_err(http_reason)?;
            if let Some(s) = &mut saving
                && response.head().is_some_and(is_page)
            {
                s.write(&arrived)?;
            }
            arrived.clear();
            // The words that come with a redirect, or with an error when a page was to be saved,
            // aren't shown, so they aren't waited for, nor does it matter if they are cut short.
            let unwanted = |h| redirects_to(h).is_some() || saving.is_some() && !is_page(h);
            if response.head().is_some_and(unwanted) {
                break;
            }
        }
        connection.close();
        let head = response.head().cloned().ok_or(Reason::text("the server sent nothing"))?;
        Ok((head, body, response.body_len, time::now() - started))
    }

    /// `check [VOLUME] [fix]`: says what it is about to do first, because checking the system
    /// volume restarts the session, which ends this shell before it could say anything after.
    fn check(&self, volume: Option<u32>, fix: bool) -> Result<(), Gone> {
        self.say(&facts::check_intro(volume, fix))?;
        let done = self.users_service().and_then(|u| {
            u.check(volume.unwrap_or(0), fix).map_err(|e| users_reason(UsersOp::Check, &e))
        });
        match done {
            Ok(r) => self.say(&facts::check_result(volume, fix, &r.report, r.problems)),
            Err(reason) => self.say(&format!("check: {reason}\n")),
        }
    }

    // ---- Disks and users (pbr.users) ----

    fn volumes(&self) -> Result<String, Reason> {
        let list =
            self.users_service()?.volumes().map_err(|e| users_reason(UsersOp::Volumes, &e))?;
        Ok(format::volumes(&list))
    }

    fn format_volume(&self, volume: u32, label: &str) -> Result<String, Reason> {
        self.users_service()?
            .format(volume, label)
            .map_err(|e| users_reason(UsersOp::Format, &e))?;
        Ok(format!(
            "Volume {volume} now has RockFS on it, labelled \"{label}\". \
             Everything that was on it is gone.\n"
        ))
    }

    fn setup_volume(&self, volume: u32, user: &str) -> Result<String, Reason> {
        self.users_service()?.setup(volume, user).map_err(|e| users_reason(UsersOp::Setup, &e))?;
        Ok(format!(
            "Volume {volume} is set up as the system volume, with {user} as its first \
             administrator. It takes effect at the next start.\n"
        ))
    }

    fn list_users(&self) -> Result<String, Reason> {
        let list = self.users_service()?.list().map_err(|e| users_reason(UsersOp::List, &e))?;
        Ok(format::users(&list))
    }

    /// `settings`: the user's settings, one `key value` to a line, as their file has them.
    fn settings(&self) -> Result<String, Reason> {
        let list =
            self.users_service()?.settings().map_err(|e| users_reason(UsersOp::Settings, &e))?;
        Ok(list.iter().map(|s| format!("{} {}\n", s.key, s.value)).collect())
    }

    /// `set KEY`: the one setting, and how to change it.
    fn show_setting(&self, key: &str) -> Result<String, Reason> {
        let list =
            self.users_service()?.settings().map_err(|e| users_reason(UsersOp::Settings, &e))?;
        let Some(found) = list.iter().find(|s| s.key == key) else {
            return Ok(format!("{key} isn't set. 'set {key} VALUE' sets it.\n"));
        };
        let back = match key {
            "timezone" | "clocks" | "wallpaper" => format!("; 'unset {key}' puts back the default"),
            _ => String::new(),
        };
        Ok(format!("{key} {}\n'set {key} VALUE' changes it{back}.\n", found.value))
    }

    /// `unset KEY`: an empty value, which the users service takes as "back to the default".
    /// Only the settings that have a default to go back to can be; the others are refused here,
    /// with words that say so.
    fn unset(&self, key: &str) -> Result<String, Reason> {
        if !matches!(key, "timezone" | "clocks" | "wallpaper") {
            return Err(Reason::text(
                "only timezone, clocks and wallpaper can be unset; change the others with set",
            ));
        }
        self.set(key, "")
    }

    /// `set KEY VALUE`: the users service checks it, saves it and applies it.
    fn set(&self, key: &str, value: &str) -> Result<String, Reason> {
        self.users_service()?.set(key, value).map_err(|e| users_reason(UsersOp::Settings, &e))?;
        Ok(String::new())
    }

    fn add_user(&self, name: String, kind: UserKind, display: String) -> Result<String, Reason> {
        let what = match kind {
            UserKind::Admin => "an administrator",
            UserKind::Standard => "a standard user",
        };
        let message = format!("Added {name} as {what}. Their session starts at the next start.\n");
        let user = User { name, kind, display };
        self.users_service()?.add(&user).map_err(|e| users_reason(UsersOp::Add, &e))?;
        Ok(message)
    }

    /// `shutdown`: saves everything, then says it is safe. PrettyBigRock can't switch the
    /// computer off yet, so the shell keeps prompting; file commands fail from now on, because
    /// the volumes are closed.
    fn shutdown(&self) -> Result<(), Gone> {
        self.say("Saving everything...\n")?;
        let done = self
            .users_service()
            .and_then(|u| u.shutdown().map_err(|e| users_reason(UsersOp::Shutdown, &e)));
        match done {
            Ok(()) => self.say("It's now safe to turn off your computer.\n"),
            Err(reason) => self.say(&format!("shutdown: {reason}\n")),
        }
    }

    /// `poweroff` and `reboot` (note 0024, section 7): the users service saves everything,
    /// stops every app (this shell among them) and turns the computer off or restarts it. On
    /// success nothing comes back.
    fn power(&self, restart: bool) -> Result<(), Gone> {
        self.say(if restart { "Restarting...\n" } else { "Turning the computer off...\n" })?;
        let done = self.users_service().and_then(|u| {
            let r = if restart { u.restart() } else { u.power_off() };
            r.map_err(|e| users_reason(UsersOp::Power, &e))
        });
        match done {
            Ok(()) => Ok(()),
            Err(reason) => {
                let name = if restart { "reboot" } else { "poweroff" };
                self.say(&format!("{name}: {reason}\n"))
            }
        }
    }

    // ---- Updating the system (pbr.update; note 0042, section 6) ----

    /// The update service, for administrators.
    fn update_service(&self) -> Result<update::Client, Reason> {
        let service = self.users_service()?;
        let ep = service.update().map_err(|e| users_reason(UsersOp::Update, &e))?;
        let mut c = update::Client::new(ep);
        c.set_timeout_ms(UPDATE_TIMEOUT_MS);
        Ok(c)
    }

    /// `update`: what is running, and what is waiting.
    fn update_status(&self) -> Result<String, Reason> {
        let s = self.update_service()?.status().map_err(|e| update_reason(&e))?;
        Ok(format::update_status(&s))
    }

    /// `update FILE`: installs it, to be tried at the next start.
    fn update(&self, typed: &str) -> Result<Result<String, Failure>, Gone> {
        let service = match self.update_service() {
            Ok(s) => s,
            Err(e) => return Ok(Err(Failure::new(typed, e))),
        };
        // It only reads the file, so that is all it is given.
        let opened = self.files.absolute(typed).and_then(|path| {
            let disk = &self.files.fs().0;
            disk.open(&path, READ).map_err(|e| Failure::new(typed, files_reason(e)))
        });
        let file = match opened {
            Ok(f) => f,
            Err(e) => return Ok(Err(e)),
        };
        self.say("Checking and installing the update. This can take a few minutes...\n")?;
        let file = Endpoint(file.into_handle());
        Ok(match service.install(file) {
            Ok(version) => Ok(format!(
                "PrettyBigRock {version} is installed. Restart to start it (reboot does that).\n\
                 If it doesn't work, restart once more and this version is back.\n"
            )),
            Err(e) => Err(Failure::new(typed, update_reason(&e))),
        })
    }

    /// The user can work: the shell on the console's terminal says so once its first words are on
    /// the screen (`pbr.users`, `ready`).
    pub fn ready(&self) {
        if let Some(u) = &self.users
            && let Err(e) = u.ready()
        {
            granite::warn!("shell: saying it is ready: {e}");
        }
    }

    // ---- Apps (pbr.sandbox) ----

    /// `run APP [FILE…] [-- ARGS…]`.
    fn run_app(&self, app: &str, files: &[String], args: &str) -> Result<String, Failure> {
        let sandbox = self.sandbox_service().map_err(|r| Failure::new(app, r))?;
        let disk = &self.files.fs().0;
        // Open every file first, so that what can be checked here is checked before `prepare`:
        // a launch that is prepared and never started can't be cancelled (it waits in the
        // sandbox manager until this shell's later launches push it out).
        let mut chosen: Vec<(&str, String, pbr_files::File)> = Vec::new();
        for typed in files {
            let path = self.files.absolute(typed)?;
            let path = apps::sandbox_path(path).map_err(|r| Failure::new(typed.as_str(), r))?;
            // The same file named twice is one grant.
            if chosen.iter().any(|(_, p, _)| *p == path) {
                continue;
            }
            let file = open_to_grant(disk, &path).map_err(|r| Failure::new(typed.as_str(), r))?;
            chosen.push((typed.as_str(), path, file));
        }
        let run = |e: &CallError<sandbox::SandboxError>| sandbox_reason(SandboxOp::Run, e);
        let launch = sandbox.prepare(app, args).map_err(|e| Failure::new(app, run(&e)))?;
        for (typed, path, file) in chosen {
            // Handing the capability over is the grant. Our copy goes with the call.
            let node = Endpoint(file.into_handle());
            sandbox.choose(launch, &path, node).map_err(|e| Failure::new(typed, run(&e)))?;
        }
        let started = sandbox.start(launch).map_err(|e| Failure::new(app, run(&e)))?;
        // The sandbox manager keeps the app tied to itself; the process capability is only for
        // watching it, which `apps` does.
        drop(started.process);
        Ok(format!("Started {app} as app {}.\n", started.app))
    }

    /// `apps`.
    fn list_apps(&self) -> Result<String, Reason> {
        let list =
            self.sandbox_service()?.list().map_err(|e| sandbox_reason(SandboxOp::List, &e))?;
        Ok(format::apps(&list))
    }

    /// The number of the app `app` means.
    fn app_id(&self, op: SandboxOp, app: &AppRef) -> Result<u32, Reason> {
        match app {
            AppRef::Id(id) => Ok(*id),
            AppRef::Name(_) => {
                let list = self.sandbox_service()?.list().map_err(|e| sandbox_reason(op, &e))?;
                apps::resolve(&list, app)
            }
        }
    }

    /// `grants APP`: every page of what the app holds, one line each.
    fn grants(&self, app: &AppRef) -> Result<String, Reason> {
        let id = self.app_id(SandboxOp::Grants, app)?;
        let sandbox = self.sandbox_service()?;
        let mut out = String::new();
        let mut from = 0;
        loop {
            let page =
                sandbox.grants(id, from).map_err(|e| sandbox_reason(SandboxOp::Grants, &e))?;
            for grant in &page.grants {
                out.push_str(&format::grant(grant));
            }
            // 0 means that was all. A `next` that doesn't move forward would loop for ever.
            if page.next == 0 || page.next <= from {
                break;
            }
            from = page.next;
        }
        // And the network, if it has it.
        let n = sandbox.network(id).map_err(|e| sandbox_reason(SandboxOp::Grants, &e))?;
        out.push_str(&format::network_grant(n.level, n.reason, &n.listen, n.sockets));
        Ok(out)
    }

    /// `revoke APP PATH`: takes the path (and everything the app opened through it) back.
    /// `revoke APP network` takes its network back, closing everything it has open. (A file
    /// called `network` is `./network`.)
    fn revoke(&self, app: &AppRef, typed: &str) -> Result<String, Failure> {
        if typed == "network" {
            let go = || -> Result<(), Reason> {
                let id = self.app_id(SandboxOp::Revoke, app)?;
                self.sandbox_service()?
                    .revoke(id, "network")
                    .map_err(|e| sandbox_reason(SandboxOp::Revoke, &e))
            };
            go().map_err(|r| Failure::new(typed, r))?;
            return Ok(format!("Took the network back from {app}.\n"));
        }
        let path = self.files.absolute(typed)?;
        let go = || -> Result<(), Reason> {
            let path = apps::sandbox_path(path.clone())?;
            let id = self.app_id(SandboxOp::Revoke, app)?;
            self.sandbox_service()?
                .revoke(id, &path)
                .map_err(|e| sandbox_reason(SandboxOp::Revoke, &e))
        };
        go().map_err(|r| Failure::new(typed, r))?;
        Ok(format!("Took {path} back from {app}.\n"))
    }

    /// `stop APP`.
    fn stop(&self, app: &AppRef) -> Result<String, Reason> {
        let id = self.app_id(SandboxOp::Stop, app)?;
        self.sandbox_service()?.stop(id).map_err(|e| sandbox_reason(SandboxOp::Stop, &e))?;
        Ok(format!("Stopped {app}.\n"))
    }
}

/// A command that prints nothing when it works.
fn quiet(outcome: Result<(), Failure>) -> Result<String, Failure> {
    outcome.map(|()| String::new())
}
