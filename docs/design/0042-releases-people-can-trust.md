# 0042: Releases people can trust: reproducible builds, signing, updates that fall back, Secure Boot and the image writer

Status: Accepted · 8 December 2026, accepted 8 December 2026 (from its key decisions) · Built 27 December 2026 (M8 stage 9); no release has been signed yet, since Chris makes the keys · Related: notes 0004 (the loaders and the boot disk), 0017
(users; administrators), 0027 (microcode on the boot partition), 0031 (the stick image; two
sticks from one image, section 2), 0033 (built to last, section 3), 0036 (random numbers), 0039
(`lib/crypto`: Ed25519, SLH-DSA, SHA-2, RSA); `docs/m8-plan.md` Q8, Q10, Q11, Q12 and Q14;
milestone M8

## The problem

Today a PrettyBigRock release is a set of images on GitHub with a `SHA256SUMS` file beside
them. That tells you the download wasn't damaged on the way, but not that it is what Chris
meant to publish: anyone who could change the images (on GitHub, on the way, or on the machine
that built them) could change the sums too. Once installed, nothing checks the system again,
and there is no way to update it except writing a new stick; and an update that went wrong
would leave a machine that doesn't start.

Note 0033 (section 3) settled what M8 must give: builds anyone can reproduce, signed releases
and updates checked before use, and updates that fall back by themselves. Plan Q8 settled who
holds the keys (Chris, offline) and Secure Boot with our own key; Q10 that M8 installs updates
from a file; Q11 the image writer; Q14 that releases are signed with both Ed25519 and SLH-DSA,
in formats that name their algorithms and let keys be replaced.

## Key decisions

1. **Builds are reproducible, and checked**: the same commit built anywhere gives the same
   bytes. A CI job builds twice, in different folders, as different users, on different dates,
   and fails if any output differs. Before signing, Chris builds the release on Impala and it
   must equal CI's build byte for byte; only then is it signed. So nobody has to trust GitHub's
   machines, or Impala.
2. **What is signed is a release manifest**: a short text file naming the version, a security
   number (decision 6), and every file with its size and SHA-512. Signatures sign the manifest;
   files are checked against it. One format serves releases, updates and the boot-time check.
3. **Every manifest carries two signatures, Ed25519 and SLH-DSA-SHAKE-256s, and both must be
   good** (Q14). Each names its algorithm and key, so either can be replaced later without a
   new format. If someone breaks one algorithm, quantum computer or not, the other still holds.
