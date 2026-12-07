# 0033: Built to last: robustness at scale, and updates without restarting

Status: Accepted · 4 December 2026, accepted 4 December 2026 · Built 7 December 2026 (rules 11 to 16 of note 0002; the rest is placed in ROADMAP.md's milestones) · Related: DESIGN.md sections 2, 6 and 7; notes 0002 (rules
11 to 13), 0007 (the system page), 0012 and 0018 (supervision), 0032 (the log); ROADMAP.md

## The problem

Chris's standard, 4 December 2026: build PrettyBigRock as if billions of people, and possibly
billions of servers, will run it, and make it bulletproof from the start. Much of the foundation
already aims there: capabilities everywhere, drivers and services as supervised programs,
hostile-input tests for every parser, stress runs, notes before code. This note says what else
that standard needs, which parts become rules now, and where the rest goes on the roadmap, so
that nothing built in the meantime makes them harder.

It also answers Chris's question about updates: PrettyBigRock should be updatable without
restarting, as far as possible, including the kernel.

## The design

### 1. Rules from now on (added to note 0002)

- **Rule 14: every queue, table, list and buffer has a bound**, written next to it as a
  constant, and a defined behaviour at the bound (refuse with an error, drop the oldest and
  count, or wait), tested. Most of the system already does this; reviews now check it.
- **Rule 15: the kernel's state can be listed and is versioned.** Every kernel object can be
  reached by walking from the process list and the capability tree, and every structure the
  kernel keeps has a layout version. That is what a live kernel update (section 4) walks.
  Nothing in the kernel hides state where a walk can't find it.
- **Rule 16: programs never hold kernel addresses.** They reach the kernel through the system
  page (note 0007) and hold capabilities, never pointers. (True since M3; now a rule, because
  live updates depend on it.)

### 2. Finding what nobody thought of

- **Fuzzing**: a program that feeds millions of random and mutated inputs to every parser that
  reads what a stranger could supply, watching for crashes, hangs and broken invariants. First
  the parsers that exist (partition tables, RockFS, FAT32, the archive, manifests, USB
  descriptors, HID reports, AML, BMP and PNG, the log's records, the shell's commands), on the
  host with `cargo fuzz`, run in CI for minutes on every change and for hours each night. Every
  crash it finds becomes an ordinary test. Then every new parser comes with its fuzz target, as
  it now comes with its hostile tests. **M8, stage 1**, before the network brings packets from
  strangers.
- **Soak tests**: the system left running for days with a steady load (apps opened and closed,
  files written, disks plugged and pulled, services crashed on purpose), checking that memory,
  handles and log records stay level. Leaks and slow drifts show only over time. **M8**, on
  Impala, and for servers again in **M14**.

### 3. Updates people can trust

- **Reproducible builds**: anyone can build a release from its tag and get the same bytes, so
  nobody has to trust a download, or the machine that built it. Fixed toolchain (already),
  fixed dates and paths in the output (partly already), and a CI job that builds twice and
  compares. **M8**.
- **Signed releases and updates**: every release, and every update, is signed; the system
  checks the signature before using any of it, and an update that fails its checks is never
  started. Designed in **M8** with the cryptography it needs, before the first update is ever
  downloaded.
- **Updates that can be undone**: the system volume keeps the previous version until the new
  one has started cleanly, and the boot partition can start either; a start that fails falls
  back by itself. **M8** with signing.

### 4. Updating without restarting

Because PrettyBigRock is a microkernel, nearly everything is an ordinary program, and the parts
that matter already survive being restarted (notes 0012 and 0018). Updates build on that.

**Programs, drivers and services (M9).** A **live update** of a service is a restart that
carries its state across:
1. the new version is started beside the old one, given the same capabilities;
2. the old one stops taking new requests at a safe point, and hands its state over in a
   versioned form (the same versioning rule as on-disk formats: a newer program reads an older
   form; a change that would mislead an older one takes a new version);
3. the endpoint its clients hold is passed to the new version, so every client's capability
   keeps working, and requests waiting meanwhile are simply answered by the new one;
