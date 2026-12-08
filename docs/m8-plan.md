# M8 plan: networking (draft, 7 December 2026)

This is the plan for Chris and Claude to agree before M8's design notes are written, as
`docs/m7-plan.md` was for M7. Once the notes are accepted they settle everything here; where they
differ, the notes win. **Status: agreed by Chris on 7 December 2026** (Q1, Q5 and Q11 answered; Q2 to Q4, Q6 to Q8,
Q10, Q12, Q13 and Q14 agreed as recommended; Q9 is settled with note 0040). Branch `m8` started at `bf0d82f` (M7's last commit,
the same as `main`).

M8's aim (ROADMAP.md): **PrettyBigRock gets an address on your network and fetches a page from
a web server, a screenshot can be taken from the desktop and opened in Paint, and the desktop
shows the photo wallpaper or, chosen instead, Table Mountain at dusk.** Around that, the roadmap
gives M8 files that change (note 0035, accepted), our own image writer, the time zone database
and MIME types, and note 0033's fuzzing, soak tests, reproducible builds and signed releases
and updates.

M8 is the largest milestone yet, and the first in which PrettyBigRock reads what strangers send
it at their own pace: every packet is hostile until parsed. That is why fuzzing comes first
(note 0033, section 6) and why the order in section 5 puts the network stack's parsers, host-
tested and fuzzed, before anything is connected.

## 1. What M8 has to work with

**Roxy's Ethernet**: a Realtek RTL8111/8168, PCI `10ec:8168` revision 06, at `02:00.0`
(`docs/m7-plan.md`, section 1). Realtek's chips share one PCI ID across about forty
versions, told apart by bits of the transmit configuration register, and several want a small
"firmware" patch for their PHY (the part that talks to the cable) that Linux loads from
`rtl_nic/*.fw`. Which version Roxy's is decides how much work the driver is (Q1).
Roxy's Ubuntu (7 December, `ethtool -i enp2s0`) runs it with **Realtek's own driver, `r8168`
8.055.00-NAPI**, not Linux's `r8169`, and loads no firmware file (Realtek's driver keeps its
PHY settings in its code instead). Its transmit configuration register (offset `0x40`, from
`ethtool -d`) reads `0x2F200700`: chip ID ("XID") **`0x2c2`**, which Linux's table names
**RTL8168E/8111E** (its `RTL_GIGA_MAC_VER_33`, whose PHY patch is `rtl8168e-2.fw`). Chris
installed Realtek's driver because, with Linux's own, **the link often wasn't up after
start-up**: our driver must bring the link up reliably at start, and test it on Roxy across
many starts (Q1).

**QEMU**: virtio-net on both architectures, and user-mode networking ("slirp"), which gives a
guest a private network with a DHCP server, a DNS server and the host at `10.0.2.2`. No
internet is needed: a web server on the host is reached through it. QEMU can also join two
guests, or a guest and a test program, through a socket (Q7).

**What exists already**: the ring buffers in `granite` (note 0008) were built for drivers'
bulk data; the boot information carries a random seed (note 0003); `lib/crc` has CRC-32;
`lib/testpng` writes PNG files on the host for the reference pictures, with no compression.
There is no compressed picture format, no cryptography and no source of random numbers for
programs.

