// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! EHCI's registers and the structures it reads from memory (EHCI 1.0, sections 2 and 3), and
//! how they are encoded (note 0029, section 3).
//!
//! An EHCI controller works from lists in memory, which it reads and writes by DMA. A
//! **queue head** (QH) stands for one endpoint of one device; hanging from it is a chain of
//! **transfer descriptors** (qTDs), each describing up to 20 KiB of one transfer: which way, how
//! many bytes, and the physical pages to move them to or from. The controller copies the qTD
//! it is working on into the QH's *overlay* and writes the results back into the qTD.
//!
//! Everything here is plain numbers, built and read as 32-bit words, so that the host tests
//! can check each field against the specification. Addresses are 32-bit: the driver's DMA
//! memory is below 4 GiB (`dma 1M low`), so the high halves (`CTRLDSSEGMENT` and the 64-bit
//! structures' extra words) are always zero.

use crate::desc::Speed;

/// The capability registers, at the start of the BAR.
pub mod cap {
    /// The capability registers' length (bits 0 to 7) and the version (16 to 31).
    pub const CAPLENGTH: usize = 0x00;
    /// Structural parameters: the number of ports, companion controllers.
    pub const HCSPARAMS: usize = 0x04;
    /// Capability parameters: 64-bit addressing, the extended capabilities' offset.
    pub const HCCPARAMS: usize = 0x08;

    /// HCSPARAMS: how many root ports (bits 0 to 3).
    pub fn ports(hcsparams: u32) -> u8 {
        (hcsparams & 0xF) as u8
    }
    /// HCSPARAMS: whether the driver must power the ports itself (bit 4).
    pub fn port_power_control(hcsparams: u32) -> bool {
        hcsparams & (1 << 4) != 0
    }
    /// HCSPARAMS: how many companion controllers (bits 12 to 15).
    pub fn companions(hcsparams: u32) -> u8 {
        ((hcsparams >> 12) & 0xF) as u8
    }
    /// HCCPARAMS: the controller uses 64-bit structures (bit 0).
    pub fn addresses_64(hccparams: u32) -> bool {
        hccparams & 1 != 0
    }
    /// HCCPARAMS: where in configuration space the extended capabilities start (`EECP`,
    /// bits 8 to 15); 0 if there are none.
    pub fn eecp(hccparams: u32) -> u8 {
        ((hccparams >> 8) & 0xFF) as u8
    }
}

/// The operational registers, at `CAPLENGTH` from the start of the BAR.
pub mod op {
    #![allow(missing_docs)] // named as the EHCI specification names them
    pub const USBCMD: usize = 0x00;
    pub const USBSTS: usize = 0x04;
    pub const USBINTR: usize = 0x08;
    pub const FRINDEX: usize = 0x0C;
    pub const CTRLDSSEGMENT: usize = 0x10;
    pub const PERIODICLISTBASE: usize = 0x14;
    pub const ASYNCLISTADDR: usize = 0x18;
    pub const CONFIGFLAG: usize = 0x40;
    /// Port *n*'s status and control register (ports are numbered from 1).
    pub fn portsc(port: u8) -> usize {
        0x44 + 4 * (usize::from(port) - 1)
    }

    /// USBCMD: run (1) or stop (0).
    pub const CMD_RUN: u32 = 1 << 0;
    /// USBCMD: reset the controller; it clears the bit when done.
    pub const CMD_RESET: u32 = 1 << 1;
    /// USBCMD: the periodic schedule is on.
    pub const CMD_PERIODIC: u32 = 1 << 4;
    /// USBCMD: the asynchronous schedule is on.
    pub const CMD_ASYNC: u32 = 1 << 5;
    /// USBCMD: ring the "async advance" doorbell.
    pub const CMD_DOORBELL: u32 = 1 << 6;
    /// USBCMD: interrupt threshold of one microframe (bits 16 to 23).
    pub const CMD_ITC_1: u32 = 1 << 16;

