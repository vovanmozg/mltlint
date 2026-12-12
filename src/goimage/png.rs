//! Port of Go's `image/png` decoder (Go 1.26, `image/png/reader.go`).
//!
//! The decoder returns the same concrete image types, palettes and pixel
//! bytes as Go, and fails on the same files. The pixel data is read through
//! ports of Go's `bufio`, `compress/zlib` and `compress/flate` (see
//! `png/inflate.rs`), because whether Go accepts a file with extra bytes
//! after the zlib stream depends on how far `bufio` read ahead.
//!
//! `decode` models the reader `image.Decode` hands to `png.Decode` when
//! mltlint opens a file: a 4096-byte `bufio.Reader` over the file, already
//! filled by format sniffing.

mod inflate;

use super::{Color, Image, Plain, Rect};
use inflate::{read_full, GoErr, GoRead, ZlibReader};

// A cb is a combination of color type and bit depth.
const CB_INVALID: u8 = 0;
const CB_G1: u8 = 1;
const CB_G2: u8 = 2;
const CB_G4: u8 = 3;
const CB_G8: u8 = 4;
const CB_GA8: u8 = 5;
const CB_TC8: u8 = 6;
const CB_P1: u8 = 7;
const CB_P2: u8 = 8;
const CB_P4: u8 = 9;
const CB_P8: u8 = 10;
const CB_TCA8: u8 = 11;
const CB_G16: u8 = 12;
const CB_GA16: u8 = 13;
const CB_TC16: u8 = 14;
const CB_TCA16: u8 = 15;

fn cb_paletted(cb: u8) -> bool {
    (CB_P1..=CB_P8).contains(&cb)
}

fn cb_true_color(cb: u8) -> bool {
    cb == CB_TC8 || cb == CB_TC16
}

const IT_NONE: u8 = 0;
const IT_ADAM7: u8 = 1;

/// Adam7 passes: xFactor, yFactor, xOffset, yOffset.
const INTERLACING: [(usize, usize, usize, usize); 7] =
    [(8, 8, 0, 0), (8, 8, 4, 0), (4, 8, 0, 4), (4, 4, 2, 0), (2, 4, 0, 2), (2, 2, 1, 0), (1, 2, 0, 1)];

const DS_START: u8 = 0;
const DS_SEEN_IHDR: u8 = 1;
const DS_SEEN_PLTE: u8 = 2;
const DS_SEEN_TRNS: u8 = 3;
const DS_SEEN_IDAT: u8 = 4;
const DS_SEEN_IEND: u8 = 5;

const PNG_HEADER: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

fn format_err(s: &str) -> GoErr {
    GoErr::Msg(format!("png: invalid format: {}", s))
}

fn unsupported(s: &str) -> GoErr {
    GoErr::Msg(format!("png: unsupported feature: {}", s))
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

// ---------------------------------------------------------------------------
// hash/crc32 (IEEE), slicing by 8.

fn crc_tables() -> &'static [[u32; 256]; 8] {
    static T: std::sync::OnceLock<[[u32; 256]; 8]> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut t = [[0u32; 256]; 8];
        for i in 0..256u32 {
            let mut c = i;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            t[0][i as usize] = c;
        }
        for i in 0..256 {
            for k in 1..8 {
                let p = t[k - 1][i];
                t[k][i] = (p >> 8) ^ t[0][(p & 0xff) as usize];
            }
        }
        t
    })
}

struct Crc32 {
    crc: u32,
}

impl Crc32 {
    fn reset(&mut self) {
        self.crc = 0;
    }
    fn write(&mut self, p: &[u8]) {
        let t = crc_tables();
        let mut c = !self.crc;
        let mut chunks = p.chunks_exact(8);
        for ch in &mut chunks {
            let a = c ^ u32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
            let b = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]);
            c = t[7][(a & 0xff) as usize]
                ^ t[6][((a >> 8) & 0xff) as usize]
                ^ t[5][((a >> 16) & 0xff) as usize]
                ^ t[4][(a >> 24) as usize]
                ^ t[3][(b & 0xff) as usize]
                ^ t[2][((b >> 8) & 0xff) as usize]
                ^ t[1][((b >> 16) & 0xff) as usize]
                ^ t[0][(b >> 24) as usize];
        }
        for &x in chunks.remainder() {
            c = t[0][((c ^ x as u32) & 0xff) as usize] ^ (c >> 8);
        }
        self.crc = !c;
    }
    fn sum32(&self) -> u32 {
        self.crc
    }
}

// ---------------------------------------------------------------------------
// The reader png.Decode gets from image.Decode: bufio.NewReader(file),
// already filled once by Peek during format sniffing.

const OUTER_BUF: usize = 4096;

struct Outer<'a> {
    data: &'a [u8],
    /// Offset of the next read from the file.
    fpos: usize,
    /// Buffered bytes are data[r..w].
    r: usize,
    w: usize,
}

impl<'a> Outer<'a> {
    fn new(data: &'a [u8]) -> Self {
        let w = data.len().min(OUTER_BUF);
        Outer { data, fpos: w, r: 0, w }
    }
}

