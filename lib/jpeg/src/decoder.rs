// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The decoder proper: the file's segments, then its scans.
//!
//! A JPEG file is a list of *segments*, each starting with a marker (`0xFF` and a code byte)
//! and, for most, a 16-bit length. First the *tables* (quantisation steps, Huffman codes,
//! restart interval), then the *frame* header (size, components and their sampling), then one
//! or more *scans*, each a header and the compressed data of some or all of the picture.
//!
//! - **Baseline** (sequential) files have one scan per picture (or one per component): every
//!   block's 64 frequencies come in full, one block after another. Each block is turned into
//!   pixels as soon as it is read, so no memory is spent keeping frequencies.
//! - **Progressive** files send the picture in several passes: first the DC (the average of
//!   each block), then parts of the AC (finer detail) from the coarsest bits to the finest,
//!   each pass improving what is known. All the blocks' frequencies must be kept until the
//!   last pass, which costs memory, so that is counted against the caller's budget first.
//!
//! **Every number from the file is checked before it is used** (note 0002): sizes against the
//! limits, the memory the picture needs against the caller's budget (before anything is
//! allocated), lengths against what remains of the file, the number of scans against a limit,
//! and the Huffman and restart structure as the data is read. A file that breaks a rule, or
//! ends too soon, is refused with an [`Error`], never decoded into a guess.

use crate::bits::{BitReader, Huff};
use crate::idct::idct;
use crate::output::{Colour, PlaneView, Upsample, render};
use crate::{Error, Info, MAX_PIXELS, MAX_SIDE, Options, Picture, exif};
use alloc::vec;
use alloc::vec::Vec;

/// The most scans one file may have. Real progressive files have 5 to 40; each scan can cost
/// a pass over the whole picture, so a file may not have thousands.
const MAX_SCANS: u32 = 256;

/// Where in a block (as 0..64, zig-zag order) each coefficient goes in natural order.
/// The zig-zag order visits low frequencies first, which is the order they are stored in.
const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// One colour component of the frame.
struct Comp {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    /// Blocks across and down that really belong to the picture (single-component scans
    /// cover just these), and including padding to whole MCUs (interleaved scans cover these).
    bw: usize,
    bh: usize,
    pw: usize,
    ph: usize,
    /// Pixels per block side after scaling: 8, 4, 2 or 1.
    ssize: usize,
    /// The real size of the plane in samples.
    down_w: usize,
    down_h: usize,
    quant: Option<[u16; 64]>,
    covered: bool,
    plane: Vec<u8>,
    coefs: Vec<i16>,
}

struct Frame {
    width: u32,
    height: u32,
    progressive: bool,
    comps: Vec<Comp>,
    hmax: usize,
    vmax: usize,
    mcus_x: usize,
    mcus_y: usize,
    /// 8 divided by the scale's denominator.
    min_size: usize,
    out_w: usize,
    out_h: usize,
}

struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    opts: Options,
    quant: [Option<[u16; 64]>; 4],
    dc: [Option<Huff>; 4],
    ac: [Option<Huff>; 4],
    restart: usize,
    frame: Option<Frame>,
    jfif: bool,
    adobe: Option<u8>,
    orientation: Option<u8>,
    scans: u32,
}

/// The 16-bit big-endian number at `at` in `b` (the caller has checked `b` is long enough).
fn be16(b: &[u8], at: usize) -> usize {
    (usize::from(b[at]) << 8) | usize::from(b[at + 1])
}

/// Reads only the headers.
pub(crate) fn info(data: &[u8]) -> Result<Info, Error> {
    let mut d = Decoder::new(data, Options::new(crate::Scale::Full, 0));
    d.run(false)?;
    d.info()
}

/// Decodes a picture.
pub(crate) fn decode(data: &[u8], opts: Options) -> Result<Picture, Error> {
    let mut d = Decoder::new(data, opts);
    d.run(true)?;
    d.finish()
}

