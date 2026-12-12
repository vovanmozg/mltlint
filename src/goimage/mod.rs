//! Image types that mirror Go's `image` package.
//!
//! The perceptual hash must match the Go version bit for bit, and Go's hash
//! pipeline (nfnt/resize, goimagehash) behaves differently per concrete image
//! type. So decoders produce the same concrete types Go's decoders produce,
//! and all colour conversions follow `image/color` exactly.

pub mod bmp;
pub mod color;
pub mod draw;
pub mod gif;
pub mod jpeg;
pub mod png;
pub mod webp;

pub use color::Color;

/// Go's `image.Rectangle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub min_x: i32,
    pub min_y: i32,
    pub max_x: i32,
    pub max_y: i32,
}

impl Rect {
    pub fn new(min_x: i32, min_y: i32, max_x: i32, max_y: i32) -> Rect {
        Rect { min_x, min_y, max_x, max_y }
    }
    pub fn wh(w: i32, h: i32) -> Rect {
        Rect::new(0, 0, w, h)
    }
    pub fn dx(&self) -> i32 {
        self.max_x - self.min_x
    }
    pub fn dy(&self) -> i32 {
        self.max_y - self.min_y
    }
    pub fn empty(&self) -> bool {
        self.min_x >= self.max_x || self.min_y >= self.max_y
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.min_x <= x && x < self.max_x && self.min_y <= y && y < self.max_y
    }
}

/// Go's `image.YCbCrSubsampleRatio`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subsample {
    R444,
    R422,
    R420,
    R440,
    R411,
    R410,
}

/// Go's `yCbCrSize`.
pub fn ycbcr_size(r: Rect, ratio: Subsample) -> (i32, i32, i32, i32) {
    let (w, h) = (r.dx(), r.dy());
    let (cw, ch) = match ratio {
        Subsample::R422 => ((r.max_x + 1) / 2 - r.min_x / 2, h),
        Subsample::R420 => ((r.max_x + 1) / 2 - r.min_x / 2, (r.max_y + 1) / 2 - r.min_y / 2),
        Subsample::R440 => (w, (r.max_y + 1) / 2 - r.min_y / 2),
        Subsample::R411 => ((r.max_x + 3) / 4 - r.min_x / 4, h),
        Subsample::R410 => ((r.max_x + 3) / 4 - r.min_x / 4, (r.max_y + 1) / 2 - r.min_y / 2),
        Subsample::R444 => (w, h),
    };
    (w, h, cw, ch)
}

/// Go's `*image.YCbCr`.
#[derive(Clone, Debug)]
pub struct YCbCr {
    pub y: Vec<u8>,
    pub cb: Vec<u8>,
    pub cr: Vec<u8>,
    pub y_stride: usize,
    pub c_stride: usize,
    pub ratio: Subsample,
    pub rect: Rect,
}

