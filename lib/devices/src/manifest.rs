// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Driver manifests (note 0011, section 5): the small text file beside each driver that says
//! what it drives and what it needs, and the rule for choosing a driver for a device.
//!
//! A manifest is one `key value…` per line, ASCII, at most [`MAX_SIZE`] bytes, `#` starting a
//! comment. The lines are read by the reader app manifests use too (`pbr_manifest::lines`,
//! note 0017, section 4). Anything unexpected is an error and the driver is skipped: unknown
//! keys, repeated keys (except `match`), bad or oversized numbers, over-long lines.

use alloc::string::String;
use alloc::vec::Vec;
use pbr_manifest::lines::{Limits, ReadError};

/// The largest manifest.
pub const MAX_SIZE: usize = 1024;
/// The longest line.
pub const MAX_LINE: usize = 200;
/// How the lines are read: ASCII only, no quoted words.
const LIMITS: Limits = Limits { max_size: MAX_SIZE, max_line: MAX_LINE, quotes: false };
/// The most `match` lines.
pub const MAX_MATCHES: usize = 16;
/// The longest `args` value.
pub const MAX_ARGS: usize = 128;
/// The longest `firmware` path.
pub const MAX_FIRMWARE_PATH: usize = 64;
/// The most interrupts a driver can ask for.
pub const MAX_IRQS: u32 = 8;
/// The most DMA memory a driver can ask for with `dma`.
pub const MAX_DMA: u64 = 4 << 20;
/// The most display buffers a driver can ask for with `buffers`, and the largest each can be
/// (what the kernel allows for one piece of DMA memory, note 0010).
pub const MAX_BUFFERS: u32 = 8;
/// See [`MAX_BUFFERS`].
pub const MAX_BUFFER_SIZE: u64 = 16 << 20;
/// The smallest and largest memory budgets.
pub const MIN_BUDGET: u64 = 64 << 10;
/// See [`MIN_BUDGET`].
pub const MAX_BUDGET: u64 = 256 << 20;

/// The class of interface a driver offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// `pbr.block`
    Block,
    /// `pbr.input`
    Input,
    /// `pbr.serial`
    Serial,
    /// `pbr.display`
    Display,
    /// Nothing of its own: the driver serves devices it finds itself, each listed with it as
    /// their parent (an AHCI controller's disks, note 0030, section 4).
    Controller,
    /// A USB host controller (`class usb-host`): its driver tells the device manager what is
    /// plugged in, through `pbr.usb.host` (note 0029, section 6).
    UsbHost,
    /// A test driver (`pbr.test.usb`), started only in self-test runs.
    Test,
    /// A hardware random generator (`class random`): it serves nothing, and feeds the kernel's
    /// random pool. Its driver, and only it, is given the machine capability with the `ENTROPY`
    /// right (docs/design/0036-kernel-1.6-random-numbers.md, section 3).
    Random,
    /// A network card (`class network`): `pbr.net`, whose only client is the network service
    /// (docs/design/0037-network-devices.md).
    Network,
}

/// The devices that are neither on PCI nor described by ACPI: only the firmware's framebuffer
/// now. (The serial port and the PS/2 controller were built in until the ACPI service could
/// find them, note 0028, section 7.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Legacy {
    /// The firmware's framebuffer.
    Framebuffer,
}

/// An ACPI hardware ID (`_HID` or `_CID`), such as `PNP0501` or `ACPI0013`: up to eight
/// characters, letters, digits and `_`, kept in a fixed array (padded with zeros) so a
/// [`Match`] and a [`Target`] can be copied freely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcpiId([u8; 8]);

impl AcpiId {
    /// The ID written as `text`, if it is one.
    pub fn parse(text: &str) -> Option<AcpiId> {
        let b = text.as_bytes();
        if b.is_empty() || b.len() > 8 || !b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
        {
            return None;
        }
        let mut id = [0u8; 8];
        id[..b.len()].copy_from_slice(b);
        Some(AcpiId(id))
    }
}

