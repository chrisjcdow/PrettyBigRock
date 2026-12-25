# 0036: Kernel interface 1.6: random numbers

Status: Accepted · 7 December 2026, accepted 7 December 2026 (from its key decisions); built in M8 stage 3 · Related: DESIGN.md section 16 (Q5), notes 0003 (the boot
information's `random_seed`), 0004 (where the loaders find it), 0007 (system calls, section 7's
versions), 0010 (device access), 0027 (kernel 1.4), 0033 (built to last); `docs/m8-plan.md`;
milestone M8

## The problem

M8 brings strangers' packets and cryptography, and both lean on random numbers that nobody can
guess:

- **TLS** makes a fresh secret key for every connection; if an attacker can guess the random
  numbers it came from, they can read the connection, whatever else TLS gets right.
- **TCP** starts each connection's byte count at a random number (RFC 9293, section 3.4.1), and
  **DNS** gives each question a random ID and port (RFC 5452), so that someone who can't see the
  traffic can't forge answers to it.
- **Signing** (note 0042) makes keys; the image writer and the updater check signatures.
- **Hash tables** that hold what strangers send (the network service's connections, DNS's cache)
  need a secret starting value, or a stranger can choose inputs that all land in one bucket and
  slow the service to a crawl.

Today the kernel has a small generator (`kernel/src/rng.rs`) used only to place things in
programs' address spaces. It is honest about being weak: SplitMix64 over a 64-bit state, which
anyone who sees a few outputs can predict. Programs have no way to get random numbers at all.

A weak generator is the classic way good cryptography fails (Debian's OpenSSL in 2008, devices
that made their keys at first start before they had any randomness, the PlayStation 3's signing
key). So this is decided once, in the kernel, before anything is built on it.

## Key decisions

1. **One system call, `random` (call 3), gives any program random bytes.** No capability is
   needed, as none is to read the clock: it reveals nothing about anything else and costs only
   the caller's time. It **never waits and never fails** once a program is running.
2. **The generator is ready before the first program starts.** The kernel gathers enough
   randomness while starting (decision 4), so there is no "not yet seeded" state for any
   program to see, and no call that sometimes blocks, which is how Linux's `/dev/random`
   confused people for twenty years.
3. **The generator is ChaCha20 with fast key erasure**, one per core, reseeded from a central
   pool hashed with SHA-256: the design Linux (since 5.17) and the BSDs settled on. Each output
   immediately replaces the key it came from, so someone who reads the kernel's memory later
   still can't work out earlier outputs.
4. **Randomness comes from everything available, mixed, never trusted alone**: the loader's
   seed (the UEFI RNG or `RDRAND`); `RDSEED` and `RDRAND` on x86-64 and `RNDR` on ARM64 where the
   processor has them; the timing of interrupts; and a jitter measurement at start (timing a
   busy loop many times, whose tiny variations no one can predict). Mixing through a hash means
   a bad source can't make the result worse, so even a processor's generator that lies (AMD's
   `RDRAND` that answered all ones after a resume, in 2019) can't hurt.
