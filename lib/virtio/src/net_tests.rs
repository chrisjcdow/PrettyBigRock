// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Tests of the network device logic against a software virtio-net card: one that processes the
//! two queues the driver set up, reading and writing the driver's private DMA memory and the
//! packet area the way hardware would, and that can be told to lie. The packet area is test
//! memory set up as `lib/netdev/src/tests.rs` does.

use crate::model::{self, Cfg, DMA_BUS, virtio_cap};
use crate::net::{self, Link, Net};
use crate::queue;
use crate::transport::{self, find_layout};
use core::cell::RefCell;
use pbr_devices::pci::Capability;
use pbr_devices::regs::{Heap, Registers};
use pbr_netdev::{Client, Driver, Layout, MIN_FRAME, SLOT_SIZE};

/// The packet area the tests use: a network card's usual 2 MiB.
const AREA_SIZE: usize = 2 << 20;

/// The layout a driver makes of it.
fn layout() -> Layout {
    Layout::plan(AREA_SIZE, SLOT_SIZE).unwrap()
}
use std::rc::Rc;

const AREA_BUS: u64 = 0x5000_0000;
const COMMON_AT: usize = model::COMMON_AT;
const ISR_AT: usize = model::ISR_AT;
const DEVICE_AT: usize = model::DEVICE_AT;
const NOTIFY_AT: usize = model::NOTIFY_AT;
const BAR_SIZE: usize = model::BAR_SIZE;
const BAR_SIZES: [u64; 6] = [0, 0, 0, 0, BAR_SIZE as u64, 0];
const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
const VERSION_1: u64 = 1 << 32;
const OFFERED: u64 = VERSION_1 | net::F_MAC | net::F_STATUS | net::F_SPEED_DUPLEX;

/// The packet area in test memory, page-aligned, shared by the driver's side, the service's
/// side and the fake card.
struct Area {
    _mem: Vec<u8>,
    base: *mut u8,
}

impl Area {
    fn new() -> Rc<Area> {
        let mut mem = vec![0u8; AREA_SIZE + 4096];
        let p = mem.as_mut_ptr();
        // SAFETY: the vector has 4096 bytes to spare, so the aligned start is inside it; the
        // vector's buffer doesn't move when the vector itself does.
        let base = unsafe { p.add(p.align_offset(4096)) };
        Rc::new(Area { _mem: mem, base })
    }

    fn read(&self, at: usize, out: &mut [u8]) {
        assert!(at + out.len() <= AREA_SIZE);
        // SAFETY: inside the area, which lives as long as `self`.
        unsafe { core::ptr::copy_nonoverlapping(self.base.add(at), out.as_mut_ptr(), out.len()) };
    }

    fn write(&self, at: usize, data: &[u8]) {
        assert!(at + data.len() <= AREA_SIZE);
        // SAFETY: as above.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.base.add(at), data.len()) };
    }
}

/// A descriptor chain as the device walks it: address, length and flags of each descriptor.
type Chain = Vec<(u64, u32, u16)>;

#[derive(Clone, Copy, Default)]
struct Q {
    size: u16,
    vector: u16,
    enable: u16,
    addr: [u64; 3],
    last_avail: u16,
    used_idx: u16,
}

/// A frame the card was asked to send: the header bytes it read, where the header was, and the
/// frame.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Sent {
    header: Vec<u8>,
    header_bus: u64,
    frame: Vec<u8>,
}

struct Fake {
    status: u8,
    dev_select: u32,
    drv_select: u32,
    drv_features: u64,
    dev_features: u64,
    queue_select: u16,
    config_vector: u16,
    queue_max: u16,
    num_queues: u16,
    q: [Q; 2],
    config: [u8; 20],
    dma: Rc<Heap>,
    area: Rc<Area>,
    sent: Vec<Sent>,
    resets: u32,
    reject_features: bool,
    no_vectors: bool,
}

impl Fake {
    fn set_link(&mut self, up: bool, speed: u32, duplex: u8) {
        self.config[6..8].copy_from_slice(&u16::from(up).to_le_bytes());
        self.config[12..16].copy_from_slice(&speed.to_le_bytes());
        self.config[16] = duplex;
    }

