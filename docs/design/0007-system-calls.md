# 0007: System calls

Status: Accepted · 31 October 2026 · Related: DESIGN.md section 6.5; notes 0005, 0006, 0008,
0009; milestone M3

## The problem

Programs ask the kernel for things through system calls. DESIGN.md section 6.5 asks for a
small set, taking handles only, versioned, with numbers never reused, and called through our
library so the mechanism underneath can change. This note is the specification: the calling
mechanism, the system page, every call in interface version 1.0, the error codes, and what
the kernel does when a program misbehaves. It also settles the AArch64 stack question left
open by note 0005. The decisions were agreed with Chris on 31 October 2026 (decision 7 of M3).

## The design

### 1. The system page

Programs never execute the processor's system call instruction themselves. The kernel maps
two read-only pages into every process:
- the **system code page** (readable and executable), holding the entry code;
- the **system data page** (readable only), holding what the clock needs.

Both are at a random address in each process. The address of the code page is passed to
every thread when it starts (section 3). The code page starts with this header:

| Offset | Size | Field |
|--------|------|-------|
| 0 | 8 | Magic: `"PBRSYSPG"` |
| 8 | 2 | Interface version, major (1) |
| 10 | 2 | Interface version, minor (0) |
| 12 | 4 | Reserved, 0 |
| 16 | 8 | Offset of `call`, from the start of the page |
| 24 | 8 | Offset of `clock_now` |
| 32 | 32 | Reserved, 0 |

- **`call`** enters the kernel, with the register convention in section 2. The library
  reaches it with an ordinary `call` (x86-64) or `blr` (AArch64) instruction instead of the
  system call instruction. Because every program goes through this code, the way the kernel
  is entered can change without rebuilding any program.
- **`clock_now`** is an ordinary C-convention function returning the monotonic clock in
  nanoseconds (`u64`). Where the processor's counter can be read safely by programs (an
  invariant TSC on x86-64; `CNTVCT_EL0` on AArch64), it reads the counter and converts it
  with the scale in the data page, without entering the kernel. Otherwise it makes the
  `clock_now` system call.

The data page, as built in M3:

| Offset | Size | Field |
|--------|------|-------|
| 0 | 8 | 1 if programs may read the counter themselves, 0 if `clock_now` must ask the kernel |
| 8 | 8 | The counter's value when the clock started |
| 16 | 8 | Nanoseconds per count, times 2³² |
| 24 | 8 | The wall-clock time when the clock started (1.2; note 0013, section 4) |
| 32 | 48 | The wall clock in full, under a sequence number (1.7; note 0038, section 8) |
| 80 | 8 | Which optional instructions programs may use (1.8), a bit each |

**The instructions programs may use** (1.8). Some instructions, such as AES's, are optional, and
a program that runs one the processor lacks is stopped. An x86-64 program asks with `CPUID`. On
AArch64 the registers that say are the kernel's to read, so the kernel says it here:

| Bit | On AArch64 |
|-----|------------|
| 0 | AES's instructions (`AESE`, `AESD`, `AESMC`, `AESIMC`) |
| 1 | `PMULL` on 64-bit numbers |

A bit is set only if **every core** has the instructions, since a thread may move between cores
at any moment, and never changes after the first program starts: a core that starts too late to
be counted, and lacks something programs were told of, is left idle. The other bits are 0 until a
minor version gives them a meaning, and on x86-64 the whole word is 0.

The time is `((counter − start) × scale) >> 32`, with a 128-bit product. The kernel's own
clock uses exactly the same sum, so the two always agree. (QEMU's x86-64 processors don't
report an invariant TSC, so there `clock_now` asks the kernel.)

### 2. The calling convention behind `call`

| | x86-64 | AArch64 |
|-|--------|---------|
| Call number | `rax` | `x8` |
| Arguments 1–6 | `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9` | `x0`–`x5` |
| Status (0 or an error code) | `rax` | `x0` |
| Results 1 and 2 | `rdx`, `rsi` | `x1`, `x2` |
| Changed by the call | `rax`, `rcx`, `r11`, `rdx`, `rsi` | `x0`–`x2`, `x8`, `x16`, `x17` |