impl<'a> Decoder<'a> {
    fn new(data: &'a [u8], opts: Options) -> Decoder<'a> {
        Decoder {
            data,
            pos: 0,
            opts,
            quant: [None; 4],
            dc: [None, None, None, None],
            ac: [None, None, None, None],
            restart: 0,
            frame: None,
            jfif: false,
            adobe: None,
            orientation: None,
            scans: 0,
        }
    }

    fn info(&self) -> Result<Info, Error> {
        let f = self.frame.as_ref().ok_or(Error::Corrupt("no frame header before the data"))?;
        Ok(Info {
            width: f.width,
            height: f.height,
            components: f.comps.len() as u8,
            progressive: f.progressive,
            orientation: self.orientation.unwrap_or(1),
        })
    }

    /// The next marker's code, or `None` at the end of the file. Bytes that aren't a marker
    /// (garbage between segments) are skipped, as other decoders do.
    fn next_marker(&mut self) -> Option<u8> {
        let d = self.data;
        let mut p = self.pos;
        loop {
            while p < d.len() && d[p] != 0xFF {
                p += 1;
            }
            while p < d.len() && d[p] == 0xFF {
                p += 1;
            }
            if p >= d.len() {
                self.pos = d.len();
                return None;
            }
            if d[p] != 0 {
                self.pos = p + 1;
                return Some(d[p]);
            }
        }
    }

    fn run(&mut self, decode: bool) -> Result<(), Error> {
        if self.data.len() < 2 || self.data[..2] != [0xFF, 0xD8] {
            return Err(Error::NotAJpeg);
        }
        self.pos = 2;
        loop {
            let Some(m) = self.next_marker() else {
                // No end marker: fine if the picture is complete, which `finish` checks.
                return if self.scans > 0 && decode { Ok(()) } else { Err(Error::CutShort) };
            };
            match m {
                0xD9 => {
                    return if self.frame.is_some() && (self.scans > 0 || !decode) {
                        Ok(())
                    } else {
                        Err(Error::Corrupt("the picture has no data"))
                    };
                }
                0x01 | 0xD0..=0xD7 => continue,
                0xD8 => return Err(Error::Corrupt("a second start-of-image marker")),
                _ => {}
            }
            // Every other marker has a length.
            if self.pos + 2 > self.data.len() {
                return Err(Error::CutShort);
            }
            let len = be16(self.data, self.pos);
            if len < 2 {
                return Err(Error::Corrupt("a segment is shorter than its own length"));
            }
            if self.pos + len > self.data.len() {
                return Err(Error::CutShort);
            }
            let seg: &'a [u8] = &self.data[self.pos + 2..self.pos + len];
            self.pos += len;
            match m {
                0xC0..=0xC2 => self.sof(m, seg, decode)?,
                0xC3 => return Err(Error::Unsupported("lossless JPEG")),
                0xC5..=0xC7 | 0xCD..=0xCF => return Err(Error::Unsupported("hierarchical JPEG")),
                0xC9..=0xCC => return Err(Error::Unsupported("arithmetic coding")),
                0xC4 => self.dht(seg)?,
                0xDB => self.dqt(seg)?,
                0xDD => {
                    if seg.len() != 2 {
                        return Err(Error::Corrupt("a bad restart interval segment"));
                    }
                    self.restart = be16(seg, 0);
                }
                0xDC => return Err(Error::Unsupported("a picture whose height comes later")),
                0xE0 => {
                    if seg.starts_with(b"JFIF\0") {
                        self.jfif = true;
                    }
                }
                0xE1 => {
                    if self.orientation.is_none() {
                        self.orientation = exif::orientation(seg);
                    }
                }
                0xEE => {
                    if seg.len() >= 12 && seg.starts_with(b"Adobe") {
                        self.adobe = Some(seg[11]);
                    }
                }
                0xDA => {
                    if !decode {
                        // Everything the headers hold has been read.
                        return if self.frame.is_some() {
                            Ok(())
                        } else {
                            Err(Error::Corrupt("data before the frame header"))
                        };
                    }
                    self.sos(seg)?;
                }
                _ => {}
            }
        }
    }

    fn sof(&mut self, m: u8, seg: &[u8], decode: bool) -> Result<(), Error> {
        if self.frame.is_some() {
            return Err(Error::Corrupt("a second frame header"));
        }
        if seg.len() < 6 {
            return Err(Error::Corrupt("a bad frame header"));
        }
        if seg[0] != 8 {
            return Err(Error::Unsupported(if seg[0] == 12 {
                "12-bit samples"
            } else {
                "samples that are not 8 bits"
            }));
        }
        let height = be16(seg, 1) as u32;
        let width = be16(seg, 3) as u32;
        let n = usize::from(seg[5]);
        if seg.len() != 6 + 3 * n {
            return Err(Error::Corrupt("a bad frame header"));
        }
        match n {
            1 | 3 => {}
            4 => return Err(Error::Unsupported("four-component (CMYK) pictures")),
            _ => return Err(Error::Unsupported("pictures that are not grey or colour")),
        }
        if width == 0 || height == 0 {
            return Err(Error::Corrupt("the picture has no size"));
        }
        if width > MAX_SIDE
            || height > MAX_SIDE
            || u64::from(width) * u64::from(height) > MAX_PIXELS
        {
            return Err(Error::TooBig);
        }
        let mut comps: Vec<Comp> = Vec::new();
        for i in 0..n {
            let c = &seg[6 + 3 * i..9 + 3 * i];
            let (h, v) = (usize::from(c[1] >> 4), usize::from(c[1] & 15));
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) || c[2] > 3 {
                return Err(Error::Corrupt("a bad sampling factor or table number"));
            }
            if comps.iter().any(|o| o.id == c[0]) {
                return Err(Error::Corrupt("two components with the same number"));
            }
            comps.push(Comp {
                id: c[0],
                h,
                v,
                tq: usize::from(c[2]),
                bw: 0,
                bh: 0,
                pw: 0,
                ph: 0,
                ssize: 8,
                down_w: 0,
                down_h: 0,
                quant: None,
                covered: false,
                plane: Vec::new(),
                coefs: Vec::new(),
            });
        }
        let hmax = comps.iter().map(|c| c.h).max().unwrap_or(1);
        let vmax = comps.iter().map(|c| c.v).max().unwrap_or(1);
        let (w, h) = (width as usize, height as usize);
        let mcus_x = w.div_ceil(8 * hmax);
        let mcus_y = h.div_ceil(8 * vmax);
        let denom = self.opts.scale.denominator();
        let min_size = 8 / denom;
        // Each chroma component is decoded at a bigger block size when that makes it the
        // output's size without upsampling (what the IJG library does too).
        for c in &mut comps {
            let mut s = min_size;
            while s < 8
                && (hmax * min_size).is_multiple_of(c.h * s * 2)
                && (vmax * min_size).is_multiple_of(c.v * s * 2)
            {
                s *= 2;
            }
            c.ssize = s;
            c.bw = (w * c.h).div_ceil(hmax * 8);
            c.bh = (h * c.v).div_ceil(vmax * 8);
            c.pw = mcus_x * c.h;
            c.ph = mcus_y * c.v;
            c.down_w = (w * c.h * s).div_ceil(hmax * 8);
            c.down_h = (h * c.v * s).div_ceil(vmax * 8);
        }
        let progressive = m == 0xC2;
        let out_w = w.div_ceil(denom);
        let out_h = h.div_ceil(denom);
        let mut frame = Frame {
            width,
            height,
            progressive,
            comps,
            hmax,
            vmax,
            mcus_x,
            mcus_y,
            min_size,
            out_w,
            out_h,
        };
        if decode {
            // The memory it will take, counted before any is asked for: the planes (padded
            // to whole blocks), the frequencies of a progressive file, and the result.
            let mut need = out_w as u64 * out_h as u64 * 4;
            for c in &frame.comps {
                let blocks = c.pw as u64 * c.ph as u64;
                need += blocks * (c.ssize * c.ssize) as u64;
                if progressive {
                    need += blocks * 128;
                }
            }
            if need > self.opts.max_bytes {
                return Err(Error::OverBudget { needed: need });
            }
            for c in &mut frame.comps {
                c.plane = vec![0u8; c.pw * c.ph * c.ssize * c.ssize];
                if progressive {
                    c.coefs = vec![0i16; c.pw * c.ph * 64];
                }
            }
        }
        self.frame = Some(frame);
        Ok(())
    }

