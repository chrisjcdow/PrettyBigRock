# 0037: Network devices: `pbr.net`, virtio-net and the RTL8168

Status: Accepted · 7 December 2026, accepted 8 December 2026 (from its key decisions) · Built 10 December 2026 (M8 stage 6) · Related: DESIGN.md sections 7.1 and 11, notes 0008 (rings,
section 6), 0010 (device access and DMA), 0011 (the device manager and drivers), 0012
(restarting drivers), 0027 (shared interrupt lines), 0034 (being told), 0036 (random numbers),
0038 (the network stack); `docs/m8-plan.md` (Q1); milestone M8

## The problem

A network card sends and receives **frames**: Ethernet's unit, up to 1514 bytes, each starting
with the hardware addresses of where it is going and where it came from. Everything else in
networking (addresses, connections, names) is built from frames by the network stack (note
0038). This note decides what a network driver offers the stack, and the first two drivers:

- **virtio-net**, the network card QEMU offers, on both architectures, which every automatic
  test uses;
- **the RTL8168E** in Roxy (`docs/m8-plan.md`, section 1: XID `0x2c2`, Linux's
  `RTL_GIGA_MAC_VER_33`), the first real network card, whose link Linux's own driver often
  failed to bring up at start.

Frames arrive whenever someone sends them, at up to about 80,000 full-size frames a second on a
gigabit link (1.49 million of the smallest),
and their contents come from anyone. The interface has to move them quickly, and neither side
may be able to hurt the other through the memory they share.

## Key decisions

1. **One interface, `pbr.net`, for every network card**, with a new device class, `Network`.
   Its only client is the network service (note 0038); opening again takes the card over and
   takes back the earlier caller's area and doorbells, so a service that crashed is never
   locked out (as `pbr.input` does).
