# 0043: How M8 is tested, the order of building, and the release

Status: Accepted · 8 December 2026, accepted 8 December 2026 (from its key decisions) · Related: notes 0026 (the boot tests), 0031 (M7's
configurations, stages and release), 0032 (log levels), 0033 (fuzzing and soak tests), 0035 to
0042 and 0044 (what M8 builds); `docs/m8-plan.md` Q2, Q7, Q12, Q13 and Q14; milestone M8

## The problem

M8 is the largest milestone yet and the first that reads what strangers send at their own
pace. Notes 0035 to 0042 each say how their own parts are tested. This note says what holds
them together: the fuzzing every parser gets, the test networks that stand in for the internet
(which tests never touch, plan Q7), what each boot configuration gains, the soak test, Roxy's
and Harriet's visits, the stages in order with who builds each, and the release.

## Key decisions

1. **Fuzzing comes first and stays** (plan Q2): stage 1 sets up `fuzz/`, a workspace of its
   own with its own pinned nightly toolchain, and a fuzz target for every parser that exists.
   From then on **a parser isn't finished without its fuzz target**. Every push fuzzes each
   target briefly; each night fuzzes them for hours. Every crash found becomes an ordinary test
   before it is fixed.
2. **Our own test network instead of the internet** (Q7): `tools/testnet.py`, a Python program
   the boot tests connect to QEMU by a socket, plays a home router: DHCP, IPv6 router
   advertisements, DNS, NTP (with a time it chooses), and web servers (HTTP, and HTTPS with a
   test certificate authority only the test build trusts). In its **hostile mode** it attacks:
   bad checksums, overlapping fragments, TCP segments outside the window, floods, lying DNS
   answers, a clock that jumps, certificates wrong in every way. QEMU's own built-in network
   (slirp) is used too, on one configuration, as a second, independent router. Neither can
   reach the outside world.
3. **Every configuration gains a network, except one, on purpose**:

   | | x86-64 UEFI | x86-64 BIOS, Roxy-like | ARM64 UEFI (EL1) | ARM64 EL2 |
   |---|---|---|---|---|
   | Card | virtio-net (modern) | virtio-net (**legacy ID** `1af4:1000`) | virtio-net (modern) | **none** |
   | Network | `testnet.py`, then hostile mode | QEMU's slirp | `testnet.py`, **IPv6 only** (Roxy's network has no global IPv6, so it is tested here) | — |
   | Random | virtio-rng | none (RDRAND, jitter) | virtio-rng | none (RNDR or jitter) |
   | Secure Boot | a **fifth configuration**: OVMF with Secure Boot on and our key (note 0042) | | | |

   EL2 checks that a machine without a network starts, says so plainly, and that `fetch` fails
   cleanly. QEMU has no RTL8168, so `lib/rtl8168` is tested against a simulated chip on the host
   (note 0037) and for real on Roxy.
4. **The soak test** (note 0033): the desktop configuration under KVM on Impala for **72
   hours**, driven from outside, with apps opened and closed, files written and changed, pages
   fetched, screenshots taken, USB devices plugged and pulled, services crashed on purpose and
   an update installed and fallen back from. Every ten minutes it records memory, objects,
   handles, sockets and log size; after the first hour none may keep growing. Then **24 hours
   on Roxy**, on Chris's network, fetching a page each minute.
5. **The review that tries to break our cryptography** (Q14) is a stage of its own (stage 8b),
   and so is the **review of everything that hands out capabilities** (as in M7): the network
   grants, screenshots, the update service, `ENTROPY` and `CLOCK`.
6. **Roxy visits four times** (section 4): link up; an address; a real website; the release
   candidate, on a network of its own. **Harriet's two visits are optional** and never hold up
   a release: Secure Boot is tested in QEMU with OVMF, and the writer on GitHub's Windows
   runner; any spare PC with Secure Boot can do the real-hardware check instead.
7. **The order** (section 5): notes, log levels, fuzzing, files that change, random numbers and
   the first cryptography, pictures, time zones, network devices, the stack, TLS and HTTP,
   releases people can trust, clocks for other worlds, then the soak test, reviews and release.
   An optional **`2.0.0-alpha.3`** after stage 5 (Q13) if Chris wants the pictures and
   wallpaper on Roxy early.