    fn bus_read(&self, bus: u64, out: &mut [u8]) {
        let len = out.len() as u64;
        if bus >= DMA_BUS && bus + len <= DMA_BUS + self.dma.len() as u64 {
            self.dma.read_bytes((bus - DMA_BUS) as usize, out);
        } else if bus >= AREA_BUS && bus + len <= AREA_BUS + AREA_SIZE as u64 {
            self.area.read((bus - AREA_BUS) as usize, out);
        } else {
            panic!("the device read {len} bytes at {bus:#x}, outside what it was given");
        }
    }

    fn bus_write(&self, bus: u64, data: &[u8]) {
        let len = data.len() as u64;
        if bus >= AREA_BUS && bus + len <= AREA_BUS + AREA_SIZE as u64 {
            self.area.write((bus - AREA_BUS) as usize, data);
        } else {
            panic!("the device wrote {len} bytes at {bus:#x}, outside the packet area");
        }
    }

    fn off(bus: u64) -> usize {
        (bus - DMA_BUS) as usize
    }

    /// The next chain the driver made available on queue `i`: its head and descriptors.
    fn take_chain(&mut self, i: usize) -> Option<(u16, Chain)> {
        let q = self.q[i];
        if q.enable == 0 || self.status & 4 == 0 {
            return None;
        }
        let (desc, avail) = (Self::off(q.addr[0]), Self::off(q.addr[1]));
        if self.dma.read16(avail + 2) == q.last_avail {
            return None;
        }
        let head = self.dma.read16(avail + 4 + 2 * usize::from(q.last_avail % q.size));
        self.q[i].last_avail = q.last_avail.wrapping_add(1);
        let mut chain = Vec::new();
        let mut at = head;
        loop {
            let d = desc + 16 * usize::from(at);
            let (addr, len, flags, next) = (
                self.dma.read64(d),
                self.dma.read32(d + 8),
                self.dma.read16(d + 12),
                self.dma.read16(d + 14),
            );
            chain.push((addr, len, flags));
            if flags & 1 == 0 {
                break;
            }
            at = next;
        }
        Some((head, chain))
    }

    /// Puts a completion in queue `i`'s used ring.
    fn complete(&mut self, i: usize, id: u32, len: u32) {
        let q = &mut self.q[i];
        let used = Self::off(q.addr[2]);
        let slot = usize::from(q.used_idx % q.size);
        self.dma.write32(used + 4 + 8 * slot, id);
        self.dma.write32(used + 8 + 8 * slot, len);
        q.used_idx = q.used_idx.wrapping_add(1);
        self.dma.write16(used + 2, q.used_idx);
    }

    /// The driver rang queue 1: sends everything made available.
    fn process_tx(&mut self) {
        while let Some((head, chain)) = self.take_chain(1) {
            assert_eq!(chain.len(), 2, "a send is a header and a frame");
            assert!(chain.iter().all(|c| c.2 & 2 == 0), "the device may not write a send");
            assert_eq!(chain[0].1, 12);
            let mut header = vec![0; 12];
            self.bus_read(chain[0].0, &mut header);
            let mut frame = vec![0; chain[1].1 as usize];
            self.bus_read(chain[1].0, &mut frame);
            self.sent.push(Sent { header, header_bus: chain[0].0, frame });
            self.complete(1, head.into(), 0);
        }
    }

    /// A frame arrives: it goes into the next buffer the driver posted, after a header. False if
    /// there was no buffer.
    fn receive(&mut self, frame: &[u8]) -> bool {
        self.receive_as(Some(frame), 12 + frame.len() as u32)
    }

    /// As [`receive`](Fake::receive), but says it wrote `written` bytes whatever it wrote.
    fn receive_as(&mut self, frame: Option<&[u8]>, written: u32) -> bool {
        let Some((head, chain)) = self.take_chain(0) else { return false };
        assert_eq!(chain.len(), 1);
        let (addr, len, flags) = chain[0];
        assert_eq!(flags, 2, "a receive buffer is one writable descriptor");
        assert_eq!(len as usize, 12 + layout().max_frame());
        if let Some(f) = frame {
            let mut header = [0u8; 12];
            header[10] = 1; // num_buffers
            self.bus_write(addr, &header);
            self.bus_write(addr + 12, f);
        }
        self.complete(0, head.into(), written);
        true
    }
}

/// The card's BAR as the driver sees it.
struct NetBar {
    dev: Rc<RefCell<Fake>>,
    plain: RefCell<Vec<u8>>,
}

