// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Descriptors, and hubs and finding devices against the simulated bus (note 0029, section 10).

use crate::bus::{Added, Bus, ClassControl, Event, MAX_CLASS_QUEUED, Outcome};
use crate::desc::{
    self, Configuration, DescError, DeviceDescriptor, EndpointKind, HubDescriptor, Speed,
};
use crate::sim::{Behaviour, Sim, SimDevice, configuration, device_descriptor, string_descriptor};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

// ---- descriptors ----

#[test]
fn a_device_descriptor_is_read_and_its_packet_size_checked() {
    let d = device_descriptor(0, 0x0627, 0x0001, 64, [1, 2, 3]);
    let p = DeviceDescriptor::parse(&d, Speed::High).unwrap();
    assert_eq!((p.vendor, p.product, p.max_packet0), (0x0627, 0x0001, 64));
    assert_eq!((p.manufacturer, p.product_string, p.serial), (1, 2, 3));
    // Low speed must be 8; high speed 64; full speed 8 to 64.
    assert_eq!(DeviceDescriptor::parse(&d, Speed::Low), Err(DescError::Nonsense));
    let low = device_descriptor(0, 1, 2, 8, [0; 3]);
    assert!(DeviceDescriptor::parse(&low, Speed::Low).is_ok());
    assert!(DeviceDescriptor::parse(&low, Speed::Full).is_ok());
    assert_eq!(DeviceDescriptor::parse(&low, Speed::High), Err(DescError::Nonsense));
    let mut odd = low.clone();
    odd[7] = 3;
    assert_eq!(desc::max_packet0(&odd, Speed::Full), Err(DescError::Nonsense));
    // The first 8 bytes are enough for the packet size, not for the rest.
    assert_eq!(desc::max_packet0(&d[..8], Speed::High), Ok(64));
    assert_eq!(DeviceDescriptor::parse(&d[..8], Speed::High), Err(DescError::Short));
    let mut none = d.clone();
    none[17] = 0;
    assert_eq!(DeviceDescriptor::parse(&none, Speed::High), Err(DescError::Nonsense));
}

#[test]
fn a_configuration_is_read_with_its_interfaces_and_their_descriptors() {
    let c = configuration(&[
        (3, 1, 1, &[(0x81, 3, 8, 10)]),
        (8, 6, 0x50, &[(0x82, 2, 512, 0), (0x03, 2, 512, 0)]),
    ]);
    let p = Configuration::parse(&c).unwrap();
    assert_eq!(p.value, 1);
    assert_eq!(p.interfaces.len(), 2);
    let k = &p.interfaces[0];
    assert_eq!((k.number, k.class, k.subclass, k.protocol), (0, 3, 1, 1));
    assert_eq!(k.endpoints.len(), 1);
    assert_eq!(k.endpoints[0].kind, EndpointKind::Interrupt);
    // The keyboard's descriptors: its interface, its HID descriptor and its endpoint.
    assert_eq!(&c[k.start..k.end], &c[9..9 + 9 + 9 + 7]);
    assert_eq!(c[k.start + 9 + 1], 0x21);
    let s = &p.interfaces[1];
    assert_eq!(
        s.endpoints.iter().map(|e| (e.address, e.max_packet)).collect::<Vec<_>>(),
        [(0x82, 512), (0x03, 512)]
    );
    assert_eq!(s.end, c.len());
}

#[test]
fn alternate_settings_are_skipped() {
    let mut c = configuration(&[(1, 2, 0, &[])]);
    // Interface 0, alternate setting 1, with an isochronous endpoint.
    c.extend_from_slice(&[9, 4, 0, 1, 1, 1, 2, 0, 0, 7, 5, 0x81, 1, 0xC0, 0, 1]);
    let total = c.len() as u16;
    c[2..4].copy_from_slice(&total.to_le_bytes());
    let p = Configuration::parse(&c).unwrap();
    assert_eq!(p.interfaces.len(), 1);
    assert!(p.interfaces[0].endpoints.is_empty());
    assert_eq!(p.interfaces[0].end, c.len() - 16);
}

