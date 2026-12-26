// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Drives on Windows: which there are, and writing to one.
//!
//! Windows calls the disks `\\.\PhysicalDrive0`, `1` and so on, and they open like files. What a
//! disk is comes from `DeviceIoControl`, one function that sends a numbered question to a device
//! and gets a structure of bytes back; Rust's library hasn't got it, so it is declared here by hand.
//!
//! On top of the disks are **volumes**, the filesystems people see as `E:`. Windows doesn't let a
//! program write to the part of a disk where a volume is until the volume is locked, which fails if
//! any file on it is open, and dismounted.

use crate::{Drive, Found, MIB};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;

// `raw-dylib`: the functions are found in the DLL itself when the program starts, so building it
// needs no import library.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn DeviceIoControl(
        device: *mut c_void,
        code: u32,
        input: *const c_void,
        input_len: u32,
        output: *mut c_void,
        output_len: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn FindFirstVolumeW(name: *mut u16, len: u32) -> *mut c_void;
    fn FindNextVolumeW(find: *mut c_void, name: *mut u16, len: u32) -> i32;
    fn FindVolumeClose(find: *mut c_void) -> i32;
    fn GetSystemWindowsDirectoryW(folder: *mut u16, len: u32) -> u32;
    fn GetVolumePathNameW(path: *const u16, root: *mut u16, len: u32) -> i32;
    fn GetVolumeNameForVolumeMountPointW(root: *const u16, name: *mut u16, len: u32) -> i32;
}
#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptGenRandom(which: *mut c_void, data: *mut u8, len: u32, flags: u32) -> i32;
}

// The questions (from Windows' `winioctl.h`).
const STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const DISK_IS_WRITABLE: u32 = 0x0007_0024;
const DISK_UPDATE_PROPERTIES: u32 = 0x0007_0140;
const VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const LOCK_VOLUME: u32 = 0x0009_0018;
const DISMOUNT_VOLUME: u32 = 0x0009_0020;

/// The buses (`STORAGE_BUS_TYPE`) whose drives can be taken out: USB, SD and MMC.
const BUSES: [u32; 3] = [7, 12, 13];

const READ_AND_WRITE: u32 = 0xC000_0000;
const SHARE_READ_AND_WRITE: u32 = 3;
/// Past the system's cache, both ways: what is read back is what the drive holds.
const NO_BUFFERING: u32 = 0x2000_0000;
const WRITE_THROUGH: u32 = 0x8000_0000;

const ACCESS_DENIED: i32 = 5;
const WRITE_PROTECTED: i32 = 19;

