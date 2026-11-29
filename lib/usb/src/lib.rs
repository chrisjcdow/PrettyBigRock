// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! USB for PrettyBigRock (docs/design/0029-usb.md): what the EHCI host driver knows about USB
//! that can be tested away from hardware.
//!
//! USB in brief: a **host controller** runs the bus, reading lists of work from memory by DMA.
//! Devices are given an **address** each, and talk through **endpoints**: endpoint 0 for
//! control requests (each starting with an 8-byte *setup packet*), others for bulk data or for
//! the small reports a keyboard sends (*interrupt* endpoints, which the controller polls).
//! Devices describe themselves with **descriptors**, and **hubs** are devices with ports.
//!
//! - [`desc`]: setup packets and descriptors, checked as hostile input;
//! - [`rules`]: what a class driver may ask of its interface (`pbr.usb`'s rules);
//! - [`ehci`]: EHCI's registers and in-memory structures, encoded field by field;
//! - [`pool`]: the allocators over the driver's DMA memory, which free nothing the controller
//!   may still be reading;
//! - [`periodic`]: planning which millisecond polls which interrupt endpoint;
//! - [`bus`]: hubs and finding devices, as a state machine driven by completions and timers.
//!
//! The crate is `no_std` (it runs inside the driver, with no operating-system library) but
//! uses `alloc` for its lists; the host tests run it against a simulated bus (`sim.rs`).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod bus;
pub mod desc;
pub mod ehci;
pub mod periodic;
pub mod pool;
pub mod rules;
#[cfg(test)]
mod sim;
#[cfg(test)]
mod tests;
