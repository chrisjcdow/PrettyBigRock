# 0032: The log kept on disk

Status: Accepted · 4 December 2026, accepted 4 December 2026 · Related: notes 0006 (the kernel log object), 0009, 0017
(the system volume), 0027 (kernel interface 1.4), 0031 (seeing what happens on Roxy);
milestone M7

## The problem

Everything the kernel and every program print goes to the kernel log, which only writes: to the
serial port and to the screen. Nothing keeps a copy. On Roxy the serial cable isn't there yet,
the screen shows only the last few dozen lines (`logscreen`), and a phone photo or a video read
frame by frame is how visit 2 was debugged. When something falls over on a real machine, we
want the whole story afterwards.

This note keeps the log: the kernel holds a copy of what it was asked to print, and the users
service, which already holds the system volume, saves it to files there, so that after a
restart (or after taking the stick to another computer) the last starts can be read.

It also closes a small hole found while looking at the log: a program can forge lines.

## The design

### 1. The kernel keeps a copy (kernel interface 1.5)

- **A ring buffer of 256 KiB** in the kernel holds the text of every line printed, from the
  first line of the kernel's report on: each line exactly as it goes to the serial port. When
  it is full, the oldest text goes. A ring buffer is a fixed piece of memory written round and
  round, so keeping the log can never use more memory than that.
- **Positions.** Every byte ever written has a position, counted from 0 at start and never
  reused (64 bits, so it never goes round). The ring holds the bytes from `oldest` to `next`.
- **Reading** is a new system call on the kernel log object, needing the new right **`READ`**
  on it (note 0006's table gains it):
  `log_read(log, from, buffer, length) -> (next_from, lost)` copies up to `length` bytes from
  position `from` (or from `oldest`, if `from` has already gone, with `lost` saying how many
  bytes were missed) and answers where to read from next. Reading never waits; a reader with
  nothing new polls (section 2 says how often).
- **Who holds `READ`**: only the users service (section 2). The root program's own log
  capability has it, and it passes a copy with `READ` to the users service only. Every other
  program keeps the log capability it has now, write-only, so no app can read what other
  programs print.

### 2. The users service saves it

The users service is the natural keeper: it already holds the system volume (note 0017), knows
when it appears and goes, and is the one asked to turn the computer off or restart.

- **Where**: `System/logs/` on the system volume, one file per start, `start-NNNN.txt`
  (`NNNN` counting up, kept in `System/logs/next.txt`). Only administrators reach `System/`
  (through `/Volumes`); standard users and apps don't.
- **When**: once the system volume is found, it writes everything the ring holds from position
  0 (the whole start so far, unless more than 256 KiB came before it, which is then noted as
  lost); then, every second, whatever is new, if anything; and once more just before it asks
  the power service to turn off or restart. Writing only when there is something new spares
  a USB stick.
- **How much**: at most 4 MiB a start; past that, one line saying the rest isn't kept. The ten
  newest starts are kept; older files are removed at start.
- **Not kept**: with the system volume in memory (no disk to keep it on), or after the system
  disk has been taken out (it stops, and says so in the log).
- **A failure to write** is logged once and never stops the users service: keeping the log
  must not be what breaks a start.

### 3. Lines can't be forged

The kernel puts the writer's name before each line (`[users] ...`). Today a program can put a
newline in the middle of its text, and what follows looks like a line from anyone. From 1.5 the
kernel splits the text at each newline and stamps every piece, and replaces other control
characters (escape sequences could move the cursor on a terminal reading the serial port) with
`?`. Each line is then truly from the program named.

### 4. What may not be logged

Since the log is now kept, a rule for every program (added to note 0002's rules): **no file
contents, nothing typed, no passwords or keys** in the log, in ordinary starts. Self-test and
desktop-test runs may log more (the console's mirror, note 0018; apps' description lines, note
0026), as they do now: those runs are on QEMU's test disks. Stage 7's review checks every
program against this rule.

### 5. Later

Keeping the log stays on through the alphas. Before 2.0 itself: whether to keep logs, and how
many starts, become settings an administrator can change, and what each program logs is
reviewed again. Encrypting the system volume, much later, protects the logs with the files.

### 6. Testing

- **On the host**: the ring as ordinary logic (in `lib/ranges` or its own small library):
  writing round, positions, reading from a position that has gone (`lost`), reading in pieces;
  the kernel's splitting and stamping of lines, and the replacement of control characters.
- **In QEMU**: the self-test reads the log through the root program's capability and finds its
  own earlier lines; a program's attempt to forge a line with an embedded newline comes out
  stamped with its own name; a program without `READ` is refused. The desktop boot's second
  start finds the first start's file in `System/logs/` with the first start's lines in it,
  through the terminal (`ls` and a line read from it).
- **On Roxy**: the next visit's stick; Chris copies `System/logs/` off the stick in Windows
  (or I read it on Impala).

## Alternatives considered

- **Each program sending its lines to a log service** instead of the kernel keeping a copy: it
  would miss the kernel's own report and anything printed before the service started, and every
  program would need a capability to it.
- **A separate log-keeping service** holding only `READ` and a capability to `System/logs`:
  less trust in one place, but the users service is already trusted with every user's files,
  and a new service would need a way to be handed that folder. Revisit if the users service
  grows too large.
- **Writing the log from the kernel at a panic**: the kernel has no disk driver (they are
  programs), and one it can't trust at a panic anyway. The panic screen and the serial port
  stay the way to see a panic.
- **Keeping the ring across a warm restart** (memory the firmware leaves alone): firmware may
  clear it, and there is no way to tell. Not now.

## Open questions

None.

## Changes

- 4 December 2026: first draft, for discussion with Chris; accepted by Chris the same day (from
  a summary of its decisions).
