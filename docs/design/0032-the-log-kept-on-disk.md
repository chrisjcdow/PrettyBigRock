# 0032: The log kept on disk

Status: Accepted · 4 December 2026, accepted 4 December 2026 · Built 7 December 2026 · Related: notes 0006 (the kernel log object), 0009, 0017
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

Because the log will be with us for good, the note also lays the foundations that later uses
will build on (section 8): each entry is a **record** with its time, its writer and its
**level**, not just text, and programs say how important a line is. Those two are what would
be expensive to change once hundreds of programs log; the rest can come later. It also closes
a small hole: a program can forge lines.

## The design

### 1. Records, and the kernel's copy (kernel interface 1.5)

- **A record** is one entry in the log: its **sequence number** (counting from 0 at start,
  never reused: 64 bits never go round), the **time since start** in nanoseconds, the
  **writer** (its process number and name, as the kernel knows them; 0 and `kernel` for the
  kernel's own lines), its **level** (section 2) and its **text** (one line, at most 1024
  bytes). The writer is stamped by the kernel, so it is always true (section 4).
- **The serial port and the screen** get records as text, as now: `[name] text`. Nothing a
  person or a boot test reads there changes.
- **A ring buffer of 256 KiB** in the kernel keeps the records, from the first line of the
  kernel's report on. A ring buffer is a fixed piece of memory written round and round: when
  it is full, the oldest records go, so keeping the log can never use more memory than that.
