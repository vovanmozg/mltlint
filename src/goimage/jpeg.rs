//! Port of Go 1.26's `image/jpeg` decoder (reader.go, huffman.go, scan.go,
//! dct.go). The logic follows the Go source line by line so that the decoded
//! image has the same concrete type, rectangle, strides and pixel bytes as Go
//! returns, and the same files fail.
//!
//! Go reads through an `io.Reader` with a 4096-byte buffer; here the whole
//! input is the buffer. The byte-level behaviour (byte stuffing, unreading of
//! overshot bytes, EOF handling) only depends on positions in the stream, so
//! the result is the same.
//!
//! Like Go's `SubImage`, the returned Gray and YCbCr images keep the full
//! MCU-aligned buffers: the rectangle is the image size, the strides are the
//! MCU-padded widths.

use super::color::ycbcr_to_rgb;
use super::{Image, Plain, Rect, Subsample, YCbCr};
use std::num::Wrapping;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Error {
    /// Go's `io.ErrUnexpectedEOF`.
    UnexpectedEof,
    /// Go's `errMissingFF00`.
    MissingFF00,
    /// Go's `errShortHuffmanData`.
    ShortHuffmanData,
    /// Go's `FormatError`.
    Format(&'static str),
    /// Go's `UnsupportedError`.
    Unsupported(&'static str),
}

impl Error {
    fn message(self) -> String {
        match self {
            Error::UnexpectedEof => "unexpected EOF".to_string(),
            Error::MissingFF00 => "invalid JPEG format: missing 0xff00 sequence".to_string(),
            Error::ShortHuffmanData => "invalid JPEG format: short Huffman data".to_string(),
            Error::Format(s) => format!("invalid JPEG format: {s}"),
            Error::Unsupported(s) => format!("unsupported JPEG feature: {s}"),
        }
    }
}

type Res<T> = Result<T, Error>;

const ERR_UNSUPPORTED_SUBSAMPLING_RATIO: Error = Error::Unsupported("luma/chroma subsampling ratio");

const DC_TABLE: usize = 0;
const AC_TABLE: usize = 1;
const MAX_TC: u8 = 1;
const MAX_TH: u8 = 3;
const MAX_TQ: u8 = 3;
const MAX_COMPONENTS: usize = 4;

const SOF0_MARKER: u8 = 0xc0;
const SOF1_MARKER: u8 = 0xc1;
const SOF2_MARKER: u8 = 0xc2;
const DHT_MARKER: u8 = 0xc4;
const RST0_MARKER: u8 = 0xd0;
const RST7_MARKER: u8 = 0xd7;
const SOI_MARKER: u8 = 0xd8;
const EOI_MARKER: u8 = 0xd9;
const SOS_MARKER: u8 = 0xda;
const DQT_MARKER: u8 = 0xdb;
const DRI_MARKER: u8 = 0xdd;
const COM_MARKER: u8 = 0xfe;
const APP0_MARKER: u8 = 0xe0;
const APP14_MARKER: u8 = 0xee;
const APP15_MARKER: u8 = 0xef;

const ADOBE_TRANSFORM_UNKNOWN: u8 = 0;

const BLOCK_SIZE: usize = 64;
type Block = [i32; BLOCK_SIZE];

/// Maps from the zig-zag ordering to the natural ordering.
const UNZIG: [usize; BLOCK_SIZE] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21,
    28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61,
    54, 47, 55, 62, 63,
];

const MAX_CODE_LENGTH: usize = 16;
const MAX_N_CODES: i32 = 256;
const LUT_SIZE: u32 = 8;

#[derive(Clone, Copy, Default)]
struct Component {
    h: usize,
    v: usize,
    c: u8,
    tq: u8,
}

#[derive(Clone, Copy)]
struct Huffman {
    n_codes: i32,
    lut: [u16; 1 << LUT_SIZE],
    vals: [u8; MAX_N_CODES as usize],
    min_codes: [i32; MAX_CODE_LENGTH],
    max_codes: [i32; MAX_CODE_LENGTH],
    vals_indices: [i32; MAX_CODE_LENGTH],
}

impl Default for Huffman {
    fn default() -> Self {
        Huffman {
            n_codes: 0,
            lut: [0; 1 << LUT_SIZE],
            vals: [0; MAX_N_CODES as usize],
            min_codes: [0; MAX_CODE_LENGTH],
            max_codes: [0; MAX_CODE_LENGTH],
            vals_indices: [0; MAX_CODE_LENGTH],
        }
    }
}

/// Unprocessed bits taken from the byte stream: the n least significant bits
/// of a, read MSB first; m == 1<<(n-1) when n > 0.
#[derive(Clone, Copy, Default)]
struct Bits {
    a: u32,
    m: u32,
    n: i32,
}

#[derive(Clone, Copy, Default)]
struct ScanComp {
    comp_index: usize,
    td: u8,
    ta: u8,
}

/// The entropy-coded data of a scan from the decoder's read position up to
/// the next marker, with the stuffed zero after each 0xff byte removed and 8
/// zero bytes of padding, for [`Decoder::fast_block`].
#[derive(Default)]
struct Clean {
    buf: Vec<u8>,
    /// Number of real bytes in `buf`.
    len: usize,
    /// Index in the input of `buf[0]`.
    start: usize,
    /// Indexes in `buf` of the bytes that were 0xff 0x00 in the input.
    stuffed: Vec<usize>,
}

/// Safety margin, in bytes of `Clean`, for one block: 64 symbols of at most
/// 16 + 16 bits each, plus a 64-bit load.
const FAST_BLOCK_BYTES: usize = 64 * 4 + 16;

impl Clean {
    fn new(data: &[u8], from: usize) -> Clean {
        let mut buf = Vec::with_capacity(data.len().saturating_sub(from) + 8);
        let mut stuffed = Vec::new();
        let mut j = from.min(data.len());
        loop {
            let rest = &data[j..];
            let Some(p) = rest.iter().position(|&b| b == 0xff) else {
                buf.extend_from_slice(rest);
                break;
            };
            buf.extend_from_slice(&rest[..p]);
            j += p;
            if j + 1 < data.len() && data[j + 1] == 0 {
                stuffed.push(buf.len());
                buf.push(0xff);
                j += 2;
            } else {
                break;
            }
        }
        let len = buf.len();
        buf.extend_from_slice(&[0; 8]);
        Clean { buf, len, start: from, stuffed }
    }

    /// `n` (at most 32) bits starting at bit `pos`, MSB first.
    #[inline(always)]
    fn peek(&self, pos: usize, n: u32) -> u32 {
        let b = pos >> 3;
        assert!(b + 8 <= self.buf.len());
        // SAFETY: checked just above; the check is cheap and well predicted.
        let w = u64::from_be_bytes(unsafe { *(self.buf.as_ptr().add(b) as *const [u8; 8]) });
        ((w << (pos & 7)) >> (64 - n)) as u32
    }
}

struct Decoder<'a> {
    data: &'a [u8],
    /// Read position in `data` (Go's `bytes.i`; `bytes.j` is `data.len()`).
    i: usize,
    n_unreadable: usize,
    bits: Bits,
    width: i32,
    height: i32,

    img1: Option<Plain>,
    img3: Option<YCbCr>,
    black_pix: Option<Vec<u8>>,
    black_stride: usize,

    ri: i32,
    n_comp: usize,
    baseline: bool,
    progressive: bool,
    jfif: bool,
    adobe_transform_valid: bool,
    adobe_transform: u8,
    eob_run: u16,

    comp: [Component; MAX_COMPONENTS],
    prog_coeffs: [Option<Vec<Block>>; MAX_COMPONENTS],
    huff: [[Huffman; MAX_TH as usize + 1]; MAX_TC as usize + 1],
    /// Quantization tables in natural (row-major) order, not zigzag.
    quant: [Block; MAX_TQ as usize + 1],
    /// For [`Decoder::fast_block`]: per Huffman table, the result of Go's
    /// bit-by-bit loop for every 16-bit pattern whose first 8 bits miss the
    /// 8-bit `lut`, as `len << 8 | value` (0: no code). `l2_slot[p]` is 1 +
    /// the 256-entry slice for prefix p, or 0.
    l2_slot: [[[u8; 256]; MAX_TH as usize + 1]; MAX_TC as usize + 1],
    l2: [[Vec<u16>; MAX_TH as usize + 1]; MAX_TC as usize + 1],
    tmp: [u8; 2 * BLOCK_SIZE],
    /// Smallest side wanted for a reduced decode; 0 decodes at full size.
    min_side: usize,
    /// The image is decoded at 1/scale of its size (1, 2, 4 or 8).
    scale: usize,
    /// Tests only: decode every block on the slow path.
    slow_only: bool,
}

impl<'a> Decoder<'a> {
    fn new(data: &'a [u8]) -> Box<Decoder<'a>> {
        Box::new(Decoder {
            data,
            i: 0,
            n_unreadable: 0,
            bits: Bits::default(),
            width: 0,
            height: 0,
            img1: None,
            img3: None,
            black_pix: None,
            black_stride: 0,
            ri: 0,
            n_comp: 0,
            baseline: false,
            progressive: false,
            jfif: false,
            adobe_transform_valid: false,
            adobe_transform: 0,
            eob_run: 0,
            comp: [Component::default(); MAX_COMPONENTS],
            prog_coeffs: [None, None, None, None],
            huff: [[Huffman::default(); MAX_TH as usize + 1]; MAX_TC as usize + 1],
            quant: [[0; BLOCK_SIZE]; MAX_TQ as usize + 1],
            l2_slot: [[[0; 256]; MAX_TH as usize + 1]; MAX_TC as usize + 1],
            l2: Default::default(),
            tmp: [0; 2 * BLOCK_SIZE],
            min_side: 0,
            scale: 1,
            slow_only: false,
        })
    }

    // ---- byte reading (reader.go) ----

    /// Go's `unreadByteStuffedByte`.
    fn unread_byte_stuffed_byte(&mut self) {
        self.i -= self.n_unreadable;
        self.n_unreadable = 0;
        if self.bits.n >= 8 {
            self.bits.a >>= 8;
            self.bits.n -= 8;
            self.bits.m >>= 8;
        }
    }

    /// Go's `readByte`.
    #[inline]
    fn read_byte(&mut self) -> Res<u8> {
        if self.i >= self.data.len() {
            return Err(Error::UnexpectedEof);
        }
        let x = self.data[self.i];
        self.i += 1;
        self.n_unreadable = 0;
        Ok(x)
    }

    /// Go's `readByteStuffedByte`.
    #[inline]
    fn read_byte_stuffed_byte(&mut self) -> Res<u8> {
        // Fast path: at least two bytes buffered.
        if self.i + 2 <= self.data.len() {
            let x = self.data[self.i];
            self.i += 1;
            self.n_unreadable = 1;
            if x != 0xff {
                return Ok(x);
            }
            if self.data[self.i] != 0x00 {
                return Err(Error::MissingFF00);
            }
            self.i += 1;
            self.n_unreadable = 2;
            return Ok(0xff);
        }

        self.n_unreadable = 0;
        let x = self.read_byte()?;
        self.n_unreadable = 1;
        if x != 0xff {
            return Ok(x);
        }
        let x = self.read_byte()?;
        self.n_unreadable = 2;
        if x != 0x00 {
            return Err(Error::MissingFF00);
        }
        Ok(0xff)
    }

    /// The "unread the overshot bytes" prologue of Go's `readFull` and `ignore`.
    fn unread_overshoot(&mut self) {
        if self.n_unreadable != 0 {
            if self.bits.n >= 8 {
                self.unread_byte_stuffed_byte();
            }
            self.n_unreadable = 0;
        }
    }

    /// Go's `readFull`, returning the bytes read as a slice of the input.
    fn read_slice(&mut self, n: usize) -> Res<&'a [u8]> {
        self.unread_overshoot();
        let data = self.data;
        if data.len() - self.i < n {
            self.i = data.len();
            return Err(Error::UnexpectedEof);
        }
        let s = &data[self.i..self.i + n];
        self.i += n;
        Ok(s)
    }

