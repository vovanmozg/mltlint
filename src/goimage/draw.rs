//! The parts of Go's image/draw that mltlint uses: compositing a
//! transparent image over white, and the 90° rotation.

use super::{Image, Plain, Rect};

const M: u32 = (1 << 16) - 1;

/// Go's `decodeOnWhite` after decoding: an opaque image is returned
/// unchanged; any other is drawn over white into a new `*image.RGBA`,
/// exactly as `draw.Draw(dst, dst.Bounds(), img, b.Min, draw.Over)` does.
pub fn on_white(img: Image) -> Image {
    if img.opaque() {
        return img;
    }
    let b = img.bounds();
    let (w, h) = (b.dx(), b.dy());
    let mut dst = Plain::new(Rect::wh(w, h), 4);
    dst.pix.iter_mut().for_each(|p| *p = 0xff);

    match &img {
        // drawCopyOver
        Image::Rgba(src) => {
            for y in 0..h {
                let so = src.offset(b.min_x, b.min_y + y, 4);
                let d0 = y as usize * dst.stride;
                for x in 0..w as usize {
                    let s = &src.pix[so + x * 4..so + x * 4 + 4];
                    let (sr, sg, sb, sa) =
                        (s[0] as u32 * 0x101, s[1] as u32 * 0x101, s[2] as u32 * 0x101, s[3] as u32 * 0x101);
                    let d = &mut dst.pix[d0 + x * 4..d0 + x * 4 + 4];
                    over(d, sr, sg, sb, sa);
                }
            }
        }
        // drawNRGBAOver
        Image::Nrgba(src) => {
            for y in 0..h {
                let so = src.offset(b.min_x, b.min_y + y, 4);
                let d0 = y as usize * dst.stride;
                for x in 0..w as usize {
                    let s = &src.pix[so + x * 4..so + x * 4 + 4];
                    let sa = s[3] as u32 * 0x101;
                    let sr = s[0] as u32 * sa / 0xff;
                    let sg = s[1] as u32 * sa / 0xff;
                    let sb = s[2] as u32 * sa / 0xff;
                    let d = &mut dst.pix[d0 + x * 4..d0 + x * 4 + 4];
                    over(d, sr, sg, sb, sa);
                }
            }
        }
        // drawRGBA through the image.RGBA64Image interface, which for every
        // type that reaches here gives the same values as At().RGBA().
        _ => {
            for y in 0..h {
                let d0 = y as usize * dst.stride;
                for x in 0..w {
                    let (sr, sg, sb, sa) = img.at(b.min_x + x, b.min_y + y).rgba();
                    let i = d0 + x as usize * 4;
                    over(&mut dst.pix[i..i + 4], sr, sg, sb, sa);
                }
            }
        }
    }
    Image::Rgba(dst)
}

#[inline]
fn over(d: &mut [u8], sr: u32, sg: u32, sb: u32, sa: u32) {
    let a = (M - sa).wrapping_mul(0x101);
    d[0] = (((d[0] as u32).wrapping_mul(a) / M).wrapping_add(sr) >> 8) as u8;
    d[1] = (((d[1] as u32).wrapping_mul(a) / M).wrapping_add(sg) >> 8) as u8;
    d[2] = (((d[2] as u32).wrapping_mul(a) / M).wrapping_add(sb) >> 8) as u8;
    d[3] = (((d[3] as u32).wrapping_mul(a) / M).wrapping_add(sa) >> 8) as u8;
}

/// Go's `rotate90`: the image rotated 90° clockwise as a new `*image.RGBA`,
/// built with `dst.Set(h-1-y, x, img.At(...))`.
pub fn rotate90(img: &Image) -> Image {
    let b = img.bounds();
    let (w, h) = (b.dx(), b.dy());
    let mut dst = Plain::new(Rect::wh(h, w), 4);
    let fast = match img {
        Image::Rgba(p) => Some(p),
        _ => None,
    };
    for y in 0..h {
        for x in 0..w {
            let px = match fast {
                Some(p) => {
                    let i = p.offset(b.min_x + x, b.min_y + y, 4);
                    [p.pix[i], p.pix[i + 1], p.pix[i + 2], p.pix[i + 3]]
                }
                None => {
                    let (r, g, bl, a) = img.at(b.min_x + x, b.min_y + y).rgba();
                    [(r >> 8) as u8, (g >> 8) as u8, (bl >> 8) as u8, (a >> 8) as u8]
                }
            };
            let o = dst.offset(h - 1 - y, x, 4);
            dst.pix[o..o + 4].copy_from_slice(&px);
        }
    }
    Image::Rgba(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_nrgba_becomes_white() {
        let mut p = Plain::new(Rect::wh(2, 1), 4);
        p.pix = vec![0, 0, 0, 0, 255, 0, 0, 255];
        match on_white(Image::Nrgba(p)) {
            Image::Rgba(o) => assert_eq!(o.pix, vec![255, 255, 255, 255, 255, 0, 0, 255]),
            _ => panic!("expected RGBA"),
        }
    }

    #[test]
    fn opaque_image_is_unchanged() {
        let p = Plain::new(Rect::wh(3, 3), 1);
        assert!(matches!(on_white(Image::Gray(p)), Image::Gray(_)));
    }

    #[test]
    fn rotate_turns_a_row_into_a_column() {
        // 2x1 image (red, green) becomes 1x2 with red on top.
        let mut p = Plain::new(Rect::wh(2, 1), 4);
        p.pix = vec![255, 0, 0, 255, 0, 255, 0, 255];
        match rotate90(&Image::Rgba(p)) {
            Image::Rgba(o) => {
                assert_eq!(o.rect, Rect::wh(1, 2));
                assert_eq!(o.pix, vec![255, 0, 0, 255, 0, 255, 0, 255]);
            }
            _ => panic!("expected RGBA"),
        }
    }
}
