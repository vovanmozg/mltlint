//! Port of Go's `golang.org/x/image/webp` (v0.39.0), with the RIFF chunk
//! reader of `golang.org/x/image/riff`, the VP8 lossy decoder (`webp/vp8.rs`)
//! and the VP8L lossless decoder (`webp/vp8l.rs`).
//!
//! Results have the concrete types Go returns: a lossy image is an
//! `*image.YCbCr` 4:2:0 whose planes cover whole 16x16 macroblocks (strides
//! and buffers as Go allocates them), a lossy image with an ALPH chunk is an
//! `*image.NYCbCrA`, and a lossless image is an `*image.NRGBA`. Errors carry
//! Go's messages ("EOF" and "unexpected EOF" stand for `io.EOF` and
//! `io.ErrUnexpectedEOF`).

mod vp8;
mod vp8l;

use super::{Image, Plain, Rect};

pub(crate) const EOF: &str = "EOF";
pub(crate) const UNEXPECTED_EOF: &str = "unexpected EOF";

const ERR_INVALID_FORMAT: &str = "webp: invalid format";

const ERR_MISSING_PADDING_BYTE: &str = "riff: missing padding byte";
const ERR_MISSING_RIFF_CHUNK_HEADER: &str = "riff: missing RIFF chunk header";
const ERR_LIST_SUBCHUNK_TOO_LONG: &str = "riff: list subchunk too long";
const ERR_SHORT_CHUNK_DATA: &str = "riff: short chunk data";
const ERR_SHORT_CHUNK_HEADER: &str = "riff: short chunk header";

const CHUNK_HEADER_SIZE: u32 = 8;

fn u32le(b: &[u8]) -> u32 {
    b[0] as u32 | (b[1] as u32) << 8 | (b[2] as u32) << 16 | (b[3] as u32) << 24
}

/// Go's `riff.Reader` reading from the whole input. Chunk data is read
/// directly from `data`: the chunk reader serves at most `chunk_len` bytes,
/// and fewer when the input ends early.
struct RiffReader<'a> {
    data: &'a [u8],
    pos: usize,
    total_len: u32,
    chunk_len: u32,
    padded: bool,
}

impl<'a> RiffReader<'a> {
    /// Go's `riff.NewReader`: the form type and the chunk reader.
    fn new(data: &'a [u8]) -> Result<([u8; 4], RiffReader<'a>), &'static str> {
        if data.len() < CHUNK_HEADER_SIZE as usize || &data[..4] != b"RIFF" {
            return Err(ERR_MISSING_RIFF_CHUNK_HEADER);
        }
        // riff.NewListReader.
        let chunk_len = u32le(&data[4..]);
        if chunk_len < 4 || data.len() < 12 {
            return Err(ERR_SHORT_CHUNK_DATA);
        }
        let form = [data[8], data[9], data[10], data[11]];
        Ok((form, RiffReader { data, pos: 12, total_len: chunk_len - 4, chunk_len: 0, padded: false }))
    }

    fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    /// Consumes `n` bytes of the current chunk (`n <= chunk_avail()`).
    fn consume(&mut self, n: usize) {
        self.pos += n;
        self.total_len -= n as u32;
        self.chunk_len -= n as u32;
    }

    /// How many bytes the current chunk's reader can still deliver.
    fn chunk_avail(&self) -> usize {
        (self.chunk_len as usize).min(self.remaining())
    }

    /// The bytes the current chunk's reader can still deliver, unconsumed.
    fn chunk_peek_all(&self) -> &'a [u8] {
        &self.data[self.pos..self.pos + self.chunk_avail()]
    }

    /// `io.ReadFull(chunkData, buf[:n])`.
    fn chunk_read_full(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let avail = self.chunk_avail();
        if avail >= n {
            let s = &self.data[self.pos..self.pos + n];
            self.consume(n);
            Ok(s)
        } else {
            self.consume(avail);
            Err(if avail == 0 { EOF } else { UNEXPECTED_EOF })
        }
    }

    /// Everything the current chunk's reader can still deliver, consumed.
    fn chunk_take_all(&mut self) -> &'a [u8] {
        let s = self.chunk_peek_all();
        self.consume(s.len());
        s
    }

    /// Go's `Reader.Next`. `Ok(None)` stands for `io.EOF`.
    fn next(&mut self) -> Result<Option<([u8; 4], u32)>, &'static str> {
        // Drain the rest of the previous chunk.
        if self.chunk_len != 0 {
            let want = self.chunk_len;
            let got = self.chunk_avail();
            self.consume(got);
            if got as u32 != want {
                return Err(ERR_SHORT_CHUNK_DATA);
            }
        }
        if self.padded {
            if self.total_len == 0 {
                return Err(ERR_LIST_SUBCHUNK_TOO_LONG);
            }
            self.total_len -= 1;
            if self.remaining() == 0 {
                return Err(ERR_MISSING_PADDING_BYTE);
            }
            self.pos += 1;
        }
        if self.total_len == 0 {
            return Ok(None);
        }
        if self.total_len < CHUNK_HEADER_SIZE {
            return Err(ERR_SHORT_CHUNK_HEADER);
        }
        self.total_len -= CHUNK_HEADER_SIZE;
        if self.remaining() < CHUNK_HEADER_SIZE as usize {
            return Err(ERR_SHORT_CHUNK_HEADER);
        }
        let h = &self.data[self.pos..self.pos + 8];
        let id = [h[0], h[1], h[2], h[3]];
        let len = u32le(&h[4..]);
        self.pos += 8;
        if len > self.total_len {
            return Err(ERR_LIST_SUBCHUNK_TOO_LONG);
        }
        self.chunk_len = len;
        self.padded = len & 1 == 1;
        Ok(Some((id, len)))
    }
}