    /// Go's `readFull(d.tmp[from:to])`.
    fn read_tmp(&mut self, from: usize, to: usize) -> Res<()> {
        let s = self.read_slice(to - from)?;
        self.tmp[from..to].copy_from_slice(s);
        Ok(())
    }

    /// Go's `ignore`.
    fn ignore(&mut self, n: usize) -> Res<()> {
        self.unread_overshoot();
        if self.data.len() - self.i < n {
            self.i = self.data.len();
            return Err(Error::UnexpectedEof);
        }
        self.i += n;
        Ok(())
    }

    // ---- huffman.go ----

    /// Go's `ensureNBits`.
    fn ensure_n_bits(&mut self, n: i32) -> Res<()> {
        loop {
            let c = match self.read_byte_stuffed_byte() {
                Ok(c) => c,
                Err(Error::UnexpectedEof) => return Err(Error::ShortHuffmanData),
                Err(e) => return Err(e),
            };
            self.bits.a = self.bits.a << 8 | c as u32;
            self.bits.n += 8;
            if self.bits.m == 0 {
                self.bits.m = 1 << 7;
            } else {
                self.bits.m <<= 8;
            }
            if self.bits.n >= n {
                break;
            }
        }
        Ok(())
    }

    /// One step of Go's `ensureNBits` when the next byte is buffered and is
    /// not 0xff: the same state changes, without the call. Returns false,
    /// changing nothing, otherwise.
    #[inline(always)]
    fn fill_byte_fast(&mut self) -> bool {
        if self.i + 2 <= self.data.len() {
            let x = self.data[self.i];
            if x != 0xff {
                self.i += 1;
                self.n_unreadable = 1;
                self.bits.a = self.bits.a << 8 | x as u32;
                self.bits.n += 8;
                self.bits.m = if self.bits.m == 0 { 1 << 7 } else { self.bits.m << 8 };
                return true;
            }
        }
        false
    }

    /// Go's `receiveExtend`.
    #[inline]
    fn receive_extend(&mut self, t: u8) -> Res<i32> {
        // ensureNBits reads byte by byte until n >= t; the first bytes may
        // be read here, and the rest by it, in the same order.
        while self.bits.n < t as i32 {
            if !self.fill_byte_fast() {
                self.ensure_n_bits(t as i32)?;
                break;
            }
        }
        self.bits.n -= t as i32;
        self.bits.m >>= t;
        let s: i32 = 1 << t;
        let mut x = (self.bits.a >> (self.bits.n as u32)) as i32 & (s - 1);
        if x < s >> 1 {
            x += ((-1i32) << t) + 1;
        }
        Ok(x)
    }

    /// Go's `processDHT` (section B.2.4.2).
    fn process_dht(&mut self, mut n: i32) -> Res<()> {
        while n > 0 {
            if n < 17 {
                return Err(Error::Format("DHT has wrong length"));
            }
            self.read_tmp(0, 17)?;
            let tc = self.tmp[0] >> 4;
            if tc > MAX_TC {
                return Err(Error::Format("bad Tc value"));
            }
            let th = self.tmp[0] & 0x0f;
            if th > MAX_TH || (self.baseline && th > 1) {
                return Err(Error::Format("bad Th value"));
            }
            let (tc, th) = (tc as usize, th as usize);

            let mut n_codes = [0i32; MAX_CODE_LENGTH];
            let mut total = 0i32;
            for (n, &t) in n_codes.iter_mut().zip(&self.tmp[1..=MAX_CODE_LENGTH]) {
                *n = t as i32;
                total += *n;
            }
            self.huff[tc][th].n_codes = total;
            if total == 0 {
                return Err(Error::Format("Huffman table has zero length"));
            }
            if total > MAX_N_CODES {
                return Err(Error::Format("Huffman table has excessive length"));
            }
            n -= total + 17;
            if n < 0 {
                return Err(Error::Format("DHT has wrong length"));
            }
            let vals = self.read_slice(total as usize)?;
            let h = &mut self.huff[tc][th];
            h.vals[..total as usize].copy_from_slice(vals);

            // Derive the look-up table.
            h.lut = [0; 1 << LUT_SIZE];
            let mut x: usize = 0;
            let mut code: u32 = 0;
            for i in 0..LUT_SIZE {
                code <<= 1;
                for _ in 0..n_codes[i as usize] {
                    // Go's uint8 conversion keeps the low 8 bits.
                    let base = (code << (7 - i)) as u8;
                    let lut_value = (h.vals[x] as u16) << 8 | (2 + i) as u16;
                    for k in 0..(1u32 << (7 - i)) {
                        h.lut[(base | k as u8) as usize] = lut_value;
                    }
                    code = code.wrapping_add(1);
                    x += 1;
                }
            }

            // Derive minCodes, maxCodes and valsIndices.
            let (mut c, mut index) = (0i32, 0i32);
            for (i, &nc) in n_codes.iter().enumerate() {
                if nc == 0 {
                    h.min_codes[i] = -1;
                    h.max_codes[i] = -1;
                    h.vals_indices[i] = -1;
                } else {
                    h.min_codes[i] = c;
                    h.max_codes[i] = c + nc - 1;
                    h.vals_indices[i] = index;
                    c += nc;
                    index += nc;
                }
                c <<= 1;
            }
            self.build_l2(tc, th);
        }
        Ok(())
    }

    /// Fills `l2_slot` and `l2` for one table from Go's own loop.
    fn build_l2(&mut self, tc: usize, th: usize) {
        let h = &self.huff[tc][th];
        let mut slots = [0u8; 256];
        let mut l2 = Vec::new();
        for (p, slot) in slots.iter_mut().enumerate() {
            if h.lut[p] != 0 {
                continue;
            }
            l2.reserve(256);
            for q in 0..256u32 {
                let bits = (p as u32) << 8 | q;
                let mut v = 0u16;
                for i in 0..MAX_CODE_LENGTH {
                    let code = (bits >> (15 - i)) as i32;
                    if code <= h.max_codes[i] {
                        let idx = h.vals_indices[i] + code - h.min_codes[i];
                        if let Some(&val) = usize::try_from(idx).ok().and_then(|k| h.vals.get(k)) {
                            v = ((i + 1) as u16) << 8 | val as u16;
                        }
                        break;
                    }
                }
                l2.push(v);
            }
            *slot = (l2.len() / 256) as u8;
        }
        self.l2_slot[tc][th] = slots;
        self.l2[tc][th] = l2;
    }

    /// Go's `decodeHuffman`.
    #[inline]
    fn decode_huffman(&mut self, tc: usize, th: usize) -> Res<u8> {
        if self.huff[tc][th].n_codes == 0 {
            return Err(Error::Format("uninitialized Huffman table"));
        }

        let mut slow = false;
        // From n < 8, one byte makes n >= 8, so ensureNBits(8) reads one.
        if self.bits.n < 8 && !self.fill_byte_fast() {
            if let Err(e) = self.ensure_n_bits(8) {
                if e != Error::MissingFF00 && e != Error::ShortHuffmanData {
                    return Err(e);
                }
                if self.n_unreadable != 0 {
                    self.unread_byte_stuffed_byte();
                }
                slow = true;
            }
        }
        if !slow {
            let idx = ((self.bits.a >> (self.bits.n - LUT_SIZE as i32) as u32) & 0xff) as usize;
            let v = self.huff[tc][th].lut[idx];
            if v != 0 {
                let n = (v & 0xff) - 1;
                self.bits.n -= n as i32;
                self.bits.m >>= n;
                return Ok((v >> 8) as u8);
            }
        }

        let mut code: i32 = 0;
        for i in 0..MAX_CODE_LENGTH {
            if self.bits.n == 0 {
                self.ensure_n_bits(1)?;
            }
            if self.bits.a & self.bits.m != 0 {
                code |= 1;
            }
            self.bits.n -= 1;
            self.bits.m >>= 1;
            let h = &self.huff[tc][th];
            if code <= h.max_codes[i] {
                return Ok(h.vals[(h.vals_indices[i] + code - h.min_codes[i]) as usize]);
            }
            code <<= 1;
        }
        Err(Error::Format("bad Huffman code"))
    }

    #[inline]
    fn decode_bit(&mut self) -> Res<bool> {
        if self.bits.n == 0 {
            self.ensure_n_bits(1)?;
        }
        let ret = self.bits.a & self.bits.m != 0;
        self.bits.n -= 1;
        self.bits.m >>= 1;
        Ok(ret)
    }

    fn decode_bits(&mut self, n: i32) -> Res<u32> {
        if self.bits.n < n {
            self.ensure_n_bits(n)?;
        }
        let mut ret = self.bits.a >> (self.bits.n - n) as u32;
        ret &= (1u32 << n as u32) - 1;
        self.bits.n -= n;
        self.bits.m >>= n as u32;
        Ok(ret)
    }

    // ---- reader.go segment processing ----