impl NetBar {
    fn rd(&self, o: usize, width: usize) -> u64 {
        assert!(o.is_multiple_of(width) && o + width <= BAR_SIZE, "bad access {o}");
        let d = self.dev.borrow();
        if (COMMON_AT..COMMON_AT + 56).contains(&o) {
            let q = &d.q[usize::from(d.queue_select.min(1))];
            return match (o - COMMON_AT, width) {
                (0, 4) => u64::from(d.dev_select),
                (4, 4) => match d.dev_select {
                    0 => d.dev_features & 0xFFFF_FFFF,
                    1 => d.dev_features >> 32,
                    _ => 0,
                },
                (8, 4) => u64::from(d.drv_select),
                (12, 4) => 0,
                (16, 2) => u64::from(d.config_vector),
                (18, 2) => u64::from(d.num_queues),
                (20, 1) => u64::from(d.status),
                (21, 1) => 0,
                (22, 2) => u64::from(d.queue_select),
                (24, 2) if d.queue_select < 2 => {
                    u64::from(if q.size != 0 { q.size } else { d.queue_max })
                }
                (24, 2) => 0,
                (26, 2) => u64::from(q.vector),
                (28, 2) => u64::from(q.enable),
                (30, 2) => u64::from(d.queue_select),
                (32, 4) => q.addr[0] & 0xFFFF_FFFF,
                (36, 4) => q.addr[0] >> 32,
                (40, 4) => q.addr[1] & 0xFFFF_FFFF,
                (44, 4) => q.addr[1] >> 32,
                (48, 4) => q.addr[2] & 0xFFFF_FFFF,
                (52, 4) => q.addr[2] >> 32,
                other => panic!("unmodelled common read {other:?}"),
            };
        }
        if o == ISR_AT {
            return 1;
        }
        if (DEVICE_AT..DEVICE_AT + 20).contains(&o) {
            return (0..width)
                .fold(0, |v, i| v | (u64::from(d.config[o - DEVICE_AT + i]) << (8 * i)));
        }
        let m = self.plain.borrow();
        (0..width).fold(0, |v, i| v | (u64::from(m[o + i]) << (8 * i)))
    }

    fn wr(&self, o: usize, width: usize, v: u64) {
        assert!(o.is_multiple_of(width) && o + width <= BAR_SIZE, "bad access {o}");
        if (COMMON_AT..COMMON_AT + 56).contains(&o) {
            let mut d = self.dev.borrow_mut();
            let sel = usize::from(d.queue_select.min(1));
            match (o - COMMON_AT, width) {
                (0, 4) => d.dev_select = v as u32,
                (8, 4) => d.drv_select = v as u32,
                (12, 4) => {
                    let sh = 32 * d.drv_select.min(1);
                    d.drv_features =
                        (d.drv_features & !(0xFFFF_FFFFu64 << sh)) | ((v & 0xFFFF_FFFF) << sh);
                }
                (16, 2) => d.config_vector = if d.no_vectors { 0xFFFF } else { v as u16 },
                (20, 1) => {
                    if v == 0 {
                        d.status = 0;
                        d.drv_features = 0;
                        d.q = [Q::default(); 2];
                        d.resets += 1;
                    } else {
                        let mut s = v as u8;
                        if s & 8 != 0 && (d.reject_features || d.drv_features & VERSION_1 == 0) {
                            s &= !8;
                        }
                        d.status = s;
                    }
                }
                (22, 2) => d.queue_select = v as u16,
                (24, 2) => d.q[sel].size = v as u16,
                (26, 2) => d.q[sel].vector = if d.no_vectors { 0xFFFF } else { v as u16 },
                (28, 2) => d.q[sel].enable = v as u16,
                (32, 4) | (36, 4) | (40, 4) | (44, 4) | (48, 4) | (52, 4) => {
                    let (i, hi) = ((o - COMMON_AT - 32) / 8, (o - COMMON_AT) % 8 == 4);
                    let sh = if hi { 32 } else { 0 };
                    d.q[sel].addr[i] =
                        (d.q[sel].addr[i] & !(0xFFFF_FFFFu64 << sh)) | ((v & 0xFFFF_FFFF) << sh);
                }
                other => panic!("unmodelled common write {other:?}"),
            }
            return;
        }
        // The notify area: queue 0's doorbell at NOTIFY_AT, queue 1's four bytes on.
        if o == NOTIFY_AT {
            assert_eq!(v, 0, "queue 0 was rung with another number");
            return; // receive buffers are only used when a frame arrives
        }
        if o == NOTIFY_AT + 4 {
            assert_eq!(v, 1, "queue 1 was rung with another number");
            self.dev.borrow_mut().process_tx();
            return;
        }
        let mut m = self.plain.borrow_mut();
        for i in 0..width {
            m[o + i] = (v >> (8 * i)) as u8;
        }
    }
}