    fn dht(&mut self, mut seg: &[u8]) -> Result<(), Error> {
        while !seg.is_empty() {
            if seg.len() < 17 {
                return Err(Error::Corrupt("a bad Huffman table segment"));
            }
            let (class, id) = (seg[0] >> 4, usize::from(seg[0] & 15));
            if class > 1 || id > 3 {
                return Err(Error::Corrupt("a bad Huffman table number"));
            }
            let counts: [u8; 16] = seg[1..17].try_into().map_err(|_| Error::CutShort)?;
            let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
            if seg.len() < 17 + total {
                return Err(Error::Corrupt("a Huffman table is cut short"));
            }
            let table = Huff::new(&counts, &seg[17..17 + total])?;
            if class == 0 {
                self.dc[id] = Some(table);
            } else {
                self.ac[id] = Some(table);
            }
            seg = &seg[17 + total..];
        }
        Ok(())
    }

    fn dqt(&mut self, mut seg: &[u8]) -> Result<(), Error> {
        while !seg.is_empty() {
            let (prec, id) = (seg[0] >> 4, usize::from(seg[0] & 15));
            let size = if prec == 0 { 64 } else { 128 };
            if prec > 1 || id > 3 || seg.len() < 1 + size {
                return Err(Error::Corrupt("a bad quantisation table"));
            }
            let mut t = [0u16; 64];
            for k in 0..64 {
                let v = if prec == 0 { u16::from(seg[1 + k]) } else { be16(seg, 1 + 2 * k) as u16 };
                t[usize::from(ZIGZAG[k])] = v;
            }
            self.quant[id] = Some(t);
            seg = &seg[1 + size..];
        }
        Ok(())
    }