    /// Go's `processSOF` (section B.2.2).
    fn process_sof(&mut self, n: i32) -> Res<()> {
        if self.n_comp != 0 {
            return Err(Error::Format("multiple SOF markers"));
        }
        match n {
            9 => self.n_comp = 1,
            15 => self.n_comp = 3,
            18 => self.n_comp = 4,
            _ => return Err(Error::Unsupported("number of components")),
        }
        self.read_tmp(0, n as usize)?;
        // Only 8-bit precision is supported.
        if self.tmp[0] != 8 {
            return Err(Error::Unsupported("precision"));
        }
        self.height = (self.tmp[1] as i32) << 8 | self.tmp[2] as i32;
        self.width = (self.tmp[3] as i32) << 8 | self.tmp[4] as i32;
        if self.tmp[5] as usize != self.n_comp {
            return Err(Error::Format("SOF has wrong length"));
        }

        for i in 0..self.n_comp {
            self.comp[i].c = self.tmp[6 + 3 * i];
            for j in 0..i {
                if self.comp[i].c == self.comp[j].c {
                    return Err(Error::Format("repeated component identifier"));
                }
            }

            self.comp[i].tq = self.tmp[8 + 3 * i];
            if self.comp[i].tq > MAX_TQ {
                return Err(Error::Format("bad Tq value"));
            }

            let hv = self.tmp[7 + 3 * i];
            let (mut h, mut v) = ((hv >> 4) as usize, (hv & 0x0f) as usize);
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                return Err(Error::Format("luma/chroma subsampling ratio"));
            }
            if h == 3 || v == 3 {
                return Err(ERR_UNSUPPORTED_SUBSAMPLING_RATIO);
            }
            match self.n_comp {
                1 => {
                    // A single component is non-interleaved: (h, v) is effectively (1, 1).
                    h = 1;
                    v = 1;
                }
                3 => match i {
                    0 => {
                        if v == 4 {
                            return Err(ERR_UNSUPPORTED_SUBSAMPLING_RATIO);
                        }
                    }
                    1 => {
                        if !self.comp[0].h.is_multiple_of(h) || !self.comp[0].v.is_multiple_of(v) {
                            return Err(ERR_UNSUPPORTED_SUBSAMPLING_RATIO);
                        }
                    }
                    _ => {
                        if self.comp[1].h != h || self.comp[1].v != v {
                            return Err(ERR_UNSUPPORTED_SUBSAMPLING_RATIO);
                        }
                    }
                },
                _ => match i {
                    0 => {
                        if hv != 0x11 && hv != 0x22 {
                            return Err(ERR_UNSUPPORTED_SUBSAMPLING_RATIO);
                        }
                    }
                    1 | 2 => {
                        if hv != 0x11 {
                            return Err(ERR_UNSUPPORTED_SUBSAMPLING_RATIO);
                        }
                    }
                    _ => {
                        if self.comp[0].h != h || self.comp[0].v != v {
                            return Err(ERR_UNSUPPORTED_SUBSAMPLING_RATIO);
                        }
                    }
                },
            }

            self.comp[i].h = h;
            self.comp[i].v = v;
        }
        Ok(())
    }

    /// Go's `processDQT` (section B.2.4.1).
    fn process_dqt(&mut self, mut n: i32) -> Res<()> {
        while n > 0 {
            n -= 1;
            let x = self.read_byte()?;
            let tq = x & 0x0f;
            if tq > MAX_TQ {
                return Err(Error::Format("bad Tq value"));
            }
            let tq = tq as usize;
            match x >> 4 {
                0 => {
                    if n < BLOCK_SIZE as i32 {
                        break;
                    }
                    n -= BLOCK_SIZE as i32;
                    let s = self.read_slice(BLOCK_SIZE)?;
                    for (zig, &b) in s[..BLOCK_SIZE].iter().enumerate() {
                        self.quant[tq][UNZIG[zig]] = b as i32;
                    }
                }
                1 => {
                    if n < 2 * BLOCK_SIZE as i32 {
                        break;
                    }
                    n -= 2 * BLOCK_SIZE as i32;
                    let s = self.read_slice(2 * BLOCK_SIZE)?;
                    for zig in 0..BLOCK_SIZE {
                        self.quant[tq][UNZIG[zig]] = (s[2 * zig] as i32) << 8 | s[2 * zig + 1] as i32;
                    }
                }
                _ => return Err(Error::Format("bad Pq value")),
            }
        }
        if n != 0 {
            return Err(Error::Format("DQT has wrong length"));
        }
        Ok(())
    }

    /// Go's `processDRI` (section B.2.4.4).
    fn process_dri(&mut self, n: i32) -> Res<()> {
        if n != 2 {
            return Err(Error::Format("DRI has wrong length"));
        }
        self.read_tmp(0, 2)?;
        self.ri = (self.tmp[0] as i32) << 8 | self.tmp[1] as i32;
        Ok(())
    }

    fn process_app0_marker(&mut self, mut n: i32) -> Res<()> {
        if n < 5 {
            return self.ignore(n as usize);
        }
        self.read_tmp(0, 5)?;
        n -= 5;
        self.jfif = &self.tmp[..5] == b"JFIF\x00";
        if n > 0 {
            return self.ignore(n as usize);
        }
        Ok(())
    }

    fn process_app14_marker(&mut self, mut n: i32) -> Res<()> {
        if n < 12 {
            return self.ignore(n as usize);
        }
        self.read_tmp(0, 12)?;
        n -= 12;
        if &self.tmp[..5] == b"Adobe" {
            self.adobe_transform_valid = true;
            self.adobe_transform = self.tmp[11];
        }
        if n > 0 {
            return self.ignore(n as usize);
        }
        Ok(())
    }

    /// Go's `decoder.decode`. In config mode it returns `Ok(None)` where Go
    /// returns a nil image with a nil error.
    fn decode(&mut self, config_only: bool) -> Res<Option<Image>> {
        // Check for the Start Of Image marker.
        self.read_tmp(0, 2)?;
        if self.tmp[0] != 0xff || self.tmp[1] != SOI_MARKER {
            return Err(Error::Format("missing SOI marker"));
        }

        // Process the remaining segments until the End Of Image marker.
        loop {
            self.read_tmp(0, 2)?;
            while self.tmp[0] != 0xff {
                // Extraneous data is silently ignored (as libjpeg does).
                self.tmp[0] = self.tmp[1];
                self.tmp[1] = self.read_byte()?;
            }
            let mut marker = self.tmp[1];
            if marker == 0 {
                // Treat "\xff\x00" as extraneous data.
                continue;
            }
            while marker == 0xff {
                // Fill bytes (section B.1.1.2).
                marker = self.read_byte()?;
            }
            if marker == EOI_MARKER {
                break;
            }
            if (RST0_MARKER..=RST7_MARKER).contains(&marker) {
                // A stray restart marker after the final ECS is ignored.
                continue;
            }

            // The segment length includes its own 2 bytes.
            self.read_tmp(0, 2)?;
            let n = ((self.tmp[0] as i32) << 8 | self.tmp[1] as i32) - 2;
            if n < 0 {
                return Err(Error::Format("short segment length"));
            }

            let r = match marker {
                SOF0_MARKER | SOF1_MARKER | SOF2_MARKER => {
                    self.baseline = marker == SOF0_MARKER;
                    self.progressive = marker == SOF2_MARKER;
                    let r = self.process_sof(n);
                    if r.is_ok() {
                        self.scale = pick_scale(self.width, self.height, self.min_side);
                    }
                    if config_only && self.jfif {
                        return r.map(|_| None);
                    }
                    r
                }
                DHT_MARKER => {
                    if config_only {
                        self.ignore(n as usize)
                    } else {
                        self.process_dht(n)
                    }
                }
                DQT_MARKER => {
                    if config_only {
                        self.ignore(n as usize)
                    } else {
                        self.process_dqt(n)
                    }
                }
                SOS_MARKER => {
                    if config_only {
                        return Ok(None);
                    }
                    self.process_sos(n)
                }
                DRI_MARKER => {
                    if config_only {
                        self.ignore(n as usize)
                    } else {
                        self.process_dri(n)
                    }
                }
                APP0_MARKER => self.process_app0_marker(n),
                APP14_MARKER => self.process_app14_marker(n),
                _ => {
                    if (APP0_MARKER..=APP15_MARKER).contains(&marker) || marker == COM_MARKER {
                        self.ignore(n as usize)
                    } else if marker < 0xc0 {
                        // See Table B.1 "Marker code assignments".
                        Err(Error::Format("unknown marker"))
                    } else {
                        Err(Error::Unsupported("unknown marker"))
                    }
                }
            };
            r?;
        }

        if self.progressive {
            self.reconstruct_progressive_image()?;
        }
        if let Some(img) = self.img1.take() {
            return Ok(Some(Image::Gray(img)));
        }
        if self.img3.is_some() {
            if self.black_pix.is_some() {
                return self.apply_black().map(Some);
            } else if self.is_rgb() {
                return Ok(Some(self.convert_to_rgb()));
            }
            return Ok(Some(Image::YCbCr(self.img3.take().unwrap())));
        }
        Err(Error::Format("missing SOS marker"))
    }

    /// Go's `applyBlack`: combines img3 and blackPix into a CMYK image. Adobe
    /// CMYK JPEG images are inverted (255 means no ink).
    fn apply_black(&mut self) -> Res<Image> {
        if !self.adobe_transform_valid {
            return Err(Error::Unsupported(
                "unknown color model: 4-component JPEG doesn't have Adobe APP14 metadata",
            ));
        }
        let img3 = self.img3.as_ref().unwrap();
        let black = self.black_pix.as_ref().unwrap();
        let bs = self.black_stride;
        let bounds = img3.rect;

        if self.adobe_transform != ADOBE_TRANSFORM_UNKNOWN {
            // YCbCrK: convert the YCbCr part to RGB (imageutil.DrawYCbCr; only
            // 4:4:4 and 4:2:0 reach here) and put the inverted K in the fourth
            // channel.
            let mut img = Plain::new(bounds, 4);
            for y in bounds.min_y..bounds.max_y {
                let row = (y - bounds.min_y) as usize * img.stride;
                for (xi, x) in (bounds.min_x..bounds.max_x).enumerate() {
                    let yi = img3.y_offset(x, y);
                    let ci = img3.c_offset(x, y);
                    let (r, g, b) = ycbcr_to_rgb(img3.y[yi], img3.cb[ci], img3.cr[ci]);
                    let p = &mut img.pix[row + 4 * xi..row + 4 * xi + 4];
                    p[0] = r;
                    p[1] = g;
                    p[2] = b;
                    p[3] = 255 - black[(y - bounds.min_y) as usize * bs + xi];
                }
            }
            return Ok(Image::Cmyk(img));
        }

        // CMYK: interleave the separate (possibly subsampled) channels.
        let mut img = Plain::new(bounds, 4);
        let translations: [(&[u8], usize); 4] = [
            (&img3.y, img3.y_stride),
            (&img3.cb, img3.c_stride),
            (&img3.cr, img3.c_stride),
            (black, bs),
        ];
        for (t, &(src, stride)) in translations.iter().enumerate() {
            let subsample = self.comp[t].h != self.comp[0].h || self.comp[t].v != self.comp[0].v;
            let mut i_base = 0usize;
            for y in bounds.min_y..bounds.max_y {
                let mut sy = (y - bounds.min_y) as usize;
                if subsample {
                    sy /= 2;
                }
                let mut i = i_base + t;
                for x in bounds.min_x..bounds.max_x {
                    let mut sx = (x - bounds.min_x) as usize;
                    if subsample {
                        sx /= 2;
                    }
                    img.pix[i] = 255 - src[sy * stride + sx];
                    i += 4;
                }
                i_base += img.stride;
            }
        }
        Ok(Image::Cmyk(img))
    }

    fn is_rgb(&self) -> bool {
        if self.jfif {
            return false;
        }
        if self.adobe_transform_valid && self.adobe_transform == ADOBE_TRANSFORM_UNKNOWN {
            // Adobe transform 0 means Unknown (in practice RGB).
            return true;
        }
        self.comp[0].c == b'R' && self.comp[1].c == b'G' && self.comp[2].c == b'B'
    }

    fn convert_to_rgb(&self) -> Image {
        let img3 = self.img3.as_ref().unwrap();
        let c_scale = self.comp[0].h / self.comp[1].h;
        let bounds = img3.rect;
        let mut img = Plain::new(bounds, 4);
        let w = bounds.dx().max(0) as usize;
        for y in bounds.min_y..bounds.max_y {
            let po = img.offset(bounds.min_x, y, 4);
            let yo = img3.y_offset(bounds.min_x, y);
            let co = img3.c_offset(bounds.min_x, y);
            for i in 0..w {
                img.pix[po + 4 * i] = img3.y[yo + i];
                img.pix[po + 4 * i + 1] = img3.cb[co + i / c_scale];
                img.pix[po + 4 * i + 2] = img3.cr[co + i / c_scale];
                img.pix[po + 4 * i + 3] = 255;
            }
        }
        Image::Rgba(img)
    }

    // ---- scan.go ----

    /// Go's `makeImg`: allocates the MCU-aligned buffers and keeps the
    /// `SubImage(Rect(0, 0, width, height))` view of them.
    fn make_img(&mut self, mxx: usize, myy: usize) {
        let s = self.scale;
        // Samples per block side.
        let bn = 8 / s;
        let view = Rect::wh(div_ceil_i32(self.width, s), div_ceil_i32(self.height, s));
        if self.n_comp == 1 {
            let full = Rect::wh((bn * mxx) as i32, (bn * myy) as i32);
            self.img1 = Some(if intersect(view, full).empty() {
                // Go's Gray.SubImage returns &Gray{} for an empty rectangle.
                Plain { pix: Vec::new(), stride: 0, rect: Rect::default() }
            } else {
                let m = Plain::new(full, 1);
                Plain { pix: m.pix, stride: m.stride, rect: view }
            });
            return;
        }

        let h0 = self.comp[0].h;
        let v0 = self.comp[0].v;
        let h_ratio = h0 / self.comp[1].h;
        let v_ratio = v0 / self.comp[1].v;
        let ratio = match h_ratio << 4 | v_ratio {
            0x11 => Subsample::R444,
            0x12 => Subsample::R440,
            0x21 => Subsample::R422,
            0x22 => Subsample::R420,
            0x41 => Subsample::R411,
            0x42 => Subsample::R410,
            _ => unreachable!(),
        };
        let full = Rect::wh((bn * h0 * mxx) as i32, (bn * v0 * myy) as i32);
        let m = if intersect(view, full).empty() {
            // Go's YCbCr.SubImage keeps only the ratio for an empty rectangle.
            YCbCr { y: Vec::new(), cb: Vec::new(), cr: Vec::new(), y_stride: 0, c_stride: 0, ratio, rect: Rect::default() }
        } else {
            let mut m = YCbCr::new(full, ratio);
            m.rect = view;
            m
        };
        self.img3 = Some(m);

        if self.n_comp == 4 {
            let (h3, v3) = (self.comp[3].h, self.comp[3].v);
            self.black_pix = Some(vec![0u8; bn * h3 * mxx * bn * v3 * myy]);
            self.black_stride = bn * h3 * mxx;
        }
    }

    /// Decodes one block of a sequential scan as the code in
    /// [`Decoder::process_sos`] does, but reads bits from `cl` with 64-bit
    /// loads. Bytes are taken in exactly the order and number Go's decoder
    /// would take them, and the bit reader is left in the same state, so
    /// the rest of the decoding cannot tell the difference. Returns false,
    /// changing nothing, when the block might run into the end of `cl` or
    /// hits anything unusual; the slow path then decodes it and reports
    /// the same errors as Go.
    fn fast_block(&mut self, cl: &Clean, cur: &mut usize, td: usize, ta: usize, dc: &mut i32, b: &mut Block) -> bool {
        // The clean index of the read position.
        let start = cl.start;
        while *cur < cl.stuffed.len() && start + cl.stuffed[*cur] + *cur < self.i {
            *cur += 1;
        }
        if self.i < start {
            return false;
        }
        let k0 = self.i - start - *cur;
        if k0 + FAST_BLOCK_BYTES > cl.len {
            return false;
        }
        if self.huff[DC_TABLE][td].n_codes == 0 || self.huff[AC_TABLE][ta].n_codes == 0 {
            return false;
        }
        let dct = T { lut: &self.huff[DC_TABLE][td].lut, slot: &self.l2_slot[DC_TABLE][td], l2: &self.l2[DC_TABLE][td] };
        let act = T { lut: &self.huff[AC_TABLE][ta].lut, slot: &self.l2_slot[AC_TABLE][ta], l2: &self.l2[AC_TABLE][ta] };
        // r: bits read, c: bits used, both from the start of cl.
        let mut r = 8 * k0;
        let mut c = r - self.bits.n as usize;

        struct T<'h> {
            lut: &'h [u16; 1 << LUT_SIZE],
            slot: &'h [u8; 256],
            l2: &'h [u16],
        }
        #[inline(always)]
        fn huff(cl: &Clean, h: &T, r: &mut usize, c: &mut usize) -> Option<u8> {
            if *r - *c < 8 {
                *r += 8;
            }
            let bits = cl.peek(*c, 16) as usize;
            let v = h.lut[bits >> 8];
            if v != 0 {
                *c += ((v & 0xff) - 1) as usize;
                return Some((v >> 8) as u8);
            }
            let slot = h.slot[bits >> 8] as usize;
            let v = *h.l2.get((slot.wrapping_sub(1) << 8) | (bits & 0xff))?;
            if v == 0 {
                return None;
            }
            let l = (v >> 8) as usize;
            while *r - *c < l {
                *r += 8;
            }
            *c += l;
            Some(v as u8)
        }
        #[inline(always)]
        fn extend(cl: &Clean, t: u8, r: &mut usize, c: &mut usize) -> i32 {
            let t = t as usize;
            while *r - *c < t {
                *r += 8;
            }
            if t == 0 {
                return 0;
            }
            let mut x = cl.peek(*c, t as u32) as i32;
            *c += t;
            if x < (1 << t) >> 1 {
                x += ((-1i32) << t) + 1;
            }
            x
        }

        let mut blk = [0i32; BLOCK_SIZE];
        let Some(value) = huff(cl, &dct, &mut r, &mut c) else { return false };
        if value > 16 {
            return false;
        }
        let new_dc = dc.wrapping_add(extend(cl, value, &mut r, &mut c));
        blk[0] = new_dc;
        let mut zig = 1i32;
        while zig <= 63 {
            let Some(value) = huff(cl, &act, &mut r, &mut c) else { return false };
            let val0 = value >> 4;
            let val1 = value & 0x0f;
            if val1 != 0 {
                zig += val0 as i32;
                if zig > 63 {
                    break;
                }
                blk[UNZIG[zig as usize]] = extend(cl, val1, &mut r, &mut c);
            } else {
                if val0 != 0x0f {
                    // An end-of-band run in a sequential scan: Go sets
                    // eob_run and leaves it for the slow path; let it do so.
                    if val0 != 0 {
                        return false;
                    }
                    break;
                }
                zig += 0x0f;
            }
            zig += 1;
        }

        // Commit: the same state Go's byte-at-a-time reader would have.
        let k = r / 8;
        if k > k0 {
            let mut st = *cur;
            while st < cl.stuffed.len() && cl.stuffed[st] < k {
                st += 1;
            }
            self.i = start + k + st;
            self.n_unreadable = if st > 0 && cl.stuffed[st - 1] == k - 1 { 2 } else { 1 };
            let mut a = 0u32;
            for j in k.saturating_sub(4)..k {
                a = a << 8 | cl.buf[j] as u32;
            }
            self.bits.a = a;
        }
        let n = (r - c) as i32;
        self.bits.n = n;
        self.bits.m = if n > 0 { 1 << (n - 1) } else { 0 };
        *dc = new_dc;
        *b = blk;
        true
    }

    /// Go's `processSOS` (section B.2.3).
    fn process_sos(&mut self, n: i32) -> Res<()> {
        if self.n_comp == 0 {
            return Err(Error::Format("missing SOF marker"));
        }
        if n < 6 || (4 + 2 * self.n_comp as i32) < n || n % 2 != 0 {
            return Err(Error::Format("SOS has wrong length"));
        }
        self.read_tmp(0, n as usize)?;
        let n_comp = self.tmp[0] as usize;
        if n as usize != 4 + 2 * n_comp {
            return Err(Error::Format("SOS length inconsistent with number of components"));
        }
        let mut scan = [ScanComp::default(); MAX_COMPONENTS];
        let mut total_hv = 0usize;
        for i in 0..n_comp {
            let cs = self.tmp[1 + 2 * i]; // Component selector.
            let mut comp_index: i32 = -1;
            for (j, comp) in self.comp[..self.n_comp].iter().enumerate() {
                if cs == comp.c {
                    comp_index = j as i32;
                }
            }
            if comp_index < 0 {
                return Err(Error::Format("unknown component selector"));
            }
            scan[i].comp_index = comp_index as usize;
            for j in 0..i {
                if scan[i].comp_index == scan[j].comp_index {
                    return Err(Error::Format("repeated component selector"));
                }
            }
            let ci = comp_index as usize;
            total_hv += self.comp[ci].h * self.comp[ci].v;

            // The baseline t <= 1 restriction is specified in table B.3.
            scan[i].td = self.tmp[2 + 2 * i] >> 4;
            let t = scan[i].td;
            if t > MAX_TH || (self.baseline && t > 1) {
                return Err(Error::Format("bad Td value"));
            }
            scan[i].ta = self.tmp[2 + 2 * i] & 0x0f;
            let t = scan[i].ta;
            if t > MAX_TH || (self.baseline && t > 1) {
                return Err(Error::Format("bad Ta value"));
            }
        }
        if self.n_comp > 1 && total_hv > 10 {
            return Err(Error::Format("total sampling factors too large"));
        }

        // Spectral selection bounds and successive approximation bits (Ss, Se, Ah, Al).
        let (mut zig_start, mut zig_end, mut ah, mut al) = (0i32, BLOCK_SIZE as i32 - 1, 0u32, 0u32);
        if self.progressive {
            zig_start = self.tmp[1 + 2 * n_comp] as i32;
            zig_end = self.tmp[2 + 2 * n_comp] as i32;
            ah = (self.tmp[3 + 2 * n_comp] >> 4) as u32;
            al = (self.tmp[3 + 2 * n_comp] & 0x0f) as u32;
            if (zig_start == 0 && zig_end != 0) || zig_start > zig_end || BLOCK_SIZE as i32 <= zig_end {
                return Err(Error::Format("bad spectral selection bounds"));
            }
            if zig_start != 0 && n_comp != 1 {
                return Err(Error::Format("progressive AC coefficients for more than one component"));
            }
            if ah != 0 && ah != al + 1 {
                return Err(Error::Format("bad successive approximation values"));
            }
        }

        // mxx and myy are the number of MCUs in the image.
        let (h0, v0) = (self.comp[0].h, self.comp[0].v);
        let width = self.width as usize;
        let height = self.height as usize;
        let mxx = width.div_ceil(8 * h0);
        let myy = height.div_ceil(8 * v0);
        if self.img1.is_none() && self.img3.is_none() {
            self.make_img(mxx, myy);
        }
        if self.progressive {
            for s in scan.iter().take(n_comp) {
                let ci = s.comp_index;
                if self.prog_coeffs[ci].is_none() {
                    let len = mxx * myy * self.comp[ci].h * self.comp[ci].v;
                    self.prog_coeffs[ci] = Some(vec![[0i32; BLOCK_SIZE]; len]);
                }
            }
        }

        self.bits = Bits::default();
        // Sequential scans take the fast path where they can.
        let fast = !self.progressive && !self.slow_only;
        let mut cl = if fast { Clean::new(self.data, self.i) } else { Clean::default() };
        let mut cur = 0usize;
        let mut mcu: usize = 0;
        let mut expected_rst = RST0_MARKER;
        // b holds the decoded coefficients, in natural (not zig-zag) order.
        let mut b: Block;
        let mut dc = [0i32; MAX_COMPONENTS];
        // bx and by are the location of the current block, in units of 8x8 blocks.
        let (mut bx, mut by);
        let mut block_count = 0usize;
        for my in 0..myy {
            for mx in 0..mxx {
                for s in scan.iter().take(n_comp) {
                    let comp_index = s.comp_index;
                    let hi = self.comp[comp_index].h;
                    let vi = self.comp[comp_index].v;
                    for j in 0..hi * vi {
                        // Interleaved scans visit the blocks MCU by MCU;
                        // non-interleaved scans go left to right, top to
                        // bottom, and skip blocks outside the image.
                        if n_comp != 1 {
                            bx = hi * mx + j % hi;
                            by = vi * my + j / hi;
                        } else {
                            let q = mxx * hi;
                            bx = block_count % q;
                            by = block_count / q;
                            block_count += 1;
                            if bx * 8 >= width || by * 8 >= height {
                                continue;
                            }
                        }

                        // Load the previous partially decoded coefficients, if applicable.
                        if self.progressive {
                            b = self.prog_coeffs[comp_index].as_ref().unwrap()[by * mxx * hi + bx];
                        } else {
                            b = [0; BLOCK_SIZE];
                        }

                        if fast
                            && self.eob_run == 0
                            && self.fast_block(&cl, &mut cur, s.td as usize, s.ta as usize, &mut dc[comp_index], &mut b)
                        {
                        } else if ah != 0 {
                            self.refine(&mut b, s.ta as usize, zig_start, zig_end, 1i32 << al)?;
                        } else {
                            let mut zig = zig_start;
                            if zig == 0 {
                                zig += 1;
                                // Decode the DC coefficient (section F.2.2.1).
                                let value = self.decode_huffman(DC_TABLE, s.td as usize)?;
                                if value > 16 {
                                    return Err(Error::Unsupported("excessive DC component"));
                                }
                                let dc_delta = self.receive_extend(value)?;
                                dc[comp_index] = dc[comp_index].wrapping_add(dc_delta);
                                b[0] = dc[comp_index].wrapping_shl(al);
                            }

                            if zig <= zig_end && self.eob_run > 0 {
                                self.eob_run -= 1;
                            } else {
                                // Decode the AC coefficients (section F.2.2.2).
                                let ta = s.ta as usize;
                                while zig <= zig_end {
                                    let value = self.decode_huffman(AC_TABLE, ta)?;
                                    let val0 = value >> 4;
                                    let val1 = value & 0x0f;
                                    if val1 != 0 {
                                        zig += val0 as i32;
                                        if zig > zig_end {
                                            break;
                                        }
                                        let ac = self.receive_extend(val1)?;
                                        b[UNZIG[zig as usize]] = ac.wrapping_shl(al);
                                    } else {
                                        if val0 != 0x0f {
                                            self.eob_run = 1u16 << val0;
                                            if val0 != 0 {
                                                let bits = self.decode_bits(val0 as i32)?;
                                                self.eob_run |= bits as u16;
                                            }
                                            self.eob_run = self.eob_run.wrapping_sub(1);
                                            break;
                                        }
                                        zig += 0x0f;
                                    }
                                    zig += 1;
                                }
                            }
                        }

                        if self.progressive {
                            // Save the coefficients; blocks are reconstructed after all scans.
                            self.prog_coeffs[comp_index].as_mut().unwrap()[by * mxx * hi + bx] = b;
                            continue;
                        }
                        self.reconstruct_block(&b, bx, by, comp_index)?;
                    }
                }
                mcu += 1;
                if self.ri > 0 && mcu.is_multiple_of(self.ri as usize) && mcu < mxx * myy {
                    // The RST marker should follow; for corrupt input, try to resynchronize.
                    self.read_tmp(0, 2)?;
                    if self.tmp[0] != 0xff || self.tmp[1] != expected_rst {
                        self.find_rst(expected_rst)?;
                    }
                    expected_rst += 1;
                    if expected_rst == RST7_MARKER + 1 {
                        expected_rst = RST0_MARKER;
                    }
                    // Reset the Huffman decoder, the DC predictors (F.2.1.3.1)
                    // and the progressive state (G.1.2.2).
                    self.bits = Bits::default();
                    dc = [0; MAX_COMPONENTS];
                    self.eob_run = 0;
                    if fast {
                        cl = Clean::new(self.data, self.i);
                        cur = 0;
                    }
                }
            }
        }
        Ok(())
    }

    /// Go's `refine`: a successive approximation refinement block (G.1.2).
    fn refine(&mut self, b: &mut Block, ta: usize, zig_start: i32, zig_end: i32, delta: i32) -> Res<()> {
        // Refining a DC component is trivial.
        if zig_start == 0 {
            if zig_end != 0 {
                unreachable!();
            }
            let bit = self.decode_bit()?;
            if bit {
                b[0] |= delta;
            }
            return Ok(());
        }

        // Refining AC components (sections G.1.2.2 and G.1.2.3).
        let mut zig = zig_start;
        if self.eob_run == 0 {
            while zig <= zig_end {
                let mut z: i32 = 0;
                let value = self.decode_huffman(AC_TABLE, ta)?;
                let val0 = value >> 4;
                let val1 = value & 0x0f;

                match val1 {
                    0 => {
                        if val0 != 0x0f {
                            self.eob_run = 1u16 << val0;
                            if val0 != 0 {
                                let bits = self.decode_bits(val0 as i32)?;
                                self.eob_run |= bits as u16;
                            }
                            break;
                        }
                    }
                    1 => {
                        z = delta;
                        let bit = self.decode_bit()?;
                        if !bit {
                            z = -z;
                        }
                    }
                    _ => return Err(Error::Format("unexpected Huffman code")),
                }

                zig = self.refine_non_zeroes(b, zig, zig_end, val0 as i32, delta)?;
                if zig > zig_end {
                    return Err(Error::Format("too many coefficients"));
                }
                if z != 0 {
                    b[UNZIG[zig as usize]] = z;
                }
                zig += 1;
            }
        }
        if self.eob_run > 0 {
            self.eob_run -= 1;
            self.refine_non_zeroes(b, zig, zig_end, -1, delta)?;
        }
        Ok(())
    }

    /// Go's `refineNonZeroes`: refines non-zero entries of b in zig-zag
    /// order. If nz >= 0, the first nz zero entries are skipped over.
    fn refine_non_zeroes(&mut self, b: &mut Block, mut zig: i32, zig_end: i32, mut nz: i32, delta: i32) -> Res<i32> {
        while zig <= zig_end {
            let u = UNZIG[zig as usize];
            if b[u] == 0 {
                if nz == 0 {
                    break;
                }
                nz -= 1;
                zig += 1;
                continue;
            }
            let bit = self.decode_bit()?;
            if bit {
                if b[u] >= 0 {
                    b[u] = b[u].wrapping_add(delta);
                } else {
                    b[u] = b[u].wrapping_sub(delta);
                }
            }
            zig += 1;
        }
        Ok(zig)
    }

    fn reconstruct_progressive_image(&mut self) -> Res<()> {
        let h0 = self.comp[0].h;
        let width = self.width as usize;
        let height = self.height as usize;
        let mxx = width.div_ceil(8 * h0);
        for i in 0..self.n_comp {
            let Some(coeffs) = self.prog_coeffs[i].take() else { continue };
            let v = 8 * self.comp[0].v / self.comp[i].v;
            let h = 8 * self.comp[0].h / self.comp[i].h;
            let stride = mxx * self.comp[i].h;
            let mut by = 0;
            while by * v < height {
                let mut bx = 0;
                while bx * h < width {
                    self.reconstruct_block(&coeffs[by * stride + bx], bx, by, i)?;
                    bx += 1;
                }
                by += 1;
            }
        }
        Ok(())
    }

    /// Go's `reconstructBlock`: dequantize, IDCT, level shift and store.
    fn reconstruct_block(&mut self, b: &Block, bx: usize, by: usize, comp_index: usize) -> Res<()> {
        let qt = &self.quant[self.comp[comp_index].tq as usize];
        let (dst, stride): (&mut [u8], usize) = if self.n_comp == 1 {
            let img = self.img1.as_mut().unwrap();
            (&mut img.pix, img.stride)
        } else {
            match comp_index {
                0 => {
                    let img = self.img3.as_mut().unwrap();
                    (&mut img.y, img.y_stride)
                }
                1 => {
                    let img = self.img3.as_mut().unwrap();
                    (&mut img.cb, img.c_stride)
                }
                2 => {
                    let img = self.img3.as_mut().unwrap();
                    (&mut img.cr, img.c_stride)
                }
                3 => (self.black_pix.as_mut().unwrap(), self.black_stride),
                _ => return Err(Error::Unsupported("too many components")),
            }
        };
        // Dequantize, IDCT, level shift by +128, clip to [0, 255], and write
        // to dst.
        if self.scale == 1 {
            idct_store(b, qt, &mut dst[8 * (by * stride + bx)..], stride);
        } else {
            let bn = 8 / self.scale;
            idct_reduced(b, qt, bn, &mut dst[bn * (by * stride + bx)..], stride);
        }
        Ok(())
    }

    /// Go's `findRST`: advances past the next RST marker matching
    /// `expected_rst`. Precondition: tmp[..2] holds the next two bytes.
    fn find_rst(&mut self, expected_rst: u8) -> Res<()> {
        loop {
            let mut i = 0;
            if self.tmp[0] == 0xff {
                if self.tmp[1] == expected_rst {
                    return Ok(());
                } else if self.tmp[1] == 0xff {
                    i = 1;
                } else if self.tmp[1] != 0x00 {
                    return Err(Error::Format("bad RST marker"));
                }
            } else if self.tmp[1] == 0xff {
                self.tmp[0] = 0xff;
                i = 1;
            }
            self.read_tmp(i, 2)?;
        }
    }
}