impl GoRead for Outer<'_> {
    fn read(&mut self, p: &mut [u8]) -> (usize, Option<GoErr>) {
        if p.is_empty() {
            return (0, None);
        }
        if self.r == self.w {
            let rem = self.data.len() - self.fpos;
            if p.len() >= OUTER_BUF {
                // Large read, empty buffer: read directly into p.
                let n = p.len().min(rem);
                if n == 0 {
                    return (0, Some(GoErr::Eof));
                }
                p[..n].copy_from_slice(&self.data[self.fpos..self.fpos + n]);
                self.fpos += n;
                return (n, None);
            }
            let n = OUTER_BUF.min(rem);
            if n == 0 {
                return (0, Some(GoErr::Eof));
            }
            self.r = self.fpos;
            self.w = self.fpos + n;
            self.fpos += n;
        }
        let n = p.len().min(self.w - self.r);
        p[..n].copy_from_slice(&self.data[self.r..self.r + n]);
        self.r += n;
        (n, None)
    }
}

/// The parts of Go's png `decoder` that the IDAT reader touches.
struct Stream<'a> {
    r: Outer<'a>,
    crc: Crc32,
    idat_length: u32,
}

impl Stream<'_> {
    fn read_full(&mut self, buf: &mut [u8]) -> Result<(), GoErr> {
        match read_full(&mut self.r, buf).1 {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn verify_checksum(&mut self) -> Result<(), GoErr> {
        let mut tmp = [0u8; 4];
        self.read_full(&mut tmp)?;
        if be32(&tmp) != self.crc.sum32() {
            return Err(format_err("invalid checksum"));
        }
        Ok(())
    }
}

/// Go's `decoder.Read`: one or more IDAT chunks as one continuous stream.
struct IdatReader<'s, 'a> {
    s: &'s mut Stream<'a>,
}

impl GoRead for IdatReader<'_, '_> {
    fn read(&mut self, p: &mut [u8]) -> (usize, Option<GoErr>) {
        if p.is_empty() {
            return (0, None);
        }
        let s = &mut *self.s;
        while s.idat_length == 0 {
            // An IDAT chunk is exhausted: verify its checksum, then check
            // that the next chunk is an IDAT chunk too.
            if let Err(e) = s.verify_checksum() {
                return (0, Some(e));
            }
            let mut tmp = [0u8; 8];
            if let Err(e) = s.read_full(&mut tmp) {
                return (0, Some(e));
            }
            s.idat_length = be32(&tmp[0..4]);
            if &tmp[4..8] != b"IDAT" {
                return (0, Some(format_err("not enough pixel data")));
            }
            s.crc.reset();
            s.crc.write(&tmp[4..8]);
        }
        let m = p.len().min(s.idat_length as usize);
        let (n, err) = s.r.read(&mut p[..m]);
        s.crc.write(&p[..n]);
        s.idat_length -= n as u32;
        (n, err)
    }
}

// ---------------------------------------------------------------------------

/// The image header fields readImagePass needs.
#[derive(Clone, Copy)]
struct Hdr {
    width: usize,
    height: usize,
    depth: usize,
    cb: u8,
    interlace: u8,
    use_transparent: bool,
    transparent: [u8; 6],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Gray,
    Nrgba,
    Rgba,
    Paletted,
    Gray16,
    Nrgba64,
    Rgba64,
}

impl Kind {
    fn bpp(self) -> usize {
        match self {
            Kind::Gray | Kind::Paletted => 1,
            Kind::Gray16 => 2,
            Kind::Nrgba | Kind::Rgba => 4,
            Kind::Nrgba64 | Kind::Rgba64 => 8,
        }
    }
}

struct Img {
    kind: Kind,
    pix: Vec<u8>,
    stride: usize,
    w: usize,
    h: usize,
}

impl Img {
    fn new(kind: Kind, w: usize, h: usize) -> Result<Img, GoErr> {
        let bpp = kind.bpp();
        let len = w.checked_mul(h).and_then(|v| v.checked_mul(bpp));
        let len = match len {
            Some(l) if l <= isize::MAX as usize => l,
            _ => return Err(unsupported("dimension overflow")),
        };
        Ok(Img { kind, pix: vec![0; len], stride: w * bpp, w, h })
    }
}

/// Go's `readImagePass`. `pal_len` is the paletted image's palette length,
/// which grows to cover out-of-range indices (Go reslices into a 256-entry
/// backing array of opaque black).
fn read_image_pass<R: GoRead>(
    h: &Hdr,
    r: Option<&mut R>,
    pass: usize,
    allocate_only: bool,
    pal_len: &mut usize,
) -> Result<Option<Img>, GoErr> {
    let (mut width, mut height) = (h.width, h.height);
    if h.interlace == IT_ADAM7 && !allocate_only {
        let p = INTERLACING[pass];
        // Add the multiplication factor and subtract one, effectively
        // rounding up. (xOffset < xFactor, so this never goes negative.)
        width = (width + p.0 - 1 - p.2) / p.0;
        height = (height + p.1 - 1 - p.3) / p.1;
        // A pass may be empty; then not even a filter byte is read.
        if width == 0 || height == 0 {
            return Ok(None);
        }
    }
    let (bits_per_pixel, kind) = match h.cb {
        CB_G1 | CB_G2 | CB_G4 | CB_G8 => (h.depth, if h.use_transparent { Kind::Nrgba } else { Kind::Gray }),
        CB_GA8 => (16, Kind::Nrgba),
        CB_TC8 => (24, if h.use_transparent { Kind::Nrgba } else { Kind::Rgba }),
        CB_P1 | CB_P2 | CB_P4 | CB_P8 => (h.depth, Kind::Paletted),
        CB_TCA8 => (32, Kind::Nrgba),
        CB_G16 => (16, if h.use_transparent { Kind::Nrgba64 } else { Kind::Gray16 }),
        CB_GA16 => (32, Kind::Nrgba64),
        CB_TC16 => (48, if h.use_transparent { Kind::Nrgba64 } else { Kind::Rgba64 }),
        _ => (64, Kind::Nrgba64), // CB_TCA16
    };
    let mut img = Img::new(kind, width, height)?;
    if allocate_only {
        return Ok(Some(img));
    }
    let r = r.expect("reader");
    let bytes_per_pixel = bits_per_pixel.div_ceil(8);

    // The +1 is for the per-row filter type, which is at cr[0].
    let row_size = 1 + (bits_per_pixel * width).div_ceil(8);
    let mut cr = vec![0u8; row_size];
    let mut pr = vec![0u8; row_size];
    let stride = img.stride;

    for y in 0..height {
        let (_, err) = read_full(r, &mut cr);
        if let Some(e) = err {
            if e == GoErr::Eof || e == GoErr::UnexpectedEof {
                return Err(format_err("not enough pixel data"));
            }
            return Err(e);
        }

        // Apply the filter.
        let filter = cr[0];
        let cdat = &mut cr[1..];
        let pdat = &pr[1..];
        match filter {
            0 => {}
            1 => {
                for i in bytes_per_pixel..cdat.len() {
                    cdat[i] = cdat[i].wrapping_add(cdat[i - bytes_per_pixel]);
                }
            }
            2 => {
                for (c, &p) in cdat.iter_mut().zip(pdat) {
                    *c = c.wrapping_add(p);
                }
            }
            3 => {
                for i in 0..bytes_per_pixel.min(cdat.len()) {
                    cdat[i] = cdat[i].wrapping_add(pdat[i] / 2);
                }
                for i in bytes_per_pixel..cdat.len() {
                    cdat[i] = cdat[i].wrapping_add(((cdat[i - bytes_per_pixel] as u32 + pdat[i] as u32) / 2) as u8);
                }
            }
            4 => filter_paeth(cdat, pdat, bytes_per_pixel),
            _ => return Err(format_err("bad filter type")),
        }

        // Convert from bytes to colors.
        let pix = &mut img.pix;
        let row = y * stride;
        match h.cb {
            CB_G1 | CB_G2 | CB_G4 => {
                let (shift, mul, per) = match h.cb {
                    CB_G1 => (1u32, 0xffu8, 8usize),
                    CB_G2 => (2, 0x55, 4),
                    _ => (4, 0x11, 2),
                };
                let ty = h.transparent[1];
                let mut x = 0;
                while x < width {
                    let mut b = cdat[x / per];
                    let mut x2 = 0;
                    while x2 < per && x + x2 < width {
                        let ycol = (b >> (8 - shift)).wrapping_mul(mul);
                        if h.use_transparent {
                            let a = if ycol == ty { 0 } else { 0xff };
                            let i = row + (x + x2) * 4;
                            pix[i..i + 4].copy_from_slice(&[ycol, ycol, ycol, a]);
                        } else {
                            pix[row + x + x2] = ycol;
                        }
                        b <<= shift;
                        x2 += 1;
                    }
                    x += per;
                }
            }
            CB_G8 => {
                if h.use_transparent {
                    let ty = h.transparent[1];
                    for (x, &ycol) in cdat[..width].iter().enumerate() {
                        let a = if ycol == ty { 0 } else { 0xff };
                        let i = row + x * 4;
                        pix[i..i + 4].copy_from_slice(&[ycol, ycol, ycol, a]);
                    }
                } else {
                    pix[row..row + width].copy_from_slice(&cdat[..width]);
                }
            }
            CB_GA8 => {
                for x in 0..width {
                    let ycol = cdat[2 * x];
                    let i = row + x * 4;
                    pix[i..i + 4].copy_from_slice(&[ycol, ycol, ycol, cdat[2 * x + 1]]);
                }
            }
            CB_TC8 => {
                let (tr, tg, tb) = (h.transparent[1], h.transparent[3], h.transparent[5]);
                let dst = &mut pix[row..row + 4 * width];
                for (d, s) in dst.chunks_exact_mut(4).zip(cdat.chunks_exact(3)) {
                    let (r, g, b) = (s[0], s[1], s[2]);
                    let a = if h.use_transparent && r == tr && g == tg && b == tb { 0 } else { 0xff };
                    d.copy_from_slice(&[r, g, b, a]);
                }
            }
            CB_P1 | CB_P2 | CB_P4 => {
                let (shift, per) = match h.cb {
                    CB_P1 => (1u32, 8usize),
                    CB_P2 => (2, 4),
                    _ => (4, 2),
                };
                let mut x = 0;
                while x < width {
                    let mut b = cdat[x / per];
                    let mut x2 = 0;
                    while x2 < per && x + x2 < width {
                        let idx = b >> (8 - shift);
                        if *pal_len <= idx as usize {
                            *pal_len = idx as usize + 1;
                        }
                        pix[row + x + x2] = idx;
                        b <<= shift;
                        x2 += 1;
                    }
                    x += per;
                }
            }
            CB_P8 => {
                if *pal_len != 256 {
                    for &c in &cdat[..width] {
                        if *pal_len <= c as usize {
                            *pal_len = c as usize + 1;
                        }
                    }
                }
                pix[row..row + width].copy_from_slice(&cdat[..width]);
            }
            CB_TCA8 => {
                pix[row..row + 4 * width].copy_from_slice(&cdat[..4 * width]);
            }
            CB_G16 => {
                if h.use_transparent {
                    let ty = [h.transparent[0], h.transparent[1]];
                    for x in 0..width {
                        let yc = [cdat[2 * x], cdat[2 * x + 1]];
                        let a = if yc == ty { 0 } else { 0xff };
                        let i = row + x * 8;
                        pix[i..i + 8].copy_from_slice(&[yc[0], yc[1], yc[0], yc[1], yc[0], yc[1], a, a]);
                    }
                } else {
                    pix[row..row + 2 * width].copy_from_slice(&cdat[..2 * width]);
                }
            }
            CB_GA16 => {
                for x in 0..width {
                    let s = &cdat[4 * x..4 * x + 4];
                    let i = row + x * 8;
                    pix[i..i + 8].copy_from_slice(&[s[0], s[1], s[0], s[1], s[0], s[1], s[2], s[3]]);
                }
            }
            CB_TC16 => {
                let t = &h.transparent;
                for x in 0..width {
                    let s = &cdat[6 * x..6 * x + 6];
                    let a = if h.use_transparent && s == &t[..] { 0 } else { 0xff };
                    let i = row + x * 8;
                    pix[i..i + 6].copy_from_slice(s);
                    pix[i + 6] = a;
                    pix[i + 7] = a;
                }
            }
            _ => {
                // CB_TCA16: big-endian 16-bit RGBA, stored as is.
                pix[row..row + 8 * width].copy_from_slice(&cdat[..8 * width]);
            }
        }

        // The current row for y is the previous row for y+1.
        std::mem::swap(&mut pr, &mut cr);
    }
    Ok(Some(img))
}

fn filter_paeth(cdat: &mut [u8], pdat: &[u8], bytes_per_pixel: usize) {
    for i in 0..bytes_per_pixel {
        let (mut a, mut c) = (0i32, 0i32);
        let mut j = i;
        while j < cdat.len() {
            let b = pdat[j] as i32;
            let mut pa = b - c;
            let mut pb = a - c;
            let pc = (pa + pb).abs();
            pa = pa.abs();
            pb = pb.abs();
            if pa <= pb && pa <= pc {
            } else if pb <= pc {
                a = b;
            } else {
                a = c;
            }
            a += cdat[j] as i32;
            a &= 0xff;
            cdat[j] = a as u8;
            c = b;
            j += bytes_per_pixel;
        }
    }
}

/// Go's `mergePassInto`.
fn merge_pass_into(dst: &mut Img, src: &Img, pass: usize) {
    let p = INTERLACING[pass];
    let bpp = dst.kind.bpp();
    let stride = dst.stride;
    let mut s = 0;
    for y in 0..src.h {
        let d_base = (y * p.1 + p.3) * stride + p.2 * bpp;
        for x in 0..src.w {
            let d = d_base + x * p.0 * bpp;
            dst.pix[d..d + bpp].copy_from_slice(&src.pix[s..s + bpp]);
            s += bpp;
        }
    }
}

struct Decoder<'a> {
    s: Stream<'a>,
    h: Hdr,
    /// Go's `d.palette`: the first `pal_len` entries of a 256-entry backing
    /// array.
    palette: [Color; 256],
    pal_len: usize,
    stage: u8,
    img: Option<Image>,
}