    // The scan's component numbers index several small parallel arrays; plain indexes read
    // best here.
    #[allow(clippy::needless_range_loop)]
    fn sos(&mut self, seg: &[u8]) -> Result<(), Error> {
        let Some(frame) = self.frame.as_mut() else {
            return Err(Error::Corrupt("data before the frame header"));
        };
        if seg.is_empty() {
            return Err(Error::Corrupt("a bad scan header"));
        }
        let n = usize::from(seg[0]);
        if n == 0 || n > frame.comps.len() || seg.len() != 4 + 2 * n {
            return Err(Error::Corrupt("a bad scan header"));
        }
        let mut idx = [0usize; 3];
        let mut dct = [0usize; 3];
        let mut act = [0usize; 3];
        let mut blocks_per_mcu = 0;
        for i in 0..n {
            let (cs, t) = (seg[1 + 2 * i], seg[2 + 2 * i]);
            let ci = frame
                .comps
                .iter()
                .position(|c| c.id == cs)
                .ok_or(Error::Corrupt("a scan names a component that isn't there"))?;
            if idx[..i].contains(&ci) {
                return Err(Error::Corrupt("a scan names a component twice"));
            }
            if t >> 4 > 3 || t & 15 > 3 {
                return Err(Error::Corrupt("a bad Huffman table number"));
            }
            idx[i] = ci;
            dct[i] = usize::from(t >> 4);
            act[i] = usize::from(t & 15);
            blocks_per_mcu += frame.comps[ci].h * frame.comps[ci].v;
        }
        if n > 1 && blocks_per_mcu > 10 {
            return Err(Error::Corrupt("a scan unit has more than 10 blocks"));
        }
        let (ss, se) = (usize::from(seg[1 + 2 * n]), usize::from(seg[2 + 2 * n]));
        let (ah, al) = (u32::from(seg[3 + 2 * n] >> 4), u32::from(seg[3 + 2 * n] & 15));
        let mode = if !frame.progressive {
            Mode::Baseline
        } else {
            if al > 13 || ah > 13 || (ah != 0 && ah != al + 1) {
                return Err(Error::Corrupt("bad successive approximation numbers"));
            }
            if ss == 0 {
                if se != 0 {
                    return Err(Error::Corrupt("a bad spectral selection"));
                }
                if ah == 0 { Mode::DcFirst } else { Mode::DcRefine }
            } else {
                if n != 1 || se < ss || se > 63 {
                    return Err(Error::Corrupt("a bad spectral selection"));
                }
                if ah == 0 { Mode::AcFirst } else { Mode::AcRefine }
            }
        };
        self.scans += 1;
        if self.scans > MAX_SCANS {
            return Err(Error::Unsupported("a picture with too many scans"));
        }
        // Latch each component's quantisation table at its first scan, and take the Huffman
        // tables as they are now (a later segment may replace them).
        let mut ctx = ScanCtx {
            r: BitReader::new(self.data, self.pos),
            dc: [None, None, None],
            ac: [None, None, None],
            pred: [0; 3],
            eobrun: 0,
            ss,
            se,
            al,
        };
        for i in 0..n {
            let c = &mut frame.comps[idx[i]];
            if c.quant.is_none() {
                c.quant =
                    Some(self.quant[c.tq].ok_or(Error::Corrupt("a missing quantisation table"))?);
            }
            let need_dc = matches!(mode, Mode::Baseline | Mode::DcFirst);
            let need_ac = matches!(mode, Mode::Baseline | Mode::AcFirst | Mode::AcRefine);
            if need_dc {
                let t = self.dc[dct[i]].clone().ok_or(Error::Corrupt("a missing Huffman table"))?;
                if !t.all_below_16() {
                    return Err(Error::Corrupt("a DC Huffman table with sizes over 15"));
                }
                ctx.dc[i] = Some(t);
            }
            if need_ac {
                ctx.ac[i] =
                    Some(self.ac[act[i]].clone().ok_or(Error::Corrupt("a missing Huffman table"))?);
            }
            c.covered = true;
        }
        let (mcus_x, mcus_y) = if n == 1 {
            (frame.comps[idx[0]].bw, frame.comps[idx[0]].bh)
        } else {
            (frame.mcus_x, frame.mcus_y)
        };
        let mut count = 0usize;
        let mut rst = 0u8;
        for my in 0..mcus_y {
            for mx in 0..mcus_x {
                if self.restart > 0 && count > 0 && count.is_multiple_of(self.restart) {
                    ctx.r.restart(rst)?;
                    rst = (rst + 1) & 7;
                    ctx.pred = [0; 3];
                    ctx.eobrun = 0;
                }
                count += 1;
                for i in 0..n {
                    let c = &mut frame.comps[idx[i]];
                    let (bw_n, bh_n) = if n == 1 { (1, 1) } else { (c.h, c.v) };
                    for by in 0..bh_n {
                        for bx in 0..bw_n {
                            let (x, y) =
                                if n == 1 { (mx, my) } else { (mx * c.h + bx, my * c.v + by) };
                            ctx.block(mode, i, c, x, y)?;
                        }
                    }
                }
                if ctx.r.overrun() {
                    return Err(Error::CutShort);
                }
            }
        }
        self.pos = ctx.r.position();
        Ok(())
    }