fn intersect(a: Rect, b: Rect) -> Rect {
    Rect::new(a.min_x.max(b.min_x), a.min_y.max(b.min_y), a.max_x.min(b.max_x), a.max_y.min(b.max_y))
}

// ---- dct.go (Go 1.25+: Loeffler-Lightenberg-Moschytz IDCT) ----

type W = Wrapping<i32>;

// 60-bit fixed-point constants, as in Go's dct.go.
const COS1: u64 = 1130768441178740757;
const SIN1: u64 = 224923827593068887;
const COS3: u64 = 958619196450722178;
const SIN3: u64 = 640528868967736374;
const SQRT2INV: u64 = 815238614083298888;
const SQRT2INV_COS6: u64 = 311978311033955632;
const SQRT2INV_SIN6: u64 = 753182269664427492;

/// Go's `c`: rounds a 60-bit fixed-point constant to `bits` bits.
const fn c(x: u64, bits: u32) -> W {
    Wrapping(((x + (1 << (59 - bits))) >> (60 - bits)) as i32)
}

/// Go's `dctBox`: a 3-multiply rotation and scaling.
#[cfg(test)]
#[inline(always)]
fn dct_box(x0: W, x1: W, kcos: W, ksin: W) -> (W, W) {
    let ksum = kcos * (x0 + x1);
    (ksum + (ksin - kcos) * x1, ksum - (kcos + ksin) * x0)
}