impl<'a> Decoder<'a> {
    fn new(data: &'a [u8]) -> Self {
        Decoder {
            s: Stream { r: Outer::new(data), crc: Crc32 { crc: 0 }, idat_length: 0 },
            h: Hdr {
                width: 0,
                height: 0,
                depth: 0,
                cb: CB_INVALID,
                interlace: 0,
                use_transparent: false,
                transparent: [0; 6],
            },
            palette: [Color::Rgba(0, 0, 0, 0xff); 256],
            pal_len: 0,
            stage: DS_START,
            img: None,
        }
    }

    fn parse_ihdr(&mut self, length: u32) -> Result<(), GoErr> {
        if length != 13 {
            return Err(format_err("bad IHDR length"));
        }
        let mut tmp = [0u8; 13];
        self.s.read_full(&mut tmp)?;
        self.s.crc.write(&tmp);
        if tmp[10] != 0 {
            return Err(unsupported("compression method"));
        }
        if tmp[11] != 0 {
            return Err(unsupported("filter method"));
        }
        if tmp[12] != IT_NONE && tmp[12] != IT_ADAM7 {
            return Err(format_err("invalid interlace method"));
        }
        self.h.interlace = tmp[12];
        let w = be32(&tmp[0..4]) as i32;
        let h = be32(&tmp[4..8]) as i32;
        if w <= 0 || h <= 0 {
            return Err(format_err("non-positive dimension"));
        }
        // (Go's dimension overflow checks cannot fail for two positive
        // int32 values on a 64-bit platform.)
        self.h.depth = tmp[8] as usize;
        let cb = match (tmp[8], tmp[9]) {
            (1, 0) => CB_G1,
            (1, 3) => CB_P1,
            (2, 0) => CB_G2,
            (2, 3) => CB_P2,
            (4, 0) => CB_G4,
            (4, 3) => CB_P4,
            (8, 0) => CB_G8,
            (8, 2) => CB_TC8,
            (8, 3) => CB_P8,
            (8, 4) => CB_GA8,
            (8, 6) => CB_TCA8,
            (16, 0) => CB_G16,
            (16, 2) => CB_TC16,
            (16, 4) => CB_GA16,
            (16, 6) => CB_TCA16,
            _ => CB_INVALID,
        };
        self.h.cb = cb;
        if cb == CB_INVALID {
            return Err(unsupported(&format!("bit depth {}, color type {}", tmp[8], tmp[9])));
        }
        self.h.width = w as usize;
        self.h.height = h as usize;
        self.s.verify_checksum()
    }

