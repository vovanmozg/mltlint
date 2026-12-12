//! Port of Go's `golang.org/x/image/vp8l` (v0.39.0): the VP8L lossless
//! decoder. Decodes to the bytes of Go's `*image.NRGBA`.

// The loops and constants follow the Go source line by line.
#![allow(clippy::needless_range_loop, clippy::identity_op, clippy::manual_div_ceil)]

#[path = "vp8l_tables.rs"]
mod tables;

use self::tables::*;
use super::UNEXPECTED_EOF;

const ERR_INVALID_CODE_LENGTHS: &str = "vp8l: invalid code lengths";
const ERR_INVALID_HUFFMAN_TREE: &str = "vp8l: invalid Huffman tree";

type Res<T> = Result<T, &'static str>;

const COLOR_CACHE_MULTIPLIER: u32 = 0x1e35a7bd;

fn distance_map(w: i32, code: u32) -> i32 {
    if code as i32 > DISTANCE_MAP_TABLE.len() as i32 {
        return code as i32 - DISTANCE_MAP_TABLE.len() as i32;
    }
    let dist_code = DISTANCE_MAP_TABLE[(code - 1) as usize] as i32;
    let y_offset = dist_code >> 4;
    let x_offset = 8 - (dist_code & 0xf);
    let d = y_offset * w + x_offset;
    if d >= 1 {
        return d;
    }
    1
}

/// The VP8L bit-stream (Go's `decoder` over an `io.ByteReader`).
struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    bits: u32,
    n_bits: u32,
}