    /// USBSTS: a transfer with "interrupt on complete" finished, or a short packet.
    pub const STS_USBINT: u32 = 1 << 0;
    /// USBSTS: a transfer ended in an error.
    pub const STS_ERROR: u32 = 1 << 1;
    /// USBSTS: a root port changed.
    pub const STS_PORT_CHANGE: u32 = 1 << 2;
    /// USBSTS: the frame list wrapped round.
    pub const STS_FRAME_ROLLOVER: u32 = 1 << 3;
    /// USBSTS: the controller couldn't reach memory, and has stopped.
    pub const STS_HOST_ERROR: u32 = 1 << 4;
    /// USBSTS: the doorbell has been answered.
    pub const STS_DOORBELL: u32 = 1 << 5;
    /// USBSTS: the controller has halted.
    pub const STS_HALTED: u32 = 1 << 12;
    /// USBSTS: the schedules' states, as the controller sees them.
    pub const STS_PERIODIC: u32 = 1 << 14;
    pub const STS_ASYNC: u32 = 1 << 15;
    /// The status bits that are cleared by writing them back.
    pub const STS_ACK: u32 = 0x3F;

    /// PORTSC bits.
    pub const PORT_CONNECT: u32 = 1 << 0;
    pub const PORT_CONNECT_CHANGE: u32 = 1 << 1;
    pub const PORT_ENABLED: u32 = 1 << 2;
    pub const PORT_ENABLE_CHANGE: u32 = 1 << 3;
    pub const PORT_OVER_CURRENT: u32 = 1 << 4;
    pub const PORT_OVER_CURRENT_CHANGE: u32 = 1 << 5;
    pub const PORT_RESET: u32 = 1 << 8;
    pub const PORT_POWER: u32 = 1 << 12;
    pub const PORT_OWNER: u32 = 1 << 13;
    /// The bits cleared by writing a 1: writing PORTSC back as read would clear them by mistake.
    pub const PORT_CHANGES: u32 =
        PORT_CONNECT_CHANGE | PORT_ENABLE_CHANGE | PORT_OVER_CURRENT_CHANGE;
}

/// The legacy-support registers, in PCI configuration space at `EECP` (EHCI 1.0, section 5.1):
/// where the firmware and the system hand the controller over (note 0029, section 2).
pub mod legacy {
    /// The capability's ID, in bits 0 to 7 of `USBLEGSUP`.
    pub const CAPABILITY_ID: u32 = 1;
    /// USBLEGSUP: the firmware owns the controller.
    pub const BIOS_OWNED: u32 = 1 << 16;
    /// USBLEGSUP: the system wants it.
    pub const OS_OWNED: u32 = 1 << 24;
    /// The register after USBLEGSUP, `USBLEGCTLSTS`: the firmware's system-management
    /// interrupts. Writing 0 to its low half turns them all off; the high half's status bits
    /// are cleared by writing them back.
    pub const CONTROL_OFFSET: u16 = 4;
    /// USBLEGCTLSTS's status bits (29 to 31 and 16 to 21), cleared by writing 1s.
    pub const CONTROL_STATUS: u32 = 0xE03F_0000;
}

/// The "terminate" bit of a link pointer: no next.
pub const TERMINATE: u32 = 1;
/// A link pointer's type field (bits 1 and 2): the next is a queue head.
pub const LINK_QH: u32 = 1 << 1;

/// A link to a queue head at bus address `bus`.
pub fn qh_link(bus: u32) -> u32 {
    debug_assert!(bus.is_multiple_of(32));
    bus | LINK_QH
}

/// What a qTD moves: its PID code (EHCI 1.0, section 3.5.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pid {
    /// Host to device.
    Out = 0,
    /// Device to host.
    In = 1,
    /// A setup packet.
    Setup = 2,
}

/// The qTD token's status bits (bits 0 to 7).
pub mod status {
    #![allow(missing_docs)] // named as the EHCI specification names them
    pub const ACTIVE: u32 = 1 << 7;
    pub const HALTED: u32 = 1 << 6;
    pub const BUFFER_ERROR: u32 = 1 << 5;
    pub const BABBLE: u32 = 1 << 4;
    pub const TRANSACTION_ERROR: u32 = 1 << 3;
    pub const MISSED_MICROFRAME: u32 = 1 << 2;
    pub const SPLIT_STATE: u32 = 1 << 1;
}