8. **The release is `2.0.0-beta.1`** (Q12), the first signed one, reproduced on Impala before
   Chris signs it, with the image writer for Linux and Windows. If signing or the two slots
   aren't ready, it is `2.0.0-alpha.3` instead, and the beta waits.

## The design

### 1. Fuzzing

- **`fuzz/`**: its own workspace (the system's `Cargo.toml` never names it), using `cargo fuzz`
  (libFuzzer and two small crates, `libfuzzer-sys` and `arbitrary`, allowed here only: Q2), with
  `fuzz/rust-toolchain.toml` pinning a nightly. DESIGN.md section 14 lists it under tools.
- **Targets in stage 1**: partition tables, RockFS (mounting and checking a hostile image),
  FAT32, `lib/archive`, manifests and settings, the log's records, the shell's command line,
  USB descriptors, HID reports, AML, BMP, the font file, ELF, the message codec of `pbr.*`
  interfaces. **Added with their parsers**: PNG, DEFLATE, JPEG; time zones; MIME detection;
  Ethernet, ARP, IPv4, IPv6, ICMP, UDP, TCP, DHCP, DNS, NTP; the RTL8168's PHY patch; DER,
  X.509, every TLS message, HTTP; the release manifest and key list.
- **Invariants, not just crashes**: where a parser has a writer, the target checks that what it
  reads, written and read again, is the same (round trips); `lib/net`'s TCP target runs two
  stacks against each other through a mangling network and checks the bytes arrive intact.
- **Differential targets** give the same input to ours and to another implementation, linked
  into the fuzz binary only: `lib/crypto` against OpenSSL (note 0039), and `lib/deflate`
  against zlib. (`lib/tz` and `lib/jpeg` are compared with `zic` and `djpeg` by host tests,
  which call those programs.)
- **In CI**: every push runs each target for 30 seconds in a job of its own, in parallel with
  the boot tests; a nightly workflow runs each for an hour, keeps the corpus (the interesting
  inputs found so far) as a cache, and opens an issue for any crash. Corpora are seeded from the
  test files we already have, and small minimised seeds are committed in `fuzz/seeds/`.
- **OpenSSL 3.5 or later** is needed for ML-KEM and SLH-DSA cross-checks; Impala has 3.5.5, but
  GitHub's Ubuntu 24.04 has 3.0. CI builds an OpenSSL release once and caches it by version, as
  the Stress workflow does for QEMU.

### 2. The test networks

- **`tools/testnet.py`** (Python's standard library only, like the other tools) talks to QEMU
  through `-netdev stream` (a socket carrying whole Ethernet frames). It is written from the
  RFCs, independently of `lib/net`, so the two check each other. It holds a fixed address plan
  (`192.168.77.0/24`, `fd77::/64`), a DNS zone (`test.pbr`, with names for each test), an NTP
  server whose time the test sets, and HTTP and HTTPS servers (Python's `ssl` module, so
  OpenSSL is the TLS peer) with pages of known content and size, including one of 10 MB.
- **Hostile mode** is a list of named attacks, each run against a running system, which must
  then still answer a ping, still fetch a page, and have logged the attack where it should. The
  list grows with each bug found.
- **QEMU's slirp** on the Roxy-like configuration, with `restrict=on` (so the guest can reach
  nothing outside) and the test's web server reached by `guestfwd`.
- **The desktop boot** gains M8's "done when" as steps: in Terminal, `net` shows an
  address, `fetch http://www.test.pbr/hello.txt page.txt` saves the page and its contents match, and
  `https://www.test.pbr/` is refused, its certificate being from an authority no app trusts; Print
  Screen, then Paint opens the screenshot; the wallpaper is the photo and, after the Wallpaper… dialog, Table Mountain at
  dusk (reference pictures).

### 3. The boot configurations

Section 3 of the key decisions' table, plus:
- **Secure Boot** (note 0042, section 7): a fifth, x86-64 only and self-test only, so it costs
  one boot: OVMF's Secure Boot firmware with our test key enrolled, which must start; and the
  same with one byte of the loader changed, which the firmware must refuse.
- **Updates that fall back** (note 0042, Testing): their boots run on x86-64 UEFI and the
  Roxy-like configuration, which between them start through UEFI and the BIOS.
- **CI time**: measured before and after each stage that adds boots; if the longest job grows
  by more than a quarter, I report it to Chris with what could be cut, as in M7.

### 4. Roxy and Harriet

| Visit | Stage | What Chris does | What it shows |
|------|------|------|------|
| Roxy 1 | 6 | Start the stick 20 times, through UEFI and the BIOS, with `log=debug` | The RTL8168E's link comes up every time, with and without the PHY patch (note 0037) |
| Roxy 2 | 7 | Start, then `net`, `ping` the router, `lookup` a name, `date` | An address from PItato's `testnet.py` (Roxy's whole network, Changes), IPv6 on that network, the clock stepped from NTP |
| Roxy 3 | 8 | `fetch` three real websites; Print Screen; Paint; the wallpaper | M8's "done when", on real hardware and the real internet |
| Roxy 4 | 11 | The release candidate, written with the image writer; an update installed from a stick, then one that fails and falls back; the 24-hour soak | The release as people will get it |
| Harriet 1 (optional) | 9 | Add a Secure Boot key made for this test alone to the firmware's list (never the published test key), start the stick, then remove the key | The firmware accepts our signed loader |
| Harriet 2 (optional) | 9 | The image writer's window | It lists only removable drives, writes, checks, and the stick starts on Roxy |