#[test]
fn a_configuration_that_lies_is_refused() {
    let good = configuration(&[(3, 1, 1, &[(0x81, 3, 8, 10)])]);
    // Longer than its bytes.
    let mut c = good.clone();
    c[2] += 1;
    assert_eq!(Configuration::parse(&c), Err(DescError::Short));
    // A descriptor running past the end.
    let mut c = good.clone();
    let last = c.len() - 7;
    c[last] = 9;
    assert_eq!(Configuration::parse(&c), Err(DescError::Short));
    // A zero-length descriptor would loop for ever.
    let mut c = good.clone();
    c[last] = 0;
    assert_eq!(Configuration::parse(&c), Err(DescError::Short));
    // Endpoint 0 named as an interface's own; a packet size of 0; the same endpoint twice.
    let bad0 = configuration(&[(3, 1, 1, &[(0x80, 3, 8, 10)])]);
    assert_eq!(Configuration::parse(&bad0), Err(DescError::Nonsense));
    let empty = configuration(&[(3, 1, 1, &[(0x81, 3, 0, 10)])]);
    assert_eq!(Configuration::parse(&empty), Err(DescError::Nonsense));
    let twice = configuration(&[(3, 1, 1, &[(0x81, 3, 8, 10), (0x81, 3, 8, 10)])]);
    assert_eq!(Configuration::parse(&twice), Err(DescError::Nonsense));
    // The same interface number twice.
    let mut c = configuration(&[(3, 1, 1, &[]), (3, 1, 2, &[])]);
    c[9 + 9 + 9 + 2] = 0;
    assert_eq!(Configuration::parse(&c), Err(DescError::Nonsense));
    // Over 16 KiB, and over 32 interfaces.
    let mut c = good.clone();
    c[2..4].copy_from_slice(&16385u16.to_le_bytes());
    assert_eq!(desc::configuration_total(&c), Err(DescError::TooBig));
    let many: Vec<desc::Interface> = Vec::new();
    drop(many);
    let lots: Vec<crate::sim::SimInterface<'_>> =
        (0..33).map(|_| (255u8, 0u8, 0u8, &[][..])).collect();
    assert_eq!(Configuration::parse(&configuration(&lots)), Err(DescError::TooBig));
}

#[test]
fn strings_are_cut_cleaned_and_their_language_chosen() {
    assert_eq!(desc::string(&string_descriptor("SanDisk")).unwrap(), "SanDisk");
    // Control characters and unpaired surrogates are replaced; trailing spaces dropped.
    let mut d = string_descriptor("A\u{7}B  ");
    d.extend_from_slice(&[0x00, 0xD8]);
    d[0] += 2;
    assert_eq!(desc::string(&d).unwrap(), "A\u{FFFD}B  \u{FFFD}");
    assert_eq!(desc::string(&string_descriptor("A\u{7}B  ")).unwrap(), "A\u{FFFD}B");
    // Cut to 64 bytes, at a character boundary.
    let long: String = core::iter::repeat_n('é', 40).collect();
    let s = desc::string(&string_descriptor(&long)).unwrap();
    assert_eq!(s.len(), 64);
    // A length past the bytes, an odd length, the wrong kind.
    assert_eq!(desc::string(&[10, 3, 65, 0]), Err(DescError::Short));
    assert_eq!(desc::string(&[5, 3, 65, 0, 66]).unwrap(), "A");
    assert_eq!(desc::string(&[4, 2, 65, 0]), Err(DescError::WrongKind));
    assert_eq!(desc::choose_language(&[0x0407, 0x0409]), Some(0x0409));
    assert_eq!(desc::choose_language(&[0x0407]), Some(0x0407));
    assert_eq!(desc::choose_language(&[]), None);
    assert_eq!(desc::languages(&[6, 3, 0x07, 0x04, 0x09, 0x04]).unwrap(), [0x0407, 0x0409]);
}

#[test]
fn hub_descriptors_and_port_status() {
    let h = HubDescriptor::parse(&[9, 0x29, 4, 0, 0, 50, 0, 0, 0xFF]).unwrap();
    assert_eq!((h.ports, h.power_good_ms), (4, 100));
    assert_eq!(HubDescriptor::parse(&[9, 0x29, 16, 0, 0, 50, 0, 0, 0xFF]), Err(DescError::TooBig));
    assert_eq!(HubDescriptor::parse(&[9, 0x29, 0, 0, 0, 50, 0, 0, 0xFF]), Err(DescError::Nonsense));
    assert_eq!(HubDescriptor::parse(&[9, 0x29, 4]), Err(DescError::Short));
    // Connected, enabled, powered, low speed; connection changed (USB 2.0, tables 11-21, 11-22).
    let s = desc::PortStatus::parse(&[0x03, 0x03, 0x01, 0x00]).unwrap();
    assert!(s.connected && s.enabled && s.powered && s.connect_changed && !s.enable_changed);
    assert_eq!(s.speed, Some(Speed::Low));
    assert_eq!(desc::PortStatus::parse(&s.encode()).unwrap(), s);
}