/// One `match` line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    /// `match pci VENDOR:DEVICE`
    Pci {
        /// Vendor ID.
        vendor: u16,
        /// Device ID.
        device: u16,
    },
    /// `match pci class CLASS:SUBCLASS[:PROGIF]`
    PciClass {
        /// Class code.
        class: u8,
        /// Sub-class.
        subclass: u8,
        /// Programming interface, if it matters.
        prog_if: Option<u8>,
    },
    /// `match legacy NAME`
    Legacy(Legacy),
    /// `match acpi ID`: a device the ACPI service lists whose `_HID` or one of whose `_CID`s
    /// is `ID` (note 0028, section 7).
    Acpi(AcpiId),
    /// `match usb VENDOR:PRODUCT`: a USB device's interfaces (note 0029, section 6).
    Usb {
        /// The device's vendor ID.
        vendor: u16,
        /// Its product ID.
        product: u16,
    },
    /// `match usb class CLASS[:SUBCLASS[:PROTOCOL]]`: a USB interface by its class.
    UsbClass {
        /// The interface's class.
        class: u8,
        /// Its sub-class, if it matters.
        subclass: Option<u8>,
        /// Its protocol, if it matters (only with a sub-class).
        protocol: Option<u8>,
    },
}

/// A parsed manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// What it offers.
    pub class: Class,
    /// What it drives.
    pub matches: Vec<Match>,
    /// Its memory budget in bytes.
    pub budget: u64,
    /// Its DMA memory in bytes (0: none).
    pub dma: u64,
    /// The DMA memory must be below 4 GiB (`dma SIZE low`), for a device that can't reach
    /// higher (note 0029, section 3).
    pub dma_low: bool,
    /// Display buffers (`buffers COUNT SIZE`, note 0020 section 4): how many more pieces of
    /// DMA memory it wants, and the size of each in bytes. (0, 0) if none.
    pub buffers: (u32, u64),
    /// How many message-signalled interrupts it wants.
    pub irqs: u32,
    /// Its start-up arguments.
    pub args: String,
    /// For a `class controller` driver, and only for one, the class of the devices it lists as
    /// its children (`children CLASS`: `block`, `input`, `serial` or `display`). The device
    /// manager refuses a child of any other class, so a driver can't make itself, say, a
    /// keyboard that the input service would listen to (M7's review).
    pub children: Option<Class>,
    /// A firmware file the driver is given if the start-up archive holds it (`firmware PATH`,
    /// note 0037, section 7): a path under the archive's `firmware/` folder, such as
    /// `rtl_nic/rtl8168e-2.fw`. Letters, digits, `.`, `_`, `-` and `/` only, never `..` or a
    /// leading `/`, so it can't name anything outside that folder.
    pub firmware: Option<String>,
}

/// What was wrong with a manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Longer than [`MAX_SIZE`].
    TooLong,
    /// A line longer than [`MAX_LINE`].
    LineTooLong,
    /// Not ASCII text.
    NotText,
    /// A key that isn't one of the known keys.
    UnknownKey,
    /// A key given twice.
    Repeated,
    /// A key with nothing after it, or something that isn't a number, class or name.
    BadValue,
    /// A number outside what is allowed.
    OutOfRange,
    /// More than [`MAX_MATCHES`] `match` lines.
    TooManyMatches,
    /// No `class`, `budget` or `match`.
    Missing,
    /// A USB class driver asked for DMA memory, interrupts or buffers, which it can't have
    /// (note 0029, section 6), or mixed USB matches with others.
    NotForUsb,
    /// `children` without `class controller`, or a controller without `children`.
    Children,
}

/// Whether `path` may be a `firmware` path.
fn firmware_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_FIRMWARE_PATH
        && path.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

fn hex(s: &str, max: u32) -> Result<u32, Error> {
    if s.is_empty() || s.len() > 8 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::BadValue);
    }
    let v = u32::from_str_radix(s, 16).map_err(|_| Error::BadValue)?;
    if v > max { Err(Error::OutOfRange) } else { Ok(v) }
}

/// A decimal number with an optional `K` or `M` suffix, as bytes.
fn size(s: &str) -> Result<u64, Error> {
    let (digits, shift) = match s.as_bytes().last() {
        Some(b'K') => (&s[..s.len() - 1], 10),
        Some(b'M') => (&s[..s.len() - 1], 20),
        _ => (s, 0),
    };
    if digits.is_empty() || digits.len() > 12 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::BadValue);
    }
    let n: u64 = digits.parse().map_err(|_| Error::BadValue)?;
    n.checked_mul(1 << shift).ok_or(Error::OutOfRange)
}