/// Go's `image.NewYCbCr`. Go uses floor division here for the chroma
/// offsets; our rectangles in practice start at non-negative coordinates.
impl YCbCr {
    pub fn new(r: Rect, ratio: Subsample) -> YCbCr {
        let (w, h, cw, ch) = ycbcr_size(r, ratio);
        let (w, h, cw, ch) = (w.max(0) as usize, h.max(0) as usize, cw.max(0) as usize, ch.max(0) as usize);
        YCbCr {
            y: vec![0; w * h],
            cb: vec![0; cw * ch],
            cr: vec![0; cw * ch],
            y_stride: w,
            c_stride: cw,
            ratio,
            rect: r,
        }
    }
    pub fn y_offset(&self, x: i32, y: i32) -> usize {
        ((y - self.rect.min_y) as isize * self.y_stride as isize + (x - self.rect.min_x) as isize) as usize
    }
    pub fn c_offset(&self, x: i32, y: i32) -> usize {
        let r = &self.rect;
        let cs = self.c_stride as isize;
        let v: isize = match self.ratio {
            Subsample::R422 => (y - r.min_y) as isize * cs + (x / 2 - r.min_x / 2) as isize,
            Subsample::R420 => (y / 2 - r.min_y / 2) as isize * cs + (x / 2 - r.min_x / 2) as isize,
            Subsample::R440 => (y / 2 - r.min_y / 2) as isize * cs + (x - r.min_x) as isize,
            Subsample::R411 => (y - r.min_y) as isize * cs + (x / 4 - r.min_x / 4) as isize,
            Subsample::R410 => (y / 2 - r.min_y / 2) as isize * cs + (x / 4 - r.min_x / 4) as isize,
            Subsample::R444 => (y - r.min_y) as isize * cs + (x - r.min_x) as isize,
        };
        v as usize
    }
    /// Go's `YCbCrAt`.
    pub fn ycbcr_at(&self, x: i32, y: i32) -> (u8, u8, u8) {
        if !self.rect.contains(x, y) {
            return (0, 0, 0);
        }
        let yi = self.y_offset(x, y);
        let ci = self.c_offset(x, y);
        (self.y[yi], self.cb[ci], self.cr[ci])
    }
}

/// An image with a byte buffer, stride and rectangle, as Go's RGBA, NRGBA,
/// RGBA64, NRGBA64, Gray, Gray16, CMYK and Paletted are.
#[derive(Clone, Debug)]
pub struct Plain {
    pub pix: Vec<u8>,
    pub stride: usize,
    pub rect: Rect,
}

impl Plain {
    pub fn new(r: Rect, bytes_per_pixel: usize) -> Plain {
        let w = r.dx().max(0) as usize;
        let h = r.dy().max(0) as usize;
        Plain { pix: vec![0; w * h * bytes_per_pixel], stride: w * bytes_per_pixel, rect: r }
    }
    pub fn offset(&self, x: i32, y: i32, bpp: usize) -> usize {
        (y - self.rect.min_y) as usize * self.stride + (x - self.rect.min_x) as usize * bpp
    }
}

/// The concrete image types the Go decoders return and the hash pipeline
/// handles.
#[derive(Clone, Debug)]
pub enum Image {
    Rgba(Plain),
    Nrgba(Plain),
    Rgba64(Plain),
    Nrgba64(Plain),
    Gray(Plain),
    Gray16(Plain),
    Cmyk(Plain),
    Paletted(Plain, Vec<Color>),
    YCbCr(YCbCr),
    /// Go's `*image.NYCbCrA`: a YCbCr plus an alpha plane.
    NYCbCrA(YCbCr, Vec<u8>, usize),
}

impl Image {
    pub fn bounds(&self) -> Rect {
        match self {
            Image::Rgba(p)
            | Image::Nrgba(p)
            | Image::Rgba64(p)
            | Image::Nrgba64(p)
            | Image::Gray(p)
            | Image::Gray16(p)
            | Image::Cmyk(p)
            | Image::Paletted(p, _) => p.rect,
            Image::YCbCr(y) | Image::NYCbCrA(y, _, _) => y.rect,
        }
    }

    pub fn new_rgba(r: Rect) -> Image {
        Image::Rgba(Plain::new(r, 4))
    }