Every other register, including the floating-point and vector registers, is preserved.
Arguments and results are `u64`. Handles are passed as their `u32` value, zero-extended.

This is a specification of the system page's `call`, not of the processor instruction
underneath, which today is `syscall` on x86-64 and `svc #0` on AArch64.

### 3. How a thread starts

A new thread starts at its entry point, in user mode, with:

| | x86-64 | AArch64 |
|-|--------|---------|
| The argument given to `thread_create` | `rdi` | `x0` |
| The system code page's address | `rsi` | `x1` |
| This thread's message page address | `rdx` | `x2` |
| The stack pointer given to `thread_create` | `rsp` | `sp` (`SP_EL0`) |

All other general registers are 0, the floating-point state is the processor's initial
state, and interrupts are on. The thread-pointer register (`FS` base on x86-64,
`TPIDR_EL0` on AArch64) starts at 0 and belongs to the program; the library uses it.

### 4. Deadlines

Calls that can wait take a **deadline**: a time on the monotonic clock, in nanoseconds.
- `0` means "don't wait": fail with `TIMED_OUT` at once if the call would block.
- `u64::MAX` means "wait for ever".
- Anything else means "give up with `TIMED_OUT` at that time".

Deadlines are absolute, not durations, so retrying a call after an interruption doesn't
stretch the total wait.

### 5. Error codes

| Code | Name | Meaning |
|------|------|---------|
| 0 | `OK` | Success |
| 1 | `INVALID_CALL` | No such call number in this kernel |
| 2 | `BAD_HANDLE` | The handle isn't valid in this process (never existed, closed, stale) |
| 3 | `WRONG_TYPE` | The handle is valid but refers to the wrong kind of object |
| 4 | `NO_RIGHT` | The capability lacks a right the call needs |
| 5 | `INVALID_ARGUMENT` | An argument is out of range or a reserved bit or field isn't 0 |
| 6 | `BAD_ADDRESS` | Memory the call had to read or write isn't mapped with that permission |
| 7 | `OUT_OF_MEMORY` | The process's budget can't cover it (note 0006, section 9) |
| 8 | `TIMED_OUT` | The deadline passed |
| 9 | `PEER_GONE` | The other side of a message has gone (note 0008) |
| 10 | `REVOKED` | A capability in use was destroyed while the call waited |
| 11 | `TOO_BIG` | A message, buffer or request exceeds a limit |
| 12 | `TABLE_FULL` | The receiving capability table has no room |
| 13 | `ALREADY_EXISTS` | Something is already there (an overlapping mapping, an endpoint already bound) |
| 14 | `BAD_STATE` | The object isn't in a state that allows this (a thread already started) |
| 15 | `NOT_SUPPORTED` | The call exists but can't be done here (an unsupported option) |

Codes are never reused or renumbered. New ones may be added in a minor version; programs
must treat an unknown code as a failure.

A call that fails changes nothing: it either completes entirely or has no effect, except
where a call's description says otherwise.

### 6. The calls, interface version 1.0

`h` means a handle; `self` is not special (a program gets a handle to its own process in its
start-up block, note 0009). Results are written `→ result1, result2`.

**Version and time**

| No. | Call | Arguments | Results | Needs |
|-----|------|-----------|---------|-------|
| 1 | `version` | | major, minor | |
| 2 | `clock_now` | | nanoseconds | |

**Handles**

| No. | Call | Arguments | Results | Needs |
|-----|------|-----------|---------|-------|
| 10 | `handle_close` | h | | |
| 11 | `handle_duplicate` | h, rights mask | new h | `DUPLICATE` |
| 12 | `handle_revoke` | h | | `REVOKE` |
| 13 | `handle_info` | h | type, rights (bit 32: an original, from 1.7: note 0038) | |

**Processes**

