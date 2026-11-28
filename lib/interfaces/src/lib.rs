// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

//! The code generated from the interface files in `interfaces/`: one module per interface,
//! named after it (`pbr.test.echo` is [`pbr_test_echo`]). See
//! docs/design/0008-messages-and-interfaces.md, section 9, and `cargo xtask interfaces` to
//! read it.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

include!(concat!(env!("OUT_DIR"), "/interfaces.rs"));

/// The most devices [`pbr_devices::Client::list_all`] gathers, so that a device manager that
/// keeps answering with more can't make its client gather for ever.
pub const MAX_DEVICES: usize = 1024;

// A helper written by hand over the generated code: `impl` adds methods to a type, here one
// the build script generated, which Rust allows because it is in this same crate.
impl pbr_devices::Client {
    /// Every device the device manager lists, asking page by page (`pbr.devices` version 2
    /// gives 16 at a time).
    pub fn list_all(
        &self,
    ) -> Result<
        alloc::vec::Vec<pbr_devices::DeviceInfo>,
        granite::interface::CallError<pbr_devices::DevicesError>,
    > {
        let mut out = alloc::vec::Vec::new();
        let mut first = 0;
        loop {
            let page = self.list(first)?;
            out.extend(page.devices);
            match page.next {
                // Each page must start further on than the last, or the list would never end.
                Some(n) if n > first && out.len() < MAX_DEVICES => first = n,
                _ => return Ok(out),
            }
        }
    }
}
