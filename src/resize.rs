//! Port of `github.com/nfnt/resize` `Resize(w, h, img, Bilinear)`.
//!
//! nfnt/resize filters each concrete image type differently (8-bit integer
//! weights for RGBA/NRGBA/Gray/YCbCr, 16-bit for the rest) and returns a
//! different concrete type for each. goimagehash then reads the result
//! through that type, so all of this has to match Go to get the same hash.

use crate::goimage::{Image, Plain, Rect, Subsample, YCbCr};

fn linear(x: f64) -> f64 {
    let x = x.abs();
    if x <= 1.0 {
        1.0 - x
    } else {
        0.0
    }
}

const TAPS: usize = 2; // Bilinear
const BLUR: f64 = 1.0;

struct Weights<T> {
    coeffs: Vec<T>,
    start: Vec<i64>,
    len: usize,
}

fn weights<T>(dy: usize, scale: f64, to: impl Fn(f64) -> T) -> Weights<T> {
    let len = TAPS * ((BLUR * scale).ceil().max(1.0) as i64) as usize;
    let factor = (1.0 / (BLUR * scale)).min(1.0);
    let mut coeffs = Vec::with_capacity(dy * len);
    let mut start = Vec::with_capacity(dy);
    for y in 0..dy {
        let mut interp = scale * (y as f64 + 0.5) - 0.5;
        let s = interp as i64 - len as i64 / 2 + 1;
        start.push(s);
        interp -= s as f64;
        for i in 0..len {
            coeffs.push(to((interp - i as f64) * factor));
        }
    }
    Weights { coeffs, start, len }
}

fn weights8(dy: usize, scale: f64) -> Weights<i32> {
    // Go: int16(kernel(in) * 256), widened to int32 when used.
    weights(dy, scale, |v| (linear(v) * 256.0) as i16 as i32)
}

fn weights16(dy: usize, scale: f64) -> Weights<i64> {
    weights(dy, scale, |v| (linear(v) * 65536.0) as i32 as i64)
}

fn clamp_u8(v: i32) -> u8 {
    if (v as u32) < 256 {
        v as u8
    } else if v > 255 {
        255
    } else {
        0
    }
}

fn clamp_u16(v: i64) -> u16 {
    if (v as u64) < 65536 {
        v as u16
    } else if v > 65535 {
        65535
    } else {
        0
    }
}

/// One horizontal filter pass with 8-bit weights. Produces a transposed
/// `rows_out x n_out` buffer of C channels: for each input row `x` and each
/// output column `y`, the filtered value. `get(x, xi)` reads input row `x`,
/// column `xi` (already clamped).
fn pass8<const C: usize>(
    rows: usize,
    n_out: usize,
    in_w: usize,
    w: &Weights<i32>,
    get: impl Fn(usize, usize) -> [i32; C],
) -> Vec<[u8; C]> {
    let max_x = in_w as i64 - 1;
    let mut out = vec![[0u8; C]; rows * n_out];
    for x in 0..rows {
        for y in 0..n_out {
            let mut acc = [0i32; C];
            let mut sum = 0i32;
            let start = w.start[y];
            let ci = y * w.len;
            for i in 0..w.len {
                let coeff = w.coeffs[ci + i];
                if coeff != 0 {
                    let xi = (start + i as i64).clamp(0, max_x.max(0)) as usize;
                    let v = get(x, xi);
                    for c in 0..C {
                        acc[c] = acc[c].wrapping_add(coeff.wrapping_mul(v[c]));
                    }
                    sum = sum.wrapping_add(coeff);
                }
            }
            let o = &mut out[x * n_out + y];
            for c in 0..C {
                o[c] = clamp_u8(acc[c].wrapping_div(sum));
            }
        }
    }
    out
}