| No. | Call | Arguments | Results | Needs |
|-----|------|-----------|---------|-------|
| 20 | `process_create` | budget (bytes), max priority, name address, name length | process h (all rights) | |
| 21 | `process_give` | process h, h, rights mask, mode (0 copy, 1 move) | handle in that process | `MANAGE`; `TRANSFER` (and `DUPLICATE` to copy) on h |
| 22 | `process_stop` | process h, status | | `STOP` |
| 23 | `process_info` | process h, buffer address, buffer length | bytes written | `INSPECT` |
| 24 | `process_watch` | process h, notification h, bits | | `WATCH`; `SIGNAL` on the notification |
| 25 | `process_exit` | status | (doesn't return) | |

The name is UTF-8, at most 64 bytes, for reports. `process_info` writes a record of 128 bytes
(a shorter buffer gets the start of it):

| Offset | Size | Field |
|--------|------|-------|
| 0 | 4 | The record's version (1) |
| 4 | 4 | State: 0 running, 1 ending, 2 exited, 3 stopped, 4 ended by a fault |
| 8 | 8 | Exit or stop status |
| 16 | 8 | Fault kind: 1 memory access, 2 illegal instruction, 3 alignment, 4 arithmetic, 5 breakpoint, 6 other (0 if no fault) |
| 24 | 8 | Fault address |
| 32 | 8 | Address of the faulting instruction |
| 40 | 8 | Budget, in bytes |
| 48 | 8 | Memory used, in bytes |
| 56 | 8 | Threads |
| 64 | 56 | The charges, in bytes, for a thread, an endpoint, a notification, a reply capability, a process, a table slot and a page-table page (note 0006, section 9) |
| 120 | 8 | The process's number, as the kernel log shows it |

Later versions only add fields after these.

**Memory**

| No. | Call | Arguments | Results | Needs |
|-----|------|-----------|---------|-------|
| 30 | `memory_create` | size (bytes, rounded up to pages), flags (0) | memory h (all rights) | |
| 31 | `memory_map` | process h, memory h, offset, length, address (0 = choose), permissions | address | see note 0006, section 6 |
| 32 | `memory_unmap` | process h, address, length | | `MANAGE` |
| 33 | `memory_protect` | process h, address, length, permissions | | `MANAGE`, and the matching rights of the capability that was mapped |
| 34 | `memory_read` | memory h, offset, buffer address, length | | `READ` |
| 35 | `memory_write` | memory h, offset, buffer address, length | | `WRITE` |
| 36 | `memory_info` | memory h | size | |

Permissions: bit 0 read, bit 1 write, bit 2 execute. Write and execute together is refused.
`memory_unmap` and `memory_protect` work on **whole mappings**: the address and length must
be exactly those of one mapping. Splitting a mapping isn't needed yet, and refusing it keeps
the kernel's bookkeeping simple.
`memory_read` and `memory_write` let a loader fill a program's memory without mapping it.

**Threads**

| No. | Call | Arguments | Results | Needs |
|-----|------|-----------|---------|-------|
| 40 | `thread_create` | process h, entry, stack pointer, argument, priority | thread h (all rights) | `MANAGE` on the process |
| 41 | `thread_start` | thread h | | `MANAGE` |
| 42 | `thread_exit` | | (doesn't return) | |
| 43 | `thread_stop` | thread h | | `STOP` |
| 44 | `thread_yield` | | | |
| 45 | `thread_sleep` | deadline | | |
| 46 | `thread_watch` | thread h, notification h, bits | | `WATCH`; `SIGNAL` on the notification |
| 47 | `thread_set_pointer` | address | | |

`thread_set_pointer` sets the calling thread's thread pointer (`FS` base on x86-64,
`TPIDR_EL0` on AArch64), which the library uses for each thread's own data. The address must
be in the lower half. (It was added while building M3; programs can't set `FS` themselves.)

**Endpoints and messages** (the details are in note 0008)

| No. | Call | Arguments | Results | Needs |
|-----|------|-----------|---------|-------|
| 50 | `endpoint_create` | | endpoint h (all rights, no badge) | |
| 51 | `endpoint_mint` | endpoint h, badge, rights mask | new h | `DUPLICATE` |
| 52 | `endpoint_call` | endpoint h, deadline | | `SEND` |
| 53 | `endpoint_receive` | endpoint h, deadline | kind, reply h or bits | `RECEIVE` |
| 54 | `endpoint_reply` | reply h | | |
| 55 | `endpoint_reply_receive` | reply h, endpoint h, deadline | kind and reply error, reply h or bits | `RECEIVE` |
| 56 | `endpoint_bind` | endpoint h, notification h | | `RECEIVE`; `WAIT` on the notification |
| 57 | `endpoint_watch` | endpoint h, notification h, bits | | `WATCH`; `SIGNAL` on the notification |

`endpoint_reply_receive`'s first result holds the kind in its low 32 bits, and in its high
32 bits the error the reply failed with (0 if it was delivered).

**Notifications**

| No. | Call | Arguments | Results | Needs |
|-----|------|-----------|---------|-------|
| 60 | `notification_create` | | notification h (all rights) | |
| 61 | `notification_signal` | notification h, bits | | `SIGNAL` |
| 62 | `notification_wait` | notification h, deadline | bits | `WAIT` |

**The kernel log**

| No. | Call | Arguments | Results | Needs |
|-----|------|-----------|---------|-------|
| 70 | `log_write` | log h, text address, length, level | | `WRITE` |
| 71 | `log_read` | log h, from, buffer address, length | next, lost | `READ` |
| 73 | `log_watch` | log h, notification h, bits | | `READ` (log), `SIGNAL` (notification) |

The text must be UTF-8, at most 1024 bytes per call. The kernel adds the process's name, makes
each line a record of its own, and replaces control characters but tabs with `?`. The level
(1.5) is 0 info, 1 debug, 2 warning, 3 error; programs before 1.5 pass 0. `log_read` (1.5)
copies whole records from sequence number `from` (at most 64 KiB), answering the next number to
read and how many records had gone; note 0032 has the record's layout.

Numbers are grouped by tens to leave room for related calls. A number, once given out, is
never reused, even if its call is retired.

### 7. Versions

- **The interface version is `major.minor`**, readable with `version` and in the system page.
  M3 shipped 1.0. M4 ships **1.1**, which adds the device access calls: 37, 38, 72, 80 to 93
  and 99 (note 0010, section 9, has the table), and the cache mode in `memory_map`'s
  permission word. M5 ships **1.2** (note 0013): call 58 (`endpoint_mint_watched`), receive
  kind 3, derived capabilities in replies, the `TIED` flag in `process_create`, and the wall
  clock in the system data page (offset 24). M6 ships **1.3** (note 0019): calls 59
  (`endpoint_watch_receiver`) and 100 (`machine_power`), the machine object and the root
  program's start-up role 13. `machine_power` is the first call to answer `NOT_SUPPORTED`.
  M7 ships **1.4** (note 0027) and then **1.5** (note 0032): call 71 (`log_read`), the level
  in `log_write`, `READ` on the kernel log, records split and stamped a line at a time, and
  start-up role 14 (`LOG_READ`); and (note 0034) call 73, `log_watch`, which signals a
  notification when records are added. M8 ships **1.6** (note 0036), **1.7** (note 0038, section
  8) and **1.8**: the processor's optional instructions in the system data page (section 1).
- **The system page's header carries the same version** as the `version` call. The kernel
  writes it from the one constant that defines the version. (Until M5 the header still said
  1.0 under a 1.1 kernel; nothing read it.)
- **Adding calls, error codes, rights or flags** is a minor version. Programs built for 1.0
  run on any 1.x kernel.
- **Retiring a call** is announced with a version that marks it deprecated, and it's removed
  no sooner than the next major version. Removed numbers fail with `INVALID_CALL`.
- **Every program says which version it needs** in its PrettyBigRock ELF note (note 0009).
  The program loader refuses a program that needs a newer kernel.

### 8. Reading and writing programs' memory

Calls that take an address (a name, a buffer, a message page) read or write it through
two routines, *copy in* and *copy out*, which **never touch the program's memory through the
program's own addresses**. Instead they look the address up in the process's list of
mappings, check every page of the range is mapped with the permission needed, and copy
through the kernel's own map of all physical memory. So:
- an address that isn't mapped, or not that way, fails with `BAD_ADDRESS` before anything is
  copied, and there's no page fault to recover from;
- the same routines read and write *another* process's memory (a message's attached buffer
  goes straight from the sender's memory to the receiver's);
- the processor's protection against the kernel touching program memory, **SMEP and SMAP**
  on x86-64 and **PAN** on AArch64 (where the processor has it), stays on all the time.
  Program memory is never executable by the kernel (SMEP, and `PXN` on every lower-half
  mapping on AArch64).

(The first version of this note had the copy routines switch SMAP and PAN off and recover
from page faults, as Linux does. Copying through the mappings turned out simpler and
stricter.)

### 9. When a program faults

A fault in user mode (a page fault on an unmapped or forbidden address, an illegal
instruction, a misaligned stack, a division error, a breakpoint) **ends the thread's
process** with a fault record (note 0006, section 2), and the kernel log reports it with the
process's name. It never affects the kernel or other processes. Handing faults to a debugger
or a supervisor instead of ending the process is a later addition (an "exception endpoint").

### 10. Kernel stacks on AArch64 (note 0005's open question)

Kernel threads and program threads in the kernel run on `SP_EL1`, each on its own kernel
stack, as they do now; programs' own stacks use `SP_EL0`. To make a kernel stack overflow
report cleanly, as the x86 double-fault stack does:
- every kernel stack sits at the top of a **256 KiB slot aligned to its size**, and the
  bottom half of each slot is never mapped. So bit 17 of the stack pointer is set anywhere on
  a stack, and clear once it has run off the bottom;
- the exception entry code for exceptions taken at EL1 tests that bit before saving
  anything. It has no free register at that point, so it briefly parks `x0` inside the stack
  pointer, as Linux does;
- if the stack has overflowed, it keeps `x0` in `TPIDRRO_EL0` for a moment (programs only
  ever see that register as 0, and this path never returns), switches to that core's
  **emergency stack**, and reports a kernel stack overflow with the usual register dump.

The cost is a few instructions on each exception taken in the kernel.

## Alternatives considered

- **Programs using the system call instruction directly**, with stable numbers as their only
  contract (Linux). Then the instruction and register convention can never change. With the
  system page they can, as Windows does through `ntdll`.
- **A table of function pointers instead of a code page.** It would also hide the mechanism,
  but every call would pay for an indirect call through data the program could overwrite.
- **Durations instead of deadlines.** Durations are easier to write, but retrying a call
  extends the total wait. The library offers durations on top of deadlines.
- **Negative error codes in the result register** (Linux). Mixing results with errors limits
  what results can be; a separate status register keeps both clean.

## Open questions

- Protection against Meltdown-style attacks (separate kernel page tables for programs, as
  Linux's KPTI does). QEMU doesn't need it, but Roxy's processor is affected. To be decided
  before M7 (Roxy).
- Using processor address-space tags (PCID on x86-64, ASIDs on AArch64) to avoid flushing the
  TLB on every switch between processes. A later speed-up, inside the architecture layer.
- Randomness for programs (a `random` call), which needs the cryptography decision (Q5).
- The exception endpoint for debuggers.

## Changes
- 31 October 2026: first version, accepted.
- 31 October 2026, while building M3: the system data page's layout; call 47
  (`thread_set_pointer`); unmapping and protecting whole mappings only; how
  `endpoint_reply_receive` reports a failed reply; the `process_info` record; copying
  through the mappings instead of switching SMAP and PAN off (section 8); the details of the
  AArch64 stack check (section 10).
- 2 November 2026, M4: interface version 1.1 (section 7; the calls are in note 0010).
- 2 November 2026, M5: interface version 1.2 (section 7; note 0013), and the system page's
  header version written from the kernel's constant.
- 10 November 2026, M6: interface version 1.3 (section 7; note 0019).
- 4 December 2026, M7: interface version 1.5 (section 7; note 0032).
- 25 December 2026, M8: interface version 1.8: the data page says which optional instructions
  programs may use (section 1), for AES in note 0039. The alternative was Linux's: let the
  program read the ID register, catch the trap and answer in the kernel's place. That needs no
  library, but puts an instruction decoder in the kernel for something asked once a program.