fn parse_match(rest: &str) -> Result<Match, Error> {
    let mut w = rest.split_ascii_whitespace();
    let (kind, a) = (w.next().ok_or(Error::BadValue)?, w.next().ok_or(Error::BadValue)?);
    let m = match kind {
        "pci" if a == "class" => {
            let spec = w.next().ok_or(Error::BadValue)?;
            let mut p = spec.split(':');
            let class = hex(p.next().ok_or(Error::BadValue)?, 0xFF)? as u8;
            let subclass = hex(p.next().ok_or(Error::BadValue)?, 0xFF)? as u8;
            let prog_if = p.next().map(|x| hex(x, 0xFF)).transpose()?.map(|x| x as u8);
            if p.next().is_some() {
                return Err(Error::BadValue);
            }
            Match::PciClass { class, subclass, prog_if }
        }
        "pci" => {
            let (v, d) = a.split_once(':').ok_or(Error::BadValue)?;
            Match::Pci { vendor: hex(v, 0xFFFF)? as u16, device: hex(d, 0xFFFF)? as u16 }
        }
        "legacy" => Match::Legacy(match a {
            "framebuffer" => Legacy::Framebuffer,
            _ => return Err(Error::BadValue),
        }),
        "acpi" => Match::Acpi(AcpiId::parse(a).ok_or(Error::BadValue)?),
        "usb" if a == "class" => {
            let spec = w.next().ok_or(Error::BadValue)?;
            let mut p = spec.split(':');
            let class = hex(p.next().ok_or(Error::BadValue)?, 0xFF)? as u8;
            let subclass = p.next().map(|x| hex(x, 0xFF)).transpose()?.map(|x| x as u8);
            let protocol = p.next().map(|x| hex(x, 0xFF)).transpose()?.map(|x| x as u8);
            if p.next().is_some() {
                return Err(Error::BadValue);
            }
            Match::UsbClass { class, subclass, protocol }
        }
        "usb" => {
            let (v, d) = a.split_once(':').ok_or(Error::BadValue)?;
            Match::Usb { vendor: hex(v, 0xFFFF)? as u16, product: hex(d, 0xFFFF)? as u16 }
        }
        _ => return Err(Error::BadValue),
    };
    if w.next().is_some() {
        return Err(Error::BadValue);
    }
    Ok(m)
}