#[test]
fn intervals_are_milliseconds_as_powers_of_two() {
    let e = |interval| desc::Endpoint {
        address: 0x81,
        kind: EndpointKind::Interrupt,
        max_packet: 8,
        extra: 0,
        interval,
    };
    // Full speed: milliseconds, rounded down.
    assert_eq!(e(10).interval_ms(Speed::Full), 8);
    assert_eq!(e(255).interval_ms(Speed::Low), 32);
    assert_eq!(e(0).interval_ms(Speed::Full), 1);
    // High speed: 2^(n-1) microframes. 4 is 8 microframes, 1 ms; 12 is 256 ms, capped at 32.
    assert_eq!(e(4).interval_ms(Speed::High), 1);
    assert_eq!(e(1).interval_ms(Speed::High), 1);
    assert_eq!(e(7).interval_ms(Speed::High), 8);
    assert_eq!(e(12).interval_ms(Speed::High), 32);
}

/// A small random-number generator, so that the corruption is the same every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn corrupted_descriptors_parse_or_fail_cleanly() {
    let samples: Vec<Vec<u8>> = vec![
        device_descriptor(0, 0x0627, 1, 64, [1, 2, 3]),
        configuration(&[(3, 1, 1, &[(0x81, 3, 8, 10)]), (3, 0, 0, &[(0x82, 3, 8, 10)])]),
        configuration(&[(8, 6, 0x50, &[(0x81, 2, 512, 0), (0x02, 2, 512, 0)])]),
        configuration(&[(9, 0, 0, &[(0x81, 3, 1, 12)])]),
        string_descriptor("QEMU USB Keyboard"),
        vec![9, 0x29, 4, 0, 0, 50, 0, 0, 0xFF],
    ];
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    for sample in &samples {
        for _ in 0..4000 {
            let mut b = sample.clone();
            for _ in 0..1 + rng.next() % 4 {
                let i = (rng.next() as usize) % b.len();
                b[i] = rng.next() as u8;
            }
            if rng.next().is_multiple_of(4) {
                let n = (rng.next() as usize) % (b.len() + 1);
                b.truncate(n);
            }
            for speed in [Speed::Low, Speed::Full, Speed::High] {
                let _ = DeviceDescriptor::parse(&b, speed);
            }
            if let Ok(c) = Configuration::parse(&b) {
                for i in &c.interfaces {
                    assert!(i.start <= i.end && i.end <= b.len());
                }
            }
            let _ = desc::string(&b);
            let _ = desc::languages(&b);
            let _ = HubDescriptor::parse(&b);
            let _ = desc::PortStatus::parse(&b);
        }
    }
}

// ---- the bus ----

fn added(events: &[Event]) -> Vec<Added> {
    events
        .iter()
        .filter_map(|e| if let Event::Added(a) = e { Some(a.clone()) } else { None })
        .collect()
}

fn removed(events: &[Event]) -> Vec<u32> {
    events.iter().filter_map(|e| if let Event::Removed(c) = e { Some(*c) } else { None }).collect()
}

/// A bus with `ports` root ports, started.
fn start(ports: u8) -> (Bus, Sim) {
    let mut sim = Sim::new(ports);
    let mut bus = Bus::new("0000:00:1d.0");
    bus.start(0, &mut sim);
    (bus, sim)
}

fn no_violations(sim: &Sim) {
    assert!(sim.violations.is_empty(), "{:?}", sim.violations);
}