**The photo**: `art/wallpapers/table-mountain-from-bloubergstrand.jpg`, a baseline JPEG,
4000x2252, 1.3 MB, with its EXIF place and time kept (Chris's choice). Baseline is the simple
kind of JPEG: a decoder for it is a few hundred careful lines.

## 2. The design notes M8 needs

Every note is Opus's: each hands out a capability, parses what strangers send, or holds a key.
Sonnet then builds what follows existing patterns (the drivers after the first, the extra
tests, the image writer's Windows half, the apps' conflict dialogs after Notepad's).

**0035 Files that change.** *Accepted* (7 December). Built early (section 5).

**0036 Kernel interface 1.6: random numbers, and what networking needs from the kernel.** Opus.
- A system call for random bytes, from a generator in the kernel (ChaCha20-based, as Linux and
  the BSDs use) seeded from the boot information's seed, `RDSEED`/`RDRAND` and ARM's `RNDR` where
  the processor has them, virtio-rng in QEMU, and timing jitter, and reseeded as it runs.
  TLS, TCP's sequence numbers, DNS's query IDs and the signing tools all need it; a weak one
  breaks all of them at once. (Version 1.5 is note 0032's log.)
- Whatever else the stack shows up: timers at millisecond resolution for TCP, and a cheap way
  for a driver to hand the stack many frames at once (probably nothing new: rings already do).

**0037 Network devices: `pbr.net`, virtio-net and the RTL8168.** Opus for the interface and
virtio-net; Sonnet for the RTL8168 once virtio-net is reviewed.
- `pbr.net`: what a network driver offers the stack. A pair of rings of frames, the hardware
  address, link up and down (told, not polled: note 0034), and the checksum and segmentation
  help the device can give (used only once everything works without it).
- The drivers hold only their device (note 0010). Roxy has no IOMMU, so on Roxy the RTL8168's
  driver is trusted with DMA, as every DMA driver there already is.

**0038 The network stack and the network as a capability.** Opus.
- One service, `services/net`, with Ethernet, ARP, IPv4, IPv6 and neighbour discovery, ICMP,
  UDP and TCP, each following its RFCs strictly (a table of which RFCs, and of which "should"s
  we take), host-tested and fuzzed as a library, `lib/net`, with no knowledge of drivers.
- Addresses: DHCP for IPv4; SLAAC and router advertisements for IPv6 (with RDNSS, the DNS
  servers a router announces); DHCPv6 later if a network needs it (Q5).
- **DNS** in the service, not in apps: an app asks for a name, never for a raw resolver, so a
  hostile app can't use DNS to smuggle data out unseen, and every app shares one cache.
- **The network as a capability** (DESIGN.md section 7.1): what an app may reach, from its
  manifest, shown in the permissions viewer and taken back like any capability (Q3).
- **NTP** for the clock (Q6), and what the clock does when the network's time disagrees.
- The socket interface (`pbr.socket`), shaped so that M9's POSIX sockets translate to it
  directly.

**0039 Cryptography, TLS 1.3 and HTTP.** Opus, and the most careful code in M8.
- `lib/crypto`, our own (DESIGN.md's Q5, Q2 here): SHA-256 and SHA-384, HMAC and HKDF, X25519,
  ChaCha20-Poly1305, AES-128-GCM and AES-256-GCM, ECDSA P-256 and P-384 verification, RSA
  signature verification, Ed25519, and the post-quantum ML-KEM (FIPS 203) and SLH-DSA (FIPS
  205) (Q14); constant-time where secrets are involved; tested against
  the published test vectors (NIST's, the RFCs', and Wycheproof's, Google's collection of
  edge cases that broke other libraries) and cross-checked on the host against OpenSSL.
- `lib/x509`: certificates, chains, names, dates, and a root store (Q4).
- `lib/tls`: TLS 1.3 only, as a client first (Q4), with the hybrid post-quantum key exchange
  X25519MLKEM768 from the start (Q14). A library in the app's own process, so an
  app's keys and data never pass through a shared service.
- `lib/http`: HTTP/1.1, as a client first, with redirects and chunked transfers; enough for a
  "fetch" command in the shell and for downloading updates.

**0040 Pictures: PNG, JPEG, screenshots and photo wallpapers.** Opus for the capture rule;
Sonnet can build the codecs from the note.
- `lib/png` (reading and writing, with our own deflate and inflate, replacing `lib/testpng`'s
  stored blocks) and `lib/jpeg` (reading baseline and progressive JPEG), both fuzzed.
- Screenshots: the display server captures only for a client the sandbox manager has marked,
  by a manifest key only system apps can hold (note 0022's security table gains one row).
  Print Screen saves to `Pictures` (Q9). Screen recording waits for M15.
- Wallpapers: a choice in the desktop's settings between the photo, filling any screen's shape
  by cropping, and the drawn "Table Mountain at dusk", which every release keeps.

**0041 Time zones and kinds of file.** Opus (it changes settings and manifests).
- The IANA time zone database, compiled at build time into a compact table in the system
  (it is public domain, so it can be kept in the repository like Roxy's ACPI tables), so the
  setting becomes a place ("Africa/Johannesburg") with its daylight saving, and the clock
  changes by itself when a rule says so (note 0034: told, not polled).
- MIME types beside extensions: manifests' `opens` names kinds (`text/plain`), Files' Open
  with… uses them, and a file's kind is found from its extension first and its first bytes
  second.

**0042 Releases people can trust: signing, updates that fall back, reproducible builds, the
image writer.** Opus.
- Reproducible builds: a CI job that builds twice, on different paths and dates, and compares.
- Signing: every release image and update signed with both Ed25519 and SLH-DSA, both checked
  before use, in formats that name their algorithms and allow several keys (Q8, Q14).
- Updates that fall back: two system slots on the boot partition, the new one tried once, the
  old one started again by itself if the new one doesn't reach the desktop (note 0033,
  section 3). In M8 an update is installed from a file; downloading it is Q10.
- UEFI Secure Boot: the loaders signed (Q8).
- **The image writer** (`tools/writer`), one Rust program for Windows and Linux (Q11): only
  removable drives, the SHA-256 and the signature checked, the drive held, the partition table
  written last, read back and compared.

**0043 How M8 is tested, the order of building, and the release.** Opus.
- Fuzzing in CI from stage 1 (Q2), the hostile-network tests (Q7), the soak test on Impala,
  Roxy's visits, and the release (Q12).

**0044 Clocks for other worlds.** Opus. *Added 8 December at Chris's request, after note 0041
gained Mars's clocks.* A catalogue (`data/worlds/`, each line with its published source: the
IAU's rotation models, JPL's orbits, NASA's Exoplanet Archive) of planets, moons, dwarf
planets, visited asteroids and comets, spacecraft and exoplanets; local solar time where a body
has a defined rotation, day and year counts, light-time from Earth, exoplanets' years from
their orbits, and saying plainly where a time of day isn't known. Any of them can be one of
note 0041's extra clocks. Not part of M8's "done when": built as a late stage of its own, which
moves to the start of M9 if M8 runs long.

## 3. Questions, with recommendations

**Q1. Roxy's RTL8168E.** *Answered by Chris (7 December):* an RTL8168E (XID `0x2c2`, section
1), whose link Linux's own driver often failed to bring up at start. *Recommend:* write the
driver for the RTL8168E first and the versions around it later, from the documented behaviour
of the open drivers (read, never copied: Linux's is GPL-2.0-only, which can't be mixed into
GPL-3.0 code anyway). The PHY patch, `rtl8168e-2.fw`, is firmware under DESIGN.md section 14's
rule, like the microcode: optional, never in the repository, taken from a path the build tool is
given, checked as untrusted data, listed with its licence (linux-firmware's, which allows
redistribution). The driver must work without it, and the Roxy visits compare the two. Link-up
at start gets its own check: Roxy started 20 times in a row, each reaching the network.

**Q2. Fuzzing needs one exception to "no third-party packages".** *Agreed by Chris (7 December).* Note 0033 chose
`cargo fuzz`, which is libFuzzer through two outside crates and a nightly compiler (for the
coverage instrumentation that lets a fuzzer learn which inputs reach new code). Note 0002 allows
only our own crates. *Recommend:* allow it as a **test tool**, like QEMU: a separate `fuzz/`
workspace that the system's build never sees, with its own pinned nightly toolchain, listed in
DESIGN.md section 14 under tools. The alternative, our own coverage-guided fuzzer, is possible
(the compiler's coverage instrumentation is the hard part, and it is the same nightly feature)
but would be weeks of work to be worse than libFuzzer. Nothing fuzzed ships with fuzzing code in
it.

**Q3. What "the network as a capability" means for an app.** *Agreed by Chris (7 December).* *Recommend:* three levels a
manifest can ask for, the user can see in the permissions viewer and can turn off:
- **`network local`**: only the local network (the router, a printer, a NAS);
- **`network internet`**: outgoing connections anywhere;
- **`network listen PORT`**: accepting connections, for servers (M14), system apps only at
  first.
An app without one can't send a packet or look up a name. Narrower grants ("only
api.example.com") fit the same capability later. Built-in apps in M8: only the shell's `fetch`
and the updater need the internet.

**Q4. Cryptography and TLS: how far, and whose roots.** *Agreed by Chris (7 December).* *Recommend:* our own cryptography (the
DESIGN.md Q5 plan, which this settles), TLS 1.3 only (nearly every web server offers it; TLS 1.2
doubles the work and the risk), client first, server in M14. For the certificates a web
server shows, the root store is **Mozilla's** list of trusted certificate authorities, the one
Firefox and most Linux systems use: data, not code, refreshed with each release, listed in
DESIGN.md section 14 with its licence (MPL-2.0). Outside review of `lib/crypto` would be worth
having before 2.0; any offer welcome.

**Q5. IPv6.** *Answered by Chris (7 December):* he has seen IPv6 on the home network but isn't
sure the provider gives it; `ip -6 addr show enp2s0 scope global` on Roxy shows whether it has
a global address (beginning `2` or `3`) as well as the local one (`fe80:`). *Recommend:* both
from the start either way (QEMU's slirp offers IPv6 too), with SLAAC and router advertisements;
DHCPv6 only when a network is found that needs it. Local IPv6 alone is worth having: it is how
devices on a home network find each other. **Checked (7 December): Roxy has no global IPv6
address**, so the provider gives none; on Roxy, IPv6 is tested on the local network only.

**Q6. The clock from the network.** *Agreed by Chris (7 December).* Plain NTP is unauthenticated: anyone on the path can move
the clock, and certificates' dates then lie. *Recommend:* NTP to the server DHCP names (or
`pool.ntp.org`) as soon as the stack works, accepting small corrections at once and a large one
only when several servers agree; **NTS** (NTP with TLS-made keys, RFC 8915; offered by
Cloudflare and Netnod) once TLS works, preferred over plain NTP. The battery clock stays the
start-up time.

**Q7. Testing the network without the internet.** *Agreed by Chris (7 December).* *Recommend:* CI and the boot tests never touch
the internet. The desktop boot gets an address from QEMU's slirp DHCP and fetches a page from a
small web server the test runner starts on the host (a test certificate authority for HTTPS,
which the test build trusts). A second QEMU network, a socket to a Python test program, sends
hostile traffic (bad checksums, overlapping fragments, TCP segments out of window, floods) and
checks the system stays up and answers correctly; the host tests do the same to `lib/net` far
faster. On Roxy, Chris's router hands the address and a real website is fetched.

**Q8. Who holds the signing keys.** *Agreed by Chris (7 December).* *Recommend:* an Ed25519 release key that **Chris** holds,
offline (on Impala, or better a USB stick kept apart), never given to GitHub: CI builds, Chris
checks the build is reproduced and signs, and only then is the release published. The public
key is built into the loaders and the updater. For **Secure Boot**, our own key, which the
user enrolls in the firmware once (instructions in the release); signing by Microsoft (so
it starts on any PC with Secure Boot on, unchanged) needs a company, a review and a shim
loader, and waits. Roxy predates Secure Boot; Harriet has it, so Harriet is where it is tried.

**Q9. Screenshots.** *Recommend:* Print Screen saves the whole desktop (every screen, as
placed) as one PNG in `Pictures`, named by date and time ("Screenshot 2026-12-07 08.52.36.png");
Alt+Print Screen saves only the window in front. A small note slides in saying where it went.
Screen recording waits for M15's video work.

**Q10. Downloading updates in M8?** *Agreed by Chris (7 December).* *Recommend:* no. M8 builds signing and updates that fall
back, installed from a file you choose (an update image on a stick); downloading them from
GitHub needs TLS, HTTP, redirects and a place to publish, and is better as its own small step at
M9's start, once the network has run on Roxy for a while.

**Q11. The image writer: window or command line?** *Answered by Chris (7 December):* a window
is wanted, and a command-line program first is fine. It runs on Harriet (Windows) and Impala
(Linux), with no outside crates, so on Windows every system call is declared by hand. So: the
command line first (it lists removable drives, you type the number, it shows the drive's size
and name and asks you to type `yes`), then a window on Windows using its own controls, within
M8. Writing it as a PrettyBigRock app stays in "Beyond".

**Q12. The release at the end of M8.** *Agreed by Chris (7 December).* *Recommend:* `2.0.0-beta.1`, the first beta, because M8
is where the system is first signed, can fall back from a bad update, and talks to the world: the
things that make it fit for others to try. If it lands without signed updates, `2.0.0-alpha.3`.

**Q13. Splitting M8.** *Agreed by Chris (7 December).* M8 holds more than M7. *Recommend:* keep it as one milestone (each part
is already a roadmap line), but release `2.0.0-alpha.3` midway if Chris would like the files,
pictures and wallpaper on Roxy before the network is finished; the beta then comes at the end.

**Q14. Cryptography that lasts: quantum computers and AI.** *Agreed by Chris (7 December),
after asking whether AI's recent progress in cryptanalysis should change the plan.* No
deployed encryption has been broken by AI; AI's proven strength is finding mistakes in
implementations and in new designs (Anthropic, July 2026: a weakness in HAWK, a post-quantum
signature candidate), and the large companies backed a faster move to NIST's post-quantum
standards on 2 December 2026. So:
1. **TLS's key exchange is hybrid post-quantum from the start**: X25519MLKEM768 (RFC 10024),
   X25519 together with ML-KEM (FIPS 203), so breaking either alone isn't enough, and traffic
   recorded today can't be read later by a quantum computer. Plain X25519 stays for servers
   without it.
2. **Releases and updates carry two signatures**, Ed25519 and SLH-DSA (FIPS 205, hash-based,
   relying only on the hash function), and both must hold. The release key is the most
   long-lived secret in the system: its public half is built into loaders for years.
3. **Algorithms can be replaced without a redesign**: every signature, key and update format
   names its algorithm, the system accepts several keys, and a key can be rotated by an update.
4. **256-bit symmetric keys and larger hashes where we choose**: AES-256 and ChaCha20 (a
   quantum search halves a key's strength, leaving 128 bits, which NIST rates as its highest
   category); SHA-384 or SHA-512 in long-lived signatures. For our own long-lived keys the
   **highest level each standard offers**: SLH-DSA at its 256-bit level, ML-KEM-1024 where we
   choose both ends. With websites, whatever the server offers.
5. **Against bugs found by AI**: fuzzing, Wycheproof, constant-time code checked by tests, the
   cross-check against OpenSSL, and a stage of its own in which a Claude review's only job is
   to break `lib/crypto` and `lib/tls` before anything relies on them; outside review before
   2.0 still wanted.
Website certificates stay classical until the web moves; decision 3 lets us follow.

## 4. Open questions from earlier notes

**Settle in M8:**
- The log's levels: every record is "info" today (note 0032, section 2's macros exist; programs
  haven't moved over). Stage 0.
- The serial-cable checks (note 0031, section 4), when the cable comes.
- A backtrace of GitHub's QEMU SIGSEGV, if it happens again (Stress keeps cores now).
- The logo, after Chris's feedback on the sketches.
- Named time zones with summer time (note 0024): note 0041.
- Note 0035's open questions (where RockFS keeps the change count; FAT32 drafts).

**Can wait:** everything in M7's "can wait" list that M8 doesn't touch; Wayland (M12); the IOMMU
(M11).

## 5. Order of building (a first sketch; note 0043 settles it)

0. This plan and notes 0036 to 0043, accepted. Meanwhile, the things left from M7: log levels.
1. **Fuzzing**: `fuzz/`, targets for every parser that exists, in CI (Q2).
2. **Files that change** (note 0035): versions, drafts and publish, watching files, Notepad's
   conflict dialog in sandstone.
3. **Random numbers** (kernel 1.6), then `lib/crypto`'s hashes and signatures: enough for
   signing and the image writer's checks.
4. **Pictures**: `lib/png`, `lib/jpeg`, screenshots, the photo wallpaper.
5. **Time zones and MIME types.**
6. **Network devices**: `pbr.net`, virtio-net, then the RTL8168 (Roxy visit: link up).
7. **The stack**: `lib/net` on the host and fuzzed, then `services/net`, DHCP, IPv6, DNS,
   the network capability, NTP (Roxy visit: an address from Chris's router).
8. **TLS and HTTP**: the rest of `lib/crypto` (with ML-KEM and SLH-DSA), `lib/x509`, `lib/tls`,
   then the review that tries to break them (Q14), `lib/http`, `fetch`, NTS (Roxy visit: a
   real website).
9. **Releases people can trust**: reproducible builds, signing, updates that fall back, Secure
   Boot, the image writer.
10. **Clocks for other worlds** (note 0044), or at M9's start if M8 runs long.
11. **Soak test**, the review, the release (Q12).

Stages 2 to 5 don't need the network, so a midway `2.0.0-alpha.3` (Q13) would follow stage 5.
