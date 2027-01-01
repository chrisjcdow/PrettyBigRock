# PrettyBigRock: where things stand

Read this first in every session, and update it at the end of every stage (and whenever
something here stops being true). Until 16 November 2026 it was kept in the claude.ai Project
as `claude/status.md`; the repository's copy is now the one that counts.

Updated 1 January 2027: **M8 is in stage 11, its last; the paragraphs below tell it in the order it was
built, so the newest is further down.** Stage 7 (the stack, note 0038): `lib/net` is
done (126 host tests, the `testnet.py` cross-check, fuzzed). Kernel 1.7 (the wall clock, and
`handle_info` naming originals). **`services/net` runs**: it finds cards through the device
manager (a thread per card wakes the one main thread), gets addresses by DHCP and SLAAC, keeps
the clock by NTP, and serves `pbr.network.control` (grants), `pbr.network` and `pbr.socket`,
sockets being capabilities derived from their grant. `lib/socket` is the app's side of TCP's
rings. The self-test pings QEMU's router, sends UDP and 600 KiB of TCP each way over loopback,
checks a `local` grant's refusals, and takes a grant back. Manifests and rules have
`network local|internet`, `network listen PORT` (`allow APP network ...`, `deny APP network`,
`allow APP listen PORT`); the sandbox manager gives a granted app `pbr.network` at role 1006;
the shell has `network internet`. The EFI system partition grew to 128 MiB (note 0004).
The shell has `net`, `ping HOST [COUNT]`, `lookup NAME` and `fetch URL [FILE]`
(HTTP/1.1, `https://` too, redirects followed; `fetch` alone is still the summary); `pbr.sysinfo` reports the network; `grants APP` and the
permissions viewer show an app's network and its open sockets, and `revoke APP network` takes
it back. The users service keeps the stable-address secret in `System/network/secret`. The
shell self-test types the network commands into the sandboxed shell, over loopback.
CI passed on `e222168` (all four configurations, both boots). Since (18 December, CI green on
`ff6338a`): apps ask for the network again after the network service restarts (note 0038,
Changes); the boot tests run on `testnet.py` as note 0043 plans (x86-64 UEFI both families,
ARM64 UEFI IPv6 only), with hostile mode's six attacks over each family; hostile mode found a
lost wake-up in `granite::ring` (full fences now, note 0008) and an unanswered zero-window probe
in `lib/net`. **Next**: Roxy visit 2
(`docs/roxy/m8-visit-2.md`, the stick `build/release/roxy-m8-visit2b.zip`, tried first in QEMU
against `testnet.py`), with PItato running `testnet.py --raw eth0` as Roxy's whole network
(Chris, 16 December). Stage 8a (TLS and HTTP, note 0039) has begun: `lib/crypto` has fiat-crypto's
vendored fields, X25519, Ed25519 on them, HMAC/HKDF, P-256/P-384 (ECDH, ECDSA checking), RSA
checking and ML-KEM-768/1024, each checked against its standard's vectors and OpenSSL 3.5.
Since then: AES-GCM and AES-SIV; `lib/x509` (DER, certificates, path
building, names, Mozilla's 113 roots by `cargo xtask roots`); `lib/tls`, a TLS 1.3 client that
works with OpenSSL's server in every suite and group, the post-quantum hybrid included;
`fetch https://` in the shell; and HTTPS in the self-test through PrettyBigRock's own stack.
**Waiting on Chris**: Roxy visit 2. Done since: `lib/crypto`, `lib/x509`, `lib/tls` and
`lib/http` are MPL-2.0 (25 December; Chris left the choice to Claude);
Wycheproof's vectors, `lib/http` (fuzzed), and `fetch URL FILE`. The AES instructions are used on x86-64,
and the value barrier is in (note 0039, Changes). 25 December: kernel interface 1.8 tells ARM64
programs which instructions they have, and AES uses them there too; `cargo xtask timing` checks
that timings don't depend on secrets (it found a leak in Ed25519 signing, fixed); and the clock
is set by servers that prove their time (NTS, note 0039, section 7). **Done 25 December**:
stage 8b, the review that tries to break it all, in separate sessions, a part each. Four rounds,
all fixed (note 0039, Changes, and the DEVLOG): the cryptography, certificates, TLS and HTTP came out
clean in round 3, the clock in round 4. **The network stack's own
review** (Chris agreed, before stage 9): round 1, four sessions, about ninety findings, fixed with
tests (note 0038, Changes; the list and what is left in `~/pbr-wt/net1/ledger.md` on Impala);
rounds 2 and 3 on the fixes, the last finding six small faults, also fixed. **Stage 9** (releases, note 0042) has begun: reproducible builds
(`xtask/src/repeat.rs`, `cargo xtask compare`; the CI job that builds twice is still to come) and
`lib/release` (signed manifests, key lists; fuzzed), `cargo xtask keys` and `sign`, `lib/slots` (which
of two systems starts), and public test keys in `keys/test`. Both loaders check a
slot's signatures and files before they start it, from the same files on the EFI system partition,
which has room for two systems. Both keep to the boot state
(`lib/slots`): an update gets one try, then the other slot. The boot partition is read-only but
through `pbr.storage.boot`, and `lib/update` installs an update. **`services/update`** serves
`pbr.update`: the shell's `update FILE` (administrators), `update` alone to see what runs and waits, and
the root program's `good` after a good start (the user can work, and a minute with nothing
restarting or given up on). The build makes `.pbu` files; `PBR_DESKTOP_ONLY=text` runs just the boots
that install one. After a good start the
update's loaders replace the old ones. An update can bring a new key list, signed by the root
keys (`cargo xtask keys replace`). The UEFI loaders are signed for Secure Boot, with
a public test key (`xtask/src/authenticode.rs`, `secureboot.rs`). `cargo xtask build --for-release` and
`cargo xtask release` make a release (`xtask/src/release.rs`), once Chris has made the release keys; until
then everything built says that it is a development build. The image writer (`tools/writer`) is for
Linux and Windows, with a window there; `cargo xtask writer` builds both, and a release has them. It hasn't
met a real stick yet. **What Claude can do of stage 9 is built (27 December)**; the release keys, a real
stick and the optional try of Secure Boot on Harriet (`cargo xtask secure-boot-trial`,
`docs/roxy/harriet-secure-boot.md`) are Chris's. **Stage 10 is built (27 December)** (note 0044): `data/worlds` holds 48 worlds with
their sources, `cargo xtask worlds` compiles it into `lib/worlds`, whose answers agree with JPL
Horizons'; any can be an extra clock, and those with a time of day the time zone. CI passed on `dfbc9cf` on all four
configurations. **Stage 11 has begun: the soak test** (note 0043, section 4a): `cargo xtask soak --hours N` drives
the desktop for as long as asked while the system counts itself (`soak` on the kernel's command line,
`kernel/src/census.rs`, `services/root/src/soak.rs`), stops services on purpose, and judges the counts
(`xtask/src/soak.rs`; `cargo xtask soak-check FILE` for any log). An 80-minute trial passed, 17 rounds with every
service stopped. Still to run: 72 hours (tell
Chris first: no other boot test can run on Impala meanwhile). **Terminal has the network** (30 December, Chris agreed; note 0038,
Changes): `fetch`, `ping` and `lookup` work on the desktop, whose boot test and the soak test's rounds now
fetch a page. A 36-minute soak run with that passed (30 December: 8 rounds, 31 services stopped, memory flat).
**The first 72-hour run (from 30 December 2026) found a leak, so it couldn't pass**; it ended at 49.7 hours, when
Impala was restarted. The display service grew by about 148 KB a round. **Two causes, both proved by a self-test and
fixed (1 January 2027)**: dropping a `JoinHandle` lost the thread's 128 KiB stack for good (each screenshot is drawn
by a thread that nobody joins; note 0009, Changes), and the kernel left every ended thread's message page mapped,
about 12 KiB with its page tables, joined or not (note 0006, Changes). The self-test ("threads nobody joins",
`services/root/src/threadtest.rs`): 64 threads kept 9,612 KiB before, 144 KiB now. CI passed on `e8a5e95` on all four
configurations. **A three-hour soak then passed** (1 January, 37 rounds, none wrong; `~/pbr-wt/soak-3h/`): the
display service stayed at 18.7 MB in all 18 counts, never more than 4 KiB from where it began.
**The second 72-hour run is under way**, with Chris's agreement: from 23:58 on 1 January to about midnight on
4 January, as the user unit `pbr-soak-72h` on Impala (`systemctl --user status pbr-soak-72h`), which outlives the
session that started it. Output, and at the end the counts and exit code, in `~/pbr-wt/soak-72h-2/`. Until it
ends: no other boot test on Impala, no build in `~/pbr-wt/windows`, no restart.
The first run's counts and logs are in `~/pbr-wt/soak-72h/` (`kept-at-49h.txt`, `screen-at-49h.txt`, `output.txt`). (The bump at
45 to 49 hours is no leak: the census then fell while Terminal and the test stick were open.)
Impala is shared: Chris's human simulator (ollama, both GPUs) and an Android emulator ran beside it from the
start, with the swap full, so look at the machine's own load before blaming the system for a slow round.
**The Secure Boot key shares the release keys' secret** (30 December, note 0042, Changes), so nothing is left to
decide before Chris makes the real keys.
Visit 2's new stick, `roxy-m8-visit2b.zip`, was tried in QEMU, and is ready.
**The capability review of M8 is done** (27 December). Read: `services/update`, `lib/update`, storage's
boot partition, the supervisor's lookups, the network service's grants, the sandbox manager's network, opener and
capture flag, the users service's `update` and `network_control`, `ENTROPY` and `CLOCK`, and `lib/fsserve`'s
drafts, `handle_info`'s originals, `lib/manifest`'s network rules, `give_network_secret` and the soak's own
words. **Found and fixed**: the boot stick, pulled out and put back,
had its loaders' partition opened for writing (note 0030, Changes). **The planted leak was caught** (six hours,
27 December), and the same run found that the log was no longer kept once storage had restarted (note 0032,
Changes), also fixed. **Each restart of the network service also cost 64 MiB** until the session ended
(note 0038, Changes), fixed. The growth the leak run flagged in endpoints and the root program's budget comes from the planted leak
itself, which keeps old network services alive. CI's run on `fb1b495` had 7 boots of 8 pass; in the
eighth, x86-64 UEFI's self-test, QEMU 8.2.2 itself crashed (SIGSEGV) just after the device manager started,
the fault known since M6; the same code passed all 8 when run again, and so did `e836f01` (28 December).
CI now keeps a crashed QEMU's core dump and backtrace, as Stress does. **The documents say what M8 built**
(28 December): README, ROADMAP, DESIGN.md, and the Status lines of notes 0035 to 0042 and 0044; note 0043's,
and the words "being finished" in README and ROADMAP, wait for the release. A
checker that follows secrets through the machine code is on Impala in `~/pbr-wt/ct-harness-r2`, not
yet in the repository. The nightly workflows
(`fuzz-nightly.yml`, `timing-nightly.yml`) are on `main` too since 25 December, because GitHub
only runs scheduled workflows from there; they test the branch named in their `TESTED` line, which
must change, on `main` as well, when a new milestone starts.