- **Reading** is a new system call on the kernel log object, call **71**, needing the new right
  **`READ`** on it (note 0006's table gains it):
  `log_read(log, from, buffer, length) -> (next, lost)` copies whole records, oldest first,
  starting at sequence number `from` (or at the oldest still held, if `from` has gone, with
  `lost` saying how many records were missed), as many as fit in `length` bytes, each as a
  small fixed header (section 1's fields, little-endian) followed by the name and the text. It
  answers the sequence number to read from next. Reading never waits; a reader with nothing
  new polls (section 5 says how often).
- **Who holds `READ`**: only the users service (section 5). The root program's own log
  capability has it, and it passes a copy with nothing but `READ` to the users service, at a
  start-up role of its own. Every other program's log capability is write-only (granite's
  `log::WRITE_ONLY`: everything but `CONTROL` and `READ`), so no app can read what other
  programs print.

### 2. Levels

Each record has a level: **error**, **warning**, **info** or **debug**.

- `log_write` (call 70) takes the level in its fourth argument, which programs today pass as 0:
  **0 is info**, so every existing program is unchanged. 1 is debug, 2 warning, 3 error; any
  other value is `INVALID_ARGUMENT`.
- **Granite** gains `error!`, `warn!`, `info!` and `debug!` beside `println!`, which stays as
  info. Programs move over as they are worked on, drivers and services first; nothing has to
  change at once.
- **Debug records** are dropped by the kernel unless the command line says `log=debug`, so
  programs can leave detailed lines in place at no cost to an ordinary start. (Per-program
  choice, `log=debug:devmgr`, is for later, section 8.)
- The serial port and the screen show a level only when it isn't info: `[devmgr] warning: …`.

### 3. A fair share for each program

A broken program printing in a loop must not wash everyone else's records out of the ring. The
kernel gives each process a **budget**: up to 2000 records at once, refilled at 200 a second.
Past it, the process's records still go to the serial port, but aren't kept; when its budget
returns, the kernel keeps one record of its own, at warning: `N records from NAME weren't
kept`. (Boot tests read the serial port, so they are unaffected.)

### 4. Records can't be forged

Today a program can put a newline in the middle of its text, and what follows looks like a line
from anyone. From 1.5 the kernel splits a program's text at each newline into separate records,
each stamped with the writer, and replaces other control characters (escape sequences could
move the cursor on a terminal reading the serial port) with `?`.

### 5. The users service saves it

The users service is the natural keeper: it already holds the system volume (note 0017), knows
when it appears and goes, and is the one asked to turn the computer off or restart.

- **Where**: `System/logs/` on the system volume, one file per start, `start-NNNN.jsonl`
  (`NNNN` counting up, kept in `System/logs/next.txt`). Only administrators reach `System/`
  (through `/Volumes`); standard users and apps don't.
- **When**: once the system volume is found, it writes every record the ring still holds (the
  whole start so far, unless more than 256 KiB came before it, which is then noted as lost);
  then, when the kernel says records were added (`log_watch`, note 0034), it gathers for a
  second and writes what is new; and once more just before it asks the power service to turn
  off or restart. Nothing logged, nothing written, and no waking up; a burst of lines is one
  write, which spares a USB stick.
- **How much**: at most 4 MiB a start; past that, one record saying the rest isn't kept. The ten
  newest starts are kept; older files are removed at start.
- **Not kept**: with the system volume in memory (no disk to keep it on), or after the system
  disk has been taken out (it stops, and says so in the log).
- **A failure to write** is logged once and never stops the users service: keeping the log
  must not be what breaks a start.

### 6. The file format: JSON Lines, version 1

Each file is **JSON Lines**: one JSON object per line. It can be read in any editor, filtered
with ordinary tools (`jq`, Python), and sent to other systems' log tools as it is; fields can
be added later without breaking any reader; JSON's escaping already covers every character a
message can hold. One record per line means a file cut short (a crash, a stick pulled out)
loses at most its last line. PrettyBigRock only writes JSON, a few dozen lines of code
(`lib/logring`); nothing in the system needs to read it yet.

- **The first line** says what the file is:
  `{"format":"pbr-log","version":1,"start":12,"kernel":"2.0.0-alpha.2","time":"2026-12-04T09:41:00Z"}`
  (the start's number, the kernel's version, and the wall-clock time the start began, UTC).
- **Each record**:
  `{"seq":40,"up":3.456123,"time":"2026-12-04T09:41:03.456Z","level":"warning","from":"devmgr","process":12,"text":"…"}`
  (`up` in seconds since start; `time` from the start's wall clock and `up`).
- **Records missed** (the ring went round, or the 4 MiB cap): `{"lost":120}`.
- **Version 1's rule**: a reader ignores fields it doesn't know, and a change that would
  mislead an old reader takes version 2.

### 7. What may not be logged

Since the log is now kept, a rule for every program (added to note 0002's rules): **no file
contents, nothing typed, no passwords or keys** in the log, in ordinary starts. Self-test and
desktop-test runs may log more (the console's mirror, note 0018; apps' description lines, note
0026), as they do now: those runs are on QEMU's test disks. Stage 7's review checks every
program against this rule.

### 8. Built on this later

None of these is built now; each is a note of its own when its time comes, and the foundations
above are meant to carry them:
- **A log viewer** app, and a `log` command in the shell, showing records by start, level and
  writer.
- **Per-program detail**: `log=debug:devmgr`, and changing it while running.
- **Per-user logs**: an app's records belong to the user who ran it; administrators see the
  system's. Needs the sandbox manager to tell the kernel whose an app is.
- **An audit log**: security events kept apart (signing in, permissions granted through the
  picker, users added or removed), kept longer and hard to tamper with.
- **Crash reports**: a program's crash saved with its registers and its last records.
- **Surviving a panic or a reset**: the ring in memory the firmware keeps, or UEFI's own
  storage.
- **Remote logging**: sending records to another machine (the home server, M14).
- **POSIX programs** (M9): `stderr` and `syslog` become records with levels.
- **Settings**: whether to keep logs, and how many starts, set by an administrator (before
  2.0 itself), with what each program logs reviewed again then. Encrypting the system volume,
  much later, protects the logs with the files.

### 9. Testing

- **On the host** (`lib/logring`): the ring of records (writing round, sequence numbers,
  reading from one that has gone, reading in pieces, whole records only); splitting and
  cleaning a program's text; the per-process budget; the JSON line for a record, with every
  awkward character.
- **In QEMU**: the self-test reads the log through the root program's capability and finds its
  own earlier records with the right writer and level; a forged line comes out as a separate
  record stamped with the forger's name; a level out of range is refused; a program without
  `READ` is refused. (A flood is tested on the host, with the budget's own logic: one in a
  boot test would bury the serial log the test reads.) The desktop boot's second start finds the first start's file in `System/logs/`, and
  a record from the first start in it, through the terminal.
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

- 27 December 2026 (M8 stage 11): **every write of the log is synced** (one sync for each gathered
  burst, on the system volume and on `PBR LOGS`). It never had been: a file's changes are part of it on
  the disk only once it is synced or closed (note 0016), so a start that ended in a power cut, a hang or a
  crash left an empty file, although section 6 says that at most the last line is lost. The cost is a
  few more blocks written for each burst; nothing logged is still nothing written. The copy on
  `PBR LOGS` is also synced as soon as it is made.
- 27 December 2026 (M8 stage 11, found by the soak test): **the log is kept again after the storage
  service or the system volume's server restarts.** Until now the first such restart ended it for the
  rest of the start, and the users service held on to the dead service's file, which kept that
  service's whole budget (176 MiB) from being given back. Now the file is let go of at once and carried
  on when the volume is back, after the last whole record that reached the disk; the kernel holds the
  records between. Taking the system disk out still ends it (note 0030, section 8).
- 8 December 2026 (M8 stage 0): every program's messages now have their level (section 2):
  about 120 errors, 190 warnings, 110 info lines and a few debug lines across the services,
  drivers, apps and libraries. Lines the boot tests read stay at info, and self-tests are
  unchanged.
- 7 December 2026 (Roxy, visit 3): Roxy's firmware offered `PBR LOGS` as a second "UEFI"
  entry to start from, as firmware does with a FAT partition on a stick. Its GPT entry now has
  attribute bit 1, "no block I/O protocol", which tells firmware to leave the partition alone;
  Windows and PrettyBigRock don't look at it, and still read and write it.
- 4 December 2026 (Chris's choice): on a stick, the log is also copied to the FAT32 partition
  `PBR LOGS` (note 0031, Changes), which Windows shows as a drive: the system volume is RockFS,
  which Windows can't read. The users service finds it when the log starts being kept and when
  the volumes change; a failure to write there gives up only the copy.
- 4 December 2026: the users service is told of new records (`log_watch`, note 0034) rather than
  waking every second.
- 4 December 2026: before anything was built, on Chris's question of what logging will need in
  later versions: entries are **records** (time, writer, level, text) rather than bytes;
  `log_write` takes a **level** (0 still info); each process has a **fair share** of the ring;
  the files are **JSON Lines**, version 1; and section 8 lists what is meant to be built on
  this. Accepted by Chris the same day.
- 4 December 2026: first draft, for discussion with Chris; accepted by Chris the same day (from
  a summary of its decisions).