/// The token's other fields.
const TOKEN_PID_SHIFT: u32 = 8;
/// Three tries before the controller gives up on a transaction ("CERR").
const TOKEN_TRIES: u32 = 3 << 10;
const TOKEN_IOC: u32 = 1 << 15;
const TOKEN_BYTES_SHIFT: u32 = 16;
const TOKEN_BYTES_MASK: u32 = 0x7FFF;
const TOKEN_TOGGLE: u32 = 1 << 31;

/// The most one qTD moves: five pages, when the buffer starts on a page boundary.
pub const QTD_MAX: usize = 5 * 4096;
/// A qTD's size in words (8; the 64-bit form has 5 more, which stay zero).
pub const QTD_WORDS: usize = 13;
/// A queue head's size in words (12; the 64-bit form has 5 more).
pub const QH_WORDS: usize = 17;

/// A qTD, as words to write to memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Qtd(pub [u32; QTD_WORDS]);

impl Qtd {
    /// A transfer descriptor moving `bytes` bytes from the pages whose bus addresses are
    /// `pages` (each 4 KiB aligned, at most five; the data starts at the first's beginning).
    /// `next` and `alternate` are the bus addresses of the qTDs to go to after it, and after a
    /// short packet; `None` ends the chain. `toggle` is the data toggle to start with (only
    /// used where the queue head says so: control endpoints). `interrupt` asks for an
    /// interrupt when it completes.
    pub fn new(
        pid: Pid,
        bytes: usize,
        pages: &[u32],
        next: Option<u32>,
        alternate: Option<u32>,
        toggle: bool,
        interrupt: bool,
    ) -> Qtd {
        debug_assert!(bytes <= QTD_MAX && pages.len() <= 5);
        let mut w = [0u32; QTD_WORDS];
        w[0] = next.unwrap_or(TERMINATE);
        w[1] = alternate.unwrap_or(TERMINATE);
        w[2] = status::ACTIVE
            | (pid as u32) << TOKEN_PID_SHIFT
            | TOKEN_TRIES
            | if interrupt { TOKEN_IOC } else { 0 }
            | (bytes as u32 & TOKEN_BYTES_MASK) << TOKEN_BYTES_SHIFT
            | if toggle { TOKEN_TOGGLE } else { 0 };
        for (i, p) in pages.iter().enumerate() {
            debug_assert!(p.is_multiple_of(4096));
            w[3 + i] = *p;
        }
        Qtd(w)
    }

    /// A qTD that is never active: where the controller is sent after a short packet, so that
    /// it stops there instead of going on to the rest of the transfer.
    pub fn stop() -> Qtd {
        let mut w = [0u32; QTD_WORDS];
        w[0] = TERMINATE;
        w[1] = TERMINATE;
        Qtd(w)
    }
}

/// What the controller wrote back in a qTD's token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finished {
    /// Still to do (or being done).
    Active,
    /// Done; this many bytes weren't moved (a short packet, for IN).
    Done {
        /// The bytes not moved.
        left: usize,
    },
    /// The endpoint stalled: the device refused.
    Stalled,
    /// The device sent more than asked for.
    Babble,
    /// Three bus errors in a row (no answer, a bad checksum).
    BusError,
    /// The controller couldn't keep up with the data.
    BufferError,
}

/// Reads a qTD's token back. `asked` is how many bytes it was asked to move: a controller that
/// says fewer were left than nought, or more than asked, is wrong, and the transfer fails as a
/// device error (note 0029, section 3).
pub fn finished(token: u32, asked: usize) -> Finished {
    if token & status::ACTIVE != 0 {
        return Finished::Active;
    }
    let left = ((token >> TOKEN_BYTES_SHIFT) & TOKEN_BYTES_MASK) as usize;
    if token & status::HALTED != 0 {
        return if token & status::BABBLE != 0 {
            Finished::Babble
        } else if token & status::BUFFER_ERROR != 0 {
            Finished::BufferError
        } else if token & (status::TRANSACTION_ERROR | status::MISSED_MICROFRAME) != 0 {
            Finished::BusError
        } else {
            // Halted with no error bit: the device answered STALL.
            Finished::Stalled
        };
    }
    if left > asked {
        return Finished::BusError;
    }
    Finished::Done { left }
}

