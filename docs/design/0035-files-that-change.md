# 0035: Files that change

Status: Accepted · 7 December 2026, accepted 7 December 2026 (from its key decisions); sections 1 to 4 built in M8 stage 2 · Related: DESIGN.md sections 7 and 8, notes 0014 (`pbr.file`,
section 6's durability), 0016 (RockFS and FAT32), 0025 (Changes: a file isn't opened twice),
0033 (built to last; updates), 0034 (watching); milestones M8, M9, M14

## The problem

Two programs can change the same file, and today the last to save silently wins. Roxy's
visit 4 showed the simplest case: two Notepads on one file, each saving over the other.
Note 0025's Changes now stop that one (copies of the same app never show the same file twice),
but the general case remains:

- **two different apps** on one file (Notepad and a ported editor; Paint and an image tool);
- **a program changing a file under an editor**: Terminal's `write`, a script, a sync service;
- **ported Unix programs** (M9), which save the plain POSIX way;
- later, **other machines and other people**: file sharing (M14), syncing, co-editing.

Permissions don't settle it. Who *may* write a file is broad on purpose: Notepad may write
anywhere in Documents, Files anywhere at all. What's missing is coordination: knowing whether
the file you are about to save over is still the one you read. Chris (7 December 2026): "We
can't have a situation where 2 different apps can write to the same file without that being
managed in some way."

Servers widen it: databases need exact promises about the disk; many processes write inside
one file at once; updates change many files that must change together; backups need a frozen
view; sync services need to know what changed since they last looked. This note decides the
shape of all of it now, so the pieces fit, and gives each a milestone. Little of it is built
at once.

## Key decisions