Stage 6 (built 10 December 2026, network devices, note 0037): `pbr.net`,
`lib/netdev` (fuzzed), `lib/driver`'s shared `Net` server, virtio-net, `lib/rtl8168` (fuzzed PHY
patch) and `drivers/rtl8168`, `firmware PATH` and `PBR_FIRMWARE`; the self-test's network card
test passes on all four configurations, and CI is green on `c5f6709`. **Next**: Roxy visit 1 (`docs/roxy/m8-visit-1.md`:
two release sticks with `log=debug`, with and without the PHY patch; visit 1a (12 December)
found the driver reading the chip before switching it on (XID 0xfcf, fixed in `ec05b67`), so
visit 1b uses `build/release/roxy-m8-visit1b.zip`; a cable to PItato, Chris's Pi 5, is enough, no network needed; the patched stick's ten starts,
14 and 16 December, all had the link at 1000 Mbit/s on the first try, and so did the unpatched stick's ten
(16 December); release images carry the patch, pinned and fetched by `cargo xtask firmware`), then stage 7 (the stack, note 0038).
`tools/testnet.py` is written ahead of it (`a9502b2`): the test network's router, from QEMU's
`-netdev stream` or a real port (`--raw eth0` on PItato, so that it is Roxy's whole network;
Chris doesn't want PrettyBigRock on the home network yet), with `tools/test_testnet.py`, whose
check against Linux's clients runs only where `sudo -n` works (CI, not Impala). Hostile mode
comes with the stack. Chris accepted note 0037's changes (11 December); the packet area now describes
itself (its size the driver's choice, a checked header; 982 slots in 2 MiB). The self-tests
now wait on the device manager's `watch` (a client with a badge of its own,
`blocktest::Devmgr::changed`) instead of asking every few milliseconds (Chris left it to my
judgement).
Earlier, 9 December 2026: **M8 stage 4 (pictures, note 0040) is built**, waiting on CI.
Earlier, 8 December 2026 (session after the release): **M8 has started on branch `m8`.**
`docs/m8-plan.md` is agreed by Chris: notes 0036 (kernel 1.6, random numbers), 0037 (`pbr.net`,
virtio-net, the RTL8168), 0038 (the stack and the network as a capability), 0039 (cryptography,
TLS 1.3, HTTP), 0040 (PNG, JPEG, screenshots, wallpapers), 0041 (time zones, MIME types), 0042
(signing, updates that fall back, reproducible builds, the image writer) and 0043 (tests,
stages, release; Harriet's visits optional, Roxy on a network of its own) and 0044 (clocks
for other worlds, added at Chris's request) were drafted by Opus and accepted from summaries.
Release keys will be a passphrase-locked file in Chris's password manager or cloud drive, root
keys on paper (note 0042). Roxy's Ethernet is an
**RTL8168E** (XID `0x2c2`); Linux's own driver often left its link down at start, so Roxy runs
Realtek's `r8168`. Roxy has no global IPv6. Fuzzing with `cargo fuzz` is allowed as a test tool
in its own `fuzz/` workspace (plan Q2). Plan Q14 (Chris, after asking about AI and
encryption): hybrid post-quantum TLS (X25519MLKEM768), releases signed with Ed25519 and SLH-DSA,
algorithms replaceable, 256-bit keys, and a review stage that tries to break our cryptography.
**Every M8 note, 0036 to 0044, is accepted.** **Stage 0** is done: every program's log lines
have their levels (`f616517`). **Stage 1, fuzzing**, is under way: `fuzz/` (its own workspace,
nightly `nightly-2026-12-01`, `cargo fuzz` 0.13.2 installed on Impala), `cargo xtask fuzz`
(`PBR_FUZZ_SECONDS`, `PBR_FUZZ_ONLY`), a `fuzz` job in CI and `fuzz-nightly.yml`; 14 fuzzers
cover every existing parser (`a335647`); the first find, an overflow in `lib/elf`, is fixed
(stage 1 done). **Stage 2, files that change (note 0035), is built**: RockFS's
`change_counts`, versions, drafts (`lib/rockfs/src/drafts.rs`), `pbr.file`'s `version`,
`draft` and `publish`, watching files, `lib/files`' `save`/`overwrite`, `Dialog::changed`, and
Notepad; x86-64 UEFI passes both boots locally. Chris (8 December): nothing before 2.0.0 binds
PrettyBigRock 2's design, 1.x included (DESIGN.md section 17; ROCKFS.md's rule for older
formats). **Stage 3 is built**: kernel interface 1.6 (`random` and
`random_add`, the `ENTROPY` right, start-up role 15, `class random` drivers,
`drivers/virtio-rng`), and `lib/crypto` with SHA-2, SHA-3/SHAKE, ChaCha20-Poly1305, Ed25519,
SLH-DSA-SHAKE-256s, BLAKE2b and Argon2id, each checked against its standard's vectors and
Python or OpenSSL. CI's OpenSSL is 3.0, so the SLH-DSA and Argon2id cross-checks skip there
until CI builds a newer one (note 0043). **Stage 4 is built**: our own `lib/jpeg` (equal to
`djpeg` at every scale), `lib/deflate` and `lib/png` (PngSuite), all fuzzed; Print Screen and
Alt+Print Screen with the screenshot tool (one capture per press, within 5 s, the `Capture`
flag), its note with Open into Paint (the sandbox manager's narrow opener badge); Chris's photo
as the default wallpaper (cover crop around a focal point, made on a thread of the desktop's
own); the Wallpaper… dialog; Paint opening PNG, JPEG and BMP with scrolling and saving PNG;
About crediting the photo. Sessions are 224 MiB, the test machines 3072 MiB (2800 on x86-64).
Chris may move the photo's focal point, now (0.51, 0.50). **Stage 5 is built** (note 0041):
`lib/tz` reads our own table of IANA's tzdb 2026f (344 zones, made by `cargo xtask tzdata`,
equal to `zic` and Python's `zoneinfo` from 1970 to 2500) and Mars's clocks (MTC, Jezero, Gale,
any longitude; checked against a Python Mars24); `lib/mime` names 61 kinds. `timezone` is a
place, `+HH:MM` or UTC by default; `clocks` holds up to four more. The shell has `date [ZONE]`,
`zones`, `set KEY` showing a setting and `unset KEY`; Files, the picker and the screenshot tool
use zones and media types, and manifests' `opens` names media types (`kinds()` in the sandbox
manager). The desktop's clock follows the zone and changes at a change of summer time by
itself (the dana boot starts its clock just before London's, 28 March 2027), with extra clocks
on the taskbar and a Time zone… dialog. `lib/tz/src/zones.bin` was kept out of git by `*.bin`
for most of a day: CI couldn't build, while every local run passed. Stage 6 followed (above); no alpha.3 first (Chris, 10 December). Waiting on Chris: whether a
window may keep itself out of screenshots (suggested: a "private" mark that blanks its contents
in a capture, always on for our own password and key windows, with the screenshot tool able to
include them when the user chooses; now, or with screen recording in M15). Settled before stage 8 (Chris, 18 December): fiat-crypto's proven field
arithmetic vendored as source, our own ML-KEM, RustCrypto and libcrux as test oracles only (note 0039, Changes). Since: the file picker shows times in the user's zone and follows a
change while open (a `pbr.users` that may only read and watch settings); screenshots are drawn
on a thread of their own, and were black since stage 4 (a stride in bytes), which the boot test
now catches. A screenshot of a rotated screen still comes out as the screen's buffer is, turned.

Earlier, 7 December 2026: **M7 is done: `2.0.0-alpha.2` is released** (a pre-release on
GitHub, tag `v2.0.0-alpha.2` on `ade2cf9`, `m7` merged into `main`), the first PrettyBigRock 2
release for real PCs, tried on Roxy in five visits. **Now**: M8 (networking; docs/ROADMAP.md)
starts on a branch `m8`, with its notes first: note 0035 (files that change) is accepted and
comes early in the milestone; the rest (virtio-net and the RTL8168, the network stack,
screenshots and photo wallpapers, our own image writer, the time zone database and MIME
types, fuzzing and signed releases from note 0033) need notes drafted and walked through with
Chris. Small things left from M7, for M8's first stage: give log records their real level
(every record is "info" now, even a failure); the serial-cable checks when the cable comes;
a backtrace of GitHub's QEMU SIGSEGV if it happens again (Stress and CI keep cores now); the logo,
after Chris's feedback on the sketches. Earlier, 4 December 2026 (M7 stage 7 under way). Earlier, 3 December 2026 (M7, Roxy visit 2). Earlier, 30 November 2026 (M7 stage 6 done). Earlier, 23 November 2026 (session 26): **M6 is done: `2.0.0-alpha.1` is released** (a
pre-release on GitHub, tag `v2.0.0-alpha.1`, `m6` merged into `main`). The last part of stage
10b gave the release a ready-made system disk and a **Welcome** window (note 0024, section 6a)
after Chris's first try on Harriet lost a file kept in memory. CI passed; Stress (5 runs × 6
jobs) passed on `936e1f6`; Chris tried it on Harriet under Windows, both making a user through
Welcome and carrying on as Owner, and files were kept across restarts. **Now**: M7 (real
hardware I, Roxy; docs/ROADMAP.md) has started on branch `m7`. `docs/m7-plan.md` records Roxy's
hardware (Foxconn H61MX, AMI firmware with UEFI and BIOS, EHCI without MSI, COM2 at `0x2F8`,
an RTL8168) and the notes M7 needs. Chris agreed with Q1 (Ethernet moves to M8) and Q2 (our
own AML interpreter); he hasn't read the rest, so the other questions go into the notes as
recommended and are settled as he walks through each note. Roxy's ACPI tables are in
`tests/data/acpi/roxy-h61mx/`. Chris takes Roxy's drives out for every PrettyBigRock boot, and
will get a COM2 header bracket and a USB-serial adapter. Note 0027 (kernel 1.4) is accepted (25
November), with microcode loading (DESIGN.md section 14's rule for firmware). Note 0028
(ACPI) is accepted too, answering the firmware like Windows (Roxy's firmware only asks about
Windows names). Note 0029 (USB) is accepted (26 November). Note 0030 (USB devices, SATA,
disks coming and going) is accepted too (26 November). Note 0031 (the stick image, tests,
stages, the release) is accepted too: every M7 note is accepted.

**Stage 1a, 26 November** (note 0031, section 1): the build tool writes
`prettybigrock-stick.img` and `prettybigrock-stick-selftest.img` (418 MiB, sparse): the boot
disk plus the system volume as partition 3. GUIDs come from the version; `PBR_CMDLINE` adds
words to the sticks' command lines; the BIOS boot partition is 64 MiB. Both start from a USB
stick on QEMU's EHCI through SeaBIOS and OVMF (with files in memory until USB storage, stage
6); through virtio the stick's `Files` is the system volume. CI passed on `812ccd9`, and on
`fac747f` (the UEFI loader's mode choice). **Stage 1a is done.** Earlier it waited for Chris's
first try on Roxy. Chris doesn't have the COM2 cable or the USB-serial adapter (for Impala)
yet, so this visit relies on the screen.

**Visit 1a done (26 November)**: the stick starts on Roxy **both ways**: by itself through the
BIOS (1920x1080 through VESA), and through UEFI from the boot menu (**F7**, the second entry),
at a smaller size because the UEFI loader keeps the firmware's mode. Everything looked right;
keyboard and mouse dead, as expected. No active mark or hybrid MBR needed. Photos in
`docs/roxy/`. The UEFI loader now picks the largest mode up to 1920x1080, like the BIOS
loader; on the UEFI start the Welcome window was also off-centre, over the clock, which QEMU
doesn't reproduce: **next visit**, start through UEFI again and photograph it, and if possible
the kernel's report (the `Screens:` line) before the desktop covers it. The Welcome window's in-memory page now talks about the stick (stage 6).

**Roxy, visit 1a, as planned** (Roxy's own drives disconnected; images in `build/release/roxy-stick-1a.zip`
on Impala, release builds):
1. Write `prettybigrock-stick.img` with Rufus (choose Cancel if Windows offers to format).
2. Start Roxy from it through the boot menu, once as **UEFI** and once as the **BIOS** ("legacy")
   entry. For each: does it start; a photo of the kernel's report (cores, screen size); does
   the desktop appear; do the keyboard and mouse work (only through the firmware's PS/2
   emulation until stage 5, so they may not).
3. If the BIOS entry refuses the stick, say so: note 0031's next step is marking the
   protective MBR active.
4. Optionally `prettybigrock-stick-selftest.img`: only the kernel's self-test line counts;
   the program self-test then stops because QEMU's test disk isn't there.

**Stage 1b, 27 November** (note 0027, kernel interface 1.4), built in pieces on `m7`:
- `a8b2853` boot information 1.1 (the boot partition's GUID, from UEFI's device path or the
  GPT the BIOS loader reads; "Started from:" in the report, checked by the boot tests) and
  `console=` in the x86-64 loaders (then SPCR, then COM1);
- `56cc604` section 5: the 8259 moved and masked, calibration from the middle of three, the
  TSC checked on every core, the text console never reading the screen, the BIOS payload's
  room checked against `E820`;
- `5654276` shared interrupt lines and `interrupt_configure` (call 89), with the sharing test;
- `c72f014` page tables: the L1TF rule tested, and a program's own top level;
- `0417401` microcode: `lib/microcode`, `cargo xtask microcode` (Intel's `microcode-20261110`,
  SHA-256 pinned), `PBR_MICROCODE` putting the files in `PBR/x86_64/ucode/` and after the BIOS
  payload, the kernel loading the update on every core;
- then KPTI and `verw` (the entry area, `kernel/src/arch/x86_64/entry.rs`), the mitigations'
  report and `mitigations=`, the Roxy-like configuration on `SandyBridge`, the cost of a
  system call measured, and the lock-order checker for every spin lock.

Working notes: build Roxy's images with `PBR_MICROCODE=build/microcode/intel-ucode` after
`cargo xtask microcode`, and `PBR_FIRMWARE=build/firmware` after `cargo xtask firmware`; KVM's Intel processor on Impala reports microcode 0xf8 with no newer
update, so the update itself is only seen working on Roxy. CI passed on `8fd296d` and Stress
46038702997 passed (30 rounds, every configuration).

**Stage 2 (ACPI, note 0028), 28 November**, done; CI passed on `48a9345` and Stress 46144837566 (30 rounds, every configuration):
- `810af91` `lib/aml`, our own AML interpreter (two-pass loading, every region and field
  kind, resource templates, `_PRT`), limited in nesting, operations, time and memory, built
  optimised even in debug builds (its recursion took 20 KiB a level unoptimised);
- `a8c1d00` `cargo xtask acpidump` (the kernel prints every table with `acpidump` on its
  command line) and QEMU's q35 and virt tables beside Roxy's in `tests/data/acpi/`;
- `12a3b3e` `services/acpi`, started first by the root program (24 MiB, a 4 MiB stack through
  the new `granite::stack_size!`), serving `pbr.acpi`;
- `00233d7` the device manager's built-in list replaced by `match acpi ID`, the power service
  turning off through `pbr.acpi.off` (the `\_S5` scan gone), the power button through to the
  users service (the x86-64 UEFI desktop boot ends with `system_powerdown`), the ACPI
  self-test;
- `450cc05`, `48a9345` the small ASL programs and the cross-check against ACPICA's `acpiexec`
  (389 evaluations agree; three differences found and fixed).

Working notes: `acpica-tools` is needed for the cross-check (`iasl -of` compiles the small
programs, `lib/aml/tests/asl/README.md`); CI's is older (20230628), so there only the real
tables are compared. Rebuild QEMU's tables with `cargo xtask acpidump` after changing how the
boot tests start QEMU. Wired lines for PCI functions without MSI (the device manager's `route`
then `interrupt_configure`) come with EHCI in stage 4.

**Stage 3 (AHCI and which disks are written, note 0030, sections 4 to 6), 28 November**,
done; every boot passed locally (x86-64 under KVM, ARM64 emulated) and CI passed on `753e319`:
- `5e35326` `pbr.devices` version 2 (brought forward from stage 4: pages of 16, `watch`,
  `parent`, `path`, `product`, `serial`, the `Controller` class) and `pbr.driver.host`'s
  `child` and `decline`; plain MSI in `lib/devices`; manifests' `dma SIZE low`;
- `9524c99` `lib/ahci`, against a fake controller that lies, stalls and fails (18 tests);
- `941e60c` a BAR smaller than a page given its page when nothing else is in it (Intel's AHCI
  registers are 2 KiB; EHCI's 1 KiB will need it too);
- `6b02e0e` `pbr.storage` version 2: `Access` (internal disks read-only unless the system is on
  them; USB and virtio writable), `pbr.block.details` with its `Bus`, `system_volume`;
- `6b4bb2a` `drivers/ahci`, each disk listed as the controller's child;
- `244fd61` the foreign disk on the Roxy-like configuration's AHCI port 2, compared byte for
  byte after every boot; ARM64 EL1's system disk on an `ich9-ahci`;
- `26a39d8`, `36e44e1`, `753e319` the system volume found again by identity after restarts,
  and the self-tests' fixes.

Working notes: q35's plain `-drive` is an IDE disk on the built-in AHCI controller's port 0, so
the x86-64 boot disk is listed (as `OtherDisk`) and has a FAT32 server; the storage service's
budget is 176 MiB for it. After the storage service restarts, an internal system disk is
read-only until the users service names it again (note 0030, Changes).

**Stage 4 (USB, note 0029), 29 November**, done; every boot passed locally (x86-64 under KVM,
ARM64 emulated) and CI passed on `0cc3f4b`. Stress found four things, fixed in `4917295`,
`7d9ceb1`, `10f221e` and `015aac9` (drivers' `ready` answered too late under emulation; USB and
AHCI numbers interleaving after a device manager restart; one deadline for a whole look at a USB
host driver). Stress 46295240474 on `015aac9`, with stage 5: 29 of 30 runs passed, and the one
failure was QEMU 8.2.2's own SIGSEGV on x86-64 UEFI (no USB there; see "Left open" below):
- `a77c321` `lib/usb`: descriptors, `pbr.usb`'s rules, EHCI's structures, the pools, the
  periodic plan, and hubs and finding devices against a simulated bus (46 tests);
- `77639e2` every test program runs through `tools/test-runner.py` (8 GiB of data, a stuck
  test stopped 60 s after the harness's warning, 20 minutes a program), after a `pbr-usb` test
  took Impala down (DEVLOG);
- `49687b6`, `321513f` the interfaces, USB records and manifests, the driver loop's timers;
  the EHCI hand-over, wired lines through `_PRT`, the device manager's USB side;
- `991ee52`, `2d52a7b`, `0389053` address 0 handed back, the host driver, `drivers/ehci`;
- `0cc3f4b` EHCI on the Roxy-like configuration (two controllers sharing line 19) and ARM64 EL1
  (GIC line 38), the USB self-test with `drivers/usbtest`.

Working notes: run `cargo test` as usual; the runner's limits are `PBR_TEST_MEMORY_MB`,
`PBR_TEST_GRACE_S`, `PBR_TEST_TIMEOUT_S` (and `PBR_TEST_LIMITS=0`). QEMU's HID devices stall
`CLEAR_FEATURE(ENDPOINT_HALT)`; `usb-storage` (stage 6) will exercise `clear_halt` for real.

**Stage 5 (USB keyboards and mice, note 0030, section 2), 29 November**, done (Stress as
stage 4's); every boot passed locally:
- `d0fa6d4` `lib/hid` (by Sonnet, reviewed): report descriptors and reports, with QEMU's real
  descriptors recorded from its devices; `from_hid`;
- `af01ea7` `drivers/usb-hid` (by Sonnet, reviewed);
- `7a5ee33` the self-tests' USB keyboard and tablet; closer class matches win; `decline` from
  USB class drivers; positions posted only when they change;
- `c911dec` windows dragged by whole pointer pixels; `60e9004` the Roxy-like desktop boot on USB
  input only, and ARM64 EL1's tablet the USB one.

**Stage 6 (USB storage and disks that come and go, note 0030, sections 3, 5, 7, 8), 30
November**, done: every x86-64 boot passed locally under KVM; CI passed on `fdf5b25` (which
made the driver test wait for the stick under emulation) and on `f71b531` (the follow-ups);
Stress 46395317869 (30 runs) passed on the final commit:
- `e180b67`, `c8e388d` `drivers/usb-storage` (by Sonnet, reviewed): bulk-only and SCSI as a
  host-tested library (41 tests);
- `3402127` `lib/partition`: identities (`rockfs`, `fat`), `BootDisk` with `TwoFound`,
  `system_candidates`; `ab2fc9e` the cache forgets a disk taken away;
- `6dbc2b2` the storage service watching the device manager, `Gone`, fingerprints after a
  device manager restart, `boot-partition=`, `pbr.storage`'s `watch` and `boot_disk`;
- `1fd3f9d` the users service: the system volume from the boot disk, the live `/Volumes`
  (`services/users/src/volumes.rs`), `pbr.users`' `watch_system` and `system`; `81732c1` the
  desktop's notices; `8521aa1` Welcome's in-memory page talks about the stick;
- `ea94d44` the Roxy-like configuration starts from a test stick; the plug/pull-out tests.

Working notes: the Roxy-like self-test's stick has no users (the system volume stays the test
GPT disk's `Home`, which the self-test's checks rely on); its desktop boot's stick is the
system volume (note 0031, Changes). Follow-ups (`c741e19`, `f71b531`), after Chris's
answers: a write to a disk taken away fails with `Gone` all the way to the program; the
Roxy-like desktop boot pulls its keyboard out and plugs it back, and plugs a stick in during a
session, which `/Volumes` and the picker show. Taking `/Volumes` itself back from a running
trusted app leaves what it opened (note 0030's open questions; accepted for M7, for stage 7's
review). Two sticks holding the boot partition are tested on the host only (Chris agreed). CI passed on
`f71b531`.

**Visit 2, 1 to 3 December** (note 0031, section 4): **through UEFI, every step passed** once
these were fixed: the desktop from the stick, keyboard and mouse, a user made and signed in
automatically after a restart, a file saved across a restart, a second stick (written in
Windows) plugged in, read and pulled out, the system stick pulled out (the notice, then
Restart). Found and fixed on the way:
- `ddab77c` the wireless receiver's mouse interface got no driver: the device manager chose the
  self-test's `usbtest` (class `Test`) as the best fit and then left it out;
- `571f1a5`, `47aefaf` the stick ("Generic Flash Disk" `058f:6387`) refuses SYNCHRONIZE CACHE
  with ILLEGAL REQUEST, ASC 0x26, so nothing mounted: any illegal request to a flush now means
  nothing to flush; `usb-storage` and `ehci` now log why a transfer failed (16 lines each at most);
- `b1beec7` `logscreen`, a boot word that leaves the screen to the kernel's log (no display
  driver, console or users), for reading a real machine's start without a serial cable;
- `5f52fab` the taskbar clock ignored `set timezone`: it reads the zone again every 5 s;
- `55030a9` Files' places didn't follow sticks plugged in or pulled out: read again every 2 s;
- `e3c1681` a second click on the start button reopened the menu (the compositor closes a popup
  on a press outside it and then passes the press on); the desktop boot now clicks it twice.

**Through the BIOS, Roxy restarted in a loop** after the firmware's splash, while visit 1a's
stick (`fac747f`) started. Stage 1b's loader reads the ACPI tables (for SPCR, `a8b2853`), which
Roxy keeps near 3 GiB, but its second stage mapped only the first 2 GiB: the read faulted, and
with no handlers yet that is a reset. QEMU's 2 GiB machines keep their tables below 2 GiB, so no
test saw it; `-machine pc -m 4096` and `q35 -m 2560` reproduce it. Fixed: the second stage maps
4 GiB, the loader treats a table beyond that as missing, and the x86-64 test machines have
2560 MiB, which puts QEMU's tables above 2 GiB (`5660610`). **Checked on Roxy (4 December)
with `roxy-visit2e.zip`**: the BIOS start reaches the desktop, and the clock, Files' places and
the start button behave. Chris then noticed that resizing Terminal blanked it, leaving only the
prompt at the top (the old text went into the scrollback, as designed in M6): a resize now
keeps what fits of the text on the screen, ending with the prompt, and only the rest goes
above (`Grid::carry_from`; the console keeps its text the same way on a new screen).

For stage 7's list, from Chris's questions: opening a file already open opens a second window
(recommended: bring the open one forward); the ready-made `owner` administrator stays after
Welcome makes the first user, so the new user sees its folders under `/Volumes` (note 0017
gives administrators every volume's root; recommended: remove an unused `owner`); UEFI starts
at 1024x768 (the firmware's largest mode); the BIOS's `BadBar` lines for `00:02.0` and
`00:1f.2`; Welcome's position under UEFI wasn't checked.

**Stage 7, from 4 December** (note 0031, section 5; Chris: carry on without the serial cable,
whose visits wait until it comes). Done so far, each pushed to `m7`:
- **The review** of what M7 added that hands out, checks or revokes capabilities (note 0030's
  Changes, 4 December): `b597d66` `/Volumes` node numbers never reused while in use;
  `29c935b` a driver may list children only of the class its manifest's new `children` line
  names (any parentless driver could have listed an input child and typed into the desktop).
  The `/Volumes` gap from stage 6 accepted again for M7.
- **Chris's decisions from visit 2**: `f6e3ab9` a file already open in an app brings that app's
  window forward (`pbr.display.session`'s `bring_forward`); `46a655a` the ready-made `owner`
  is removed at the next start once Welcome has made someone else first, if `owner` saved
  nothing.
- **Note 0032, the log kept on disk** (`08b12c0`, `ead17dc`, kernel interface 1.5): records with
  time, writer and level; `log_read` with `READ`, given to the users service alone; lines can't
  be forged; `System/logs/start-NNNN.jsonl` (JSON Lines), ten starts, 4 MiB each.
- **Notes 0033 (built to last) and rules 11 to 16** in note 0002: foundations over quick fixes;
  nothing polls what can tell it; logs hold no secrets; everything has a bound; the kernel's
  state can be listed and is versioned; programs never hold kernel addresses. The roadmap
  places fuzzing, soak tests, reproducible builds and signed updates (M8), live updates of
  services (M9) and of the kernel, core by core (M11), and proofs (Beyond). Screenshots in M8.
- **Note 0034, being told** (in progress): `pbr.file`'s `watch` (folders; `/Volumes` too),
  `pbr.users`' `watch_settings`, the kernel's `log_watch`: the desktop's clock, Files and the
  log keeper no longer poll.

**Roxy, visit 3, as planned** (Roxy's own drives disconnected; `build/release/roxy-visit3.zip`
on Impala, a release build of `67dca1c` with Intel's microcode; `roxy-stick-visit3.img` SHA-256
`0d2fe51c…`, 482 MiB, a fresh stick so Welcome asks again):
1. Write it with Rufus (Cancel if Windows offers to format). Start through the **BIOS**, then
   through **UEFI**: the desktop each time.
2. Make a user through Welcome and restart: the empty `owner` should be gone (no
   `/Volumes/…/Users/owner`).
3. `set timezone +02:00` in Terminal: the clock changes at once. Files: plug a stick in and
   pull it out (Places at once); save a file from Notepad into the folder Files shows (it
   appears at once). Open a text file twice: one Notepad, brought forward.
4. Resize Terminal: the text stays.
5. Turn off from the start menu. In Windows, open the **PBR LOGS** drive and copy the
   `start-….jsonl` files for me.

**Roxy, visit 3, 7 December** (Chris): BIOS and UEFI both reach the desktop; `owner` is gone;
the clock, Places and Files change at once; Terminal keeps its text on a resize; the PBR LOGS
files copied off in Windows read well (BIOS starts at 1920x1080, UEFI at 1024x768, the
firmware's largest UEFI mode; the microcode update 0x28 to 0x2f). Found and fixed since, each
pushed to `m7`: a file made by Save as… opened a second Notepad (`b524cf6`, windows now say
which file they show, note 0025, Changes); the wheel didn't scroll Notepad, and a list in a
row stopped short of its end (`3d45809`, scrolling settled after layout); Terminal's text
didn't unwrap when the window grew (`2777485`, reflow, note 0026, Changes); the firmware
offered PBR LOGS as a second UEFI entry (`36e1e10`, GPT attribute bit 1). Table Mountain at
dusk is kept for good (`c13cc30`, note 0024, Changes); photo wallpapers go to M8.

**Roxy, visit 4, 7 December** (Chris; Rufus 3.1 failed at 13.5% until the stick was wiped with
diskpart's `clean all` and plugged in directly, then Rufus 4.16 wrote it): one UEFI entry now;
scrolling in Notepad fixed; Terminal reflows; BIOS and UEFI fine. Found and fixed since:
Open… could open a file another Notepad showed (`6da1e60`, the picker asks first, note 0025);
a resize took a scrolled-back Terminal to the prompt (it now keeps its place). Note 0035 (files
that change) accepted for M8.

**Roxy, visit 5, 7 December** (Chris; BIOS only, nothing since visit 4 depends on the way in;
Rufus 4.16 wrote over visit 4's stick without a wipe): Open… of a file another Notepad showed
brought that one forward and the second kept its file ("open elsewhere"); Files showed PBR LOGS
for four minutes with one log line (the loop is gone); `owner` removed after Welcome. Next: the
release, on Chris's go-ahead.

**Roxy, visit 5, as planned** (`build/release/roxy-visit5.zip` on Impala, a release build of
`9dba351` with Intel's microcode; the image's SHA-256 starts `06f79a6a`): Notepad from the
start menu, Save as… a file; a second Notepad from Files with another file; its Open… choosing
the first file: the first Notepad comes forward, the second keeps its file and says so.
Terminal: scroll back, resize: the same text stays at the top. Files showing PBR LOGS for a
minute: the log gains no line a second (visit 4's log had 1,911 from a loop, fixed in
`9dba351`). Then the release.

**Roxy, visit 4, as planned** (Roxy's own drives disconnected; `build/release/roxy-visit4.zip`
on Impala, a release build of `3d45809` with Intel's microcode; the image's SHA-256 starts
`80d57a9d`, 482 MiB, a fresh stick so Welcome asks again):
1. Write it with Rufus. Roxy's boot menu: **one** UEFI entry for the stick now. Start
   through the BIOS, make a user, restart.
2. Notepad from the start menu: type, Save as… a new file into Documents; open that file from
   Files: the same Notepad comes forward. Open… another file in that Notepad, then open the
   first file from Files: a new Notepad (the first one no longer shows it).
3. Open a long log from PBR LOGS in Notepad: the wheel and the scroll bar scroll it.
4. Terminal: run `ls` a few times in a narrow window, widen it: the lines join up again.
5. Through UEFI too: the desktop, then turn off.

**Stress, 4 to 5 December** (Chris asked for it before visit 3): five runs of 6 jobs × 4 runs
on `d35564d` (47436316777, 47436330619, 47436344239, 47436356981, 47436368201), 120 boots of
each kind on every configuration. Every self-test passed. 23 desktop boots failed: 22 at the
new clock check after `set timezone` (the runner took the next clock line, which on a slow
machine was sometimes the minute ticking over in the old zone; fixed in `86e3549`, which waits
for the line in the new zone) and 1 QEMU 8.2.2 SIGSEGV (GitHub's QEMU, as since M6). The
confirmation run (47476160766, 24 boots of each kind) on `86e3549` **passed**. Stress for
stage 7 is done.

**The release, 7 December**: a release build of `ade2cf9` booted every configuration twice
(the self-test and desktop boots), which found two races fixed first: on ARM64 the storage
service could look for disks before the AHCI controller had started (`814e274`), and the
desktop test compared the desktop before the taskbar was drawn (`ade2cf9`). CI passed on
`ade2cf9` (47835608232). Chris approved the notes and README (SATA tested in QEMU only;
Rufus 4.16 recommended, with Rufus 3.1's failure noted) and the release was published as a
pre-release: https://github.com/chrisjcdow/PrettyBigRock/releases/tag/v2.0.0-alpha.2, with
the launcher zip, the stick zip, both images and `SHA256SUMS` (staged in
`build/release/v2.0.0-alpha.2/` on Impala). **Stage 7 and M7 are done.**
Left for when the serial cable comes (note 0031, section 4): the microcode update, KPTI's
cost, COM2's log, the ACPI summary against Linux's, PS/2 through AML, the power button, the
AHCI ports, the EHCI hand-over, the rate-matching hubs; a log copied off the stick's PBR LOGS
partition can stand in for some of them.

**Roxy, visit 2, as planned** (Roxy's own drives disconnected; images in
`build/release/roxy-stick-visit2.zip` on Impala, release builds of `37cbb9c` with Intel's
microcode; `prettybigrock-stick.img` SHA-256 `dca736f2…06725f0`):
1. Write `prettybigrock-stick.img` with Rufus (Cancel if Windows offers to format). A fresh
   write starts with no users, so first boot asks for one, like QEMU's.
2. Start through **UEFI**. Photograph the kernel's report (the `Screens:` line) and the
   desktop (is Welcome centred this time?). Does the system volume come from the stick
   (Welcome doesn't show its in-memory page)?
3. Make a user, save a file in Notes, restart, sign in: is the file still there?
4. Plug in a second stick (any FAT32 one): does it appear in Files' `/Volumes` and the picker?
   Write a file to it, then pull it out: the window should report it gone, not hang.
5. Pull the PrettyBigRock stick out: "The disk PrettyBigRock started from was removed" with
   Restart. Put it back, press Restart, and the files from step 3 should still be there.
6. Optionally the same through the **BIOS** entry, and the self-test stick (only the
   kernel's self-test line counts there).

## M6 (the desktop, 2.0 alpha): stages 0 to 9, 10a and the review built

### Stage 10a, session 23
Chris split stage 10: 10a (this) the failures and section 7; 10b the review and the release.
- **The failures on 17 November** (CI on all but x86-64 BIOS, all six Stress jobs). (1) Apps
  launched from the start menu opened without the focus: on slow machines they took longer
  than note 0022's 2 seconds. Now the first window takes the focus if the user has pressed
  nothing since the launch, within 30 s (note 0022's Changes; `Desk::last_press`). The hostile
  probe relied on opening too late; it now waits to lose the focus, and the runner drags Hung
  (to be pinged it must have the focus) off the probe. (2) The runner read Files' listing from
  before a rename or delete (wrong row, "no boulder.txt"); it now waits for the new one.
- **Section 7's table, the rest** (note 0026's Changes): the second boot compares each screen
  with the desktop drawn on the host by `lib/desktop` (clock left out; xtask now uses
  `pbr-desktop` and `pbr-draw`), checks the clock against the host's, launches Terminal from
  its icon, `ls` finds what the first boot saved, `set layout gb` types `£€` and `us-intl`
  `êñ`, and Terminal is minimised from the title bar and the taskbar and brought back. The
  desktop logs `icon APP "TITLE" ICON at X,Y`, `taskbar "TITLE" at X,Y [state]` and `clock …`.
  Calculator, Notepad, Terminal (1x, 2x) and Paint (1x) are compared with their host
  pictures; Snake, About, Files, the picker and Paint at 2x only kept (they differ by nature).
- **Chris's decisions**: Paint's title **Rock Art**, Snake's **Boomslang**, Notepad stays
  (programs and folders keep their names). **Session budget 96 MiB**, users service 320 MiB,
  and since budgets are reserved at start (not just limits: the display server couldn't be
  restarted in 1 GiB), **test machines and `run-prettybigrock.bat` have 2048 MiB**.
- **Double clicks** are timed by the click's own time (`PointerEvent::time`, note 0023's
  Changes), in sandstone and the desktop's icons: after the first click the desktop redraws
  its wallpaper, which emulated ARM64 may take longer than half a second to do.
- Seen, for Chris: "About PrettyBigRock" is cut to "About PrettyBi" under its desktop icon.
- Tests run here: host tests of every changed crate; under KVM, all four x86-64 boots (UEFI and
  BIOS, self-test and desktop) with 2 GiB, and the UEFI desktop boot after the last change.
  ARM64 left to GitHub's CI; Stress (5 runs) started on `f7ad74f`'s successor.

### Stage 10b, part 3, session 25: the Welcome window
- **Why**: on Harriet, files saved as `owner` were gone after a restart; nothing said they
  were kept in memory. Chris chose: files kept from the first start, and a window asking
  whether to make a user or carry on as Owner.
- **Built** (notes 0017, 0024 section 6a, 0026 and 0004, Changes of 22 November):
  `prettybigrock-data.img` (256 MiB, RockFS `Files`, a system volume for `owner`, written by
  the build tool with `lib/rockfs`; `tools/rockfs.py` finds it clean); the launcher copies it
  to `data.img` when there is none. `apps/welcome`: on a disk, Make my user (`add_first`, new
  in `pbr.users`) or Carry on; in memory, Set up a disk. A third `pbr.users` badge,
  `users welcome`, which may ask only `whoami`, `settings`, `set` of `welcome`, `volumes`,
  `setup`, `add_first` and `restart` (the self-test checks the rest is refused, and a
  standard user's administrator operations). The desktop opens Welcome until `welcome done`;
  users made by `add_first` or `setup` start with it. The ESP grew to 96 MiB (debug archives).
- **Tests**: host tests for the window (pages, names, disks offered, refusals, pictures) and
  the data disk; the desktop boot answers Welcome in its first boot, makes `dana` through it
  at the end of the second, and a fourth boot (`desktop-dana`) checks dana is logged in and
  does the Shut down steps. The in-memory page's Set up was driven here by hand on the
  release image: set up, Restart now, chris logged in from the new disk, no Welcome again.

### Stage 10b, part 2, session 25: the release
- **Docs**: notes 0020 to 0026 say "Built 22 November 2026"; DESIGN.md section 8 says what M6
  built under each service, and gives Q8's answer where it was asked; README describes the
  desktop, the apps and the launcher, with a desktop screenshot; ROADMAP's Releases paragraph.
- **Chris's choices** (note 0026's Changes): the version goes on the release's files
  (`prettybigrock-2.0.0-alpha.1.zip`, `.img`, `-selftest.img`), not the build tool's; a
  draft first, published after Stress and Harriet.
- **Found by booting the release images** (`cargo xtask qemu-test --release`, never run by
  CI): (1) the ordinary image held the test programs, and its desktop listed Test window and
  Gallery: the build tool now packs it a start-up archive without `pbr-test-` programs and
  `tests/programs` manifests (`build/<arch>/<profile>/startup-plain.arc`); (2) the text-mode
  desktop boot typed `poweroff` before the input service had the keyboard (the shell got
  `ff`): the runner waits for `input: using QEMU Virtio Keyboard`.
- **The launcher**: `two-screens` (virtio-gpu with two outputs, a tablet tied to each; UEFI
  only), a tablet with one screen, and a blank `data.img` (256 MiB) attached. Booted here with
  each set-up (x86-64 UEFI one and two screens, BIOS, ARM64 one and two screens) to the
  desktop with 8 apps; `setup 1 chris` in Terminal then a restart logged chris in from the new
  system volume. In a headless QEMU the second virtio-gpu output stays unplugged until a viewer
  asks for it (as in the boot tests).
- **For Chris on Harriet** (the draft's zip): double-click the launcher; `two-screens` (does
  QEMU's View menu bring up the second screen?); `arm`; `bios`; `selftest`; in Terminal
  `volumes`, `setup N chris`, Restart, and a file kept across a restart. Seen before: "About
  PrettyBigRock" is cut to "About PrettyBi" under its icon.
- Tests run here: `cargo xtask check`; under KVM, all x86-64 boots on the release images
  (self-test and desktop, UEFI and BIOS), and the desktop boots again after the runner fix;
  the launcher's five set-ups and `setup` as above. Stress (5 runs × 6 jobs) **passed** on
  `5f64280`: no system code changed after it, only the runner, the build tool's plain archive
  (not booted by Stress), the launcher and docs.

### Stage 10b, part 1, session 24: the capability review
Everything in the list below was read against its note; what was checked is in each note's
Changes (0019, 0021, 0022, 0024, 0025, 0026, dated 21 November).
- **Fixed** (sandbox manager, one commit each): an app's `pbr.picker` capability and the
  picker's receiving end are given as copies, not moved, so a failed spawn can't leave them
  (and the app's watched badge) in the sandbox manager's table; an app started but not
  recorded (a failed `watch` or copy for the caller) is stopped instead of left running out of
  reach of `stop` and `revoke`; a covered `grant` is refused if the app ended meanwhile.
- **Decided by Chris, and done** (one commit each, each with a self-test): (1) what the
  picker grants, or a trusted caller such as Files chooses, is opened by path in the sandbox
  manager's session tree. It is no longer derived from the chooser's capability, so taking
  back the picker's or Files' grant leaves apps' files alone, and their records count only
  against their own share. The desktop's `choose` is unchanged (note 0025, section 1). (2)
  Nobody may launch `desktop` or `picker` (`NotAllowed`). (3) Chosen-capability checks are
  limited to 4 per caller and 16 in all, as launches are (note 0024, section 9). (4)
  `pbr.sysinfo` has a badge per session: an administrator's apps see every volume, a
  standard user's only the system volume (note 0026, section 3). The users service waiting
  during a `check` is an open question in note 0026, for M7.
- Nothing wrong found in the kernel's 1.3 calls, the power service, the supervisor's table and
  `memory`, the input service, the display server's clients, `lib/fsserve`'s limits,
  `lib/manifest`, the users service's badges, or the picker, viewer and desktop apps.
- Tests run here: `cargo xtask check`; under KVM, the x86-64 UEFI self-test and desktop boots
  passed (the picker, Open with… and every launch go through the changed code). The rest is
  left to GitHub's CI.

### Stage 10b: what it has to do
- **The capability review** (done in session 24, above): everything M6 added that hands out,
  derives, checks or revokes capabilities. From `git diff 9345496 HEAD`: the kernel's changes
  (`obj/endpoint.rs`, `syscall.rs`, `power.rs`); `services/sandbox` (window capabilities and
  `launched`, rights and limits, `grant @10`, `openers @12` and Open with…'s
  prepare/choose/start/cancel, badges by kind, picker caps moved, `DESCRIBED`, `NoMemory`);
  `services/users` (sessions, `pbr.users @12 check`, sysinfo, layouts, debug); the display
  server's clients (`services/display/src/clients.rs`, `client()` per app, watched; system
  and desktop flags; `check_serial`); `services/input` (who may take the seat, `set_layout`);
  `services/power`; `services/storage @6` and `services/rockfs` (check, `pbr.fs.host @3`);
  `lib/fsserve` (`limit`, nested shares); `lib/manifest` (app keys, rules, settings);
  `apps/picker`, `apps/permissions` (take back, stop), `apps/desktop`; the supervisor's
  `@4 memory`. Write findings into the notes' Changes; fix what is wrong.
- Then: README, ROADMAP, DESIGN.md (Q8 settled, section 8's text), every M6 note (0019 to
  0026) marked built; tag and release `2.0.0-alpha.1` with disk images (Q14) and
  `run-prettybigrock.bat`'s choice of one or two screens; Stress (runs=5: 120 boots of each
  kind); Chris tries it on Harriet.
- Still waiting for Chris: the heading font, the lock-order checker.

### Stage 9a, session 21
Note 0026's Changes list what building settled.
- Apps (each by a Sonnet subagent, reviewed): `apps/calculator` + `lib/calc` (1.3's
  expressions; `eval`, `format`, `Keypad`), `apps/snake` + `lib/snake` (seeded game),
  `apps/paint` + `lib/bmp` (MPL-2.0; 1.3's 24-bit files byte for byte, reads 24/32-bit),
  `apps/about` (`pbr.sysinfo`). Budgets: 4 MiB each, Paint 12.
- Sandstone: `Button::colour`, `Canvas::label`, `App::focus_changed` (note 0023, Changes).
- `lib/files`: `Files::report(app)` writes `[tree]` lines; the root program's desktop test
  follows each app (`follow_app`, `APPS`) and logs `Desktop test: app N (APP) grants: …`; the
  runner's `check_tree` compares tree, grants and manifest. Sandbox manager: `DESCRIBED`.
- Fixes: system windows bigger than their screen fit it (compositor `fit_in`); the desktop
  draws wallpapers only when idle (`undrawn`), the start menu's `BadSerial`.
- Desktop boot (first boot, after the gallery): `Run::apps` → calculator, snake, paint, about.
  Screenshots `build/qemu/desktop-<tag>.<app>-1x/2x.png`.
- Tests run here: host tests of every changed crate; desktop boots: x86-64 UEFI emulated, all
  three boots passed; x86-64 UEFI and BIOS under KVM, the first boot (every app step) passed
  and the second failed at Shut down (KVM only, below). ARM64 and the self-test boots left to
  GitHub's CI.

### Stage 9b, session 22
Notes 0018, 0022, 0024, 0025 and 0026 have what building settled in their Changes.
- **Leftovers from 9a**: the maximise button is greyed out on windows that can't be resized
  (compositor pictures redrawn); `-no-reboot` only for boot tests, so Restart restarts under
  `cargo xtask run`.
- **The KVM hang** was the desktop test's: the root program polls every 200 ms for the app
  launched from the start menu, and under KVM it could open and close in between; it now
  logs seeing it and the runner waits for that line. Found with a new diagnostic: on x86-64 an
  NMI makes the kernel print its scheduler's state, and the runner sends one when a boot hangs.
- **Apps** (each by a Sonnet subagent, reviewed): `apps/notepad`, `apps/files` (with
  `lib/browse` making, renaming and removing), `apps/terminal` (with the shell moved into
  `lib/shell::program` behind a `Console` trait, shared with the text shell, and 1.3's missing
  commands in both), the desktop's **Screens dialog** (`lib/desktop::arrange`,
  `screens_window`). Manifests and grants are Opus's: Notepad (windows, picker, documents rw,
  opens txt md), Files (trusted, windows), Terminal (trusted, windows, sysinfo, data); the text
  shell asks for sysinfo too. Budgets 8 MiB each.
- **Capability work (Opus)**: `pbr.sandbox @12 openers()`; Files' Open with… (`prepare`,
  `choose` with the file read-write only if the user may change it, `start`, `cancel` on
  failure); `check_serial` counts a press in the window's own dialog (Notepad's "Save
  changes?" → picker); spawning short of memory answers `NoMemory` instead of panicking the
  sandbox manager (`ElfError::NoMemory`).
- **Found by the boots**: the desktop dropped every event when no Screens window was open (a
  `?`); the root program held every test app's process to the end, pinning their budgets in
  the session until Files couldn't open Notepad (`ended` now takes the process); Terminal's
  `edit` didn't pass the path to Notepad; runner races (double clicks, lines seen before).
- **Desktop boot**: Notepad, Files and Terminal steps as note 0026 section 7 lists, each app's
  `[tree]` lines checked (trusted apps against grants that are all `Trusted`), the clipboard
  from Notepad to Terminal, and on two-screen machines the Screens dialog's live mirroring.
  Screenshots: `build/screens/desktop-x86_64-uefi.{notepad,files,terminal}-{1x,2x}.png`.

### After stage 8 (16 November)
- Chris ran `m6` on Harriet with `run-prettybigrock.bat` (UEFI and BIOS): the desktop, the
  start menu (Windows key, Ctrl+Esc) and apps all work. **The keyboard and mouse stopped after a
  minute or two**: the PS/2 driver drained the controller and only then acknowledged its
  interrupts. The lines are edge-triggered and masked until acknowledged, so a byte arriving in
  between was never signalled, and the controller then waited for it to be read forever. Fixed
  by acknowledging first (`e81a6f0`); reproduced and checked with QEMU's PS/2 pair driven over
  QMP. The test boots mostly use virtio input, which is why they never caught it.
- `run-prettybigrock.bat` gives QEMU no tablet, so the pointer is QEMU's grabbed PS/2 mouse
  (Ctrl+Alt+G releases it); on `arm` there is no pointer at all. Adding `-device
  virtio-tablet-pci` would fix both (offered to Chris, not done).
- Chris is moving the long build sessions to Claude Code on Impala to save usage; this file and
  `docs/m6-plan.md` moved into the repository so that every session keeps them up to date.

### Stage 8, session 20
Note 0025's and 0026's Changes list everything settled.
- `lib/fsserve`: `pbr.file.limit(rights, records)` (records per grant), nested shares. The
  sandbox manager makes every grant with it (4096; 16384 per trusted entry).
- `pbr.sysinfo` (users service, one badge; memory via `pbr.supervisor @4 memory`, users only).
  Sandbox manager gets it at role 1007, apps at 1005. `pbr_manifest::VERSION` = 2.0.0-alpha.1.
- `check`: `pbr.storage @6`, `pbr.users @12` (volume 0 = system), RockFS server `check [repair]`
  mode reporting through `pbr.fs.host @3 checked`. Checking a volume restarts sessions that
  hold it (open question: check while mounted).
- Sandbox manager: `grant @10` (picker only; app must have `picker` decided in its manifest);
  covered paths answered through the app's own grant; desktop sessions keep `apps/picker`
  running; picker kind may also call `details`; apps' picker caps are *moved* (no DUPLICATE).
- `lib/browse` (MPL-2.0, Sonnet-written): `Folders` (lib/files on target, `MemTree` on host),
  sorting, filters, places, kinds + icons, paths, formats.
- `apps/picker`: receiving thread + sandstone window (`Settings.over` → `create_over`), one
  per app, serial checked on arrival; last folder per app in `/Home/Apps/picker/last.txt`.
- `sandstone::picker::FilePicker`: helper thread, shares the event loop's notifier (the
  notifier copy can't be duplicated!), answers via an own bit; `FilePicker::mount`.
- `apps/permissions`: `Settings.system`; polls once a second; Take back / Stop.
- Desktop: window menu "What can this app reach?" launches the viewer with the app number.
- Compositor: system windows over a window are clamped onto its screen.
- Budgets: session 64 MiB, users 224, storage 144, gallery 16.
- Tests: host (picker 15, viewer 6, browse 61, fsserve limits), self-test
  `services/root/src/pickerparts.rs`, desktop boot (gallery → picker save/replace/open/1.3
  disk; viewer from window menu; windowprobe picker refusals). Runner helpers:
  `last_program_view`, `program_view`, `click_row`, `keep_window`, `visible_point`;
  `move_to` now corrects a relative move that lands elsewhere; `pick_row` accepts a click that
  opened the row as a double click.
- Screenshots `build/qemu/desktop-<tag>.picker-1x/2x.png`, `permissions-1x/2x.png` (sent to
  Chris with the host 2x pictures).

### Next
- Chris's answer on the heading font (`theme::HEADING`; left as it is in 9a).
- **Start menu and Shut down** (session 21, after 9a, Chris's request): menus choose on
  release; Shut down and Restart ask first (`pbr_desktop::confirm`, note 0024's Changes). The
  KVM-only `Broken pipe` at Shut down is gone with it (the runner's last write is now the
  release; `click_ending` also tolerates QEMU stopping). Desktop boots under KVM passed on
  x86-64 UEFI and BIOS, all three boots.
- **Solved in 9b: the hang under KVM, seen twice in six runs** (x86-64 UEFI desktop boot, both at the
  start-menu step, just after the test window ends; never emulated or on CI; both after the
  start menu began choosing on release, none in the four KVM runs before). Nothing more is
  logged by anyone; the root program, whose calls all time out in 30 s, never reports; cores
  sit in `idle_loop`/`wait_for_interrupt`, one in `sched::tick`. Hypothesis: a core stops
  getting timer interrupts, so threads asleep on it (each core wakes only its own timed
  waits, `sched/mod.rs` `tick`) are never woken. **It wasn't**: an NMI dump showed every core
  ticking; the root program's 200 ms poll missed an app that opened and closed in between, and
  it now logs seeing it (DEVLOG, stage 9b). Not a kernel bug.
- **Done in 9b**: the greyed maximise button and Restart under `cargo xtask run` (Chris, 17
  November).
- **Windows fit their screen** (after 9a, Chris's choice): resizable app windows open no bigger
  than the work area (note 0022's Changes); Paint is resizable with a scrolling picture and
  File and Edit menus (note 0026's Changes). A window dragged by hand to a smaller screen keeps
  its size.
- Left open: QEMU 8.2.2 SIGSEGV now seen on GitHub too (early kernel, x86-64 UEFI); no
  backtrace yet (16 early boots in a loop here didn't crash). Since 6 December the Stress
  workflow keeps QEMU's core dumps with a backtrace (`.github/scripts/qemu-backtraces.sh`;
  the machines have `dump-guest-core=off`, so a core is megabytes), and its `qemu` input
  runs a release built from source (11.1.4) instead of Ubuntu's. Impala's own QEMU is 10.2.1. Why a long relative pointer move overshot to the
  screen's corner (twice in Stress, after the probe's picker was cancelled). The users service
  couldn't restart chris's session beside alice's on ARM64 in a self-test variant (budget never
  came back within a minute).
- Lock-order checker for plain `SpinLock`s: Chris to decide whether before M7.

### Earlier stages
- Stage 7 (`4d08afe`): sandstone. Stage 6 (`6c61545`): the session's desktop. Stage 5
  (`47780cf`): display server. Stage 4 (`b8044d1`): input. Stages 0 to 3: `f639a72`, `7ec222c`,
  `2de1a6c`, `c145d03`.
- Notes 0019 to 0026 accepted by Chris on 9 November. Plan in `docs/m6-plan.md`.
- Open from earlier: ARM64 EL2 virtio-gpu slow restart (seen once); us-intl AltGr to check on a
  real keyboard; Chris hasn't run `2de1a6c` or later on Impala; `run-prettybigrock.bat arm`
  untested.

## Published (GitHub)
- Repo: https://github.com/chrisjcdow/PrettyBigRock. `main` and `m7` at the M7 completion
  commit (7 December 2026).
- Releases: `fynbos-1.0`, `v1.1`, `v1.2`, `v1.3`, `v2.0.0-alpha.1` (M6), `v2.0.0-alpha.2`
  (M7, 7 December 2026). Whether M8 ends with
  `2.0.0-alpha.3` or the first beta (ROADMAP.md, "Releases") is for Chris to decide.

## Open questions
- **App names**: keep the generic names unless Chris strongly approves a change; names must
  make sense for the app, puns welcome. Rock Art (Paint) and Boomslang (Snake) done in 10a;
  Chris kept Notepad (18 November).
- Terminal: per-cell colour in `lib/terminal`'s grid (1.3's green prompt, coloured `fetch`);
  stopping a running command with Ctrl+C. The display server can't list tablets (the Screens
  dialog offers only those in `screens.txt`).
- DESIGN.md section 16: Q5 cryptography; Q6 a kernel name; Q7 running Linux programs.
- The heading font. Note 0022's open questions. (Named time zones with summer time: M8
  stage 5, note 0041.)
- **Before stage 8**: whether the hardest cryptography (curve field arithmetic, ML-KEM)
  comes from formally proven sources (fiat-crypto, libcrux) vendored as source, as a narrow
  exception to D13, with reference libraries as test oracles only (note 0039, open
  questions). We write our own meanwhile; proven code can be swapped in.
- A lock-order checker for plain `SpinLock`s before M7.
- Checking a volume while it stays mounted (note 0026).
- Window options apps may ask for (style, size hints, full screen, staying on top), chosen from
  what the display server offers, which keeps the last word; full screen only in answer to a
  press, always left with a key the server keeps, and announced by it; the user overrides with
  rules and the window menu. Wants its own design note (a `pbr.window` version 2) when needed;
  not for M6. Discussed with Chris, 17 November.

## Working notes
- `CLAUDE.md` has the workspace set-up and test commands. Additionally:
- **Saving usage** (Chris's weekly limit is shared by every Claude app): keep sessions short
  (one sub-stage each); read only the note sections the part being built needs; don't run
  `cargo xtask ci` locally and poll it: run host tests and the one boot configuration changed,
  push, and let GitHub's CI run the rest; Stress once, at the end of a stage.
- **On Impala** (Claude Code, Ubuntu, 4 cores / 8 threads, 32 GB): the workspace workarounds in
  CLAUDE.md (pinned `stable`, `library/` cloned by hand) aren't needed; rustup and the Rust
  download site work. Push with Chris's own git sign-in; no bundles or Harriet folder needed.
- **KVM on Impala**: `PBR_QEMU_KVM=1` makes `cargo xtask qemu-test` and `run` add `-accel kvm`
  to the x86-64 machines (opt-in; ARM64 and GitHub's CI emulate as before). Use it for x86-64
  boot tests here; a failure seen only under KVM goes to Chris.
- **In the claude.ai cloud workspace** (2 CPUs): clone with `add_repo` (access push), then `git
  clone --depth 50 --branch m6 https://github.com/chrisjcdow/prettybigrock`; `git config
  user.name Claude`, `user.email noreply@anthropic.com`. Pushing works: `git -c
  push.negotiate=true push origin m6`.
- apt (`apt-get update` first): `qemu-system-x86 qemu-system-arm qemu-efi-aarch64 ovmf nasm
  gcc-multilib dosfstools mtools`.
- In the cloud workspace every cargo command **and rustfmt** needs `RUSTUP_TOOLCHAIN=stable`;
  `mkdir -p` the `library/` symlink's parent first.
- Clippy for the OS target: `RUSTC_BOOTSTRAP=1 cargo clippy --package X --target
  targets/x86_64-unknown-prettybigrock.json --target-dir target/programs -Zjson-target-spec
  -Zbuild-std=core,alloc,compiler_builtins -Zbuild-std-features=compiler-builtins-mem -- -D
  warnings`. Host `cargo build -p pbr-files` fails by design (OS-only); OS-only deps go under
  `[target.'cfg(target_os = "prettybigrock")'.dependencies]`.
- A program crate with a host-tested library (gallery, picker, permissions) needs its `main.rs`
  empty on the host. New MPL-2.0 libraries go in `licence_for`; new apps in xtask's program
  list, archive file list, PROGRAM_CRATES and HOST_CRATES.
- Giving a capability to a spawned process *as a copy* needs DUPLICATE on it; move it
  (`into_raw`, `true`) otherwise. Things derived through a capability have at most its rights.
- Self-test memory is tight: a new filesystem server takes 8 MiB of the storage service's
  budget for good; a session restart needs a session's budget free in the users service.
- One configuration's boots: `PBR_QEMU_ONLY="x86-64, UEFI" PBR_QEMU_BOOT=desktop cargo xtask
  qemu-test` (about 9 minutes in the cloud workspace). A full `cargo xtask ci` there about 80
  minutes. Stress takes 2 to 2¾ hours on GitHub. A running job's log: `gh api
  repos/chrisjcdow/PrettyBigRock/actions/jobs/JOB/logs` (the run's `--log-failed` only works
  once the whole run is done); grep `-a "FAILED\|SIGSEGV\|Run [0-9] failed"`.
- The runner's failure message is in its log after a line `FAILED` (`grep -a -A1 "^FAILED"`).
- **Subagents**: Sonnet via the Agent tool, `model: sonnet`, in the background, each in **its own
  git worktree** (`git worktree add ~/pbr-wt/NAME HEAD`) with its own `CARGO_TARGET_DIR`. Briefs
  in a scratch folder (common.md + one per job). Copy back, review, test, commit.
- **Scripted edits to Rust**: assert the old text is found; rustfmt may have reflowed it.
- Boot logs: `build/qemu/desktop-<tag>.txt`, `desktop-again-<tag>.txt`, `desktop-text-<tag>.txt`;
  registers dumped on hangs (`grep -a "is in"`).
- Trying a boot by hand with PS/2 input: boot as `run-prettybigrock.bat` does with `-qmp
  unix:/tmp/qmp.sock,server,nowait` and send `input-send-event` (`rel`, `btn`, `key`) over QMP;
  `screendump` for pictures. Values must be whole numbers.
- GitHub: `git fetch origin m6`, then `git -c push.negotiate=true push origin m6`. Stress:
  `gh workflow run stress.yml --repo chrisjcdow/PrettyBigRock --ref m6 -f runs=5` (add
  `-f qemu=11.1.4` for QEMU built from source). A QEMU crash's backtrace is in the job's log
  under "Backtraces from QEMU's core dumps", and with the core in its `stress-logs-N` artifact.
- Harriet (from the cloud workspace): the Software Development folder connected; ask for
  deletion before the first fetch (git leaves lock and `tmp_obj_*` files otherwise). Harriet now
  has `m6` checked out, so update it with `git -c core.autocrlf=true pull --ff-only origin m6`,
  not `git fetch origin m6:m6`. Without `core.autocrlf=true`, git from Linux sees every file
  as changed (Windows line endings) and refuses to pull.
- Batch files can't be tested in the workspace. QEMU's `-name` can't contain commas.
