//! Port of the BMP decoder from `golang.org/x/image/bmp` (v0.39.0,
//! `bmp/reader.go`).
//!
//! Supported, as in Go: uncompressed 1, 2, 4 and 8 bits per pixel with a
//! palette (→ `Paletted`), 24 bits (→ `RGBA`), and 32 bits (→ `NRGBA`, alpha
//! kept only with a V4/V5 header), bottom-up or top-down; BI_BITFIELDS only
//! with the standard BGRA masks. Everything else is "unsupported BMP image".

use super::{Color, Image, Plain, Rect};

const ERR_UNSUPPORTED: &str = "bmp: unsupported BMP image";

fn read_u16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn read_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// A cursor with Go's io.ReadFull semantics.
struct Src<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Src<'_> {
    fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    /// io.ReadFull: "EOF" when nothing was read, "unexpected EOF" when only
    /// part of `buf` was.
    fn read_full(&mut self, buf: &mut [u8]) -> Result<(), String> {
        let n = buf.len().min(self.remaining());
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        if n < buf.len() {
            return Err(if n == 0 { "EOF".into() } else { "unexpected EOF".into() });
        }
        Ok(())
    }

    /// The error `rows` successive io.ReadFull calls of `row_len` bytes
    /// would hit, if any. Lets the decoder fail before allocating an image
    /// for a header that claims more data than the file holds.
    fn check_rows(&self, rows: usize, row_len: usize) -> Result<(), String> {
        let rem = self.remaining();
        match rows.checked_mul(row_len) {
            Some(total) if total <= rem => Ok(()),
            _ => Err(if rem.is_multiple_of(row_len) { "EOF".into() } else { "unexpected EOF".into() }),
        }
    }
}

struct Config {
    width: usize,
    height: usize,
    palette: Vec<Color>,
    bpp: u16,
    top_down: bool,
    allow_alpha: bool,
}

fn eof_to_unexpected(e: String) -> String {
    if e == "EOF" {
        "unexpected EOF".into()
    } else {
        e
    }
}

/// Go's `decodeConfig`.
fn decode_config_full(r: &mut Src) -> Result<Config, String> {
    // We only support those BMP images with one of the following DIB headers:
    // - BITMAPINFOHEADER (40 bytes)
    // - BITMAPV4HEADER (108 bytes)
    // - BITMAPV5HEADER (124 bytes)
    const FILE_HEADER_LEN: u32 = 14;
    const INFO_HEADER_LEN: u32 = 40;
    const V4_INFO_HEADER_LEN: u32 = 108;
    const V5_INFO_HEADER_LEN: u32 = 124;
    let mut b = [0u8; 1024];
    r.read_full(&mut b[..FILE_HEADER_LEN as usize + 4]).map_err(eof_to_unexpected)?;
    if &b[..2] != b"BM" {
        return Err("bmp: invalid format".into());
    }
    let offset = read_u32(&b[10..14]);
    let info_len = read_u32(&b[14..18]);
    if info_len != INFO_HEADER_LEN && info_len != V4_INFO_HEADER_LEN && info_len != V5_INFO_HEADER_LEN {
        return Err(ERR_UNSUPPORTED.into());
    }
    r.read_full(&mut b[FILE_HEADER_LEN as usize + 4..(FILE_HEADER_LEN + info_len) as usize])
        .map_err(eof_to_unexpected)?;
    let width = read_u32(&b[18..22]) as i32 as i64;
    let mut height = read_u32(&b[22..26]) as i32 as i64;
    let mut top_down = false;
    if height < 0 {
        height = -height;
        top_down = true;
    }
    if width < 0 || height < 0 {
        return Err(ERR_UNSUPPORTED.into());
    }
    // We only support 1 plane and 8, 24 or 32 bits per pixel and no
    // compression.
    let planes = read_u16(&b[26..28]);
    let bpp = read_u16(&b[28..30]);
    let mut compression = read_u32(&b[30..34]);
    // if compression is set to BI_BITFIELDS, but the bitmask is set to the
    // default bitmask that would be used if compression was set to 0, we
    // can continue as if compression was 0.
    if compression == 3
        && info_len > INFO_HEADER_LEN
        && read_u32(&b[54..58]) == 0xff0000
        && read_u32(&b[58..62]) == 0xff00
        && read_u32(&b[62..66]) == 0xff
        && read_u32(&b[66..70]) == 0xff000000
    {
        compression = 0;
    }
    if planes != 1 || compression != 0 {
        return Err(ERR_UNSUPPORTED.into());
    }
    let (width, height) = (width as usize, height as usize);
    match bpp {
        1 | 2 | 4 | 8 => {
            let mut color_used = read_u32(&b[46..50]);
            // If colorUsed is 0, it is set to the maximum number of colors
            // for the given bpp, which is 2^bpp.
            if color_used == 0 {
                color_used = 1 << bpp;
            } else if color_used > (1 << bpp) {
                return Err(ERR_UNSUPPORTED.into());
            }
            if offset != FILE_HEADER_LEN + info_len + color_used * 4 {
                return Err(ERR_UNSUPPORTED.into());
            }
            let cu = color_used as usize;
            r.read_full(&mut b[..cu * 4])?;
            let palette = (0..cu).map(|i| Color::Rgba(b[4 * i + 2], b[4 * i + 1], b[4 * i], 0xff)).collect();
            Ok(Config { width, height, palette, bpp, top_down, allow_alpha: false })
        }
        24 | 32 => {
            if offset != FILE_HEADER_LEN + info_len {
                return Err(ERR_UNSUPPORTED.into());
            }
            let allow_alpha = bpp == 32 && info_len > INFO_HEADER_LEN;
            Ok(Config { width, height, palette: Vec::new(), bpp, top_down, allow_alpha })
        }
        _ => Err(ERR_UNSUPPORTED.into()),
    }
}