/// Go's `idct` (rows, then columns) on the dequantized block, with the
/// level shift and clipping of `reconstructBlock`, writing 8 rows of 8 pixels
/// to `dst` at `stride`. The arithmetic is Go's, wrapping int32, done for
/// eight rows or columns at once.
fn idct_store(b: &Block, qt: &Block, dst: &mut [u8], stride: usize) {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2")]
        unsafe fn avx2(b: &Block, qt: &Block, dst: &mut [u8], stride: usize) {
            idct_store_lanes(b, qt, dst, stride, |m| transpose_avx2(m))
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the CPU supports AVX2.
            return unsafe { avx2(b, qt, dst, stride) };
        }
    }
    idct_store_lanes(b, qt, dst, stride, transpose)
}

/// Eight columns at once, one per lane.
type L = [i32; 8];

#[inline(always)]
fn ladd(a: L, b: L) -> L {
    std::array::from_fn(|i| a[i].wrapping_add(b[i]))
}
#[inline(always)]
fn lsub(a: L, b: L) -> L {
    std::array::from_fn(|i| a[i].wrapping_sub(b[i]))
}
#[inline(always)]
fn lshl(a: L, n: u32) -> L {
    std::array::from_fn(|i| a[i].wrapping_shl(n))
}
#[inline(always)]
fn lshr(a: L, n: u32) -> L {
    std::array::from_fn(|i| a[i] >> n)
}
#[inline(always)]
fn lmul(a: L, k: W) -> L {
    std::array::from_fn(|i| a[i].wrapping_mul(k.0))
}
#[inline(always)]
fn lbox(x0: L, x1: L, kcos: W, ksin: W) -> (L, L) {
    let ksum = lmul(ladd(x0, x1), kcos);
    (ladd(ksum, lmul(x1, ksin - kcos)), lsub(ksum, lmul(x0, kcos + ksin)))
}