    /// Go's `img.At(x, y)`.
    pub fn at(&self, x: i32, y: i32) -> Color {
        let r = self.bounds();
        if !r.contains(x, y) {
            return match self {
                Image::Rgba(_) => Color::Rgba(0, 0, 0, 0),
                Image::Nrgba(_) => Color::Nrgba(0, 0, 0, 0),
                Image::Rgba64(_) => Color::Rgba64(0, 0, 0, 0),
                Image::Nrgba64(_) => Color::Nrgba64(0, 0, 0, 0),
                Image::Gray(_) => Color::Gray(0),
                Image::Gray16(_) => Color::Gray16(0),
                Image::Cmyk(_) => Color::Cmyk(0, 0, 0, 0),
                Image::Paletted(_, pal) => {
                    if pal.is_empty() {
                        Color::Nil
                    } else {
                        pal[0]
                    }
                }
                Image::YCbCr(_) => Color::YCbCr(0, 0, 0),
                Image::NYCbCrA(_, _, _) => Color::NYCbCrA(0, 0, 0, 0),
            };
        }
        match self {
            Image::Rgba(p) => {
                let i = p.offset(x, y, 4);
                let s = &p.pix[i..i + 4];
                Color::Rgba(s[0], s[1], s[2], s[3])
            }
            Image::Nrgba(p) => {
                let i = p.offset(x, y, 4);
                let s = &p.pix[i..i + 4];
                Color::Nrgba(s[0], s[1], s[2], s[3])
            }
            Image::Rgba64(p) => {
                let i = p.offset(x, y, 8);
                let s = &p.pix[i..i + 8];
                Color::Rgba64(be16(s, 0), be16(s, 2), be16(s, 4), be16(s, 6))
            }
            Image::Nrgba64(p) => {
                let i = p.offset(x, y, 8);
                let s = &p.pix[i..i + 8];
                Color::Nrgba64(be16(s, 0), be16(s, 2), be16(s, 4), be16(s, 6))
            }
            Image::Gray(p) => Color::Gray(p.pix[p.offset(x, y, 1)]),
            Image::Gray16(p) => {
                let i = p.offset(x, y, 2);
                Color::Gray16(be16(&p.pix, i))
            }
            Image::Cmyk(p) => {
                let i = p.offset(x, y, 4);
                let s = &p.pix[i..i + 4];
                Color::Cmyk(s[0], s[1], s[2], s[3])
            }
            Image::Paletted(p, pal) => {
                if pal.is_empty() {
                    return Color::Nil;
                }
                let idx = p.pix[p.offset(x, y, 1)] as usize;
                // Go would panic on an out-of-range index; decoders reject
                // such images, so this is only a guard.
                pal.get(idx).copied().unwrap_or(Color::Nil)
            }
            Image::YCbCr(yc) => {
                let (yy, cb, cr) = yc.ycbcr_at(x, y);
                Color::YCbCr(yy, cb, cr)
            }
            Image::NYCbCrA(yc, a, astride) => {
                let r = yc.rect;
                if !(x >= r.min_x && x < r.max_x && y >= r.min_y && y < r.max_y) {
                    return Color::NYCbCrA(0, 0, 0, 0);
                }
                let (yy, cb, cr) = yc.ycbcr_at(x, y);
                let ai = (y - yc.rect.min_y) as usize * *astride + (x - yc.rect.min_x) as usize;
                Color::NYCbCrA(yy, cb, cr, a[ai])
            }
        }
    }

    /// Go's `Opaque()` for each type.
    pub fn opaque(&self) -> bool {
        let r = self.bounds();
        match self {
            Image::YCbCr(_) | Image::Gray(_) | Image::Gray16(_) | Image::Cmyk(_) => true,
            Image::Rgba(p) | Image::Nrgba(p) => {
                if r.empty() {
                    return true;
                }
                rows(p, 4).all(|row| row.chunks_exact(4).all(|px| px[3] == 0xff))
            }
            Image::Rgba64(p) | Image::Nrgba64(p) => {
                if r.empty() {
                    return true;
                }
                rows(p, 8).all(|row| row.chunks_exact(8).all(|px| px[6] == 0xff && px[7] == 0xff))
            }
            Image::NYCbCrA(_, a, astride) => {
                if r.empty() {
                    return true;
                }
                let w = r.dx() as usize;
                (0..r.dy() as usize).all(|row| a[row * astride..row * astride + w].iter().all(|&v| v == 0xff))
            }
            Image::Paletted(p, pal) => {
                let mut present = [false; 256];
                for row in rows(p, 1) {
                    for &c in row {
                        present[c as usize] = true;
                    }
                }
                for (i, c) in pal.iter().enumerate() {
                    if i < 256 && present[i] && c.rgba().3 != 0xffff {
                        return false;
                    }
                }
                true
            }
        }
    }
}