/// Rows in file order: bottom-up unless the height was negative.
fn row_order(c: &Config) -> Box<dyn Iterator<Item = usize>> {
    if c.top_down {
        Box::new(0..c.height)
    } else {
        Box::new((0..c.height).rev())
    }
}

fn decode_paletted(r: &mut Src, c: Config) -> Result<Image, String> {
    let rect = Rect::wh(c.width as i32, c.height as i32);
    if c.width == 0 || c.height == 0 {
        return Ok(Image::Paletted(Plain { pix: Vec::new(), stride: c.width, rect }, c.palette));
    }
    let bpp = c.bpp as usize;
    let pixels_per_byte = 8 / bpp;
    let bytes_per_row = (c.width.div_ceil(pixels_per_byte) + 3) & !3;
    r.check_rows(c.height, bytes_per_row)?;
    let mut paletted = Plain::new(rect, 1);
    let mut b = vec![0u8; bytes_per_row];
    let mask = ((1u16 << bpp) - 1) as u8;
    for y in row_order(&c) {
        r.read_full(&mut b)?;
        let p = &mut paletted.pix[y * c.width..(y + 1) * c.width];
        let (mut byte_index, mut bit_index) = (0usize, 8usize);
        for px in p.iter_mut() {
            bit_index -= bpp;
            *px = (b[byte_index] >> bit_index) & mask;
            if bit_index == 0 {
                byte_index += 1;
                bit_index = 8;
            }
        }
    }
    Ok(Image::Paletted(paletted, c.palette))
}

fn decode_rgb(r: &mut Src, c: Config) -> Result<Image, String> {
    let rect = Rect::wh(c.width as i32, c.height as i32);
    if c.width == 0 || c.height == 0 {
        return Ok(Image::Rgba(Plain { pix: Vec::new(), stride: 4 * c.width, rect }));
    }
    let row_len = (3 * c.width + 3) & !3;
    r.check_rows(c.height, row_len)?;
    let mut rgba = Plain::new(rect, 4);
    let mut b = vec![0u8; row_len];
    for y in row_order(&c) {
        r.read_full(&mut b)?;
        let p = &mut rgba.pix[y * 4 * c.width..(y + 1) * 4 * c.width];
        for (d, s) in p.chunks_exact_mut(4).zip(b.chunks_exact(3)) {
            d.copy_from_slice(&[s[2], s[1], s[0], 0xff]);
        }
    }
    Ok(Image::Rgba(rgba))
}

fn decode_nrgba(r: &mut Src, c: Config) -> Result<Image, String> {
    let rect = Rect::wh(c.width as i32, c.height as i32);
    if c.width == 0 || c.height == 0 {
        return Ok(Image::Nrgba(Plain { pix: Vec::new(), stride: 4 * c.width, rect }));
    }
    let row_len = 4 * c.width;
    r.check_rows(c.height, row_len)?;
    let mut rgba = Plain::new(rect, 4);
    for y in row_order(&c) {
        let p = &mut rgba.pix[y * row_len..(y + 1) * row_len];
        r.read_full(p)?;
        for px in p.chunks_exact_mut(4) {
            px.swap(0, 2);
            if !c.allow_alpha {
                px[3] = 0xff;
            }
        }
    }
    Ok(Image::Nrgba(rgba))
}