impl Registers for NetBar {
    fn len(&self) -> usize {
        BAR_SIZE
    }
    fn read8(&self, o: usize) -> u8 {
        self.rd(o, 1) as u8
    }
    fn read16(&self, o: usize) -> u16 {
        self.rd(o, 2) as u16
    }
    fn read32(&self, o: usize) -> u32 {
        self.rd(o, 4) as u32
    }
    fn read64(&self, o: usize) -> u64 {
        self.rd(o, 8)
    }
    fn write8(&self, o: usize, v: u8) {
        self.wr(o, 1, v.into())
    }
    fn write16(&self, o: usize, v: u16) {
        self.wr(o, 2, v.into())
    }
    fn write32(&self, o: usize, v: u32) {
        self.wr(o, 4, v.into())
    }
    fn write64(&self, o: usize, v: u64) {
        self.wr(o, 8, v)
    }
}

fn caps() -> (Cfg, Vec<Capability>) {
    let mut c = Cfg([0; 1024]);
    let caps = vec![
        virtio_cap(&mut c, 0x40, 1, 4, COMMON_AT as u32, 56, None),
        virtio_cap(&mut c, 0x54, 2, 4, NOTIFY_AT as u32, 8, Some(4)),
        virtio_cap(&mut c, 0x6C, 3, 4, ISR_AT as u32, 4, None),
        virtio_cap(&mut c, 0x7C, 4, 4, DEVICE_AT as u32, 20, None),
    ];
    (c, caps)
}

type Card = Net<NetBar, model::Shared>;

/// Everything a test needs: the fake card, the driver's device logic, both sides of the packet
/// area.
struct Rig {
    fake: Rc<RefCell<Fake>>,
    net: Card,
    area: Rc<Area>,
    driver: Driver,
    client: Client,
}

fn fake_card(area: &Rc<Area>) -> (Rc<RefCell<Fake>>, NetBar, model::Shared) {
    let dma = Rc::new(Heap::new(net::DMA_NEEDED));
    let mut config = [0u8; 20];
    config[..6].copy_from_slice(&MAC);
    let fake = Rc::new(RefCell::new(Fake {
        status: 0,
        dev_select: 0,
        drv_select: 0,
        drv_features: 0,
        dev_features: OFFERED,
        queue_select: 0,
        config_vector: 0xFFFF,
        queue_max: 256,
        num_queues: 2,
        q: [Q { vector: 0xFFFF, ..Q::default() }; 2],
        config,
        dma: dma.clone(),
        area: area.clone(),
        sent: Vec::new(),
        resets: 0,
        reject_features: false,
        no_vectors: false,
    }));
    fake.borrow_mut().set_link(true, 1000, 1);
    let bar = NetBar { dev: fake.clone(), plain: RefCell::new(vec![0; BAR_SIZE]) };
    (fake, bar, model::Shared(dma))
}

fn start(
    area: &Rc<Area>,
    tweak: &dyn Fn(&mut Fake),
    vector: Option<u16>,
) -> Result<(Rc<RefCell<Fake>>, Card), net::Error> {
    let (fake, bar, dma) = fake_card(area);
    tweak(&mut fake.borrow_mut());
    let (mut cfg, caps) = caps();
    let layout = find_layout(&mut cfg, &caps, &BAR_SIZES).map_err(net::Error::Transport)?;
    let net = Net::start(
        layout,
        [None, None, None, None, Some(bar), None],
        dma,
        DMA_BUS,
        AREA_BUS,
        vector,
    )?;
    Ok((fake, net))
}

fn rig() -> Rig {
    let area = Area::new();
    let (fake, net) = start(&area, &|_| {}, Some(0)).expect("starts");
    // SAFETY: the area is page-aligned test memory of `AREA_SIZE` bytes that lives as long as
    // the rig (which holds the `Rc`).
    let driver = unsafe { Driver::create(area.base, AREA_SIZE) }.unwrap();
    // SAFETY: as above.
    let client = unsafe { Client::attach(area.base, AREA_SIZE) }.unwrap();
    Rig { fake, net, area, driver, client }
}

fn frame(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(31) ^ seed).collect()
}