5. **Drivers for hardware generators add to the pool** (virtio-rng in QEMU now; the Pi 5's and a
   TPM's later) through call 4, `random_add`, with a new right, **`ENTROPY`**, on the machine
   object. Their bytes are mixed in, never counted on (decision 4), so a hostile driver can't
   weaken the generator.
6. **The kernel uses the same generator** for placing things in address spaces, and
   `kernel/src/rng.rs`'s SplitMix64 goes.
7. **`granite::random`** fills a buffer through call 3; there's no second generator in each
   program, so there is nothing to go wrong when a program is copied (M9's `fork` emulation) or
   a virtual machine is cloned. A program needing many megabytes a second can run its own
   ChaCha20 from a key it asks for; nothing in M8 does.
8. **ChaCha20 and SHA-256 are the first pieces of `lib/crypto`** (note 0039), written for this
   note first, `no_std`, used by both the kernel and programs, tested against RFC 8439's and
   NIST's test vectors.

## The design

### 1. The pool and the generators

- **The pool** is a SHA-256 state (note 0039 specifies SHA-256; this note only uses it). Every
  input is fed into it as a small record: a byte saying the source (section 3), the length,
  the bytes. The pool is never read directly.
- **The base key** (32 bytes) is made from the pool at each reseed. `SHA-256(pool so far ||
  "PBR reseed" || reseed count)` is a secret from which two separate hashes are made, with
  different labels: the base key, and the first input of the restarted pool, so what was mixed in
  before is carried forward, but the pool never holds the base key.
- **Each core** has its own ChaCha20 generator (key, and the base key's generation it was made
  from), so cores never wait for each other. A core's generator takes a fresh key from the base
  key when the base key's generation has changed, by fast key erasure: each draw replaces the
  base key, so no two draws are ever alike.
- **Fast key erasure** (Bernstein, 2017): to produce bytes, a core runs ChaCha20 under its key
  to make up to 4 KiB; the first 32 bytes become its new key, overwriting the old one, and the
  rest are the answer. Longer requests are served in pieces of that size, each under a fresh
  key.
- **Reseeding**: the base key is remade from the pool once at the end of start-up (section 2),
  then whenever 60 seconds have passed and the pool has had new input, and at once when a
  driver adds bytes (decision 5) after a quiet spell, so a virtual machine resumed from a
  snapshot gets fresh randomness as soon as virtio-rng speaks. (A virtual machine's
  "generation ID", ACPI's way of saying "you were cloned", would reseed at once too: an open
  question.)
- Interrupts never take a lock: the kernel adds each interrupt's cycle counter and number to a
  small per-core buffer, which is fed into the pool on that core's next timer tick. Nothing
  that handles an interrupt waits on the pool.

### 2. Ready before the first program

Before the kernel starts the root program it:

1. feeds the pool the loader's `random_seed` (32 bytes; all zero means the loader had none);
2. feeds it 64 bytes of `RDSEED` (x86-64) or `RNDRRS` (ARM64) where the processor has it,
   otherwise of `RDRAND` or `RNDR`, each with the processor's own retry rules (`RDRAND` is
   retried ten times, as Intel says) and a check that the same value doesn't keep repeating,
   in which case the source is reported and ignored;
3. runs the **jitter measurement**: times a short loop of memory accesses 4096 times with the
   cycle counter and feeds every timing in (about a millisecond on Roxy); the differences
   between runs come from caches, the memory bus and interrupts, which nobody can predict from
   outside;
4. feeds in the time, the machine description and each core's start time (not secret, but
   different on every start and every machine);
5. makes the first base key.

The kernel's report gains one line naming the sources used, for example
`Random: firmware seed, RDSEED, jitter`, which the boot tests check has `jitter` and at least
one other source on every configuration. On a machine with no firmware seed and no processor
generator (the Pi 5 at first), jitter alone is used; the report says so, and the machine is
still safe in practice, as Linux has relied on since 2019. It is never a reason not to start.

### 3. The calls (kernel interface 1.6)

| Call | Name | Arguments | Answers | Rights |
|-----:|------|-----------|---------|--------|
| 3 | `random` | buffer, length | | none |
| 4 | `random_add` | machine h, buffer, length | | `ENTROPY` on the machine |

- **`random`** writes `length` random bytes (at most 64 KiB; larger is `TOO_BIG`, and granite
  loops) to the program's buffer. Its only errors are those of a bad buffer (`BAD_ADDRESS`).
- **`random_add`** feeds up to 4 KiB into the pool, recorded with source "driver" and the
  caller's process number; it may cause a reseed (section 1). The kernel takes at most 64 KiB a
  second from all drivers together and quietly drops the rest, so a driver can't keep the
  kernel busy hashing.
- **`ENTROPY`** is bit 9 on the machine object (bit 8 is `POWER`). The root program gives the
  device manager a copy holding only `ENTROPY`, at a new start-up role, **15** (`ENTROPY`), and
  the device manager gives a copy to drivers whose manifest says `entropy` (only
  `drivers/virtio-rng` in M8). The users service and apps never hold it.
- The version becomes **1.6**: two calls, one right, one start-up role. Programs built for 1.5
  are unchanged.

### 4. In granite

```rust
/// Fills `buf` with random bytes from the kernel: unpredictable, suitable for keys.
pub fn fill(buf: &mut [u8]);
/// A random `u64`, for things like a hash table's secret starting value.
pub fn u64() -> u64;
```

`fill` can't fail (a program's own buffer is always a good address). The hash maps programs use
take their secret value from `random::u64` once each.

### 5. virtio-rng