/// Go's `bmp.Decode`.
pub fn decode(data: &[u8]) -> Result<Image, String> {
    let mut r = Src { data, pos: 0 };
    let c = decode_config_full(&mut r)?;
    match c.bpp {
        1 | 2 | 4 | 8 => decode_paletted(&mut r, c),
        24 => decode_rgb(&mut r, c),
        _ => decode_nrgba(&mut r, c),
    }
}

/// Go's `bmp.DecodeConfig`: width and height.
pub fn decode_config(data: &[u8]) -> Result<(i32, i32), String> {
    let mut r = Src { data, pos: 0 };
    let c = decode_config_full(&mut r)?;
    Ok((c.width as i32, c.height as i32))
}

#[cfg(test)]
mod tests {
    use super::{decode, decode_config};
    use super::super::png::testutil::{config_line, decode_line, fx};

    /// Expected lines were printed by Go (image.DecodeConfig / image.Decode,
    /// go1.24.7 and go1.26.1) for the same fixture files.
    fn check(data: &[u8], config: &str, decoded: &str) {
        assert_eq!(config_line(decode_config(data)), config);
        assert_eq!(decode_line(decode(data)), decoded);
    }

    #[test]
    fn n1bpp() {
        check(
            &fx(include_bytes!("../../tests/fixtures/bmp_1bpp.bmp.xor")),
            "CONFIG ok 96 73",
            "DECODE ok Paletted 0 0 96 73 stride=96 pixlen=7008 pal=2:6161bd81b790fbda pix=6caab1902feadf6d",
        );
    }

    #[test]
    fn n4bpp() {
        check(
            &fx(include_bytes!("../../tests/fixtures/bmp_4bpp.bmp.xor")),
            "CONFIG ok 96 73",
            "DECODE ok Paletted 0 0 96 73 stride=96 pixlen=7008 pal=16:40632be2e970d9b5 pix=4fcee76456800c15",
        );
    }

    #[test]
    fn err_rle() {
        check(
            &fx(include_bytes!("../../tests/fixtures/bmp_err_rle.bmp.xor")),
            "CONFIG err bmp: unsupported BMP image",
            "DECODE err bmp: unsupported BMP image",
        );
    }

    #[test]
    fn err_trunc() {
        check(
            &fx(include_bytes!("../../tests/fixtures/bmp_err_trunc.bmp.xor")),
            "CONFIG ok 96 73",
            "DECODE err unexpected EOF",
        );
    }

    #[test]
    fn err_trunc_rows() {
        check(
            &fx(include_bytes!("../../tests/fixtures/bmp_err_trunc_rows.bmp.xor")),
            "CONFIG ok 96 73",
            "DECODE err EOF",
        );
    }

    #[test]
    fn pil_p13_7x5() {
        check(
            &fx(include_bytes!("../../tests/fixtures/bmp_pil_p13_7x5.bmp.xor")),
            "CONFIG ok 7 5",
            "DECODE ok Paletted 0 0 7 5 stride=7 pixlen=35 pal=13:7add5c83f28cd4af pix=cc6c730ffbb4d7d1",
        );
    }

    #[test]
    fn pil_rgb_7x5() {
        check(
            &fx(include_bytes!("../../tests/fixtures/bmp_pil_rgb_7x5.bmp.xor")),
            "CONFIG ok 7 5",
            "DECODE ok RGBA 0 0 7 5 stride=28 pixlen=140 pal= pix=ee51b0c6221ac319",
        );
    }

    #[test]
    fn pil_rgba_7x5() {
        check(
            &fx(include_bytes!("../../tests/fixtures/bmp_pil_rgba_7x5.bmp.xor")),
            "CONFIG ok 7 5",
            "DECODE ok NRGBA 0 0 7 5 stride=28 pixlen=140 pal= pix=ee51b0c6221ac319",
        );
    }

    #[test]
    fn yellow_rose_small_v5() {
        check(
            &fx(include_bytes!("../../tests/fixtures/bmp_yellow_rose-small-v5.bmp.xor")),
            "CONFIG ok 16 12",
            "DECODE ok NRGBA 0 0 16 12 stride=64 pixlen=768 pal= pix=7491792df132fa0d",
        );
    }

    #[test]
    fn yellow_rose_small() {
        check(
            &fx(include_bytes!("../../tests/fixtures/bmp_yellow_rose-small.bmp.xor")),
            "CONFIG ok 16 12",
            "DECODE ok NRGBA 0 0 16 12 stride=64 pixlen=768 pal= pix=6135b982621f30cf",
        );
    }
}
