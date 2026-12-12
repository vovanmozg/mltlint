//! Port of Go's `image/gif` decoder (Go 1.26, `image/gif/reader.go`).
//!
//! `decode` is Go's `gif.Decode`, which `image.Decode` calls: it returns the
//! first frame only, as an `*image.Paletted` whose bounds are the frame's
//! rectangle within the logical screen. `decode_config` returns the logical
//! screen size, as `gif.DecodeConfig` does.

mod lzw;

use super::{Color, Image, Plain, Rect};
use lzw::{ByteSource, LzwErr, SrcErr};

const ERR_NOT_ENOUGH: &str = "gif: not enough image data";
const ERR_TOO_MUCH: &str = "gif: too much image data";
const ERR_BAD_PIXEL: &str = "gif: invalid pixel value";

// Fields.
const F_COLOR_TABLE: u8 = 1 << 7;
const F_INTERLACE: u8 = 1 << 6;
const F_COLOR_TABLE_BITS_MASK: u8 = 7;

// Graphic control flags.
const GC_TRANSPARENT_COLOR_SET: u8 = 1 << 0;

// Section indicators.
const S_EXTENSION: u8 = 0x21;
const S_IMAGE_DESCRIPTOR: u8 = 0x2c;
const S_TRAILER: u8 = 0x3b;

// Extensions.
const E_TEXT: u8 = 0x01;
const E_GRAPHIC_CONTROL: u8 = 0xf9;
const E_COMMENT: u8 = 0xfe;
const E_APPLICATION: u8 = 0xff;

/// The underlying reader. Go reads through a `bufio.Reader`, but only with
/// exact-size reads, so a plain cursor behaves the same.
struct Src<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Src<'_> {
    /// Go's `readByte` helper: io.EOF becomes io.ErrUnexpectedEOF.
    fn read_byte(&mut self) -> Result<u8, String> {
        if self.pos < self.data.len() {
            self.pos += 1;
            Ok(self.data[self.pos - 1])
        } else {
            Err("unexpected EOF".into())
        }
    }

    /// Go's `readFull` helper: io.ReadFull, io.EOF becomes
    /// io.ErrUnexpectedEOF.
    fn read_full(&mut self, buf: &mut [u8]) -> Result<(), String> {
        let n = buf.len().min(self.data.len() - self.pos);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        if n < buf.len() {
            return Err("unexpected EOF".into());
        }
        Ok(())
    }
}

/// Go's `blockReader`: the data sub-blocks of an image as one stream.
struct BlockReader<'s, 'a> {
    r: &'s mut Src<'a>,
    tmp: [u8; 256],
    i: u8,
    j: u8,
    /// None, or Some(None) for io.EOF, or Some(Some(text)) for another error.
    err: Option<Option<String>>,
}

impl BlockReader<'_, '_> {
    fn fill(&mut self) {
        if self.err.is_some() {
            return;
        }
        match self.r.read_byte() {
            Ok(j) => {
                self.j = j;
                if j == 0 {
                    self.err = Some(None);
                    return;
                }
            }
            Err(e) => {
                self.j = 0;
                self.err = Some(Some(e));
                return;
            }
        }
        self.i = 0;
        let j = self.j as usize;
        if let Err(e) = self.r.read_full(&mut self.tmp[..j]) {
            self.err = Some(Some(e));
            self.j = 0;
        }
    }

    /// Go's `blockReader.close`: checks that the image data ends here.
    /// Returns Err(None) for errTooMuch.
    fn close(&mut self) -> Result<(), Option<String>> {
        match &self.err {
            Some(None) => return Ok(()),
            Some(Some(e)) => return Err(Some(e.clone())),
            None => {}
        }
        // The LZW data may have ended without consuming the whole last
        // sub-block, or with no data left in it.
        if self.i == self.j {
            // We reached the end of a sub block reading LZW data. We'll
            // allow at most one more sub block with data of length 1 byte.
            self.fill();
            match &self.err {
                Some(None) => return Ok(()),
                Some(Some(e)) => return Err(Some(e.clone())),
                None => {
                    if self.j > 1 {
                        return Err(None);
                    }
                }
            }
        }
        // Part of a sub-block remains: the next one must be the terminator.
        self.fill();
        match &self.err {
            Some(None) => Ok(()),
            Some(Some(e)) => Err(Some(e.clone())),
            None => Err(None),
        }
    }
}

