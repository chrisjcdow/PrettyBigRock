# Roxy: what PrettyBigRock looked like on real hardware

Photos and serial logs from M7's visits to Roxy (docs/design/0031-stick-tests-and-stages.md,
section 4), kept small: photos are scaled to 1600 pixels wide. Chris keeps the full-size
originals outside the repository.

- **Visit 1a, 26 November 2026** (`2026-11-26-visit-1a-desktop-a.jpg`, `-b.jpg`): the first
  start of PrettyBigRock on Roxy, from `prettybigrock-stick.img` (a release build of stage 1a,
  written with Rufus). Both photos were taken 8 seconds apart, so they show the same start. The
  desktop is as in QEMU; the files are in memory, since nothing reads the stick until USB
  storage (stage 6). The clock shows UTC: with no system volume there is no user setting for
  the time zone. The keyboard and mouse didn't work (USB input is stage 5).
- **Visit 1a, through UEFI** (`2026-11-26-visit-1a-uefi.jpg`): started from the boot menu (F7).
  The UEFI loader kept the firmware's small mode, which the monitor stretched; the Welcome
  window sits off-centre, over the corner where the clock is, as if placed for a bigger screen
  (not reproduced in QEMU at 1024x768 or 1280x720). The loader now picks the largest mode up
  to 1920x1080 (note 0004, Changes), so the next visit shows whether that was all it was.
- **Visit 2, 1 to 3 December 2026** (Chris's videos are on Impala in `~/roxy-visit2/`). Two
  photos of the screen with `logscreen` are kept here: `2026-12-01-visit-2-usb-storage-a.jpg`,
  where USB storage found the stick's three volumes but neither FAT32 nor RockFS could read
  them, and `2026-12-02-visit-2-usb-storage-b.jpg`, the same with the stick's sense data for
  the failed flush (DEVLOG has what was wrong and how it was fixed). Through UEFI the kernel's report and the device manager's log
  were read from the screen with the `logscreen` boot word, from video frames. The UEFI start
  is 1024x768: the firmware offers nothing larger. Through the BIOS, stage 1b's sticks restarted
  in a loop after the splash (the loader read ACPI tables near 3 GiB with only 2 GiB mapped;
  DEVLOG has the story).
- **M8 visit 1, December 2026** (`m8-visit-1.md` is the visit sheet): the network card's link.
  The logs are the stick's own, `System/logs/start-NNNN.jsonl`, one JSON object a line (the
  log format of note 0032), copied off the stick with no changes:
  - `m8-visit-1a-logs/` (11 and 12 December, the patched stick built from `813469f`): every
    start declined the card as XID 0xfcf, a chip read before it was switched on.
  - `m8-visit-1b-patch-logs/` (14 and 16 December, the patched stick built from `ec05b67`):
    starts 1 to 5 through the BIOS, 6 to 10 through UEFI; the link at 1000 Mbit/s every time.
  - `m8-visit-1b-nopatch-logs/` (16 December, the stick without the PHY patch, also from
    `ec05b67`): the same order of starts; the link at 1000 Mbit/s every time as well.
  - `2026-12-12-m8-visit-1a-desktop.webp`: Chris's screenshot of a visit 1a start through UEFI
    (1024x768, the firmware's largest mode): the photo wallpaper, the Mars clocks (MTC and
    Jezero) beside the local time, 11:48 on 12 December, all as they should be.
- **M8 visit 2, December 2026** (`m8-visit-2.md` is the visit sheet): the network stack on
  PItato's `testnet.py`: DHCP, IPv6, ping, DNS, HTTP, and the clock stepped from NTP. Its logs
  will go in `m8-visit-2-logs/`.
