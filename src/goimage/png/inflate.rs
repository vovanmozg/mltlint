//! Port of the parts of Go's standard library that `image/png` reads its
//! pixel data through: `bufio.Reader`, `compress/zlib` (reader) and
//! `compress/flate` (decompressor).
//!
//! The port keeps Go's read pattern byte for byte, because `image/png`'s
//! "too much pixel data" check depends on how far `bufio` read ahead, and
//! its success or failure on damaged files depends on exactly which bytes
//! flate consumes and which streams it rejects.

use std::sync::OnceLock;

/// The Go errors these readers pass around.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoErr {
    /// `io.EOF`
    Eof,
    /// `io.ErrUnexpectedEOF`
    UnexpectedEof,
    /// `io.ErrNoProgress`
    NoProgress,
    /// Any other error, by its `Error()` text.
    Msg(String),
}

impl GoErr {
    pub fn text(&self) -> String {
        match self {
            GoErr::Eof => "EOF".into(),
            GoErr::UnexpectedEof => "unexpected EOF".into(),
            GoErr::NoProgress => "multiple Read calls return no data or error".into(),
            GoErr::Msg(s) => s.clone(),
        }
    }
}

/// Go's `noEOF`.
fn no_eof(e: GoErr) -> GoErr {
    if e == GoErr::Eof {
        GoErr::UnexpectedEof
    } else {
        e
    }
}

/// A Go `io.Reader`: `Read` returns the count and an optional error.
pub trait GoRead {
    fn read(&mut self, p: &mut [u8]) -> (usize, Option<GoErr>);
}

/// Go's `io.ReadFull`.
pub fn read_full<R: GoRead + ?Sized>(r: &mut R, buf: &mut [u8]) -> (usize, Option<GoErr>) {
    let min = buf.len();
    let mut n = 0;
    let mut err = None;
    while n < min && err.is_none() {
        let (nn, e) = r.read(&mut buf[n..]);
        n += nn;
        err = e;
    }
    if n >= min {
        err = None;
    } else if n > 0 && err == Some(GoErr::Eof) {
        err = Some(GoErr::UnexpectedEof);
    }
    (n, err)
}

const BUFIO_SIZE: usize = 4096;
const MAX_CONSECUTIVE_EMPTY_READS: usize = 100;

/// Go's `bufio.Reader` with the default 4096-byte buffer (only the methods
/// flate and zlib use: `Read` and `ReadByte`).
pub struct BufReader<R: GoRead> {
    pub rd: R,
    buf: Box<[u8; BUFIO_SIZE]>,
    r: usize,
    w: usize,
    err: Option<GoErr>,
}

impl<R: GoRead> BufReader<R> {
    pub fn new(rd: R) -> Self {
        BufReader { rd, buf: Box::new([0; BUFIO_SIZE]), r: 0, w: 0, err: None }
    }

    fn fill(&mut self) {
        if self.r > 0 {
            self.buf.copy_within(self.r..self.w, 0);
            self.w -= self.r;
            self.r = 0;
        }
        for _ in 0..MAX_CONSECUTIVE_EMPTY_READS {
            let (n, err) = self.rd.read(&mut self.buf[self.w..]);
            self.w += n;
            if err.is_some() {
                self.err = err;
                return;
            }
            if n > 0 {
                return;
            }
        }
        self.err = Some(GoErr::NoProgress);
    }

    #[inline]
    pub fn read_byte(&mut self) -> Result<u8, GoErr> {
        while self.r == self.w {
            if let Some(e) = self.err.take() {
                return Err(e);
            }
            self.fill();
        }
        let c = self.buf[self.r];
        self.r += 1;
        Ok(c)
    }
}