/// Go's `idctRows` for all rows: lane `i` is row `i`, and `x[k]` holds
/// column `k`. Returns the columns of the result.
#[inline(always)]
fn idct_rows_lanes(x: [L; 8]) -> [L; 8] {
    let [mut x0, mut x7, mut x2, mut x5, mut x1, mut x6, mut x3, mut x4] = x;

    // Stages 4, 3, 2: x0, x1, x2, x3.
    x0 = lshl(x0, 17);
    x1 = lshl(x1, 17);
    (x0, x1) = (ladd(x0, x1), lsub(x0, x1));
    (x2, x3) = lbox(x2, x3, c(SQRT2INV_COS6, 18), -c(SQRT2INV_SIN6, 18));
    (x1, x2) = (ladd(x1, x2), lsub(x1, x2));
    (x0, x3) = (ladd(x0, x3), lsub(x0, x3));

    // Stages 4, 3, 2: x4, x5, x6, x7.
    x4 = lshl(x4, 7);
    x7 = lshl(x7, 7);
    (x7, x4) = (ladd(x7, x4), lsub(x7, x4));
    x6 = lmul(x6, c(SQRT2INV, 8));
    x5 = lmul(x5, c(SQRT2INV, 8));
    (x7, x5) = (ladd(x7, x5), lsub(x7, x5));
    (x4, x6) = (ladd(x4, x6), lsub(x4, x6));
    (x4, x7) = lbox(lshr(x4, 2), lshr(x7, 2), c(COS3, 12), -c(SIN3, 12));
    (x5, x6) = lbox(lshr(x5, 2), lshr(x6, 2), c(COS1, 12), -c(SIN1, 12));

    // Stage 1.
    (x0, x7) = (ladd(x0, x7), lsub(x0, x7));
    (x1, x6) = (ladd(x1, x6), lsub(x1, x6));
    (x2, x5) = (ladd(x2, x5), lsub(x2, x5));
    (x3, x4) = (ladd(x3, x4), lsub(x3, x4));
    [x0, x1, x2, x3, x4, x5, x6, x7]
}

/// Go's `idctCols` for all columns: lane `i` is column `i`, and `x[k]`
/// holds row `k`. Returns the rows of the result.
#[inline(always)]
fn idct_cols_lanes(x: [L; 8]) -> [L; 8] {
    let [mut x0, mut x7, mut x2, mut x5, mut x1, mut x6, mut x3, mut x4] = x;

    // Add 0.5 to the DC signal so the final shifts round.
    x0 = ladd(x0, [1 << 19; 8]);

    // Stages 4, 3, 2: x0, x1, x2, x3.
    (x0, x1) = (lshr(ladd(x0, x1), 2), lshr(lsub(x0, x1), 2));
    (x2, x3) = lbox(lshr(x2, 13), lshr(x3, 13), c(SQRT2INV_COS6, 12), -c(SQRT2INV_SIN6, 12));
    (x1, x2) = (ladd(x1, x2), lsub(x1, x2));
    (x0, x3) = (ladd(x0, x3), lsub(x0, x3));

    // Stages 4, 3, 2: x4, x5, x6, x7.
    (x7, x4) = (ladd(x7, x4), lsub(x7, x4));
    x5 = lmul(lshr(x5, 13), c(SQRT2INV, 14));
    x6 = lmul(lshr(x6, 13), c(SQRT2INV, 14));
    (x7, x5) = (ladd(x7, x5), lsub(x7, x5));
    (x4, x6) = (ladd(x4, x6), lsub(x4, x6));
    (x4, x7) = lbox(lshr(x4, 14), lshr(x7, 14), c(COS3, 12), -c(SIN3, 12));
    (x5, x6) = lbox(lshr(x5, 14), lshr(x6, 14), c(COS1, 12), -c(SIN1, 12));

    // Stage 1.
    (x0, x7) = (ladd(x0, x7), lsub(x0, x7));
    (x1, x6) = (ladd(x1, x6), lsub(x1, x6));
    (x2, x5) = (ladd(x2, x5), lsub(x2, x5));
    (x3, x4) = (ladd(x3, x4), lsub(x3, x4));
    [x0, x1, x2, x3, x4, x5, x6, x7].map(|v| lshr(v, 18))
}

#[inline(always)]
fn transpose(m: [L; 8]) -> [L; 8] {
    std::array::from_fn(|k| std::array::from_fn(|i| m[i][k]))
}

/// [`transpose`] with AVX2 shuffles.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
fn transpose_avx2(m: [L; 8]) -> [L; 8] {
    use std::arch::x86_64::*;
    // SAFETY: [i32; 8] and __m256i have the same size; loads and stores are
    // unaligned.
    unsafe {
        let r: [__m256i; 8] = std::array::from_fn(|i| _mm256_loadu_si256(m[i].as_ptr() as *const __m256i));
        let t0 = _mm256_unpacklo_epi32(r[0], r[1]);
        let t1 = _mm256_unpackhi_epi32(r[0], r[1]);
        let t2 = _mm256_unpacklo_epi32(r[2], r[3]);
        let t3 = _mm256_unpackhi_epi32(r[2], r[3]);
        let t4 = _mm256_unpacklo_epi32(r[4], r[5]);
        let t5 = _mm256_unpackhi_epi32(r[4], r[5]);
        let t6 = _mm256_unpacklo_epi32(r[6], r[7]);
        let t7 = _mm256_unpackhi_epi32(r[6], r[7]);
        let u0 = _mm256_unpacklo_epi64(t0, t2);
        let u1 = _mm256_unpackhi_epi64(t0, t2);
        let u2 = _mm256_unpacklo_epi64(t1, t3);
        let u3 = _mm256_unpackhi_epi64(t1, t3);
        let u4 = _mm256_unpacklo_epi64(t4, t6);
        let u5 = _mm256_unpackhi_epi64(t4, t6);
        let u6 = _mm256_unpacklo_epi64(t5, t7);
        let u7 = _mm256_unpackhi_epi64(t5, t7);
        let o = [
            _mm256_permute2x128_si256(u0, u4, 0x20),
            _mm256_permute2x128_si256(u1, u5, 0x20),
            _mm256_permute2x128_si256(u2, u6, 0x20),
            _mm256_permute2x128_si256(u3, u7, 0x20),
            _mm256_permute2x128_si256(u0, u4, 0x31),
            _mm256_permute2x128_si256(u1, u5, 0x31),
            _mm256_permute2x128_si256(u2, u6, 0x31),
            _mm256_permute2x128_si256(u3, u7, 0x31),
        ];
        let mut out = [[0i32; 8]; 8];
        for (d, v) in out.iter_mut().zip(o) {
            _mm256_storeu_si256(d.as_mut_ptr() as *mut __m256i, v);
        }
        out
    }
}

