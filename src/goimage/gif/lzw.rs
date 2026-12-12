//! Port of Go's `compress/lzw` reader, LSB order (as `image/gif` uses it).
//!
//! Ported rather than taken from a crate so that edge cases (codes past the
//! table, a missing EOF code, data after the EOF code, the 12-bit table
//! being full) behave exactly as in Go.

/// Errors the reader reports (Go's error values).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LzwErr {
    /// `io.EOF`: the EOF code was read.
    Eof,
    /// `io.ErrUnexpectedEOF`: the input ended before the EOF code.
    UnexpectedEof,
    /// `lzw: invalid code`.
    InvalidCode,
}

impl LzwErr {
    pub fn text(&self) -> String {
        match self {
            LzwErr::Eof => "EOF".into(),
            LzwErr::UnexpectedEof => "unexpected EOF".into(),
            LzwErr::InvalidCode => "lzw: invalid code".into(),
        }
    }
}

/// Errors from the byte source: Go's io.EOF (the block terminator) or
/// io.ErrUnexpectedEOF (the file ended), the only two image/gif produces.
pub enum SrcErr {
    Eof,
    UnexpectedEof,
}

pub trait ByteSource {
    fn read_byte(&mut self) -> Result<u8, SrcErr>;
}

const MAX_WIDTH: u32 = 12;
const DECODER_INVALID_CODE: u16 = 0xffff;
const FLUSH_BUFFER: usize = 1 << MAX_WIDTH;

pub struct Reader<S: ByteSource> {
    pub r: S,
    bits: u32,
    n_bits: u32,
    width: u32,
    lit_width: u32,
    err: Option<LzwErr>,
    clear: u16,
    eof: u16,
    hi: u16,
    overflow: u16,
    last: u16,
    suffix: Box<[u8; 1 << MAX_WIDTH]>,
    prefix: Box<[u16; 1 << MAX_WIDTH]>,
    output: Box<[u8; 2 * (1 << MAX_WIDTH)]>,
    o: usize,
    /// output[to_read.0..to_read.1] is still to be returned by `read`.
    to_read: (usize, usize),
}

impl<S: ByteSource> Reader<S> {
    /// Go's `lzw.NewReader(src, lzw.LSB, litWidth)`; litWidth is 2..=8.
    pub fn new(r: S, lit_width: u32) -> Self {
        let width = 1 + lit_width;
        let clear = 1u16 << lit_width;
        Reader {
            r,
            bits: 0,
            n_bits: 0,
            width,
            lit_width,
            err: None,
            clear,
            eof: clear + 1,
            hi: clear + 1,
            overflow: 1u16 << width,
            last: DECODER_INVALID_CODE,
            suffix: Box::new([0; 1 << MAX_WIDTH]),
            prefix: Box::new([0; 1 << MAX_WIDTH]),
            output: Box::new([0; 2 * (1 << MAX_WIDTH)]),
            o: 0,
            to_read: (0, 0),
        }
    }

    #[inline]
    fn read_lsb(&mut self) -> Result<u16, SrcErr> {
        while self.n_bits < self.width {
            let x = self.r.read_byte()?;
            self.bits |= (x as u32) << self.n_bits;
            self.n_bits += 8;
        }
        let code = (self.bits & ((1u32 << self.width) - 1)) as u16;
        self.bits >>= self.width;
        self.n_bits -= self.width;
        Ok(code)
    }

    /// Go's `Reader.Read`.
    pub fn read(&mut self, b: &mut [u8]) -> (usize, Option<LzwErr>) {
        loop {
            if self.to_read.0 < self.to_read.1 {
                let (s, e) = self.to_read;
                let n = (e - s).min(b.len());
                b[..n].copy_from_slice(&self.output[s..s + n]);
                self.to_read.0 += n;
                return (n, None);
            }
            if let Some(e) = &self.err {
                return (0, Some(e.clone()));
            }
            self.decode();
        }
    }

    fn decode(&mut self) {
        loop {
            let code = match self.read_lsb() {
                Ok(c) => c,
                Err(SrcErr::Eof) => {
                    self.err = Some(LzwErr::UnexpectedEof);
                    break;
                }
                Err(SrcErr::UnexpectedEof) => {
                    self.err = Some(LzwErr::UnexpectedEof);
                    break;
                }
            };
            if code < self.clear {
                self.output[self.o] = code as u8;
                self.o += 1;
                if self.last != DECODER_INVALID_CODE {
                    // Save what the hi code expands to.
                    self.suffix[self.hi as usize] = code as u8;
                    self.prefix[self.hi as usize] = self.last;
                }
            } else if code == self.clear {
                self.width = 1 + self.lit_width;
                self.hi = self.eof;
                self.overflow = 1 << self.width;
                self.last = DECODER_INVALID_CODE;
                continue;
            } else if code == self.eof {
                self.err = Some(LzwErr::Eof);
                break;
            } else if code <= self.hi {
                let mut c = code;
                let mut i = self.output.len() - 1;
                if code == self.hi && self.last != DECODER_INVALID_CODE {
                    // code == hi is a special case which expands to the last
                    // expansion followed by the head of the last expansion.
                    c = self.last;
                    while c >= self.clear {
                        c = self.prefix[c as usize];
                    }
                    self.output[i] = c as u8;
                    i -= 1;
                    c = self.last;
                }
                // Copy the suffix chain into output and then write that to w.
                while c >= self.clear {
                    self.output[i] = self.suffix[c as usize];
                    i -= 1;
                    c = self.prefix[c as usize];
                }
                self.output[i] = c as u8;
                let len = self.output.len() - i;
                self.output.copy_within(i.., self.o);
                self.o += len;
                if self.last != DECODER_INVALID_CODE {
                    // Save what the hi code expands to.
                    self.suffix[self.hi as usize] = c as u8;
                    self.prefix[self.hi as usize] = self.last;
                }
            } else {
                self.err = Some(LzwErr::InvalidCode);
                break;
            }
            self.last = code;
            self.hi += 1;
            if self.hi >= self.overflow {
                if self.width == MAX_WIDTH {
                    self.last = DECODER_INVALID_CODE;
                    // Undo the d.hi++ a few lines above, so that (1) we
                    // maintain the invariant that d.hi < d.overflow, and (2)
                    // d.hi does not eventually overflow a uint16.
                    self.hi -= 1;
                } else {
                    self.width += 1;
                    self.overflow = 1 << self.width;
                }
            }
            if self.o >= FLUSH_BUFFER {
                break;
            }
        }
        self.to_read = (0, self.o);
        self.o = 0;
    }
}