impl<R: GoRead> GoRead for BufReader<R> {
    fn read(&mut self, p: &mut [u8]) -> (usize, Option<GoErr>) {
        if p.is_empty() {
            if self.w > self.r {
                return (0, None);
            }
            return (0, self.err.take());
        }
        if self.r == self.w {
            if let Some(e) = self.err.take() {
                return (0, Some(e));
            }
            if p.len() >= BUFIO_SIZE {
                // Large read, empty buffer: read directly into p.
                let (n, e) = self.rd.read(p);
                self.err = e;
                return (n, self.err.take());
            }
            self.r = 0;
            self.w = 0;
            let (n, e) = self.rd.read(&mut self.buf[..]);
            self.err = e;
            if n == 0 {
                return (0, self.err.take());
            }
            self.w += n;
        }
        let n = (self.w - self.r).min(p.len());
        p[..n].copy_from_slice(&self.buf[self.r..self.r + n]);
        self.r += n;
        (n, None)
    }
}

// ---------------------------------------------------------------------------
// compress/flate

const MAX_CODE_LEN: usize = 16;
const MAX_NUM_LIT: usize = 286;
const MAX_NUM_DIST: usize = 30;
const NUM_CODES: usize = 19;
const MAX_MATCH_OFFSET: usize = 1 << 15;
const END_BLOCK_MARKER: usize = 256;

const HUFFMAN_CHUNK_BITS: usize = 9;
const HUFFMAN_NUM_CHUNKS: usize = 1 << HUFFMAN_CHUNK_BITS;
const HUFFMAN_COUNT_MASK: u32 = 15;
const HUFFMAN_VALUE_SHIFT: u32 = 4;

fn corrupt(off: i64) -> GoErr {
    GoErr::Msg(format!("flate: corrupt input before offset {}", off))
}

#[derive(Clone)]
struct HuffmanDecoder {
    min: usize,
    chunks: [u32; HUFFMAN_NUM_CHUNKS],
    links: Vec<Vec<u32>>,
    link_mask: u32,
}

impl HuffmanDecoder {
    fn new() -> Self {
        HuffmanDecoder { min: 0, chunks: [0; HUFFMAN_NUM_CHUNKS], links: Vec::new(), link_mask: 0 }
    }

    /// Go's `huffmanDecoder.init`.
    fn init(&mut self, lengths: &[usize]) -> bool {
        if self.min != 0 {
            *self = HuffmanDecoder::new();
        }
        let mut count = [0usize; MAX_CODE_LEN];
        let (mut min, mut max) = (0usize, 0usize);
        for &n in lengths {
            if n == 0 {
                continue;
            }
            if min == 0 || n < min {
                min = n;
            }
            if n > max {
                max = n;
            }
            count[n] += 1;
        }
        if max == 0 {
            return true;
        }
        let mut code = 0usize;
        let mut nextcode = [0usize; MAX_CODE_LEN];
        for i in min..=max {
            code <<= 1;
            nextcode[i] = code;
            code += count[i];
        }
        if code != 1 << max && !(code == 1 && max == 1) {
            return false;
        }
        self.min = min;
        if max > HUFFMAN_CHUNK_BITS {
            let num_links = 1usize << (max - HUFFMAN_CHUNK_BITS);
            self.link_mask = (num_links - 1) as u32;
            let link = nextcode[HUFFMAN_CHUNK_BITS + 1] >> 1;
            self.links = vec![Vec::new(); HUFFMAN_NUM_CHUNKS - link];
            for j in link..HUFFMAN_NUM_CHUNKS {
                let reverse = ((j as u16).reverse_bits() as usize) >> (16 - HUFFMAN_CHUNK_BITS);
                let off = j - link;
                self.chunks[reverse] = (off << HUFFMAN_VALUE_SHIFT) as u32 | (HUFFMAN_CHUNK_BITS as u32 + 1);
                self.links[off] = vec![0; num_links];
            }
        }
        for (i, &n) in lengths.iter().enumerate() {
            if n == 0 {
                continue;
            }
            let code = nextcode[n];
            nextcode[n] += 1;
            let chunk = (i << HUFFMAN_VALUE_SHIFT) as u32 | n as u32;
            let mut reverse = ((code as u16).reverse_bits() as usize) >> (16 - n);
            if n <= HUFFMAN_CHUNK_BITS {
                let mut off = reverse;
                while off < HUFFMAN_NUM_CHUNKS {
                    self.chunks[off] = chunk;
                    off += 1 << n;
                }
            } else {
                let j = reverse & (HUFFMAN_NUM_CHUNKS - 1);
                let value = (self.chunks[j] >> HUFFMAN_VALUE_SHIFT) as usize;
                let linktab = &mut self.links[value];
                reverse >>= HUFFMAN_CHUNK_BITS;
                let mut off = reverse;
                while off < linktab.len() {
                    linktab[off] = chunk;
                    off += 1 << (n - HUFFMAN_CHUNK_BITS);
                }
            }
        }
        true
    }
}