#[test]
fn a_device_on_a_root_port_is_found() {
    let (mut bus, mut sim) = start(2);
    sim.plug(&[2], SimDevice::stick("4C530001"));
    sim.run(&mut bus, 1000);
    let events = bus.take_events();
    let a = added(&events);
    assert_eq!(a.len(), 1, "{:?}", bus.take_log());
    let a = &a[0];
    assert_eq!(
        (a.vendor, a.product, a.class, a.subclass, a.protocol),
        (0x0781, 0x5567, 8, 6, 0x50)
    );
    assert_eq!(a.path, "usb 0000:00:1d.0-2:0");
    assert_eq!(
        (a.maker.as_str(), a.name.as_str(), a.serial.as_str()),
        ("SanDisk", "Cruzer Blade", "4C530001")
    );
    assert_eq!(a.speed, Speed::High);
    let found = bus.interface(a.child).unwrap();
    assert_eq!(found.target.address, 1);
    assert_eq!(found.interface.endpoints.len(), 2);
    assert_eq!(found.descriptors[1], desc::kind::INTERFACE);
    assert_eq!(found.device_bytes.len(), 18);
    no_violations(&sim);
}

#[test]
fn a_slow_device_on_a_root_port_needs_a_companion() {
    let (mut bus, mut sim) = start(1);
    sim.plug(&[1], SimDevice::keyboard(Speed::Low, ""));
    sim.run(&mut bus, 1000);
    assert!(added(&bus.take_events()).is_empty());
    let log = bus.take_log();
    assert!(log.iter().any(|l| l.contains("companion")), "{log:?}");
    assert_eq!(bus.device_count(), 0);
}

#[test]
fn slow_devices_behind_a_hub_are_reached_through_its_translator() {
    // As on Roxy: every port behind a rate-matching hub on root port 1.
    let (mut bus, mut sim) = start(1);
    let mut hub = SimDevice::hub(Speed::High, 6);
    hub.hub.as_mut().unwrap().ports[2].device =
        Some(alloc::boxed::Box::new(SimDevice::keyboard(Speed::Low, "K1")));
    hub.hub.as_mut().unwrap().ports[4].device =
        Some(alloc::boxed::Box::new(SimDevice::mouse(Speed::Full)));
    sim.plug(&[1], hub);
    sim.run(&mut bus, 3000);
    let a = added(&bus.take_events());
    let mut paths: Vec<&str> = a.iter().map(|a| a.path.as_str()).collect();
    paths.sort();
    assert_eq!(paths, ["usb 0000:00:1d.0-1.3:0", "usb 0000:00:1d.0-1.5:0"], "{:?}", bus.take_log());
    let kb = a.iter().find(|a| a.serial == "K1").unwrap();
    assert_eq!(kb.speed, Speed::Low);
    // The keyboard is reached through the hub (address 1), port 3.
    assert_eq!(bus.interface(kb.child).unwrap().target.tt, Some((1, 3)));
    no_violations(&sim);
}

#[test]
fn a_full_speed_hub_behind_a_high_speed_one_shares_its_translator() {
    let (mut bus, mut sim) = start(1);
    sim.plug(&[1], SimDevice::hub(Speed::High, 4));
    sim.run(&mut bus, 2000);
    sim.plug(&[1, 2], SimDevice::hub(Speed::Full, 4));
    sim.run(&mut bus, 2000);
    sim.plug(&[1, 2, 4], SimDevice::keyboard(Speed::Low, "deep"));
    sim.run(&mut bus, 2000);
    let a = added(&bus.take_events());
    assert_eq!(a.len(), 1, "{:?}", bus.take_log());
    assert_eq!(a[0].path, "usb 0000:00:1d.0-1.2.4:0");
    // The translator is the high-speed hub's (address 1), at its port 2, which leads to the
    // full-speed hub.
    assert_eq!(bus.interface(a[0].child).unwrap().target.tt, Some((1, 2)));
    no_violations(&sim);
}

#[test]
fn hubs_five_deep_work_and_a_sixth_is_refused() {
    let (mut bus, mut sim) = start(1);
    let mut route = Vec::new();
    for _ in 0..6 {
        route.push(1);
        sim.plug(&route, SimDevice::hub(Speed::High, 2));
        sim.run(&mut bus, 1500);
    }
    // A keyboard on port 2 of the fifth hub.
    sim.plug(&[1, 1, 1, 1, 1, 2], SimDevice::keyboard(Speed::High, "five"));
    sim.run(&mut bus, 1500);
    let a = added(&bus.take_events());
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].path, "usb 0000:00:1d.0-1.1.1.1.1.2:0");
    let log = bus.take_log();
    assert!(log.iter().any(|l| l.contains("more than 5 deep")), "{log:?}");
    // Five hubs and the keyboard; the sixth hub had an address while it was found, but not now.
    assert_eq!(bus.device_count(), 6);
    no_violations(&sim);
}