/// The same with 16-bit weights and 16-bit values.
fn pass16<const C: usize>(
    rows: usize,
    n_out: usize,
    in_w: usize,
    w: &Weights<i64>,
    get: impl Fn(usize, usize) -> [i64; C],
) -> Vec<[u16; C]> {
    let max_x = in_w as i64 - 1;
    let mut out = vec![[0u16; C]; rows * n_out];
    for x in 0..rows {
        for y in 0..n_out {
            let mut acc = [0i64; C];
            let mut sum = 0i64;
            let start = w.start[y];
            let ci = y * w.len;
            for i in 0..w.len {
                let coeff = w.coeffs[ci + i];
                if coeff != 0 {
                    let xi = (start + i as i64).clamp(0, max_x.max(0)) as usize;
                    let v = get(x, xi);
                    for c in 0..C {
                        acc[c] = acc[c].wrapping_add(coeff.wrapping_mul(v[c]));
                    }
                    sum = sum.wrapping_add(coeff);
                }
            }
            let o = &mut out[x * n_out + y];
            for c in 0..C {
                o[c] = clamp_u16(acc[c].wrapping_div(sum));
            }
        }
    }
    out
}

/// Two 8-bit passes: input (in_w x in_h) -> temp (transposed) -> result.
/// Returns the result in row-major order, `width * height` pixels.
fn two_pass8<const C: usize>(
    in_w: usize,
    in_h: usize,
    width: usize,
    height: usize,
    sx: f64,
    sy: f64,
    get: impl Fn(usize, usize) -> [i32; C],
) -> Vec<[u8; C]> {
    let w1 = weights8(width, sx);
    // temp[x_in_row * width + y_out_col]
    let temp = pass8::<C>(in_h, width, in_w, &w1, get);
    finish8(temp, in_h, width, height, sy)
}

/// The second 8-bit pass over `temp` (`in_h` rows of `width` values, as the
/// first pass leaves it), then the transpose back to row-major order.
fn finish8<const C: usize>(temp: Vec<[u8; C]>, in_h: usize, width: usize, height: usize, sy: f64) -> Vec<[u8; C]> {
    let w2 = weights8(height, sy);
    // result row-major: pass2 x = output column (temp row), y = output row.
    let t = pass8::<C>(width, height, in_h, &w2, |x, xi| {
        let p = temp[xi * width + x];
        let mut v = [0i32; C];
        for c in 0..C {
            v[c] = p[c] as i32;
        }
        v
    });
    // t[x * height + y] is the pixel at column x, row y.
    let mut out = vec![[0u8; C]; width * height];
    for x in 0..width {
        for y in 0..height {
            out[y * width + x] = t[x * height + y];
        }
    }
    out
}

fn two_pass16<const C: usize>(
    in_w: usize,
    in_h: usize,
    width: usize,
    height: usize,
    sx: f64,
    sy: f64,
    get: impl Fn(usize, usize) -> [i64; C],
) -> Vec<[u16; C]> {
    let w1 = weights16(width, sx);
    let temp = pass16::<C>(in_h, width, in_w, &w1, get);
    let w2 = weights16(height, sy);
    let t = pass16::<C>(width, height, in_h, &w2, |x, xi| {
        let p = temp[xi * width + x];
        let mut v = [0i64; C];
        for c in 0..C {
            v[c] = p[c] as i64;
        }
        v
    });
    let mut out = vec![[0u16; C]; width * height];
    for x in 0..width {
        for y in 0..height {
            out[y * width + x] = t[x * height + y];
        }
    }
    out
}

fn plain_from8<const C: usize>(px: Vec<[u8; C]>, width: usize, height: usize) -> Plain {
    let mut p = Plain::new(Rect::wh(width as i32, height as i32), C);
    for (i, v) in px.iter().enumerate() {
        p.pix[i * C..i * C + C].copy_from_slice(v);
    }
    p
}

fn plain_from16<const C: usize>(px: Vec<[u16; C]>, width: usize, height: usize) -> Plain {
    let mut p = Plain::new(Rect::wh(width as i32, height as i32), C * 2);
    for (i, v) in px.iter().enumerate() {
        for (c, &x) in v.iter().enumerate() {
            p.pix[i * C * 2 + c * 2] = (x >> 8) as u8;
            p.pix[i * C * 2 + c * 2 + 1] = x as u8;
        }
    }
    p
}

