// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! USB descriptors (`lib/usb`): what a device says about itself when plugged in. A device can
//! say anything, so every reader must answer without crashing, and a configuration it accepts
//! must describe interfaces that lie inside the bytes it came from.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pbr_usb::desc::{self, Configuration, DeviceDescriptor, HubDescriptor, PortStatus, Speed};

fuzz_target!(|data: &[u8]| {
    let Some((&which, b)) = data.split_first() else { return };
    let speed = [Speed::Low, Speed::Full, Speed::High][usize::from(which >> 4) % 3];
    match which % 7 {
        0 => {
            let _ = DeviceDescriptor::parse(b, speed);
        }
        1 => {
            let _ = desc::max_packet0(b, speed);
        }
        2 => {
            if let Ok(c) = Configuration::parse(b) {
                for i in &c.interfaces {
                    assert!(i.start <= i.end && i.end <= b.len(), "an interface outside its bytes");
                    for e in &i.endpoints {
                        let ms = e.interval_ms(speed);
                        assert!(ms.is_power_of_two() && ms <= 32);
                    }
                }
            }
        }
        3 => {
            let _ = desc::configuration_total(b);
        }
        4 => {
            let _ = HubDescriptor::parse(b);
        }
        5 => {
            let _ = PortStatus::parse(b);
        }
        _ => {
            let _ = desc::languages(b);
            let _ = desc::string(b);
        }
    }
});