/// `qt` is in natural order, so the product per position is Go's
/// `b[unzig[zig]] * qt[zig]`.
#[inline(always)]
fn idct_store_lanes(b: &Block, qt: &Block, dst: &mut [u8], stride: usize, tr: impl Fn([L; 8]) -> [L; 8]) {
    let rows: [L; 8] = std::array::from_fn(|y| std::array::from_fn(|x| b[y * 8 + x].wrapping_mul(qt[y * 8 + x])));
    let out = idct_cols_lanes(tr(idct_rows_lanes(tr(rows))));
    for (y, v) in out.iter().enumerate() {
        let row = &mut dst[y * stride..y * stride + 8];
        for (d, &c) in row.iter_mut().zip(v) {
            // Same as: < -128 gives 0, > 127 gives 255, else c + 128.
            *d = (c.clamp(-128, 127) + 128) as u8;
        }
    }
}

/// Go's `idct`, one row or column at a time, to check the lanes against.
#[cfg(test)]
fn idct_scalar(b: &mut Block) {
    idct_rows_scalar(b);
    idct_cols_scalar(b);
}

/// Go's `idctRows`.
#[cfg(test)]
fn idct_rows_scalar(b: &mut Block) {
    for i in 0..8 {
        let x = &mut b[8 * i..8 * i + 8];
        let mut x0 = Wrapping(x[0]);
        let mut x7 = Wrapping(x[1]);
        let mut x2 = Wrapping(x[2]);
        let mut x5 = Wrapping(x[3]);
        let mut x1 = Wrapping(x[4]);
        let mut x6 = Wrapping(x[5]);
        let mut x3 = Wrapping(x[6]);
        let mut x4 = Wrapping(x[7]);

        // Stages 4, 3, 2: x0, x1, x2, x3.
        x0 <<= 17;
        x1 <<= 17;
        (x0, x1) = (x0 + x1, x0 - x1);
        (x2, x3) = dct_box(x2, x3, c(SQRT2INV_COS6, 18), -c(SQRT2INV_SIN6, 18));
        (x1, x2) = (x1 + x2, x1 - x2);
        (x0, x3) = (x0 + x3, x0 - x3);

        // Stages 4, 3, 2: x4, x5, x6, x7.
        x4 <<= 7;
        x7 <<= 7;
        (x7, x4) = (x7 + x4, x7 - x4);
        x6 *= c(SQRT2INV, 8);
        x5 *= c(SQRT2INV, 8);
        (x7, x5) = (x7 + x5, x7 - x5);
        (x4, x6) = (x4 + x6, x4 - x6);
        (x4, x7) = dct_box(x4 >> 2, x7 >> 2, c(COS3, 12), -c(SIN3, 12));
        (x5, x6) = dct_box(x5 >> 2, x6 >> 2, c(COS1, 12), -c(SIN1, 12));

        // Stage 1.
        (x0, x7) = (x0 + x7, x0 - x7);
        (x1, x6) = (x1 + x6, x1 - x6);
        (x2, x5) = (x2 + x5, x2 - x5);
        (x3, x4) = (x3 + x4, x3 - x4);

        x[0] = x0.0;
        x[1] = x1.0;
        x[2] = x2.0;
        x[3] = x3.0;
        x[4] = x4.0;
        x[5] = x5.0;
        x[6] = x6.0;
        x[7] = x7.0;
    }
}

/// Go's `idctCols` one column at a time, to check the lanes against.
#[cfg(test)]
fn idct_cols_scalar(b: &mut Block) {
    for i in 0..8 {
        let mut x0 = Wrapping(b[i]);
        let mut x7 = Wrapping(b[8 + i]);
        let mut x2 = Wrapping(b[2 * 8 + i]);
        let mut x5 = Wrapping(b[3 * 8 + i]);
        let mut x1 = Wrapping(b[4 * 8 + i]);
        let mut x6 = Wrapping(b[5 * 8 + i]);
        let mut x3 = Wrapping(b[6 * 8 + i]);
        let mut x4 = Wrapping(b[7 * 8 + i]);

        // Add 0.5 to the DC signal so the final shifts round.
        x0 += Wrapping(1 << 19);

        // Stages 4, 3, 2: x0, x1, x2, x3.
        (x0, x1) = ((x0 + x1) >> 2, (x0 - x1) >> 2);
        (x2, x3) = dct_box(x2 >> 13, x3 >> 13, c(SQRT2INV_COS6, 12), -c(SQRT2INV_SIN6, 12));
        (x1, x2) = (x1 + x2, x1 - x2);
        (x0, x3) = (x0 + x3, x0 - x3);

        // Stages 4, 3, 2: x4, x5, x6, x7.
        (x7, x4) = (x7 + x4, x7 - x4);
        x5 = (x5 >> 13) * c(SQRT2INV, 14);
        x6 = (x6 >> 13) * c(SQRT2INV, 14);
        (x7, x5) = (x7 + x5, x7 - x5);
        (x4, x6) = (x4 + x6, x4 - x6);
        (x4, x7) = dct_box(x4 >> 14, x7 >> 14, c(COS3, 12), -c(SIN3, 12));
        (x5, x6) = dct_box(x5 >> 14, x6 >> 14, c(COS1, 12), -c(SIN1, 12));

        // Stage 1.
        (x0, x7) = (x0 + x7, x0 - x7);
        (x1, x6) = (x1 + x6, x1 - x6);
        (x2, x5) = (x2 + x5, x2 - x5);
        (x3, x4) = (x3 + x4, x3 - x4);

        b[i] = (x0 >> 18).0;
        b[8 + i] = (x1 >> 18).0;
        b[2 * 8 + i] = (x2 >> 18).0;
        b[3 * 8 + i] = (x3 >> 18).0;
        b[4 * 8 + i] = (x4 >> 18).0;
        b[5 * 8 + i] = (x5 >> 18).0;
        b[6 * 8 + i] = (x6 >> 18).0;
        b[7 * 8 + i] = (x7 >> 18).0;
    }
}

/// Decodes a JPEG image as Go's `jpeg.Decode` does.
pub fn decode(data: &[u8]) -> Result<Image, String> {
    decode_reduced(data, 0)
}

/// Decodes a JPEG image at 1/2, 1/4 or 1/8 of its size: the smallest of
/// these whose shorter side is still at least `min_side` pixels. Each 8x8
/// block then gives 4x4, 2x2 or 1x1 pixels straight from its lowest
/// frequencies, which skips most of the IDCT work. An image too small for
/// any of them, or `min_side` 0, decodes at full size exactly as [`decode`].
pub fn decode_reduced(data: &[u8], min_side: usize) -> Result<Image, String> {
    let mut d = Decoder::new(data);
    d.min_side = min_side;
    match d.decode(false) {
        Ok(Some(img)) => Ok(img),
        // Not reachable outside config mode.
        Ok(None) => Err(Error::Format("missing SOS marker").message()),
        Err(e) => Err(e.message()),
    }
}

/// Go's `jpeg.DecodeConfig`: (width, height).
pub fn decode_config(data: &[u8]) -> Result<(i32, i32), String> {
    let mut d = Decoder::new(data);
    if let Err(e) = d.decode(true) {
        return Err(e.message());
    }
    match d.n_comp {
        1 | 3 | 4 => Ok((d.width, d.height)),
        _ => Err(Error::Format("missing SOF marker").message()),
    }
}

fn div_ceil_i32(v: i32, s: usize) -> i32 {
    (v.max(0) as usize).div_ceil(s) as i32
}

/// The largest of 8, 4 and 2 that divides both sides and keeps them at
/// least `min_side` pixels; 1 if none does or `min_side` is 0. Dividing
/// both sides keeps every reduced pixel the mean of whole source pixels, so
/// the thumbnail samples the same places as from the full image.
fn pick_scale(width: i32, height: i32, min_side: usize) -> usize {
    if min_side == 0 || width <= 0 || height <= 0 {
        return 1;
    }
    let (w, h) = (width as usize, height as usize);
    [8, 4, 2]
        .into_iter()
        .find(|&s| w % s == 0 && h % s == 0 && w.min(h) / s >= min_side)
        .unwrap_or(1)
}

/// `T[x][u]`: the mean over the x-th run of 8/n samples of the 8-point
/// IDCT basis `C(u)/2 * cos((2i+1)uπ/16)`, for n = 1, 2, 4. Applied along
/// both axes it turns a block's coefficients into the means of its n x n
/// cells: the full IDCT box-filtered, without computing it.
fn reduced_table(n: usize) -> &'static [[f32; 8]; 4] {
    use std::sync::OnceLock;
    static T: [OnceLock<[[f32; 8]; 4]>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];
    let k = match n {
        1 => 0,
        2 => 1,
        _ => 2,
    };
    T[k].get_or_init(|| {
        let s = 8 / n;
        let mut t = [[0f32; 8]; 4];
        for (x, row) in t.iter_mut().enumerate().take(n) {
            for (u, v) in row.iter_mut().enumerate() {
                let c = if u == 0 { std::f64::consts::FRAC_1_SQRT_2 } else { 1.0 };
                let sum: f64 = (s * x..s * x + s)
                    .map(|i| ((2 * i + 1) * u) as f64 * std::f64::consts::PI / 16.0)
                    .map(f64::cos)
                    .sum();
                *v = (c / 2.0 * sum / s as f64) as f32;
            }
        }
        t
    })
}