    fn parse_plte(&mut self, length: u32) -> Result<(), GoErr> {
        // The number of palette entries.
        let np = (length / 3) as usize;
        // depth is 0 here only if IHDR failed, which ends decoding.
        if !length.is_multiple_of(3) || np == 0 || np > 256 || np > 1usize << self.h.depth.min(16) {
            return Err(format_err("bad PLTE length"));
        }
        let mut tmp = [0u8; 768];
        let (n, err) = read_full(&mut self.s.r, &mut tmp[..3 * np]);
        if let Some(e) = err {
            return Err(e);
        }
        self.s.crc.write(&tmp[..n]);
        match self.h.cb {
            CB_P1 | CB_P2 | CB_P4 | CB_P8 => {
                for i in 0..256 {
                    // Entries past the PLTE ones are opaque black, as in Go.
                    self.palette[i] = if i < np {
                        Color::Rgba(tmp[3 * i], tmp[3 * i + 1], tmp[3 * i + 2], 0xff)
                    } else {
                        Color::Rgba(0, 0, 0, 0xff)
                    };
                }
                self.pal_len = np;
            }
            CB_TC8 | CB_TCA8 | CB_TC16 | CB_TCA16 => {
                // An optional, ignorable PLTE for true colour images.
            }
            _ => return Err(format_err("PLTE, color type mismatch")),
        }
        self.s.verify_checksum()
    }