`drivers/virtio-rng` (Sonnet, following `drivers/virtio-input`'s pattern): one virtqueue of
buffers the device fills; the driver asks for 64 bytes at start and every 60 seconds and passes
them to `random_add`. The boot configurations gain `-device virtio-rng-pci` on x86-64 UEFI and
ARM64 EL1, so a machine with it and one without are both tested.

## Testing

- **Host tests of the generator** (the pool, reseeding, fast key erasure, per-core keys): known
  answers from fixed inputs (so a change to the design shows up as a changed answer); a key
  never reused; outputs after a reseed differ; two generators fed different inputs never agree.
- **`lib/crypto`'s ChaCha20 and SHA-256** against RFC 8439's and NIST's test vectors, and
  cross-checked on the host against Python's `hashlib` and a Python ChaCha20 written from the
  RFC (in `tools/`, as `rockfs.py` is RockFS's second implementation).
- **The program self-test**: `random` from four threads on four cores at once, a million bytes,
  checked for no repeated 16-byte block and a byte distribution within bounds (a check that
  nothing is badly broken, not a proof of randomness); `random_add` without `ENTROPY` is
  refused; over 64 KiB is `TOO_BIG`.
- **The boot tests** check the report's `Random:` line (section 2), and two self-test boots of
  the same configuration print different 8-byte samples.
- **A sabotaged source**: a test build whose `RDRAND` always answers the same value shows the
  repeat check reporting and ignoring it, and the generator still working.

## Alternatives considered

- **A capability for randomness**: protects nothing (randomness tells a program nothing about
  anything else) and every program would need it; it would only become a thing to forget.
- **A random-number service** instead of the kernel: the kernel needs the same generator for
  address spaces, and would have to trust a program for it; a service also can't see interrupt
  timings.
- **A generator in every program** (OpenBSD's `arc4random`): fast, but each copy must notice when
  its process is copied or its machine cloned, which is a famous source of repeated keys. The
  system call is cheap enough for M8's needs (decision 7).
- **Blocking until "enough entropy"** (Linux's old `/dev/random`): the counting was guesswork and
  the blocking broke programs; decision 2 does the waiting once, in the kernel, at start.
- **Fortuna** (Ferguson and Schneier's design with 32 pools): built to recover from a
  compromised state against an attacker who can feed it inputs; with the pool hashed and
  reseeded every minute from sources a program can't touch, the extra pools add complexity for
  little.
- **Trusting `RDRAND` alone** (as some systems once did): one bad microcode or a deliberately
  weakened chip would be enough (decision 4).

## Open questions

- Reseeding at once when a virtual machine is cloned or resumed, from ACPI's VM generation ID
  (QEMU's `vmgenid` device).
- The Pi 5's hardware generator (M10) and the TPM's (Beyond), as `random_add` drivers.
- Whether the kernel should stamp its own stack canaries and other hardening with this
  generator (DESIGN.md's security work, later).

## Changes

- 25 December 2026 (M8 stage 8b): **three faults the review found, fixed.** Tests in
  `xtask/tests/kernel_rng.rs` run the kernel's own file on the host, switching threads at every
  point where it lets a lock go.
  - **Two threads could be given the same bytes.** A core's key was a fixed function of the base
    key, the core and the generation, worked out with no lock held: a thread interrupted between
    working it out and installing it put it back after another had used it. Now every draw from
    the base key replaces it, and the check, the rekeying and the output are under one lock.
  - **The base key stayed in memory** (as itself and as the pool's first input) until the next
    reseed, so what the cores had given out since could be worked out from it, against decision
    3. It is now replaced at each draw, and the pool restarts from a separate hash.
  - **What the pool and the keys were could be read from kernel stacks** (round 2): a hash moved
    to be finished leaves its old bytes behind, and the compiler saves copies of what it is working
    on. The work is now done in place, and the stack it used is cleared afterwards
    (`pbr_crypto::wipe::clearing_stack`).
  - **A driver's first bytes didn't cause a reseed** if they came in the first minute: "never"
    was written as "at time 0".
- 8 December 2026 (M8 stage 3, built). What building settled:
  - **Which drivers get `ENTROPY`** is decided by their class, not a separate key: a driver of
    the new `class random` (and only one) is given it, at driver role 1080. One fact instead of
    two that must agree. `pbr.devices`' `DeviceClass` gains `Random @10` (note 0037 keeps
    `Network @9`).
  - **The generator's step**, ChaCha20 with fast key erasure, lives in `lib/crypto`
    (`chacha20::fast_key_erasure`), where host tests check it; the pool, reseeding and the
    per-core keys stay in `kernel/src/rng.rs`.
  - **Interrupt timings** are gathered by `irq::fired` into a per-core word with atomic
    operations only, and fed to the pool when a program next asks for random bytes, so an
    interrupt handler never takes a lock here.
  - **The report's line** is `Random:` with the sources, e.g. `Random:        firmware seed,
    RDSEED, jitter`. virtio-rng is on x86-64 UEFI and ARM64 EL1 only; the Roxy-like machine (no
    RDRAND, like Roxy) starts on jitter alone, and EL2 on RNDRRS and jitter.
  - The program self-test is `services/root/src/kernel16.rs`.
- 7 December 2026: accepted by Chris from its key decisions. Its 256-bit keys already meet
  `docs/m8-plan.md`'s Q14 (cryptography that lasts).
- 7 December 2026: first draft.
