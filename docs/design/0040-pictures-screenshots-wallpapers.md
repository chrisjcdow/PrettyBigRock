# 0040: Pictures: PNG, JPEG, screenshots and photo wallpapers

Status: Accepted · 8 December 2026, accepted 8 December 2026 (from its key decisions) · Built 9 December 2026 (M8 stage 4) · Related: notes 0017 (manifests and rules), 0022 (the display
server; its security table), 0023 (drawing and the reference pictures), 0024 (the session's
desktop and settings; Changes: Table Mountain at dusk kept), 0026 (Paint), 0033 (fuzzing), 0041
(kinds of file); `docs/m8-plan.md` (Q9); milestone M8

## The problem

M8's "done when" includes: **a screenshot can be taken from the desktop and opened in Paint, and
the desktop shows the photo wallpaper or, chosen instead, Table Mountain at dusk.** Both need
compressed pictures, which PrettyBigRock can't yet read or write: Paint knows only uncompressed
BMP, and `lib/testpng` writes PNG files on the host without compressing them.

- A **screenshot** is a picture of the screen, which is mostly flat colour and text: **PNG**,
  which compresses without losing anything, is the right format, and what every system uses.
- A **photo** is **JPEG**: Chris's photo of Table Mountain from Bloubergstrand is a baseline JPEG
  of 4000 × 2252 pixels, as it came from his phone.

Screenshots also break a rule on purpose. Note 0022 promises that no app can see another app's
windows; a screenshot tool sees them all. So the exception has to be as narrow as it can be.

## Key decisions

1. **Three libraries of our own**, host-tested, cross-checked and fuzzed: `lib/deflate` (the
   compression inside PNG and gzip, RFC 1950 and 1951; reading and writing), `lib/png` (reading
   every kind of PNG, writing 8-bit RGB and RGBA) and `lib/jpeg` (reading baseline and
   progressive JPEG). `lib/testpng` is replaced by `lib/png`.
2. **The JPEG decoder gives the same pixels on every machine** (integer arithmetic throughout),
   so the photo wallpaper can be compared exactly with a reference picture, like everything else
   drawn (note 0023, section 6).
3. **Only a system app can capture the screen, and only just after the user asks.** The display
   server answers a capture only from a client the sandbox manager has marked (the manifest key
   `screenshot`, which only apps shipped with the system can hold, and which a rule can deny),
   and only within 5 seconds of the user pressing Print Screen, once per press. So even that app,
   if it were broken into, couldn't quietly watch the screen.
4. **Print Screen saves the whole desktop** (every screen, as placed) as one PNG in `Pictures`,
   named by the date and time; **Alt+Print Screen saves the window in front** (plan Q9). A small
   note says where it went, with a button to open it. The pointer isn't in the picture.
5. **Screen recording waits for M15**, when video can be encoded; it will need a visible sign while
   it runs, besides the rules in decision 3.
6. **Paint opens PNG, JPEG and BMP, and saves PNG** (BMP still through Save as…), with a canvas the
   size of the picture, scrolled when larger than the window, so a screenshot of a large screen
   opens whole.
7. **The wallpaper is a setting**: `wallpaper table-mountain-from-bloubergstrand` (the photo, the
   default from M8) or `wallpaper table-mountain-at-dusk` (drawn by code, kept in every release),
   chosen in a **Wallpaper…** dialog on the desktop's right-click menu, which shows both.
8. **A photo fills any screen by cropping**, never stretching: scaled to cover the screen, centred
   on a **focal point** stored with the wallpaper (for the photo, the mountain), so a portrait or
   unusually shaped screen still shows Table Mountain.
9. **The JPEG is decoded at a reduced size when the screen is smaller** (JPEG allows decoding at a
   half, a quarter or an eighth of its size for little work), so a 1920-pixel screen decodes the
   4000-pixel photo at half size: a quarter of the work. Measured on Roxy; a cache only if needed.
10. **The photo's credit is shown** (CC BY-SA 4.0 requires it): in the Wallpaper dialog and in
    About: "Table Mountain from Bloubergstrand, photo by Christopher Cameron-Dow, CC BY-SA 4.0".

## The design

### 1. `lib/deflate`