4. if the new version fails to start or to take the state, the old one carries on.
A service that keeps no state that matters (most drivers) just restarts, as now. Each service's
state hand-over is designed with it; storage and users, which hold the most, come first. Apps
need nothing: the next launch is the new version, and a running app can be told an update is
waiting.

**The kernel (M11 or later).** Chris's idea, refined. Having two kernels in memory is cheap;
the work is handing over the kernel's **state**: every process's page tables and capability
table, every thread's registers and queue, endpoints with messages in flight, notifications,
timers, interrupt routing, budgets. The update:
1. **loads the new kernel beside the running one**, and checks its signature. The running kernel
   is the fallback, so no permanent spare is needed;
2. **stops every core at a safe point**: each finishes, or backs out of, whatever it was doing
   in the kernel, so nothing is half done (milliseconds; shutdown and TLB shootdowns already do
   most of this);
3. **lets the new kernel build its own state from the old**, through a migration step built
   into it that knows the previous version's layouts (rule 15). The old kernel's state is only
   read, never changed;
4. **lets the new kernel check itself**: every object accounted for, every page table sound,
   every core's state taken. If anything is wrong, it jumps back to the old kernel, whose state
   is untouched, and everything carries on as if nothing had happened: a failed update costs a
   pause;
5. **commits**: programs carry on under the new kernel, which rewrites the system page
   (rule 16), and the old kernel's memory is freed. A program notices at most a pause.
A fault that appears later can't be rolled back without a restart, so kernel updates are still
tested as now. Kernel updates should be rare anyway: it is small, and most of the system is
outside it.

**One core at a time** (Chris, accepting this note): instead of stopping every core at once,
cores are handed to the new kernel one by one, so the system never pauses as a whole: one core
pauses at a time, briefly. That is the aim for M11. The problem it brings, to be solved then:
while the hand-over lasts, the old and new kernels run side by side on the same shared state
(processes, endpoints, run queues), so the two versions must agree on every structure they
share, or the shared state must be moved to the new kernel's form once, before the first core
crosses, with the old kernel taught to work on it for that short time. Stopping all cores
together (steps 2 to 5 as written) is the fallback if that can't be made sound.

Prior art: MINIX 3 updates everything outside its microkernel while running; Linux patches
single functions live and is gaining a hand-over of memory across a kernel switch ("KHO") so
that cloud hosts can update under running virtual machines. A whole-kernel update with a free
rollback, on a capability microkernel, would be new, and suits PrettyBigRock.

### 5. Proving the core correct (beyond M15)

The few thousand lines everything depends on (the capability tree, the scheduler's queues, the
page tables' rules) can be **proved** correct by machine, not just tested: seL4, a microkernel
of similar shape, is proved correct in full. For PrettyBigRock the first step is smaller: model
the capability tree (`lib/captree`, already ordinary logic outside the kernel) in a proof tool
and prove its rules (revoking takes everything derived; rights never grow). Placed in **Beyond**,
with the rest of the kernel after it, a part at a time.

### 6. Where each goes

| What | When |
|------|------|
| Rules 14 to 16 | Now (M7 stage 7), with a review of the bounds |
| Fuzzing | M8, stage 1; then with every new parser |
| Soak tests | M8 (desktop), M14 (servers) |
| Reproducible builds | M8 |
| Signed releases and updates, updates that can be undone | M8 |
| Live updates of services and drivers | M9 |
| Live kernel updates | M11 or later |
| Proofs of the capability tree, then more | Beyond |

## Alternatives considered

- **A permanent spare kernel** (Chris's first idea): the running kernel is already the fallback
  until a new one commits, so a spare adds nothing but memory and a third copy to keep in step.
- **Patching kernel functions live** (Linux's livepatch, Windows' hotpatch): small fixes only,
  never a change to how the kernel keeps its state, and it leaves a kernel no build ever made.
  The whole-kernel hand-over covers what patching covers and more.
- **Saving every program's state and restarting the kernel under them** (checkpoint and
  restore): much harder for programs talking to devices, and the same state-translation work.

## Open questions

- For M11: how the old and new kernels share state while cores are handed over one at a time
  (section 4).

## Changes

- 4 December 2026: first draft, for discussion with Chris; accepted by Chris the same day, who
  chose handing over cores one at a time, so that no update pauses the whole system (section 4).
