#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Christopher Cameron-Dow
"""Makes the test JPEGs in this folder, and expected.txt, with libjpeg-turbo's cjpeg and djpeg.

Run it from anywhere:  python3 tests/data/jpeg/make.py
It needs `cjpeg` and `djpeg` (Ubuntu: libjpeg-turbo-progs). The pictures it makes from
nothing (a fixed formula and a fixed random sequence), so the files are the same every time
on the same cjpeg version. It also writes README.md, listing the exact commands.
"""
import os, subprocess, sys, zlib, shutil

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, '..', '..', '..'))
PHOTO = 'art/wallpapers/table-mountain-from-bloubergstrand.jpg'


def picture(w, h, grey, seed):
    """A w by h picture with smooth parts, hard edges and a little noise, as P6/P5 bytes."""
    s = seed * 2654435761 & 0xFFFFFFFF

    def rnd():
        nonlocal s
        s = (s * 1664525 + 1013904223) & 0xFFFFFFFF
        return (s >> 24) & 255
    out = bytearray()
    for y in range(h):
        for x in range(w):
            r = (x * 255 // max(w - 1, 1) + rnd() // 16) & 255
            g = (y * 255 // max(h - 1, 1) + rnd() // 16) & 255
            b = ((x + y) * 3 + rnd() // 8) & 255
            if (x // 7 + y // 5) % 4 == 0:
                r, g, b = 255 - r, b, g
            if (x - w // 2) ** 2 + (y - h // 2) ** 2 < (min(w, h) // 3) ** 2:
                r, g, b = 250, 20, 30
            if grey:
                out.append((r * 3 + g * 6 + b) // 10)
            else:
                out += bytes((r, g, b))
    return (b'P5' if grey else b'P6') + b'\n%d %d\n255\n' % (w, h) + bytes(out)


def sh(args, **kw):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE, **kw).stdout


# (name, width, height, grey, cjpeg options)
CASES = []


def add(name, w, h, opts, grey=False):
    CASES.append((name, w, h, grey, opts))


for q in (10, 50, 75, 95, 100):
    add('q%d-444' % q, 48, 40, ['-quality', str(q), '-sample', '1x1'])
add('s444', 61, 45, ['-sample', '1x1'])
add('s422', 61, 45, ['-sample', '2x1'])
add('s420', 61, 45, ['-sample', '2x2'])
add('s440', 61, 45, ['-sample', '1x2'])
add('s411', 61, 45, ['-sample', '4x1'])
add('s410', 61, 45, ['-sample', '4x2'])
add('s420-even', 64, 48, ['-sample', '2x2'])
add('odd-y2x2-cb2x1-cr1x1', 61, 45, ['-sample', '2x2,2x1,1x1'])
add('odd-y1x1-c2x2', 61, 45, ['-sample', '1x1,2x2,2x2'])
add('odd-y3x1', 61, 45, ['-sample', '3x1,1x1,1x1'])
add('odd-y3x2', 61, 45, ['-sample', '3x2,1x1,1x1'])
add('odd-y1x4', 61, 45, ['-sample', '1x4,1x1,1x1'])
add('grey', 61, 45, [], grey=True)
add('grey-q20', 61, 45, ['-quality', '20'], grey=True)
add('grey-2x2', 61, 45, ['-sample', '2x2'], grey=True)
add('optimized', 61, 45, ['-optimize'])
add('progressive-444', 61, 45, ['-progressive', '-sample', '1x1'])
add('progressive-420', 61, 45, ['-progressive', '-sample', '2x2'])
add('progressive-422', 61, 45, ['-progressive', '-sample', '2x1'])
add('progressive-grey', 61, 45, ['-progressive'], grey=True)
add('progressive-q95', 61, 45, ['-progressive', '-quality', '95'])
add('restart-1row-420', 61, 45, ['-restart', '1', '-sample', '2x2'])
add('restart-3blocks-444', 61, 45, ['-restart', '3B', '-sample', '1x1'])
add('restart-5blocks-grey', 61, 45, ['-restart', '5B'], grey=True)
add('restart-progressive-420', 61, 45, ['-restart', '2', '-progressive', '-sample', '2x2'])
add('restart-progressive-444', 61, 45, ['-restart', '4B', '-progressive', '-sample', '1x1'])
add('size-1x1', 1, 1, [])
add('size-1x1-grey', 1, 1, [], grey=True)
add('size-2x3', 2, 3, [])
add('size-7x9', 7, 9, [])
add('size-8x8', 8, 8, [])
add('size-8x8-444', 8, 8, ['-sample', '1x1'])
add('size-9x17', 9, 17, [])
add('size-16x16', 16, 16, [])
add('size-17x33', 17, 33, [])
add('size-33x65-progressive', 33, 65, ['-progressive'])
add('size-3x100', 3, 100, [])
add('size-100x3', 100, 3, [])
add('size-100x75', 100, 75, ['-quality', '60'])

SCALES = (1, 2, 4, 8)


def ppm_crc(data):
    """CRC-32 and size of the RGB bytes of a P5/P6 file (grey is turned into RGB)."""
    kind = data[:2]
    parts = data.split(None, 4)
    w, h = int(parts[1]), int(parts[2])
    pix = data[len(data) - w * h * (3 if kind == b'P6' else 1):]
    if kind == b'P5':
        pix = bytes(v for p in pix for v in (p, p, p))
    return w, h, zlib.crc32(pix)


def main():
    for tool in ('cjpeg', 'djpeg'):
        if not shutil.which(tool):
            sys.exit('%s not found (install libjpeg-turbo-progs)' % tool)
    version = subprocess.run(['djpeg', '-version'], stderr=subprocess.PIPE).stderr.decode().strip()
    readme = ['# Test JPEGs\n',
              'Made by `make.py` (run `python3 tests/data/jpeg/make.py`; it needs `cjpeg` and `djpeg` from',
              'libjpeg-turbo-progs, here **%s**), for `lib/jpeg`' % version,
              '(note 0040). The pictures are drawn by the script (gradients, edges, a disc, a little',
              'noise), written as PPM/PGM, and compressed by these exact commands (`X.ppm` is the source,',
              'not kept):\n', '```']
    expected = ['# name scale width height crc32-of-RGB-from-"djpeg -dct int -scale 1/N -ppm"',
                '# (grey pictures: the grey value three times; generated by make.py)']
    for name, w, h, grey, opts in CASES:
        src = picture(w, h, grey, len(name))
        out = os.path.join(HERE, name + '.jpg')
        cmd = ['cjpeg'] + opts + ['-outfile', name + '.jpg', name + ('.pgm' if grey else '.ppm')]
        readme.append(' '.join(cmd))
        subprocess.run(['cjpeg'] + opts + ['-outfile', out], input=src, check=True)
        for n in SCALES:
            r = subprocess.run(['djpeg', '-dct', 'int', '-scale', '1/%d' % n, '-ppm' if not grey else '-pnm', out],
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            if r.returncode != 0:
                expected.append('%s %d refused' % (name, n))
                continue
            cw, ch, crc = ppm_crc(r.stdout)
            expected.append('%s %d %d %d %08x' % (name, n, cw, ch, crc))
    readme += ['```\n', 'The wallpaper photo (`%s`) is compared too; its expected sums are in `expected.txt`.' % PHOTO,
               '', '`expected.txt` has, for each picture and each scale N (1, 2, 4, 8), the width, height and',
               'CRC-32 of the RGB bytes that `djpeg -dct int -scale 1/N` writes (`refused` where djpeg refuses',
               'the file, as it does for sampling that is not a whole-number ratio). `djpeg`\'s defaults are',
               '*fancy* upsampling and (for progressive files) block smoothing, which only acts on pictures',
               'with missing scans; these are the defaults the decoder follows. The tests compare with these',
               'sums, and also run `djpeg` itself when it is installed.',
               '', 'Two more files are made by hand in the tests (EXIF orientation, damaged files): see',
               '`lib/jpeg/src/tests.rs`.', '']
    photo = os.path.join(ROOT, PHOTO)
    for n in SCALES:
        r = subprocess.run(['djpeg', '-dct', 'int', '-scale', '1/%d' % n, '-ppm', photo],
                           stdout=subprocess.PIPE, check=True)
        cw, ch, crc = ppm_crc(r.stdout)
        expected.append('PHOTO %d %d %d %08x' % (n, cw, ch, crc))
    open(os.path.join(HERE, 'expected.txt'), 'w').write('\n'.join(expected) + '\n')
    open(os.path.join(HERE, 'README.md'), 'w').write('\n'.join(readme))


main()
