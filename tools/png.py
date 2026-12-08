#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Christopher Cameron-Dow
"""png: a small, independent PNG reader and test-picture maker.

An independent implementation of the PNG standard (third edition) as docs/design/0040 section 2
uses it, using only the Python standard library (zlib and struct). It is used to test
PrettyBigRock's own `lib/png`, the way tools/rockfs.py tests RockFS. Python's standard library
has zlib but no PNG reader, hence this file.

Usage:
  png.py rgba FILE
      Reads FILE and writes to stdout: width and height (two 32-bit little-endian numbers), then
      width*height*4 bytes of red, green, blue, alpha, 8 bits each (16-bit samples rounded).
      Exits 1, saying why on stderr, if the file isn't a valid PNG (nothing is written).
  png.py read-many FILE...
      The same for many files with one start of Python: for each file, a 32-bit status (0 read,
      1 refused), then, if read, the width, the height and the pixels as above.
  png.py make-many DIR SPEC...
      `make` for many specs, with one start of Python: picture N goes to DIR/N.png, and for each
      the status 0, the width, the height and the pixels are written.
  png.py make COLOUR,DEPTH,INTERLACE,WIDTH,HEIGHT,SEED[,trns] OUT.png
      Writes a random picture of that kind to OUT.png (random filters, several IDAT chunks,
      a few ancillary chunks, `trns` for a tRNS chunk) and writes the pixels it should read as
      to stdout, in the same form as `rgba`.
"""
import random
import struct
import sys
import zlib

SIGNATURE = b'\x89PNG\r\n\x1a\n'
MAX_SIDE = 16384
MAX_PIXELS = 64 * 1024 * 1024
ADAM7 = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)]
CHANNELS = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}
DEPTHS = {0: (1, 2, 4, 8, 16), 2: (8, 16), 3: (1, 2, 4, 8), 4: (8, 16), 6: (8, 16)}


class PngError(Exception):
    pass


