// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! What a class driver may ask of its interface through `pbr.usb` (note 0029, section 5).
//!
//! A class driver holds one capability, to one interface of one device, and the host driver
//! checks each request against that interface here. The point is that a hostile or broken
//! class driver can reach only its own interface: not the device's other interfaces, not
//! other devices, not the hubs. Kept apart from the host driver so that every case is tested
//! on the host.

use crate::desc::{Endpoint, EndpointKind, Interface, Recipient, RequestKind, Setup, request};

/// Why a request was refused: `pbr.usb`'s `NotAllowed` or `BadArgument`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not this interface's to ask.
    NotAllowed,
    /// A bad endpoint, length or request.
    BadArgument,
}

/// The most a control transfer through `pbr.usb` moves.
pub const MAX_CONTROL: usize = 4096;

/// Whether the class driver for `ifc` may send the control request `setup`, with `data` to
/// send (empty for a request that reads).
pub fn control(ifc: &Interface, setup: &Setup, data: &[u8]) -> Result<(), Refusal> {
    let len = usize::from(setup.length);
    if len > MAX_CONTROL {
        return Err(Refusal::BadArgument);
    }
    if !setup.is_in() && data.len() != len {
        return Err(Refusal::BadArgument);
    }
    let kind = setup.kind();
    if kind == RequestKind::Reserved {
        return Err(Refusal::NotAllowed);
    }
    // Standard requests that change the device or the interface, whoever they are said to be
    // for: some devices ignore the recipient of a `SET_ADDRESS`, so it is refused everywhere.
    if kind == RequestKind::Standard
        && matches!(
            setup.request,
            request::SET_ADDRESS
                | request::SET_CONFIGURATION
                | request::SET_INTERFACE
                | request::SET_DESCRIPTOR
        )
    {
        return Err(Refusal::NotAllowed);
    }
    let low = (setup.index & 0xFF) as u8;
    match setup.recipient() {
        // To the device as a whole, only reading, and only the standard requests: a class or
        // vendor request could reach a composite device's other interfaces.
        Recipient::Device => {
            let reads = kind == RequestKind::Standard
                && setup.is_in()
                && matches!(setup.request, request::GET_DESCRIPTOR | request::GET_STATUS);
            if reads { Ok(()) } else { Err(Refusal::NotAllowed) }
        }
        Recipient::Interface if low == ifc.number => Ok(()),
        Recipient::Endpoint if ifc.endpoints.iter().any(|e| e.address == low) => {
            // Clearing a halt goes through `clear_halt`, so that the host's side of the
            // endpoint (its data toggle) is reset with the device's.
            if kind == RequestKind::Standard && setup.request == request::CLEAR_FEATURE {
                Err(Refusal::NotAllowed)
            } else {
                Ok(())
            }
        }
        // Another interface's, an endpoint not its own, a hub's ports ("other"), or reserved.
        _ => Err(Refusal::NotAllowed),
    }
}

/// The endpoint `address` of `ifc`, if it is the interface's own, goes the way asked (`input`
/// for IN) and is of kind `kind`. Otherwise `BadArgument`.
pub fn endpoint(
    ifc: &Interface,
    address: u8,
    kind: EndpointKind,
    input: bool,
) -> Result<&Endpoint, Refusal> {
    ifc.endpoints
        .iter()
        .find(|e| e.address == address && e.kind == kind && e.is_in() == input)
        .ok_or(Refusal::BadArgument)
}

