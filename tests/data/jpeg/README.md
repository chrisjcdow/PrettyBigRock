# Test JPEGs

Made by `make.py` (run `python3 tests/data/jpeg/make.py`; it needs `cjpeg` and `djpeg` from
libjpeg-turbo-progs, here **libjpeg-turbo version 2.1.5 (build 20260406)**), for `lib/jpeg`
(note 0040). The pictures are drawn by the script (gradients, edges, a disc, a little
noise), written as PPM/PGM, and compressed by these exact commands (`X.ppm` is the source,
not kept):

```
cjpeg -quality 10 -sample 1x1 -outfile q10-444.jpg q10-444.ppm
cjpeg -quality 50 -sample 1x1 -outfile q50-444.jpg q50-444.ppm
cjpeg -quality 75 -sample 1x1 -outfile q75-444.jpg q75-444.ppm
cjpeg -quality 95 -sample 1x1 -outfile q95-444.jpg q95-444.ppm
cjpeg -quality 100 -sample 1x1 -outfile q100-444.jpg q100-444.ppm
cjpeg -sample 1x1 -outfile s444.jpg s444.ppm
cjpeg -sample 2x1 -outfile s422.jpg s422.ppm
cjpeg -sample 2x2 -outfile s420.jpg s420.ppm
cjpeg -sample 1x2 -outfile s440.jpg s440.ppm
cjpeg -sample 4x1 -outfile s411.jpg s411.ppm
cjpeg -sample 4x2 -outfile s410.jpg s410.ppm
cjpeg -sample 2x2 -outfile s420-even.jpg s420-even.ppm
cjpeg -sample 2x2,2x1,1x1 -outfile odd-y2x2-cb2x1-cr1x1.jpg odd-y2x2-cb2x1-cr1x1.ppm
cjpeg -sample 1x1,2x2,2x2 -outfile odd-y1x1-c2x2.jpg odd-y1x1-c2x2.ppm
cjpeg -sample 3x1,1x1,1x1 -outfile odd-y3x1.jpg odd-y3x1.ppm
cjpeg -sample 3x2,1x1,1x1 -outfile odd-y3x2.jpg odd-y3x2.ppm
cjpeg -sample 1x4,1x1,1x1 -outfile odd-y1x4.jpg odd-y1x4.ppm
cjpeg -outfile grey.jpg grey.pgm
cjpeg -quality 20 -outfile grey-q20.jpg grey-q20.pgm
cjpeg -sample 2x2 -outfile grey-2x2.jpg grey-2x2.pgm
cjpeg -optimize -outfile optimized.jpg optimized.ppm
cjpeg -progressive -sample 1x1 -outfile progressive-444.jpg progressive-444.ppm
cjpeg -progressive -sample 2x2 -outfile progressive-420.jpg progressive-420.ppm
cjpeg -progressive -sample 2x1 -outfile progressive-422.jpg progressive-422.ppm
cjpeg -progressive -outfile progressive-grey.jpg progressive-grey.pgm
cjpeg -progressive -quality 95 -outfile progressive-q95.jpg progressive-q95.ppm
cjpeg -restart 1 -sample 2x2 -outfile restart-1row-420.jpg restart-1row-420.ppm
cjpeg -restart 3B -sample 1x1 -outfile restart-3blocks-444.jpg restart-3blocks-444.ppm
cjpeg -restart 5B -outfile restart-5blocks-grey.jpg restart-5blocks-grey.pgm
cjpeg -restart 2 -progressive -sample 2x2 -outfile restart-progressive-420.jpg restart-progressive-420.ppm
cjpeg -restart 4B -progressive -sample 1x1 -outfile restart-progressive-444.jpg restart-progressive-444.ppm
cjpeg -outfile size-1x1.jpg size-1x1.ppm
cjpeg -outfile size-1x1-grey.jpg size-1x1-grey.pgm
cjpeg -outfile size-2x3.jpg size-2x3.ppm
cjpeg -outfile size-7x9.jpg size-7x9.ppm
cjpeg -outfile size-8x8.jpg size-8x8.ppm
cjpeg -sample 1x1 -outfile size-8x8-444.jpg size-8x8-444.ppm
cjpeg -outfile size-9x17.jpg size-9x17.ppm
cjpeg -outfile size-16x16.jpg size-16x16.ppm
cjpeg -outfile size-17x33.jpg size-17x33.ppm
cjpeg -progressive -outfile size-33x65-progressive.jpg size-33x65-progressive.ppm
cjpeg -outfile size-3x100.jpg size-3x100.ppm
cjpeg -outfile size-100x3.jpg size-100x3.ppm
cjpeg -quality 60 -outfile size-100x75.jpg size-100x75.ppm
```

The wallpaper photo (`art/wallpapers/table-mountain-from-bloubergstrand.jpg`) is compared too; its expected sums are in `expected.txt`.

`expected.txt` has, for each picture and each scale N (1, 2, 4, 8), the width, height and
CRC-32 of the RGB bytes that `djpeg -dct int -scale 1/N` writes (`refused` where djpeg refuses
the file, as it does for sampling that is not a whole-number ratio). `djpeg`'s defaults are
*fancy* upsampling and (for progressive files) block smoothing, which only acts on pictures
with missing scans; these are the defaults the decoder follows. The tests compare with these
sums, and also run `djpeg` itself when it is installed.

Two more files are made by hand in the tests (EXIF orientation, damaged files): see
`lib/jpeg/src/tests.rs`.