/// Asks `device` the question `code`, and puts the answer in `output`. Gives its length.
fn ask(device: &File, code: u32, input: &[u8], output: &mut [u8]) -> std::io::Result<usize> {
    let mut returned = 0;
    // SAFETY: the handle is open for as long as `device` is borrowed, each pointer comes with the
    // length of what it points to, and without `overlapped` the call is over when it returns.
    let good = unsafe {
        DeviceIoControl(
            device.as_raw_handle().cast(),
            code,
            input.as_ptr().cast(),
            input.len() as u32,
            output.as_mut_ptr().cast(),
            output.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if good == 0 { Err(std::io::Error::last_os_error()) } else { Ok(returned as usize) }
}

/// Opens a disk or a volume. With no `access` it can only be asked about itself, which needs no
/// special rights.
fn open(path: &str, access: u32, flags: u32) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.access_mode(access).share_mode(SHARE_READ_AND_WRITE).custom_flags(flags);
    options.open(path)
}

fn long(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn text(wide: &[u16]) -> String {
    let end = wide.iter().position(|c| *c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}

#[cfg(test)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Every volume's name, such as `\\?\Volume{0e4f…}\`.
fn volumes() -> Vec<String> {
    let mut out = Vec::new();
    let mut name = [0u16; 260];
    // SAFETY: `name` is as long as is said, for both calls; and `find` is used only if it is good
    // (Windows says -1 for one that isn't), and closed once.
    unsafe {
        let find = FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32);
        if find as isize == -1 {
            return out;
        }
        loop {
            out.push(text(&name));
            if FindNextVolumeW(find, name.as_mut_ptr(), name.len() as u32) == 0 {
                break;
            }
        }
        FindVolumeClose(find);
    }
    out
}

/// The numbers of the disks a volume is on: one, unless it is spread over several.
fn disks_of(volume: &str) -> std::io::Result<Vec<u32>> {
    // (Without its last `\`, which would mean the first folder in it.)
    let device = open(volume.trim_end_matches('\\'), 0, 0)?;
    // A count, then for each piece the disk's number, and where on it: 24 bytes, from byte 8.
    let mut answer = [0; 8 + 24 * 32];
    let n = ask(&device, VOLUME_GET_VOLUME_DISK_EXTENTS, &[], &mut answer)?;
    let count = (long(&answer, 0) as usize).min(n.saturating_sub(8) / 24);
    Ok((0..count).map(|i| long(&answer, 8 + 24 * i)).collect())
}

/// The disks Windows itself is on. Not knowing is an error: then no disk is safe.
fn system_disks() -> Result<Vec<u32>, String> {
    let fail =
        || format!("can't tell which disk Windows is on: {}", std::io::Error::last_os_error());
    let (mut folder, mut root, mut volume) = ([0u16; 300], [0u16; 300], [0u16; 300]);
    // SAFETY: each buffer is as long as is said, and the first two calls leave a text ending in 0
    // for the next, or fail, which is looked at first.
    unsafe {
        let n = GetSystemWindowsDirectoryW(folder.as_mut_ptr(), folder.len() as u32);
        if n == 0
            || n as usize >= folder.len()
            || GetVolumePathNameW(folder.as_ptr(), root.as_mut_ptr(), root.len() as u32) == 0
            || GetVolumeNameForVolumeMountPointW(
                root.as_ptr(),
                volume.as_mut_ptr(),
                volume.len() as u32,
            ) == 0
        {
            return Err(fail());
        }
    }
    match disks_of(&text(&volume)) {
        Ok(d) if !d.is_empty() => Ok(d),
        Ok(_) => Err("can't tell which disk Windows is on".into()),
        Err(e) => Err(format!("can't tell which disk Windows is on: {e}")),
    }
}

/// Every drive that can be taken out: those on USB, and cards. The disk Windows is on is never among
/// them.
pub fn drives() -> Result<Vec<Found>, String> {
    let system = system_disks()?;
    let mut out = Vec::new();
    for number in (0..64).filter(|n| !system.contains(n)) {
        let path = format!(r"\\.\PhysicalDrive{number}");
        let Ok(device) = open(&path, 0, 0) else { continue };
        // The question "what device are you?" is twelve zeros. The answer has the bus at byte 28, and
        // at 12 and 16 where in it the maker's and the model's names start, or 0.
        let mut answer = [0; 1024];
        let Ok(n) = ask(&device, STORAGE_QUERY_PROPERTY, &[0; 12], &mut answer) else { continue };
        if n < 32 || !BUSES.contains(&long(&answer, 28)) {
            continue;
        }
        let word = |at: usize| {
            let from = long(&answer, at) as usize;
            let bytes = answer.get(from..n).filter(|_| from != 0).unwrap_or_default();
            let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
            String::from_utf8_lossy(&bytes[..end]).trim().to_string()
        };
        let model = format!("{} {}", word(12), word(16)).trim().to_string();
        // A card reader with no card in it doesn't answer this.
        let mut shape = [0; 256];
        let Ok(32..) = ask(&device, DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut shape) else { continue };
        let size = u64::from(long(&shape, 24)) | u64::from(long(&shape, 28)) << 32;
        if size == 0 {
            continue;
        }
        let problem = (long(&shape, 20) != 512).then(|| {
            "its sectors aren't 512 bytes, which PrettyBigRock can't start from".to_string()
        });
        out.push(Found { path, size, model, problem });
    }
    Ok(out)
}

/// A drive that has been opened.
pub struct OpenDrive {
    file: File,
    number: u32,
    size: u64,
    /// Its volumes, locked for as long as these are open.
    locked: Vec<File>,
    /// Without buffering, data moves straight between the drive and memory, so the memory has to
    /// start at a multiple of the drive's sectors: everything goes through here, from `start`.
    through: Vec<u8>,
    start: usize,
}

impl OpenDrive {
    /// Opens a drive.
    pub fn open(path: &str, size: u64) -> Result<OpenDrive, String> {
        let number = path.trim_start_matches(|c: char| !c.is_ascii_digit());
        let number = number.parse().map_err(|_| format!("{path} isn't a drive"))?;
        let file = open(path, READ_AND_WRITE, NO_BUFFERING | WRITE_THROUGH).map_err(|e| {
            if e.raw_os_error() == Some(ACCESS_DENIED) {
                "only an administrator can write to a drive: open a Terminal with \"Run as \
                 administrator\", and run this there"
                    .to_string()
            } else {
                format!("{path}: {e}")
            }
        })?;
        let through = vec![0; MIB + 4096];
        let start = through.as_ptr().align_offset(4096);
        Ok(OpenDrive { file, number, size, locked: Vec::new(), through, start })
    }

    /// Takes the drive from whatever is using it, once its owner has agreed to lose what is on it.
    pub fn claim(&mut self) -> Result<(), String> {
        if let Err(e) = ask(&self.file, DISK_IS_WRITABLE, &[], &mut [])
            && e.raw_os_error() == Some(WRITE_PROTECTED)
        {
            return Err("the drive is write-protected".into());
        }
        for volume in volumes() {
            // (A volume that can't be asked is a card reader's empty slot, or a DVD drive.)
            if !disks_of(&volume).is_ok_and(|d| d.contains(&self.number)) {
                continue;
            }
            let device = open(volume.trim_end_matches('\\'), READ_AND_WRITE, 0)
                .map_err(|e| format!("opening what is on the drive: {e}"))?;
            // Windows' own programs look at a drive now and then, so one refusal says little.
            let mut tries = 0;
            while let Err(e) = ask(&device, LOCK_VOLUME, &[], &mut []) {
                tries += 1;
                if tries == 20 {
                    return Err(format!(
                        "something is using the drive: close any window or file that is open on it, \
                         and try again ({e})"
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            ask(&device, DISMOUNT_VOLUME, &[], &mut [])
                .map_err(|e| format!("letting go of what is on the drive: {e}"))?;
            self.locked.push(device);
        }
        Ok(())
    }

    /// Lets Windows see what is on the drive now. (Not before it has been read back: Windows writes
    /// to filesystems it finds.)
    pub fn release(self) {
        let _ = ask(&self.file, DISK_UPDATE_PROPERTIES, &[], &mut []);
    }

    /// `f` over all of `len` bytes: one call may do only part of them.
    fn all(len: usize, mut f: impl FnMut(usize) -> std::io::Result<usize>) -> std::io::Result<()> {
        let mut done = 0;
        while done < len {
            match f(done)? {
                0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}

impl Drive for OpenDrive {
    fn size(&self) -> u64 {
        self.size
    }

    fn write(&mut self, at: u64, data: &[u8]) -> Result<(), String> {
        let b = &mut self.through[self.start..self.start + data.len()];
        b.copy_from_slice(data);
        OpenDrive::all(b.len(), |n| self.file.seek_write(&b[n..], at + n as u64))
            .map_err(|e| format!("writing the drive: {e}"))
    }

    fn flush(&mut self) -> Result<(), String> {
        self.file.sync_all().map_err(|e| format!("writing the drive: {e}"))
    }

    fn read(&mut self, at: u64, into: &mut [u8]) -> Result<(), String> {
        let b = &mut self.through[self.start..self.start + into.len()];
        OpenDrive::all(into.len(), |n| self.file.seek_read(&mut b[n..], at + n as u64))
            .map_err(|e| e.to_string())?;
        into.copy_from_slice(b);
        Ok(())
    }
}

/// Fills `into` with random bytes from the system.
pub fn random(into: &mut [u8]) -> Result<(), String> {
    // SAFETY: the pointer and the length are the same slice's.
    // (2: the system's own generator, so none has to be named. 0 is good.)
    match unsafe { BCryptGenRandom(std::ptr::null_mut(), into.as_mut_ptr(), into.len() as u32, 2) }
    {
        0 => Ok(()),
        _ => Err("Windows gave no random numbers".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_go_both_ways() {
        assert_eq!(text(&wide(r"\\?\Volume{é}\")), r"\\?\Volume{é}\");
        assert_eq!(text(&[65, 66]), "AB");
    }

    /// On any Windows there is a disk it runs from, some volume is on that disk, and it isn't offered.
    #[test]
    fn the_disk_windows_is_on_is_found_and_not_offered() {
        let system = system_disks().unwrap();
        assert!(volumes().iter().any(|v| disks_of(v).is_ok_and(|d| d == system)));
        for d in drives().unwrap() {
            assert!(!system.iter().any(|n| d.path.ends_with(&format!("Drive{n}"))));
        }
    }
}