/// The endpoint `address` of `ifc`, of any kind but control, for `clear_halt`.
pub fn halt_endpoint(ifc: &Interface, address: u8) -> Result<&Endpoint, Refusal> {
    ifc.endpoints
        .iter()
        .find(|e| e.address == address && e.kind != EndpointKind::Control)
        .ok_or(Refusal::BadArgument)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desc::{DEVICE_TO_HOST, kind as dk};
    use alloc::vec;

    fn keyboard() -> Interface {
        Interface {
            number: 1,
            class: 3,
            subclass: 1,
            protocol: 1,
            endpoints: vec![
                Endpoint {
                    address: 0x81,
                    kind: EndpointKind::Interrupt,
                    max_packet: 8,
                    extra: 0,
                    interval: 10,
                },
                Endpoint {
                    address: 0x02,
                    kind: EndpointKind::Interrupt,
                    max_packet: 8,
                    extra: 0,
                    interval: 10,
                },
            ],
            start: 0,
            end: 0,
        }
    }

    fn setup(request_type: u8, request: u8, index: u16, length: u16) -> Setup {
        Setup { request_type, request, value: 0, index, length }
    }

    const STANDARD: u8 = 0x00;
    const CLASS: u8 = 0x20;
    const VENDOR: u8 = 0x40;
    const RESERVED: u8 = 0x60;
    const DEVICE: u8 = 0;
    const INTERFACE: u8 = 1;
    const ENDPOINT: u8 = 2;
    const OTHER: u8 = 3;

    #[test]
    fn the_device_as_a_whole_may_only_be_read() {
        let k = keyboard();
        let get = Setup::get_descriptor(dk::DEVICE, 0, 0, 18);
        assert_eq!(control(&k, &get, &[]), Ok(()));
        let status = setup(DEVICE_TO_HOST | DEVICE, request::GET_STATUS, 0, 2);
        assert_eq!(control(&k, &status, &[]), Ok(()));
        // Not changed, not even by a request that is otherwise harmless.
        for r in [request::SET_FEATURE, request::CLEAR_FEATURE, request::SET_ADDRESS] {
            assert_eq!(control(&k, &setup(DEVICE, r, 0, 0), &[]), Err(Refusal::NotAllowed));
        }
        assert_eq!(control(&k, &Setup::set_configuration(1), &[]), Err(Refusal::NotAllowed));
        // Class and vendor requests to the device could reach its other interfaces.
        for kind in [CLASS, VENDOR] {
            let s = setup(DEVICE_TO_HOST | kind | DEVICE, 1, 0, 8);
            assert_eq!(control(&k, &s, &[]), Err(Refusal::NotAllowed));
        }
        // A GET_DESCRIPTOR sent the wrong way round is not a read.
        let wrong = setup(DEVICE, request::GET_DESCRIPTOR, 0, 0);
        assert_eq!(control(&k, &wrong, &[]), Err(Refusal::NotAllowed));
    }

    #[test]
    fn its_own_interface_may_be_asked_anything_but_a_change_of_setting() {
        let k = keyboard();
        for kind in [STANDARD, CLASS, VENDOR] {
            let s = setup(DEVICE_TO_HOST | kind | INTERFACE, 1, 1, 64);
            assert_eq!(control(&k, &s, &[]), Ok(()), "kind {kind:#x}");
        }
        for kind in [CLASS, VENDOR] {
            // A class SET_IDLE (out, no data), and a SET_REPORT with its data. (As standard
            // requests, 9 is SET_CONFIGURATION, refused below.)
            let s = setup(kind | INTERFACE, 0x0A, 1, 0);
            assert_eq!(control(&k, &s, &[]), Ok(()));
            let s = setup(kind | INTERFACE, 0x09, 1, 1);
            assert_eq!(control(&k, &s, &[7]), Ok(()));
        }
        // The report descriptor: a standard GET_DESCRIPTOR to the interface.
        let s = setup(DEVICE_TO_HOST | INTERFACE, request::GET_DESCRIPTOR, 1, 63);
        assert_eq!(control(&k, &s, &[]), Ok(()));
        let s = setup(INTERFACE, request::SET_INTERFACE, 1, 0);
        assert_eq!(control(&k, &s, &[]), Err(Refusal::NotAllowed));
        // Requests that change the device are refused whatever the recipient says.
        for r in [request::SET_ADDRESS, request::SET_CONFIGURATION, request::SET_DESCRIPTOR] {
            assert_eq!(control(&k, &setup(INTERFACE, r, 1, 0), &[]), Err(Refusal::NotAllowed));
            assert_eq!(control(&k, &setup(ENDPOINT, r, 0x81, 0), &[]), Err(Refusal::NotAllowed));
        }
    }

    #[test]
    fn other_interfaces_endpoints_and_ports_are_not_its_own() {
        let k = keyboard();
        for kind in [STANDARD, CLASS, VENDOR] {
            // Interface 0 is another driver's; the high byte of the index doesn't count.
            let s = setup(DEVICE_TO_HOST | kind | INTERFACE, 1, 0, 8);
            assert_eq!(control(&k, &s, &[]), Err(Refusal::NotAllowed));
            let s = setup(DEVICE_TO_HOST | kind | INTERFACE, 1, 0x0101, 8);
            assert_eq!(control(&k, &s, &[]), Ok(()));
            // Endpoint 3 isn't the interface's, nor is endpoint 1 OUT, nor endpoint 0.
            for e in [0x03u16, 0x01, 0x00, 0x80] {
                let s = setup(DEVICE_TO_HOST | kind | ENDPOINT, request::GET_STATUS, e, 2);
                assert_eq!(control(&k, &s, &[]), Err(Refusal::NotAllowed), "endpoint {e:#x}");
            }
            // A hub's ports ("other"), and the reserved recipients.
            for r in [OTHER, 4, 31] {
                let s = setup(DEVICE_TO_HOST | kind | r, 0, 1, 4);
                assert_eq!(control(&k, &s, &[]), Err(Refusal::NotAllowed));
            }
        }
        // The reserved request kind.
        let s = setup(DEVICE_TO_HOST | RESERVED | INTERFACE, 1, 1, 8);
        assert_eq!(control(&k, &s, &[]), Err(Refusal::NotAllowed));
    }

    #[test]
    fn its_own_endpoints_may_be_asked_but_not_cleared_directly() {
        let k = keyboard();
        let s = setup(DEVICE_TO_HOST | ENDPOINT, request::GET_STATUS, 0x81, 2);
        assert_eq!(control(&k, &s, &[]), Ok(()));
        let s = setup(ENDPOINT, request::SET_FEATURE, 0x02, 0);
        assert_eq!(control(&k, &s, &[]), Ok(()));
        assert_eq!(control(&k, &Setup::clear_halt(0x81), &[]), Err(Refusal::NotAllowed));
        assert_eq!(halt_endpoint(&k, 0x81).map(|e| e.address), Ok(0x81));
        assert_eq!(halt_endpoint(&k, 0x82), Err(Refusal::BadArgument));
    }

    #[test]
    fn lengths_must_be_what_they_say() {
        let k = keyboard();
        let s = setup(DEVICE_TO_HOST | INTERFACE, 1, 1, 4097);
        assert_eq!(control(&k, &s, &[]), Err(Refusal::BadArgument));
        let s = setup(CLASS | INTERFACE, 9, 1, 2);
        assert_eq!(control(&k, &s, &[1]), Err(Refusal::BadArgument));
        assert_eq!(control(&k, &s, &[1, 2, 3]), Err(Refusal::BadArgument));
        assert_eq!(control(&k, &s, &[1, 2]), Ok(()));
    }

    #[test]
    fn endpoints_must_be_its_own_and_the_right_kind_and_way() {
        let k = keyboard();
        assert!(endpoint(&k, 0x81, EndpointKind::Interrupt, true).is_ok());
        assert!(endpoint(&k, 0x02, EndpointKind::Interrupt, false).is_ok());
        // Wrong way round, wrong kind, not its own.
        assert_eq!(endpoint(&k, 0x81, EndpointKind::Interrupt, false), Err(Refusal::BadArgument));
        assert_eq!(endpoint(&k, 0x81, EndpointKind::Bulk, true), Err(Refusal::BadArgument));
        assert_eq!(endpoint(&k, 0x83, EndpointKind::Interrupt, true), Err(Refusal::BadArgument));
        assert_eq!(endpoint(&k, 0x00, EndpointKind::Control, false), Err(Refusal::BadArgument));
    }
}