2. **Frames move through a shared packet area and four rings** (note 0008's ring format): frames
   to send, frames sent, empty buffers for receiving, frames received. The packet area is
   DMA memory the device manager gives the driver for sharing (the manifest's `buffers 1 2M`),
   mapped by the network service too.
3. **Sending copies nothing; receiving copies once.** The service writes a frame straight into a
   buffer the card reads. A received frame is copied out by the service before it looks at it
   (note 0008's rule: never parse what the other side can still change), which is the one copy.
4. **Neither side trusts the other.** The driver checks every slot number and length the service
   sends before giving it to the card; the service checks every slot and length the driver
   reports. A broken ring is reported and reopened, never a crash. Both halves are one host-
   tested, fuzzed library, `lib/netdev`.
5. **The link going up or down is told, not polled** (note 0034): a doorbell bit, then the
   service asks `link`. A link that never comes up is the driver's problem to retry (section 6).
6. **A driver that crashes is restarted** (note 0012) and the service opens it again; frames in
   flight are lost, which networks expect and every protocol above recovers from. Nothing else
   notices.
7. **Help from the card (checksums, splitting large sends) is optional and off at first.** The
   stack computes and checks every checksum itself until it passes all its tests; then the
   help is switched on where the card offers it, and the hostile-network tests run both ways.
8. **The RTL8168 driver is written from documented behaviour, never from Linux's or Realtek's
   code** (GPL-2.0 only, which can't be mixed into our GPL-3.0 code). It supports the RTL8168E
   first and declines the other versions until each is tested.
9. **Its PHY patch is optional firmware** (DESIGN.md section 14): `rtl8168e-2.fw`, taken from a
   path given to the build tool, carried in the start-up archive, given to the driver by the
   device manager when its manifest names it, checked as untrusted data. The driver works
   without it, and Roxy's visits compare the two.

## The design

### 1. The packet area

The packet area is DMA memory, the driver's one display-style **buffer** (the manifest's
`buffers 1 SIZE`, note 0020, section 4): a piece of DMA memory of its own that the driver may
pass on, which the device manager zeroes but doesn't take back when the driver ends, so a service
still mapping it is never left touching freed memory.

**Its size is the driver's choice** (64 KiB to 16 MiB), as other systems size a card's buffers to
its speed: 2 MiB for a gigabit card now, more for faster cards and jumbo frames later. Everything
else follows from the size and the slot size, and the area **describes itself** in a header the
driver writes at each `open`:

| Offset | Size | What |
|--------|------|------|
| 0 | 4 KiB | the **header** (64 bytes used) |
| 4 KiB | 4 × `ring_space` | the four rings (note 0008's layout; 16-byte entries), each with the smallest power of two of entries greater than the slot count, in whole pages |
| `slots_at` | `slot_count` × `slot_size` | **slots**, numbered from 0: as many as fit |

The header, little-endian: `"PBRN"`, version (u16, 1), 0 (u16), then u32s: slot size, slot count,
headroom, ring entries, where the rings start, each ring's space, where the slots start; the rest
of its 64 bytes 0. The service reads it once at `open` and accepts it only if every field is
exactly what a driver works out from the slot size, slot count and headroom, and the whole fits
in the memory it mapped; anything else is a broken area (decision 4). Slots are 2 KiB now; a
power of two up to 16 KiB is allowed, for jumbo frames later. A 2 MiB area has 982 slots, with
rings of 1024 entries.

The packet area is the one memory object the driver gives the service; the descriptors the card
reads stay in the driver's own DMA memory (the manifest's `dma`), which the service never sees,
so the service can't point the card at anything. The service keeps five slots in eight lent for
receiving, since frames arrive unasked and in bursts, and the rest for sending. How many frames
a card can hold at once is set by its own descriptor ring (256 on both cards now), so a larger
area only helps with a larger descriptor ring too.

**A slot** holds one frame, which starts **64 bytes in** (the headroom), so a driver can put its
card's own header in front without moving the frame (virtio-net's 12-byte header, section 5),
and can be at most the slot's size less the headroom (**1984 bytes** in a 2 KiB slot) after it;
a card may say less (`max_frame`), and the driver refuses anything longer. Ethernet's usual largest frame is 1514 bytes (1518
with a VLAN tag); larger "jumbo" frames are an open question.

**Who owns a slot.** Every slot belongs to exactly one side at a time. At `open` the service owns
them all. It gives slots to the driver by putting them in the *send* ring (with a frame) or the
*empty* ring (to be filled); the driver gives them back through *sent* and *received*. A side
that gets back a slot it doesn't think it lent, or one twice, treats the ring as broken
(decision 4).

### 2. The rings

Four rings, each a fixed-size ring of 16-byte entries, little-endian:

| Ring | Producer | Entry |
|------|----------|-------|
| `send` | service | `slot` u16, `length` u16, `flags` u32 (help asked of the card, section 4), 8 bytes reserved (0) |
| `sent` | driver | `slot` u16, `status` u16 (0 sent; 1 the card refused it), 12 bytes reserved |
| `empty` | service | `slot` u16, 14 bytes reserved |
| `received` | driver | `slot` u16, `length` u16, `flags` u32 (what the card checked, section 4), `time` u64 (nanoseconds since start, when the driver saw it) |

Each ring has more entries than there are slots, so a ring is never full while its side holds a
slot it could put in it. Doorbells are one notification each way, with bits: from the service,
`SEND` (bit 0) and `EMPTY` (bit 1); from the driver, `SENT` (bit 0), `RECEIVED` (bit 1) and
`LINK` (bit 2). Each side waits only when its rings are empty, and asks for a doorbell
(`consumer_waiting`) only then, so under load nobody is woken for every frame.

A driver that runs out of empty slots drops what arrives (the card counts it) rather than
waiting: a network must never be able to make a driver block.

### 3. `pbr.net`

```
/// A network card (docs/design/0037-network-devices.md). Served by network drivers; its only
/// client is the network service.
interface pbr.net version 1;

struct NetInfo {
    /// The card's hardware (MAC) address.
    address: array<u8, 6>,
    /// The largest frame it sends and receives, without the 4-byte checksum Ethernet adds.
    max_frame: u32,
    /// What it can do for the stack (section 4): bit 0 checks IPv4 header checksums, bit 1
    /// checks TCP and UDP checksums, bit 2 fills them in when sending.
    help: u32,
}

@1 fn info() -> (info: NetInfo, model: string<64>) error NetError;
/// The packet area (section 1), the doorbell the driver rings, and the one the service rings.
/// Opening again takes the card over from the earlier caller.
@2 fn open() -> (area: handle<memory>, to_service: handle<notification>,
    to_driver: handle<notification>) error NetError;
/// Whether the cable is connected and working, and at what speed.
@3 fn link() -> (up: bool, megabits: u32, full_duplex: bool) error NetError;
/// Which multicast addresses to receive, beyond the card's own address and broadcast (IPv6
/// needs some: note 0038). More than 32, or `all`, receives every multicast frame.
@4 fn set_multicast(addresses: list<array<u8, 6>, 32>, all: bool) -> () error NetError;
/// Turns the card's help (section 4) on or off; off when opened.
@5 fn set_help(help: u32) -> () error NetError;
/// Counters since the driver started, for `pbr.sysinfo` and for finding faults.
@6 fn counters() -> (sent: u64, received: u64, dropped: u64, errors: u64) error NetError;

flexible enum NetError {
    /// The card failed or answered nonsense.
    DeviceError @2,
    BadArgument @3,
    /// The card has been taken away (a USB adapter, later).
    Gone @4,
}
```

`pbr.devices` gains `Network @9` in `DeviceClass`, and the device manager's manifest language
gains `class network`. There is no "promiscuous" mode (receiving every frame on the wire): no
part of M8 needs it, and a packet-capture tool would need a capability of its own.

### 4. Help from the card

When `set_help` has turned it on, `received` entries say in `flags` what the card checked
(bit 0 the IPv4 header checksum was right; bit 1 the TCP or UDP checksum was right), and the
service may then skip checking them; a `send` entry's flags can ask the card to fill in the
checksum (bit 0, with the offsets in the reserved bytes). Until note 0038's tests pass with help
off, the service never turns it on. Splitting large sends into frames (TSO) and joining received
ones (LRO) wait until measured to matter.

### 5. virtio-net

`drivers/virtio-net` (`match pci 1af4:1041`, and the older `1af4:1000`), built on `lib/virtio`
as `drivers/virtio-blk` is:

- Features accepted: `VERSION_1`, `MAC` (the address in the configuration space) and `STATUS`
  (the link state, with a configuration-change interrupt for `LINK`). Checksum help (`CSUM`,
  `GUEST_CSUM`) only for section 4. Nothing else; no merged buffers.
- One receive and one transmit queue. Each queue entry points into a slot, 12 bytes before the
  frame, for virtio-net's header (all zero when sending without help).
- QEMU gives the boot configurations a virtio-net card on user-mode networking (`-netdev user`),
  with a DHCP and a DNS server and the host at `10.0.2.2`; note 0043 adds a second card for the
  hostile-network tests.

### 6. The RTL8168E

`drivers/rtl8168` (`match pci 10ec:8168`), with its chip logic in `lib/rtl8168` so it is host-
tested against a fake chip, as `lib/ahci` is.

- **Which chip.** The driver reads the transmit configuration register's XID (`(TxConfig >>
  20) & 0xfcf`) and serves only those it knows: `0x2c0` to `0x2c7` (the RTL8168E) at first. Any
  other is declined (note 0030's `decline`) with its XID in the log, so a newer card is reported,
  not driven wrongly. Each further version is added when there is a machine to test it on.
- **Registers.** The usual RTL8168 set, in its memory-mapped registers (BAR 2): the address
  (`IDR0`), command, interrupt mask and status, transmit and receive configuration, the C+
  command register, the descriptor ring addresses, and the PHY's registers through `PHYAR`.
  Descriptors are 16 bytes: an ownership bit, end-of-ring, first and last segment, length, and
  the buffer's bus address (a slot's).
- **Starting.** Reset the chip and wait for the reset bit to clear (bounded, note 0033's rule 13);
  read the address; switch off PCIe power saving (ASPM) for the device, which the open drivers
  do for this family because its links drop with it on; set up the descriptor rings; apply the
  RTL8168E's PHY settings, and the patch if it was given (below); reset the PHY and start
  auto-negotiation (agreeing a speed with the other end).
- **The link at start** (Roxy's trouble under Linux). The PHY tells of a change through an
  interrupt (`LinkChg`); the driver then reads the PHY status register and rings `LINK`. If no
  link has come up 5 seconds after starting auto-negotiation, the driver resets the PHY and
  tries again, up to five times, then reports the link down and keeps trying every 30 seconds.
  Every step is logged at `debug` (note 0032), so a Roxy visit with `log=debug` shows exactly
  where a link stopped.
- **Interrupts**: MSI where the device has it (Roxy's does), a shared line otherwise (note 0027).
  On an interrupt the driver masks the card's interrupts, handles every finished descriptor,
  then unmasks them, so a flood of frames costs one wake-up per batch, not one per frame.

**The PHY patch** (`rtl8168e-2.fw`). Its format, as linux-firmware ships it, is a short header
(a name and a version) followed by a list of 32-bit instructions in a small language for writing
and reading PHY registers (write, read, OR or AND into a value, skip if equal, a few more). The
driver's `lib/rtl8168` checks it whole before using any of it: every instruction known, every
register one of the PHY's 32, every jump inside the list (none to itself), waits short, the list's
length within bounds; and then runs it with a bound on instructions carried out and time waited,
since Realtek's own file loops to poll a register (Changes).
It is fuzzed (note 0033), since it comes from outside. The device manager gives it to the driver
as a read-only memory object when the manifest says `firmware rtl_nic/rtl8168e-2.fw` and the
start-up archive holds it. **Release images carry it** (decided on Roxy, Changes). It is never
in the repository: `cargo xtask firmware` fetches it from linux-firmware into `build/firmware`,
and the build tool puts it in the archive when `PBR_FIRMWARE` names a folder holding it (that
one, or a Linux distribution's `/lib/firmware`, plain or compressed with zstd). The build
accepts only the bytes tested on Roxy, pinned by their SHA-256 sum in `xtask/src/firmware.rs`,
so CI's build of a release and Impala's match; a folder without it, or with another version, is
an error. Without `PBR_FIRMWARE` the driver runs without the patch and logs that it did. Its
licence (linux-firmware's `LICENSES/LICENSE.r8169`) lets it be redistributed with Realtek's
copyright notice accompanying it, so the notice goes beside it in the archive and on the boot
partition (`PBR/firmware/rtl_nic/r8169.txt`); it is listed in DESIGN.md section 14 under
firmware.

### 7. In the device manager

- `class network` in manifests; `firmware PATH` (a file in the start-up archive's `firmware/`
  folder, given read-only at start; a missing one is not an error, the driver is told it's
  absent).
- Starting the network service, which watches for `Network` devices (note 0034's `watch` on
  `pbr.devices`) and opens each, is note 0038's.

## Testing

- **`lib/netdev`**, host tests: both sides of the rings against a hostile other side (slots out of
  range, given back twice, lengths too long, rings broken mid-way), and fuzzed.
- **`lib/rtl8168`**, host tests against a fake chip: start-up, sending and receiving, descriptors
  the "card" hands back wrong, a link that comes up late, never, or flaps; the PHY patch's checks
  against every malformed list, and fuzzed.
- **The self-test boot** (before the stack exists, stage 6): the root program's network test opens
  `pbr.net` on virtio-net, sends an ARP request ("who has 10.0.2.2?") as a raw frame and checks
  QEMU's answer; then the driver is crashed four ways and the test opens it again and repeats.
  The service's side is tested by the same test with slots and lengths a hostile client would
  send, which the driver must refuse.
- **Roxy** (stage 6's visit): the link comes up, at 1000 Mbit/s full duplex to Chris's router, on
  20 starts in a row, through UEFI and the BIOS, with the PHY patch and without
  (`docs/roxy/m8-visit-1.md`). Receiving and counting frames moves to stage 7's visit: until
  the network service opens the card, nobody lends it buffers.

## Alternatives considered

- **Copying in the driver both ways**: simpler, since the service would never see DMA memory, but a
  second copy of every frame sent, for no safety gained: a frame being sent can't hurt anyone if
  the service changes it while the card reads it.
- **The service's own memory as the card's buffers** (receiving with no copy): the card would then
  write into memory the service owns, which goes away if the service crashes while the card is
  still writing. With no IOMMU (Roxy) that is a write into freed memory. Kept in the driver's DMA
  memory, which outlives either process safely (note 0010).
- **One ring each way** with mixed entries: fewer doorbells, but every entry would need a kind,
  and the slot ownership checks become harder to state.
- **Linux's driver as a guide to copy**: excluded by licence and by D13.

## Open questions

- Jumbo frames (up to 9000 bytes), for home servers (M14): slots of 2 KiB won't hold them; a
  chained form or larger slots.
- A random hardware address per network, for privacy (for Wi-Fi especially, Beyond).
- Several queues and cores for one card, at speeds beyond a gigabit (M14).

## Changes
- 25 December 2026 (the network stack's review): the service asks about a card's link after opening
  it, not before, so a change between the two isn't lost; the RTL8168's interrupts come back on
  after a broken ring; the virtio queue reads a used entry only after the index that covers it (a
  fence ARM64 needs); a card that can't be attached is tried again; and a card is known by its
  hardware address, since the device manager numbers its devices afresh when it restarts.

- 16 December 2026: **release images carry the RTL8168E's PHY patch** (Chris's decision, on my
  recommendation, after Roxy's visit 1b, `docs/roxy/m8-visit-1.md`). Twenty starts, ten with
  the patch and ten without, through the BIOS and UEFI, all linked at 1000 Mbit/s full duplex on
  the first try. With the patch, auto-negotiation was a little quicker and steadier (2.75 to
  3.02 s against 3.2 to 3.76 s); loading it costs about a second, while the rest of the system
  starts, so the link is still up before the desktop. Realtek ships the patch to correct the
  PHY's behaviour in ways one cable and one partner can't show, and the test found no cost that
  matters. So the build now pins the file by its SHA-256 sum, fetches it with `cargo xtask
  firmware`, refuses any other version, treats a missing file as an error when `PBR_FIRMWARE`
  is given, and puts Realtek's notice beside it as its licence asks (section 6).

- 11 December 2026: Chris accepted stage 6's changes below (open taking over on my
  recommendation, and the patch's bounded loops, the PHY settings and multicast), and asked
  whether 896 slots were enough. They are for a gigabit card (each card holds only 256 at once in
  its descriptor ring), but a fixed layout would have had to change for faster cards and jumbo
  frames once the network service relied on it, so the area now **describes itself**: its size
  is the driver's choice in its manifest, and a checked header says how it is laid out
  (section 1). 2 MiB gives 982 slots. The opening line's 80,000 frames a second was for
  full-size frames only.

- 10 December 2026 (stage 6, built): the PHY patch may loop (Realtek's `rtl8168e-2.fw` polls a
  register up to 20 times with a jump back), so loops aren't refused; each run is bounded to
  200,000 instructions and 2 seconds of waits instead, and a jump to itself or before the start
  is refused. The driver writes none of the chip-specific PHY settings Linux's driver keeps in
  tables of its own (they aren't documented); the patch carries Realtek's. Multicast on the
  RTL8168E is all or nothing until its hash filter is tried on Roxy. The firmware file reaches
  the driver as read-only memory holding its length and then its bytes (`role::FIRMWARE`).
  virtio-net gives the card's 12-byte header from the driver's private memory for sending (so
  the service can't ask the device for anything), and the device writes its received header
  into the slot's headroom. The self-test's network test runs on x86-64 UEFI, the Roxy-like
  configuration and ARM64 at EL1, on QEMU's own router, until `testnet.py` (stage 7).

- 10 December 2026 (stage 6, building `lib/netdev`): the packet area is the driver's one
  `buffers` object, not its `dma` (which keeps the card's descriptors), since only that kind of
  DMA memory may be passed on and survives the driver ending; 896 slots, not 1024, since 1024
  slots and the rings don't fit in 2 MiB; and a second `open` takes the card over instead of
  being refused, so a network service that crashed can open it again.

- 8 December 2026: accepted by Chris from its key decisions.
- 7 December 2026: first draft.