**Roxy's network**: Roxy is kept apart from Chris's other devices, on his router's guest network
if it can put an Ethernet port on it, or behind a small travel router of its own. Separate
internet access isn't needed: in M8 PrettyBigRock only makes outgoing connections.

**Harriet**, if used, is Chris's everyday machine, so before any visit: BitLocker's recovery
key is at hand, or BitLocker is suspended until the test is over (changing Secure Boot's keys
makes Windows ask for it); only the stick being written is plugged in; and the firmware's
"restore factory keys" is known. PrettyBigRock has no NVMe driver, so Harriet's own disk is
invisible to it.

**Never enroll the published test key in a real machine's firmware**: its private half is in
the repository, so anyone could sign something that machine would then trust. QEMU's
configuration uses it because QEMU's firmware is thrown away after each boot. A real machine
gets a key made for the test, whose private half is kept nowhere (Changes, 27 December), and
loses it again after the test.

Each visit has a short sheet of steps in `docs/roxy/` (as M7's did), and its results go into
DEVLOG and the notes.

### 4a. The soak test, in detail

Two words on the kernel's command line, so that the same system can be soaked on Impala and on
Roxy, and a release build can be:

- **`soak`** (or `soak=SECONDS`, for trying the test itself): the system starts as it does for a
  person, and **counts itself** every ten minutes. It works in a release build: whoever can write
  the command line already owns the machine, and the counts name no files and no users.
- **`soakleak`**: the planted leak. The root program keeps one more handle every minute. It is
  compiled out of release builds.

**What is counted, and by whom.** Everything goes to the log, so Roxy's run keeps its own record
on the stick (note 0032).

| Who | Line | What |
|-----|------|------|
| The kernel | `Census N: …` | Pages free; heap in use; capabilities; how many of each kind of object exist (processes, threads, memory objects, endpoints, notifications, replies); records logged so far |
| The kernel | `Census N: "NAME": …` | For all running processes of one name together: how many, their threads, their handles, and the memory they have used of their budgets |
| The root program | `Soak: …` | The network service's sockets and grants; each volume's free space |

Objects are counted **where they are made and freed**, not by walking the processes. A process
that has ended but is still held by somebody is on no list; that is exactly the leak to find.

**Services crashed on purpose**, in one stretch a day: from the second hour to the seventh the root
program stops one service every ten minutes as a crash would: input, network, display, update,
storage, the device manager, in turn, so each once an hour. It says so **three minutes before**
(`Soak: stopping NAME in 180 s`) and says when it was started again, so whoever drives the desktop can finish
what it is doing and wait. ("Started again" in the log means that a new process runs, not yet that it
answers; that the services work shows in the rounds that follow, and in the counts that ask the
network and storage services.) That is far below the restart policy's limit (note 0018, section 3).
Then nothing is stopped for eighteen hours. Both halves are needed: something lost at each restart
shows in the first; a service's own leak shows only in the second, since a restart gives back
everything the service held.

**Driving it** (`cargo xtask soak`, the Roxy-like x86-64 BIOS machine under KVM, with `desktoptest soak` so that the
desktop describes itself). A round takes a few minutes and is mostly waiting, since Impala is used
for other things: an app opened and closed; a file written, changed and removed; a page fetched
from the test network; a screenshot taken and removed; the USB stick plugged and pulled. Every
sixth hour an update is installed, which writes the other slot and needs no restart. **The
restart, and an update that falls back, come once, after the last count**: a restart sets every
count back to nothing, so in the middle it would hide a leak.

QEMU's serial port goes to the runner through a pipe, not to a file: three days of the desktop
describing itself would be gigabytes. The runner keeps the last part for driving, and saves the
counts, the warnings and the errors for good.

**Judging it** (`xtask/src/soak.rs`, on any log: `cargo xtask soak-check FILE` reads the serial log
or a stick's `start-NNNN.jsonl`). Counts go up and down as apps open and close, so two counts can't
be compared. After the first hour the run is cut into windows, and a count **keeps growing** if over
five windows in a row
1. each window's *lowest* value is above the one before's, and
2. the last window's lowest is above the first window's *highest*.

A count that only wanders doesn't do both; a leak must in the end, however noisy the count,
because its lowest value rises without limit. Windows of 40 minutes, then of 1, 2, 3, 6 and 12
hours: short ones find a fast leak in an afternoon; those of 3 hours a service's leak of a handle
every 3 hours, the slowest one that shows between two busy stretches; the longest, the kernel's and
the root program's, which nothing restarts. Free
pages and free disk space are judged by how much is *used*. Records logged grow by nature, so what
is judged is how many are logged between counts; and a volume may grow by the 4 MiB that a start's
kept log may take (note 0032, section 5). A cache that fills up once can look
like a leak; the answer is to find out and say so here, not to loosen the rule.

### 5. The order of building

Each stage ends as before: every test passing on all configurations on GitHub's CI, small
commits pushed to `m8`, notes, STATUS, DEVLOG and ROADMAP up to date, and a report to Chris.

| Stage | What | Who |
|-------|------|-----|
| 0 | Notes 0036 to 0044 accepted. **Log levels** (note 0032, section 2): every program's messages given their level | Opus; moving programs to the macros may be Sonnet's |
| 1 | **Fuzzing** (section 1) for every existing parser, in CI and nightly | Opus sets it up; Sonnet writes targets for existing parsers |
| 2 | **Files that change** (note 0035) | Opus |
| 3 | **Kernel 1.6** (note 0036), `drivers/virtio-rng`; `lib/crypto`'s hashes, ChaCha20-Poly1305, Argon2id, Ed25519 and SLH-DSA | Opus; virtio-rng by Sonnet |
| 4 | **Pictures** (note 0040): `lib/deflate`, `lib/png`, `lib/jpeg`, screenshots, Paint, wallpapers | Decoders by Sonnet from the note, with Opus's review; `capture` and the screenshot right by Opus |
| 5 | **Time zones and kinds of file** (note 0041): `cargo xtask tzdata`, `lib/tz` with Mars, the clocks, `lib/mime`, `opens` | Opus; the `lib/mime` table by Sonnet |
| — | *Optional `2.0.0-alpha.3`* (Q13) | |
| 6 | **Network devices** (note 0037): `pbr.net`, `lib/netdev`, virtio-net, `lib/rtl8168` and its driver. Roxy 1 | Opus; virtio-net by Sonnet |
| 7 | **The stack** (note 0038): `lib/net` on the host and fuzzed, `services/net`, kernel 1.7, DHCP, IPv6, DNS, NTP, the network capability, `lib/socket`, the shell's commands; `testnet.py`. Roxy 2 | Opus |
| 8a | **TLS and HTTP** (note 0039): the rest of `lib/crypto`, `lib/x509`, the root store, `lib/tls`, `lib/http`, `fetch`, NTS. Roxy 3 | Opus |
| 8b | **The review that tries to break it** (Q14), round after round until one finds nothing new | Separate Opus sessions |
| 9 | **Releases people can trust** (note 0042): reproducible builds, signing, two slots, the update service, Secure Boot, the image writer (command line, then window). Harriet 1 and 2 if Chris chooses | Opus; the writer's window by Sonnet |
| 10 | **Clocks for other worlds** (note 0044), or at M9's start if M8 runs long | Opus; the catalogue's data checked by Sonnet against its sources |
| 11 | **The soak test**, the capability review, README, ROADMAP, DESIGN.md, every M8 note marked built, the release. Roxy 4. Stress with 120 boots of each kind | Opus; Haiku summarises the soak and stress logs |

Things that can overlap: fuzz targets for existing parsers while stage 2 is built; `testnet.py`
while stage 6 waits for Roxy; `lib/mime`'s table at any time.

### 6. The release, `2.0.0-beta.1`

- **Attached** (with the version in every name):
  - the stick image, zipped, with its `README.txt`;
  - the launcher with the QEMU images and data disk, as before;
  - **an update file** (`.pbu`) of `beta.1` itself, so installing an update and falling back can
    be tried before a real one exists;
  - **the image writer** for Linux and Windows;
  - the release manifest and its `.sig`, the Secure Boot certificate, and the loader's
    Authenticode signature on its own (note 0042, section 7);
  - `SHA256SUMS`, kept for people used to it.
- **The steps**: the tag; CI builds and keeps the results; Chris runs `cargo xtask release` on
  Impala, which builds again and compares byte for byte; if they match, `cargo xtask sign` with
  his passphrase; the signed files are published as a pre-release.
- **The release notes** say what a beta means (ready to be tried by others, not yet for
  important data), what is new, how to enroll the Secure Boot key, that sticks from alpha.2 must
  be written again with the writer, and Intel's microcode and the RTL8168E patch are under
  their own licences. Both are put in by the build from pinned, checked copies
  (`PBR_MICROCODE=build/microcode/intel-ucode` and `PBR_FIRMWARE=build/firmware`, after `cargo
  xtask microcode` and `cargo xtask firmware`), so CI's build and Impala's match.

## Testing this note's own parts

- `testnet.py` against Linux: a host test runs it with a Linux network namespace as the client
  where the CI runner allows (DHCP from `udhcpc` or `dhclient`, names from `dig`, a page from
  `curl`), so the stand-in router is itself checked against an independent stack.
- The soak test's measurements: a planted leak (a test build that keeps one handle a minute)
  must make it fail within six hours.
- The fuzz setup: a planted bug in a test-only parser must be found by its target within the
  30-second CI run.

## Alternatives considered

- **Testing against the real internet**: results would depend on other people's servers and
  networks, and CI would leak traffic; Roxy's visits cover the real internet.
- **Only QEMU's slirp**: it can't attack, can't serve NTP, and only has IPv6 in a basic form;
  `testnet.py` can do everything a test needs.
- **A shorter soak** (a night): the slow leaks note 0033 is after (a handle every few minutes)
  show only over days.
- **Our own fuzzer**: weeks of work to be worse than libFuzzer (Q2).

## Open questions

- Whether the nightly fuzzing should also run on ARM64 (libFuzzer on GitHub's ARM runners).
- A permanent public server (`testnet.py`'s sites on the internet) for people trying the beta
  to check their network, later.

## Changes
- 30 December 2026: **the desktop boot really does fetch a page now** (section 2), which it had never done.
  The page comes over plain HTTP. The section had said HTTPS, but the test network's certificate is from the
  test's own authority, and an app that trusted it would be a hole in the real system; so Terminal must
  refuse it, and a page over HTTPS from a trusted site stays the self-test's part. The soak test's rounds
  fetch a page too (section 4a).
- 27 December 2026: **the soak test in detail** (section 4a, new): the system counts itself, with
  a word on the command line, so Roxy's run needs nothing beside it; the update's restart and
  fallback come at the end, since a restart sets every count back.
- 26 December 2026: **the test machines' UEFI firmware doesn't use the network card** (`-fw_cfg
  opt/org.tianocore/VirtioNetSupport=no`; section 3). Its network drivers ask its virtio random number
  driver for bytes from a timer, and that driver waits for ever if a second request comes while a first
  is waiting: about one ARM64 start in 150 stopped there, before our loader. Our own driver has the card
  as before. What is no longer tested is taking over a card that the firmware has used.

- 26 December 2026: Secure Boot is tested by three short boots in the x86-64 UEFI configuration instead of
  a fifth configuration (section 3; note 0042, Changes).

- 25 December 2026: **the nightly workflows are on `main` as well** (Chris agreed), since GitHub
  runs scheduled workflows only from there; until then neither had run. Each names the branch it
  tests (`TESTED`), which changes when a new milestone starts.
- 18 December 2026 (stage 7): **the test networks and hostile mode, as built.**
  - The boot test runner starts `tools/testnet.py` beside QEMU on x86-64 UEFI (both families)
    and ARM64 UEFI (`--no-ipv4`); the Roxy-like machine stays on slirp and EL2 has no card, as
    section 3 says. The self-test's network card test asks for whichever router is there (ARP
    for slirp's and testnet's, and an IPv6 router solicitation); the network service test pings
    the router its default route names, and on the test network looks up `test.pbr` names and
    fetches a 1 MiB page over TCP, checking every byte. Its NTP is 1000 s ahead of the computer
    running the test, so the clock is seen being stepped; the desktop boot that sets the clock
    to March 2027 tells testnet the same time.
  - **Hostile mode** is asked for over the test network itself: the self-test sends "attack NAME
    PORT" to the router's UDP port 7777, and testnet (only when started with `--hostile`)
    carries it out and answers "done NAME" once it is over, so the self-test knows exactly what
    each attack let through. Six attacks so far (bad checksums, fragments, a flood, forged
    resets into a live connection, router advertisements that must be ignored, forged DNS
    answers), run over each family the network has; after each, a ping must be answered within
    15 s and the page fetched again, and the network service's memory may not grow by more
    than 512 KiB from after the first attack to the end. Its first runs found two bugs: a lost
    wake-up in `granite::ring` (note 0008, Changes) and a zero-window probe left unanswered.
  - `PBR_TESTNET_PCAP=1` has testnet record every frame for tcpdump or Wireshark.
  - Still to come: a clock that jumps (one NTP server lying), TLS certificates wrong in every
    way (with TLS, stage 8), and floods measured against the card's own limits.

- 17 December 2026: Roxy's visit 2 uses PItato running `tools/testnet.py --raw eth0` as Roxy's
  whole network, as visit 1 did for the link (Chris, 16 December), not his home router.
  `testnet.py` answers NTP on 192.168.77.1, .2 and .3, and DHCP names all three (Chris chose
  this, 17 December): PrettyBigRock steps its clock only when three servers agree (note 0038,
  section 8), and with one server a battery clock more than a tenth of a second out would never
  be put right. The three are one clock, so the step shows the mechanism working on Roxy, not
  three independent servers agreeing; that waits for visit 3 and the internet's pools.
- 27 December 2026 (stage 9): **the key for Harriet's Secure Boot test is kept nowhere**
  (`cargo xtask secure-boot-trial`; the sheet is `docs/roxy/harriet-secure-boot.md`). Section 4 had its
  private half stay on Impala. It is needed only while the image is made, so it is made, used and
  forgotten in one run. The image is tried in QEMU before it is handed over: firmware that knows the
  certificate must start it, and firmware that knows only the public test key's must not.

- 8 December 2026: accepted by Chris from its key decisions. Corrected the same day: Harriet's
  Secure Boot test uses a key of its own, never the published test key. Harriet's visits made
  optional, with the precautions for them, and Roxy on a network of its own, at Chris's request.
- 8 December 2026: first draft.