enum Decoded {
    Image(Image),
    Config(i32, i32),
}

fn decode_impl(data: &[u8], config_only: bool) -> Result<Decoded, String> {
    let (form_type, mut riff) = RiffReader::new(data)?;
    if &form_type != b"WEBP" {
        return Err(ERR_INVALID_FORMAT.into());
    }

    let mut alpha: Option<Vec<u8>> = None;
    let mut alpha_stride = 0usize;
    let mut want_alpha = false;
    let mut seen_vp8x = false;
    let mut width_minus_one = 0u32;
    let mut height_minus_one = 0u32;
    loop {
        let (chunk_id, chunk_len) = match riff.next()? {
            Some(c) => c,
            None => return Err(ERR_INVALID_FORMAT.into()),
        };
        match &chunk_id {
            b"ALPH" => {
                if !want_alpha {
                    return Err(ERR_INVALID_FORMAT.into());
                }
                want_alpha = false;
                // Read the Pre-processing | Filter | Compression byte.
                let b0 = match riff.chunk_read_full(1) {
                    Ok(b) => b[0],
                    Err(EOF) => return Err(ERR_INVALID_FORMAT.into()),
                    Err(e) => return Err(e.into()),
                };
                let (mut a, stride) = read_alpha(&mut riff, width_minus_one, height_minus_one, b0 & 0x03)?;
                unfilter_alpha(&mut a, stride, (b0 >> 2) & 0x03);
                alpha = Some(a);
                alpha_stride = stride;
            }
            b"VP8 " => {
                if want_alpha || (chunk_len as i32) < 0 {
                    return Err(ERR_INVALID_FORMAT.into());
                }
                let mut d = vp8::Decoder::new(riff.chunk_peek_all(), chunk_len as usize);
                let fh = d.decode_frame_header()?;
                if config_only {
                    return Ok(Decoded::Config(fh.width, fh.height));
                }
                let m = d.decode_frame()?;
                return Ok(Decoded::Image(match alpha {
                    Some(a) => Image::NYCbCrA(m, a, alpha_stride),
                    None => Image::YCbCr(m),
                }));
            }
            b"VP8L" => {
                if alpha.is_some() {
                    return Err(ERR_INVALID_FORMAT.into());
                }
                let chunk = riff.chunk_peek_all();
                if config_only {
                    let (w, h) = vp8l::decode_config(chunk)?;
                    return Ok(Decoded::Config(w, h));
                }
                let (pix, stride, w, h) = vp8l::decode(chunk)?;
                return Ok(Decoded::Image(Image::Nrgba(Plain { pix, stride, rect: Rect::wh(w, h) })));
            }
            b"VP8X" => {
                if seen_vp8x {
                    return Err(ERR_INVALID_FORMAT.into());
                }
                seen_vp8x = true;
                if chunk_len != 10 {
                    return Err(ERR_INVALID_FORMAT.into());
                }
                let buf = riff.chunk_read_full(10)?;
                const ALPHA_BIT: u8 = 1 << 4;
                want_alpha = (buf[0] & ALPHA_BIT) != 0;
                width_minus_one = buf[4] as u32 | (buf[5] as u32) << 8 | (buf[6] as u32) << 16;
                height_minus_one = buf[7] as u32 | (buf[8] as u32) << 8 | (buf[9] as u32) << 16;
                if (width_minus_one as u64 + 1) * (height_minus_one as u64 + 1) > (1u64 << 32) - 1 {
                    // RFC 9649: canvas width * height must be at most 2^32 - 1.
                    return Err(ERR_INVALID_FORMAT.into());
                }
                if config_only {
                    return Ok(Decoded::Config(width_minus_one as i32 + 1, height_minus_one as i32 + 1));
                }
            }
            _ => {}
        }
    }
}