impl Manifest {
    /// Parses a manifest.
    pub fn parse(text: &[u8]) -> Result<Manifest, Error> {
        let lines = pbr_manifest::lines::read(text, LIMITS).map_err(|e| match e {
            ReadError::TooLong => Error::TooLong,
            ReadError::LineTooLong => Error::LineTooLong,
            // (A broken quote can't happen: this format has none.)
            ReadError::NotText | ReadError::BadQuote => Error::NotText,
        })?;
        let (mut class, mut budget, mut dma, mut irqs, mut args) = (None, None, None, None, None);
        let mut dma_low = false;
        let mut buffers = None;
        let mut children = None;
        let mut firmware = None;
        let mut matches = Vec::new();
        for line in lines {
            let (key, value) = (line.key, line.rest);
            if value.is_empty() {
                // Every key needs a value (`dma 0` and `irqs 0` say "none").
                let known = matches!(
                    key,
                    "class"
                        | "match"
                        | "budget"
                        | "dma"
                        | "buffers"
                        | "irqs"
                        | "args"
                        | "children"
                        | "firmware"
                );
                return if known { Err(Error::BadValue) } else { Err(Error::UnknownKey) };
            }
            fn once<T>(slot: &mut Option<T>, v: T) -> Result<(), Error> {
                if slot.is_some() {
                    return Err(Error::Repeated);
                }
                *slot = Some(v);
                Ok(())
            }
            match key {
                "class" => once(
                    &mut class,
                    match value {
                        "block" => Class::Block,
                        "input" => Class::Input,
                        "serial" => Class::Serial,
                        "display" => Class::Display,
                        "controller" => Class::Controller,
                        "usb-host" => Class::UsbHost,
                        "test" => Class::Test,
                        "random" => Class::Random,
                        "network" => Class::Network,
                        _ => return Err(Error::BadValue),
                    },
                )?,
                "match" => {
                    if matches.len() >= MAX_MATCHES {
                        return Err(Error::TooManyMatches);
                    }
                    matches.push(parse_match(value)?);
                }
                "budget" => {
                    let v = size(value)?;
                    if !(MIN_BUDGET..=MAX_BUDGET).contains(&v) {
                        return Err(Error::OutOfRange);
                    }
                    once(&mut budget, v)?;
                }
                "dma" => {
                    // `dma SIZE`, or `dma SIZE low`.
                    let mut w = value.split_ascii_whitespace();
                    let (amount, low) = (w.next().ok_or(Error::BadValue)?, w.next());
                    dma_low = match (low, w.next()) {
                        (None, _) => false,
                        (Some("low"), None) => true,
                        _ => return Err(Error::BadValue),
                    };
                    let v = size(amount)?;
                    if v > MAX_DMA || !v.is_multiple_of(4096) {
                        return Err(Error::OutOfRange);
                    }
                    once(&mut dma, v)?;
                }
                "buffers" => {
                    // `buffers COUNT SIZE`: both must be there, and neither may be nothing.
                    let mut w = value.split_ascii_whitespace();
                    let (count, each) = (w.next(), w.next());
                    let (Some(count), Some(each), None) = (count, each, w.next()) else {
                        return Err(Error::BadValue);
                    };
                    let (count, each) = (size(count)?, size(each)?);
                    if count == 0
                        || count > u64::from(MAX_BUFFERS)
                        || each == 0
                        || each > MAX_BUFFER_SIZE
                        || !each.is_multiple_of(4096)
                    {
                        return Err(Error::OutOfRange);
                    }
                    once(&mut buffers, (count as u32, each))?;
                }
                "irqs" => {
                    let v = size(value)?;
                    if v > u64::from(MAX_IRQS) || value.ends_with(['K', 'M']) {
                        return Err(Error::OutOfRange);
                    }
                    once(&mut irqs, v as u32)?;
                }
                "children" => once(
                    &mut children,
                    match value {
                        "block" => Class::Block,
                        "input" => Class::Input,
                        "serial" => Class::Serial,
                        "display" => Class::Display,
                        _ => return Err(Error::BadValue),
                    },
                )?,
                "firmware" => {
                    if !firmware_path(value) {
                        return Err(Error::BadValue);
                    }
                    once(&mut firmware, String::from(value))?;
                }
                "args" => {
                    if value.len() > MAX_ARGS {
                        return Err(Error::OutOfRange);
                    }
                    once(&mut args, String::from(value))?;
                }
                _ => return Err(Error::UnknownKey),
            }
        }
        // A USB class driver gets one capability, to its interface: no device memory, DMA or
        // interrupts of its own.
        let usb = matches
            .iter()
            .filter(|m| matches!(m, Match::Usb { .. } | Match::UsbClass { .. }))
            .count();
        if usb > 0
            && (usb != matches.len()
                || dma.is_some_and(|d| d != 0)
                || irqs.is_some_and(|i| i != 0)
                || buffers.is_some())
        {
            return Err(Error::NotForUsb);
        }
        if (class == Some(Class::Controller)) != children.is_some() {
            return Err(Error::Children);
        }
        match (class, budget) {
            (Some(class), Some(budget)) if !matches.is_empty() => Ok(Manifest {
                class,
                matches,
                budget,
                dma: dma.unwrap_or(0),
                dma_low,
                buffers: buffers.unwrap_or((0, 0)),
                irqs: irqs.unwrap_or(0),
                args: args.unwrap_or_default(),
                children,
                firmware,
            }),
            _ => Err(Error::Missing),
        }
    }
}

/// A device to find a driver for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A PCI function.
    Pci {
        /// Vendor ID.
        vendor: u16,
        /// Device ID.
        device: u16,
        /// Class code.
        class: u8,
        /// Sub-class.
        subclass: u8,
        /// Programming interface.
        prog_if: u8,
    },
    /// A built-in legacy device.
    Legacy(Legacy),
    /// A device the ACPI service lists, by one of its IDs: the device manager tries its
    /// `_HID`, then each `_CID`.
    Acpi(AcpiId),
    /// An interface of a USB device.
    Usb {
        /// The device's vendor ID.
        vendor: u16,
        /// Its product ID.
        product: u16,
        /// The interface's class, sub-class and protocol.
        class: u8,
        /// See `class`.
        subclass: u8,
        /// See `class`.
        protocol: u8,
    },
}

/// How well a match fits: an exact vendor and device beats a class, and a class match naming
/// more (a sub-class, a protocol) beats one naming less, so that a driver for boot mice is
/// chosen over one for every HID interface. The number is how many parts of the class matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Fit {
    Class(u8),
    Exact,
}