impl ByteSource for BlockReader<'_, '_> {
    #[inline]
    fn read_byte(&mut self) -> Result<u8, SrcErr> {
        if self.i == self.j {
            self.fill();
            match &self.err {
                Some(None) => return Err(SrcErr::Eof),
                // The source's only error is io.ErrUnexpectedEOF.
                Some(Some(_)) => return Err(SrcErr::UnexpectedEof),
                None => {}
            }
        }
        let c = self.tmp[self.i as usize];
        self.i = self.i.wrapping_add(1);
        Ok(c)
    }
}

struct Decoder<'a> {
    r: Src<'a>,
    width: i32,
    height: i32,
    image_fields: u8,
    transparent_index: u8,
    has_transparent_index: bool,
    global_color_table: Option<Vec<Color>>,
    image: Option<(Plain, Vec<Color>)>,
}

impl<'a> Decoder<'a> {
    fn new(data: &'a [u8]) -> Self {
        Decoder {
            r: Src { data, pos: 0 },
            width: 0,
            height: 0,
            image_fields: 0,
            transparent_index: 0,
            has_transparent_index: false,
            global_color_table: None,
            image: None,
        }
    }

    fn decode(&mut self, config_only: bool) -> Result<(), String> {
        self.read_header_and_screen_descriptor()?;
        if config_only {
            return Ok(());
        }
        loop {
            let c = self.r.read_byte().map_err(|e| format!("gif: reading frames: {}", e))?;
            match c {
                S_EXTENSION => self.read_extension()?,
                S_IMAGE_DESCRIPTOR => {
                    self.read_image_descriptor()?;
                    // gif.Decode wants the first frame only.
                    if self.image.is_some() {
                        return Ok(());
                    }
                }
                S_TRAILER => {
                    // No image was read, or we would have returned above.
                    return Err("gif: missing image data".into());
                }
                _ => return Err(format!("gif: unknown block type: 0x{:02x}", c)),
            }
        }
    }

    fn read_header_and_screen_descriptor(&mut self) -> Result<(), String> {
        let mut tmp = [0u8; 13];
        self.r.read_full(&mut tmp).map_err(|e| format!("gif: reading header: {}", e))?;
        let vers = &tmp[..6];
        if vers != b"GIF87a" && vers != b"GIF89a" {
            return Err(format!("gif: can't recognize format {}", go_quote(vers)));
        }
        self.width = tmp[6] as i32 | (tmp[7] as i32) << 8;
        self.height = tmp[8] as i32 | (tmp[9] as i32) << 8;
        let fields = tmp[10];
        if fields & F_COLOR_TABLE != 0 {
            self.global_color_table = Some(self.read_color_table(fields)?);
        }
        Ok(())
    }

    fn read_color_table(&mut self, fields: u8) -> Result<Vec<Color>, String> {
        let n = 1usize << (1 + (fields & F_COLOR_TABLE_BITS_MASK) as usize);
        let mut tmp = [0u8; 768];
        self.r.read_full(&mut tmp[..3 * n]).map_err(|e| format!("gif: reading color table: {}", e))?;
        Ok((0..n).map(|i| Color::Rgba(tmp[3 * i], tmp[3 * i + 1], tmp[3 * i + 2], 0xff)).collect())
    }