fn read_alpha(
    riff: &mut RiffReader,
    width_minus_one: u32,
    height_minus_one: u32,
    compression: u8,
) -> Result<(Vec<u8>, usize), String> {
    match compression {
        0 => {
            let w = width_minus_one as usize + 1;
            let h = height_minus_one as usize + 1;
            // Go allocates w*h bytes and io.ReadFull's them; the outcome is
            // the same when the length is checked first.
            let a = riff.chunk_read_full(w * h)?;
            Ok((a.to_vec(), w))
        }
        1 => {
            if width_minus_one > 0x3fff || height_minus_one > 0x3fff {
                return Err(ERR_INVALID_FORMAT.into());
            }
            // A synthesized 5-byte VP8L header: magic, 14-bit widthMinusOne,
            // 14-bit heightMinusOne, alphaIsUsed and version bits zero.
            let rest = riff.chunk_take_all();
            let mut buf = Vec::with_capacity(5 + rest.len());
            buf.extend_from_slice(&[
                0x2f,
                width_minus_one as u8,
                (width_minus_one >> 8) as u8 | (height_minus_one << 6) as u8,
                (height_minus_one >> 2) as u8,
                (height_minus_one >> 10) as u8,
            ]);
            buf.extend_from_slice(rest);
            let (pix, _, _, _) = vp8l::decode(&buf)?;
            // The green values of the inner NRGBA image are the alpha values.
            let alpha: Vec<u8> = pix.chunks_exact(4).map(|p| p[1]).collect();
            Ok((alpha, width_minus_one as usize + 1))
        }
        _ => Err(ERR_INVALID_FORMAT.into()),
    }
}

fn unfilter_alpha(alpha: &mut [u8], alpha_stride: usize, filter: u8) {
    if alpha.is_empty() || alpha_stride == 0 {
        return;
    }
    let s = alpha_stride;
    match filter {
        1 => {
            // Horizontal filter.
            for i in 1..s {
                alpha[i] = alpha[i].wrapping_add(alpha[i - 1]);
            }
            let mut i = s;
            while i < alpha.len() {
                // The first column is equivalent to the vertical filter.
                alpha[i] = alpha[i].wrapping_add(alpha[i - s]);
                for j in 1..s {
                    alpha[i + j] = alpha[i + j].wrapping_add(alpha[i + j - 1]);
                }
                i += s;
            }
        }
        2 => {
            // Vertical filter. The first row is the horizontal filter.
            for i in 1..s {
                alpha[i] = alpha[i].wrapping_add(alpha[i - 1]);
            }
            for i in s..alpha.len() {
                alpha[i] = alpha[i].wrapping_add(alpha[i - s]);
            }
        }
        3 => {
            // Gradient filter. The first row is the horizontal filter.
            for i in 1..s {
                alpha[i] = alpha[i].wrapping_add(alpha[i - 1]);
            }
            let mut i = s;
            while i < alpha.len() {
                alpha[i] = alpha[i].wrapping_add(alpha[i - s]);
                for j in 1..s {
                    let c = alpha[i + j - s - 1] as i32;
                    let b = alpha[i + j - s] as i32;
                    let a = alpha[i + j - 1] as i32;
                    let x = (a + b - c).clamp(0, 255);
                    alpha[i + j] = alpha[i + j].wrapping_add(x as u8);
                }
                i += s;
            }
        }
        _ => {}
    }
}

