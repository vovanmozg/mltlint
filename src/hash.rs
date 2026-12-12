//! Perceptual hashes of image files, as the Go scanner computes them.

use std::path::Path;

use crate::goimage::{self, draw, Image};
use crate::phash::perception_hash;
use crate::resize;

/// Shorter side, in pixels, below which a JPEG is not decoded reduced. The
/// hash looks at a 64x64 thumbnail, so 4x that keeps every detail it uses.
pub const MIN_SIDE: usize = 256;

/// Go's `decodeOnWhite`: decode, then composite non-opaque images on white.
/// A large JPEG is decoded reduced (see [`goimage::decode_reduced`]).
pub fn decode_on_white(path: &Path) -> Result<Image, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let (img, _) = goimage::decode_reduced(&data, MIN_SIDE)?;
    check_palette(&img)?;
    Ok(draw::on_white(img))
}

/// A paletted image whose pixels point past the end of its palette makes
/// Go's `image.Paletted.At` panic, which kills the whole Go program. Here the
/// file is reported as an error (and so ignored) instead.
fn check_palette(img: &Image) -> Result<(), String> {
    if let Image::Paletted(p, pal) = img {
        let w = p.rect.dx().max(0) as usize;
        let h = p.rect.dy().max(0) as usize;
        for y in 0..h {
            let row = &p.pix[y * p.stride..y * p.stride + w];
            if row.iter().any(|&i| i as usize >= pal.len()) {
                return Err("palette index out of range".to_string());
            }
        }
    }
    Ok(())
}

/// Go's `computeFilePHash`: the 0° hash.
pub fn file_phash(path: &Path) -> Result<u64, String> {
    guarded(|| Ok(perception_hash(&decode_on_white(path)?)))
}

thread_local! {
    static QUIET_PANIC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f`, turning a panic into an error.
///
/// The decoders and image code follow Go's line for line, including where Go
/// would index past the end of a slice on a malformed file. Go then panics and
/// the whole program dies; here only that file fails and is counted as
/// ignored. The panic message is not printed.
pub fn guarded<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !QUIET_PANIC.with(|q| q.get()) {
                prev(info);
            }
        }));
    });
    QUIET_PANIC.with(|q| q.set(true));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    QUIET_PANIC.with(|q| q.set(false));
    match r {
        Ok(r) => r,
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            Err(format!("malformed image: {msg}"))
        }
    }
}

/// Go's `computeFilePHashRotations`: hashes of the image turned 0°, 90°,
/// 180° and 270° clockwise.
pub fn file_phash_rotations(path: &Path) -> Result<[u64; 4], String> {
    guarded(|| rotations(path))
}

fn rotations(path: &Path) -> Result<[u64; 4], String> {
    let img = decode_on_white(path)?;
    let mut out = [0u64; 4];
    out[0] = perception_hash(&img);
    // Resize the turned images without building them: the filters read the
    // source through the turn, which gives the same bytes.
    let b = img.bounds();
    if b.dx() > 0 && b.dy() > 0 && (b.dx(), b.dy()) != (64, 64) {
        let src = resize::Rgb8::from_image(&img);
        drop(img);
        if let Some(turns) = resize::fast::rotated(&src, 64, 64) {
            for (o, px) in out[1..].iter_mut().zip(turns) {
                *o = perception_hash(&resize::rgba_from_rgb(&px, 64, 64));
            }
            return Ok(out);
        }
        return Ok(rotations_slow(&resize::rgba_from_planes(&src), out[0]));
    }
    Ok(rotations_slow(&img, out[0]))
}

/// The turns built for real, as Go does.
fn rotations_slow(img: &Image, h0: u64) -> [u64; 4] {
    let mut out = [h0, 0, 0, 0];
    let r = draw::rotate90(img);
    out[1] = perception_hash(&r);
    let r = draw::rotate90(&r);
    out[2] = perception_hash(&r);
    let r = draw::rotate90(&r);
    out[3] = perception_hash(&r);
    out
}