impl<'a> Decoder<'a> {
    #[inline]
    fn read_byte(&mut self) -> Option<u8> {
        let c = self.data.get(self.pos).copied();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    #[inline]
    fn read(&mut self, n: u32) -> Res<u32> {
        while self.n_bits < n {
            let c = self.read_byte().ok_or(UNEXPECTED_EOF)?;
            self.bits |= (c as u32) << self.n_bits;
            self.n_bits += 8;
        }
        let u = self.bits & ((1u32 << n) - 1);
        self.bits >>= n;
        self.n_bits -= n;
        Ok(u)
    }

    fn decode_transform(&mut self, mut w: i32, h: i32) -> Res<(Transform, i32)> {
        let mut t = Transform { old_width: w, ..Default::default() };
        t.transform_type = self.read(2)?;
        match t.transform_type {
            TRANSFORM_TYPE_PREDICTOR | TRANSFORM_TYPE_CROSS_COLOR => {
                t.bits = self.read(3)?;
                t.bits += 2;
                t.pix = self.decode_pix(n_tiles(w, t.bits), n_tiles(h, t.bits), 0, false)?;
            }
            TRANSFORM_TYPE_SUBTRACT_GREEN => {}
            TRANSFORM_TYPE_COLOR_INDEXING => {
                let mut n_colors = self.read(8)?;
                n_colors += 1;
                t.bits = if n_colors <= 2 {
                    3
                } else if n_colors <= 4 {
                    2
                } else if n_colors <= 16 {
                    1
                } else {
                    0
                };
                w = n_tiles(w, t.bits);
                let mut pix = self.decode_pix(n_colors as i32, 1, 4 * 256, false)?;
                let mut p = 4;
                while p < pix.len() {
                    pix[p] = pix[p].wrapping_add(pix[p - 4]);
                    pix[p + 1] = pix[p + 1].wrapping_add(pix[p - 3]);
                    pix[p + 2] = pix[p + 2].wrapping_add(pix[p - 2]);
                    pix[p + 3] = pix[p + 3].wrapping_add(pix[p - 1]);
                    p += 4;
                }
                // Go re-slices up to 256 4-byte pixels; the rest of the
                // capacity is zero.
                pix.resize(4 * 256, 0);
                t.pix = pix;
            }
            _ => unreachable!(),
        }
        Ok((t, w))
    }

    fn decode_code_lengths(&mut self, dst: &mut [u32], code_length_code_lengths: &[u32]) -> Res<()> {
        let mut h = HTree::default();
        h.build(code_length_code_lengths)?;

        let mut max_symbol = dst.len();
        let use_length = self.read(1)?;
        if use_length != 0 {
            let mut n = self.read(3)?;
            n = 2 + 2 * n;
            let ms = self.read(n)?;
            max_symbol = ms as usize + 2;
            if max_symbol > dst.len() {
                return Err(ERR_INVALID_CODE_LENGTHS);
            }
        }

        let mut prev_code_length = 8u32;
        let mut symbol = 0usize;
        while symbol < dst.len() {
            if max_symbol == 0 {
                break;
            }
            max_symbol -= 1;
            let code_length = h.next(self)?;
            if code_length < REPEATS_CODE_LENGTH {
                dst[symbol] = code_length;
                symbol += 1;
                if code_length != 0 {
                    prev_code_length = code_length;
                }
                continue;
            }
            let idx = (code_length - REPEATS_CODE_LENGTH) as usize;
            let mut repeat = self.read(REPEAT_BITS[idx] as u32)?;
            repeat += REPEAT_OFFSETS[idx] as u32;
            if symbol + repeat as usize > dst.len() {
                return Err(ERR_INVALID_CODE_LENGTHS);
            }
            let cl = if code_length == 16 { prev_code_length } else { 0 };
            while repeat > 0 {
                dst[symbol] = cl;
                symbol += 1;
                repeat -= 1;
            }
        }
        Ok(())
    }

    fn decode_huffman_tree(&mut self, h: &mut HTree, alphabet_size: u32) -> Res<()> {
        let use_simple = self.read(1)?;
        if use_simple != 0 {
            let mut n_symbols = self.read(1)?;
            n_symbols += 1;
            let mut first_symbol_length_code = self.read(1)?;
            first_symbol_length_code = 7 * first_symbol_length_code + 1;
            let mut symbols = [0u32; 2];
            symbols[0] = self.read(first_symbol_length_code)?;
            if n_symbols == 2 {
                symbols[1] = self.read(8)?;
            }
            return h.build_simple(n_symbols, symbols, alphabet_size);
        }

        let mut n_codes = self.read(4)?;
        n_codes += 4;
        if n_codes as usize > CODE_LENGTH_CODE_ORDER.len() {
            return Err(ERR_INVALID_HUFFMAN_TREE);
        }
        let mut code_length_code_lengths = [0u32; 19];
        for i in 0..n_codes as usize {
            code_length_code_lengths[CODE_LENGTH_CODE_ORDER[i] as usize] = self.read(3)?;
        }
        let mut code_lengths = vec![0u32; alphabet_size as usize];
        self.decode_code_lengths(&mut code_lengths, &code_length_code_lengths)?;
        h.build(&code_lengths)
    }

    fn decode_huffman_groups(
        &mut self,
        w: i32,
        h: i32,
        top_level: bool,
        cc_bits: u32,
    ) -> Res<(Vec<HGroup>, Vec<u8>, u32)> {
        let mut max_hgroup_index = 0usize;
        let mut h_pix = Vec::new();
        let mut h_bits = 0u32;
        if top_level {
            let use_meta = self.read(1)?;
            if use_meta != 0 {
                h_bits = self.read(3)?;
                h_bits += 2;
                h_pix = self.decode_pix(n_tiles(w, h_bits), n_tiles(h, h_bits), 0, false)?;
                let mut p = 0;
                while p < h_pix.len() {
                    let i = (h_pix[p] as usize) << 8 | h_pix[p + 1] as usize;
                    if max_hgroup_index < i {
                        max_hgroup_index = i;
                    }
                    p += 4;
                }
            }
        }
        let mut h_groups: Vec<HGroup> = Vec::with_capacity(max_hgroup_index + 1);
        for _ in 0..max_hgroup_index + 1 {
            let mut g: HGroup = Default::default();
            for (j, &size) in ALPHABET_SIZES.iter().enumerate() {
                let mut alphabet_size = size;
                if j == 0 && cc_bits > 0 {
                    alphabet_size += 1 << cc_bits;
                }
                self.decode_huffman_tree(&mut g[j], alphabet_size)?;
            }
            h_groups.push(g);
        }
        Ok((h_groups, h_pix, h_bits))
    }

    fn decode_pix(&mut self, w: i32, h: i32, min_cap: i32, top_level: bool) -> Res<Vec<u8>> {
        let mut cc_bits = 0u32;
        let mut cc_shift = 0u32;
        let mut cc_entries: Vec<u32> = Vec::new();
        let use_color_cache = self.read(1)?;
        if use_color_cache != 0 {
            cc_bits = self.read(4)?;
            if !(1..=11).contains(&cc_bits) {
                return Err("vp8l: invalid color cache parameters");
            }
            cc_shift = 32 - cc_bits;
            cc_entries = vec![0u32; 1 << cc_bits];
        }

        let (h_groups, h_pix, h_bits) = self.decode_huffman_groups(w, h, top_level, cc_bits)?;
        let (mut h_mask, mut tiles_per_row) = (0i32, 0i32);
        if h_bits != 0 {
            h_mask = (1 << h_bits) - 1;
            tiles_per_row = n_tiles(w, h_bits);
        }

        let len = 4 * w as usize * h as usize;
        let cap = len.max(min_cap.max(0) as usize);
        let mut pix = Vec::with_capacity(cap);
        pix.resize(len, 0u8);
        let (mut p, mut cached_p) = (0usize, 0usize);
        let (mut x, mut y) = (0i32, 0i32);
        let mut hg = &h_groups[0];
        let mut lookup_hg = h_mask != 0;
        while p < len {
            if lookup_hg {
                let i = 4 * (tiles_per_row * (y >> h_bits) + (x >> h_bits)) as usize;
                hg = &h_groups[(h_pix[i] as usize) << 8 | h_pix[i + 1] as usize];
            }

            let mut green = hg[HUFF_GREEN].next(self)?;
            if green < N_LITERAL_CODES {
                let red = hg[HUFF_RED].next(self)?;
                let blue = hg[HUFF_BLUE].next(self)?;
                let alpha = hg[HUFF_ALPHA].next(self)?;
                pix[p] = red as u8;
                pix[p + 1] = green as u8;
                pix[p + 2] = blue as u8;
                pix[p + 3] = alpha as u8;
                p += 4;

                x += 1;
                if x == w {
                    x = 0;
                    y += 1;
                }
                lookup_hg = h_mask != 0 && (x & h_mask) == 0;
            } else if green < N_LITERAL_CODES + N_LENGTH_CODES {
                let length = self.lz77_param(green - N_LITERAL_CODES)?;
                let dist_sym = hg[HUFF_DISTANCE].next(self)?;
                let dist_code = self.lz77_param(dist_sym)?;
                let dist = distance_map(w, dist_code);
                let pi = p as i64;
                let p_end = pi + 4 * length as i64;
                let q = pi - 4 * dist as i64;
                let q_end = p_end - 4 * dist as i64;
                if pi < 0 || (len as i64) < p_end || q < 0 || (len as i64) < q_end {
                    return Err("vp8l: invalid LZ77 parameters");
                }
                let (p_end, mut q) = (p_end as usize, q as usize);
                while p < p_end {
                    pix[p] = pix[q];
                    p += 1;
                    q += 1;
                }

                x += length as i32;
                while x >= w {
                    x -= w;
                    y += 1;
                }
                lookup_hg = h_mask != 0;
            } else {
                while cached_p < p {
                    let argb = (pix[cached_p] as u32) << 16
                        | (pix[cached_p + 1] as u32) << 8
                        | (pix[cached_p + 2] as u32)
                        | (pix[cached_p + 3] as u32) << 24;
                    cc_entries[(argb.wrapping_mul(COLOR_CACHE_MULTIPLIER) >> cc_shift) as usize] = argb;
                    cached_p += 4;
                }
                green -= N_LITERAL_CODES + N_LENGTH_CODES;
                if green as usize >= cc_entries.len() {
                    return Err("vp8l: invalid color cache index");
                }
                let argb = cc_entries[green as usize];
                pix[p] = (argb >> 16) as u8;
                pix[p + 1] = (argb >> 8) as u8;
                pix[p + 2] = argb as u8;
                pix[p + 3] = (argb >> 24) as u8;
                p += 4;

                x += 1;
                if x == w {
                    x = 0;
                    y += 1;
                }
                lookup_hg = h_mask != 0 && (x & h_mask) == 0;
            }
        }
        Ok(pix)
    }

    fn lz77_param(&mut self, symbol: u32) -> Res<u32> {
        if symbol < 4 {
            return Ok(symbol + 1);
        }
        let extra_bits = (symbol - 2) >> 1;
        let offset = (2 + (symbol & 1)) << extra_bits;
        let n = self.read(extra_bits)?;
        Ok(offset + n + 1)
    }
}

const REPEATS_CODE_LENGTH: u32 = 16;
const CODE_LENGTH_CODE_ORDER: [u8; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const REPEAT_BITS: [u8; 3] = [2, 3, 7];
const REPEAT_OFFSETS: [u8; 3] = [3, 3, 11];

const HUFF_GREEN: usize = 0;
const HUFF_RED: usize = 1;
const HUFF_BLUE: usize = 2;
const HUFF_ALPHA: usize = 3;
const HUFF_DISTANCE: usize = 4;
const N_HUFF: usize = 5;

type HGroup = [HTree; N_HUFF];

const N_LITERAL_CODES: u32 = 256;
const N_LENGTH_CODES: u32 = 24;
const N_DISTANCE_CODES: u32 = 40;

const ALPHABET_SIZES: [u32; N_HUFF] = [
    N_LITERAL_CODES + N_LENGTH_CODES,
    N_LITERAL_CODES,
    N_LITERAL_CODES,
    N_LITERAL_CODES,
    N_DISTANCE_CODES,
];

fn decode_header(data: &[u8]) -> Res<(Decoder<'_>, i32, i32)> {
    let mut d = Decoder { data, pos: 0, bits: 0, n_bits: 0 };
    let magic = d.read(8)?;
    if magic != 0x2f {
        return Err("vp8l: invalid header");
    }
    let mut width = d.read(14)?;
    width += 1;
    let mut height = d.read(14)?;
    height += 1;
    d.read(1)?; // Read and ignore the hasAlpha hint.
    let version = d.read(3)?;
    if version != 0 {
        return Err("vp8l: invalid version");
    }
    Ok((d, width as i32, height as i32))
}

/// Go's `vp8l.DecodeConfig`: width and height.
pub fn decode_config(data: &[u8]) -> Result<(i32, i32), String> {
    let (_, w, h) = decode_header(data)?;
    Ok((w, h))
}

/// Go's `vp8l.Decode`: an `*image.NRGBA` as (Pix, Stride, width, height).
pub fn decode(data: &[u8]) -> Result<(Vec<u8>, usize, i32, i32), String> {
    let (mut d, mut w, h) = decode_header(data)?;
    let mut n_transforms = 0usize;
    let mut transforms: [Transform; N_TRANSFORM_TYPES] = Default::default();
    let mut transforms_seen = [false; N_TRANSFORM_TYPES];
    let original_w = w;
    loop {
        let more = d.read(1)?;
        if more == 0 {
            break;
        }
        let (t, nw) = d.decode_transform(w, h)?;
        w = nw;
        if transforms_seen[t.transform_type as usize] {
            return Err("vp8l: repeated transform".into());
        }
        transforms_seen[t.transform_type as usize] = true;
        transforms[n_transforms] = t;
        n_transforms += 1;
    }
    let mut pix = d.decode_pix(w, h, 0, true)?;
    for i in (0..n_transforms).rev() {
        let t = &transforms[i];
        pix = match t.transform_type {
            TRANSFORM_TYPE_PREDICTOR => inverse_predictor(t, pix, h),
            TRANSFORM_TYPE_CROSS_COLOR => inverse_cross_color(t, pix, h),
            TRANSFORM_TYPE_SUBTRACT_GREEN => inverse_subtract_green(t, pix, h),
            _ => inverse_color_indexing(t, pix, h),
        };
    }
    Ok((pix, 4 * original_w as usize, original_w, h))
}

// ---------------------------------------------------------------------------
// huffman.go

#[derive(Clone, Copy, Default)]
struct HNode {
    symbol: u32,
    children: i32,
}

const LEAF_NODE: i32 = -1;
const LUT_SIZE: u32 = 7;
const LUT_MASK: u32 = (1 << 7) - 1;

#[derive(Clone)]
struct HTree {
    /// Go's `nodes` slice: `nodes[..len]` is the slice, `nodes.len()` its cap.
    nodes: Vec<HNode>,
    len: usize,
    lut: [u32; 1 << LUT_SIZE],
}

impl Default for HTree {
    fn default() -> Self {
        HTree { nodes: Vec::new(), len: 0, lut: [0; 1 << LUT_SIZE] }
    }
}

impl HTree {
    fn insert(&mut self, symbol: u32, code: u32, mut code_length: u32) -> Res<()> {
        if symbol > 0xffff || code_length > 0xfe {
            return Err(ERR_INVALID_HUFFMAN_TREE);
        }
        let base_code;
        if code_length > LUT_SIZE {
            base_code = (REVERSE_BITS[((code >> (code_length - LUT_SIZE)) & 0xff) as usize] as u32) >> (8 - LUT_SIZE);
        } else {
            base_code = (REVERSE_BITS[(code & 0xff) as usize] as u32) >> (8 - code_length);
            for i in 0..1u32 << (LUT_SIZE - code_length) {
                self.lut[(base_code | (i << code_length)) as usize] = symbol << 8 | (code_length + 1);
            }
        }

        let mut n = 0u32;
        let mut jump = LUT_SIZE as i32;
        while code_length > 0 {
            code_length -= 1;
            if n as usize > self.len {
                return Err(ERR_INVALID_HUFFMAN_TREE);
            }
            match self.nodes[n as usize].children {
                LEAF_NODE => return Err(ERR_INVALID_HUFFMAN_TREE),
                0 => {
                    if self.len == self.nodes.len() {
                        return Err(ERR_INVALID_HUFFMAN_TREE);
                    }
                    self.nodes[n as usize].children = self.len as i32;
                    self.len += 2;
                }
                _ => {}
            }
            n = (self.nodes[n as usize].children as u32) + (1 & (code >> code_length));
            jump -= 1;
            if jump == 0 && self.lut[base_code as usize] == 0 {
                self.lut[base_code as usize] = n << 8;
            }
        }

        match self.nodes[n as usize].children {
            LEAF_NODE => {}
            0 => self.nodes[n as usize].children = LEAF_NODE,
            _ => return Err(ERR_INVALID_HUFFMAN_TREE),
        }
        self.nodes[n as usize].symbol = symbol;
        Ok(())
    }

    /// Go's `make([]hNode, 1, capacity)`.
    fn make_nodes(&mut self, capacity: usize) {
        self.nodes = vec![HNode::default(); capacity.max(1)];
        self.len = 1;
    }

    fn build(&mut self, code_lengths: &[u32]) -> Res<()> {
        let (mut n_symbols, mut last_symbol) = (0u32, 0u32);
        for (symbol, &cl) in code_lengths.iter().enumerate() {
            if cl != 0 {
                n_symbols += 1;
                last_symbol = symbol as u32;
            }
        }
        if n_symbols == 0 {
            return Err(ERR_INVALID_HUFFMAN_TREE);
        }
        self.make_nodes((2 * n_symbols - 1) as usize);
        if n_symbols == 1 {
            if code_lengths.len() <= last_symbol as usize {
                return Err(ERR_INVALID_HUFFMAN_TREE);
            }
            return self.insert(last_symbol, 0, 0);
        }
        let codes = code_lengths_to_codes(code_lengths)?;
        for (symbol, &cl) in code_lengths.iter().enumerate() {
            if cl > 0 {
                self.insert(symbol as u32, codes[symbol], cl)?;
            }
        }
        Ok(())
    }

    fn build_simple(&mut self, n_symbols: u32, symbols: [u32; 2], alphabet_size: u32) -> Res<()> {
        self.make_nodes((2 * n_symbols - 1) as usize);
        for i in 0..n_symbols {
            if symbols[i as usize] >= alphabet_size {
                return Err(ERR_INVALID_HUFFMAN_TREE);
            }
            self.insert(symbols[i as usize], i, n_symbols - 1)?;
        }
        Ok(())
    }

    #[inline]
    fn next(&self, d: &mut Decoder) -> Res<u32> {
        let mut n: u32 = 0;
        let mut slow = false;
        if d.n_bits < LUT_SIZE {
            match d.read_byte() {
                Some(c) => {
                    d.bits |= (c as u32) << d.n_bits;
                    d.n_bits += 8;
                }
                None => slow = true,
            }
        }
        if !slow {
            n = self.lut[(d.bits & LUT_MASK) as usize];
            let b = n & 0xff;
            if b != 0 {
                let b = b - 1;
                d.bits >>= b;
                d.n_bits -= b;
                return Ok(n >> 8);
            }
            n >>= 8;
            d.bits >>= LUT_SIZE;
            d.n_bits -= LUT_SIZE;
        }
        while self.nodes[n as usize].children != LEAF_NODE {
            if d.n_bits == 0 {
                let c = d.read_byte().ok_or(UNEXPECTED_EOF)?;
                d.bits = c as u32;
                d.n_bits = 8;
            }
            n = (self.nodes[n as usize].children as u32) + (1 & d.bits);
            d.bits >>= 1;
            d.n_bits -= 1;
        }
        Ok(self.nodes[n as usize].symbol)
    }
}

fn code_lengths_to_codes(code_lengths: &[u32]) -> Res<Vec<u32>> {
    let mut max_code_length = 0u32;
    for &cl in code_lengths {
        if max_code_length < cl {
            max_code_length = cl;
        }
    }
    const MAX_ALLOWED_CODE_LENGTH: usize = 15;
    if code_lengths.is_empty() || max_code_length as usize > MAX_ALLOWED_CODE_LENGTH {
        return Err(ERR_INVALID_HUFFMAN_TREE);
    }
    let mut histogram = [0u32; MAX_ALLOWED_CODE_LENGTH + 1];
    for &cl in code_lengths {
        histogram[cl as usize] += 1;
    }
    let mut curr_code = 0u32;
    let mut next_codes = [0u32; MAX_ALLOWED_CODE_LENGTH + 1];
    for cl in 1..next_codes.len() {
        curr_code = (curr_code.wrapping_add(histogram[cl - 1])) << 1;
        next_codes[cl] = curr_code;
    }
    let mut codes = vec![0u32; code_lengths.len()];
    for (symbol, &cl) in code_lengths.iter().enumerate() {
        if cl > 0 {
            codes[symbol] = next_codes[cl as usize];
            next_codes[cl as usize] = next_codes[cl as usize].wrapping_add(1);
        }
    }
    Ok(codes)
}

// ---------------------------------------------------------------------------
// transform.go

fn n_tiles(size: i32, bits: u32) -> i32 {
    (size + (1 << bits) - 1) >> bits
}

const TRANSFORM_TYPE_PREDICTOR: u32 = 0;
const TRANSFORM_TYPE_CROSS_COLOR: u32 = 1;
const TRANSFORM_TYPE_SUBTRACT_GREEN: u32 = 2;
const TRANSFORM_TYPE_COLOR_INDEXING: u32 = 3;
const N_TRANSFORM_TYPES: usize = 4;

#[derive(Clone, Default)]
struct Transform {
    transform_type: u32,
    old_width: i32,
    bits: u32,
    pix: Vec<u8>,
}

#[inline]
fn avg2(a: u8, b: u8) -> u8 {
    ((a as i32 + b as i32) / 2) as u8
}

#[inline]
fn clamp_add_subtract_full(a: u8, b: u8, c: u8) -> u8 {
    (a as i32 + b as i32 - c as i32).clamp(0, 255) as u8
}

#[inline]
fn clamp_add_subtract_half(a: u8, b: u8) -> u8 {
    let (a, b) = (a as i32, b as i32);
    (a + (a - b) / 2).clamp(0, 255) as u8
}

fn inverse_predictor(t: &Transform, mut pix: Vec<u8>, h: i32) -> Vec<u8> {
    if t.old_width == 0 || h == 0 {
        return pix;
    }
    inverse_predictor_in_place(t, &mut pix, h);
    pix
}

fn inverse_predictor_in_place(t: &Transform, pix: &mut [u8], h: i32) {
    macro_rules! add {
        ($i:expr, $v:expr) => {{
            let i = $i;
            let v = $v;
            pix[i] = pix[i].wrapping_add(v);
        }};
    }
    add!(3, 0xff);
    let mut p = 4usize;
    let mask = (1i32 << t.bits) - 1;
    for _ in 1..t.old_width {
        for k in 0..4 {
            add!(p + k, pix[p + k - 4]);
        }
        p += 4;
    }
    let mut top = 0usize;
    let tiles_per_row = n_tiles(t.old_width, t.bits);
    for y in 1..h {
        for k in 0..4 {
            add!(p + k, pix[top + k]);
        }
        p += 4;
        top += 4;

        let mut q = (4 * (y >> t.bits) * tiles_per_row) as usize;
        let mut predictor_mode = t.pix[q + 1] & 0x0f;
        q += 4;
        for x in 1..t.old_width {
            if x & mask == 0 {
                predictor_mode = t.pix[q + 1] & 0x0f;
                q += 4;
            }
            match predictor_mode {
                0 => add!(p + 3, 0xff),
                1 => {
                    for k in 0..4 {
                        add!(p + k, pix[p + k - 4]);
                    }
                }
                2 => {
                    for k in 0..4 {
                        add!(p + k, pix[top + k]);
                    }
                }
                3 => {
                    for k in 0..4 {
                        add!(p + k, pix[top + 4 + k]);
                    }
                }
                4 => {
                    for k in 0..4 {
                        add!(p + k, pix[top + k - 4]);
                    }
                }
                5 => {
                    for k in 0..4 {
                        add!(p + k, avg2(avg2(pix[p + k - 4], pix[top + 4 + k]), pix[top + k]));
                    }
                }
                6 => {
                    for k in 0..4 {
                        add!(p + k, avg2(pix[p + k - 4], pix[top + k - 4]));
                    }
                }
                7 => {
                    for k in 0..4 {
                        add!(p + k, avg2(pix[p + k - 4], pix[top + k]));
                    }
                }
                8 => {
                    for k in 0..4 {
                        add!(p + k, avg2(pix[top + k - 4], pix[top + k]));
                    }
                }
                9 => {
                    for k in 0..4 {
                        add!(p + k, avg2(pix[top + k], pix[top + 4 + k]));
                    }
                }
                10 => {
                    for k in 0..4 {
                        add!(
                            p + k,
                            avg2(avg2(pix[p + k - 4], pix[top + k - 4]), avg2(pix[top + k], pix[top + 4 + k]))
                        );
                    }
                }
                11 => {
                    let mut l = 0i32;
                    let mut tt = 0i32;
                    for k in 0..4 {
                        let lk = pix[p + k - 4] as i32;
                        let ck = pix[top + k - 4] as i32;
                        let tk = pix[top + k] as i32;
                        l += (ck - tk).abs();
                        tt += (ck - lk).abs();
                    }
                    if l < tt {
                        for k in 0..4 {
                            add!(p + k, pix[p + k - 4]);
                        }
                    } else {
                        for k in 0..4 {
                            add!(p + k, pix[top + k]);
                        }
                    }
                }
                12 => {
                    for k in 0..4 {
                        add!(p + k, clamp_add_subtract_full(pix[p + k - 4], pix[top + k], pix[top + k - 4]));
                    }
                }
                13 => {
                    for k in 0..4 {
                        add!(p + k, clamp_add_subtract_half(avg2(pix[p + k - 4], pix[top + k]), pix[top + k - 4]));
                    }
                }
                _ => {}
            }
            p += 4;
            top += 4;
        }
    }
}

fn inverse_cross_color(t: &Transform, mut pix: Vec<u8>, h: i32) -> Vec<u8> {
    let (mut green_to_red, mut green_to_blue, mut red_to_blue) = (0i32, 0i32, 0i32);
    let mut p = 0usize;
    let mask = (1i32 << t.bits) - 1;
    let tiles_per_row = n_tiles(t.old_width, t.bits);
    for y in 0..h {
        let mut q = (4 * (y >> t.bits) * tiles_per_row) as usize;
        for x in 0..t.old_width {
            if x & mask == 0 {
                red_to_blue = t.pix[q] as i8 as i32;
                green_to_blue = t.pix[q + 1] as i8 as i32;
                green_to_red = t.pix[q + 2] as i8 as i32;
                q += 4;
            }
            let mut red = pix[p];
            let green = pix[p + 1];
            let mut blue = pix[p + 2];
            red = red.wrapping_add(((green_to_red.wrapping_mul(green as i8 as i32)) as u32 >> 5) as u8);
            blue = blue.wrapping_add(((green_to_blue.wrapping_mul(green as i8 as i32)) as u32 >> 5) as u8);
            blue = blue.wrapping_add(((red_to_blue.wrapping_mul(red as i8 as i32)) as u32 >> 5) as u8);
            pix[p] = red;
            pix[p + 2] = blue;
            p += 4;
        }
    }
    pix
}

fn inverse_subtract_green(_t: &Transform, mut pix: Vec<u8>, _h: i32) -> Vec<u8> {
    for px in pix.chunks_exact_mut(4) {
        let green = px[1];
        px[0] = px[0].wrapping_add(green);
        px[2] = px[2].wrapping_add(green);
    }
    pix
}

fn inverse_color_indexing(t: &Transform, mut pix: Vec<u8>, h: i32) -> Vec<u8> {
    if t.bits == 0 {
        for px in pix.chunks_exact_mut(4) {
            let i = 4 * px[1] as usize;
            px.copy_from_slice(&t.pix[i..i + 4]);
        }
        return pix;
    }

    let bits_per_pixel = 8u32 >> t.bits;
    let (v_mask, x_mask): (u32, i32) = match t.bits {
        1 => (0x0f, 0x01),
        2 => (0x03, 0x03),
        3 => (0x01, 0x07),
        _ => (0, 0),
    };

    let mut d = 0usize;
    let mut p = 0usize;
    let mut v = 0u32;
    let mut dst = vec![0u8; 4 * t.old_width as usize * h as usize];
    for _ in 0..h {
        for x in 0..t.old_width {
            if x & x_mask == 0 {
                v = pix[p + 1] as u32;
                p += 4;
            }
            let i = 4 * (v & v_mask) as usize;
            dst[d..d + 4].copy_from_slice(&t.pix[i..i + 4]);
            d += 4;
            v >>= bits_per_pixel;
        }
    }
    dst
}