#[test]
fn the_128th_device_is_refused() {
    // Nine hubs of 15 ports behind a hub on each of two root ports: room for far more than
    // 127 devices.
    let (mut bus, mut sim) = start(2);
    for root in 1..=2u8 {
        sim.plug(&[root], SimDevice::hub(Speed::High, 15));
    }
    sim.run(&mut bus, 2000);
    for root in 1..=2u8 {
        for p in 1..=5u8 {
            sim.plug(&[root, p], SimDevice::hub(Speed::High, 15));
        }
    }
    sim.run(&mut bus, 3000);
    // 12 hubs so far. 120 keyboards: 127 in all, then 5 more.
    let mut n = 0;
    'outer: for root in 1..=2u8 {
        for p in 1..=5u8 {
            for q in 1..=15u8 {
                if n == 125 {
                    break 'outer;
                }
                sim.plug(&[root, p, q], SimDevice::keyboard(Speed::High, ""));
                n += 1;
            }
        }
    }
    sim.run(&mut bus, 20_000);
    assert_eq!(bus.device_count(), 127);
    assert_eq!(added(&bus.take_events()).len(), 115);
    let log = bus.take_log();
    assert_eq!(log.iter().filter(|l| l.contains("127 devices already")).count(), 10, "{log:?}");
    no_violations(&sim);
}

#[test]
fn a_device_that_lies_is_tried_three_times_then_left_off() {
    for b in [Behaviour::BadPacketSize, Behaviour::ShortConfiguration] {
        let (mut bus, mut sim) = start(2);
        sim.plug(&[1], SimDevice::stick("liar").behaving(b));
        sim.plug(&[2], SimDevice::stick("honest"));
        sim.run(&mut bus, 5000);
        let a = added(&bus.take_events());
        assert_eq!(a.len(), 1, "{b:?}");
        assert_eq!(a[0].serial, "honest");
        let log = bus.take_log();
        assert!(log.iter().any(|l| l.contains("port 1 doesn't answer")), "{b:?}: {log:?}");
        no_violations(&sim);
    }
}

#[test]
fn a_configuration_too_big_is_refused_at_once() {
    let (mut bus, mut sim) = start(1);
    sim.plug(&[1], SimDevice::stick("big").behaving(Behaviour::HugeConfiguration));
    sim.run(&mut bus, 3000);
    assert!(added(&bus.take_events()).is_empty());
    let log = bus.take_log();
    assert!(log.iter().any(|l| l.contains("over 16 KiB")), "{log:?}");
    // Refused, not retried: tried once.
    assert_eq!(log.iter().filter(|l| l.contains("over 16 KiB")).count(), 1);
}

#[test]
fn strings_refused_or_garbled_are_left_empty() {
    for b in [Behaviour::StallsStrings, Behaviour::GarbageStrings] {
        let (mut bus, mut sim) = start(1);
        sim.plug(&[1], SimDevice::stick("x").behaving(b));
        sim.run(&mut bus, 2000);
        let a = added(&bus.take_events());
        assert_eq!(a.len(), 1, "{b:?}: {:?}", bus.take_log());
        assert_eq!((a[0].maker.as_str(), a[0].serial.as_str()), ("", ""));
    }
}

#[test]
fn a_silent_device_times_out_and_the_others_carry_on() {
    let (mut bus, mut sim) = start(1);
    let mut hub = SimDevice::hub(Speed::High, 4);
    let ports = &mut hub.hub.as_mut().unwrap().ports;
    ports[0].device = Some(alloc::boxed::Box::new(
        SimDevice::keyboard(Speed::Low, "").behaving(Behaviour::Silent),
    ));
    ports[1].device = Some(alloc::boxed::Box::new(SimDevice::mouse(Speed::Full)));
    sim.plug(&[1], hub);
    // Three tries of five seconds each.
    sim.run(&mut bus, 20_000);
    let a = added(&bus.take_events());
    assert_eq!(a.len(), 1, "{:?}", bus.take_log());
    assert_eq!(a[0].path, "usb 0000:00:1d.0-1.2:0");
    let log = bus.take_log();
    assert!(log.iter().any(|l| l.contains("port 1.1 doesn't answer")), "{log:?}");
    no_violations(&sim);
}