    fn read_extension(&mut self) -> Result<(), String> {
        let ext_err = |e: String| format!("gif: reading extension: {}", e);
        let extension = self.r.read_byte().map_err(ext_err)?;
        let mut size = 0usize;
        match extension {
            E_TEXT => size = 13,
            E_GRAPHIC_CONTROL => return self.read_graphic_control(),
            E_COMMENT => {
                // nothing to do but read the data.
            }
            E_APPLICATION => size = self.r.read_byte().map_err(ext_err)? as usize,
            _ => return Err(format!("gif: unknown extension 0x{:02x}", extension)),
        }
        let mut tmp = [0u8; 256];
        if size > 0 {
            self.r.read_full(&mut tmp[..size]).map_err(ext_err)?;
        }

        // Application Extension with "NETSCAPE2.0" as string and 1 in data
        // means this extension defines a loop count. (The loop count is not
        // part of the decoded image; the block is read the same way.)
        if extension == E_APPLICATION && &tmp[..size] == b"NETSCAPE2.0" {
            let n = self.read_block(&mut tmp).map_err(ext_err)?;
            if n == 0 {
                return Ok(());
            }
        }
        loop {
            let n = self.read_block(&mut tmp).map_err(ext_err)?;
            if n == 0 {
                return Ok(());
            }
        }
    }

    fn read_graphic_control(&mut self) -> Result<(), String> {
        let mut tmp = [0u8; 6];
        self.r.read_full(&mut tmp).map_err(|e| format!("gif: can't read graphic control: {}", e))?;
        if tmp[0] != 4 {
            return Err(format!("gif: invalid graphic control extension block size: {}", tmp[0]));
        }
        let flags = tmp[1];
        if flags & GC_TRANSPARENT_COLOR_SET != 0 {
            self.transparent_index = tmp[4];
            self.has_transparent_index = true;
        }
        if tmp[5] != 0 {
            return Err(format!("gif: invalid graphic control extension block terminator: {}", tmp[5]));
        }
        Ok(())
    }

    fn read_image_descriptor(&mut self) -> Result<(), String> {
        let mut m = self.new_image_from_descriptor()?;
        let use_local_color_table = self.image_fields & F_COLOR_TABLE != 0;
        let mut palette = if use_local_color_table {
            self.read_color_table(self.image_fields)?
        } else {
            match &self.global_color_table {
                Some(p) => p.clone(),
                None => return Err("gif: no color table".into()),
            }
        };
        if self.has_transparent_index {
            let ti = self.transparent_index as usize;
            if ti < palette.len() {
                palette[ti] = Color::Rgba(0, 0, 0, 0);
            } else {
                // The transparentIndex is out of range, which is an error
                // according to the spec, but Go accepts it and extends the
                // palette with transparent black.
                palette.resize(ti + 1, Color::Rgba(0, 0, 0, 0));
            }
        }
        let lit_width = self.r.read_byte().map_err(|e| format!("gif: reading image data: {}", e))?;
        if !(2..=8).contains(&lit_width) {
            return Err(format!("gif: pixel size in decode out of range: {}", lit_width));
        }
        let br = BlockReader { r: &mut self.r, tmp: [0; 256], i: 0, j: 0, err: None };
        let mut lzwr = lzw::Reader::new(br, lit_width as u32);
        // readFull(lzwr, m.Pix)
        {
            let pix = &mut m.pix;
            let mut n = 0;
            let mut err = None;
            while n < pix.len() && err.is_none() {
                let (nn, e) = lzwr.read(&mut pix[n..]);
                n += nn;
                err = e;
            }
            if n < pix.len() {
                // io.ReadFull: EOF with some data read is ErrUnexpectedEOF;
                // the helper turns a plain EOF into ErrUnexpectedEOF too.
                let e = err.expect("short read has an error");
                if e != LzwErr::Eof && e != LzwErr::UnexpectedEof {
                    return Err(format!("gif: reading image data: {}", e.text()));
                }
                return Err(ERR_NOT_ENOUGH.into());
            }
        }
        // In theory, both lzwr and br should be exhausted. Reading from them
        // should yield (0, io.EOF).
        let mut one = [0u8; 1];
        let (n, err) = lzwr.read(&mut one);
        if n != 0 || (err != Some(LzwErr::Eof) && err != Some(LzwErr::UnexpectedEof)) {
            if let Some(e) = err {
                return Err(format!("gif: reading image data: {}", e.text()));
            }
            return Err(ERR_TOO_MUCH.into());
        }
        // Make sure the image data ends with the block terminator.
        match lzwr.r.close() {
            Ok(()) => {}
            Err(None) => return Err(ERR_TOO_MUCH.into()),
            Err(Some(e)) => return Err(format!("gif: reading image data: {}", e)),
        }

        // Check that the color indexes are inside the palette.
        if palette.len() < 256 {
            let lim = palette.len();
            if m.pix.iter().any(|&p| p as usize >= lim) {
                return Err(ERR_BAD_PIXEL.into());
            }
        }

        if self.image_fields & F_INTERLACE != 0 {
            uninterlace(&mut m);
        }

        if self.image.is_none() {
            self.image = Some((m, palette));
        }
        self.has_transparent_index = false;
        Ok(())
    }

