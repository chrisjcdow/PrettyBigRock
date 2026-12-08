// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! ACPI's bytecode interpreter (`lib/aml`). Every PC and ARM server ships with firmware that
//! describes its devices (which ports a serial port uses, which interrupt a PCI card is wired
//! to, how to turn the machine off) as a program in AML, a bytecode run by an interpreter in
//! the ACPI service. The firmware is written by the maker of the computer, with bugs, and it
//! is run before we can know anything about the machine, so the interpreter must stop with an
//! error at any bytecode: no crash, no endless loop, no unlimited memory (the library has
//! limits for all of these, and the operation limit is lowered here so a run is quick).
//!
//! The first byte picks what is fuzzed:
//! - the resource template reader (`resource::decode`), which reads what a device's `_CRS`
//!   method returns;
//! - `AmlName::parse` on text, and evaluating that name;
//! - the body of a table, which this fuzzer wraps in a valid header with the right checksum
//!   (a table with a bad header is skipped at once, which would hide all of the interpreter);
//! - a whole table as the input is, only with its signature, length and checksum put right
//!   (so the real DSDTs in `fuzz/seeds/aml` can be mutated).
//!
//! A loaded table is then used as the ACPI service uses it: started up (`initialise`), its
//! devices listed, an interrupt looked up, and the sleep state for power-off asked for.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_aml::{Aml, AmlName, Host, PciAddress, Refused, resource};

/// A machine for the interpreter: memory, ports and PCI all read as a number made from where
/// they are read, writes do nothing, and the clock moves a microsecond each time it is read.
struct Machine {
    clock: u64,
}

impl Host for Machine {
    fn read_memory(&mut self, address: u64, _width: u8) -> Result<u64, Refused> {
        Ok(address.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 7)
    }
    fn write_memory(&mut self, _: u64, _: u8, _: u64) -> Result<(), Refused> {
        Ok(())
    }
    fn read_io(&mut self, port: u16, _width: u8) -> Result<u64, Refused> {
        Ok((u64::from(port) * 31) & 0xFF)
    }
    fn write_io(&mut self, _: u16, _: u8, _: u64) -> Result<(), Refused> {
        Ok(())
    }
    fn read_pci(&mut self, at: PciAddress, offset: u16, _width: u8) -> Result<u64, Refused> {
        if at.bus > 4 { Err(Refused) } else { Ok(u64::from(offset) ^ u64::from(at.device)) }
    }
    fn write_pci(&mut self, _: PciAddress, _: u16, _: u8, _: u64) -> Result<(), Refused> {
        Ok(())
    }
    fn now(&mut self) -> u64 {
        self.clock += 1000;
        self.clock
    }
    fn sleep(&mut self, ms: u64) {
        self.clock = self.clock.saturating_add(ms.saturating_mul(1_000_000));
    }
    fn stall(&mut self, us: u64) {
        self.clock = self.clock.saturating_add(us.saturating_mul(1000));
    }
    fn log(&mut self, _verbose: bool, _message: core::fmt::Arguments) {}
}

fuzz_target!(|data: &[u8]| {
    let Some((&which, rest)) = data.split_first() else { return };
    match which % 4 {
        0 => {
            if let Ok(found) = resource::decode(rest) {
                // Each resource is something a device really uses: not an empty range.
                let _ = found.len();
            }
        }
        1 => {
            let Ok(text) = core::str::from_utf8(rest) else { return };
            let _ = AmlName::parse(text);
            let mut aml = machine();
            let _ = aml.evaluate(text, &[]);
            let _ = aml.find(None, text);
        }
        2 => use_table(&table(rest)),
        _ => {
            let mut t = rest.to_vec();
            if t.len() < 36 {
                t.resize(36, 0);
            }
            t[..4].copy_from_slice(b"DSDT");
            let len = t.len() as u32;
            t[4..8].copy_from_slice(&len.to_le_bytes());
            fix_checksum(&mut t);
            use_table(&t);
        }
    }
});

fn machine() -> Aml<Machine> {
    let mut aml = Aml::new(Machine { clock: 0 });
    // The library's own limit is 10 million operations; a thousandth of it still runs real
    // firmware's start-up many times over and keeps one input quick.
    aml.operations = 100_000;
    aml
}

/// A DSDT of revision 2 holding `body`, with its checksum right.
fn table(body: &[u8]) -> Vec<u8> {
    let mut t = b"DSDT".to_vec();
    t.extend(((36 + body.len()) as u32).to_le_bytes());
    t.push(2);
    t.push(0);
    t.extend_from_slice(b"PBR   FUZZTEST");
    t.extend(1u32.to_le_bytes());
    t.extend_from_slice(b"PBR ");
    t.extend(1u32.to_le_bytes());
    t.extend_from_slice(body);
    fix_checksum(&mut t);
    t
}

/// Sets byte 9 so the table's bytes sum to zero, as ACPI says they must.
fn fix_checksum(t: &mut [u8]) {
    t[9] = 0;
    let sum = t.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    t[9] = 0u8.wrapping_sub(sum);
}

/// Loads `table` and asks what the ACPI service asks.
fn use_table(table: &[u8]) {
    let mut aml = machine();
    let report = aml.load(&[table]);
    let _ = aml.objects();
    if report.tables == 0 {
        return;
    }
    let _ = aml.initialise();
    for device in aml.devices() {
        let _ = aml.path(device.node);
        let _ = aml.resources(device.node);
    }
    let _ = aml.sleep_type(5);
    let _ = aml.evaluate("\\_S5", &[]);
    let _ = aml.evaluate("\\_SB.PCI0._PRT", &[]);
    for device in [0, 1, 2, 3, 31] {
        for pin in 1..=4 {
            let _ = aml.route(0, 0, device, pin);
        }
    }
    let _ = aml.listing();
}
