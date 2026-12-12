//! Port of `goimagehash.PerceptionHash` (github.com/corona10/goimagehash
//! v1.1.0): 64x64 bilinear resize, grey, separable DCT-II, median of the
//! top-left 8x8 block.

use crate::goimage::Image;
use crate::resize::resize_bilinear;

// DCT tables as Go computes them at start-up (math.Cos(...)*2). Go's
// math.Cos differs from libm in the last bit for some of these inputs, so
// the values are copied bit for bit from Go 1.26.1 on amd64.
const DCT64_BITS: [u64; 32] = [0x3ffffd886084cd0c, 0x3fffe9cdad01883a, 0x3fffc26470e19fd4, 0x3fff8764fa714ba9, 0x3fff38f3ac64e589, 0x3ffed740e7684963, 0x3ffe6288ec48e112, 0x3ffddb13b6ccc23c, 0x3ffd4134d14dc93a, 0x3ffc954b213411f5, 0x3ffbd7c0ac6f9529, 0x3ffb090a58150200, 0x3ffa29a7a0462782, 0x3ff93a22499263fc, 0x3ff83b0e0bff976e, 0x3ff72d0837efff97, 0x3ff610b7551d2cdf, 0x3ff4e6cabbe3e5ea, 0x3ff3affa292050ba, 0x3ff26d054cdd12e0, 0x3ff11eb3541b4b24, 0x3fef8ba4dbf89abc, 0x3fecc66e9931c45e, 0x3fe9ef7943a8ed89, 0x3fe7088530fa45a1, 0x3fe4135c94176602, 0x3fe111d262b1f678, 0x3fdc0b826a7e4f62, 0x3fd5e214448b3fcb, 0x3fcf564e56a97314, 0x3fc2d52092ce19f8, 0x3fa92155f7a36678];
const DCT32_BITS: [u64; 16] = [0x3ffff621e3796d7e, 0x3fffa7557f08a517, 0x3fff0a7efb9230d8, 0x3ffe212104f686e5, 0x3ffced7af43cc773, 0x3ffb728345196e3e, 0x3ff9b3e047f38741, 0x3ff7b5df226aafaf, 0x3ff57d69348ceca0, 0x3ff30ff7fce17036, 0x3ff073879922ffee, 0x3feb5d1009e15cc2, 0x3fe58f9a75ab1fdd, 0x3fdf19f97b215f1e, 0x3fd2c8106e8e613a, 0x3fb91f65f10dd825];
const DCT16_BITS: [u64; 8] = [0x3fffd88da3d12525, 0x3ffe9f4156c62dda, 0x3ffc38b2f180bdb1, 0x3ff8bc806b151741, 0x3ff44cf325091dd7, 0x3fee2b5d3806f63e, 0x3fe294062ed59f04, 0x3fc917a6bc29b438];
const DCT8_BITS: [u64; 4] = [0x3fff6297cff75cb0, 0x3ffa9b66290ea1a4, 0x3ff1c73b39ae68c9, 0x3fd8f8b83c69a60c];
const DCT4_BITS: [u64; 2] = [0x3ffd906bcf328d46, 0x3fe87de2a6aea964];
const DCT2_BITS: [u64; 1] = [0x3ff6a09e667f3bcd];

fn table<const N: usize>(bits: &[u64; N]) -> [f64; N] {
    let mut out = [0.0; N];
    for i in 0..N {
        out[i] = f64::from_bits(bits[i]);
    }
    out
}

struct Tables {
    d64: [f64; 32],
    d32: [f64; 16],
    d16: [f64; 8],
    d8: [f64; 4],
    d4: [f64; 2],
    d2: [f64; 1],
}

static TABLES: std::sync::LazyLock<Tables> = std::sync::LazyLock::new(|| Tables {
    d64: table(&DCT64_BITS),
    d32: table(&DCT32_BITS),
    d16: table(&DCT16_BITS),
    d8: table(&DCT8_BITS),
    d4: table(&DCT4_BITS),
    d2: table(&DCT2_BITS),
});

/// goimagehash `pixel2Gray`; note the `/256` for blue, as in Go.
fn pixel_to_gray(r: u32, g: u32, b: u32) -> f64 {
    0.299 * (r / 257) as f64 + 0.587 * (g / 257) as f64 + 0.114 * (b / 256) as f64
}

fn dct1d64(input: &mut [f64], t: &Tables) {
    let mut temp = [0.0f64; 64];
    for i in 0..32 {
        let (x, y) = (input[i], input[63 - i]);
        temp[i] = x + y;
        temp[i + 32] = (x - y) / t.d64[i];
    }
    fwd32(&mut temp[..32], t);
    fwd32(&mut temp[32..], t);
    for i in 0..31 {
        input[i * 2] = temp[i];
        input[i * 2 + 1] = temp[i + 32] + temp[i + 33];
    }
    input[62] = temp[31];
    input[63] = temp[63];
}

fn fwd32(input: &mut [f64], t: &Tables) {
    let mut temp = [0.0f64; 32];
    for i in 0..16 {
        let (x, y) = (input[i], input[31 - i]);
        temp[i] = x + y;
        temp[i + 16] = (x - y) / t.d32[i];
    }
    fwd16(&mut temp[..16], t);
    fwd16(&mut temp[16..], t);
    for i in 0..15 {
        input[i * 2] = temp[i];
        input[i * 2 + 1] = temp[i + 16] + temp[i + 17];
    }
    input[30] = temp[15];
    input[31] = temp[31];
}