/// The data toggle a qTD's token holds (after the controller wrote it back).
pub fn toggle(token: u32) -> bool {
    token & TOKEN_TOGGLE != 0
}

/// The endpoint a queue head stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QhEndpoint {
    /// The device's address.
    pub address: u8,
    /// The endpoint number (0 to 15).
    pub endpoint: u8,
    /// The device's speed.
    pub speed: Speed,
    /// The endpoint's largest packet.
    pub max_packet: u16,
    /// A control endpoint: the toggle comes from each qTD, and for a device that isn't high
    /// speed, the controller must be told it is a control endpoint.
    pub control: bool,
    /// For a low- or full-speed device: the high-speed hub whose transaction translator
    /// reaches it, and the port on that hub (note 0029, section 3).
    pub tt: Option<(u8, u8)>,
    /// For an interrupt endpoint: the microframes to start in and to complete in.
    pub s_mask: u8,
    /// (See `s_mask`.)
    pub c_mask: u8,
    /// High-bandwidth endpoints: packets per microframe (1 to 3); 1 for everything else.
    pub mult: u8,
}

const EPS_FULL: u32 = 0;
const EPS_LOW: u32 = 1;
const EPS_HIGH: u32 = 2;
/// The "head of the reclamation list" bit: the asynchronous list's fixed head.
const QH_HEAD: u32 = 1 << 15;
/// Take the data toggle from each qTD (control endpoints).
const QH_DTC: u32 = 1 << 14;
/// The control-endpoint flag, for control endpoints not at high speed.
const QH_CONTROL: u32 = 1 << 27;
/// How often to retry after a NAK before moving on (asynchronous schedule only).
const QH_NAK_RELOAD: u32 = 4 << 28;

/// A queue head, as words to write to memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Qh(pub [u32; QH_WORDS]);

/// Where the overlay's words are in a queue head.
pub mod qh_word {
    #![allow(missing_docs)] // named for the fields
    pub const LINK: usize = 0;
    pub const CHARACTERISTICS: usize = 1;
    pub const CAPABILITIES: usize = 2;
    pub const CURRENT: usize = 3;
    pub const NEXT: usize = 4;
    pub const ALTERNATE: usize = 5;
    pub const TOKEN: usize = 6;
}

impl Qh {
    /// A queue head for `ep`, linked to `link` (a link pointer, or [`TERMINATE`]), with no
    /// transfer: its overlay is inactive and points nowhere. `toggle` is the data toggle to
    /// start with, for an endpoint whose queue head keeps it (bulk and interrupt).
    pub fn new(ep: &QhEndpoint, link: u32, periodic: bool, toggle: bool) -> Qh {
        let mut w = [0u32; QH_WORDS];
        w[qh_word::LINK] = link;
        let eps = match ep.speed {
            Speed::Full => EPS_FULL,
            Speed::Low => EPS_LOW,
            Speed::High => EPS_HIGH,
        };
        w[qh_word::CHARACTERISTICS] = u32::from(ep.address & 0x7F)
            | u32::from(ep.endpoint & 0xF) << 8
            | eps << 12
            | if ep.control { QH_DTC } else { 0 }
            | u32::from(ep.max_packet & 0x7FF) << 16
            | if ep.control && ep.speed != Speed::High { QH_CONTROL } else { 0 }
            // The NAK counter is for the asynchronous schedule only.
            | if periodic { 0 } else { QH_NAK_RELOAD };
        let (hub, port) = ep.tt.unwrap_or((0, 0));
        w[qh_word::CAPABILITIES] = u32::from(ep.s_mask)
            | u32::from(ep.c_mask) << 8
            | u32::from(hub & 0x7F) << 16
            | u32::from(port & 0x7F) << 23
            | u32::from(ep.mult.clamp(1, 3)) << 30;
        w[qh_word::NEXT] = TERMINATE;
        w[qh_word::ALTERNATE] = TERMINATE;
        w[qh_word::TOKEN] = if toggle { TOKEN_TOGGLE } else { 0 };
        Qh(w)
    }