#[test]
fn it_starts_and_says_what_it_is() {
    let r = rig();
    assert_eq!(r.net.mac(), MAC);
    assert_eq!(
        r.net.link(),
        Link { up: true, megabits: 1000, full_duplex: true },
        "speed and duplex are read"
    );
    let f = r.fake.borrow();
    assert_eq!(f.status, 1 | 2 | 8 | 4);
    assert_eq!(f.drv_features, OFFERED, "only what was wanted, and VERSION_1");
    assert_eq!((f.q[0].size, f.q[0].enable, f.q[0].vector), (256, 1, 0));
    assert_eq!((f.q[1].size, f.q[1].enable, f.q[1].vector), (256, 1, 0));
    assert_eq!(f.config_vector, 0, "configuration changes use the same vector");
}

#[test]
fn features_are_negotiated_and_a_card_that_lacks_what_is_needed_is_refused() {
    let area = Area::new();
    let try_start = |f: &dyn Fn(&mut Fake), vector| start(&area, f, vector).err();
    use transport::Error as T;
    assert_eq!(try_start(&|_| {}, None), None);
    assert_eq!(
        try_start(&|d| d.dev_features = OFFERED & !net::F_MAC, Some(0)),
        Some(net::Error::NoMac)
    );
    assert_eq!(
        try_start(&|d| d.dev_features = OFFERED & !VERSION_1, Some(0)),
        Some(net::Error::Transport(T::NotModern))
    );
    assert_eq!(
        try_start(&|d| d.reject_features = true, Some(0)),
        Some(net::Error::Transport(T::FeaturesRejected))
    );
    assert_eq!(
        try_start(&|d| d.no_vectors = true, Some(0)),
        Some(net::Error::Transport(T::NoVector))
    );
    assert_eq!(try_start(&|d| d.num_queues = 1, None), Some(net::Error::Transport(T::BadQueue)));
    assert_eq!(try_start(&|d| d.queue_max = 1, None), Some(net::Error::Transport(T::BadQueue)));

    // Features nobody asked for are never accepted, even when offered.
    let (fake, _) = start(&area, &|d| d.dev_features = OFFERED | 1 | (1 << 1) | (1 << 15), None)
        .expect("starts");
    assert_eq!(fake.borrow().drv_features, OFFERED);

    // Without STATUS the link is always up; without SPEED_DUPLEX its speed isn't known. The
    // configuration says "down" and "10 Mbit/s" but isn't believed.
    let down = |d: &mut Fake| d.set_link(false, 10, 0);
    let (_, net) = start(
        &area,
        &|d| {
            down(d);
            d.dev_features = OFFERED & !net::F_STATUS
        },
        None,
    )
    .unwrap();
    assert_eq!(net.link(), Link { up: true, megabits: 0, full_duplex: false });
    let (_, net) = start(
        &area,
        &|d| {
            down(d);
            d.set_link(true, 10, 1);
            d.dev_features = OFFERED & !net::F_SPEED_DUPLEX
        },
        None,
    )
    .unwrap();
    assert_eq!(net.link(), Link { up: true, megabits: 0, full_duplex: false });

    // Speeds that mean "don't know", and a link that is down.
    for speed in [0, 0xFFFF_FFFF] {
        let (_, net) = start(&area, &|d| d.set_link(true, speed, 0xFF), None).unwrap();
        assert_eq!(net.link(), Link { up: true, megabits: 0, full_duplex: false });
    }
    let (_, net) = start(&area, &|d| d.set_link(false, 1000, 1), None).unwrap();
    assert_eq!(net.link(), Link::default());

    // A queue the device limits to fewer entries, and an odd limit.
    let (fake, _) = start(&area, &|d| d.queue_max = 100, None).unwrap();
    assert_eq!(fake.borrow().q[1].size, 64);
    // Polling: no vectors.
    let (fake, _) = start(&area, &|_| {}, None).unwrap();
    assert_eq!((fake.borrow().q[0].vector, fake.borrow().config_vector), (0xFFFF, 0xFFFF));
}

