// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The boot disk as a whole, by sectors, for the boot state (note 0042, section 5): it is outside
//! any filesystem, where the BIOS loader can write it too.

use crate::Firmware;
use crate::efi::{BLOCK_IO, BY_PROTOCOL, BlockIo, BlockMedia, Handle, is_error};
use core::ptr::null_mut;
use pbr_boot_common::PAGE;
use pbr_boot_common::bootpart::{self, MAX_ENTRIES_BYTES};
use pbr_boot_common::choose::Writable;
use pbr_boot_common::fat32::{SECTOR, Sectors};

/// The most that is read at once: the partition list.
const BUFFER: usize = MAX_ENTRIES_BYTES;

/// A whole disk.
pub struct Disk {
    io: *mut BlockIo,
    /// Pages of our own: firmware may want its buffers aligned.
    buffer: u64,
}

impl Disk {
    /// The disk with the partition whose unique GUID is `partition`. A partition says nothing of
    /// the disk it is on, so each disk is asked.
    pub fn with(fw: &Firmware, partition: &[u8; 16], entries: &mut [u8]) -> Option<Disk> {
        let (mut count, mut handles): (usize, *mut Handle) = (0, null_mut());
        // SAFETY: boot services are running.
        let s = unsafe {
            ((*fw.bs).locate_handle_buffer)(
                BY_PROTOCOL,
                &BLOCK_IO,
                null_mut(),
                &mut count,
                &mut handles,
            )
        };
        if is_error(s) || *partition == [0; 16] {
            return None;
        }
        let buffer = fw.alloc_pages((BUFFER as u64).next_multiple_of(PAGE));
        (0..count).find_map(|i| {
            // SAFETY: the firmware returned `count` handles.
            let h = unsafe { *handles.add(i) };
            let mut disk = Disk { io: fw.protocol::<BlockIo>(h, &BLOCK_IO)?, buffer };
            let m = disk.media();
            (m.present && !m.logical_partition && m.block_size as usize == SECTOR).then_some(())?;
            let mut header = [0; SECTOR];
            disk.read(1, &mut header).then_some(())?;
            disk.read(bootpart::gpt_entries_at(&header)?, entries).then_some(())?;
            bootpart::has(&header, entries, partition).then_some(disk)
        })
    }

    fn media(&self) -> &BlockMedia {
        // SAFETY: the protocol came from the firmware, and always has its media described.
        unsafe { &*(*self.io).media }
    }
}

impl Sectors for Disk {
    fn read(&mut self, at: u64, buf: &mut [u8]) -> bool {
        if buf.len() > BUFFER {
            return false;
        }
        let id = self.media().media_id;
        // SAFETY: `buffer` has room for `BUFFER` bytes, and nothing else uses it.
        unsafe {
            let s = ((*self.io).read_blocks)(self.io, id, at, buf.len(), self.buffer as *mut _);
            if is_error(s) {
                return false;
            }
            buf.copy_from_slice(core::slice::from_raw_parts(self.buffer as *const u8, buf.len()));
        }
        true
    }
}

impl Writable for Disk {
    fn write(&mut self, at: u64, sector: &[u8; SECTOR]) -> bool {
        let id = self.media().media_id;
        // SAFETY: as for `read`; the sector is copied into the aligned buffer first.
        unsafe {
            core::ptr::copy_nonoverlapping(sector.as_ptr(), self.buffer as *mut u8, SECTOR);
            let s = ((*self.io).write_blocks)(self.io, id, at, SECTOR, self.buffer as *const _);
            !is_error(s) && !is_error(((*self.io).flush_blocks)(self.io))
        }
    }
}