    fn parse_trns(&mut self, length: u32) -> Result<(), GoErr> {
        let mut tmp = [0u8; 256];
        match self.h.cb {
            CB_G1 | CB_G2 | CB_G4 | CB_G8 | CB_G16 => {
                if length != 2 {
                    return Err(format_err("bad tRNS length"));
                }
                let (n, err) = read_full(&mut self.s.r, &mut tmp[..2]);
                if let Some(e) = err {
                    return Err(e);
                }
                self.s.crc.write(&tmp[..n]);
                self.h.transparent[..2].copy_from_slice(&tmp[..2]);
                let t1 = self.h.transparent[1];
                match self.h.cb {
                    CB_G1 => self.h.transparent[1] = t1.wrapping_mul(0xff),
                    CB_G2 => self.h.transparent[1] = t1.wrapping_mul(0x55),
                    CB_G4 => self.h.transparent[1] = t1.wrapping_mul(0x11),
                    _ => {}
                }
                self.h.use_transparent = true;
            }
            CB_TC8 | CB_TC16 => {
                if length != 6 {
                    return Err(format_err("bad tRNS length"));
                }
                let (n, err) = read_full(&mut self.s.r, &mut tmp[..6]);
                if let Some(e) = err {
                    return Err(e);
                }
                self.s.crc.write(&tmp[..n]);
                self.h.transparent.copy_from_slice(&tmp[..6]);
                self.h.use_transparent = true;
            }
            CB_P1 | CB_P2 | CB_P4 | CB_P8 => {
                if length > 256 {
                    return Err(format_err("bad tRNS length"));
                }
                let (n, err) = read_full(&mut self.s.r, &mut tmp[..length as usize]);
                if let Some(e) = err {
                    return Err(e);
                }
                self.s.crc.write(&tmp[..n]);
                if self.pal_len < n {
                    self.pal_len = n;
                }
                for (c, &a) in self.palette.iter_mut().zip(&tmp[..n]) {
                    if let Color::Rgba(r, g, b, _) = *c {
                        *c = Color::Nrgba(r, g, b, a);
                    }
                }
            }
            _ => return Err(format_err("tRNS, color type mismatch")),
        }
        self.s.verify_checksum()
    }

