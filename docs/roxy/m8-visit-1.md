# Roxy, M8 visit 1: the RTL8168E's link (stage 6)

What it shows (docs/design/0043-m8-tests-stages-and-release.md, section 4): Roxy's network card
comes up, through UEFI and through the BIOS, at 1000 Mbit/s full duplex, every time; and whether
Realtek's PHY patch makes any difference (note 0037's open question: do release images carry
it?).

**Before the visit** (Claude, on Impala): two release stick images, both with `log=debug` in
`cmdline.txt` so every step of bringing the link up is logged:

- `roxy-m8-1-patch.img`: built with `PBR_FIRMWARE=/lib/firmware PBR_CMDLINE="log=debug"`, so the
  start-up archive holds `firmware/rtl_nic/rtl8168e-2.fw`;
- `roxy-m8-1-nopatch.img`: built with `PBR_CMDLINE="log=debug"` only.

**Built** (11 December 2026, release builds of `813469f` with Intel's microcode, in
`build/release/roxy-m8-visit1.zip` on Impala, with `roxy-m8-1.sha256`):
`roxy-m8-1-patch.img` (SHA-256 `7b79d51c…7864a1`) and `roxy-m8-1-nopatch.img` (`4f363f45…803795`).

**Visit 1a** (11 and 12 December, the patched stick, five starts through the BIOS and five
through UEFI): every start declined the card as **XID `0xfcf`**, which is what a register
reading all ones gives. The device manager leaves every device switched off until its driver
starts it, and the driver read the chip's version before switching memory accesses on (fixed in
`ec05b67`; a chip reading all ones is now "not answering", never a chip to decline). Nothing
else went wrong in those starts. The time zone, extra clocks and photo wallpaper looked right.

**Visit 1b**, the same steps with sticks built from `ec05b67`: `build/release/roxy-m8-visit1b.zip`
on Impala, `roxy-m8-1b-patch.img` (SHA-256 `e34a3c1a…52d1df52`) and `roxy-m8-1b-nopatch.img`
(`1a900d19…f18c422`).

