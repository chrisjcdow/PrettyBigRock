# 0034: Being told: watching folders, settings and the log

Status: Accepted · 4 December 2026, accepted 4 December 2026 (from its summary, before it was
written out) · Built 7 December 2026 · Related: notes 0002 (rule 12), 0014 (`pbr.file`), 0017 and 0024 (`pbr.users`,
settings), 0030 (`/Volumes`), 0032 (the log); milestone M7

## The problem

Rule 12 (note 0002): nothing polls what can tell it. Three things in M7 poll:
- the **desktop's clock** reads the user's `timezone` setting again every 5 seconds, to notice
  `set timezone` (Roxy, visit 2);
- **Files** lists `/Volumes` and the folder it shows again every 2 seconds, to notice a stick
  plugged in or pulled out (Roxy, visit 2), and doesn't notice at all when another app saves
  into the folder it shows;
- the **users service** wakes once a second to save the log (note 0032), whether or not
  anything was logged.

Each wakes the processor for nothing most of the time, is late when something does change, and
adds up as more programs do the same. This note lets each be told instead. The mechanism is the
one the system already uses (`pbr.storage`'s `watch`, `pbr.users`' `watch_system`): the
watcher hands over a **notification** (a kernel object it can wait on; note 0008) and the bits
to set on it, and the server signals it when something changes. A signal says only *that*
something changed: the watcher then asks again with its own rights, so watching never reveals
more than the capability already could.

## The design

### 1. Watching a folder (`pbr.file`)

```
/// Signals `note` with `bits` whenever this folder's entries change: one is made, removed or
/// renamed in it, or a file in it is written or changes size. A folder capability with `READ`
/// only (`NotAFolder` for a file, `NoRight` without `READ`). One watch per capability: a second
/// replaces the first. It ends when the capability goes. Signals are not counted: several
/// changes may come as one signal, and the watcher lists the folder again.
@25 fn watch(note: handle<notification>, bits: u64) -> () error FileError;
```

- **The filesystem servers** (`lib/fsserve`, so RockFS and FAT32 alike) keep the watches by
  folder. Making, removing and renaming already know the folder they change, and so does the
  folder a rename moves into. A file opened or made by path remembers the folder it was found
  in, so writing it, or changing its size, signals that folder's watchers too. A folder that is
  removed, or moved or renamed, signals its own watchers as well: the path they show has gone
  (found while building: Files showing a folder another program removed). All changes to a
  volume go through its one server, so nothing is missed.
- **`/Volumes`** (the users service, note 0030) is a folder too: its watchers are signalled
  whenever the volumes ready change, which is when a stick is plugged in or pulled out.
- **Bounds** (rule 14): at most 256 watches a server; past that, `TooManyOpen`.
- **Other servers** of `pbr.file` (test servers) answer `NotSupported` (`FileError`'s new
  `NotSupported @17`; a flexible enum, so compatible); a program falls back to listing when asked, as Files does when
  its user presses Refresh.

**Files** watches the folder it shows and `/Volumes`, through its event loop's own notification
(the way Terminal hears from its shell), and lists again only when signalled. Its 2-second
timer goes.

### 2. Watching settings (`pbr.users`)

```
/// Signals `note` with `bits` whenever this session's user's settings change (`set`, from any
/// of the user's sessions or apps). One watch per session; a second replaces the first.
@16 fn watch_settings(note: handle<notification>, bits: u64) -> () error UsersError;
```
Allowed through the session's own capability and the desktop's (as `settings` is); not through
Welcome's. The **desktop** watches, and redraws the clock with the new time zone when signalled.
Its timer then wakes only for the clock's next minute, which is time itself.

### 3. Being told of new log records (kernel interface 1.5)

```
73  log_watch(log h, notification h, bits)    needs READ on the log
```
The kernel signals the notification when records are added. The users service waits on it,
then gathers for a second (batching, to spare a USB stick: rule 12 allows a timer for that) and
saves. Nothing logged, nothing saved, and no wake-ups.

The kernel prints from places that may hold any of its locks, where waking a thread isn't
allowed. So keeping a record only sets a flag (an atomic, which needs no lock), and the watcher
is signalled at two places that hold none: the end of every system call, and the idle loop
before a core sleeps. Every record, the kernel's own fault reports included, is signalled within
moments. One watch at a time (the users service); a second replaces it.

## Testing

- **On the host**: `lib/fsserve`'s watches: a folder's watcher signalled by each kind of change
  in it (made, removed, renamed out and in, a file in it written and resized), not by changes in
  other folders or deeper ones; a file's watch refused; a watch replaced and ended; the bound.
  Files' and the desktop's logic: a signal leads to listing again, or to the clock redrawn.
- **In QEMU**: the self-test watches a test folder and sees each change signalled; the desktop
  boot's existing checks (the clock after `set timezone`, Places after a stick is plugged in and
  pulled out) pass without the timers; the log is still kept (note 0032's checks).

## Alternatives considered

- **Saying what changed** (an event per change, with names, like Linux's `inotify`): more to get
  right (a queue per watcher, overflow), and nothing here needs it yet: listing again is cheap.
  A later version can add it beside `watch`.
- **Watching a whole tree** (a folder and everything below it): for backup and search tools,
  later.

## Changes

- 9 December 2026 (M8 stage 5): **`watch_settings` keeps one watch per kind of capability in
  each session**, not one per session, so the file picker's watch (note 0041) doesn't replace
  the desktop's. A watch can't be told to have gone with its app, so it stays until a newer
  one of its kind or the session's end; there are four kinds, so at most four per session.
- 7 December 2026 (Roxy, visit 4): **a watcher that logs can make a loop.** Files, showing the
  PBR LOGS folder, logged each listing whose files' sizes had changed; the log's own copy there
  grew with each save, so every save made a line, and the line made the next save: a line and
  a write to the stick every second. Files now logs a folder only when its names change. The
  rule for every watcher: what is logged on being told of a change must not depend on the log
  itself changing (log the user's actions and real changes of state, not routine refreshes).

- 4 December 2026: written and accepted, from the summary Chris accepted the same day (after
  Roxy's visit 2's polling fixes, and rule 12).
