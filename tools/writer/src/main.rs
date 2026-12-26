// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! `writer`: puts a PrettyBigRock release on a USB stick
//! (docs/design/0042-releases-people-can-trust.md, section 8).
//!
//! ```text
//! writer            lists the drives that can be written to
//! writer IMAGE      checks the image, and lists them
//! writer IMAGE N    checks the image, and writes it to drive number N, after asking
//! ```
//!
//! On Windows it is also a window (`window.rs`), for whoever starts it from the desktop.
//!
//! Three things matter more here than anything else: never to write to the wrong drive, never to
//! write something that isn't what we released, and never to leave a drive that looks good and isn't.
//! So it offers only drives that can be taken out, says what is on the chosen one and waits for a
//! `yes`; it checks the release's signatures before it opens the drive; and it reads everything
//! back.

mod ids;
// The part that differs between systems is one module with the same functions on each.
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod system;
#[cfg(windows)]
#[path = "windows.rs"]
mod system;
#[cfg(windows)]
mod window;
mod write;

use pbr_crypto::sha2::Sha512;
use pbr_deflate::zip::{ZipError, unzip};
use pbr_partition::{Disk, Filesystem, ReadError, Table};
use pbr_release::{FileEntry, KeyList};
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use write::{Drive, Step};

/// How much is read and written at a time.
const MIB: usize = 1 << 20;

/// A drive that can be taken out of the computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// What the system calls it: `/dev/sdb`.
    pub path: String,
    /// How many bytes it holds.
    pub size: u64,
    /// Its maker and model.
    pub model: String,
    /// Why it can't be written to now, if it can't.
    pub problem: Option<String>,
}

impl std::fmt::Display for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let model = if self.model.is_empty() { "a drive" } else { &self.model };
        write!(f, "{model}, {} ({})", size(self.size), self.path)
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    if let Some(code) = window::start(&args) {
        return code;
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("writer: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let (image, number) = match args {
        [] => (None, None),
        [image] if !image.starts_with('-') => (Some(image), None),
        [image, n] if !image.starts_with('-') => {
            (Some(image), Some(n.parse::<usize>().map_err(|_| format!("`{n}` isn't a number"))?))
        }
        _ => return Err("run it as `writer`, `writer IMAGE` or `writer IMAGE NUMBER`".into()),
    };
    if pbr_manifest::DEVELOPMENT {
        println!("This is a development build: it accepts images that anyone may have made.");
    }
    let image = image.map(|p| Image::check(Path::new(p))).transpose()?;
    if let Some(i) = &image {
        println!("PrettyBigRock {}, signed and whole.", i.version);
    }
    let drives = system::drives()?;
    let (Some(mut image), Some(n)) = (image, number) else {
        list(&drives);
        return Ok(());
    };
    let drive = n.checked_sub(1).and_then(|i| drives.get(i)).ok_or_else(|| {
        list(&drives);
        format!("there is no drive {n}")
    })?;
    if let Some(p) = &drive.problem {
        return Err(format!("{drive} can't be written to: {p}"));
    }
    let mut open = take(drive, system::drives)?;
    println!("\nEverything on this drive will be lost:\n\n  {drive}\n  {}\n", holds(&mut open));
    print!("Type yes to write PrettyBigRock to it: ");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).map_err(|e| e.to_string())?;
    if answer.trim() != "yes" {
        return Err("nothing was written".into());
    }
    let progress = |step, percent| {
        print!(
            "\r{}: {percent}%   ",
            if step == Step::Writing { "Writing" } else { "Reading back" }
        );
        if percent == 100 {
            println!();
        }
        let _ = std::io::stdout().flush();
        true
    };
    image.put(open, progress).map_err(|e| format!("\n{e}"))?;
    println!("{DONE}");
    Ok(())
}

/// What is said of a drive that was written and read back.
const DONE: &str = "Done: the drive holds what was released, and can be taken out.";