    fn new_image_from_descriptor(&mut self) -> Result<Plain, String> {
        let mut tmp = [0u8; 9];
        self.r.read_full(&mut tmp).map_err(|e| format!("gif: can't read image descriptor: {}", e))?;
        let left = tmp[0] as i32 | (tmp[1] as i32) << 8;
        let top = tmp[2] as i32 | (tmp[3] as i32) << 8;
        let width = tmp[4] as i32 | (tmp[5] as i32) << 8;
        let height = tmp[6] as i32 | (tmp[7] as i32) << 8;
        self.image_fields = tmp[8];

        // The GIF89a spec, Section 20 (Image Descriptor) says: "Each image
        // must fit within the boundaries of the Logical Screen, as defined
        // in the Logical Screen Descriptor."
        if left + width > self.width || top + height > self.height {
            return Err("gif: frame bounds larger than image bounds".into());
        }
        Ok(Plain::new(Rect::new(left, top, left + width, top + height), 1))
    }

    fn read_block(&mut self, tmp: &mut [u8; 256]) -> Result<usize, String> {
        let n = self.r.read_byte()? as usize;
        if n == 0 {
            return Ok(0);
        }
        self.r.read_full(&mut tmp[..n])?;
        Ok(n)
    }
}

/// Go's `uninterlace`.
fn uninterlace(m: &mut Plain) {
    const INTERLACING: [(usize, usize); 4] = [(8, 0), (8, 4), (4, 2), (2, 1)];
    let dx = m.rect.dx() as usize;
    let dy = m.rect.dy() as usize;
    let mut n_pix = vec![0u8; dx * dy];
    let mut offset = 0;
    for &(skip, start) in &INTERLACING {
        let mut n_offset = start * dx;
        let mut y = start;
        while y < dy {
            n_pix[n_offset..n_offset + dx].copy_from_slice(&m.pix[offset..offset + dx]);
            offset += dx;
            n_offset += dx * skip;
            y += skip;
        }
    }
    m.pix = n_pix;
}

/// Go's `%q` for a short byte string.
fn go_quote(b: &[u8]) -> String {
    let mut s = String::from("\"");
    let text = String::from_utf8_lossy(b);
    let valid = std::str::from_utf8(b).is_ok();
    if valid {
        for ch in text.chars() {
            match ch {
                '"' => s.push_str("\\\""),
                '\\' => s.push_str("\\\\"),
                '\n' => s.push_str("\\n"),
                '\r' => s.push_str("\\r"),
                '\t' => s.push_str("\\t"),
                '\x07' => s.push_str("\\a"),
                '\x08' => s.push_str("\\b"),
                '\x0c' => s.push_str("\\f"),
                '\x0b' => s.push_str("\\v"),
                c if (c as u32) < 0x20 || c as u32 == 0x7f => s.push_str(&format!("\\x{:02x}", c as u32)),
                c => s.push(c),
            }
        }
    } else {
        for &c in b {
            match c {
                b'"' => s.push_str("\\\""),
                b'\\' => s.push_str("\\\\"),
                0x20..=0x7e => s.push(c as char),
                _ => s.push_str(&format!("\\x{:02x}", c)),
            }
        }
    }
    s.push('"');
    s
}