fn fixed_huffman_decoder() -> &'static HuffmanDecoder {
    static FIXED: OnceLock<HuffmanDecoder> = OnceLock::new();
    FIXED.get_or_init(|| {
        let mut bits = [0usize; 288];
        for b in bits.iter_mut().take(144) {
            *b = 8;
        }
        for b in bits.iter_mut().take(256).skip(144) {
            *b = 9;
        }
        for b in bits.iter_mut().take(280).skip(256) {
            *b = 7;
        }
        for b in bits.iter_mut().take(288).skip(280) {
            *b = 8;
        }
        let mut h = HuffmanDecoder::new();
        h.init(&bits);
        h
    })
}

/// Go's `dictDecoder`.
struct DictDecoder {
    hist: Vec<u8>,
    wr_pos: usize,
    rd_pos: usize,
    full: bool,
}

impl DictDecoder {
    fn new(size: usize) -> Self {
        DictDecoder { hist: vec![0; size], wr_pos: 0, rd_pos: 0, full: false }
    }
    fn hist_size(&self) -> usize {
        if self.full {
            self.hist.len()
        } else {
            self.wr_pos
        }
    }
    fn avail_read(&self) -> usize {
        self.wr_pos - self.rd_pos
    }
    fn avail_write(&self) -> usize {
        self.hist.len() - self.wr_pos
    }
    #[inline]
    fn write_byte(&mut self, c: u8) {
        self.hist[self.wr_pos] = c;
        self.wr_pos += 1;
    }
    fn write_copy(&mut self, dist: usize, length: usize) -> usize {
        let dst_base = self.wr_pos;
        let mut dst_pos = dst_base;
        let hl = self.hist.len();
        let end_pos = (dst_pos + length).min(hl);
        let mut src_pos: usize;
        if dist > dst_pos {
            src_pos = dst_pos + hl - dist;
            let n = (end_pos - dst_pos).min(hl - src_pos);
            self.hist.copy_within(src_pos..src_pos + n, dst_pos);
            dst_pos += n;
            src_pos = 0;
        } else {
            src_pos = dst_pos - dist;
        }
        while dst_pos < end_pos {
            let n = (end_pos - dst_pos).min(dst_pos - src_pos);
            self.hist.copy_within(src_pos..src_pos + n, dst_pos);
            dst_pos += n;
        }
        self.wr_pos = dst_pos;
        dst_pos - dst_base
    }
    fn try_write_copy(&mut self, dist: usize, length: usize) -> usize {
        let mut dst_pos = self.wr_pos;
        let end_pos = dst_pos + length;
        if dst_pos < dist || end_pos > self.hist.len() {
            return 0;
        }
        let dst_base = dst_pos;
        let src_pos = dst_pos - dist;
        while dst_pos < end_pos {
            let n = (end_pos - dst_pos).min(dst_pos - src_pos);
            self.hist.copy_within(src_pos..src_pos + n, dst_pos);
            dst_pos += n;
        }
        self.wr_pos = dst_pos;
        dst_pos - dst_base
    }
    /// Go's `readFlush`; returns the range of `hist` to read.
    fn read_flush(&mut self) -> (usize, usize) {
        let r = (self.rd_pos, self.wr_pos);
        self.rd_pos = self.wr_pos;
        if self.wr_pos == self.hist.len() {
            self.wr_pos = 0;
            self.rd_pos = 0;
            self.full = true;
        }
        r
    }
}