    /// The fixed head of the asynchronous list: an endpoint that is never used, linked to
    /// itself until others are added, and marked as the head so the controller can tell when it
    /// has been round the list once.
    pub fn async_head(own_bus: u32) -> Qh {
        let mut w = [0u32; QH_WORDS];
        w[qh_word::LINK] = qh_link(own_bus);
        w[qh_word::CHARACTERISTICS] = QH_HEAD | EPS_HIGH << 12;
        w[qh_word::CAPABILITIES] = 1 << 30;
        w[qh_word::NEXT] = TERMINATE;
        w[qh_word::ALTERNATE] = TERMINATE;
        // Halted, so that the controller never tries to run anything from it.
        w[qh_word::TOKEN] = status::HALTED;
        Qh(w)
    }
}

/// The interrupt-endpoint masks for a transfer starting in microframe `start` (0 to 3) of a
/// millisecond (note 0029, section 3). At high speed, the transaction happens in that
/// microframe. Through a transaction translator, it is started there and its answer collected
/// in the three microframes two to four later, as the USB 2 specification's simple case allows.
pub fn periodic_masks(start: u8, split: bool) -> (u8, u8) {
    let start = start.min(3);
    let s = 1u8 << start;
    if split { (s, 0b1_1100u8 << start) } else { (s, 0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setup_qtd_is_encoded_as_the_specification_says() {
        // EHCI 1.0, table 3-16: active (bit 7), PID SETUP (2, bits 8-9), CERR 3 (bits 10-11),
        // 8 bytes (bits 16-30), toggle 0.
        let q = Qtd::new(Pid::Setup, 8, &[0x0012_3000], Some(0x0004_0040), None, false, false);
        assert_eq!(q.0[0], 0x0004_0040);
        assert_eq!(q.0[1], TERMINATE);
        assert_eq!(q.0[2], 0x0008_0E80);
        assert_eq!(q.0[3], 0x0012_3000);
        assert!(q.0[4..].iter().all(|&w| w == 0));
    }

    #[test]
    fn a_data_qtd_carries_its_pages_toggle_and_interrupt() {
        let pages = [0x1000, 0x5000, 0x2000, 0x9000, 0x3000];
        let q = Qtd::new(Pid::In, QTD_MAX, &pages, None, Some(0x80), true, true);
        assert_eq!(q.0[0], TERMINATE);
        assert_eq!(q.0[1], 0x80);
        // Toggle 1, 20480 bytes, interrupt on complete, CERR 3, PID IN, active.
        assert_eq!(q.0[2], 0x8000_0000 | 20480 << 16 | 1 << 15 | 3 << 10 | 1 << 8 | 0x80);
        assert_eq!(&q.0[3..8], &pages);
        // A zero-length qTD (a status stage) moves nothing.
        assert_eq!(Qtd::new(Pid::Out, 0, &[], None, None, true, false).0[2] >> 16 & 0x7FFF, 0);
    }

    #[test]
    fn what_the_controller_writes_back_is_read_and_checked() {
        let token = |bits: u32, left: u32| bits | left << 16;
        assert_eq!(finished(token(status::ACTIVE, 8), 8), Finished::Active);
        assert_eq!(finished(token(0, 0), 64), Finished::Done { left: 0 });
        assert_eq!(finished(token(0, 56), 64), Finished::Done { left: 56 });
        assert_eq!(finished(token(status::HALTED, 64), 64), Finished::Stalled);
        assert_eq!(finished(token(status::HALTED | status::BABBLE, 0), 64), Finished::Babble);
        assert_eq!(
            finished(token(status::HALTED | status::TRANSACTION_ERROR, 64), 64),
            Finished::BusError
        );
        assert_eq!(
            finished(token(status::HALTED | status::BUFFER_ERROR, 64), 64),
            Finished::BufferError
        );
        // More left than asked for: the controller is wrong.
        assert_eq!(finished(token(0, 65), 64), Finished::BusError);
    }

    #[test]
    fn a_high_speed_bulk_queue_head() {
        let ep = QhEndpoint {
            address: 5,
            endpoint: 2,
            speed: Speed::High,
            max_packet: 512,
            control: false,
            tt: None,
            s_mask: 0,
            c_mask: 0,
            mult: 1,
        };
        let q = Qh::new(&ep, qh_link(0x2000), false, true);
        assert_eq!(q.0[0], 0x2002);
        // Address 5, endpoint 2 (bits 8-11), high speed (2, bits 12-13), 512 (bits 16-26), NAK
        // reload 4 (bits 28-31); no toggle control, no control flag.
        assert_eq!(q.0[1], 5 | 2 << 8 | 2 << 12 | 512 << 16 | 4 << 28);
        // Mult 1 (bits 30-31), no masks, no hub.
        assert_eq!(q.0[2], 1 << 30);
        assert_eq!(q.0[3], 0);
        assert_eq!(q.0[4], TERMINATE);
        assert_eq!(q.0[5], TERMINATE);
        // The kept toggle starts at 1.
        assert_eq!(q.0[6], 1 << 31);
    }

    #[test]
    fn a_split_control_queue_head_names_its_hub_and_port() {
        // A low-speed keyboard's endpoint 0, behind port 3 of the high-speed hub at address 2.
        let ep = QhEndpoint {
            address: 7,
            endpoint: 0,
            speed: Speed::Low,
            max_packet: 8,
            control: true,
            tt: Some((2, 3)),
            s_mask: 0,
            c_mask: 0,
            mult: 1,
        };
        let q = Qh::new(&ep, TERMINATE, false, false);
        // Low speed (1), toggle from the qTDs (bit 14), the control-endpoint flag (bit 27).
        assert_eq!(q.0[1], 7 | 1 << 12 | 1 << 14 | 8 << 16 | 1 << 27 | 4 << 28);
        // Hub address in bits 16-22, port in 23-29.
        assert_eq!(q.0[2], 2 << 16 | 3 << 23 | 1 << 30);
        // At high speed the control flag must be clear.
        let hs = QhEndpoint { speed: Speed::High, max_packet: 64, tt: None, ..ep };
        assert_eq!(Qh::new(&hs, TERMINATE, false, false).0[1] & (1 << 27), 0);
    }

    #[test]
    fn a_split_interrupt_queue_head_has_its_masks() {
        let (s, c) = periodic_masks(1, true);
        // Start in microframe 1; complete in 3, 4 and 5.
        assert_eq!((s, c), (0b0000_0010, 0b0011_1000));
        assert_eq!(periodic_masks(3, true), (0b0000_1000, 0b1110_0000));
        assert_eq!(periodic_masks(0, false), (1, 0));
        // Never past the last microframe.
        assert_eq!(periodic_masks(9, true), (0b0000_1000, 0b1110_0000));
        let ep = QhEndpoint {
            address: 9,
            endpoint: 1,
            speed: Speed::Full,
            max_packet: 4,
            control: false,
            tt: Some((1, 2)),
            s_mask: s,
            c_mask: c,
            mult: 1,
        };
        let q = Qh::new(&ep, TERMINATE, true, false);
        // Full speed is 0; no NAK reload in the periodic schedule.
        assert_eq!(q.0[1], 9 | 1 << 8 | 4 << 16);
        assert_eq!(q.0[2], 0b10 | 0b0011_1000 << 8 | 1 << 16 | 2 << 23 | 1 << 30);
    }

    #[test]
    fn the_asynchronous_head_points_at_itself_and_is_marked() {
        let q = Qh::async_head(0x1040);
        assert_eq!(q.0[0], 0x1042);
        assert_ne!(q.0[1] & (1 << 15), 0);
        assert_eq!(q.0[6], status::HALTED);
    }
}