#[test]
fn memory_that_cannot_be_used_is_refused() {
    let area = Area::new();
    let go = |dma_len: usize, dma_bus: u64, area_bus: u64| {
        let (fake, bar, _) = fake_card(&area);
        let dma = model::Shared(Rc::new(Heap::new(dma_len)));
        let _ = fake;
        let (mut cfg, caps) = caps();
        let layout = find_layout(&mut cfg, &caps, &BAR_SIZES).unwrap();
        Net::start(layout, [None, None, None, None, Some(bar), None], dma, dma_bus, area_bus, None)
            .err()
    };
    assert_eq!(go(net::DMA_NEEDED, DMA_BUS, AREA_BUS), None);
    assert_eq!(go(net::DMA_NEEDED - 4096, DMA_BUS, AREA_BUS), Some(net::Error::DmaMemory));
    assert_eq!(go(net::DMA_NEEDED, DMA_BUS + 16, AREA_BUS), Some(net::Error::DmaMemory));
    assert_eq!(go(net::DMA_NEEDED, DMA_BUS, AREA_BUS + 16), Some(net::Error::DmaMemory));
    assert_eq!(go(net::DMA_NEEDED, DMA_BUS, u64::MAX - 4095), Some(net::Error::DmaMemory));
}

#[test]
fn frames_sent_arrive_with_a_zero_header_from_private_memory() {
    let mut r = rig();
    // Whatever the service leaves in front of a frame must make no difference: the headroom
    // is full of ones, which a device reading its header from there would take as offloads.
    for slot in 0..layout().slot_count() as u16 {
        r.area.write(layout().frame_offset(slot) - net::HEADER_LEN, &[0xFF; net::HEADER_LEN]);
    }
    // 300 frames, more than the queue holds (256 entries, two for each send): the rest wait
    // in the ring until the card has finished some.
    let frames: Vec<Vec<u8>> = (0..300usize).map(|i| frame(MIN_FRAME + i * 5, i as u8)).collect();
    for f in &frames {
        r.client.send(f).unwrap();
    }
    r.net.pump(Some(&mut r.driver), 0).unwrap();
    assert_eq!(r.net.in_flight(), (0, 128), "the queue was filled and no more");
    for _ in 0..4 {
        r.net.pump(Some(&mut r.driver), 0).unwrap();
    }
    let f = r.fake.borrow();
    assert_eq!(f.sent.len(), 300);
    for (got, want) in f.sent.iter().zip(&frames) {
        assert_eq!(got.header, vec![0; 12], "an all-zero header");
        assert_eq!(got.header_bus, DMA_BUS, "read from the driver's private memory");
        assert_eq!(&got.frame, want, "the frame, byte for byte");
    }
    assert_eq!(r.net.counters().sent as usize, f.sent.len());
}

#[test]
fn slots_come_back_after_a_send() {
    let mut r = rig();
    let free = r.client.free_slots();
    r.client.send(&frame(100, 1)).unwrap();
    r.client.send(&frame(layout().max_frame(), 2)).unwrap();
    assert_eq!(r.client.free_slots(), free - 2);
    assert_eq!(r.net.pump(Some(&mut r.driver), 5), Ok(false));
    assert_eq!(r.net.in_flight(), (0, 2));
    // The card finished them while being rung; the next pump gives them back.
    r.net.pump(Some(&mut r.driver), 6).unwrap();
    assert_eq!(r.net.in_flight(), (0, 0));
    assert_eq!(r.client.collect_sent(), Ok((2, 0)));
    assert_eq!(r.client.free_slots(), free);
    assert_eq!(r.fake.borrow().sent[1].frame, frame(layout().max_frame(), 2));
}

#[test]
fn frames_received_reach_the_service_intact() {
    let mut r = rig();
    r.client.fill().unwrap();
    // The queue holds 256 buffers; the other lent slots wait in the empty ring.
    r.net.pump(Some(&mut r.driver), 0).unwrap();
    assert_eq!(r.net.in_flight(), (256, 0));
    let mut out = vec![0u8; layout().max_frame()];
    let mut total = 0usize;
    for round in 0..3u8 {
        for i in 0..256usize {
            let f = frame(MIN_FRAME + (i * 7) % 1900, round);
            assert!(r.fake.borrow_mut().receive(&f));
            total += 1;
        }
        assert!(!r.fake.borrow_mut().receive(&frame(60, 0)), "no buffer left");
        r.net.pump(Some(&mut r.driver), 1000 + u64::from(round)).unwrap();
        for i in 0..256usize {
            let got = r.client.receive(&mut out).unwrap().expect("a frame");
            assert_eq!(out[..got.len], frame(MIN_FRAME + (i * 7) % 1900, round));
            assert_eq!((got.flags, got.time), (0, 1000 + u64::from(round)));
        }
        assert_eq!(r.client.receive(&mut out), Ok(None));
        // The pump gave the device buffers again for the slots the service lent back.
        assert_eq!(r.net.in_flight().0, 256);
    }
    assert_eq!(r.net.counters().received as usize, total);
    assert_eq!(r.net.counters().errors, 0);
}