- **Reading** (inflate): stored, fixed and dynamic Huffman blocks, with every length and distance
  checked; the output's size bounded by the caller (so a small file can't expand into gigabytes:
  a "decompression bomb"), streaming in fixed memory; zlib's wrapper (RFC 1950, with its Adler-32
  checked) and gzip's (RFC 1952, CRC-32 checked) for HTTP later.
- **Writing**: LZ77 matching with hash chains and dynamic Huffman codes, at a few levels of
  effort (a screenshot is written at a middle level: well compressed in well under a second).
- **Cross-checked** against Python's `zlib` (in Python's standard library): ours must read every
  stream zlib writes at every level, and zlib must read everything ours writes, on random and real
  data.

### 2. `lib/png`

- **Reading** every PNG the specification (PNG third edition, W3C 2025) allows: greyscale, RGB,
  palette, with or without alpha, 1 to 16 bits, interlaced or not, with `tRNS` transparency;
  given to the caller as 8-bit RGBA (16-bit samples rounded). Every chunk's CRC checked;
  unknown ancillary chunks skipped, unknown critical ones refused; colour profiles ignored (the
  screen is treated as sRGB, as everything else is) and gamma ignored except as an open question.
- **Limits**: at most 16,384 pixels on a side and 64 million pixels in all (256 MiB as RGBA), and
  the caller's budget checked before decoding starts.
- **Writing**: 8-bit RGB (no transparency) or RGBA, not interlaced, each row's filter chosen by the
  usual heuristic (the one whose output has the smallest sum of absolute values).
- **Cross-checked** against a small reference reader in `tools/png.py` (Python's standard library
  has `zlib` but no PNG reader), as RockFS is against `tools/rockfs.py`; and the PNG suite (the
  official set of test pictures, "PngSuite", free to use) read and compared with its known pixels.

### 3. `lib/jpeg`

- **Reading** JPEG as almost every camera, phone and website writes it: baseline and progressive,
  Huffman coding, 8-bit samples, greyscale or YCbCr (1 or 3 components), any sampling (4:4:4,
  4:2:2, 4:2:0 and the rest), restart markers. **Not**: arithmetic coding, 12-bit samples, lossless
  JPEG, CMYK (refused with a clear error; rare outside print).
- **The same answer everywhere** (decision 2): the inverse DCT in integer arithmetic (the accurate
  one libjpeg calls `islow`), and chroma upsampling with fixed integer weights. The test compares
  the photo's decoded pixels with `djpeg -dct int` from libjpeg-turbo (a host tool, like ACPICA's,
  skipped when absent) and allows a difference of at most 1 in a sample where upsampling methods
  differ.