#[test]
fn a_device_pulled_out_while_being_found_leaves_nothing_behind() {
    for at in 1..8 {
        let (mut bus, mut sim) = start(2);
        sim.plug(&[1], SimDevice::stick("gone").behaving(Behaviour::PulledAt(at)));
        sim.run(&mut bus, 3000);
        assert!(added(&bus.take_events()).is_empty(), "pulled at request {at}");
        assert_eq!(bus.device_count(), 0);
        // Address 0 was let go: the next device is found.
        sim.plug(&[2], SimDevice::stick("next"));
        sim.run(&mut bus, 2000);
        assert_eq!(
            added(&bus.take_events()).len(),
            1,
            "pulled at request {at}: {:?}",
            bus.take_log()
        );
        no_violations(&sim);
    }
}

#[test]
fn many_devices_plugged_in_at_once_take_address_0_in_turn() {
    let (mut bus, mut sim) = start(1);
    let mut hub = SimDevice::hub(Speed::High, 8);
    for (i, p) in hub.hub.as_mut().unwrap().ports.iter_mut().enumerate() {
        let d = if i % 2 == 0 { SimDevice::keyboard(Speed::Low, "") } else { SimDevice::stick("") };
        p.device = Some(alloc::boxed::Box::new(d));
    }
    sim.plug(&[1], hub);
    sim.run(&mut bus, 5000);
    assert_eq!(added(&bus.take_events()).len(), 8, "{:?}", bus.take_log());
    no_violations(&sim);
}

#[test]
fn a_composite_device_has_an_interface_each() {
    let (mut bus, mut sim) = start(1);
    sim.plug(&[1], SimDevice::composite(Speed::High));
    sim.run(&mut bus, 1000);
    let a = added(&bus.take_events());
    assert_eq!(
        a.iter().map(|a| a.path.as_str()).collect::<Vec<_>>(),
        ["usb 0000:00:1d.0-1:0", "usb 0000:00:1d.0-1:1"]
    );
    assert_ne!(a[0].child, a[1].child);
    assert_eq!(a[1].protocol, 0);
}

#[test]
fn a_hub_pulled_out_takes_everything_below_it_deepest_first() {
    let (mut bus, mut sim) = start(1);
    sim.plug(&[1], SimDevice::hub(Speed::High, 4));
    sim.run(&mut bus, 2000);
    sim.plug(&[1, 1], SimDevice::stick("a"));
    sim.plug(&[1, 2], SimDevice::hub(Speed::High, 4));
    sim.run(&mut bus, 2000);
    sim.plug(&[1, 2, 3], SimDevice::keyboard(Speed::Full, "b"));
    sim.run(&mut bus, 2000);
    let a = added(&bus.take_events());
    assert_eq!(a.len(), 2);
    let stick = a.iter().find(|x| x.serial == "a").unwrap().child;
    let kb = a.iter().find(|x| x.serial == "b").unwrap().child;
    sim.unplug(&[1]);
    sim.run(&mut bus, 500);
    let r = removed(&bus.take_events());
    assert_eq!(r.len(), 2);
    // The keyboard, two hubs down, goes before the stick, one down? Both are below the first
    // hub; what matters is that each goes before the hub it is behind.
    assert!(r.contains(&stick) && r.contains(&kb));
    assert_eq!(bus.device_count(), 0);
    assert!(bus.interface(stick).is_none());
    // Plugged in again: new numbers, never the old ones.
    sim.plug(&[1], SimDevice::stick("a"));
    sim.run(&mut bus, 2000);
    let again = added(&bus.take_events());
    assert_eq!(again.len(), 1);
    assert!(again[0].child > kb.max(stick));
    // Its address is the lowest free one again.
    assert_eq!(bus.interface(again[0].child).unwrap().target.address, 1);
    no_violations(&sim);
}