    /// Go's `decoder.decode`: decodes the IDAT data into an image.
    fn decode_idat(&mut self) -> Result<Image, GoErr> {
        let h = self.h;
        let mut pal_len = self.pal_len;
        let mut z = ZlibReader::new(IdatReader { s: &mut self.s })?;
        let img = if h.interlace == IT_NONE {
            read_image_pass(&h, Some(&mut z), 0, false, &mut pal_len)?.expect("image")
        } else {
            // Allocate a blank image of the full size, then merge the passes.
            let mut img =
                read_image_pass::<ZlibReader<IdatReader>>(&h, None, 0, true, &mut pal_len)?.expect("image");
            for pass in 0..7 {
                if let Some(p) = read_image_pass(&h, Some(&mut z), pass, false, &mut pal_len)? {
                    merge_pass_into(&mut img, &p, pass);
                }
            }
            img
        };

        // Check for EOF, to verify the zlib checksum.
        let mut tmp = [0u8; 1];
        let mut n = 0;
        let mut err = None;
        let mut i = 0;
        while n == 0 && err.is_none() {
            if i == 100 {
                return Err(GoErr::NoProgress);
            }
            let r = z.read(&mut tmp);
            n = r.0;
            err = r.1;
            i += 1;
        }
        drop(z);
        if let Some(e) = err {
            if e != GoErr::Eof {
                return Err(format_err(&e.text()));
            }
        }
        if n != 0 || self.s.idat_length != 0 {
            return Err(format_err("too much pixel data"));
        }

        let rect = Rect::wh(img.w as i32, img.h as i32);
        let plain = Plain { pix: img.pix, stride: img.stride, rect };
        Ok(match img.kind {
            Kind::Gray => Image::Gray(plain),
            Kind::Nrgba => Image::Nrgba(plain),
            Kind::Rgba => Image::Rgba(plain),
            Kind::Paletted => Image::Paletted(plain, self.palette[..pal_len].to_vec()),
            Kind::Gray16 => Image::Gray16(plain),
            Kind::Nrgba64 => Image::Nrgba64(plain),
            Kind::Rgba64 => Image::Rgba64(plain),
        })
    }

    fn parse_idat(&mut self, length: u32) -> Result<(), GoErr> {
        self.s.idat_length = length;
        self.img = Some(self.decode_idat()?);
        self.s.verify_checksum()
    }

    fn parse_iend(&mut self, length: u32) -> Result<(), GoErr> {
        if length != 0 {
            return Err(format_err("bad IEND length"));
        }
        self.s.verify_checksum()
    }

    fn parse_chunk(&mut self, config_only: bool) -> Result<(), GoErr> {
        // Read the length and chunk type.
        let mut tmp = [0u8; 8];
        self.s.read_full(&mut tmp)?;
        let length = be32(&tmp[0..4]);
        self.s.crc.reset();
        self.s.crc.write(&tmp[4..8]);
        let order_err = || format_err("chunk out of order");
        match &tmp[4..8] {
            b"IHDR" => {
                if self.stage != DS_START {
                    return Err(order_err());
                }
                self.stage = DS_SEEN_IHDR;
                return self.parse_ihdr(length);
            }
            b"PLTE" => {
                if self.stage != DS_SEEN_IHDR {
                    return Err(order_err());
                }
                self.stage = DS_SEEN_PLTE;
                return self.parse_plte(length);
            }
            b"tRNS" => {
                if cb_paletted(self.h.cb) {
                    if self.stage != DS_SEEN_PLTE {
                        return Err(order_err());
                    }
                } else if cb_true_color(self.h.cb) {
                    if self.stage != DS_SEEN_IHDR && self.stage != DS_SEEN_PLTE {
                        return Err(order_err());
                    }
                } else if self.stage != DS_SEEN_IHDR {
                    return Err(order_err());
                }
                self.stage = DS_SEEN_TRNS;
                return self.parse_trns(length);
            }
            b"IDAT" => {
                if self.stage < DS_SEEN_IHDR
                    || self.stage > DS_SEEN_IDAT
                    || (self.stage == DS_SEEN_IHDR && cb_paletted(self.h.cb))
                {
                    return Err(order_err());
                } else if self.stage == DS_SEEN_IDAT {
                    // Ignore trailing zero-length or garbage IDAT chunks:
                    // skip it below like an unknown chunk.
                } else {
                    self.stage = DS_SEEN_IDAT;
                    if config_only {
                        return Ok(());
                    }
                    return self.parse_idat(length);
                }
            }
            b"IEND" => {
                if self.stage != DS_SEEN_IDAT {
                    return Err(order_err());
                }
                self.stage = DS_SEEN_IEND;
                return self.parse_iend(length);
            }
            _ => {}
        }
        if length > 0x7fff_ffff {
            return Err(format_err(&format!("Bad chunk length: {}", length)));
        }
        // Ignore this chunk (of a known length).
        let mut ignored = [0u8; 4096];
        let mut length = length as usize;
        while length > 0 {
            let m = length.min(ignored.len());
            let (n, err) = read_full(&mut self.s.r, &mut ignored[..m]);
            if let Some(e) = err {
                return Err(e);
            }
            self.s.crc.write(&ignored[..n]);
            length -= n;
        }
        self.s.verify_checksum()
    }

    fn check_header(&mut self) -> Result<(), GoErr> {
        let mut tmp = [0u8; 8];
        self.s.read_full(&mut tmp)?;
        if &tmp != PNG_HEADER {
            return Err(format_err("not a PNG file"));
        }
        Ok(())
    }
}

fn eof_to_unexpected(e: GoErr) -> String {
    if e == GoErr::Eof {
        GoErr::UnexpectedEof.text()
    } else {
        e.text()
    }
}