def passes(width, height, interlace):
    """(x0, y0, dx, dy, pass width, pass height) for each pass with pixels in it."""
    out = []
    for (x0, y0, dx, dy) in (ADAM7 if interlace else [(0, 0, 1, 1)]):
        pw = -(-max(width - x0, 0) // dx)
        ph = -(-max(height - y0, 0) // dy)
        if pw > 0 and ph > 0:
            out.append((x0, y0, dx, dy, pw, ph))
    return out


def to8(v, depth):
    """A sample of `depth` bits as 8 bits: 16 bits rounded, fewer stretched to 0..255."""
    if depth == 16:
        return (v * 255 + 32767) // 65535
    return v * 255 // ((1 << depth) - 1)


def rgba(colour, depth, s, palette, trns):
    """The (r, g, b, a) of one pixel from its samples `s` (tuples of ints)."""
    if colour == 0:
        g = to8(s[0], depth)
        return (g, g, g, 0 if trns is not None and s[0] == trns[0] else 255)
    if colour == 2:
        a = 0 if trns is not None and tuple(s) == tuple(trns) else 255
        return (to8(s[0], depth), to8(s[1], depth), to8(s[2], depth), a)
    if colour == 3:
        if s[0] >= len(palette):
            raise PngError('palette index out of range')
        r, g, b = palette[s[0]]
        a = trns[s[0]] if trns is not None and s[0] < len(trns) else 255
        return (r, g, b, a)
    if colour == 4:
        g = to8(s[0], depth)
        return (g, g, g, to8(s[1], depth))
    return (to8(s[0], depth), to8(s[1], depth), to8(s[2], depth), to8(s[3], depth))


def unpack(row, count, depth):
    """`count` samples from a row's bytes."""
    if depth == 8:
        return list(row[:count])
    if depth == 16:
        return list(struct.unpack('>%dH' % count, row[:2 * count]))
    out = []
    mask = (1 << depth) - 1
    for i in range(count):
        bit = i * depth
        out.append((row[bit // 8] >> (8 - depth - bit % 8)) & mask)
    return out


def pack(samples, depth):
    if depth == 8:
        return bytes(samples)
    if depth == 16:
        return struct.pack('>%dH' % len(samples), *samples)
    out = bytearray((len(samples) * depth + 7) // 8)
    for i, v in enumerate(samples):
        bit = i * depth
        out[bit // 8] |= v << (8 - depth - bit % 8)
    return bytes(out)


def paeth(a, b, c):
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    return b if pb <= pc else c


def unfilter(data, rows, row_bytes, bpp):
    """The rows of one pass (a list of bytearrays) from `data`, filters undone."""
    out = []
    prior = bytearray(row_bytes)
    at = 0
    for _ in range(rows):
        ft = data[at]
        row = bytearray(data[at + 1:at + 1 + row_bytes])
        at += 1 + row_bytes
        if ft > 4:
            raise PngError('bad filter type')
        for i in range(row_bytes):
            a = row[i - bpp] if i >= bpp else 0
            b = prior[i]
            c = prior[i - bpp] if i >= bpp else 0
            if ft == 1:
                row[i] = (row[i] + a) & 255
            elif ft == 2:
                row[i] = (row[i] + b) & 255
            elif ft == 3:
                row[i] = (row[i] + (a + b) // 2) & 255
            elif ft == 4:
                row[i] = (row[i] + paeth(a, b, c)) & 255
        out.append(row)
        prior = row
    return out


def read(data):
    """(width, height, RGBA bytes) of a PNG file's bytes, or PngError."""
    if data[:8] != SIGNATURE:
        raise PngError('not a PNG')
    pos = 8
    header = None
    palette = None
    trns = None
    idat = []
    idat_over = False
    ended = False
    first = True
    while True:
        if pos + 8 > len(data):
            raise PngError('truncated')
        length, kind = struct.unpack('>I4s', data[pos:pos + 8])
        if length > 0x7FFFFFFF or not kind.isalpha() or not kind.isascii():
            raise PngError('bad chunk')
        body = data[pos + 8:pos + 8 + length]
        crc = data[pos + 8 + length:pos + 12 + length]
        if len(body) != length or len(crc) != 4:
            raise PngError('truncated')
        if struct.unpack('>I', crc)[0] != zlib.crc32(kind + body):
            raise PngError('bad checksum')
        pos += 12 + length
        if first and kind != b'IHDR':
            raise PngError('IHDR is not first')
        if kind != b'IDAT' and idat:
            idat_over = True
        if kind == b'IHDR':
            if not first or len(body) != 13:
                raise PngError('bad header')
            w, h, depth, colour, comp, filt, inter = struct.unpack('>IIBBBBB', body)
            if w == 0 or h == 0 or w > 0x7FFFFFFF or h > 0x7FFFFFFF:
                raise PngError('bad header')
            if colour not in DEPTHS or depth not in DEPTHS[colour] or comp or filt or inter > 1:
                raise PngError('bad header')
            if w > MAX_SIDE or h > MAX_SIDE or w * h > MAX_PIXELS:
                raise PngError('too big')
            header = (w, h, depth, colour, inter)
            first = False
            continue
        w, h, depth, colour, inter = header
        if kind == b'PLTE':
            if palette is not None or trns is not None or idat:
                raise PngError('PLTE out of place')
            n = len(body) // 3
            limit = (1 << depth) if colour == 3 else 256
            if colour in (0, 4) or len(body) % 3 or n == 0 or n > limit:
                raise PngError('bad palette')
            if colour == 3:
                palette = [tuple(body[3 * i:3 * i + 3]) for i in range(n)]
        elif kind == b'tRNS':
            if trns is not None or idat:
                raise PngError('tRNS out of place')
            mask = (1 << depth) - 1
            if colour == 0 and len(body) == 2:
                trns = (struct.unpack('>H', body)[0] & mask,)
            elif colour == 2 and len(body) == 6:
                trns = tuple(v & mask for v in struct.unpack('>3H', body))
            elif colour == 3 and palette is not None and len(body) <= len(palette):
                trns = list(body)
            else:
                raise PngError('bad tRNS')
        elif kind == b'IDAT':
            if idat_over:
                raise PngError('IDAT not together')
            idat.append(body)
        elif kind == b'IEND':
            if body:
                raise PngError('bad IEND')
            ended = True
            break
        elif kind[0] & 0x20 == 0:
            raise PngError('unknown critical chunk')
    if not idat:
        raise PngError('no IDAT')
    if colour == 3 and palette is None:
        raise PngError('no palette')
    d = zlib.decompressobj()
    try:
        raw = d.decompress(b''.join(idat))
    except zlib.error as e:
        raise PngError('bad data: %s' % e)
    if not d.eof:
        raise PngError('bad data: truncated')
    ch = CHANNELS[colour]
    bpp = (ch * depth + 7) // 8
    expected = sum((((pw * ch * depth + 7) // 8) + 1) * ph for (_, _, _, _, pw, ph) in passes(w, h, inter))
    if len(raw) != expected:
        raise PngError('wrong amount of picture data')
    out = bytearray(w * h * 4)
    at = 0
    for (x0, y0, dx, dy, pw, ph) in passes(w, h, inter):
        row_bytes = (pw * ch * depth + 7) // 8
        rows = unfilter(raw[at:at + (row_bytes + 1) * ph], ph, row_bytes, bpp)
        at += (row_bytes + 1) * ph
        for y, row in enumerate(rows):
            samples = unpack(row, pw * ch, depth)
            for x in range(pw):
                px = rgba(colour, depth, samples[x * ch:(x + 1) * ch], palette, trns)
                o = ((y0 + y * dy) * w + x0 + x * dx) * 4
                out[o:o + 4] = bytes(px)
    return w, h, bytes(out)


def chunk(kind, body):
    return struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind + body))


def filter_row(ft, row, prior, bpp):
    out = bytearray(len(row))
    for i in range(len(row)):
        a = row[i - bpp] if i >= bpp else 0
        b = prior[i]
        c = prior[i - bpp] if i >= bpp else 0
        pred = (0, a, b, (a + b) // 2, paeth(a, b, c))[ft]
        out[i] = (row[i] - pred) & 255
    return bytes(out)


def make(spec):
    """(PNG bytes, width, height, expected RGBA) for a spec string."""
    parts = spec.split(',')
    colour, depth, inter, w, h, seed = (int(p) for p in parts[:6])
    want_trns = len(parts) > 6 and parts[6] == 'trns'
    rng = random.Random(seed)
    ch = CHANNELS[colour]
    bpp = (ch * depth + 7) // 8
    palette = None
    if colour == 3:
        palette = [tuple(rng.randrange(256) for _ in range(3)) for _ in range(rng.randint(1, 1 << depth))]
    top = (1 << depth) if colour != 3 else len(palette)
    # Few distinct values for small depths and tRNS to have something to match.
    samples = [[tuple(rng.randrange(top) for _ in range(ch)) for _ in range(w)] for _ in range(h)]
    trns = None
    trns_bytes = None
    if want_trns and colour in (0, 2, 3):
        if colour == 3:
            trns = [rng.randrange(256) for _ in range(rng.randint(0, len(palette)))]
            trns_bytes = bytes(trns)
        else:
            pick = samples[rng.randrange(h)][rng.randrange(w)]
            trns = tuple(pick)
            trns_bytes = b''.join(struct.pack('>H', v) for v in pick)
    expected = bytearray()
    for y in range(h):
        for x in range(w):
            expected += bytes(rgba(colour, depth, samples[y][x], palette, trns))
    raw = bytearray()
    for (x0, y0, dx, dy, pw, ph) in passes(w, h, inter):
        prior = bytes((pw * ch * depth + 7) // 8)
        for y in range(ph):
            flat = [v for x in range(pw) for v in samples[y0 + y * dy][x0 + x * dx]]
            row = pack(flat, depth)
            ft = rng.randrange(5)
            raw.append(ft)
            raw += filter_row(ft, row, prior, bpp)
            prior = row
    squeezed = zlib.compress(bytes(raw), rng.choice([0, 1, 6, 9]))
    out = bytearray(SIGNATURE)
    out += chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, depth, colour, 0, 0, inter))
    out += chunk(b'tEXt', b'Comment\0made by tools/png.py')
    if palette is not None:
        out += chunk(b'PLTE', b''.join(bytes(p) for p in palette))
    elif colour in (2, 6) and rng.random() < 0.3:
        out += chunk(b'PLTE', bytes(rng.randrange(256) for _ in range(3 * rng.randint(1, 8))))
    if trns_bytes is not None:
        out += chunk(b'tRNS', trns_bytes)
    out += chunk(b'prVt', b'private ancillary data')
    at = 0
    while True:
        n = rng.choice([1, 7, 100, 4096, 1 << 20])
        out += chunk(b'IDAT', squeezed[at:at + n])
        at += n
        if at >= len(squeezed):
            break
    out += chunk(b'tIME', struct.pack('>HBBBBB', 2026, 12, 8, 9, 30, 0))
    out += chunk(b'IEND', b'')
    return bytes(out), w, h, bytes(expected)


def main(argv):
    if len(argv) == 3 and argv[1] == 'rgba':
        try:
            with open(argv[2], 'rb') as f:
                w, h, pixels = read(f.read())
        except PngError as e:
            print('png.py: %s: %s' % (argv[2], e), file=sys.stderr)
            return 1
        sys.stdout.buffer.write(struct.pack('<II', w, h) + pixels)
        return 0
    if len(argv) >= 2 and argv[1] == 'read-many':
        out = sys.stdout.buffer
        for path in argv[2:]:
            try:
                with open(path, 'rb') as f:
                    w, h, pixels = read(f.read())
                out.write(struct.pack('<III', 0, w, h) + pixels)
            except PngError:
                out.write(struct.pack('<I', 1))
        return 0
    if len(argv) >= 3 and argv[1] == 'make-many':
        out = sys.stdout.buffer
        for n, spec in enumerate(argv[3:]):
            png, w, h, expected = make(spec)
            with open('%s/%d.png' % (argv[2], n), 'wb') as f:
                f.write(png)
            out.write(struct.pack('<III', 0, w, h) + expected)
        return 0
    if len(argv) == 4 and argv[1] == 'make':
        png, w, h, expected = make(argv[2])
        with open(argv[3], 'wb') as f:
            f.write(png)
        sys.stdout.buffer.write(struct.pack('<II', w, h) + expected)
        return 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == '__main__':
    sys.exit(main(sys.argv))