fn rows(p: &Plain, bpp: usize) -> impl Iterator<Item = &[u8]> {
    let w = p.rect.dx().max(0) as usize * bpp;
    let h = p.rect.dy().max(0) as usize;
    (0..h).map(move |y| &p.pix[y * p.stride..y * p.stride + w])
}

pub fn be16(s: &[u8], i: usize) -> u16 {
    (s[i] as u16) << 8 | s[i + 1] as u16
}

/// Decodes `data` the way Go's `image.Decode` does with the decoders that
/// mltlint registers. Returns the format name and the image.
pub fn decode(data: &[u8]) -> Result<(Image, &'static str), String> {
    match sniff_format(data) {
        Some("jpeg") => jpeg::decode(data).map(|i| (i, "jpeg")),
        Some("png") => png::decode(data).map(|i| (i, "png")),
        Some("gif") => gif::decode(data).map(|i| (i, "gif")),
        Some("bmp") => bmp::decode(data).map(|i| (i, "bmp")),
        Some("webp") => webp::decode(data).map(|i| (i, "webp")),
        Some("tiff") => Err("tiff: not supported".into()),
        _ => Err("image: unknown format".into()),
    }
}

/// Like [`decode`], but a JPEG may come out reduced to 1/2, 1/4 or 1/8 of
/// its size while its shorter side stays at least `min_side` pixels (see
/// [`jpeg::decode_reduced`]). Other formats decode at full size.
pub fn decode_reduced(data: &[u8], min_side: usize) -> Result<(Image, &'static str), String> {
    match sniff_format(data) {
        Some("jpeg") => jpeg::decode_reduced(data, min_side).map(|i| (i, "jpeg")),
        _ => decode(data),
    }
}

/// Go's `image.DecodeConfig`: width and height from the header.
pub fn decode_config(data: &[u8]) -> Result<(i32, i32), String> {
    match sniff_format(data) {
        Some("jpeg") => jpeg::decode_config(data),
        Some("png") => png::decode_config(data),
        Some("gif") => gif::decode_config(data),
        Some("bmp") => bmp::decode_config(data),
        Some("webp") => webp::decode_config(data),
        Some("tiff") => tiff_config(data),
        _ => Err("image: unknown format".into()),
    }
}

/// Go's `image.Decode` picks the decoder by the magic strings each format
/// registers, in registration order.
fn sniff_format(data: &[u8]) -> Option<&'static str> {
    fn m(data: &[u8], magic: &[u8]) -> bool {
        data.len() >= magic.len() && magic.iter().zip(data).all(|(&a, &b)| a == b'?' || a == b)
    }
    // Registration order in the Go binary: gif, jpeg, png (std imports,
    // sorted), then x/image bmp, tiff, webp.
    if m(data, b"GIF8?a") {
        return Some("gif");
    }
    if m(data, b"\xff\xd8") {
        return Some("jpeg");
    }
    if m(data, b"\x89PNG\r\n\x1a\n") {
        return Some("png");
    }
    if m(data, b"BM????\x00\x00\x00\x00") {
        return Some("bmp");
    }
    if m(data, b"II\x2A\x00") || m(data, b"MM\x00\x2A") {
        return Some("tiff");
    }
    if m(data, b"RIFF????WEBPVP8") {
        return Some("webp");
    }
    None
}

/// TIFF files never reach decoding (Go's content sniffing does not call them
/// images), but `image.DecodeConfig` would still read their size.
fn tiff_config(_data: &[u8]) -> Result<(i32, i32), String> {
    Err("tiff: not supported".into())
}