4. **Two kinds of key, as the update framework TUF (designed for Python's package index) does**:
   - **release keys** (an Ed25519 key and an SLH-DSA key) sign releases. They are kept as one
     file locked with a long passphrase (six or more random words), stored in Chris's password
     manager or cloud drive with a second copy elsewhere: those services only ever hold
     scrambled bytes. The file is unlocked in memory on Impala only while signing, and never
     written anywhere unlocked;
   - **root keys** sign only the list of trusted release keys. They are kept on paper (they are
     128 bytes or less) in two safe places, and used only to replace a lost or stolen release
     key, by an update that carries the new list.

   No hardware is needed. A hardware security key, which never lets its key out, can be added
   later by the same route: a new key list, signed by the root keys (open questions).
5. **The loaders check the system on every start** (verified boot): the slot's manifest, both
   signatures, and every file's SHA-512, before the kernel runs (about 0.1 s on Roxy). A slot
   that fails isn't started; the other slot is tried; if both fail the screen says so and
   nothing unverified runs.
6. **Updates that fall back, in two slots**: the boot partition holds two complete systems, A
   and B. An update is written to the slot not in use, then tried **once**: the loader marks
   the try used *before* starting it, so a crash, hang or power cut starts the old slot next
   time by itself. The new slot becomes the one in use only after a **good start**: the login
   screen drawn and every service running for 60 seconds without a restart. Updates never go
   backwards: one whose security number is lower than the installed one's is refused.
7. **Updates are installed from a file in M8** (Q10): `update FILE` in the shell, for
   administrators only, through a new **update service**, the one program allowed to write the
   boot partition. Downloading them waits for M9's start.
8. **A new version must leave the previous one able to start**: it may not change anything on
   disk that the previous version can't read until its own start has been good. A format
   change that can't be undone also raises the security number, so the system never falls back
   past it.
9. **Secure Boot with our own key** (Q8): the release loaders carry a signature from a
   PrettyBigRock key that the user adds to their firmware once (instructions in the release),
   beside Microsoft's, so Windows still starts. The firmware checks the loader; the loader
   checks everything after it (decision 5). It is tried on Harriet, and in CI with OVMF's
   Secure Boot firmware.
10. **The image writer** (`tools/writer`), one Rust program for Linux and Windows with no
    outside crates (Q11):
    - it lists only removable drives, and refuses the disk the computer started from;
    - it checks the release's signatures and the image's SHA-512 before touching the drive;
    - it writes the partition table last, so a stick pulled out halfway is clearly empty
      rather than half a system;
    - it reads the whole drive back and compares it;
    - it gives each stick its own disk and partition IDs, so two sticks written from one image
      can be told apart, and note 0031's "two disks look like the one PrettyBigRock started
      from" no longer happens with sticks it wrote.

    The command line comes first, then a Windows window, both within M8.
11. **Anyone can still run their own build** (GPLv3, and our own principles): images built
    from the repository trust the **test keys** kept in `keys/test/` (their private halves
    published on purpose) and say "development build" in the report and the About box. Release
    images trust only the release keys, so a development image can't pass as a release.
    Someone who builds their own system can sign it with their own keys and enroll their own
    Secure Boot key.

## The design

### 1. Reproducible builds

What already holds: the pinned toolchain (`rust-toolchain.toml`), `--remap-path-prefix` for
the checkout and Cargo's folder (`repeatable_flags` in `xtask/src/main.rs`), GUIDs made from
the version (`image::version_guid`), and no outside crates. What M8 adds:

- **No time from the clock**: every date written into an output (FAT's file times, the archive,
  the report's build date) comes from the commit's own date (`SOURCE_DATE_EPOCH`, the common
  convention, which `xtask` sets from `git log -1 --format=%ct`).
- **No order from the file system or a hash map**: archives, the ESP and every list in an
  output are sorted by name; a check in `cargo xtask check` forbids `HashMap` and `HashSet` in
  `xtask` (their order changes from run to run), allowing only `BTreeMap` and `BTreeSet`.
- **Nothing from the machine**: no user names, host names, `$HOME` or number of cores in any
  output (Cargo's `codegen-units` is fixed in the release profile so parallelism can't change
  the code).
- **The check**: a CI job (`reproduce`) builds the release images and the writer twice: once in
  `/tmp/a` as the runner, once in `/tmp/b/deeper` as another user, with another `TZ`, `umask`,
  `LANG` and a date a day later, then compares every output. `cargo xtask compare A B` names the
  first differing file and offset, and for an ELF file the section, so a difference is quick to
  find.
- **What stays trusted**: the Rust toolchain itself (downloaded from rust-lang.org, checked by
  `rustup`'s own signatures). Building it from source ("bootstrapping") is beyond M8.

### 2. The release manifest and signature files

`prettybigrock-2.0.0-beta.1.manifest`, plain text, one item per line:

```text
pbr-manifest 1
product PrettyBigRock
version 2.0.0-beta.1
security 1
date 2026-12-20
keys 1
file sha512 3f9a…e1 25165824 PBR/x86_64/kernel.elf
file sha512 …       10223616 PBR/x86_64/startup.arc
…
```

- `security` is the security number (decision 6); `keys` is the version of the trusted key list
  it expects (section 4).
- The signatures are in `….manifest.sig`, one per line, each naming its algorithm and key:

  ```text
  ed25519 9c4e1a7b2d0f3e68 <base64 signature>
  slh-dsa-shake-256s 51d07c9a3be2f416 <base64 signature, about 40 KB>
  ```

  A key's ID is the first 8 bytes of SHA-512 of its public key, in hex. Both lines are checked;
  the manifest is accepted only if at least one good signature of **each** algorithm the
  policy requires (today both) comes from a key in the trusted list. Unknown algorithms are
  skipped, so a later release can add a third.
- The same manifest format describes a release's downloads (the images, the writer, the update
  file) and a slot's contents (section 5): each slot holds the manifest of the update that
  wrote it.
- The parser is strict (one space between fields, known keywords, sizes and hashes exact), is
  fuzzed, and refuses anything over 64 KiB.

### 3. Signing

- **`cargo xtask sign`** (in `xtask`, using `lib/crypto`): takes the manifest and the locked key file,
  asks for the passphrase, and writes the `.sig` file; it also makes the Secure Boot
  signatures (section 7). It never writes a key to disk unlocked, and clears it from memory when done.
- **The key files** are encrypted with a key made from the passphrase by **Argon2id** (RFC 9106;
  added to `lib/crypto`, with RFC 9106's test vectors), which makes guessing slow even for an
  attacker with many machines, and sealed with ChaCha20-Poly1305. Wherever the locked file is kept, guessing the passphrase
  is the only way in, and with six random words (about 77 bits) and Argon2id that is out of
  reach.
- **What remains**: a signing computer taken over at the moment of signing could see the key.
  Reproducible builds (anyone can check a release is what the code makes), keeping Impala
  up to date, and the root keys (which can replace a release key at once) limit that; a
  hardware security key would remove it.
- **`cargo xtask keys new`** makes the keys from `random` (note 0036), on the signing machine,
  prints the root keys as words to copy onto paper, with a check digit per line, and reads them
  back to make sure the copy is right.
- **Signing SLH-DSA-SHAKE-256s is slow** (several seconds a signature) and its signatures are
  about 29 KB: fine for a release made a few times a year, which is why it suits a release key
  and not a TLS handshake.

### 4. The trusted key list

Built into the loaders, the update service and the writer: a small list, itself in the manifest
style, with its own version number:

```text
pbr-keys 1
version 1
release ed25519 9c4e1a7b2d0f3e68 <public key>
release slh-dsa-shake-256s 51d07c9a3be2f416 <public key>
root ed25519 … <public key>
root slh-dsa-shake-256s … <public key>
```

An update can carry a new list (to add a key, or remove a lost one), signed by **both root
keys**; the update service and the loader accept it only if its version is higher, and then
use it. Release images built in CI have `keys/release/keys.txt` built in; everything else has
`keys/test/keys.txt` (decision 11).

### 5. The boot partition: two slots

- The EFI system partition becomes:

  ```text
  EFI/BOOT/BOOTX64.EFI, BOOTAA64.EFI     the loaders (shared, see below)
  PBR/A/manifest, manifest.sig           slot A: a whole system
  PBR/A/x86_64/kernel.elf, startup.arc
  PBR/A/aarch64/…, PBR/A/microcode/…
  PBR/B/…                                slot B, the same
  PBR/cmdline.txt
  ```

  The BIOS boot partition holds the BIOS loader and two payloads, A and B, at fixed offsets.
- **Sizes**: a slot is about 25 MiB today and will grow (the photo, the roots, the time zones),
  so new images get a **256 MiB** EFI system partition (from 96) and a **128 MiB** BIOS boot
  partition (from 64). Sticks written by `2.0.0-alpha.2` and before can't take updates: they are
  written again with the writer, once.
- **The boot state** is one sector, kept twice at the start of the BIOS boot partition (raw
  sectors, so both loaders can read and write it the same way, through the firmware's disk
  calls: UEFI's Block I/O, the BIOS's `int 13h` extended write). It holds: the slot in use, the
  slot to try (or none), whether its try has been used, and a counter and CRC-32 per copy; the
  newer good copy wins, and they are written alternately, so a power cut during a write leaves
  the other.
- **Starting**: the loader reads the state. If a slot is waiting to be tried and its try is
  unused, it marks the try used, writes the state, checks that slot (decision 5) and starts it.
  Otherwise it starts the slot in use. If the slot it chose fails its check, it starts the
  other, and the report says why.
- **A good start**: the root program, which supervises everything (note 0018), tells the update
  service once the login screen is drawn and no service has restarted for 60 seconds; the
  update service writes the state with the new slot in use. The kernel's report and the log
  say which slot started and whether it was a try.
- **The loaders are shared by both slots**: updating a loader can't fall back, so an update
  replaces them only when it must, writing the new loader beside the old and renaming
  (FAT has no atomic rename, so the update service writes `BOOTX64.NEW`, checks it, then
  replaces `BOOTX64.EFI`, and the loader on the stick is never a half-written file). Loader
  updates are rare and said so in the release notes.

### 6. The update service and `update FILE`

- **An update file** (`prettybigrock-2.0.0-beta.2.pbu`) is an archive (`lib/archive`'s format)
  holding a release manifest, its signatures, an optional new key list, and the slot's files.
- **`services/update`** holds the only capability to the boot partition's sectors, given at
  start by the root program (a new start-up role). It serves `pbr.update`:
  `install(file)`, `status()` and `good()` (the last only for the root program). `install`:
  1. reads the update's manifest and signatures, checks them and the security number;
  2. writes every file to the slot not in use, checking each against the manifest as it goes;
  3. reads them all back and checks them again;
  4. writes the boot state: "try this slot once";
  5. answers "installed; restart to start 2.0.0-beta.2".
  Anything that fails leaves the state as it was, so the slot in use is never touched.
- **The shell's `update FILE`** calls it; only administrators (note 0017) are given `pbr.update`
  by the users service. A window for it, and downloading, come with M9.

### 7. Secure Boot

- **The key**: an RSA-2048 key and a self-signed certificate, "PrettyBigRock Secure Boot".
  RSA-2048 with SHA-256 is what every PC firmware's Secure Boot can check (Microsoft's own keys
  are the same), so here our 256-bit and post-quantum rule (Q14) yields to the firmware; the
  loader's own checks (decision 5) are the strong layer. `lib/crypto` gains RSA signing,
  used only by `xtask`.
- **Signing a loader** is an Authenticode signature (Microsoft's format for signed `.EFI` and
  `.exe` files: a PKCS #7 structure over a special hash of the file) added to the PE file, by
  our own code in `xtask`, checked against `sbverify` (from `sbsigntool`) on Impala.
- **Reproducible and signed**: the signed loader is the reproducible loader plus the signature,
  and the release publishes the signature on its own, so anyone can build the loader, attach
  the published signature, and get the released file exactly.
- **Enrolling**: the release includes `PrettyBigRock-SecureBoot.cer` (also on the stick's EFI
  partition). The instructions say how to add it to the firmware's allowed list ("db") from its
  setup screen, keeping Microsoft's keys. A machine with Secure Boot off starts us as now.
- **Tested** in CI by a fifth x86-64 configuration with OVMF's Secure Boot firmware and our
  certificate enrolled, which must start, and the same with the loader's signature broken,
  which must be refused by the firmware. Harriet tries it for real.

### 8. The image writer

- **`tools/writer`**, built for `x86_64-unknown-linux-gnu` and `x86_64-pc-windows-gnu` (the
  latter in CI on GitHub's Windows runner, since cross-linking needs a MinGW linker Impala
  doesn't have). Only `std`; on Windows the calls `std` lacks (listing physical drives, their
  bus type, locking and dismounting their volumes) are declared by hand, as Q11 expects.
- **Command line**: `writer` lists removable drives (number, size, maker and model); `writer
  IMAGE N` shows what will be lost ("SanDisk Ultra 32 GB, with partitions FILES and EFI") and
  asks the user to type `yes`. `IMAGE` may be the release's `.img` or its `.zip` (read with
  `lib/deflate`, note 0040), with the `.manifest` and `.sig` beside it.
- **Which drives**: on Linux, `/sys/block/*` with `removable` set or on the USB bus, not mounted
  (else it says which folder to unmount), and never the disk holding `/`. On Windows, drives
  whose bus type is USB or SD, never the system disk; their volumes are locked and dismounted
  before writing. Both need administrator rights, and say so plainly when they lack them.
- **Writing**: everything except the first and last MiB (the partition tables), then the last
  MiB, then the first, then a flush; then the drive is read back past the system's cache
  (`O_DIRECT`, `FILE_FLAG_NO_BUFFERING`) and its SHA-512 compared. The new disk and partition
  IDs (decision 10) are made with fresh random numbers, written into both partition tables
  with their CRCs, and the read-back is compared against the image with them in.
- **The window** (Windows, second): one dialog with the image, the drive list, a progress bar
  and Write, using Windows' own controls; the same code underneath.
- **Testing**: the writer's logic works on a trait for "a drive", so host tests write to files,
  including ones that fail halfway; CI writes to a loop device on Linux and to a virtual disk
  (a VHD attached with `diskpart`) on Windows, and boots QEMU from the result.

## Testing

- **Reproduce** in CI on every push (section 1), and Chris's own comparison before signing.
- **Signatures**: known-answer tests from the standards (note 0039) and our own: a manifest
  signed by the test keys is accepted; one with either signature missing, broken, by an unknown
  key, or with any byte of any file changed, is refused; an older security number is refused;
  a new key list signed by only one root key is refused. The manifest and key-list parsers are
  fuzzed.
- **Falling back**, as boot tests in QEMU:
  - an update to a slot whose kernel panics: the next start is the old slot, and the report
    says the try failed;
  - an update whose desktop never appears: QEMU is reset after 90 seconds, and the old slot
    starts;
  - power cut (QEMU killed) at each step of `install` and of writing the state: the machine
    always starts one good slot;
  - a good update: after 60 seconds the state says the new slot is in use, and a restart starts
    it without a try;
  - a slot with one changed byte: refused by the loader, the other slot started.
- **Secure Boot**: section 7's CI configuration, and Harriet.
- **The writer**: section 8.

## Alternatives considered

- **Signing only the images' hashes with GPG, as many projects do**: GPG is a large outside
  program, its keys don't name their use, and it has no post-quantum signatures; and it checks
  only the download, not the installed system.
- **One signature algorithm**: Ed25519 is fast and small but a large quantum computer would
  break it; SLH-DSA alone is safe but rests on a newer standard. Both, both checked, is Q14.
- **One slot and a recovery partition** (as older Android did): recovery is a second system to
  keep working, and a bad update still needs a person to fix it; two slots fall back by
  themselves.
- **Updating the system file by file** (as most Linux distributions do): a power cut halfway
  leaves a mixture of versions; a slot is written whole and switched in one sector.
- **Microsoft's Secure Boot signature now**: needs a company, an audit and the `shim` loader;
  it waits until PrettyBigRock is ready for people who won't enroll a key.
- **Rufus or `dd` instead of our writer**: they can't check our signatures or make each stick
  unique, and `dd` writes to whatever disk you name, including the wrong one.

## Open questions

- The window for installing updates, and downloading them (M9).
- Whether to sign the writer's Windows `.exe` with a code-signing certificate, so Windows
  doesn't warn about it (costs money and needs a company or a verified person).
- A hardware security key (YubiKey, Nitrokey) for the Ed25519 release key, so it can never be
  copied; SLH-DSA waits until such keys support it.
- Measured boot with a TPM (each stage recorded in the TPM), beyond M8.
- A transparency log for releases (as Go's checksum database and Sigstore do), so a release
  signed in secret would be noticed.

## Changes

- 30 December 2026: **the Secure Boot key keeps sharing the release keys' secret.** Whether it should have
  one of its own was asked before the real keys are made; Chris left it to Claude, who kept it as built (26
  December, below). One locked file, one passphrase and one paper copy are easier to look after than two,
  and both would be used together, for every release, so whoever got one would most likely get the other.
  The cost is that replacing the release keys replaces this one too, so owners who use Secure Boot
  must then add the new certificate. The keys are still different: neither tells anything about the other.
- 27 December 2026 (M8 stage 9): **the image writer's window on Windows** (section 8;
  `tools/writer/src/window.rs`).
  - **It is the same program.** Started from the desktop, or by dropping an image on its icon, it has a
    console to itself, and shows the window instead; started in a Terminal it is the command line. It
    asks for an administrator's rights only when the window is wanted.
  - **No drive is ever chosen for the user**, the list follows what is plugged in, and the question
    before writing has "No" as its answer to Enter.
  - **A drive is looked up again once it is open**, by the command line too: with one stick swapped for
    another, the same name is another stick.
  - **Writing can be stopped**, which leaves the drive empty, as a fault does.
  - CI drives the window on Windows with a disk made for it, and keeps pictures of it to look at.
- 27 December 2026 (M8 stage 9): **both writers are built on Linux, and are parts of a release**
  (`cargo xtask writer`, `xtask/src/writers.rs`), which changes section 8: it had the one for Windows built
  on GitHub's Windows machine, where the machine that signs couldn't have built it again to compare.
  - **Nothing comes from the machine**: the linker is the toolchain's own `rust-lld`; the Windows pieces
    are Rust's `rust-mingw` package, fetched from rust-lang.org and checked against a hash in the
    source; and the Linux writer is for `x86_64-unknown-linux-musl`, whose C library comes with Rust and
    goes into the program, so it runs on any Linux.
  - Both come out the same from different folders. The `reproduce` job compares them, and another starts
    the Windows one on a Windows machine that has nothing of ours.
  - Like the loaders, they are refused as parts unless they trust the release keys and only those.
  - The whole release was tried with throwaway keys: parts built in two folders, signed, and the images,
    packed and not, accepted by the released writer and refused by a development one.
  - The disk images it writes are tested as a whole too: a boot test starts from a disk that the
    writer's own code wrote, larger than the image and with new IDs.
- 26 December 2026 (M8 stage 9): **the image writer** (section 8; `tools/writer`), on the command line.
  - **The old partition tables are cleared first**, at both ends of the *drive*. The image may be shorter,
    and a GPT's copy left at the drive's end would bring the old partitions back to life on a stick
    pulled out halfway, when it should be clearly empty.
  - **The image is hashed twice**: before anyone is asked about the drive, and again as it is written,
    before the partition table is, since the file could change in between.
  - **A drive that doesn't read back right is emptied again**, so that it can't pass for a good one.
  - The disk the computer runs from isn't listed at all, and what is in use is listed with what to unmount.
    Linux is asked too: the drive is opened so that it refuses if anything uses it (`O_EXCL`).
  - **`IMAGE.zip`** (`lib/deflate/src/zip.rs`) is what the release step packs each image in, and what the
    writer unpacks in memory. The signed list names only the images: how one was packed doesn't matter.
  - **On Windows** the drive's volumes are locked and dismounted only after the `yes`, and Windows is told to
    look at the drive again only once it has been read back, since it writes to filesystems it finds. If
    the disk Windows is on can't be told, nothing is offered.
  - **The CI job `writer`** writes twice to a disk made for it, a loop device or a VHD, on each system.
    Such disks aren't on USB, so the writer itself would never offer them: the test names one.
  - Each build of the writer accepts what the images built with it do: a development build says that it
    accepts images anyone may have made.
- 26 December 2026 (M8 stage 9): **making a release** (decisions 1 and 11, sections 3, 4 and 7; built, and to
  be used once Chris has made the release keys).
  - **Two steps.** `cargo xtask build --for-release` builds the *parts* (kernels, programs, loaders), not
    signed: the reproducible half, which CI builds too and keeps. `cargo xtask release FILE PARTS` builds
    them again on the signing machine and signs nothing unless they are exactly PARTS. The images
    can't be compared themselves, because the signatures are in them.
  - **What trusts what is chosen by one compiler flag**, `pbr_release_build`, which only that build sets.
    Afterwards the parts themselves are searched: each program that decides what may run must have the
    release list in it, and no part may have a test key.
  - **"Development build"** is in the start-up report, About and the shell's `about` (`pbr.sysinfo` says
    which it is).
  - **A release holds** the disk image, the stick image, the update file, `PrettyBigRock-SecureBoot.cer`,
    each loader's signature by itself, and the signed manifest of them all. On the disk the certificate is
    `PBRBOOT.CER`, since our FAT32 writer makes only short names.
  - `keys/release/keys.txt.sig` is there only once a list has replaced another; then every update file brings
    the list.
- 26 December 2026 (M8 stage 9): **the loaders are signed for Secure Boot** (section 7; the signing and
  its test are built, the release's part isn't).
  - **The key comes from the release seed**, as the signing keys do, so the locked file holds it without
    being any longer (`secure_boot_key` in `xtask/src/keys.rs`). So replacing stolen release keys
    replaces it too, and owners who use Secure Boot then have to add the new certificate, and take
    the old one out: only the firmware's own list can make it forget a key.
  - **RSA signing** is in `lib/crypto/src/rsa_key.rs`. It signs without the usual shortcut through the two
    primes, by which one slip of the processor gives the key away, and checks each signature.
  - **The signature has no date**, so that the same loader and key always give the same file, and
    `authenticode::attach` puts a published signature on a loader anyone built.
  - **Everything built here is signed with the public test key**, whose certificate is on no image and
    must never be added to a real computer: anyone could then sign what that computer starts.
  - **The test is three short boots** in the x86-64 UEFI configuration, not a fifth configuration (note
    0043, section 3): nothing after the loader differs. Our loader must start; the same with one
    letter changed, and one on firmware that knows another certificate, must be refused.
  - The loader says "Secure Boot is on." when it is.
- 26 December 2026 (M8 stage 9): **updates that bring new keys** (section 4; built).
  - **The list travels with the system it came with**, as `keys` and `keys.sig` beside the manifest, in
    the update file and then in the slot. One list for the whole disk would have broken falling
    back: a list that drops a stolen key stops the old system, signed with that key, from starting,
    just when the update may need to go back to it.
  - **A checker tries its own built-in list first**, and only if that doesn't accept the manifest looks
    at a list that came with it: signed by the root keys it knows, and newer than its own
    (`KeyList::check_system`, for both loaders and the update service).
  - **When a stolen key stops counting**: when the program that checks has the new list built in. For
    the update service that is as soon as the update runs; for the loaders, once they are replaced
    after its good start. From then on the old system can't be started either. Leaving the list
    out gains an attacker nothing: they get the checker's own list.
  - Every release after a replacement is to bring the list, for machines that missed the one before. All
    lists are signed by the root keys of the first; replacing the *root* keys isn't designed.
  - `cargo xtask keys replace LIST FILE NEWLIST` makes new release keys and the new list, with the root
    words typed from their paper. The boot test's update is signed with a second pair of test
    keys, which nothing trusts until its list is read.
  - A manifest may no longer list files called `manifest`, `manifest.sig`, `keys` or `keys.sig`.
- 26 December 2026 (M8 stage 9): **replacing the loaders** (section 5; built). Both slots
  share the loaders, so this is the one part of an update with nothing to fall back on.
  - **An update carries its loaders** in its signed manifest: `loader/BOOTX64.EFI`,
    `loader/BOOTAA64.EFI` and `loader/bios.bin`. They are written to the slot like every other file.
  - **They are put in place only after the good start** of the system that brought them, by the update
    service, and only if they differ from what is there. So the old loader starts the new system for
    its try, an update that fails never touches a loader, and a loader must be able to start the
    systems on either side of it. Each start checks again, so a replacement the power cut short is
    done at the next good start.
  - **UEFI**: `BOOTX64.NEW` and a rename (section 5) would leave, after a power cut at the wrong moment,
    two names for the same clusters, and tidying up would destroy the loader in use. Instead the file is
    replaced as a draft (note 0035): the new contents in clusters of their own, then one sector
    written. There is always one whole loader under the one name.
  - **BIOS**: the first stage, in the disk's first sector, says where the second is and how long, in six
    bytes. The second stage gets two places in the BIOS boot partition; the new one goes to the place not
    in use, is read back and compared, and then the six bytes are changed, in one sector write. The
    first stage itself is never replaced. `pbr.storage.boot` gives the update service those two places
    and an operation for the six bytes, which can only name one of them; it never gets the first
    sector, which holds the partition table too.
  - **What this doesn't guard against**: a loader that is whole, signed and wrong. That machine doesn't
    start until its stick is written again. So loaders change as seldom as possible, are tested in every
    configuration first, and the release notes say when one does.
  - **What building it found**: the BIOS loader knew its partition as the one that *starts* where its
    second stage does, which is true only of the first place. From the second, the system didn't
    know which disk it had started from, and could not have been updated again. It now looks for the
    partition that *contains* the second stage. The boot test's update carries loaders that differ
    from the ones running, and its last start is from them.
- 26 December 2026 (M8 stage 9): **the update service** (section 6), and what a good start is.
  - **`services/update`** finds the disk through `pbr.storage.boot`, looked up afresh for each call, so it
    holds nothing between them. It answers two badges: the users service's (`install`, `status`) and
    the root program's (`good`).
  - **There is no login screen yet** (the first administrator's session opens at start), so "the login
    screen is drawn" becomes: **the user at the screen can work**. The desktop says so once its first
    picture is on the screen, or the shell once it has shown its first prompt (`pbr.users`, `ready`); the
    users service passes it on (`pbr.supervisor`, `ready`), and the root program counts 60 seconds from
    there. A service that restarts, or a session that starts again, begins the count again.
  - **A service that was given up on means the start is never good.** In particular, when the display
    server fails the root program starts the text console in its place, and the shell there works; an
    update that broke the desktop must still go back.
  - **Which slot runs** reaches the root program in the machine description (note 0011, version 1.2: the
    boot information's `system` word in the flags' upper half), and the update service in its arguments.
  - **Administrators get `pbr.update` from `pbr.users`** (`update`), only through a session's own
    capability, which the sandbox manager gives to trusted apps: the shell has it, the desktop hasn't.
  - The keys trusted are in one place, `pbr_release::TRUSTED`, for both loaders and this service.
- 26 December 2026 (M8 stage 9): **`lib/update` installs an update** (section 6), for the service to
  come. It works through two traits, for the update file and for the boot disk, so the host tests cut
  the power at every write in turn; the machine always starts, and starts the update only if it is
  whole.
  - The update file is read piece by piece, never held whole, so its archive's CRC isn't checked; the
    signatures cover what matters. The file could change while it is read, so what is **read back**
    from the slot decides.
  - Before the slot is touched, the boot state says that nothing waits to be tried.
  - An update is refused while the system running is on its one try, or was fallen back on because the
    slot in use is damaged: it has to come to a good start first.
  - If both copies of the boot state are damaged, the slot running is taken to be the one in use.
- 26 December 2026 (M8 stage 9): **how the update service reaches the disk** (section 6; accepted by
  Chris on 26 December; the storage side is built, the service isn't yet), now that the systems are files on the EFI system partition.
  - **What is wrong today**: the storage service gives the users service every volume with every right,
    so an administrator's session, and an app given its whole file tree, can write to the EFI system
    partition: the slots, and the loaders, which nothing checks on a machine without Secure Boot.
  - **The boot disk's EFI system partition becomes read-only for everyone but the update service.**
    `pbr.storage`'s `open` gives a root folder reduced to reading for that volume, and `list` says
    its access is `System`. The storage service may never wait for a filesystem server, so it can't
    ask for a reduced folder: every server hands over both when it is ready (`pbr.fs.host` version
    2). Other FAT volumes,
    the stick's log partition among them, stay as they are.
  - **`pbr.storage.boot`**, a new interface under a badge of its own, which the root program's table
    gives to the update service alone. It answers with the partition's root folder with every right,
    and a `pbr.block` for the last 8 KiB of the BIOS boot partition and nothing else.
  - **The FAT server stays the only program that writes that FAT.** The update service writes files
    through it (`pbr.file`), since two programs writing one FAT would ruin it. So "the only
    capability to the boot partition's sectors" becomes "the only capability that can write there".
  - **`cmdline.txt`** can then no longer be changed from a session, only from another computer.
    `pbr.update` gets an operation for it, for administrators, only once someone needs it (Chris).
- 26 December 2026 (M8 stage 9): **both loaders use the boot state** (section 5), through one piece of
  code (`boot/common/src/choose.rs`) with the decisions from `lib/slots`.
  - Its two copies are in the *last* 8 KiB of the BIOS boot partition, each at the start of its own
    4 KiB, not in the first two sectors: a stick may rewrite 4 KiB at a time, and a power cut must not
    take both. New images say "slot A, nothing to try".
  - The try is written down, read back, and only then made. If it can't be written, the update isn't
    started: one that hangs would otherwise be started for ever.
  - A disk without a readable state starts slot A, then B.
  - The kernel is told the slot, whether this is a try, and whether the last update failed (boot
    information 1.2, note 0003), and prints it.
  - Still to come: the update service, which writes the state after an update and after a good start.
    Until then an update that was tried goes back at the next start, however well it ran.
- 26 December 2026 (M8 stage 9): **verified boot in the BIOS loader too, from the same files**, which
  changes sections 5's layout: the BIOS boot partition no longer holds payloads of its own. The BIOS
  loader's Rust part goes back to 16-bit mode to have the BIOS read sectors (`bios_call`), finds the EFI
  system partition, and reads slot A or B from its FAT32 as UEFI does (`boot/common/src/fat32.rs`
  reads, and only reads). So a system is on the disk once, an update writes one place, and both
  loaders share the check (`boot/common/src/slot.rs`). The BIOS boot partition shrinks to 4 MiB (the
  loader, and the boot state to come); the EFI system partition is 384 MiB, room for two debug
  systems with the test programs.
  - Messages reach the screen under BIOS as well: the graphics mode is set only once a system is
    about to start.

- 26 December 2026 (M8 stage 9): **verified boot in the UEFI loader** (section 5). Images hold their
  system in `PBR/A`, with `manifest` and `manifest.sig`; `cmdline.txt` stays outside the slots and
  unsigned, being the owner's to change. The loader checks both signatures, then each file it loads
  (the kernel, the start-up archive, this processor's microcode), in memory, from where it is then
  used. If slot A isn't right it says why and tries B, and with neither it starts nothing. What is
  built from the repository is signed with the test keys; signatures are kept in `build/signatures`,
  since SLH-DSA takes seconds. `xtask/src/verified.rs` changes a program, the kernel, the manifest and
  a signature on the disk, and takes slot A away, and checks what the loader does.
  - Still to come: the boot state (which slot, and trying an update once), the same in the BIOS
    loader, and partitions with room for two systems. Until then a debug image's second slot has no
    room, and the BIOS loader checks nothing.

- 25 December 2026 (M8 stage 9, being built): what the first pieces settled.
  - **Builds are reproducible** (section 1): two release builds in different folders, with different
    toolchain and Cargo folders, time zone, language and umask, came out the same in every file once
    the data disk took its times from the commit and its ID from the version. CI's `reproduce` job
    builds twice, the second time as another user, a day later.
  - **`lib/release`** holds the manifest, signature files and key lists (sections 2 and 4). Each text
    has exactly one spelling, and signatures are checked before a manifest or key list is read. Paths
    that differ only in capitals are one file, as they are on FAT.
  - **A pair of keys is kept as a seed** of 32 random bytes, from which both are made (SHAKE256). So
    the root keys are 24 words on paper, written as BIP 39 writes 256 bits (its word list is in
    `data/words`), in four lines of six, each with a seventh word that checks it, instead of 128
    bytes.
  - **The locked file** is a text of three lines: `pbr-locked-keys 1`; Argon2id's memory (1 GiB),
    passes (3), lanes (4) and salt; and ChaCha20-Poly1305's nonce and the sealed seed, which covers
    the lines above. The passphrase is chosen by the tool: seven words of the same list (77 bits).
  - **`lib/slots`** holds the boot state (section 5) and decides which slot starts, tested with the
    power cut at every write, twice over. Two things the note didn't say: an update is refused while
    a system runs on its one try, since the slot not in use is then the one running; and when
    the slot in use is damaged, the other becomes the one in use after its good start.
  - **The commands** are `cargo xtask keys new FILE LIST`, `keys check`, `keys check-root` and `cargo
    xtask sign MANIFEST FILE LIST`. They refuse to run unless a person is at a terminal, so that no
    secret passes through a pipe or a log (or a Claude session).

- 8 December 2026: accepted by Chris from its key decisions.
- 8 December 2026: release keys kept as a passphrase-locked file in Chris's password manager
  or cloud drive instead of on a USB stick, at his request; a hardware security key left as an
  open question.
- 8 December 2026: first draft.