fn fit(m: &Match, t: &Target) -> Option<Fit> {
    match (m, t) {
        (Match::Pci { vendor, device }, Target::Pci { vendor: v, device: d, .. }) => {
            (vendor == v && device == d).then_some(Fit::Exact)
        }
        (
            Match::PciClass { class, subclass, prog_if },
            Target::Pci { class: c, subclass: s, prog_if: p, .. },
        ) => (class == c && subclass == s && prog_if.is_none_or(|x| x == *p))
            .then_some(Fit::Class(2 + u8::from(prog_if.is_some()))),
        (Match::Legacy(l), Target::Legacy(k)) => (l == k).then_some(Fit::Exact),
        (Match::Acpi(a), Target::Acpi(b)) => (a == b).then_some(Fit::Exact),
        (Match::Usb { vendor, product }, Target::Usb { vendor: v, product: p, .. }) => {
            (vendor == v && product == p).then_some(Fit::Exact)
        }
        (
            Match::UsbClass { class, subclass, protocol },
            Target::Usb { class: c, subclass: s, protocol: p, .. },
        ) => (class == c && subclass.is_none_or(|x| x == *s) && protocol.is_none_or(|x| x == *p))
            .then_some(Fit::Class(1 + u8::from(subclass.is_some()) + u8::from(protocol.is_some()))),
        _ => None,
    }
}