/// Go's `gif.Decode`: the first frame.
pub fn decode(data: &[u8]) -> Result<Image, String> {
    let mut d = Decoder::new(data);
    d.decode(false)?;
    let (plain, palette) = d.image.take().expect("decode returns only with an image");
    Ok(Image::Paletted(plain, palette))
}

/// Go's `gif.DecodeConfig`: the logical screen size.
pub fn decode_config(data: &[u8]) -> Result<(i32, i32), String> {
    let mut d = Decoder::new(data);
    d.decode(true)?;
    Ok((d.width, d.height))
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
    fn n8_broken_phash() {
        check(
            &fx(include_bytes!("../../tests/fixtures/gif_8_broken_phash.gif.xor")),
            "CONFIG ok 299 270",
            "DECODE ok Paletted 0 0 299 270 stride=299 pixlen=80730 pal=2:6161bd81b790fbda pix=8b4d28acc4cdc9cc",
        );
    }

    #[test]
    fn err_bad_pixel() {
        check(
            &fx(include_bytes!("../../tests/fixtures/gif_err_bad_pixel.gif.xor")),
            "CONFIG ok 33 17",
            "DECODE err gif: invalid pixel value",
        );
    }

    #[test]
    fn err_eof() {
        check(
            &fx(include_bytes!("../../tests/fixtures/gif_err_eof.gif.xor")),
            "CONFIG ok 1 1",
            "DECODE err gif: reading image data: unexpected EOF",
        );
    }

    #[test]
    fn err_lzw() {
        check(
            &fx(include_bytes!("../../tests/fixtures/gif_err_lzw.gif.xor")),
            "CONFIG ok 5 3",
            "DECODE err gif: reading image data: lzw: invalid code",
        );
    }

    #[test]
    fn err_not_enough() {
        check(
            &fx(include_bytes!("../../tests/fixtures/gif_err_not_enough.gif.xor")),
            "CONFIG ok 5 3",
            "DECODE err gif: not enough image data",
        );
    }

    #[test]
    fn err_too_much() {
        check(
            &fx(include_bytes!("../../tests/fixtures/gif_err_too_much.gif.xor")),
            "CONFIG ok 1 1",
            "DECODE err gif: too much image data",
        );
    }

    #[test]
    fn multi_local() {
        check(
            &fx(include_bytes!("../../tests/fixtures/gif_multi_local.gif.xor")),
            "CONFIG ok 50 40",
            "DECODE ok Paletted 0 0 20 25 stride=20 pixlen=500 pal=4:3f7c5c6b9e449433 pix=1f0ca9f4b3f0ea39",
        );
    }

    #[test]
    fn offset() {
        check(
            &fx(include_bytes!("../../tests/fixtures/gif_offset.gif.xor")),
            "CONFIG ok 10 10",
            "DECODE ok Paletted 7 6 10 10 stride=3 pixlen=12 pal=4:763fcde2b58fdd4b pix=d920d77d3996de93",
        );
    }

    #[test]
    fn ptrns_33x17() {
        check(
            &fx(include_bytes!("../../tests/fixtures/gif_ptrns_33x17.gif.xor")),
            "CONFIG ok 33 17",
            "DECODE ok Paletted 0 0 33 17 stride=33 pixlen=561 pal=64:1a3d20e70cd3e7ec pix=e118ba62f68d7d22",
        );
    }

    #[test]
    fn triangle_001() {
        check(
            &fx(include_bytes!("../../tests/fixtures/gif_triangle-001.gif.xor")),
            "CONFIG ok 256 128",
            "DECODE ok Paletted 0 0 256 128 stride=256 pixlen=32768 pal=256:f580e501b863ef68 pix=e59f21cfd53468af",
        );
    }

    #[test]
    fn video_001_interlaced() {
        check(
            &fx(include_bytes!("../../tests/fixtures/gif_video-001.interlaced.gif.xor")),
            "CONFIG ok 150 103",
            "DECODE ok Paletted 0 0 150 103 stride=150 pixlen=15450 pal=256:37fbe8afed073092 pix=747c193767d5a120",
        );
    }
}