/// Dequantizes the block, computes the means of its n x n cells of 8/n x
/// 8/n pixels, level shifts by +128, clips and writes them to dst.
fn idct_reduced(b: &Block, qt: &Block, n: usize, dst: &mut [u8], stride: usize) {
    if n == 1 {
        let v = b[0].wrapping_mul(qt[0]) as f32 / 8.0 + 128.0;
        dst[0] = (v + 0.5).floor().clamp(0.0, 255.0) as u8;
        return;
    }
    let t = reduced_table(n);
    // tmp[v][x]: each row of frequencies v reduced along x.
    let mut tmp = [[0f32; 4]; 8];
    for (v, row) in tmp.iter_mut().enumerate() {
        let f: [f32; 8] = std::array::from_fn(|u| b[v * 8 + u].wrapping_mul(qt[v * 8 + u]) as f32);
        if f.iter().all(|&c| c == 0.0) {
            continue;
        }
        for (x, o) in row.iter_mut().enumerate().take(n) {
            *o = f.iter().zip(&t[x]).map(|(a, b)| a * b).sum();
        }
    }
    for y in 0..n {
        for x in 0..n {
            let v: f32 = (0..8).map(|v| tmp[v][x] * t[y][v]).sum::<f32>() + 128.0;
            dst[y * stride + x] = (v + 0.5).floor().clamp(0.0, 255.0) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Go's reconstructBlock step by step: zigzag dequantize, idct one row
    /// or column at a time, clip.
    fn reconstruct_go(b: &Block, qt_zig: &Block) -> [u8; 64] {
        let mut b = *b;
        for zig in 0..BLOCK_SIZE {
            b[UNZIG[zig]] = b[UNZIG[zig]].wrapping_mul(qt_zig[zig]);
        }
        idct_scalar(&mut b);
        b.map(|c| if c < -128 { 0 } else if c > 127 { 255 } else { (c + 128) as u8 })
    }

    #[test]
    fn idct_lanes_match_go() {
        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..20_000 {
            let mut b = [0i32; 64];
            let mut qt_zig = [0i32; 64];
            for k in 0..64 {
                let r = rnd();
                // Mostly small values with many zeros, as in real data, and
                // some huge ones to exercise wrapping.
                b[k] = match r % 8 {
                    0..=3 => 0,
                    4..=6 => (r >> 8) as i32 % 2048,
                    _ => (r >> 16) as i32,
                };
                qt_zig[k] = if round % 3 == 0 { ((r >> 32) % 65536) as i32 } else { ((r >> 32) % 100 + 1) as i32 };
            }
            let mut qt = [0i32; 64];
            for zig in 0..64 {
                qt[UNZIG[zig]] = qt_zig[zig];
            }
            let want = reconstruct_go(&b, &qt_zig);
            for which in 0..2 {
                let mut got = [0u8; 64];
                if which == 0 {
                    idct_store(&b, &qt, &mut got, 8);
                } else {
                    idct_store_lanes(&b, &qt, &mut got, 8, transpose);
                }
                assert_eq!(got, want, "round {round}, path {which}");
            }
        }
    }

    /// FNV-1a 64, as Go's hash/fnv New64a.
    fn fnv64a(b: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for &x in b {
            h ^= x as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }

    // Expected values below were printed by Go 1.26.1's image/jpeg.

    #[test]
    fn progressive_420_matches_go() {
        let data = &crate::goimage::png::testutil::fx(include_bytes!("../../tests/fixtures/jpeg_420_progressive.jpg.xor"))[..];
        assert_eq!(decode_config(data).unwrap(), (17, 9));
        let Image::YCbCr(m) = decode(data).unwrap() else { panic!("want YCbCr") };
        assert_eq!(m.rect, Rect::wh(17, 9));
        assert_eq!(m.ratio, Subsample::R420);
        assert_eq!((m.y_stride, m.c_stride), (32, 16));
        assert_eq!(fnv64a(&m.y), 0xb0c115047533edd9);
        assert_eq!(fnv64a(&m.cb), 0x3ad730f0583b4585);
        assert_eq!(fnv64a(&m.cr), 0x045ef349ac025c13);
        assert_eq!(m.ycbcr_at(0, 0), (25, 179, 121));
        assert_eq!(m.ycbcr_at(5, 3), (90, 150, 159));
        assert_eq!(m.ycbcr_at(16, 8), (55, 146, 185));
    }

    #[test]
    fn restart_422_matches_go() {
        let data = &crate::goimage::png::testutil::fx(include_bytes!("../../tests/fixtures/jpeg_422_restart.jpg.xor"))[..];
        assert_eq!(decode_config(data).unwrap(), (40, 24));
        let Image::YCbCr(m) = decode(data).unwrap() else { panic!("want YCbCr") };
        assert_eq!(m.rect, Rect::wh(40, 24));
        assert_eq!(m.ratio, Subsample::R422);
        assert_eq!((m.y_stride, m.c_stride), (48, 24));
        assert_eq!(fnv64a(&m.y), 0xa6084ad932acd001);
        assert_eq!(fnv64a(&m.cb), 0x72321535d610e629);
        assert_eq!(fnv64a(&m.cr), 0xfe6a052ccc806b76);
        assert_eq!(m.ycbcr_at(0, 0), (22, 135, 113));
        assert_eq!(m.ycbcr_at(5, 3), (97, 139, 93));
        assert_eq!(m.ycbcr_at(39, 23), (135, 168, 132));
    }

    #[test]
    fn adobe_cmyk_matches_go() {
        let data = &crate::goimage::png::testutil::fx(include_bytes!("../../tests/fixtures/jpeg_cmyk_420.jpg.xor"))[..];
        let Image::Cmyk(m) = decode(data).unwrap() else { panic!("want CMYK") };
        assert_eq!(m.rect, Rect::wh(15, 17));
        assert_eq!(m.stride, 60);
        assert_eq!(fnv64a(&m.pix), 0xa7d03a167d52cc96);
        let at = |x: i32, y: i32| {
            let i = m.offset(x, y, 4);
            (m.pix[i], m.pix[i + 1], m.pix[i + 2], m.pix[i + 3])
        };
        assert_eq!(at(0, 0), (252, 233, 250, 251));
        assert_eq!(at(5, 3), (200, 227, 243, 197));
        assert_eq!(at(14, 16), (154, 168, 196, 160));
    }

    #[test]
    fn errors_match_go() {
        let data = &crate::goimage::png::testutil::fx(include_bytes!("../../tests/fixtures/jpeg_420_progressive.jpg.xor"))[..];
        assert_eq!(decode(&data[..data.len() / 2]).unwrap_err(), "unexpected EOF");
        assert_eq!(decode(&[]).unwrap_err(), "unexpected EOF");
        assert_eq!(decode(b"\xff\xd9").unwrap_err(), "invalid JPEG format: missing SOI marker");
        assert_eq!(decode(b"\xff\xd8\xff\xd9").unwrap_err(), "invalid JPEG format: missing SOS marker");
        assert_eq!(decode_config(b"\xff\xd8\xff\xd9").unwrap_err(), "invalid JPEG format: missing SOS marker");
    }

    fn fx(b: &[u8]) -> Vec<u8> {
        crate::goimage::png::testutil::fx(b)
    }

    fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("420 progressive 17x9", fx(include_bytes!("../../tests/fixtures/jpeg_420_progressive.jpg.xor"))),
            ("422 restart 40x24", fx(include_bytes!("../../tests/fixtures/jpeg_422_restart.jpg.xor"))),
            ("cmyk 15x17", fx(include_bytes!("../../tests/fixtures/jpeg_cmyk_420.jpg.xor"))),
            ("420 64x48", fx(include_bytes!("../../tests/fixtures/jpeg_420_64x48.jpg.xor"))),
            ("420 progressive 64x48", fx(include_bytes!("../../tests/fixtures/jpeg_420_64x48_progressive.jpg.xor"))),
            ("gray restart 64x48", fx(include_bytes!("../../tests/fixtures/jpeg_gray_64x48_restart.jpg.xor"))),
            ("420 restart 128x96", fx(include_bytes!("../../tests/fixtures/jpeg_420_128x96_restart.jpg.xor"))),
        ]
    }

    fn decode_slow(data: &[u8], min_side: usize) -> Result<Image, String> {
        let mut d = Decoder::new(data);
        d.min_side = min_side;
        d.slow_only = true;
        match d.decode(false) {
            Ok(Some(img)) => Ok(img),
            Ok(None) => Err(Error::Format("missing SOS marker").message()),
            Err(e) => Err(e.message()),
        }
    }

    fn same(a: &Result<Image, String>, b: &Result<Image, String>) -> bool {
        format!("{a:?}") == format!("{b:?}")
    }

    #[test]
    fn pick_scale_divides_both_sides() {
        assert_eq!(pick_scale(4000, 3000, 256), 8);
        assert_eq!(pick_scale(4000, 3000, 0), 1);
        assert_eq!(pick_scale(1024, 768, 256), 2);
        assert_eq!(pick_scale(2048, 1536, 256), 4);
        assert_eq!(pick_scale(511, 511, 256), 1);
        assert_eq!(pick_scale(4002, 3000, 256), 2);
        assert_eq!(pick_scale(4001, 3000, 256), 1);
        assert_eq!(pick_scale(512, 4000, 256), 2);
        assert_eq!(pick_scale(0, 3000, 1), 1);
    }

    /// The fast block decoder gives exactly what the slow one gives: the
    /// same image or the same error, on whole, cut and damaged files.
    #[test]
    fn fast_path_matches_slow_path() {
        for (name, data) in fixtures() {
            for min_side in [0, 3] {
                assert!(same(&decode_reduced(&data, min_side), &decode_slow(&data, min_side)), "{name}");
                // Every cut for the small files, about 1,500 cuts for the larger one.
                for n in (0..data.len()).step_by(1 + data.len() / 1500) {
                    let cut = &data[..n];
                    assert!(same(&decode_reduced(cut, min_side), &decode_slow(cut, min_side)), "{name} cut at {n}");
                }
            }
            let mut seed = 0x9e3779b97f4a7c15u64;
            for k in 0..400 {
                let mut bad = data.clone();
                for _ in 0..1 + k % 3 {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    let i = (seed as usize) % bad.len();
                    bad[i] = (seed >> 32) as u8;
                }
                assert!(same(&decode_reduced(&bad, 0), &decode_slow(&bad, 0)), "{name} damaged {k}");
            }
        }
    }

    /// One plane of an image: bytes, stride, width, height.
    fn planes(img: &Image) -> Vec<(&[u8], usize, usize, usize)> {
        match img {
            Image::YCbCr(m) => {
                let (w, h, cw, ch) = crate::goimage::ycbcr_size(m.rect, m.ratio);
                let (w, h, cw, ch) = (w as usize, h as usize, cw as usize, ch as usize);
                vec![(&m.y[..], m.y_stride, w, h), (&m.cb[..], m.c_stride, cw, ch), (&m.cr[..], m.c_stride, cw, ch)]
            }
            Image::Gray(m) => vec![(&m.pix[..], m.stride, m.rect.dx() as usize, m.rect.dy() as usize)],
            _ => panic!("unexpected image type"),
        }
    }

    /// Each pixel of a reduced decode is the mean of its s x s cell in the
    /// full decode, give or take 1 for the full decode's own rounding.
    #[test]
    fn reduced_is_box_mean_of_full() {
        for (name, data) in fixtures() {
            let full = decode(&data).unwrap();
            let (w, h) = (full.bounds().dx() as usize, full.bounds().dy() as usize);
            for s in [2usize, 4, 8] {
                if w % s != 0 || h % s != 0 || matches!(full, Image::Cmyk(_)) {
                    continue;
                }
                let red = decode_reduced(&data, w.min(h) / s).unwrap();
                assert_eq!(red.bounds(), Rect::wh((w / s) as i32, (h / s) as i32), "{name} 1/{s}");
                let mut worst = 0i32;
                for ((fp, fs, fw, fh), (rp, rs, rw, rh)) in planes(&full).into_iter().zip(planes(&red)) {
                    for y in 0..rh {
                        for x in 0..rw {
                            if (x + 1) * s > fw || (y + 1) * s > fh {
                                continue;
                            }
                            let mut sum = 0u32;
                            for yy in 0..s {
                                for xx in 0..s {
                                    sum += fp[(y * s + yy) * fs + x * s + xx] as u32;
                                }
                            }
                            let mean = (sum as f64 / (s * s) as f64).round() as i32;
                            worst = worst.max((rp[y * rs + x] as i32 - mean).abs());
                        }
                    }
                }
                assert!(worst <= 1, "{name} 1/{s}: off by {worst}");
            }
        }
    }
}