/// `resize.Resize(width, height, img, resize.Bilinear)` with both sizes
/// non-zero.
pub fn resize_bilinear(width: usize, height: usize, img: &Image) -> Image {
    let b = img.bounds();
    let (in_w, in_h) = (b.dx(), b.dy());
    let sx = in_w as f64 / width as f64;
    let sy = in_h as f64 / height as f64;

    if width as i32 == in_w && height as i32 == in_h {
        return img.clone();
    }
    if in_w <= 0 || in_h <= 0 {
        return img.clone();
    }
    let (in_w, in_h) = (in_w as usize, in_h as usize);

    match img {
        Image::Rgba(p) => {
            let px = two_pass8::<4>(in_w, in_h, width, height, sx, sy, |row, xi| {
                let i = row * p.stride + xi * 4;
                [p.pix[i] as i32, p.pix[i + 1] as i32, p.pix[i + 2] as i32, p.pix[i + 3] as i32]
            });
            Image::Rgba(plain_from8(px, width, height))
        }
        Image::Nrgba(p) => {
            let px = two_pass8::<4>(in_w, in_h, width, height, sx, sy, |row, xi| {
                let i = row * p.stride + xi * 4;
                let a = p.pix[i + 3] as i32;
                [p.pix[i] as i32 * a / 0xff, p.pix[i + 1] as i32 * a / 0xff, p.pix[i + 2] as i32 * a / 0xff, a]
            });
            Image::Rgba(plain_from8(px, width, height))
        }
        Image::Gray(p) => {
            let px = two_pass8::<1>(in_w, in_h, width, height, sx, sy, |row, xi| [p.pix[row * p.stride + xi] as i32]);
            Image::Gray(plain_from8(px, width, height))
        }
        Image::YCbCr(yc) => {
            // imageYCbCrToYCC: chroma sampled by plain division, ignoring Rect.Min.
            let (dx, dy) = match yc.ratio {
                Subsample::R444 => (1, 1),
                Subsample::R422 => (2, 1),
                Subsample::R420 => (2, 2),
                Subsample::R440 => (1, 2),
                Subsample::R411 => (4, 1),
                Subsample::R410 => (4, 2),
            };
            let px = match fast::ycc_first_pass(yc, dx, dy, in_w, in_h, width, sx) {
                Some(temp) => finish8(temp, in_h, width, height, sy),
                // Planes too short for the rectangle: the reference path
                // fails on them the same way Go does.
                None => two_pass8::<3>(in_w, in_h, width, height, sx, sy, |row, xi| {
                    let ci = (row / dy) * yc.c_stride + xi / dx;
                    [yc.y[row * yc.y_stride + xi] as i32, yc.cb[ci] as i32, yc.cr[ci] as i32]
                }),
            };
            let mut out = YCbCr::new(Rect::wh(width as i32, height as i32), Subsample::R444);
            for (i, v) in px.iter().enumerate() {
                out.y[i] = v[0];
                out.cb[i] = v[1];
                out.cr[i] = v[2];
            }
            Image::YCbCr(out)
        }
        Image::Rgba64(p) => {
            let px = two_pass16::<4>(in_w, in_h, width, height, sx, sy, |row, xi| {
                let i = row * p.stride + xi * 8;
                let g = |k: usize| (p.pix[i + k] as i64) << 8 | p.pix[i + k + 1] as i64;
                [g(0), g(2), g(4), g(6)]
            });
            Image::Rgba64(plain_from16(px, width, height))
        }
        Image::Nrgba64(p) => {
            let px = two_pass16::<4>(in_w, in_h, width, height, sx, sy, |row, xi| {
                let i = row * p.stride + xi * 8;
                let g = |k: usize| (p.pix[i + k] as i64) << 8 | p.pix[i + k + 1] as i64;
                let a = g(6);
                [g(0) * a / 0xffff, g(2) * a / 0xffff, g(4) * a / 0xffff, a]
            });
            Image::Rgba64(plain_from16(px, width, height))
        }
        Image::Gray16(p) => {
            let px = two_pass16::<1>(in_w, in_h, width, height, sx, sy, |row, xi| {
                let i = row * p.stride + xi * 2;
                [(p.pix[i] as i64) << 8 | p.pix[i + 1] as i64]
            });
            Image::Gray16(plain_from16(px, width, height))
        }
        // resizeGeneric: reads every pixel through At().RGBA().
        Image::Cmyk(_) | Image::Paletted(_, _) | Image::NYCbCrA(_, _, _) => {
            let px = two_pass16::<4>(in_w, in_h, width, height, sx, sy, |row, xi| {
                let (r, g, bl, a) = img.at(xi as i32 + b.min_x, row as i32 + b.min_y).rgba();
                [r as i64, g as i64, bl as i64, a as i64]
            });
            Image::Rgba64(plain_from16(px, width, height))
        }
    }
}