/// Opens the drive `wanted`, and makes sure that it is still the one that was chosen. `/dev/sdb` and
/// `PhysicalDrive1` are only the next free name: with one stick taken out and another put in, the
/// same name is another stick. Once a drive is open the name can't move to another, so the list is
/// asked for again after opening it.
fn take(
    wanted: &Found,
    drives: impl Fn() -> Result<Vec<Found>, String>,
) -> Result<system::OpenDrive, String> {
    let open = system::OpenDrive::open(&wanted.path, wanted.size)?;
    if drives()?.contains(wanted) {
        Ok(open)
    } else {
        Err(format!("{wanted} isn't there any more; choose the drive again"))
    }
}

fn list(drives: &[Found]) {
    if drives.is_empty() {
        println!("There is no removable drive in this computer.");
    }
    for (i, d) in drives.iter().enumerate() {
        println!("{:3}  {d}", i + 1);
        if let Some(p) = &d.problem {
            println!("     {p}");
        }
    }
}

/// What an image is read from: a file, or what was in a `.zip`. One trait can ask for others, and
/// the empty `impl` gives it to every type that has them all. `Send` says that a value may move to
/// another thread, as the window needs.
trait Source: Read + Seek + Send {}
impl<T: Read + Seek + Send> Source for T {}

/// An image that is what was released.
struct Image {
    /// At its start.
    from: Box<dyn Source>,
    version: String,
    length: u64,
    sha512: [u8; 64],
}

impl Image {
    /// Checks the image at `path`, or the one in the `.zip` there, against the signed list beside it, `VERSION.manifest`, whose
    /// signatures are in `VERSION.manifest.sig`.
    fn check(path: &Path) -> Result<Image, String> {
        let keys = KeyList::parse(pbr_release::TRUSTED)
            .map_err(|e| format!("this program's keys: {e}"))?;
        Image::check_with(path, &keys)
    }

    /// Writes the image to `drive` and reads it back, once the drive's owner has agreed. `progress` is
    /// told of each new percent of each step, and says whether to go on.
    fn put(
        &mut self,
        mut drive: system::OpenDrive,
        mut progress: impl FnMut(Step, u64) -> bool,
    ) -> Result<(), String> {
        // The window may write the same image again, to another drive.
        self.from.seek(SeekFrom::Start(0)).map_err(|e| format!("reading the image: {e}"))?;
        drive.claim()?;
        let length = self.length;
        let mut last = None;
        let each = |step, done: u64| {
            let now = Some((step, done * 100 / length));
            let new = last != now;
            last = now;
            !new || progress(step, done * 100 / length)
        };
        write::write(&mut drive, &mut self.from, length, &self.sha512, system::random, each)?;
        drive.release();
        Ok(())
    }

    fn check_with(path: &Path, keys: &KeyList) -> Result<Image, String> {
        let name = path.file_name().and_then(|n| n.to_str()).ok_or("the image has no name")?;
        let list = list_beside(path)?;
        let small = |p: &Path, most: u64| -> Result<Vec<u8>, String> {
            let mut out = Vec::new();
            let read = File::open(p).and_then(|f| f.take(most + 1).read_to_end(&mut out));
            read.map_err(|e| format!("{}: {e}", p.display()))?;
            if out.len() as u64 > most {
                return Err(format!("{}: it is far too long", p.display()));
            }
            Ok(out)
        };
        let text = small(&list, pbr_release::MAX_TEXT as u64)?;
        let mut signatures = list.clone().into_os_string();
        signatures.push(".sig");
        let signatures = small(Path::new(&signatures), 1 << 20)?;
        let manifest = keys
            .check_manifest(&text, &signatures)
            .map_err(|e| format!("{}: {e}; don't use this image", list.display()))?;
        // `rock.img.zip` holds `rock.img`, and only that is in the list: how it was packed says
        // nothing about what it is.
        let (name, packed) = match name.strip_suffix(".zip") {
            Some(inner) => (inner, true),
            None => (name, false),
        };
        let entry: &FileEntry = manifest
            .files
            .iter()
            .find(|f| f.path == name)
            .ok_or_else(|| format!("{name} isn't in {}", list.display()))?;

        let fail = |e: std::io::Error| format!("{}: {e}", path.display());
        if packed {
            let zip = std::fs::read(path).map_err(fail)?;
            let image = usize::try_from(entry.size)
                .map_err(|_| ZipError::Unsupported)
                .and_then(|most| unzip(&zip, name, most))
                .map_err(|e| format!("{}: {e}; download it again", path.display()))?;
            return Image::of(Cursor::new(image), name, entry, &manifest.version).map_err(fail)?;
        }
        Image::of(File::open(path).map_err(fail)?, name, entry, &manifest.version).map_err(fail)?
    }

