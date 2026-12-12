//! Go's `image/color` colour types and their `RGBA()` conversions.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    Rgba(u8, u8, u8, u8),
    Nrgba(u8, u8, u8, u8),
    Rgba64(u16, u16, u16, u16),
    Nrgba64(u16, u16, u16, u16),
    Gray(u8),
    Gray16(u16),
    Cmyk(u8, u8, u8, u8),
    YCbCr(u8, u8, u8),
    NYCbCrA(u8, u8, u8, u8),
    /// A nil colour, as a Paletted image with an empty palette returns.
    Nil,
}

impl Color {
    /// Go's `Color.RGBA()`: alpha-premultiplied 16-bit channels.
    pub fn rgba(&self) -> (u32, u32, u32, u32) {
        match *self {
            Color::Rgba(r, g, b, a) => (x101(r), x101(g), x101(b), x101(a)),
            Color::Nrgba(r, g, b, a) => {
                let a32 = a as u32;
                (x101(r) * a32 / 0xff, x101(g) * a32 / 0xff, x101(b) * a32 / 0xff, x101(a))
            }
            Color::Rgba64(r, g, b, a) => (r as u32, g as u32, b as u32, a as u32),
            Color::Nrgba64(r, g, b, a) => {
                let a32 = a as u32;
                (r as u32 * a32 / 0xffff, g as u32 * a32 / 0xffff, b as u32 * a32 / 0xffff, a32)
            }
            Color::Gray(y) => {
                let y = x101(y);
                (y, y, y, 0xffff)
            }
            Color::Gray16(y) => (y as u32, y as u32, y as u32, 0xffff),
            Color::Cmyk(c, m, y, k) => {
                let w = 0xffff - k as u32 * 0x101;
                let r = (0xffff - c as u32 * 0x101) * w / 0xffff;
                let g = (0xffff - m as u32 * 0x101) * w / 0xffff;
                let b = (0xffff - y as u32 * 0x101) * w / 0xffff;
                (r, g, b, 0xffff)
            }
            Color::YCbCr(y, cb, cr) => {
                let (r, g, b) = ycbcr_to_rgb16(y, cb, cr);
                (r, g, b, 0xffff)
            }
            Color::NYCbCrA(y, cb, cr, a) => {
                let (r, g, b) = ycbcr_to_rgb16(y, cb, cr);
                let a = a as u32 * 0x101;
                (r * a / 0xffff, g * a / 0xffff, b * a / 0xffff, a)
            }
            // Calling RGBA() on a nil color panics in Go; never reached.
            Color::Nil => (0, 0, 0, 0),
        }
    }
}

fn x101(v: u8) -> u32 {
    let v = v as u32;
    v | v << 8
}

/// Clamps the way Go's YCbCr.RGBA bit-twiddling does.
#[inline]
fn clamp16(v: i32) -> u32 {
    if (v as u32) & 0xff00_0000 == 0 {
        (v >> 8) as u32
    } else {
        (!(v >> 31) & 0xffff) as u32
    }
}

/// The colour part of Go's `YCbCr.RGBA()`.
pub fn ycbcr_to_rgb16(y: u8, cb: u8, cr: u8) -> (u32, u32, u32) {
    let yy1 = y as i32 * 0x10101;
    let cb1 = cb as i32 - 128;
    let cr1 = cr as i32 - 128;
    let r = clamp16(yy1.wrapping_add(91881 * cr1));
    let g = clamp16(yy1.wrapping_sub(22554 * cb1).wrapping_sub(46802 * cr1));
    let b = clamp16(yy1.wrapping_add(116130 * cb1));
    (r, g, b)
}

#[inline]
fn clamp8(v: i32) -> u8 {
    if (v as u32) & 0xff00_0000 == 0 {
        (v >> 16) as u8
    } else {
        (!(v >> 31)) as u8
    }
}

/// Go's `color.YCbCrToRGB`.
pub fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> (u8, u8, u8) {
    let yy1 = y as i32 * 0x10101;
    let cb1 = cb as i32 - 128;
    let cr1 = cr as i32 - 128;
    let r = clamp8(yy1.wrapping_add(91881 * cr1));
    let g = clamp8(yy1.wrapping_sub(22554 * cb1).wrapping_sub(46802 * cr1));
    let b = clamp8(yy1.wrapping_add(116130 * cb1));
    (r, g, b)
}

/// Go's `color.RGBToYCbCr`.
pub fn rgb_to_ycbcr(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let (r1, g1, b1) = (r as i32, g as i32, b as i32);
    let yy = (19595 * r1 + 38470 * g1 + 7471 * b1 + (1 << 15)) >> 16;
    let mut cb = -11056 * r1 - 21712 * g1 + 32768 * b1 + (257 << 15);
    if (cb as u32) & 0xff00_0000 == 0 {
        cb >>= 16;
    } else {
        cb = !(cb >> 31);
    }
    let mut cr = 32768 * r1 - 27440 * g1 - 5328 * b1 + (257 << 15);
    if (cr as u32) & 0xff00_0000 == 0 {
        cr >>= 16;
    } else {
        cr = !(cr >> 31);
    }
    (yy as u8, cb as u8, cr as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Values printed by Go 1.26 (the comment in ycbcr.go says 0x808d; the code gives 0x808e).
    #[test]
    fn ycbcr_rgba_matches_go() {
        let (r, g, b, _) = Color::YCbCr(0x7f, 0x7f, 0x7f).rgba();
        assert_eq!((r, g, b), (0x7e18, 0x808e, 0x7db9));
    }

    #[test]
    fn nrgba_premultiplies() {
        assert_eq!(Color::Nrgba(0xff, 0, 0, 0x80).rgba(), (0x8080, 0, 0, 0x8080));
    }
}