1. **Every file has a version**, which changes with every committed change to it.
2. **A version is an opaque token**: up to 32 bytes, compared only for equality, never ordered
   or counted on. On one machine it can be a counter; between machines it can become a richer
   form (a version vector: each machine's count of its own changes) without any app changing.
3. **Saving can be conditional: "only if it is still version V".** A save whose file changed
   since it was read is refused with `Changed`; nothing is lost and nothing is overwritten.
   The native library's save does this by default, so an app has to ask on purpose to
   overwrite. No app can then silently overwrite another's change.
4. **A refused save is a normal outcome, not a failure**, and every app that saves documents
   handles it, by asking the user: keep mine (overwrite), take theirs (reload), or save mine as
   a copy. Notepad first.
5. **Saving goes through a draft**: a private copy of the file the app writes, invisible to
   others until it is published, which replaces the file in one step if the version still
   matches. Atomic on RockFS (copy-on-write makes the draft nearly free); on FAT32 a hidden file
   beside it, renamed into place.
6. **Files can be watched**, as folders are (note 0034): an app is told when its file changes,
   so an editor with no unsaved changes reloads quietly, and one with unsaved changes says so
   at once rather than at the next save.
7. **No mandatory locks.** Locks held across an edit leave files stuck by crashed programs
   (Windows' "file in use") and wouldn't help editors, which hold no file open while you edit.
   **Byte-range locks** exist only as the advisory kind databases and the POSIX layer need
   (M9), and go when the capability holding them goes, so none is ever left behind.
8. **Durability is promised exactly**: `sync` and `publish` return only when the data is on the
   disk's stable storage, including the disk's own cache (the drivers' flush: AHCI's FLUSH
   CACHE, USB's SYNCHRONIZE CACHE, virtio's flush). A folder change is durable when it returns,
   on RockFS. FAT32 promises less, and says so.
9. **Atomic replace**: `rename` with `replace` is all-or-nothing on RockFS, even through a power
   cut, and can be made conditional on the replaced file's version too.
10. **Later, built on the same versions**: changes to several files at once, all or none (for
    updates, note 0033); **snapshots**, a frozen view of a volume (backups, and the switch-over
    of an update); **earlier versions** kept for a while, so a conflict settled the wrong way
    can be undone; a **change journal**, "every change since position X", for backups, sync
    and search; **checksums on file contents** with regular scrubbing (M14).
11. **Beyond one computer**: sharing a file with someone is granting them a capability; a
    conflict between machines is the same `Changed`; real-time co-editing lives in apps and a
    sync service, with a CRDT library (data that always merges) in the native toolkit, since
    no file layer can merge two people's spreadsheets.
12. **Ported programs** save the POSIX way. The POSIX layer turns the usual safe-save patterns
    (write a new file, rename over the old) into conditional publishes where it can tell; where
    it can't, the last write wins, as on Unix, and the note's list of deliberate differences
    (DESIGN.md section 9) says so.

## The design

### 1. Versions (M8)

`pbr.file` gains, as compatible additions to version 1:

```
/// This file's version: changes with every committed change to its contents or size. Opaque:
/// compare for equality only.
@14 fn version() -> (version: bytes<32>) error FileError;
```

Reading consistently is optimistic, as everything here is: read the version, read the file,
read the version again; if it changed meanwhile, read again. (A snapshot, section 6, gives the
same in one step later.)

**RockFS** keeps a 64-bit change count per file, in reserved inode bytes, raised at each commit.
The token is the inode's generation, its change count, its `modified` time and its size, so a
volume changed by 1.3 (which knows nothing of the count and writes those bytes as zero) still
changes the token. **FAT32** has no room: the server keeps a count in memory, and the token is
the server's own start number, the count, and the entry's time and size. After a remount every
earlier token differs, so a save across a remount is refused as `Changed`: cautious, never
silent.

### 2. Drafts and conditional saves (M8)

```
/// A private draft of this file, starting as its contents at `expected` (`Changed` if the file
/// isn't at that version now; empty `expected` takes whatever it is). Writes to the draft are
/// seen by no one else. Needs `Write`.
@15 fn draft(expected: bytes<32>) -> (draft: handle<pbr.file>) error FileError;
/// On a draft: makes it the file's contents in one step, durably, if the file is still at the
/// version the draft started from; answers the new version. `Changed` otherwise, and the draft
/// is kept, so it can still be saved elsewhere. `force` publishes whatever the file is now
/// (the user chose "keep mine").
@16 fn publish(force: bool) -> (version: bytes<32>) error FileError;
```

`FileError` gains `Changed`. **RockFS**: a draft is a second extent list over the file's blocks,
written copy-on-write; `publish` is note 0016's commit (steps 3 to 6) with the version checked
under the server's lock. **FAT32**: a hidden file beside it, renamed over the file at `publish`;
FAT32 can't make that rename atomic through a power cut, and note 0014's section 6 already says
so. `lib/files`' `save` becomes draft-and-publish; an unconditional save is a separate, plainly
named call (`overwrite`). The old `write` and `sync` stay, for programs that change files in
place (logs, databases).

### 3. Watching files (M8)

Note 0034's `watch` takes a file as well as a folder: signalled when the file's version changes
by a commit through any other capability. Notepad watches its file: with no unsaved changes it
reloads and says so in its status bar; with unsaved changes it says the file changed, and its
next save meets `Changed` and asks.

### 4. What apps show (M8)

A refused save asks three things: **Overwrite** (publish with `force`), **Reload** (discard
mine), **Save as copy** (the picker, starting beside the file). Sandstone gets this as a ready
dialog, so every app asks the same way.

### 5. Locks and durability for databases (M9)

Advisory byte-range locks (`lock(offset, length, exclusive)`, `unlock`), released when the
capability goes, which is what POSIX `fcntl` locks need. `sync`'s promise (decision 8) is
written into `pbr.block` and every disk driver, and the power-cut tests (note 0016) check it.

### 6. Snapshots, earlier versions, many files at once, the journal (M14, and updates)

RockFS's copy-on-write makes these cheap: a snapshot is a frozen root; an earlier version is a
kept extent list; changing many files at once is one commit over several inodes. They need a
RockFS version 2 or feature flags (ROCKFS.md), designed in their own note when M14 or the
update work begins. The change journal is a ring of "inode, version" records per volume with a
cursor, which watching (section 3) can be built on for whole volumes.

### 7. Beyond one computer (Beyond)

Version tokens become version vectors; `Changed` covers a change from another machine; sharing
is granting a capability that crosses machines; co-editing is a sync service and a CRDT library
for apps (the office suite). Nothing here needs building now: decisions 2, 4 and 11 keep the
way open.

## Testing

- Host tests of RockFS and FAT32: versions change with every commit and only then; a draft is
  unseen until published; `publish` after another commit is `Changed` and loses nothing; a
  power cut at every step of `publish` (note 0016's layer 1) leaves the old or the new file.
- Notepad's tests: a save meeting `Changed` asks the three questions; a watched file changed
  underneath reloads, or says so when there are unsaved changes.
- The desktop boot: Terminal's `write` changes a file Notepad shows; Notepad says so, and its
  save asks.

## Alternatives considered

- **Mandatory locks** (Windows' share modes): stuck files, and no help to editors (decision 7).
- **Last writer wins, with earlier versions to recover from** (most Unix systems today):
  silent loss first, recovery only if someone notices. Earlier versions are still planned, as
  a second safety net.
- **Versions as numbers apps may compare** ("newer than"): breaks the day two machines edit
  offline, when neither is newer. Opaque tokens cost nothing now.
- **Merging in the file layer**: impossible without understanding the document; it belongs in
  apps (decision 11).

## Open questions

- Where RockFS keeps the change count so 1.3's disks stay readable and writable by both
  (ROCKFS.md's feature flags: a `compat` flag, with the token designed to survive 1.3 zeroing
  the count, as section 1 describes).
- Whether a draft of a large file on FAT32 is worth its copy, or FAT32 drafts start empty and
  only whole-file saves are conditional there.
- How long earlier versions are kept, and how much space they may take (M14).

## Changes

- 26 December 2026 (M8 stage 9): **publishing on FAT32 is one step through a power cut**. Section 2 said
  it couldn't be. The filesystem's new `replace` writes the draft to clusters of its own, then changes
  the file's 32-byte folder entry, which lies in one sector, and frees the old clusters last. So a
  saved file is all old or all new; a cut can only lose space. It needs room for both versions, and
  says `NoSpace` otherwise, keeping the draft. Needed for replacing the loader on the start-up disk
  (note 0042), and as good for anyone who saves to a USB stick.
- 8 December 2026 (M8 stage 2, built): sections 1 to 4. What building settled:
  - **RockFS's change count** is ROCKFS.md's first feature flag, `change_counts` (compatible),
    in inode bytes 40 to 47, kept by the Rust and Python implementations (Chris chose it on the
    disk now rather than in memory). The version token is the inode number, generation,
    count, modification time and size.
  - **RockFS drafts** are a second extent list sharing the file's blocks copy-on-write; blocks an
    older version used are kept as the file's *orphans* while a draft points at them. Drafts
    live in memory: a crash loses an unpublished draft, never the file.
  - **Filesystems without drafts (FAT32)**: the server keeps the draft in memory, at most
    16 MiB for all drafts together (`TooBig` beyond), and publishes by writing the whole file
    and committing: as safe as FAT32's commit (in one step since 26 December 2026, below). Versions are counted per start of the server.
    (Settles the open question: FAT32 drafts start as the file's contents.)
  - **A draft has its maker's rights, no more**: the server's hostile-client test found a draft
    that could read the file through a write-only capability.
  - A publish is also refused while the file has changes not yet committed through another
    capability, unless forced.
  - `lib/files`: `save(data, version)` is conditional and `overwrite(data)` is the plainly named
    unconditional save; both go through a draft. Programs saving their own files (settings,
    history, scores) and the shell's `write` overwrite.
  - Sandstone's `Dialog::changed` asks **Overwrite**, **Reload**, **Save a copy…** (Enter's
    choice, since it loses nothing) or Cancel.
- 7 December 2026: accepted by Chris from its key decisions.
- 7 December 2026: first draft, from Chris's questions after Roxy's visit 4 (two Notepads on one
  file; then two apps; then many people, and servers).