fn fwd16(input: &mut [f64], t: &Tables) {
    let mut temp = [0.0f64; 16];
    for i in 0..8 {
        let (x, y) = (input[i], input[15 - i]);
        temp[i] = x + y;
        temp[i + 8] = (x - y) / t.d16[i];
    }
    fwd8(&mut temp[..8], t);
    fwd8(&mut temp[8..], t);
    for i in 0..7 {
        input[i * 2] = temp[i];
        input[i * 2 + 1] = temp[i + 8] + temp[i + 9];
    }
    input[14] = temp[7];
    input[15] = temp[15];
}

fn fwd8(input: &mut [f64], t: &Tables) {
    let mut temp = [0.0f64; 8];
    let (x0, y0) = (input[0], input[7]);
    let (x1, y1) = (input[1], input[6]);
    let (x2, y2) = (input[2], input[5]);
    let (x3, y3) = (input[3], input[4]);
    temp[0] = x0 + y0;
    temp[1] = x1 + y1;
    temp[2] = x2 + y2;
    temp[3] = x3 + y3;
    temp[4] = (x0 - y0) / t.d8[0];
    temp[5] = (x1 - y1) / t.d8[1];
    temp[6] = (x2 - y2) / t.d8[2];
    temp[7] = (x3 - y3) / t.d8[3];
    fwd4(&mut temp[..4], t);
    fwd4(&mut temp[4..], t);
    input[0] = temp[0];
    input[1] = temp[4] + temp[5];
    input[2] = temp[1];
    input[3] = temp[5] + temp[6];
    input[4] = temp[2];
    input[5] = temp[6] + temp[7];
    input[6] = temp[3];
    input[7] = temp[7];
}

fn fwd4(input: &mut [f64], t: &Tables) {
    let (x0, y0) = (input[0], input[3]);
    let (x1, y1) = (input[1], input[2]);
    let mut t0 = x0 + y0;
    let mut t1 = x1 + y1;
    let mut t2 = (x0 - y0) / t.d4[0];
    let mut t3 = (x1 - y1) / t.d4[1];
    let (x, y) = (t0, t1);
    t0 += t1;
    t1 = (x - y) / t.d2[0];
    let (x, y) = (t2, t3);
    t2 += t3;
    t3 = (x - y) / t.d2[0];
    input[0] = t0;
    input[1] = t2 + t3;
    input[2] = t1;
    input[3] = t3;
}

fn dct2d64(px: &mut [f64; 4096], t: &Tables) {
    for i in 0..64 {
        dct1d64(&mut px[i * 64..i * 64 + 64], t);
    }
    for i in 0..64 {
        let mut row = [0.0f64; 64];
        for j in 0..64 {
            row[j] = px[i + j * 64];
        }
        dct1d64(&mut row, t);
        for j in 0..64 {
            px[i + j * 64] = row[j];
        }
    }
}

/// goimagehash `quickSelectMedian`, including its quirks.
fn quick_select_median(seq: &mut [f64], mut low: usize, mut hi: usize, k: usize) -> f64 {
    if low == hi {
        return seq[k];
    }
    while low < hi {
        let pivot = low / 2 + hi / 2;
        let pivot_value = seq[pivot];
        let mut store = low;
        seq.swap(pivot, hi);
        for i in low..hi {
            if seq[i] < pivot_value {
                seq.swap(store, i);
                store += 1;
            }
        }
        seq.swap(hi, store);
        if k <= store {
            hi = store;
        } else {
            low = store + 1;
        }
    }
    if seq.len().is_multiple_of(2) {
        return seq[k - 1] / 2.0 + seq[k] / 2.0;
    }
    seq[k]
}

/// The perceptual hash of an image, as goimagehash computes it.
pub fn perception_hash(img: &Image) -> u64 {
    let t = &*TABLES;
    let resized = resize_bilinear(64, 64, img);
    let b = resized.bounds();
    let mut px = [0.0f64; 4096];
    // Rgb2GrayFast: only square images are converted (always 64x64 here,
    // except for an empty input, which leaves the buffer untouched).
    if b.dx() == b.dy() && b.dx() == 64 {
        for i in 0..64 {
            for j in 0..64 {
                let (r, g, bl, _) = resized.at(j, i).rgba();
                px[(j + i * 64) as usize] = pixel_to_gray(r, g, bl);
            }
        }
    }
    dct2d64(&mut px, t);
    let mut flat = [0.0f64; 64];
    for i in 0..8 {
        for j in 0..8 {
            flat[8 * i + j] = px[i * 64 + j];
        }
    }
    let mut tmp = flat;
    let median = quick_select_median(&mut tmp, 0, 63, 32);
    let mut hash = 0u64;
    for (idx, &p) in flat.iter().enumerate() {
        if p > median {
            hash |= 1 << (64 - idx - 1);
        }
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_matches_goimagehash_examples() {
        // From goimagehash's etcs tests (MedianOfPixels uses the same select).
        let mut v = [98.3, 33.4, 105.44, 1500.4, 22.5, 66.6];
        let n = v.len();
        assert_eq!(quick_select_median(&mut v, 0, n - 1, n / 2), 82.44999999999999);
        let mut v = [5.0, 3.0, 1.0, 7.0, 9.0];
        assert_eq!(quick_select_median(&mut v, 0, 4, 2), 5.0);
    }
}