/// The driver for `target`: the first whose `match` lines fit it exactly, otherwise the first
/// of those that fit it by class naming the most of it. Returns an index into `manifests`.
pub fn choose(manifests: &[Manifest], target: &Target) -> Option<usize> {
    let mut best: Option<(Fit, usize)> = None;
    for (i, m) in manifests.iter().enumerate() {
        let f = m.matches.iter().filter_map(|x| fit(x, target)).max();
        if let Some(f) = f
            && best.is_none_or(|(b, _)| f > b)
        {
            best = Some((f, i));
        }
    }
    best.map(|(_, i)| i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rng;
    use alloc::vec;

    const BLK: &str = "# drivers/virtio-blk.drv\nclass block\nmatch pci 1af4:1001\nmatch pci 1AF4:1042 # modern\nbudget 8M\ndma 1M\nirqs 1\nargs --quiet\n";

    #[test]
    fn reads_a_manifest() {
        let m = Manifest::parse(BLK.as_bytes()).unwrap();
        assert_eq!(m.class, Class::Block);
        assert_eq!(
            m.matches,
            [
                Match::Pci { vendor: 0x1af4, device: 0x1001 },
                Match::Pci { vendor: 0x1af4, device: 0x1042 }
            ]
        );
        assert_eq!((m.budget, m.dma, m.irqs), (8 << 20, 1 << 20, 1));
        assert_eq!(m.args, "--quiet");
        let k =
            Manifest::parse(b"class input\nmatch acpi PNP0303\nmatch pci class 3:0\nbudget 64K\n")
                .unwrap();
        assert_eq!(k.matches[1], Match::PciClass { class: 3, subclass: 0, prog_if: None });
        assert_eq!((k.dma, k.irqs), (0, 0));
        assert_eq!(k.buffers, (0, 0));
        // A display driver's buffers: how many, and how big each is.
        let g = Manifest::parse(
            b"class display\nmatch pci 1af4:1050\nbudget 4M\ndma 256K\nbuffers 4 10M\nirqs 1\n",
        )
        .unwrap();
        assert_eq!((g.dma, g.buffers), (256 << 10, (4, 10 << 20)));
        let c = Manifest::parse(b"class input\nmatch pci class c:3:30\nbudget 100K").unwrap();
        assert_eq!(c.matches[0], Match::PciClass { class: 0xc, subclass: 3, prog_if: Some(0x30) });
        assert!(!c.dma_low && !m.dma_low);
        // A controller whose DMA memory must be below 4 GiB, and whose children are disks.
        let a = Manifest::parse(
            b"class controller\nchildren block\nmatch pci class 1:6:1\nbudget 4M\ndma 2M low\n",
        )
        .unwrap();
        assert_eq!((a.class, a.dma, a.dma_low), (Class::Controller, 2 << 20, true));
        assert_eq!((a.children, m.children), (Some(Class::Block), None));
        // A network card's driver: its packet area is its one buffer (note 0037, section 1).
        let n = Manifest::parse(
            b"class network\nmatch pci 1af4:1041\nbudget 4M\ndma 64K\nbuffers 1 2M\nirqs 3\n",
        )
        .unwrap();
        assert_eq!((n.class, n.buffers, n.irqs), (Class::Network, (1, 2 << 20), 3));
        assert_eq!(n.firmware, None);
        // A firmware file, by a path inside the archive's `firmware/` folder only.
        let tail = "class network\nmatch pci 10ec:8168\nbudget 4M\n";
        let fw = |p: &str| Manifest::parse(alloc::format!("{tail}firmware {p}\n").as_bytes());
        assert_eq!(
            fw("rtl_nic/rtl8168e-2.fw").unwrap().firmware.as_deref(),
            Some("rtl_nic/rtl8168e-2.fw")
        );
        for bad in ["../x", "/abs", "a//b", "a/./b", "a b", "x\\y", "a/"] {
            assert_eq!(fw(bad).err(), Some(Error::BadValue), "{bad}");
        }
        assert_eq!(fw(&"a".repeat(65)).err(), Some(Error::BadValue));
    }

    #[test]
    fn only_a_controller_says_what_its_children_are_and_it_must() {
        let ok = |s: &str| Manifest::parse(s.as_bytes());
        let tail = "match pci 1:2\nbudget 1M\n";
        for class in ["block", "input", "serial", "display"] {
            let m = ok(&alloc::format!("class controller\nchildren {class}\n{tail}")).unwrap();
            assert!(m.children.is_some());
        }
        assert_eq!(ok(&alloc::format!("class controller\n{tail}")), Err(Error::Children));
        assert_eq!(
            ok(&alloc::format!("class block\nchildren block\n{tail}")),
            Err(Error::Children)
        );
        // Nothing but the four classes a child can be, once, with a value.
        for bad in ["controller", "usb-host", "test", "keyboard"] {
            let text = alloc::format!("class controller\nchildren {bad}\n{tail}");
            assert_eq!(ok(&text), Err(Error::BadValue), "{bad}");
        }
        let twice = alloc::format!("class controller\nchildren block\nchildren input\n{tail}");
        assert_eq!(ok(&twice), Err(Error::Repeated));
        assert_eq!(ok(&alloc::format!("class controller\nchildren\n{tail}")), Err(Error::BadValue));
    }

    #[test]
    fn refuses_the_wrong() {
        let ok = |s: &str| Manifest::parse(s.as_bytes());
        let base = "class block\nmatch pci 1:2\nbudget 1M\n";
        assert!(ok(base).is_ok());
        assert_eq!(ok("match pci 1:2\nbudget 1M\n"), Err(Error::Missing));
        assert_eq!(ok("class block\nbudget 1M\n"), Err(Error::Missing));
        assert_eq!(ok("class block\nmatch pci 1:2\n"), Err(Error::Missing));
        assert_eq!(ok(&format!("{base}colour red\n")), Err(Error::UnknownKey));
        assert_eq!(ok(&format!("{base}class input\n")), Err(Error::Repeated));
        assert_eq!(ok(&format!("{base}budget 2M\n")), Err(Error::Repeated));
        assert_eq!(ok(&format!("{base}dma\n")), Err(Error::BadValue));
        assert_eq!(ok(&format!("{base}dma 5000\n")), Err(Error::OutOfRange));
        assert_eq!(ok(&format!("{base}dma 5M\n")), Err(Error::OutOfRange));
        assert_eq!(ok(&format!("{base}dma 1M high\n")), Err(Error::BadValue));
        assert_eq!(ok(&format!("{base}dma 1M low low\n")), Err(Error::BadValue));
        assert_eq!(ok(&format!("{base}dma low\n")), Err(Error::BadValue));
        assert_eq!(ok(&format!("{base}irqs 9\n")), Err(Error::OutOfRange));
        assert_eq!(ok(&format!("{base}buffers\n")), Err(Error::BadValue));
        assert_eq!(ok(&format!("{base}buffers 4\n")), Err(Error::BadValue));
        assert_eq!(ok(&format!("{base}buffers 4 1M 2\n")), Err(Error::BadValue));
        assert_eq!(ok(&format!("{base}buffers four 1M\n")), Err(Error::BadValue));
        assert_eq!(ok(&format!("{base}buffers 0 1M\n")), Err(Error::OutOfRange));
        assert_eq!(ok(&format!("{base}buffers 9 1M\n")), Err(Error::OutOfRange));
        assert_eq!(ok(&format!("{base}buffers 2 0\n")), Err(Error::OutOfRange));
        assert_eq!(ok(&format!("{base}buffers 2 17M\n")), Err(Error::OutOfRange));
        assert_eq!(ok(&format!("{base}buffers 2 5000\n")), Err(Error::OutOfRange));
        assert_eq!(ok(&format!("{base}buffers 2 1M\nbuffers 2 1M\n")), Err(Error::Repeated));
        assert_eq!(ok(&format!("{base}irqs 1M\n")), Err(Error::OutOfRange));
        assert_eq!(ok("class block\nmatch pci 1:2\nbudget 1G\n"), Err(Error::BadValue));
        assert_eq!(ok("class block\nmatch pci 1:2\nbudget 4K\n"), Err(Error::OutOfRange));
        assert_eq!(
            ok("class block\nmatch pci 1:2\nbudget 999999999999M\n"),
            Err(Error::OutOfRange)
        );
        assert_eq!(ok("class block\nmatch pci 1:2\nbudget 1_0M\n"), Err(Error::BadValue));
        assert_eq!(
            ok("class block\nmatch pci 1:2\nbudget 99999999999999M\n"),
            Err(Error::BadValue)
        );
        assert_eq!(ok("class block\nmatch pci 10000:2\nbudget 1M\n"), Err(Error::OutOfRange));
        assert_eq!(ok("class block\nmatch pci 1\nbudget 1M\n"), Err(Error::BadValue));
        assert_eq!(ok("class block\nmatch pci 1:2 3\nbudget 1M\n"), Err(Error::BadValue));
        assert_eq!(ok("class block\nmatch pci class 1\nbudget 1M\n"), Err(Error::BadValue));
        assert_eq!(ok("class block\nmatch pci class 1:2:3:4\nbudget 1M\n"), Err(Error::BadValue));
        assert_eq!(ok("class block\nmatch legacy fax\nbudget 1M\n"), Err(Error::BadValue));
        assert_eq!(ok("class flying\nmatch pci 1:2\nbudget 1M\n"), Err(Error::BadValue));
        assert_eq!(ok("class block\nmatch isa 1:2\nbudget 1M\n"), Err(Error::BadValue));
        assert_eq!(ok(&format!("{base}args {}\n", "x".repeat(129))), Err(Error::OutOfRange));
        let many = "match pci 1:2\n".repeat(17);
        assert_eq!(ok(&format!("class block\nbudget 1M\n{many}")), Err(Error::TooManyMatches));
        assert_eq!(ok(&format!("{base}{}", "#".repeat(1100))), Err(Error::TooLong));
        assert_eq!(ok(&format!("{base}#{}\n", "x".repeat(200))), Err(Error::LineTooLong));
        assert_eq!(Manifest::parse(b"class block\x00\n"), Err(Error::NotText));
        assert_eq!(Manifest::parse("class bl\u{f6}ck\n".as_bytes()), Err(Error::NotText));
        assert_eq!(Manifest::parse(b""), Err(Error::Missing));
    }

    #[test]
    fn chooses_the_best_fit() {
        let m = |s: &str| Manifest::parse(s.as_bytes()).unwrap();
        let drivers = vec![
            m("class block\nmatch pci class 1:0\nbudget 1M\n"), // any SCSI-class device
            m("class block\nmatch pci 1af4:1042\nbudget 1M\n"),
            m("class input\nmatch acpi PNP0303\nbudget 1M\n"),
            m("class block\nmatch pci class 1:0\nbudget 2M\n"), // a second class match: loses to the first
        ];
        let virtio =
            Target::Pci { vendor: 0x1af4, device: 0x1042, class: 1, subclass: 0, prog_if: 0 };
        assert_eq!(choose(&drivers, &virtio), Some(1), "exact beats class even if later");
        let other = Target::Pci { vendor: 0x8086, device: 1, class: 1, subclass: 0, prog_if: 0 };
        assert_eq!(choose(&drivers, &other), Some(0), "the first class match wins");
        let none = Target::Pci { vendor: 0x8086, device: 1, class: 2, subclass: 0, prog_if: 0 };
        assert_eq!(choose(&drivers, &none), None);
        let acpi = |id| Target::Acpi(AcpiId::parse(id).unwrap());
        assert_eq!(choose(&drivers, &acpi("PNP0303")), Some(2));
        assert_eq!(choose(&drivers, &acpi("PNP0501")), None);
        assert_eq!(choose(&drivers, &Target::Legacy(Legacy::Framebuffer)), None);
        // IDs: up to eight letters, digits and `_`.
        assert!(AcpiId::parse("ACPI0013").is_some());
        assert!(AcpiId::parse("").is_none() && AcpiId::parse("PNP0501X9").is_none());
        assert!(AcpiId::parse("PNP-0501").is_none());
        let spaced = Manifest::parse(b"class serial\nmatch acpi PNP 0501\nbudget 1M\n");
        assert_eq!(spaced, Err(Error::BadValue));
        // A programming interface in a class match has to agree.
        let usb = vec![m("class input\nmatch pci class c:3:30\nbudget 1M\n")];
        let t = |p| Target::Pci { vendor: 1, device: 1, class: 0xc, subclass: 3, prog_if: p };
        assert_eq!(choose(&usb, &t(0x30)), Some(0));
        assert_eq!(choose(&usb, &t(0x20)), None);
    }

    #[test]
    fn usb_class_drivers_match_interfaces_and_get_nothing_else() {
        let m = |s: &str| Manifest::parse(s.as_bytes());
        let drivers = vec![
            m("class input\nmatch usb class 3\nbudget 1M\n").unwrap(),
            m("class input\nmatch usb class 3:1:2\nbudget 1M\n").unwrap(),
            m("class test\nmatch usb 0627:0001\nbudget 1M\n").unwrap(),
            m("class block\nmatch usb class 8:6\nbudget 1M\n").unwrap(),
        ];
        let t = |vendor, product, class, subclass, protocol| Target::Usb {
            vendor,
            product,
            class,
            subclass,
            protocol,
        };
        assert_eq!(drivers[2].class, Class::Test);
        assert_eq!(choose(&drivers, &t(0x0627, 1, 3, 1, 1)), Some(2), "exact beats class");
        assert_eq!(choose(&drivers, &t(0x046D, 1, 3, 1, 2)), Some(1), "the closer class match");
        assert_eq!(choose(&drivers, &t(0x046D, 1, 3, 0, 0)), Some(0));
        assert_eq!(choose(&drivers, &t(0x0781, 1, 8, 6, 0x50)), Some(3));
        assert_eq!(choose(&drivers, &t(0x0781, 1, 8, 5, 0x50)), None);
        // A PCI device isn't a USB interface.
        let pci = Target::Pci { vendor: 0x0627, device: 1, class: 3, subclass: 1, prog_if: 2 };
        assert_eq!(choose(&drivers, &pci), None);
        // No DMA, interrupts or buffers for a class driver; no mixing with other matches.
        for bad in [
            "class input\nmatch usb class 3\nbudget 1M\ndma 64K\n",
            "class input\nmatch usb class 3\nbudget 1M\nirqs 1\n",
            "class input\nmatch usb class 3\nbudget 1M\nbuffers 1 4K\n",
            "class input\nmatch usb class 3\nmatch pci 1:2\nbudget 1M\n",
        ] {
            assert_eq!(m(bad), Err(Error::NotForUsb), "{bad}");
        }
        for bad in [
            "match usb class\n",
            "match usb class 3:1:2:4\n",
            "match usb 0627\n",
            "match usb class 100\n",
        ] {
            let text = alloc::format!("class input\n{bad}budget 1M\n");
            assert!(m(&text).is_err(), "{bad}");
        }
        assert_eq!(
            m("class usb-host\nmatch pci class c:3:20\nbudget 4M\ndma 1M low\nirqs 1\n")
                .unwrap()
                .class,
            Class::UsbHost
        );
    }

    #[test]
    fn random_text_never_panics() {
        let mut rng = Rng(99);
        let base = BLK.as_bytes();
        for _ in 0..5000 {
            let mut b = base.to_vec();
            for _ in 0..1 + rng.below(6) {
                let i = rng.below(b.len() as u64) as usize;
                match rng.below(3) {
                    0 => b[i] = rng.next() as u8,
                    1 => {
                        b.remove(i);
                    }
                    _ => b.insert(i, b"0123456789abcdef:# \nKM"[rng.below(22) as usize]),
                }
            }
            if let Ok(m) = Manifest::parse(&b) {
                assert!(m.dma <= MAX_DMA && m.irqs <= MAX_IRQS && m.matches.len() <= MAX_MATCHES);
                assert!((MIN_BUDGET..=MAX_BUDGET).contains(&m.budget));
            }
        }
    }
}