/// Go's `png.Decode`.
pub fn decode(data: &[u8]) -> Result<Image, String> {
    let mut d = Decoder::new(data);
    d.check_header().map_err(eof_to_unexpected)?;
    while d.stage != DS_SEEN_IEND {
        d.parse_chunk(false).map_err(eof_to_unexpected)?;
    }
    // IEND is accepted only after IDAT, which set the image.
    d.img.ok_or_else(|| "png: no image".to_string())
}

/// Go's `png.DecodeConfig`: width and height.
pub fn decode_config(data: &[u8]) -> Result<(i32, i32), String> {
    let mut d = Decoder::new(data);
    d.check_header().map_err(eof_to_unexpected)?;
    loop {
        d.parse_chunk(true).map_err(eof_to_unexpected)?;
        if cb_paletted(d.h.cb) {
            if d.stage >= DS_SEEN_TRNS {
                break;
            }
        } else if d.stage >= DS_SEEN_IHDR {
            break;
        }
    }
    Ok((d.h.width as i32, d.h.height as i32))
}

/// Test helpers shared by the PNG, GIF and BMP tests: a summary of a decode
/// result in the same form as the Go reference program printed.
#[cfg(test)]
pub(crate) mod testutil {
    use super::super::{Color, Image};

    pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
            0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
            0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
            0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
            0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
            0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
            0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
        ];
        let mut h: [u32; 8] =
            [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
        let mut msg = data.to_vec();
        let bitlen = (data.len() as u64) * 8;
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bitlen.to_be_bytes());
        for block in msg.chunks_exact(64) {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
            }
            let mut v = h;
            for i in 0..64 {
                let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
                let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
                let t1 = v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
                let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
                let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
                let t2 = s0.wrapping_add(maj);
                v = [t1.wrapping_add(t2), v[0], v[1], v[2], v[3].wrapping_add(t1), v[4], v[5], v[6]];
            }
            for i in 0..8 {
                h[i] = h[i].wrapping_add(v[i]);
            }
        }
        let mut out = [0u8; 32];
        for i in 0..8 {
            out[4 * i..4 * i + 4].copy_from_slice(&h[i].to_be_bytes());
        }
        out
    }

    fn h(b: &[u8]) -> String {
        sha256(b)[..8].iter().map(|x| format!("{:02x}", x)).collect()
    }

    fn pal_str(p: &[Color]) -> String {
        let mut s = String::new();
        for c in p {
            match c {
                Color::Rgba(r, g, b, a) => s.push_str(&format!("RGBA({},{},{},{});", r, g, b, a)),
                Color::Nrgba(r, g, b, a) => s.push_str(&format!("NRGBA({},{},{},{});", r, g, b, a)),
                other => s.push_str(&format!("{:?};", other)),
            }
        }
        s
    }

    /// Fixtures are stored XOR-ed with 0xA5: the project folder's storage
    /// rewrites files it recognises as images (it injects C2PA metadata,
    /// which changes their bytes and, for some, Go's decode result).
    pub(crate) fn fx(b: &[u8]) -> Vec<u8> {
        b.iter().map(|x| x ^ 0xA5).collect()
    }

    /// "CONFIG ok W H" / "CONFIG err MSG"
    pub(crate) fn config_line(r: Result<(i32, i32), String>) -> String {
        match r {
            Ok((w, hh)) => format!("CONFIG ok {} {}", w, hh),
            Err(e) => format!("CONFIG err {}", e),
        }
    }

    /// "DECODE ok TYPE minx miny maxx maxy stride= pixlen= pal= pix=" / "DECODE err MSG"
    pub(crate) fn decode_line(r: Result<Image, String>) -> String {
        let img = match r {
            Ok(img) => img,
            Err(e) => return format!("DECODE err {}", e),
        };
        let b = img.bounds();
        let (typ, p, pal) = match &img {
            Image::Rgba(p) => ("RGBA", p, String::new()),
            Image::Nrgba(p) => ("NRGBA", p, String::new()),
            Image::Rgba64(p) => ("RGBA64", p, String::new()),
            Image::Nrgba64(p) => ("NRGBA64", p, String::new()),
            Image::Gray(p) => ("Gray", p, String::new()),
            Image::Gray16(p) => ("Gray16", p, String::new()),
            Image::Cmyk(p) => ("CMYK", p, String::new()),
            Image::Paletted(p, pal) => ("Paletted", p, format!("{}:{}", pal.len(), h(pal_str(pal).as_bytes()))),
            _ => return "DECODE ok other".to_string(),
        };
        format!(
            "DECODE ok {} {} {} {} {} stride={} pixlen={} pal={} pix={}",
            typ, b.min_x, b.min_y, b.max_x, b.max_y, p.stride, p.pix.len(), pal, h(&p.pix)
        )
    }

    #[test]
    fn sha256_known_vector() {
        let d = sha256(b"abc");
        assert_eq!(&d[..4], &[0xba, 0x78, 0x16, 0xbf]);
    }
}

#[cfg(test)]
mod tests {
    use super::{decode, decode_config};
    use super::testutil::{config_line, decode_line, fx};

