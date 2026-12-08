# PngSuite

The official PNG test set, used by `lib/png`'s tests (`docs/design/0040`, Testing).

- **Source:** Willem van Schaik's PngSuite, <http://www.schaik.com/pngsuite/>, the archive
  `PngSuite-2017jul19.tgz` (version of 19 July 2017; the pictures are those of the 2011 suite
  with later additions). The files here are the archive's `.png` files unchanged.
- **Permission:** "Permission to use, copy, modify and distribute these images for any purpose
  and without fee is hereby granted." (c) Willem van Schaik, 1996, 2011.
- **What the names mean** (from the suite's own README): the first letters say what the file
  is: `basn` basic, not interlaced; `basi` basic, interlaced; `s` odd sizes; `b` background;
  `t` transparency; `g` gamma; `c` chromaticities and colour; `f` filters; `p` palette and
  ancillary chunks; `o` ordering of chunks; `z` compression levels; and so on. The next letters
  and digits give the pixel format (`0g` grey, `2c` colour, `3p` palette, `4a` grey with alpha,
  `6a` colour with alpha, then the bit depth).
- **Files starting with `x` are corrupt on purpose** (a bad signature, a wrong CRC, a missing
  `IDAT`, a pixel format that doesn't exist, ...) and every reader must refuse them. Every other
  file is valid and must be read.

The tests (`lib/png/src/tests.rs`) read every file here: the `x` files must be refused, the rest
read and compared with `tools/png.py`'s reading of the same file, and each interlaced picture
with its non-interlaced twin.