    /// Everything has been read: finishes the pictures and makes the result.
    fn finish(mut self) -> Result<Picture, Error> {
        let Some(frame) = self.frame.as_mut() else {
            return Err(Error::Corrupt("the picture has no frame header"));
        };
        if frame.comps.iter().any(|c| !c.covered) {
            return Err(Error::Corrupt("the picture's data is missing"));
        }
        if frame.progressive {
            for c in &mut frame.comps {
                let (Some(q), s) = (c.quant, c.ssize) else { continue };
                let stride = c.pw * s;
                for by in 0..c.ph {
                    for bx in 0..c.pw {
                        let at = (by * c.pw + bx) * 64;
                        let block: &[i16; 64] =
                            c.coefs[at..at + 64].try_into().map_err(|_| Error::CutShort)?;
                        idct(block, &q, s, &mut c.plane[by * s * stride + bx * s..], stride);
                    }
                }
                c.coefs = Vec::new();
            }
        }
        let colour = if frame.comps.len() == 1 {
            Colour::Grey
        } else if self.adobe == Some(0) {
            Colour::Rgb
        } else if self.jfif || self.adobe.is_some() {
            Colour::Ycc
        } else if frame.comps.iter().map(|c| c.id).eq(*b"RGB") {
            Colour::Rgb
        } else {
            Colour::Ycc
        };
        let fancy = frame.min_size > 1;
        let views: Vec<PlaneView<'_>> = frame
            .comps
            .iter()
            .map(|c| {
                let h_in = c.h * c.ssize / frame.min_size;
                let v_in = c.v * c.ssize / frame.min_size;
                let (h_out, v_out) = (frame.hmax, frame.vmax);
                let method = if h_in == h_out && v_in == v_out {
                    Upsample::Full
                } else if fancy && h_in * 2 == h_out && v_in == v_out && c.down_w > 2 {
                    Upsample::H2V1Fancy
                } else if fancy && h_in * 2 == h_out && v_in * 2 == v_out && c.down_w > 2 {
                    Upsample::H2V2Fancy
                } else if fancy && h_in == h_out && v_in * 2 == v_out {
                    Upsample::H1V2Fancy
                } else {
                    Upsample::Replicate
                };
                PlaneView {
                    plane: &c.plane,
                    stride: c.pw * c.ssize,
                    down_w: c.down_w,
                    down_h: c.down_h,
                    method,
                    num_x: (c.h * c.ssize) as u64,
                    den_x: (frame.hmax * frame.min_size) as u64,
                    num_y: (c.v * c.ssize) as u64,
                    den_y: (frame.vmax * frame.min_size) as u64,
                }
            })
            .collect();
        let orientation = self.orientation.unwrap_or(1);
        let rgba = render(&views, colour, orientation, frame.out_w, frame.out_h);
        let (w, h) = (frame.out_w as u32, frame.out_h as u32);
        let (w, h) = if orientation >= 5 { (h, w) } else { (w, h) };
        Ok(Picture { width: w, height: h, rgba })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Baseline,
    DcFirst,
    DcRefine,
    AcFirst,
    AcRefine,
}

/// The state of one scan being read.
struct ScanCtx<'a> {
    r: BitReader<'a>,
    dc: [Option<Huff>; 3],
    ac: [Option<Huff>; 3],
    pred: [i32; 3],
    eobrun: u32,
    ss: usize,
    se: usize,
    al: u32,
}