- **Scaled decoding** (decision 9): ½, ¼ and ⅛, by decoding fewer of each block's frequencies.
- **EXIF orientation** honoured (phones store a photo sideways and say so in EXIF); other EXIF
  ignored. Nothing in M8 writes EXIF or keeps it on save: a picture saved by Paint carries no
  place or time. (Chris chose to keep the wallpaper's own EXIF as it came, `art/wallpapers/README.md`.)
- **Limits** as PNG's, and the progressive decoder's coefficient memory counted before it is used.

### 4. Screenshots

**The rule in the display server** (note 0022's security table gains this row):

| Promise | How it is kept |
|---------|----------------|
| Only a trusted tool sees other windows, only when asked | `pbr.window`'s new `capture` answers only a client whose `Capture` flag the sandbox manager set, and only once for each Print Screen press, within 5 seconds of it; the press is the display server's own (it keeps the key), so no app can fake one |

- **Print Screen** joins the keys the display server keeps (note 0022, section 3). On a press it
  notes the time and which kind (alone: the desktop; with Alt: the focused window), and tells the
  desktop client, as it does for the start menu key.
- The desktop asks the sandbox manager to launch **`apps/screenshot`** with `desktop` or `window`.
  Its manifest:
  ```
  title "Screenshot"
  budget 96M
  screenshot
  files pictures read write
  windows
  hidden
  ```
- **`screenshot`** (new manifest key) is granted only to a system app (one in the start-up
  archive), and a rule `deny APP screenshot` refuses it. The sandbox manager tells the display
  server to set `Capture` on that app's window client.
- **`capture(kind) -> (picture: handle<memory>, width, height)`** (`pbr.window` version 2's first
  addition): the display server composes the desktop (every screen at its own resolution, placed
  as arranged; any space not covered by a screen black) or the focused window (its frame and
  contents only, never what overlaps it) into a new memory object, and gives it to the app. Not
  the pointer.
- The app encodes it with `lib/png` and saves it as `Pictures/Screenshot 2026-12-08 08.52.36.png`
  (local time; a second one in the same second gets ` (2)`). Then a small window at the bottom
  right says "Screenshot saved to Pictures" with **Open** (in Paint) for 5 seconds, and the app
  ends.
- If Pictures can't be written (no space, a read-only volume), the note says so; nothing is lost
  silently.

**Later on the same rule**: a "screenshot after 5 seconds" choice, an area chosen with the
pointer, and windows that ask never to be captured (a password manager): open questions.

### 5. Paint

Note 0026's Paint changes (recorded there under Changes when built):
- opens `.png`, `.jpg`/`.jpeg` and `.bmp`; saves `.png` by default (`Drawing N.png`); Save as…
  offers PNG or BMP;
- the canvas is the picture's size (a new drawing stays 600 × 400), up to 16,384 on a side, with
  scroll bars when larger than the window;
- its manifest's `opens` names the kinds of file by MIME type (note 0041): `image/png`,
  `image/jpeg`, `image/bmp`.

### 6. Wallpapers

- **Which wallpapers exist**: in the start-up archive under `wallpapers/`, each a picture and a
  small description file beside it:
  ```
  # wallpapers/table-mountain-from-bloubergstrand.txt
  title "Table Mountain from Bloubergstrand"
  credit "Photo by Christopher Cameron-Dow, CC BY-SA 4.0"
  picture table-mountain-from-bloubergstrand.jpg
  focus 0.55 0.45
  ```
  `focus` is the focal point, as fractions of the width and height (decision 8; chosen by Chris
  when it is built). The drawn wallpaper has a description file too (`drawn table-mountain-at-
  dusk`, no picture), so the dialog lists both the same way.
- **The setting**: `wallpaper NAME` in the user's settings (note 0024, section 5); the users
  service checks the name exists. Absent: the photo.
- **Drawing it** (the desktop app): for each screen, decode the JPEG at the smallest scale that is
  still at least the screen's size (decision 9), scale it to cover the screen (area-averaging when
  shrinking, so fine detail doesn't shimmer), crop around the focal point, and draw it into the
  `Background` window. Done once per screen when the session starts or a screen changes, not on
  every redraw.
- **The Wallpaper… dialog**: on the desktop's right-click menu beside Screens…; a small picture of
  each wallpaper with its title and credit; choosing one applies it at once and sets the setting.
  Choosing one of the user's own pictures (through the picker, copied into the desktop's folder)
  is an open question for after M8.

## Testing

- **Host tests**: `lib/deflate` against zlib both ways and against hostile streams (bad codes,
  distances before the start, bombs); `lib/png` with PngSuite, `tools/png.py`, and every
  malformed chunk; `lib/jpeg` with the photo, a set of small JPEGs in every sampling and
  progressive form made by `cjpeg` (kept in `tests/data/jpeg/`), compared with `djpeg`, and broken
  ones. All three fuzzed (note 0033), including round trips (write, read, compare).
- **Reference pictures** (note 0023): the photo wallpaper cropped for 1024 × 768, 1920 × 1080 and a
  portrait 1080 × 1920; the Wallpaper dialog; the screenshot note.
- **The desktop boot**: the photo is the wallpaper (compared with its reference); the dialog
  switches to Table Mountain at dusk and back, and the setting survives a restart; Print Screen
  saves a PNG in Pictures, which Paint opens and whose pixels match the screen; an app without
  `screenshot` calling `capture` is refused, and the screenshot app calling it twice for one press
  is refused the second time.
- **Roxy**: the photo at 1920 × 1080 (BIOS) and 1024 × 768 (UEFI), the time it takes to appear
  measured; a screenshot opened in Paint.

## Alternatives considered

- **A screenshot call any app may use, asking the user each time** (as some systems do): every app
  gets a way to try, and people learn to click "allow". A system tool, as here, is simpler and
  safer.
- **The display server saving screenshots itself**: it would then need to write files, which it
  never does; a small app keeps the display server free of files and PNG encoding.
- **Floating-point JPEG decoding**: slightly faster with vector instructions, but the pixels can
  differ between x86-64 and ARM64, which would break exact reference pictures.
- **Stretching or letterboxing the photo**: stretching distorts the mountain; black bars waste the
  screen. Cropping with a focal point keeps it right on any shape.
- **Converting the photo to PNG at build time**: about 15 MB instead of 1.3, and the JPEG decoder is
  needed anyway for people's own photos.

## Open questions

- A user's own picture as the wallpaper.
- Colour profiles and gamma in PNG and JPEG (everything is treated as sRGB).
- Screenshots after a delay, of an area, and windows that ask not to be captured.
- Screen recording (M15).
- Whether decoding the photo on each start is fast enough on Roxy, or a cached copy at the
  screen's size is worth keeping.

## Changes

- 9 December 2026 (M8 stage 5), Chris: **a screenshot is drawn on a thread of its own.** The
  event loop checks the rules and copies what the picture is drawn from (the scene, the screens
  and every shown window's frame: a `Snapshot`), then a thread composes it and answers the
  tool, so the display server goes on drawing and answering meanwhile. The thread never reads a
  client's memory, which a client may free at any moment. The display server's budget rose from
  192 to 240 MiB for the copies. Two bugs were found on the way: **every screenshot since stage
  4 was black** (the screens were drawn with a stride in bytes, which the canvas refused, and
  the boot test checked only the picture's size; it now checks the PNG is too big to be one
  colour), and a 1x screen beside a 2x one filled only a quarter of its part of the picture (it
  is now enlarged). The compositor's tests keep the picture of a capture of both kinds.

- 8 December 2026 (M8 stage 4, being built). What building settled so far:
  - `lib/jpeg` decodes to exactly `djpeg -dct int`'s pixels at every scale, on the photo and 44
    test files: the allowance of 1 for upsampling was never needed. `lib/png` and `lib/deflate`
    forbid `unsafe` code; PNG reading is strict about chunk order (PngSuite agrees).
  - **Capture** was added to `pbr.window` version 1 as a compatible addition (`@32`), not a
    version 2: nothing before 2.0.0 needs the older version kept. `screenshot` can only be
    denied by a rule; `allow APP screenshot` is refused, as rules can't give system-only things.
  - **The screenshot's name** uses the local time, which the desktop passes to the tool (with
    `desktop` or `window`), so the tool needs no `pbr.users`. A two-screen desktop (3584 x 1600
    in the boot test) needed the tool's copies cut to one; its budget is 64 MiB.
  - **The photo is built into the desktop program** rather than kept as `wallpapers/*.txt` and a
    picture in the archive: the list of wallpapers is `lib/desktop/src/wallpapers.rs`. Its focal
    point starts at (0.51, 0.50), the table's middle, for Chris to adjust. The reference pictures
    are 1024 x 768, 960 x 540 and 540 x 960 (half of 1920 x 1080: the same code, a quarter of the
    repository's space); the desktop boot compares the photo pixel for pixel at the test's size.
  - **Budgets**: the desktop 40 MiB; Paint 80 MiB (a picture of up to 6 Mi pixels, the file
    and the decoder's 44 MiB); the screenshot tool 56 MiB, held while its note is up (a program's
    budget is fixed); a session 224 MiB (96 until now), so the note's Open can start Paint
    beside the desktop, the picker and the tool; the users service 704 MiB; the display server
    192 MiB. The test machines grew to 3072 MiB (2800 on x86-64, still below 2.75 GiB).
  - **The note's Open** hands the saved file to Paint through the sandbox manager, as Files
    does, with a narrow right of its own (note 0024, Changes): only the one file it chose, as
    the only argument, to an app that opens files. The note opens where the display server
    places new windows, not at the bottom right: `pbr.window` has no way for a normal window to
    ask for a place (a question for notes and notifications generally, after M8).
  - **About** credits the photo.
  - **The `wallpaper` setting** is checked for its shape only (1 to 64 lower-case letters, digits
    and `-`), not that the wallpaper exists: the desktop knows the list and shows the default
    for a name it doesn't know.
  - **Paint** keeps a new drawing at 600 x 362 (the picture inside the 600 x 400 window); it
    refuses files over 8 MiB and pictures over 6 Mi pixels before decoding; Save as decides PNG
    or BMP by the name's extension and refuses any other.
- 8 December 2026: accepted by Chris from its key decisions.
- 8 December 2026: first draft.