#[test]
fn a_received_frame_of_an_impossible_length_goes_straight_back_to_the_device() {
    let mut r = rig();
    r.client.fill().unwrap();
    r.net.pump(Some(&mut r.driver), 0).unwrap();
    // Nothing, less than the header, a header and a frame too short to be one, and just one byte
    // too short.
    for written in [0u32, 5, 12, 12 + MIN_FRAME as u32 - 1] {
        assert!(r.fake.borrow_mut().receive_as(None, written));
    }
    r.net.pump(Some(&mut r.driver), 9).unwrap();
    assert_eq!(r.net.counters().errors, 4);
    assert_eq!(r.net.counters().received, 0);
    assert_eq!(r.net.in_flight().0, 256, "all four buffers were posted again");
    let mut out = vec![0u8; layout().max_frame()];
    assert_eq!(r.client.receive(&mut out), Ok(None), "the service heard nothing");
    // The shortest and longest frames pass.
    for n in [MIN_FRAME, layout().max_frame()] {
        assert!(r.fake.borrow_mut().receive(&frame(n, 3)));
    }
    r.net.pump(Some(&mut r.driver), 10).unwrap();
    assert_eq!(r.client.receive(&mut out).unwrap().unwrap().len, MIN_FRAME);
    assert_eq!(r.client.receive(&mut out).unwrap().unwrap().len, layout().max_frame());
}

#[test]
fn a_device_that_lies_about_a_completion_is_an_error_of_the_device() {
    // More than the buffer holds: the queue refuses it, and stays refused.
    let mut r = rig();
    r.client.fill().unwrap();
    r.net.pump(Some(&mut r.driver), 0).unwrap();
    assert!(r.fake.borrow_mut().receive_as(None, 12 + layout().max_frame() as u32 + 1));
    assert_eq!(r.net.pump(Some(&mut r.driver), 0), Err(net::Error::Queue(queue::Error::BadLength)));
    assert_eq!(r.net.pump(Some(&mut r.driver), 0), Err(net::Error::Queue(queue::Error::Broken)));

    // A completion for a send that was never made.
    let mut r = rig();
    r.fake.borrow_mut().complete(1, 3, 0);
    assert_eq!(
        r.net.pump(Some(&mut r.driver), 0),
        Err(net::Error::Queue(queue::Error::TooManyUsed))
    );
    let mut r = rig();
    r.client.send(&frame(60, 1)).unwrap();
    r.net.pump(Some(&mut r.driver), 0).unwrap(); // the card completes the one send
    r.fake.borrow_mut().complete(1, 0, 0); // and then claims it again, and one never posted
    r.fake.borrow_mut().complete(1, 9, 0);
    assert!(matches!(r.net.pump(Some(&mut r.driver), 0), Err(net::Error::Queue(_))));

    // A chain index outside the queue.
    let mut r = rig();
    r.client.fill().unwrap();
    r.net.pump(Some(&mut r.driver), 0).unwrap();
    r.fake.borrow_mut().complete(0, 1000, 60);
    assert_eq!(
        r.net.pump(Some(&mut r.driver), 0),
        Err(net::Error::Queue(queue::Error::NotInFlight))
    );

    // A device that says it needs a reset.
    let mut r = rig();
    r.fake.borrow_mut().status |= transport::status::NEEDS_RESET;
    assert_eq!(r.net.pump(None, 0), Err(net::Error::Transport(transport::Error::NeedsReset)));
}

#[test]
fn a_service_that_breaks_the_area_is_an_error_of_the_ring_not_the_device() {
    let mut r = rig();
    r.client.send(&frame(60, 1)).unwrap();
    // The service changes the entry after putting it in the ring: a length of 3 bytes. The send
    // ring is the first in the area and its entries start 256 bytes into it.
    let send = layout().ring_offset(pbr_netdev::Ring::Send);
    r.area.write(send + 256 + 2, &3u16.to_le_bytes());
    let e = r.net.pump(Some(&mut r.driver), 0);
    assert!(matches!(e, Err(net::Error::Ring(pbr_netdev::Error::Broken(_)))), "{e:?}");
    assert!(r.fake.borrow().sent.is_empty(), "nothing reached the device");

    // Help the card doesn't offer.
    let mut r = rig();
    r.client.send(&frame(60, 1)).unwrap();
    r.area.write(layout().ring_offset(pbr_netdev::Ring::Send) + 256 + 4, &1u32.to_le_bytes());
    assert!(matches!(r.net.pump(Some(&mut r.driver), 0), Err(net::Error::Ring(_))));
}