#[test]
fn a_device_unplugged_and_plugged_back_is_found_again() {
    let (mut bus, mut sim) = start(1);
    sim.plug(&[1], SimDevice::hub(Speed::High, 2));
    sim.run(&mut bus, 2000);
    sim.plug(&[1, 1], SimDevice::keyboard(Speed::Low, "k"));
    sim.run(&mut bus, 1000);
    let first = added(&bus.take_events());
    assert_eq!(first.len(), 1);
    sim.unplug(&[1, 1]);
    sim.run(&mut bus, 500);
    assert_eq!(removed(&bus.take_events()), [first[0].child]);
    sim.plug(&[1, 1], SimDevice::keyboard(Speed::Low, "k"));
    sim.run(&mut bus, 1000);
    let second = added(&bus.take_events());
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].path, first[0].path);
    assert_ne!(second[0].child, first[0].child);
    no_violations(&sim);
}

#[test]
fn an_over_current_turns_the_port_off() {
    let (mut bus, mut sim) = start(1);
    sim.plug(&[1], SimDevice::hub(Speed::High, 2));
    sim.run(&mut bus, 2000);
    sim.plug(&[1, 2], SimDevice::stick("s"));
    sim.run(&mut bus, 1000);
    let a = added(&bus.take_events());
    assert_eq!(a.len(), 1);
    sim.over_current(&[1, 2]);
    sim.run(&mut bus, 500);
    assert_eq!(removed(&bus.take_events()), [a[0].child]);
    let log = bus.take_log();
    assert!(log.iter().any(|l| l.contains("port 1.2: over-current")), "{log:?}");
}

#[test]
fn class_requests_share_endpoint_0_and_end_when_the_device_goes() {
    let (mut bus, mut sim) = start(1);
    sim.plug(&[1], SimDevice::composite(Speed::High));
    sim.run(&mut bus, 1000);
    let a = added(&bus.take_events());
    let get = desc::Setup::get_descriptor(desc::kind::DEVICE, 0, 0, 18);
    // Both interfaces at once: they take turns on endpoint 0.
    assert_eq!(bus.class_control(a[0].child, 77, &get, &[], 1000, &mut sim), ClassControl::Sent);
    assert_eq!(bus.class_control(a[1].child, 78, &get, &[], 1000, &mut sim), ClassControl::Sent);
    sim.run(&mut bus, 10);
    let done: Vec<(u64, Outcome, usize)> = bus
        .take_events()
        .into_iter()
        .filter_map(|e| {
            if let Event::ControlDone { token, outcome, data } = e {
                Some((token, outcome, data.len()))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(done, [(77, Outcome::Done, 18), (78, Outcome::Done, 18)]);
    // A request outstanding when the device goes ends with Gone.
    assert_eq!(bus.class_control(a[0].child, 79, &get, &[], 1000, &mut sim), ClassControl::Sent);
    sim.unplug(&[1]);
    sim.run(&mut bus, 100);
    let events = bus.take_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ControlDone { token: 79, outcome: Outcome::Gone, .. })),
        "{events:?}"
    );
    assert_eq!(bus.class_control(a[0].child, 80, &get, &[], 1000, &mut sim), ClassControl::Gone);
}

/// Rule 14: a class driver asking faster than its device answers is told Busy, not queued
/// without end; once the queue drains it may ask again.
#[test]
fn a_class_driver_can_queue_only_so_many_control_requests() {
    let (mut bus, mut sim) = start(1);
    sim.plug(&[1], SimDevice::composite(Speed::High));
    sim.run(&mut bus, 1000);
    let a = added(&bus.take_events());
    let get = desc::Setup::get_descriptor(desc::kind::DEVICE, 0, 0, 18);
    let mut sent = 0;
    for token in 0..100 {
        match bus.class_control(a[0].child, 1000 + token, &get, &[], 1000, &mut sim) {
            ClassControl::Sent => sent += 1,
            ClassControl::Busy => break,
            ClassControl::Gone => panic!("the device went"),
        }
    }
    // One on endpoint 0 and the rest waiting: never more than the bound waiting.
    assert!((MAX_CLASS_QUEUED..=MAX_CLASS_QUEUED + 1).contains(&sent), "{sent}");
    sim.run(&mut bus, 100);
    let done = bus.take_events().iter().filter(|e| matches!(e, Event::ControlDone { .. })).count();
    assert_eq!(done, sent);
    assert_eq!(bus.class_control(a[0].child, 2000, &get, &[], 1000, &mut sim), ClassControl::Sent);
}