    /// The image `file`, called `name`, if it is what `entry` says. (The two `Result`s: whether it
    /// could be read, and whether it was right.)
    fn of(
        mut file: impl Source + 'static,
        name: &str,
        entry: &FileEntry,
        version: &str,
    ) -> std::io::Result<Result<Image, String>> {
        let mut hash = Sha512::new();
        let mut buffer = vec![0; MIB];
        let mut length = 0;
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
            length += n as u64;
        }
        if length != entry.size || hash.finish() != entry.sha512 {
            return Ok(Err(format!("{name} isn't what was released; download it again")));
        }
        file.seek(SeekFrom::Start(0))?;
        let from = Box::new(file);
        Ok(Ok(Image { from, version: version.into(), length, sha512: entry.sha512 }))
    }
}

/// The one `.manifest` in the image's folder.
fn list_beside(image: &Path) -> Result<PathBuf, String> {
    let folder = match image.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let entries = std::fs::read_dir(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "manifest"))
        .collect();
    match (found.pop(), found.is_empty()) {
        (Some(one), true) => Ok(one),
        (None, _) => {
            Err("the release's `.manifest` and `.manifest.sig` must be in the same folder \
                          as the image"
                .into())
        }
        _ => Err("there is more than one `.manifest` in the image's folder; keep each release in \
                  its own"
            .into()),
    }
}

/// What is on a drive, in a line, so that its owner recognises it.
fn holds(drive: &mut impl Drive) -> String {
    struct Sectors<'a, D>(&'a mut D);
    impl<D: Drive> Disk for Sectors<'_, D> {
        fn sectors(&self) -> u64 {
            self.0.size() / 512
        }
        fn read(&mut self, sector: u64, buf: &mut [u8]) -> Result<(), ReadError> {
            // Drives are read by whole MiB here, which suits every drive's own rules.
            let mut mib = vec![0; MIB];
            for (i, out) in buf.chunks_mut(512).enumerate() {
                let at = (sector + i as u64) * 512;
                let from = at / MIB as u64 * MIB as u64;
                let n = (self.0.size() - from).min(MIB as u64) as usize;
                if i == 0 || at == from {
                    self.0.read(from, &mut mib[..n]).map_err(|_| ReadError)?;
                }
                let at = (at - from) as usize;
                out.copy_from_slice(mib.get(at..at + out.len()).ok_or(ReadError)?);
            }
            Ok(())
        }
    }
    let Ok(scan) = pbr_partition::scan(&mut Sectors(drive)) else {
        return "it can't be read".into();
    };
    if scan.volumes.is_empty() || (scan.table == Table::None && scan.volumes[0].label.is_empty()) {
        return "with no partitions this program knows".into();
    }
    let each: Vec<String> = scan
        .volumes
        .iter()
        .map(|v| {
            let kind = match v.filesystem {
                Filesystem::RockFs => "RockFS",
                Filesystem::Fat32 => "FAT32",
                Filesystem::Empty => "empty",
                Filesystem::Unknown => "of another kind",
            };
            let name = if v.label.is_empty() { "one without a name" } else { &v.label };
            format!("{name} ({kind}, {})", size(v.sectors * 512))
        })
        .collect();
    format!("with partitions: {}", each.join(", "))
}

/// A size as drives' boxes give it: 32 GB is 32,000,000,000 bytes.
fn size(bytes: u64) -> String {
    match bytes {
        10_000_000_000.. => format!("{} GB", (bytes + 500_000_000) / 1_000_000_000),
        1_000_000_000.. => {
            let tenths = (bytes + 50_000_000) / 100_000_000;
            format!("{}.{} GB", tenths / 10, tenths % 10)
        }
        _ => format!("{} MB", (bytes + 500_000) / 1_000_000),
    }
}

#[cfg(test)]
mod tests;