/// The bit reader part of Go's `decompressor`.
struct Bits<R: GoRead> {
    r: BufReader<R>,
    b: u32,
    nb: u32,
    roffset: i64,
}

impl<R: GoRead> Bits<R> {
    #[inline]
    fn more_bits(&mut self) -> Result<(), GoErr> {
        let c = self.r.read_byte().map_err(no_eof)?;
        self.roffset += 1;
        if self.nb < 32 {
            self.b |= (c as u32) << self.nb;
        }
        self.nb += 8;
        Ok(())
    }

    #[inline]
    fn huff_sym(&mut self, h: &HuffmanDecoder) -> Result<usize, GoErr> {
        let mut n = h.min as u32;
        let (mut nb, mut b) = (self.nb, self.b);
        loop {
            while nb < n {
                let c = match self.r.read_byte() {
                    Ok(c) => c,
                    Err(e) => {
                        self.b = b;
                        self.nb = nb;
                        return Err(no_eof(e));
                    }
                };
                self.roffset += 1;
                b |= (c as u32).wrapping_shl(nb & 31);
                nb += 8;
            }
            let mut chunk = h.chunks[(b as usize) & (HUFFMAN_NUM_CHUNKS - 1)];
            n = chunk & HUFFMAN_COUNT_MASK;
            if n > HUFFMAN_CHUNK_BITS as u32 {
                chunk = h.links[(chunk >> HUFFMAN_VALUE_SHIFT) as usize]
                    [((b >> HUFFMAN_CHUNK_BITS) & h.link_mask) as usize];
                n = chunk & HUFFMAN_COUNT_MASK;
            }
            if n <= nb {
                if n == 0 {
                    self.b = b;
                    self.nb = nb;
                    return Err(corrupt(self.roffset));
                }
                self.b = b.wrapping_shr(n & 31);
                self.nb = nb - n;
                return Ok((chunk >> HUFFMAN_VALUE_SHIFT) as usize);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    NextBlock,
    HuffmanBlock,
    CopyData,
}

const STATE_INIT: u8 = 0;
const STATE_DICT: u8 = 1;

const CODE_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// Go's flate `decompressor`.
pub struct Decompressor<R: GoRead> {
    bits_r: Bits<R>,
    h1: HuffmanDecoder,
    h2: HuffmanDecoder,
    bits: Box<[usize; MAX_NUM_LIT + MAX_NUM_DIST]>,
    codebits: [usize; NUM_CODES],
    dict: DictDecoder,
    buf: [u8; 4],
    step: Step,
    step_state: u8,
    final_: bool,
    err: Option<GoErr>,
    to_read: (usize, usize),
    hl_fixed: bool,
    hd_nil: bool,
    copy_len: usize,
    copy_dist: usize,
}

impl<R: GoRead> Decompressor<R> {
    /// Go's `flate.NewReader` over a reader that already is a `bufio.Reader`.
    pub fn new(r: BufReader<R>) -> Self {
        Decompressor {
            bits_r: Bits { r, b: 0, nb: 0, roffset: 0 },
            h1: HuffmanDecoder::new(),
            h2: HuffmanDecoder::new(),
            bits: Box::new([0; MAX_NUM_LIT + MAX_NUM_DIST]),
            codebits: [0; NUM_CODES],
            dict: DictDecoder::new(MAX_MATCH_OFFSET),
            buf: [0; 4],
            step: Step::NextBlock,
            step_state: STATE_INIT,
            final_: false,
            err: None,
            to_read: (0, 0),
            hl_fixed: false,
            hd_nil: false,
            copy_len: 0,
            copy_dist: 0,
        }
    }

    /// The underlying `bufio.Reader` (zlib reads its header and checksum
    /// from the same reader).
    pub fn src(&mut self) -> &mut BufReader<R> {
        &mut self.bits_r.r
    }

    fn do_step(&mut self) {
        match self.step {
            Step::NextBlock => self.next_block(),
            Step::HuffmanBlock => self.huffman_block(),
            Step::CopyData => self.copy_data(),
        }
    }

    fn next_block(&mut self) {
        while self.bits_r.nb < 1 + 2 {
            if let Err(e) = self.bits_r.more_bits() {
                self.err = Some(e);
                return;
            }
        }
        let br = &mut self.bits_r;
        self.final_ = br.b & 1 == 1;
        br.b >>= 1;
        let typ = br.b & 3;
        br.b >>= 2;
        br.nb -= 1 + 2;
        match typ {
            0 => self.data_block(),
            1 => {
                self.hl_fixed = true;
                self.hd_nil = true;
                self.huffman_block();
            }
            2 => {
                if let Err(e) = self.read_huffman() {
                    self.err = Some(e);
                    return;
                }
                self.hl_fixed = false;
                self.hd_nil = false;
                self.huffman_block();
            }
            _ => self.err = Some(corrupt(self.bits_r.roffset)),
        }
    }

    fn read_huffman(&mut self) -> Result<(), GoErr> {
        while self.bits_r.nb < 5 + 5 + 4 {
            self.bits_r.more_bits()?;
        }
        let br = &mut self.bits_r;
        let nlit = (br.b & 0x1f) as usize + 257;
        if nlit > MAX_NUM_LIT {
            return Err(corrupt(br.roffset));
        }
        br.b >>= 5;
        let ndist = (br.b & 0x1f) as usize + 1;
        if ndist > MAX_NUM_DIST {
            return Err(corrupt(br.roffset));
        }
        br.b >>= 5;
        let nclen = (br.b & 0xf) as usize + 4;
        br.b >>= 4;
        br.nb -= 5 + 5 + 4;

        for &ord in &CODE_ORDER[..nclen] {
            while self.bits_r.nb < 3 {
                self.bits_r.more_bits()?;
            }
            self.codebits[ord] = (self.bits_r.b & 0x7) as usize;
            self.bits_r.b >>= 3;
            self.bits_r.nb -= 3;
        }
        for &c in CODE_ORDER.iter().skip(nclen) {
            self.codebits[c] = 0;
        }
        if !self.h1.init(&self.codebits) {
            return Err(corrupt(self.bits_r.roffset));
        }

        let n = nlit + ndist;
        let mut i = 0;
        while i < n {
            let x = self.bits_r.huff_sym(&self.h1)?;
            if x < 16 {
                self.bits[i] = x;
                i += 1;
                continue;
            }
            let (mut rep, nb, b): (usize, u32, usize) = match x {
                16 => {
                    if i == 0 {
                        return Err(corrupt(self.bits_r.roffset));
                    }
                    (3, 2, self.bits[i - 1])
                }
                17 => (3, 3, 0),
                18 => (11, 7, 0),
                _ => return Err(GoErr::Msg("flate: internal error: unexpected length code".into())),
            };
            while self.bits_r.nb < nb {
                self.bits_r.more_bits()?;
            }
            rep += (self.bits_r.b & ((1u32 << nb) - 1)) as usize;
            self.bits_r.b >>= nb;
            self.bits_r.nb -= nb;
            if i + rep > n {
                return Err(corrupt(self.bits_r.roffset));
            }
            for _ in 0..rep {
                self.bits[i] = b;
                i += 1;
            }
        }
        if !self.h1.init(&self.bits[0..nlit]) || !self.h2.init(&self.bits[nlit..nlit + ndist]) {
            return Err(corrupt(self.bits_r.roffset));
        }
        if self.h1.min < self.bits[END_BLOCK_MARKER] {
            self.h1.min = self.bits[END_BLOCK_MARKER];
        }
        Ok(())
    }

    fn huffman_block(&mut self) {
        let mut state = self.step_state;
        loop {
            if state == STATE_INIT {
                // readLiteral
                let v = if self.hl_fixed {
                    self.bits_r.huff_sym(fixed_huffman_decoder())
                } else {
                    self.bits_r.huff_sym(&self.h1)
                };
                let v = match v {
                    Ok(v) => v,
                    Err(e) => {
                        self.err = Some(e);
                        return;
                    }
                };
                let n: u32;
                let mut length: usize;
                if v < 256 {
                    self.dict.write_byte(v as u8);
                    if self.dict.avail_write() == 0 {
                        self.to_read = self.dict.read_flush();
                        self.step = Step::HuffmanBlock;
                        self.step_state = STATE_INIT;
                        return;
                    }
                    continue;
                } else if v == 256 {
                    self.finish_block();
                    return;
                } else if v < 265 {
                    length = v - (257 - 3);
                    n = 0;
                } else if v < 269 {
                    length = v * 2 - (265 * 2 - 11);
                    n = 1;
                } else if v < 273 {
                    length = v * 4 - (269 * 4 - 19);
                    n = 2;
                } else if v < 277 {
                    length = v * 8 - (273 * 8 - 35);
                    n = 3;
                } else if v < 281 {
                    length = v * 16 - (277 * 16 - 67);
                    n = 4;
                } else if v < 285 {
                    length = v * 32 - (281 * 32 - 131);
                    n = 5;
                } else if v < MAX_NUM_LIT {
                    length = 258;
                    n = 0;
                } else {
                    self.err = Some(corrupt(self.bits_r.roffset));
                    return;
                }
                if n > 0 {
                    while self.bits_r.nb < n {
                        if let Err(e) = self.bits_r.more_bits() {
                            self.err = Some(e);
                            return;
                        }
                    }
                    length += (self.bits_r.b & ((1u32 << n) - 1)) as usize;
                    self.bits_r.b >>= n;
                    self.bits_r.nb -= n;
                }

                let mut dist: usize;
                if self.hd_nil {
                    while self.bits_r.nb < 5 {
                        if let Err(e) = self.bits_r.more_bits() {
                            self.err = Some(e);
                            return;
                        }
                    }
                    dist = (((self.bits_r.b & 0x1f) << 3) as u8).reverse_bits() as usize;
                    self.bits_r.b >>= 5;
                    self.bits_r.nb -= 5;
                } else {
                    dist = match self.bits_r.huff_sym(&self.h2) {
                        Ok(d) => d,
                        Err(e) => {
                            self.err = Some(e);
                            return;
                        }
                    };
                }

                if dist < 4 {
                    dist += 1;
                } else if dist < MAX_NUM_DIST {
                    let nb = ((dist - 2) >> 1) as u32;
                    let mut extra = (dist & 1) << nb;
                    while self.bits_r.nb < nb {
                        if let Err(e) = self.bits_r.more_bits() {
                            self.err = Some(e);
                            return;
                        }
                    }
                    extra |= (self.bits_r.b & ((1u32 << nb) - 1)) as usize;
                    self.bits_r.b >>= nb;
                    self.bits_r.nb -= nb;
                    dist = (1 << (nb + 1)) + 1 + extra;
                } else {
                    self.err = Some(corrupt(self.bits_r.roffset));
                    return;
                }

                if dist > self.dict.hist_size() {
                    self.err = Some(corrupt(self.bits_r.roffset));
                    return;
                }
                self.copy_len = length;
                self.copy_dist = dist;
                state = STATE_DICT;
            } else {
                // copyHistory
                let mut cnt = self.dict.try_write_copy(self.copy_dist, self.copy_len);
                if cnt == 0 {
                    cnt = self.dict.write_copy(self.copy_dist, self.copy_len);
                }
                self.copy_len -= cnt;
                if self.dict.avail_write() == 0 || self.copy_len > 0 {
                    self.to_read = self.dict.read_flush();
                    self.step = Step::HuffmanBlock;
                    self.step_state = STATE_DICT;
                    return;
                }
                state = STATE_INIT;
            }
        }
    }

    fn data_block(&mut self) {
        self.bits_r.nb = 0;
        self.bits_r.b = 0;
        let mut buf = self.buf;
        let (nr, err) = read_full(&mut self.bits_r.r, &mut buf);
        self.buf = buf;
        self.bits_r.roffset += nr as i64;
        if let Some(e) = err {
            self.err = Some(no_eof(e));
            return;
        }
        let n = self.buf[0] as usize | (self.buf[1] as usize) << 8;
        let nn = self.buf[2] as usize | (self.buf[3] as usize) << 8;
        if nn as u16 != !(n as u16) {
            self.err = Some(corrupt(self.bits_r.roffset));
            return;
        }
        if n == 0 {
            self.to_read = self.dict.read_flush();
            self.finish_block();
            return;
        }
        self.copy_len = n;
        self.copy_data();
    }

    fn copy_data(&mut self) {
        let start = self.dict.wr_pos;
        let len = (self.dict.hist.len() - start).min(self.copy_len);
        let (cnt, err) = read_full(&mut self.bits_r.r, &mut self.dict.hist[start..start + len]);
        self.bits_r.roffset += cnt as i64;
        self.copy_len -= cnt;
        self.dict.wr_pos += cnt;
        if let Some(e) = err {
            self.err = Some(no_eof(e));
            return;
        }
        if self.dict.avail_write() == 0 || self.copy_len > 0 {
            self.to_read = self.dict.read_flush();
            self.step = Step::CopyData;
            return;
        }
        self.finish_block();
    }

    fn finish_block(&mut self) {
        if self.final_ {
            if self.dict.avail_read() > 0 {
                self.to_read = self.dict.read_flush();
            }
            self.err = Some(GoErr::Eof);
        }
        self.step = Step::NextBlock;
    }
}

impl<R: GoRead> GoRead for Decompressor<R> {
    fn read(&mut self, b: &mut [u8]) -> (usize, Option<GoErr>) {
        loop {
            if self.to_read.0 < self.to_read.1 {
                let (s, e) = self.to_read;
                let n = (e - s).min(b.len());
                b[..n].copy_from_slice(&self.dict.hist[s..s + n]);
                self.to_read.0 += n;
                if self.to_read.0 == self.to_read.1 {
                    return (n, self.err.clone());
                }
                return (n, None);
            }
            if let Some(e) = &self.err {
                return (0, Some(e.clone()));
            }
            self.do_step();
            if self.err.is_some() && self.to_read.0 == self.to_read.1 {
                self.to_read = self.dict.read_flush();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// hash/adler32 and compress/zlib

/// Go's `hash/adler32`.
#[derive(Clone, Copy)]
pub struct Adler32(u32);

impl Adler32 {
    pub fn new() -> Self {
        Adler32(1)
    }
    pub fn write(&mut self, p: &[u8]) {
        const MOD: u32 = 65521;
        const NMAX: usize = 5552;
        let (mut s1, mut s2) = (self.0 & 0xffff, self.0 >> 16);
        for chunk in p.chunks(NMAX) {
            for &x in chunk {
                s1 += x as u32;
                s2 += s1;
            }
            s1 %= MOD;
            s2 %= MOD;
        }
        self.0 = s2 << 16 | s1;
    }
    pub fn sum32(&self) -> u32 {
        self.0
    }
}

impl Default for Adler32 {
    fn default() -> Self {
        Self::new()
    }
}

/// Go's `zlib.reader` (as created by `zlib.NewReader`, no dictionary).
pub struct ZlibReader<R: GoRead> {
    f: Decompressor<R>,
    digest: Adler32,
    err: Option<GoErr>,
}

impl<R: GoRead> ZlibReader<R> {
    /// Go's `zlib.NewReader(r)` where `r` is not a `flate.Reader`, so zlib
    /// wraps it in a `bufio.Reader`.
    pub fn new(r: R) -> Result<Self, GoErr> {
        let mut f = Decompressor::new(BufReader::new(r));
        let mut scratch = [0u8; 4];
        let (_, err) = read_full(f.src(), &mut scratch[0..2]);
        if let Some(e) = err {
            return Err(no_eof(e));
        }
        let h = (scratch[0] as u16) << 8 | scratch[1] as u16;
        if scratch[0] & 0x0f != 8 || scratch[0] >> 4 > 7 || !h.is_multiple_of(31) {
            return Err(GoErr::Msg("zlib: invalid header".into()));
        }
        let have_dict = scratch[1] & 0x20 != 0;
        if have_dict {
            let (_, err) = read_full(f.src(), &mut scratch[0..4]);
            if let Some(e) = err {
                return Err(no_eof(e));
            }
            let checksum = u32::from_be_bytes(scratch);
            // adler32.Checksum(nil) is 1.
            if checksum != 1 {
                return Err(GoErr::Msg("zlib: invalid dictionary".into()));
            }
        }
        Ok(ZlibReader { f, digest: Adler32::new(), err: None })
    }

}

impl<R: GoRead> GoRead for ZlibReader<R> {
    fn read(&mut self, p: &mut [u8]) -> (usize, Option<GoErr>) {
        if let Some(e) = &self.err {
            return (0, Some(e.clone()));
        }
        let (n, err) = self.f.read(p);
        self.err = err;
        self.digest.write(&p[..n]);
        if self.err != Some(GoErr::Eof) {
            return (n, self.err.clone());
        }
        let mut scratch = [0u8; 4];
        let (_, err) = read_full(self.f.src(), &mut scratch);
        if let Some(e) = err {
            self.err = Some(no_eof(e));
            return (n, self.err.clone());
        }
        if u32::from_be_bytes(scratch) != self.digest.sum32() {
            self.err = Some(GoErr::Msg("zlib: invalid checksum".into()));
            return (n, self.err.clone());
        }
        (n, Some(GoErr::Eof))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Slice<'a>(&'a [u8]);
    impl GoRead for Slice<'_> {
        fn read(&mut self, p: &mut [u8]) -> (usize, Option<GoErr>) {
            if p.is_empty() {
                return (0, None);
            }
            if self.0.is_empty() {
                return (0, Some(GoErr::Eof));
            }
            let n = p.len().min(self.0.len());
            p[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            (n, None)
        }
    }

    fn inflate_all(data: &[u8]) -> Result<Vec<u8>, GoErr> {
        let mut z = ZlibReader::new(Slice(data))?;
        let mut out = Vec::new();
        let mut buf = [0u8; 1000];
        loop {
            let (n, e) = z.read(&mut buf);
            out.extend_from_slice(&buf[..n]);
            match e {
                None => {}
                Some(GoErr::Eof) => return Ok(out),
                Some(e) => return Err(e),
            }
        }
    }

    #[test]
    fn zlib_roundtrip_fixed_and_stored() {
        // zlib.compress(b"hello hello hello hello") from Python (fixed Huffman).
        let fixed = [
            0x78, 0x9c, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x27, 0x01, 0x68, 0x03, 0x08, 0xb1,
        ];
        assert_eq!(inflate_all(&fixed).unwrap(), b"hello hello hello hello");
        // Stored block "abc".
        let stored = [0x78, 0x01, 0x01, 0x03, 0x00, 0xfc, 0xff, b'a', b'b', b'c', 0x02, 0x4d, 0x01, 0x27];
        assert_eq!(inflate_all(&stored).unwrap(), b"abc");
        // Bad checksum.
        let mut bad = stored;
        bad[13] ^= 1;
        assert_eq!(inflate_all(&bad).unwrap_err().text(), "zlib: invalid checksum");
        // Bad header.
        assert_eq!(inflate_all(&[0x78, 0x9d]).unwrap_err().text(), "zlib: invalid header");
    }
}