    /// Expected lines were printed by Go (image.DecodeConfig / image.Decode,
    /// go1.24.7 and go1.26.1) for the same fixture files.
    fn check(data: &[u8], config: &str, decoded: &str) {
        assert_eq!(config_line(decode_config(data)), config);
        assert_eq!(decode_line(decode(data)), decoded);
    }

    #[test]
    fn basn0g01() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_basn0g01.png.xor")),
            "CONFIG ok 32 32",
            "DECODE ok Gray 0 0 32 32 stride=32 pixlen=1024 pal= pix=e61c0d2907693264",
        );
    }

    #[test]
    fn basn0g16() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_basn0g16.png.xor")),
            "CONFIG ok 32 32",
            "DECODE ok Gray16 0 0 32 32 stride=64 pixlen=2048 pal= pix=bd5ce54014a325de",
        );
    }

    #[test]
    fn basn2c16() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_basn2c16.png.xor")),
            "CONFIG ok 32 32",
            "DECODE ok RGBA64 0 0 32 32 stride=256 pixlen=8192 pal= pix=ba082c88dcbdd3a1",
        );
    }

    #[test]
    fn basn3p04() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_basn3p04.png.xor")),
            "CONFIG ok 32 32",
            "DECODE ok Paletted 0 0 32 32 stride=32 pixlen=1024 pal=15:7fd101d4e5c0df62 pix=bf91537a2275dca6",
        );
    }

    #[test]
    fn basn3p08_trns() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_basn3p08-trns.png.xor")),
            "CONFIG ok 32 32",
            "DECODE ok Paletted 0 0 32 32 stride=32 pixlen=1024 pal=256:548939c963d6eb73 pix=43cb1b33662e36a5",
        );
    }

    #[test]
    fn basn4a16() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_basn4a16.png.xor")),
            "CONFIG ok 32 32",
            "DECODE ok NRGBA64 0 0 32 32 stride=256 pixlen=8192 pal= pix=d7598f9d6963afbb",
        );
    }

    #[test]
    fn fdict1() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_fdict1.png.xor")),
            "CONFIG ok 10 10",
            "DECODE err flate: corrupt input before offset 5",
        );
    }

    #[test]
    fn ftbrn2c08() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_ftbrn2c08.png.xor")),
            "CONFIG ok 32 32",
            "DECODE ok NRGBA 0 0 32 32 stride=128 pixlen=4096 pal= pix=053eb9d28b7ac85c",
        );
    }

    #[test]
    fn gray_gradient_interlaced() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_gray-gradient.interlaced.png.xor")),
            "CONFIG ok 1 16",
            "DECODE ok Gray 0 0 1 16 stride=1 pixlen=16 pal= pix=a8faed6abbf35c12",
        );
    }

    #[test]
    fn gray2_trns() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_gray2_trns.png.xor")),
            "CONFIG ok 37 11",
            "DECODE ok NRGBA 0 0 37 11 stride=148 pixlen=1628 pal= pix=70af0953b4f2fa92",
        );
    }

    #[test]
    fn inter_pal2_33x7() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_inter_pal2_33x7.png.xor")),
            "CONFIG ok 33 7",
            "DECODE ok Paletted 0 0 33 7 stride=33 pixlen=231 pal=4:1f56b1fb132ce958 pix=593e845243eedce6",
        );
    }

    #[test]
    fn inter_rgba16_9x17() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_inter_rgba16_9x17.png.xor")),
            "CONFIG ok 9 17",
            "DECODE ok NRGBA64 0 0 9 17 stride=72 pixlen=1224 pal= pix=95d5c22c6a1df5fd",
        );
    }

    #[test]
    fn invalid_crc32() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_invalid-crc32.png.xor")),
            "CONFIG err png: invalid format: invalid checksum",
            "DECODE err png: invalid format: invalid checksum",
        );
    }

    #[test]
    fn invalid_trunc() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_invalid-trunc.png.xor")),
            "CONFIG ok 232 232",
            "DECODE err unexpected EOF",
        );
    }

    #[test]
    fn invalid_zlib() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_invalid-zlib.png.xor")),
            "CONFIG ok 232 232",
            "DECODE err png: invalid format: zlib: invalid checksum",
        );
    }

    #[test]
    fn junk3000_ok() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_junk3000_ok.png.xor")),
            "CONFIG ok 10 10",
            "DECODE ok RGBA 0 0 10 10 stride=40 pixlen=400 pal= pix=1b24cd2f5297aed9",
        );
    }

    #[test]
    fn junk4000_toomuch() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_junk4000_toomuch.png.xor")),
            "CONFIG ok 10 10",
            "DECODE err png: invalid format: too much pixel data",
        );
    }

    #[test]
    fn pal4_plte2_trns5() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_pal4_plte2_trns5.png.xor")),
            "CONFIG ok 37 11",
            "DECODE ok Paletted 0 0 37 11 stride=37 pixlen=407 pal=16:56cdaeaf6ec636c9 pix=ce4596c741989bb7",
        );
    }

    #[test]
    fn pal8_out_of_range() {
        check(
            &fx(include_bytes!("../../tests/fixtures/png_pal8_out_of_range.png.xor")),
            "CONFIG ok 37 11",
            "DECODE ok Paletted 0 0 37 11 stride=37 pixlen=407 pal=256:4a8b079557fcfba1 pix=0c849f8701d01af8",
        );
    }
}