Results, the patched stick (`roxy-m8-1b-patch.img`); its logs are in `m8-visit-1b-patch-logs/` (and visit 1a's in `m8-visit-1a-logs/`):

| Start | Way in | XID | Patch | Interrupts | Link | Tries | Driver start → link |
|---|---|---|---|---|---|---|---|
| 1 (14 Dec) | BIOS | 0x2c2 | ran, 980 instructions, 964 steps, about 1 s | MSI | 1000 Mbit/s, full duplex | 1 | 3.8 s |
| 2 (16 Dec) | BIOS | 0x2c2 | ran | MSI | 1000 Mbit/s, full duplex | 1 | 4.0 s |
| 3 | BIOS | 0x2c2 | ran | MSI | 1000 Mbit/s, full duplex | 1 | 4.0 s |
| 4 | BIOS | 0x2c2 | ran | MSI | 1000 Mbit/s, full duplex | 1 | 4.0 s |
| 5 | BIOS | 0x2c2 | ran | MSI | 1000 Mbit/s, full duplex | 1 | 4.1 s |
| 6 | UEFI | 0x2c2 | ran | MSI | 1000 Mbit/s, full duplex | 1 | 4.0 s |
| 7 | UEFI | 0x2c2 | ran | MSI | 1000 Mbit/s, full duplex | 1 | 4.1 s |
| 8 | UEFI | 0x2c2 | ran | MSI | 1000 Mbit/s, full duplex | 1 | 4.0 s |
| 9 | UEFI | 0x2c2 | ran | MSI | 1000 Mbit/s, full duplex | 1 | 4.0 s |
| 10 | UEFI | 0x2c2 | ran | MSI | 1000 Mbit/s, full duplex | 1 | 4.0 s |

All ten patched starts came up the same way, through the BIOS and through UEFI: the patch ran
each time (980 instructions, 964 steps, about 1 s), and the link came up at 1000 Mbit/s full
duplex on the first try, about 3 s after auto-negotiation started (a gigabit link needs that
long to agree its speed and train). No start logged an ASPM line, so the firmware leaves PCI
Express power saving off either way.

Results, the unpatched stick (`roxy-m8-1b-nopatch.img`, 16 December); its logs are in
`m8-visit-1b-nopatch-logs/`. Every start logged `no PHY patch given; starting without it`:

| Start | Way in | XID | Interrupts | Link | Tries | Driver start → link | Auto-negotiation |
|---|---|---|---|---|---|---|---|
| 1 (16 Dec) | BIOS | 0x2c2 | MSI | 1000 Mbit/s, full duplex | 1 | 3.3 s | 3.2 s |
| 2 | BIOS | 0x2c2 | MSI | 1000 Mbit/s, full duplex | 1 | 3.4 s | 3.3 s |
| 3 | BIOS | 0x2c2 | MSI | 1000 Mbit/s, full duplex | 1 | 3.3 s | 3.2 s |
| 4 | BIOS | 0x2c2 | MSI | 1000 Mbit/s, full duplex | 1 | 3.9 s | 3.8 s |
| 5 | BIOS | 0x2c2 | MSI | 1000 Mbit/s, full duplex | 1 | 3.4 s | 3.3 s |
| 6 | UEFI | 0x2c2 | MSI | 1000 Mbit/s, full duplex | 1 | 3.3 s | 3.3 s |
| 7 | UEFI | 0x2c2 | MSI | 1000 Mbit/s, full duplex | 1 | 3.4 s | 3.3 s |
| 8 | UEFI | 0x2c2 | MSI | 1000 Mbit/s, full duplex | 1 | 3.8 s | 3.7 s |
| 9 | UEFI | 0x2c2 | MSI | 1000 Mbit/s, full duplex | 1 | 3.7 s | 3.7 s |
| 10 | UEFI | 0x2c2 | MSI | 1000 Mbit/s, full duplex | 1 | 3.4 s | 3.3 s |

**With and without the patch, side by side.** All twenty starts linked at 1000 Mbit/s full
duplex on the first try, through both ways in, with no warnings. Without the patch the link was
up sooner after the driver started (3.3 to 3.9 s, against 3.8 to 4.1 s), because the patch
itself takes about a second to load. But auto-negotiation alone, from starting it to the link
coming up, was quicker and steadier with the patch: 2.75 to 3.02 s (median 3.0) with it, 3.2 to
3.76 s (median 3.3) without, three of those ten near 3.7 s. Either way the link was up before
the desktop was ready (about 6 s after start).

**Roxy's network**: this visit needs no network at all, only something at the other end of the
cable to agree a speed with: a cable straight to **PItato**'s Ethernet port (Chris's Raspberry
Pi 5, gigabit, otherwise on the home network only by Wi-Fi, so the cable joins nothing to it).
PItato's own Linux will ask the cable for an address and get no answer, which is harmless; it
must not be set to share its Wi-Fi onto its Ethernet. Nothing in stage 6 sends or receives a frame on Roxy:
there is no network service yet to open the card and lend it buffers, so this visit is about
the link alone. Counting received frames (note 0037's Testing) moves to visit 2, when the
service exists. For visit 2 the same cable, with PItato running `tools/testnet.py` (stage 7,
reading and writing frames on its Ethernet port directly) as Roxy's whole network: its own DHCP, DNS and NTP (on three addresses, so Roxy's clock can be stepped: note 0043, Changes), and no way
out to the internet or the home network (note 0043, section 2). Only visit 3 (real websites)
needs a way out, which a travel router of Roxy's own can give later.

## Steps

1. Write `roxy-m8-1-patch.img` with Rufus (Cancel if Windows offers to format).
2. Start Roxy from it **ten times**: five through **UEFI** (boot menu, **F7**, the stick's UEFI entry)
   and five through the **BIOS** entry, letting the desktop appear each time, then Start → Shut
   down. Ten, because the stick keeps the logs of its ten newest starts (`System/logs/`).
3. Nothing needs photographing: the logs on the stick hold every line. If a start looks wrong
   on screen, a photo of it helps.
4. Bring the stick back to Impala: I copy `System/logs/` off it (`tools/rockfs.py`).
5. Write `roxy-m8-1-nopatch.img` to the stick and repeat 2 and 4.
6. If a start shows no link at all (the network light on Roxy's socket stays dark), unplug and
   replug the cable once and note whether the light then comes on. That is the "link changed"
   path, which the logs show too.

## What I look for in the logs

- `devmgr: … 10ec:8168 …: rtl8168.` and the driver's first line:
  `rtl8168: RTL8168E (XID 0x2c2), address …, PHY patch used|not used, MSI`.
- At debug: `rtl8168: resetting the PHY (try N)`, `auto-negotiation started`, and then
  `rtl8168: link up, 1000 Mbit/s, full duplex, after N tries`. Any start that needed more than
  one try, or never came up, is what Linux's own driver showed on Roxy; the times between the
  lines say how long the link took.
- `PCI Express power saving (ASPM) switched off` (present if the firmware had it on).
- Any `declining the card: XID …` (a different chip from the one Linux reported): the visit
  stops there, and the XID goes into note 0037.
- `the chip can't be started: …` or `the card failed (…)`: the driver ended and was restarted;
  the reason is in the line.

Results go into DEVLOG and note 0037 (whether release images carry the patch).