/// Faster first passes that give the same bytes as [`pass8`].
///
/// All filter arithmetic is wrapping `i32`, which is commutative and
/// associative, so a sum may be taken in any order and taps that clamp to the
/// same input index may be merged into one weight. Nothing else changes.
pub(crate) mod fast {
    use super::{clamp_u8, weights8, Rgb8};
    use crate::goimage::YCbCr;

    /// The filter for one output sample after edge clamping: weights over the
    /// input indices `lo..lo + w.len()`, and the plain sum of the original
    /// non-zero coefficients (the divisor).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Tap {
        pub lo: usize,
        pub w: Vec<i32>,
        pub sum: i32,
    }

    /// The taps `pass8` uses for `n_out` outputs over `in_len` inputs.
    pub fn taps8(n_out: usize, in_len: usize, scale: f64) -> Vec<Tap> {
        let wt = weights8(n_out, scale);
        let max = (in_len as i64 - 1).max(0);
        (0..n_out)
            .map(|y| {
                let mut pairs = Vec::with_capacity(wt.len);
                let mut sum = 0i32;
                for i in 0..wt.len {
                    let c = wt.coeffs[y * wt.len + i];
                    if c != 0 {
                        pairs.push(((wt.start[y] + i as i64).clamp(0, max) as usize, c));
                        sum = sum.wrapping_add(c);
                    }
                }
                let lo = pairs.iter().map(|p| p.0).min().unwrap_or(0);
                let hi = pairs.iter().map(|p| p.0).max().unwrap_or(0);
                let mut w = if pairs.is_empty() { Vec::new() } else { vec![0i32; hi - lo + 1] };
                for (i, c) in pairs {
                    w[i - lo] = w[i - lo].wrapping_add(c);
                }
                Tap { lo, w, sum }
            })
            .collect()
    }

    /// The same taps for an input read backwards (index `n - 1 - i`).
    pub fn reversed(taps: &[Tap], n: usize) -> Vec<Tap> {
        taps.iter()
            .map(|t| {
                if t.w.is_empty() {
                    return t.clone();
                }
                let mut w = t.w.clone();
                w.reverse();
                Tap { lo: n - (t.lo + t.w.len()), w, sum: t.sum }
            })
            .collect()
    }

    /// Taps over chroma samples when input index `i` reads chroma `i / d`.
    pub fn subsampled(taps: &[Tap], d: usize) -> Vec<Tap> {
        taps.iter()
            .map(|t| {
                if t.w.is_empty() || d == 1 {
                    return t.clone();
                }
                let lo = t.lo / d;
                let hi = (t.lo + t.w.len() - 1) / d;
                let mut w = vec![0i32; hi - lo + 1];
                for (k, &c) in t.w.iter().enumerate() {
                    let i = (t.lo + k) / d - lo;
                    w[i] = w[i].wrapping_add(c);
                }
                Tap { lo, w, sum: t.sum }
            })
            .collect()
    }

    #[inline(always)]
    fn dot(w: &[i32], x: &[u8]) -> i32 {
        let mut s = 0i32;
        for (a, &b) in w.iter().zip(x) {
            s = s.wrapping_add(a.wrapping_mul(b as i32));
        }
        s
    }

    #[inline(always)]
    fn div(acc: i32, sum: i32) -> u8 {
        clamp_u8(acc.wrapping_div(sum))
    }

    /// Filters one row: `out[j]` for every tap.
    #[inline(always)]
    fn row_into<const C: usize>(row: &[u8], taps: &[Tap], out: &mut [[u8; C]], c: usize) {
        for (o, t) in out.iter_mut().zip(taps) {
            o[c] = div(dot(&t.w, &row[t.lo..t.lo + t.w.len()]), t.sum);
        }
    }

    /// `acc[x] += w * row[x]` for a whole row.
    #[inline(always)]
    fn mul_add(acc: &mut [i32], row: &[u8], w: i32) {
        for (a, &b) in acc.iter_mut().zip(row) {
            *a = a.wrapping_add(w.wrapping_mul(b as i32));
        }
    }

    macro_rules! multiversion {
        ($(#[$m:meta])* $vis:vis fn $name:ident($($arg:ident: $t:ty),*) $(-> $r:ty)? $body:block) => {
            $(#[$m])*
            $vis fn $name($($arg: $t),*) $(-> $r)? {
                #[inline(always)]
                fn imp($($arg: $t),*) $(-> $r)? $body
                #[cfg(target_arch = "x86_64")]
                {
                    #[target_feature(enable = "avx2")]
                    unsafe fn avx2($($arg: $t),*) $(-> $r)? { imp($($arg),*) }
                    if std::arch::is_x86_feature_detected!("avx2") {
                        // SAFETY: the CPU supports AVX2.
                        return unsafe { avx2($($arg),*) };
                    }
                }
                imp($($arg),*)
            }
        };
    }

    multiversion! {
        /// `ycbcr_to_rgb16(y, cb, cr) >> 8` for each pixel of a row. For
        /// the high byte, Go's 16-bit clamp is a clamp to [0, 2^24) and a
        /// shift by 16.
        pub fn ycc_to_rgb8(y: &[u8], cb: &[u8], cr: &[u8], r: &mut [u8], g: &mut [u8], b: &mut [u8]) {
            let n = y.len().min(cb.len()).min(cr.len()).min(r.len()).min(g.len()).min(b.len());
            let q = |v: i32| (v.clamp(0, 0xff_ffff) >> 16) as u8;
            for i in 0..n {
                let yy1 = y[i] as i32 * 0x10101;
                let cb1 = cb[i] as i32 - 128;
                let cr1 = cr[i] as i32 - 128;
                r[i] = q(yy1.wrapping_add(91881 * cr1));
                g[i] = q(yy1.wrapping_sub(22554 * cb1).wrapping_sub(46802 * cr1));
                b[i] = q(yy1.wrapping_add(116130 * cb1));
            }
        }
    }

    multiversion! {
        /// Rows of one plane: for each `r` in `rows`, filters `plane[r*stride..]`
        /// into `out[i * taps.len() + j][c]`, where `i` counts the rows.
        fn rows_pass3(plane: &[u8], stride: usize, rows: &[usize], taps: &[Tap], out: &mut [[u8; 3]], c: usize) {
            let n = taps.len();
            for (i, &r) in rows.iter().enumerate() {
                row_into::<3>(&plane[r * stride..], taps, &mut out[i * n..i * n + n], c);
            }
        }
    }

    multiversion! {
        /// Columns of one `w`-wide plane filtered along y: `out[j][x]`.
        fn cols_pass(plane: &[u8], w: usize, taps: &[Tap], out: &mut [Vec<u8>]) {
            let mut acc = vec![0i32; w];
            for (o, t) in out.iter_mut().zip(taps) {
                acc.iter_mut().for_each(|a| *a = 0);
                for (k, &c) in t.w.iter().enumerate() {
                    if c != 0 {
                        let r = (t.lo + k) * w;
                        mul_add(&mut acc, &plane[r..r + w], c);
                    }
                }
                o.clear();
                o.extend(acc.iter().map(|&a| div(a, t.sum)));
            }
        }
    }

    /// Whether `taps` read up to index `n - 1` at most.
    fn fits(taps: &[Tap], n: usize) -> bool {
        taps.iter().all(|t| t.lo + t.w.len() <= n.max(1))
    }

    /// The first pass of the YCbCr resize, or `None` when a plane is shorter
    /// than the rectangle needs.
    pub fn ycc_first_pass(
        yc: &YCbCr,
        dx: usize,
        dy: usize,
        in_w: usize,
        in_h: usize,
        width: usize,
        sx: f64,
    ) -> Option<Vec<[u8; 3]>> {
        let last_y = (in_h - 1) * yc.y_stride + in_w - 1;
        let last_c = ((in_h - 1) / dy) * yc.c_stride + (in_w - 1) / dx;
        if last_y >= yc.y.len() || last_c >= yc.cb.len() || last_c >= yc.cr.len() {
            return None;
        }
        let taps = taps8(width, in_w, sx);
        if taps.iter().any(|t| t.w.is_empty() || t.sum == 0) || !fits(&taps, in_w) {
            return None;
        }
        let ctaps = subsampled(&taps, dx);
        let mut temp = vec![[0u8; 3]; in_h * width];
        let rows: Vec<usize> = (0..in_h).collect();
        rows_pass3(&yc.y, yc.y_stride, &rows, &taps, &mut temp, 0);
        // Rows that share a chroma row get the same chroma values.
        let crows: Vec<usize> = (0..in_h.div_ceil(dy)).collect();
        let mut ct = vec![[0u8; 3]; crows.len() * width];
        rows_pass3(&yc.cb, yc.c_stride, &crows, &ctaps, &mut ct, 1);
        rows_pass3(&yc.cr, yc.c_stride, &crows, &ctaps, &mut ct, 2);
        for r in 0..in_h {
            let src = &ct[(r / dy) * width..(r / dy) * width + width];
            for (d, s) in temp[r * width..r * width + width].iter_mut().zip(src) {
                d[1] = s[1];
                d[2] = s[2];
            }
        }
        Some(temp)
    }

    /// The resized 90°, 180° and 270° turns of `src`, as `resize.Resize`
    /// gives them for the `*image.RGBA` that `rotate90` builds: only the
    /// colour channels, `width * height` row-major pixels each. `None` when a
    /// filter cannot be used (then the caller rotates for real).
    pub fn rotated(src: &Rgb8, width: usize, height: usize) -> Option<[Vec<[u8; 3]>; 3]> {
        let (w, h) = (src.w, src.h);
        // The 90° and 270° turns are h wide and w high; 180° is w x h.
        let (sx_t, sy_t) = (h as f64 / width as f64, w as f64 / height as f64);
        let (sx_s, sy_s) = (w as f64 / width as f64, h as f64 / height as f64);
        let tx = taps8(width, h, sx_t); // along the turned rows = source columns
        let sx = taps8(width, w, sx_s); // along the source rows, for 180°
        if [&tx, &sx].iter().any(|t| t.iter().any(|t| t.w.is_empty() || t.sum == 0)) || !fits(&tx, h) || !fits(&sx, w) {
            return None;
        }

        // 270°: turned row Y is source column w-1-Y read top down.
        // 90°: turned row Y is source column Y read bottom up.
        let tx_rev = reversed(&tx, h);
        let n = width;
        let mut fwd: [Vec<Vec<u8>>; 3] = Default::default();
        for (c, f) in fwd.iter_mut().enumerate() {
            *f = vec![Vec::new(); n];
            cols_pass(&src.planes[c], w, &tx, f);
        }
        // With a mirror-symmetric filter the bottom-up pass is the top-down
        // one with the outputs in reverse order.
        let symmetric = (0..n).all(|j| tx_rev[j] == tx[n - 1 - j]);
        let mut rev: [Vec<Vec<u8>>; 3] = Default::default();
        if !symmetric {
            for (c, r) in rev.iter_mut().enumerate() {
                *r = vec![Vec::new(); n];
                cols_pass(&src.planes[c], w, &tx_rev, r);
            }
        }
        let mut t90 = vec![[0u8; 3]; w * n];
        let mut t270 = vec![[0u8; 3]; w * n];
        for c in 0..3 {
            for j in 0..n {
                let col90: &[u8] = if symmetric { &fwd[c][n - 1 - j] } else { &rev[c][j] };
                for y in 0..w {
                    t90[y * n + j][c] = col90[y];
                    t270[y * n + j][c] = fwd[c][j][w - 1 - y];
                }
            }
        }

        // 180°: turned row Y is source row h-1-Y read right to left.
        let sx_rev = reversed(&sx, w);
        let mut t180 = vec![[0u8; 3]; h * n];
        let rows: Vec<usize> = (0..h).rev().collect();
        for c in 0..3 {
            rows_pass3(&src.planes[c], w, &rows, &sx_rev, &mut t180, c);
        }

        Some([
            super::finish8(t90, w, width, height, sy_t),
            super::finish8(t180, h, width, height, sy_s),
            super::finish8(t270, w, width, height, sy_t),
        ])
    }
}

/// An image's colour as `rotate90` copies it (`At().RGBA() >> 8`), one
/// plane per channel.
pub struct Rgb8 {
    pub w: usize,
    pub h: usize,
    pub planes: [Vec<u8>; 3],
}

impl Rgb8 {
    pub fn from_image(img: &Image) -> Rgb8 {
        let b = img.bounds();
        let (w, h) = (b.dx().max(0) as usize, b.dy().max(0) as usize);
        let mut planes: [Vec<u8>; 3] = [vec![0; w * h], vec![0; w * h], vec![0; w * h]];
        match img {
            Image::Rgba(p) => {
                for y in 0..h {
                    let o = p.offset(b.min_x, b.min_y + y as i32, 4);
                    for (x, px) in p.pix[o..o + w * 4].chunks_exact(4).enumerate() {
                        for c in 0..3 {
                            planes[c][y * w + x] = px[c];
                        }
                    }
                }
            }
            Image::YCbCr(yc) => {
                // c_offset is a row term plus a column term, so the column
                // part is the same on every row.
                let c0 = |yy: i32| yc.c_offset(b.min_x, yy) as isize;
                let cdx: Vec<isize> = (0..w).map(|x| yc.c_offset(b.min_x + x as i32, b.min_y) as isize - c0(b.min_y)).collect();
                let [p0, p1, p2] = &mut planes;
                let (mut cbr, mut crr) = (vec![0u8; w], vec![0u8; w]);
                for y in 0..h {
                    let yy = b.min_y + y as i32;
                    let yrow = &yc.y[yc.y_offset(b.min_x, yy)..][..w];
                    let cbase = c0(yy);
                    for ((cb, cr), &dc) in cbr.iter_mut().zip(crr.iter_mut()).zip(&cdx) {
                        let ci = (cbase + dc) as usize;
                        (*cb, *cr) = (yc.cb[ci], yc.cr[ci]);
                    }
                    let o = y * w..y * w + w;
                    fast::ycc_to_rgb8(yrow, &cbr, &crr, &mut p0[o.clone()], &mut p1[o.clone()], &mut p2[o]);
                }
            }
            _ => {
                for y in 0..h {
                    for x in 0..w {
                        let (r, g, bl, _) = img.at(b.min_x + x as i32, b.min_y + y as i32).rgba();
                        planes[0][y * w + x] = (r >> 8) as u8;
                        planes[1][y * w + x] = (g >> 8) as u8;
                        planes[2][y * w + x] = (bl >> 8) as u8;
                    }
                }
            }
        }
        Rgb8 { w, h, planes }
    }
}

/// A resized turn as the `*image.RGBA` that `resize.Resize` returns. The
/// alpha channel does not enter the hash; it is set to opaque.
pub fn rgba_from_rgb(px: &[[u8; 3]], width: usize, height: usize) -> Image {
    let mut p = Plain::new(Rect::wh(width as i32, height as i32), 4);
    for (i, v) in px.iter().enumerate() {
        p.pix[i * 4..i * 4 + 3].copy_from_slice(v);
        p.pix[i * 4 + 3] = 0xff;
    }
    Image::Rgba(p)
}

/// The planes back as an `*image.RGBA`, which `rotate90` copies unchanged.
pub fn rgba_from_planes(src: &Rgb8) -> Image {
    let mut p = Plain::new(Rect::wh(src.w as i32, src.h as i32), 4);
    for i in 0..src.w * src.h {
        for c in 0..3 {
            p.pix[i * 4 + c] = src.planes[c][i];
        }
        p.pix[i * 4 + 3] = 0xff;
    }
    Image::Rgba(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goimage::draw;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn byte(&mut self) -> u8 {
            (self.next() >> 24) as u8
        }
    }

    const RATIOS: [Subsample; 6] =
        [Subsample::R444, Subsample::R422, Subsample::R420, Subsample::R440, Subsample::R411, Subsample::R410];
    const SIZES: [(i32, i32); 9] = [(1, 1), (2, 3), (7, 5), (63, 64), (64, 65), (65, 64), (97, 130), (200, 31), (8, 300)];

    fn ycbcr(rng: &mut Rng, r: Rect, ratio: Subsample) -> YCbCr {
        let mut yc = YCbCr::new(r, ratio);
        for v in yc.y.iter_mut().chain(yc.cb.iter_mut()).chain(yc.cr.iter_mut()) {
            *v = rng.byte();
        }
        yc
    }

    fn rgb(img: &Image) -> Vec<[u8; 3]> {
        let b = img.bounds();
        let mut out = Vec::new();
        for y in b.min_y..b.max_y {
            for x in b.min_x..b.max_x {
                let (r, g, bl, _) = img.at(x, y).rgba();
                out.push([(r >> 8) as u8, (g >> 8) as u8, (bl >> 8) as u8]);
            }
        }
        out
    }

    #[test]
    fn ycc_first_pass_matches_reference() {
        let mut rng = Rng(0x1234_5678_9abc_def1);
        for ratio in RATIOS {
            for (w, h) in SIZES {
                let yc = ycbcr(&mut rng, Rect::wh(w, h), ratio);
                for (ow, oh) in [(64usize, 64usize), (3, 5), (w as usize * 2, h as usize + 1)] {
                    let (dx, dy) = match ratio {
                        Subsample::R444 => (1, 1),
                        Subsample::R422 => (2, 1),
                        Subsample::R420 => (2, 2),
                        Subsample::R440 => (1, 2),
                        Subsample::R411 => (4, 1),
                        Subsample::R410 => (4, 2),
                    };
                    let (iw, ih) = (w as usize, h as usize);
                    let (sx, sy) = (iw as f64 / ow as f64, ih as f64 / oh as f64);
                    let want = two_pass8::<3>(iw, ih, ow, oh, sx, sy, |row, xi| {
                        let ci = (row / dy) * yc.c_stride + xi / dx;
                        [yc.y[row * yc.y_stride + xi] as i32, yc.cb[ci] as i32, yc.cr[ci] as i32]
                    });
                    let got = fast::ycc_first_pass(&yc, dx, dy, iw, ih, ow, sx).map(|t| finish8(t, ih, ow, oh, sy));
                    assert_eq!(got.as_ref(), Some(&want), "{ratio:?} {w}x{h} -> {ow}x{oh}");
                }
            }
        }
    }

    #[test]
    fn rgb8_matches_at() {
        let mut rng = Rng(0xdead_beef_cafe_f00d);
        for ratio in RATIOS {
            for (w, h) in SIZES {
                // Odd origins too: chroma offsets then depend on the origin.
                for (x0, y0) in [(0, 0), (3, 5), (1, 2)] {
                    let img = Image::YCbCr(ycbcr(&mut rng, Rect::new(x0, y0, x0 + w, y0 + h), ratio));
                    let p = Rgb8::from_image(&img);
                    let got: Vec<[u8; 3]> = (0..p.w * p.h).map(|i| [p.planes[0][i], p.planes[1][i], p.planes[2][i]]).collect();
                    assert_eq!(got, rgb(&img), "{ratio:?} {w}x{h} at {x0},{y0}");
                }
            }
        }
    }

    #[test]
    fn ycc_to_rgb8_all_values() {
        let y: Vec<u8> = (0..=255).collect();
        let (mut r, mut g, mut b) = ([0u8; 256], [0u8; 256], [0u8; 256]);
        for cb in 0..=255u8 {
            for cr in 0..=255u8 {
                fast::ycc_to_rgb8(&y, &[cb; 256], &[cr; 256], &mut r, &mut g, &mut b);
                for yv in 0..256 {
                    let (wr, wg, wb) = crate::goimage::color::ycbcr_to_rgb16(yv as u8, cb, cr);
                    assert_eq!((r[yv], g[yv], b[yv]), ((wr >> 8) as u8, (wg >> 8) as u8, (wb >> 8) as u8));
                }
            }
        }
    }

    #[test]
    fn rotated_matches_real_turns() {
        let mut rng = Rng(0x0bad_f00d_1234_5678);
        for (w, h) in SIZES {
            let mut img = Image::new_rgba(Rect::wh(w, h));
            if let Image::Rgba(p) = &mut img {
                for v in p.pix.iter_mut() {
                    *v = rng.byte();
                }
            }
            for (ow, oh) in [(64usize, 64usize), (5, 3)] {
                let src = Rgb8::from_image(&img);
                let Some(got) = fast::rotated(&src, ow, oh) else { continue };
                let mut turn = rgba_from_planes(&src);
                for (k, g) in got.iter().enumerate() {
                    turn = draw::rotate90(&turn);
                    let want = rgb(&resize_bilinear(ow, oh, &turn));
                    assert_eq!(g, &want, "{w}x{h} -> {ow}x{oh}, turn {}", 90 * (k + 1));
                }
            }
        }
    }
}
