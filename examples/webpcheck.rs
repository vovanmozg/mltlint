//! Prints what Go's webp decoder gives for each file (type, bounds, strides,
//! SHA-256 of each plane), in the format of the Go checker used to verify the
//! port: `cargo run --release --example webpcheck -- FILE...`.

use mltlint::goimage::{webp, Image, Rect};

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [t1.wrapping_add(t2), v[0], v[1], v[2], v[3].wrapping_add(t1), v[4], v[5], v[6]];
        }
        for i in 0..8 {
            h[i] = h[i].wrapping_add(v[i]);
        }
    }
    let mut out = [0u8; 32];
    for i in 0..8 {
        out[4 * i..4 * i + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

fn h(b: &[u8]) -> String {
    sha256(b)[..8].iter().map(|x| format!("{:02x}", x)).collect()
}

fn rect(r: Rect) -> String {
    format!("({},{})-({},{})", r.min_x, r.min_y, r.max_x, r.max_y)
}

fn report(data: &[u8]) -> String {
    let mut out = match webp::decode_config(data) {
        Ok((w, hh)) => format!("cfg {}x{} | ", w, hh),
        Err(e) => format!("cfg err={} | ", e),
    };
    let m = match webp::decode(data) {
        Ok(m) => m,
        Err(e) => return out + &format!("err={}", e),
    };
    out += &match &m {
        Image::YCbCr(m) => format!(
            "YCbCr {} r={} ys={} cs={} Y={}:{} Cb={}:{} Cr={}:{}",
            rect(m.rect), m.ratio as u8, m.y_stride, m.c_stride,
            m.y.len(), h(&m.y), m.cb.len(), h(&m.cb), m.cr.len(), h(&m.cr)
        ),
        Image::NYCbCrA(m, a, astride) => format!(
            "NYCbCrA {} r={} ys={} cs={} Y={}:{} Cb={}:{} Cr={}:{} as={} A={}:{}",
            rect(m.rect), m.ratio as u8, m.y_stride, m.c_stride,
            m.y.len(), h(&m.y), m.cb.len(), h(&m.cb), m.cr.len(), h(&m.cr), astride, a.len(), h(a)
        ),
        Image::Nrgba(p) => format!("NRGBA {} s={} Pix={}:{}", rect(p.rect), p.stride, p.pix.len(), h(&p.pix)),
        _ => "OTHER".to_string(),
    };
    out
}

fn main() {
    if std::env::var("WEBPCHECK_BENCH").is_ok() {
        for f in std::env::args().skip(1) {
            let data = std::fs::read(&f).unwrap();
            let t = std::time::Instant::now();
            for _ in 0..5 {
                webp::decode(&data).unwrap();
            }
            println!("rust {:<16} {:6.1} ms/decode", f, t.elapsed().as_secs_f64() * 1000.0 / 5.0);
        }
        return;
    }
    std::panic::set_hook(Box::new(|_| {}));
    for f in std::env::args().skip(1) {
        match std::fs::read(&f) {
            Ok(data) => match std::panic::catch_unwind(|| report(&data)) {
                Ok(s) => println!("{}", s),
                Err(e) => {
                    let msg = e
                        .downcast_ref::<String>()
                        .cloned()
                        .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                        .unwrap_or_default();
                    println!("PANIC {}", msg)
                }
            },
            Err(_) => println!("{} READERR", f),
        }
    }
}