impl ScanCtx<'_> {
    /// Reads the block at (`x`, `y`) of component `c` (the scan's `i`-th) and stores it.
    fn block(
        &mut self,
        mode: Mode,
        i: usize,
        c: &mut Comp,
        x: usize,
        y: usize,
    ) -> Result<(), Error> {
        if mode == Mode::Baseline {
            let mut b = [0i16; 64];
            self.baseline(i, &mut b)?;
            let q = c.quant.ok_or(Error::Corrupt("a missing quantisation table"))?;
            let s = c.ssize;
            let stride = c.pw * s;
            idct(&b, &q, s, &mut c.plane[y * s * stride + x * s..], stride);
            return Ok(());
        }
        let at = (y * c.pw + x) * 64;
        let b: &mut [i16; 64] =
            (&mut c.coefs[at..at + 64]).try_into().map_err(|_| Error::CutShort)?;
        match mode {
            Mode::DcFirst => {
                let t = self.dc[i].as_ref().ok_or(Error::CutShort)?;
                let s = u32::from(self.r.symbol(t)?);
                self.pred[i] = self.pred[i].wrapping_add(self.r.signed(s));
                b[0] = self.pred[i].wrapping_shl(self.al) as i16;
            }
            Mode::DcRefine => {
                if self.r.bit() != 0 {
                    b[0] |= 1 << self.al;
                }
            }
            Mode::AcFirst => self.ac_first(i, b)?,
            _ => self.ac_refine(i, b)?,
        }
        Ok(())
    }

    fn baseline(&mut self, i: usize, b: &mut [i16; 64]) -> Result<(), Error> {
        let t = self.dc[i].as_ref().ok_or(Error::CutShort)?;
        let s = u32::from(self.r.symbol(t)?);
        self.pred[i] = self.pred[i].wrapping_add(self.r.signed(s));
        b[0] = self.pred[i] as i16;
        let t = self.ac[i].as_ref().ok_or(Error::CutShort)?;
        let mut k = 1usize;
        while k < 64 {
            let rs = self.r.symbol(t)?;
            let (run, s) = (usize::from(rs >> 4), u32::from(rs & 15));
            if s == 0 {
                if run == 15 {
                    k += 16;
                    continue;
                }
                break;
            }
            k += run;
            if k > 63 {
                return Err(Error::Corrupt("a block has too many coefficients"));
            }
            b[usize::from(ZIGZAG[k])] = self.r.signed(s) as i16;
            k += 1;
        }
        Ok(())
    }

    fn ac_first(&mut self, i: usize, b: &mut [i16; 64]) -> Result<(), Error> {
        if self.eobrun > 0 {
            self.eobrun -= 1;
            return Ok(());
        }
        let t = self.ac[i].as_ref().ok_or(Error::CutShort)?;
        let mut k = self.ss;
        while k <= self.se {
            let rs = self.r.symbol(t)?;
            let (run, s) = (usize::from(rs >> 4), u32::from(rs & 15));
            if s != 0 {
                k += run;
                if k > self.se {
                    return Err(Error::Corrupt("a block has too many coefficients"));
                }
                b[usize::from(ZIGZAG[k])] = (self.r.signed(s) << self.al) as i16;
                k += 1;
            } else if run == 15 {
                k += 16;
            } else {
                // End of band: this block and the next `eobrun` blocks have no more.
                self.eobrun = (1 << run) + self.r.bits(run as u32);
                self.eobrun -= 1;
                break;
            }
        }
        Ok(())
    }

    fn ac_refine(&mut self, i: usize, b: &mut [i16; 64]) -> Result<(), Error> {
        let p1: i16 = 1 << self.al;
        let m1: i16 = -p1;
        let mut k = self.ss;
        let t = self.ac[i].as_ref().ok_or(Error::CutShort)?;
        if self.eobrun == 0 {
            while k <= self.se {
                let rs = self.r.symbol(t)?;
                let (mut run, s) = (i32::from(rs >> 4), rs & 15);
                let mut value = 0i16;
                if s != 0 {
                    if s != 1 {
                        return Err(Error::Corrupt("a bad refinement symbol"));
                    }
                    value = if self.r.bit() != 0 { p1 } else { m1 };
                } else if run != 15 {
                    self.eobrun = (1 << run) + self.r.bits(run as u32);
                    break;
                }
                // Step over coefficients already known (each gets a correction bit) and
                // `run` unknown ones, to the one this symbol sets.
                while k <= self.se {
                    let cf = &mut b[usize::from(ZIGZAG[k])];
                    if *cf != 0 {
                        if self.r.bit() != 0 && *cf & p1 == 0 {
                            *cf = cf.wrapping_add(if *cf >= 0 { p1 } else { m1 });
                        }
                    } else {
                        run -= 1;
                        if run < 0 {
                            break;
                        }
                    }
                    k += 1;
                }
                if value != 0 && k <= self.se {
                    b[usize::from(ZIGZAG[k])] = value;
                }
                k += 1;
            }
        }
        if self.eobrun > 0 {
            while k <= self.se {
                let cf = &mut b[usize::from(ZIGZAG[k])];
                if *cf != 0 && self.r.bit() != 0 && *cf & p1 == 0 {
                    *cf = cf.wrapping_add(if *cf >= 0 { p1 } else { m1 });
                }
                k += 1;
            }
            self.eobrun -= 1;
        }
        Ok(())
    }
}