#[test]
fn a_link_change_is_reported_once() {
    let mut r = rig();
    assert_eq!(r.net.pump(Some(&mut r.driver), 0), Ok(false));
    r.fake.borrow_mut().set_link(false, 1000, 1);
    assert_eq!(r.net.pump(Some(&mut r.driver), 0), Ok(true));
    assert_eq!(r.net.link(), Link::default());
    assert_eq!(r.net.pump(Some(&mut r.driver), 0), Ok(false));
    // With no service the link is still watched.
    r.fake.borrow_mut().set_link(true, 100, 0);
    assert_eq!(r.net.pump(None, 0), Ok(true));
    assert_eq!(r.net.link(), Link { up: true, megabits: 100, full_duplex: false });
    assert_eq!(r.net.pump(None, 0), Ok(false));
    // A change of speed alone is a change.
    r.fake.borrow_mut().set_link(true, 1000, 1);
    assert_eq!(r.net.pump(None, 0), Ok(true));
}

#[test]
fn with_no_service_no_slot_reaches_the_device() {
    let mut r = rig();
    r.client.fill().unwrap();
    r.client.send(&frame(60, 1)).unwrap();
    assert_eq!(r.net.pump(None, 0), Ok(false));
    assert_eq!(r.net.in_flight(), (0, 0));
    assert!(!r.fake.borrow_mut().receive(&frame(60, 1)), "no buffer was posted");
}

#[test]
fn forgetting_slots_leaves_nothing_in_flight_and_works_again() {
    let mut r = rig();
    r.client.fill().unwrap();
    r.client.send(&frame(80, 4)).unwrap();
    r.net.pump(Some(&mut r.driver), 0).unwrap();
    assert!(r.net.in_flight().0 > 0);
    let sent_before = r.net.counters().sent;
    let resets = r.fake.borrow().resets;

    r.net.forget_slots().unwrap();
    assert_eq!(r.net.in_flight(), (0, 0));
    assert_eq!(r.fake.borrow().resets, resets + 1);
    assert_eq!(r.net.counters().sent, sent_before, "counters are kept");
    assert_eq!(r.net.mac(), MAC);
    {
        let f = r.fake.borrow();
        assert_eq!(f.status, 1 | 2 | 8 | 4);
        assert_eq!((f.q[0].enable, f.q[1].enable), (1, 1));
        assert_eq!((f.q[0].last_avail, f.q[1].last_avail), (0, 0), "the queues start over");
    }
    assert!(!r.fake.borrow_mut().receive(&frame(60, 1)), "no old buffer is left");

    // A fresh open: new rings in a fresh area, as the shared server does.
    let area = r.area.clone();
    // SAFETY: as in `rig`.
    let mut driver = unsafe { Driver::create(area.base, AREA_SIZE) }.unwrap();
    // SAFETY: as in `rig`.
    let mut client = unsafe { Client::attach(area.base, AREA_SIZE) }.unwrap();
    client.fill().unwrap();
    client.send(&frame(90, 7)).unwrap();
    r.net.pump(Some(&mut driver), 0).unwrap();
    r.net.pump(Some(&mut driver), 0).unwrap();
    assert_eq!(client.collect_sent(), Ok((1, 0)));
    assert_eq!(r.fake.borrow().sent.last().unwrap().frame, frame(90, 7));
    assert!(r.fake.borrow_mut().receive(&frame(70, 8)));
    r.net.pump(Some(&mut driver), 3).unwrap();
    let mut out = vec![0u8; layout().max_frame()];
    let got = client.receive(&mut out).unwrap().unwrap();
    assert_eq!(out[..got.len], frame(70, 8));

    // A device that changed its address across the reset is refused.
    r.fake.borrow_mut().config[5] ^= 1;
    assert_eq!(r.net.forget_slots(), Err(net::Error::Changed));
}

#[test]
fn help_and_multicast() {
    let mut r = rig();
    assert_eq!(r.net.set_help(0), Ok(()));
    assert_eq!(r.net.set_help(1), Err(net::Error::BadArgument));
    assert_eq!(r.net.set_multicast(&[[1, 0, 0x5E, 0, 0, 1]], false), Ok(()));
    assert_eq!(r.net.set_multicast(&[], true), Ok(()));
}