/// Go's `webp.Decode`.
pub fn decode(data: &[u8]) -> Result<Image, String> {
    match decode_impl(data, false)? {
        Decoded::Image(m) => Ok(m),
        Decoded::Config(..) => unreachable!(),
    }
}

/// Go's `webp.DecodeConfig`: width and height.
pub fn decode_config(data: &[u8]) -> Result<(i32, i32), String> {
    match decode_impl(data, true)? {
        Decoded::Config(w, h) => Ok((w, h)),
        Decoded::Image(_) => unreachable!(),
    }
}

#[cfg(test)]
#[allow(clippy::manual_div_ceil)]
mod tests {
    use super::*;

    // Expected values printed by Go (golang.org/x/image v0.39.0 webp.Decode):
    // concrete type, bounds, strides, plane lengths and FNV-1a 64 of each
    // plane.
    fn fnv(b: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for &c in b {
            h ^= c as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }

    static LOSSY: std::sync::LazyLock<&[u8]> = std::sync::LazyLock::new(|| Box::leak(crate::goimage::png::testutil::fx(include_bytes!("../../tests/fixtures/webp_lossy_33x47.webp.xor")).into_boxed_slice()));
    static LOSSY_SIMPLE: std::sync::LazyLock<&[u8]> = std::sync::LazyLock::new(|| Box::leak(crate::goimage::png::testutil::fx(include_bytes!("../../tests/fixtures/webp_lossy_simple_31x9.webp.xor")).into_boxed_slice()));
    static LOSSY_ALPHA: std::sync::LazyLock<&[u8]> = std::sync::LazyLock::new(|| Box::leak(crate::goimage::png::testutil::fx(include_bytes!("../../tests/fixtures/webp_lossy_alpha_33x47.webp.xor")).into_boxed_slice()));
    static LOSSY_RAW_ALPHA: std::sync::LazyLock<&[u8]> = std::sync::LazyLock::new(|| Box::leak(crate::goimage::png::testutil::fx(include_bytes!("../../tests/fixtures/webp_lossy_rawalpha_31x9.webp.xor")).into_boxed_slice()));
    static LOSSLESS: std::sync::LazyLock<&[u8]> = std::sync::LazyLock::new(|| Box::leak(crate::goimage::png::testutil::fx(include_bytes!("../../tests/fixtures/webp_lossless_33x47.webp.xor")).into_boxed_slice()));
    static LOSSLESS_2BPP: std::sync::LazyLock<&[u8]> = std::sync::LazyLock::new(|| Box::leak(crate::goimage::png::testutil::fx(include_bytes!("../../tests/fixtures/webp_lossless_2bpp_75x100.webp.xor")).into_boxed_slice()));

    fn check_ycbcr(data: &[u8], w: i32, h: i32, ys: usize, cs: usize, planes: [u64; 3]) -> Image {
        assert_eq!(decode_config(data), Ok((w, h)));
        let m = decode(data).unwrap();
        let y = match &m {
            Image::YCbCr(y) | Image::NYCbCrA(y, _, _) => y,
            _ => panic!("not YCbCr"),
        };
        assert_eq!(y.rect, Rect::wh(w, h));
        assert_eq!(y.ratio, crate::goimage::Subsample::R420);
        assert_eq!((y.y_stride, y.c_stride), (ys, cs));
        assert_eq!(y.y.len(), ys * ((h as usize + 15) / 16 * 16));
        assert_eq!([fnv(&y.y), fnv(&y.cb), fnv(&y.cr)], planes);
        m
    }

    #[test]
    fn lossy_normal_filter() {
        let m = check_ycbcr(*LOSSY, 33, 47, 48, 24, [0xa10cdad776550229, 0x39bbe645f611e519, 0xc5c6ea3f597ee504]);
        assert!(matches!(m, Image::YCbCr(_)));
    }

    #[test]
    fn lossy_simple_filter() {
        let m = check_ycbcr(*LOSSY_SIMPLE, 31, 9, 32, 16, [0xbcd66a871b8efed4, 0x226245baa5313d90, 0xbe07709950d611a8]);
        assert!(matches!(m, Image::YCbCr(_)));
    }

    #[test]
    fn lossy_with_compressed_alpha() {
        let m = check_ycbcr(*LOSSY_ALPHA, 33, 47, 48, 24, [0x3d3d0c18b5d406a9, 0x8c74cd2931b2312c, 0x4a2a52595da869a3]);
        match m {
            Image::NYCbCrA(_, a, stride) => {
                assert_eq!((stride, a.len()), (33, 1551));
                assert_eq!(fnv(&a), 0xbdc188f8e8b00b43);
            }
            _ => panic!("want NYCbCrA"),
        }
    }

    #[test]
    fn lossy_with_raw_alpha() {
        let m = check_ycbcr(*LOSSY_RAW_ALPHA, 31, 9, 32, 16, [0x874836ece26bc8f8, 0x789f435e5d9649d3, 0xe46c762c00706025]);
        match m {
            Image::NYCbCrA(_, a, stride) => {
                assert_eq!((stride, a.len()), (31, 279));
                assert_eq!(fnv(&a), 0x81f93c0a022d6ca6);
            }
            _ => panic!("want NYCbCrA"),
        }
    }

    fn check_nrgba(data: &[u8], w: i32, h: i32, sum: u64) {
        assert_eq!(decode_config(data), Ok((w, h)));
        match decode(data).unwrap() {
            Image::Nrgba(p) => {
                assert_eq!(p.rect, Rect::wh(w, h));
                assert_eq!(p.stride, 4 * w as usize);
                assert_eq!(p.pix.len(), 4 * (w * h) as usize);
                assert_eq!(fnv(&p.pix), sum);
            }
            _ => panic!("want NRGBA"),
        }
    }

    #[test]
    fn lossless() {
        check_nrgba(*LOSSLESS, 33, 47, 0xe0f9f45521e1e498);
        check_nrgba(*LOSSLESS_2BPP, 75, 100, 0x5c45236ba2f08a3c);
    }

    #[test]
    fn errors_match_go() {
        // Prefixes that end inside the image data. (Trailing chunks after
        // the image chunk are never read, by Go or here.)
        for f in [*LOSSY, *LOSSY_SIMPLE, *LOSSY_ALPHA, *LOSSY_RAW_ALPHA, *LOSSLESS, *LOSSLESS_2BPP] {
            for n in [40, 100, 300] {
                assert_eq!(decode(&f[..n]).unwrap_err(), "unexpected EOF");
            }
        }
        // VP8X chunk header present, its data missing: io.EOF, as is.
        assert_eq!(decode(&LOSSY_ALPHA[..20]).unwrap_err(), "EOF");
        assert_eq!(decode(&LOSSY_ALPHA[..30]).unwrap_err(), "riff: short chunk header");
        assert_eq!(decode(b"").unwrap_err(), "riff: missing RIFF chunk header");
        assert_eq!(decode(&LOSSY[..10]).unwrap_err(), "riff: short chunk data");
        assert_eq!(decode(&LOSSY[..12]).unwrap_err(), "riff: short chunk header");
        let mut avi = LOSSY.to_vec();
        avi[8..12].copy_from_slice(b"AVI ");
        assert_eq!(decode(&avi).unwrap_err(), "webp: invalid format");
        // A VP8 chunk cut right after its header: the frame header read
        // finds no bytes at all.
        assert_eq!(decode(&LOSSY[..20]).unwrap_err(), "EOF");
    }
}
