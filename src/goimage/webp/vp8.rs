//! Port of Go's `golang.org/x/image/vp8` (v0.39.0): the VP8 lossy decoder
//! (RFC 6386). The port keeps Go's structure and integer arithmetic so the
//! decoded planes match Go byte for byte, including the macroblock padding
//! beyond the visible rectangle.

// The loops and constants follow the Go source line by line.
#![allow(clippy::needless_range_loop, clippy::identity_op, clippy::manual_div_ceil)]

#[path = "vp8_tables.rs"]
mod tables;

use self::tables::*;
use super::{EOF, UNEXPECTED_EOF};

// ---------------------------------------------------------------------------
// decode.go

/// A frame header, as specified in section 9.1.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameHeader {
    pub key_frame: bool,
    pub version_number: u8,
    pub show_frame: bool,
    pub first_partition_len: u32,
    pub width: i32,
    pub height: i32,
    pub x_scale: u8,
    pub y_scale: u8,
}

const N_SEGMENT: usize = 4;
const N_SEGMENT_PROB: usize = 3;

#[derive(Clone, Copy, Default)]
struct SegmentHeader {
    use_segment: bool,
    update_map: bool,
    relative_delta: bool,
    quantizer: [i8; N_SEGMENT],
    filter_strength: [i8; N_SEGMENT],
    prob: [u8; N_SEGMENT_PROB],
}

const N_REF_LF_DELTA: usize = 4;
const N_MODE_LF_DELTA: usize = 4;

#[derive(Clone, Copy, Default)]
struct FilterHeader {
    simple: bool,
    level: i8,
    sharpness: u8,
    use_lf_delta: bool,
    ref_lf_delta: [i8; N_REF_LF_DELTA],
    mode_lf_delta: [i8; N_MODE_LF_DELTA],
    per_segment_level: [i8; N_SEGMENT],
}

/// Per-macroblock decode state.
#[derive(Clone, Copy, Default)]
struct Mb {
    pred: [u8; 4],
    nz_mask: u8,
    nz_y16: u8,
}

/// Go's `limitReader`: reads at most `n` bytes from the chunk data. `data`
/// holds the chunk bytes that the underlying stream actually has.
struct LimitReader<'a> {
    data: &'a [u8],
    pos: usize,
    n: usize,
}

impl<'a> LimitReader<'a> {
    /// Go's `ReadFull`: `io.ErrUnexpectedEOF` when asking for more than the
    /// limit, otherwise `io.ReadFull`'s EOF / ErrUnexpectedEOF.
    fn read_full(&mut self, len: usize) -> Result<&'a [u8], &'static str> {
        if len > self.n {
            return Err(UNEXPECTED_EOF);
        }
        let avail = self.data.len() - self.pos;
        if avail >= len {
            let s = &self.data[self.pos..self.pos + len];
            self.pos += len;
            self.n -= len;
            Ok(s)
        } else {
            self.pos += avail;
            self.n -= avail;
            Err(if avail == 0 { EOF } else { UNEXPECTED_EOF })
        }
    }
}

pub(super) type TokenProbs = [[[[u8; N_PROB]; N_CONTEXT]; N_BAND]; N_PLANE];

/// Go's `vp8.Decoder`.
pub struct Decoder<'a> {
    r: LimitReader<'a>,
    // The image (Go's d.img, a SubImage of a 16*mbw x 16*mbh YCbCr 4:2:0).
    img_y: Vec<u8>,
    img_cb: Vec<u8>,
    img_cr: Vec<u8>,
    y_stride: usize,
    c_stride: usize,
    img_rect: crate::goimage::Rect,
    has_img: bool,
    mbw: usize,
    mbh: usize,
    frame_header: FrameHeader,
    segment_header: SegmentHeader,
    filter_header: FilterHeader,
    fp: Partition<'a>,
    op: [Partition<'a>; 8],
    n_op: usize,
    quant: [Quant; N_SEGMENT],
    token_prob: TokenProbs,
    use_skip_prob: bool,
    skip_prob: u8,
    filter_params: [[FilterParam; 2]; N_SEGMENT],
    per_mb_filter_params: Vec<FilterParam>,
    segment: usize,
    left_mb: Mb,
    up_mb: Vec<Mb>,
    nz_dc_mask: u32,
    nz_ac_mask: u32,
    use_pred_y16: bool,
    pred_y16: u8,
    pred_c8: u8,
    pred_y4: [[u8; 4]; 4],
    coeff: [i16; 1 * 16 * 16 + 2 * 8 * 8 + 1 * 4 * 4],
    ybr: [[u8; 32]; 1 + 16 + 1 + 8],
}

impl<'a> Decoder<'a> {
    /// Go's `NewDecoder` followed by `Init(r, n)`: `chunk` holds the chunk
    /// bytes the stream has (at most `n`), `n` is the declared chunk length.
    pub fn new(chunk: &'a [u8], n: usize) -> Decoder<'a> {
        Decoder {
            r: LimitReader { data: chunk, pos: 0, n },
            img_y: Vec::new(),
            img_cb: Vec::new(),
            img_cr: Vec::new(),
            y_stride: 0,
            c_stride: 0,
            img_rect: crate::goimage::Rect::default(),
            has_img: false,
            mbw: 0,
            mbh: 0,
            frame_header: FrameHeader::default(),
            segment_header: SegmentHeader::default(),
            filter_header: FilterHeader::default(),
            fp: Partition::default(),
            op: [Partition::default(); 8],
            n_op: 0,
            quant: [Quant::default(); N_SEGMENT],
            token_prob: [[[[0; N_PROB]; N_CONTEXT]; N_BAND]; N_PLANE],
            use_skip_prob: false,
            skip_prob: 0,
            filter_params: [[FilterParam::default(); 2]; N_SEGMENT],
            per_mb_filter_params: Vec::new(),
            segment: 0,
            left_mb: Mb::default(),
            up_mb: Vec::new(),
            nz_dc_mask: 0,
            nz_ac_mask: 0,
            use_pred_y16: false,
            pred_y16: 0,
            pred_c8: 0,
            pred_y4: [[0; 4]; 4],
            coeff: [0; 400],
            ybr: [[0; 32]; 26],
        }
    }

    /// Go's `DecodeFrameHeader`.
    pub fn decode_frame_header(&mut self) -> Result<FrameHeader, String> {
        let b = self.r.read_full(3)?;
        self.frame_header.key_frame = (b[0] & 1) == 0;
        self.frame_header.version_number = (b[0] >> 1) & 7;
        self.frame_header.show_frame = (b[0] >> 4) & 1 == 1;
        self.frame_header.first_partition_len =
            (b[0] as u32) >> 5 | (b[1] as u32) << 3 | (b[2] as u32) << 11;
        if !self.frame_header.key_frame {
            return Ok(self.frame_header);
        }
        let b = self.r.read_full(7)?;
        if b[0] != 0x9d || b[1] != 0x01 || b[2] != 0x2a {
            return Err("vp8: invalid format".into());
        }
        self.frame_header.width = ((b[4] & 0x3f) as i32) << 8 | b[3] as i32;
        self.frame_header.height = ((b[6] & 0x3f) as i32) << 8 | b[5] as i32;
        self.frame_header.x_scale = b[4] >> 6;
        self.frame_header.y_scale = b[6] >> 6;
        self.mbw = ((self.frame_header.width + 0x0f) >> 4) as usize;
        self.mbh = ((self.frame_header.height + 0x0f) >> 4) as usize;
        self.segment_header = SegmentHeader { prob: [0xff, 0xff, 0xff], ..Default::default() };
        self.token_prob = DEFAULT_TOKEN_PROB;
        self.segment = 0;
        Ok(self.frame_header)
    }

    /// Go's `ensureImg`: a 16*mbw x 16*mbh 4:2:0 image, sub-imaged to the
    /// frame's width and height.
    fn ensure_img(&mut self) {
        if self.has_img {
            let r = self.img_rect;
            if r.min_x == 0
                && r.min_y == 0
                && r.max_x as i64 >= 16 * self.mbw as i64
                && r.max_y as i64 >= 16 * self.mbh as i64
            {
                return;
            }
        }
        self.has_img = true;
        let (w, h) = (16 * self.mbw, 16 * self.mbh);
        let sub = crate::goimage::Rect::new(0, 0, self.frame_header.width, self.frame_header.height);
        // image.Rect(0,0,w,h).Intersect(sub): sub is inside it.
        if sub.empty() {
            // Go's SubImage returns &YCbCr{SubsampleRatio: ...} for an
            // empty intersection.
            self.img_y = Vec::new();
            self.img_cb = Vec::new();
            self.img_cr = Vec::new();
            self.y_stride = 0;
            self.c_stride = 0;
            self.img_rect = crate::goimage::Rect::default();
        } else {
            let (cw, ch) = ((w + 1) / 2, (h + 1) / 2);
            self.img_y = vec![0; w * h];
            self.img_cb = vec![0; cw * ch];
            self.img_cr = vec![0; cw * ch];
            self.y_stride = w;
            self.c_stride = cw;
            self.img_rect = sub;
        }
        self.per_mb_filter_params = vec![FilterParam::default(); self.mbw * self.mbh];
        self.up_mb = vec![Mb::default(); self.mbw];
    }

    fn parse_segment_header(&mut self) {
        self.segment_header.use_segment = self.fp.read_bit(UNIFORM_PROB);
        if !self.segment_header.use_segment {
            self.segment_header.update_map = false;
            return;
        }
        self.segment_header.update_map = self.fp.read_bit(UNIFORM_PROB);
        if self.fp.read_bit(UNIFORM_PROB) {
            self.segment_header.relative_delta = !self.fp.read_bit(UNIFORM_PROB);
            for i in 0..N_SEGMENT {
                self.segment_header.quantizer[i] = self.fp.read_optional_int(UNIFORM_PROB, 7) as i8;
            }
            for i in 0..N_SEGMENT {
                self.segment_header.filter_strength[i] = self.fp.read_optional_int(UNIFORM_PROB, 6) as i8;
            }
        }
        if !self.segment_header.update_map {
            return;
        }
        for i in 0..N_SEGMENT_PROB {
            if self.fp.read_bit(UNIFORM_PROB) {
                self.segment_header.prob[i] = self.fp.read_uint(UNIFORM_PROB, 8) as u8;
            } else {
                self.segment_header.prob[i] = 0xff;
            }
        }
    }

    fn parse_filter_header(&mut self) {
        self.filter_header.simple = self.fp.read_bit(UNIFORM_PROB);
        self.filter_header.level = self.fp.read_uint(UNIFORM_PROB, 6) as i8;
        self.filter_header.sharpness = self.fp.read_uint(UNIFORM_PROB, 3) as u8;
        self.filter_header.use_lf_delta = self.fp.read_bit(UNIFORM_PROB);
        if self.filter_header.use_lf_delta && self.fp.read_bit(UNIFORM_PROB) {
            for i in 0..N_REF_LF_DELTA {
                self.filter_header.ref_lf_delta[i] = self.fp.read_optional_int(UNIFORM_PROB, 6) as i8;
            }
            for i in 0..N_MODE_LF_DELTA {
                self.filter_header.mode_lf_delta[i] = self.fp.read_optional_int(UNIFORM_PROB, 6) as i8;
            }
        }
        if self.filter_header.level == 0 {
            return;
        }
        if self.segment_header.use_segment {
            for i in 0..N_SEGMENT {
                let mut strength = self.segment_header.filter_strength[i];
                if self.segment_header.relative_delta {
                    strength = strength.wrapping_add(self.filter_header.level);
                }
                self.filter_header.per_segment_level[i] = strength;
            }
        } else {
            self.filter_header.per_segment_level[0] = self.filter_header.level;
        }
        self.compute_filter_params();
    }

    fn parse_other_partitions(&mut self) -> Result<(), String> {
        const MAX_NOP: usize = 1 << 3;
        let mut part_lens = [0isize; MAX_NOP];
        self.n_op = 1 << self.fp.read_uint(UNIFORM_PROB, 2);

        let n = 3 * (self.n_op - 1);
        part_lens[self.n_op - 1] = self.r.n as isize - n as isize;
        if part_lens[self.n_op - 1] < 0 {
            return Err(UNEXPECTED_EOF.into());
        }
        if n > 0 {
            let buf = self.r.read_full(n)?;
            for i in 0..self.n_op - 1 {
                let pl = buf[3 * i] as isize | (buf[3 * i + 1] as isize) << 8 | (buf[3 * i + 2] as isize) << 16;
                if pl > part_lens[self.n_op - 1] {
                    return Err(UNEXPECTED_EOF.into());
                }
                part_lens[i] = pl;
                part_lens[self.n_op - 1] -= pl;
            }
        }
        if 1 << 24 <= part_lens[self.n_op - 1] {
            return Err("vp8: too much data to decode".into());
        }
        let rest = self.r.n;
        let mut buf = self.r.read_full(rest)?;
        for (i, &pl) in part_lens.iter().enumerate() {
            if i == self.n_op {
                break;
            }
            let pl = pl as usize;
            self.op[i].init(&buf[..pl]);
            buf = &buf[pl..];
        }
        Ok(())
    }

    fn parse_other_headers(&mut self) -> Result<(), String> {
        let first_partition = self.r.read_full(self.frame_header.first_partition_len as usize)?;
        self.fp.init(first_partition);
        if self.frame_header.key_frame {
            self.fp.read_bit(UNIFORM_PROB);
            self.fp.read_bit(UNIFORM_PROB);
        }
        self.parse_segment_header();
        self.parse_filter_header();
        self.parse_other_partitions()?;
        self.parse_quant();
        if !self.frame_header.key_frame {
            return Err("vp8: Golden / AltRef frames are not implemented".into());
        }
        self.fp.read_bit(UNIFORM_PROB);
        self.parse_token_prob();
        self.use_skip_prob = self.fp.read_bit(UNIFORM_PROB);
        if self.use_skip_prob {
            self.skip_prob = self.fp.read_uint(UNIFORM_PROB, 8) as u8;
        }
        if self.fp.unexpected_eof {
            return Err(UNEXPECTED_EOF.into());
        }
        Ok(())
    }

    /// Go's `DecodeFrame`. Returns the image as Go's `*image.YCbCr` would
    /// hold it: (Y, Cb, Cr, YStride, CStride, Rect).
    pub fn decode_frame(&mut self) -> Result<crate::goimage::YCbCr, String> {
        self.ensure_img();
        self.parse_other_headers()?;
        for mbx in 0..self.mbw {
            self.up_mb[mbx] = Mb::default();
        }
        for mby in 0..self.mbh {
            self.left_mb = Mb::default();
            for mbx in 0..self.mbw {
                let skip = self.reconstruct(mbx, mby);
                let mut fs = self.filter_params[self.segment][(!self.use_pred_y16) as usize];
                fs.inner = fs.inner || !skip;
                self.per_mb_filter_params[self.mbw * mby + mbx] = fs;
            }
        }
        if self.fp.unexpected_eof {
            return Err(UNEXPECTED_EOF.into());
        }
        for i in 0..self.n_op {
            if self.op[i].unexpected_eof {
                return Err(UNEXPECTED_EOF.into());
            }
        }
        if self.filter_header.level != 0 {
            if self.filter_header.simple {
                self.simple_filter();
            } else {
                self.normal_filter();
            }
        }
        Ok(crate::goimage::YCbCr {
            y: std::mem::take(&mut self.img_y),
            cb: std::mem::take(&mut self.img_cb),
            cr: std::mem::take(&mut self.img_cr),
            y_stride: self.y_stride,
            c_stride: self.c_stride,
            ratio: crate::goimage::Subsample::R420,
            rect: self.img_rect,
        })
    }

    // -----------------------------------------------------------------------
    // quant.go

    fn parse_quant(&mut self) {
        let base_q0 = self.fp.read_uint(UNIFORM_PROB, 7);
        let dqy1_dc = self.fp.read_optional_int(UNIFORM_PROB, 4);
        const DQY1_AC: i32 = 0;
        let dqy2_dc = self.fp.read_optional_int(UNIFORM_PROB, 4);
        let dqy2_ac = self.fp.read_optional_int(UNIFORM_PROB, 4);
        let dquv_dc = self.fp.read_optional_int(UNIFORM_PROB, 4);
        let dquv_ac = self.fp.read_optional_int(UNIFORM_PROB, 4);
        for i in 0..N_SEGMENT {
            let mut q = base_q0 as i32;
            if self.segment_header.use_segment {
                if self.segment_header.relative_delta {
                    q += self.segment_header.quantizer[i] as i32;
                } else {
                    q = self.segment_header.quantizer[i] as i32;
                }
            }
            let qu = &mut self.quant[i];
            qu.y1[0] = DEQUANT_TABLE_DC[clip(q + dqy1_dc, 0, 127) as usize];
            qu.y1[1] = DEQUANT_TABLE_AC[clip(q + DQY1_AC, 0, 127) as usize];
            qu.y2[0] = DEQUANT_TABLE_DC[clip(q + dqy2_dc, 0, 127) as usize].wrapping_mul(2);
            qu.y2[1] = DEQUANT_TABLE_AC[clip(q + dqy2_ac, 0, 127) as usize].wrapping_mul(155) / 100;
            if qu.y2[1] < 8 {
                qu.y2[1] = 8;
            }
            qu.uv[0] = DEQUANT_TABLE_DC[clip(q + dquv_dc, 0, 117) as usize];
            qu.uv[1] = DEQUANT_TABLE_AC[clip(q + dquv_ac, 0, 127) as usize];
        }
    }

    // -----------------------------------------------------------------------
    // token.go

    fn parse_token_prob(&mut self) {
        for i in 0..N_PLANE {
            for j in 0..N_BAND {
                for k in 0..N_CONTEXT {
                    for l in 0..N_PROB {
                        if self.fp.read_bit(TOKEN_PROB_UPDATE_PROB[i][j][k][l]) {
                            self.token_prob[i][j][k][l] = self.fp.read_uint(UNIFORM_PROB, 8) as u8;
                        }
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // pred.go

    fn parse_pred_mode_y16(&mut self, mbx: usize) {
        let p;
        if !self.fp.read_bit(156) {
            if !self.fp.read_bit(163) {
                p = PRED_DC;
            } else {
                p = PRED_VE;
            }
        } else if !self.fp.read_bit(128) {
            p = PRED_HE;
        } else {
            p = PRED_TM;
        }
        for i in 0..4 {
            self.up_mb[mbx].pred[i] = p;
            self.left_mb.pred[i] = p;
        }
        self.pred_y16 = p;
    }

    fn parse_pred_mode_c8(&mut self) {
        if !self.fp.read_bit(142) {
            self.pred_c8 = PRED_DC;
        } else if !self.fp.read_bit(114) {
            self.pred_c8 = PRED_VE;
        } else if !self.fp.read_bit(183) {
            self.pred_c8 = PRED_HE;
        } else {
            self.pred_c8 = PRED_TM;
        }
    }

    fn parse_pred_mode_y4(&mut self, mbx: usize) {
        for j in 0..4 {
            let mut p = self.left_mb.pred[j];
            for i in 0..4 {
                let prob = &PRED_PROB[self.up_mb[mbx].pred[i] as usize][p as usize];
                let fp = &mut self.fp;
                if !fp.read_bit(prob[0]) {
                    p = PRED_DC;
                } else if !fp.read_bit(prob[1]) {
                    p = PRED_TM;
                } else if !fp.read_bit(prob[2]) {
                    p = PRED_VE;
                } else if !fp.read_bit(prob[3]) {
                    if !fp.read_bit(prob[4]) {
                        p = PRED_HE;
                    } else if !fp.read_bit(prob[5]) {
                        p = PRED_RD;
                    } else {
                        p = PRED_VR;
                    }
                } else if !fp.read_bit(prob[6]) {
                    p = PRED_LD;
                } else if !fp.read_bit(prob[7]) {
                    p = PRED_VL;
                } else if !fp.read_bit(prob[8]) {
                    p = PRED_HD;
                } else {
                    p = PRED_HU;
                }
                self.pred_y4[j][i] = p;
                self.up_mb[mbx].pred[i] = p;
            }
            self.left_mb.pred[j] = p;
        }
    }

    // -----------------------------------------------------------------------
    // reconstruct.go

    fn prepare_ybr(&mut self, mbx: usize, mby: usize) {
        let ybr = &mut self.ybr;
        if mbx == 0 {
            for y in 0..17 {
                ybr[y][7] = 0x81;
            }
            for y in 17..26 {
                ybr[y][7] = 0x81;
                ybr[y][23] = 0x81;
            }
        } else {
            for y in 0..17 {
                ybr[y][7] = ybr[y][7 + 16];
            }
            for y in 17..26 {
                ybr[y][7] = ybr[y][15];
                ybr[y][23] = ybr[y][31];
            }
        }
        if mby == 0 {
            for x in 7..28 {
                ybr[0][x] = 0x7f;
            }
            for x in 7..16 {
                ybr[17][x] = 0x7f;
            }
            for x in 23..32 {
                ybr[17][x] = 0x7f;
            }
        } else {
            let ys = self.y_stride;
            let cs = self.c_stride;
            for i in 0..16 {
                ybr[0][8 + i] = self.img_y[(16 * mby - 1) * ys + 16 * mbx + i];
            }
            for i in 0..8 {
                ybr[17][8 + i] = self.img_cb[(8 * mby - 1) * cs + 8 * mbx + i];
            }
            for i in 0..8 {
                ybr[17][24 + i] = self.img_cr[(8 * mby - 1) * cs + 8 * mbx + i];
            }
            if mbx == self.mbw - 1 {
                for i in 16..20 {
                    ybr[0][8 + i] = self.img_y[(16 * mby - 1) * ys + 16 * mbx + 15];
                }
            } else {
                for i in 16..20 {
                    ybr[0][8 + i] = self.img_y[(16 * mby - 1) * ys + 16 * mbx + i];
                }
            }
        }
        let mut y = 4;
        while y < 16 {
            ybr[y][24] = ybr[0][24];
            ybr[y][25] = ybr[0][25];
            ybr[y][26] = ybr[0][26];
            ybr[y][27] = ybr[0][27];
            y += 4;
        }
    }

    fn parse_residuals(&mut self, mbx: usize, _mby: usize) -> bool {
        let pidx = _mby & (self.n_op - 1);
        let mut part = self.op[pidx];
        let mut plane = PLANE_Y1_SANS_Y2;
        let quant = self.quant[self.segment];

        if self.use_pred_y16 {
            let nz = parse_residuals4(
                &mut part,
                &self.token_prob[PLANE_Y2],
                &mut self.coeff,
                self.left_mb.nz_y16 + self.up_mb[mbx].nz_y16,
                quant.y2,
                false,
                WHT_COEFF_BASE,
            );
            self.left_mb.nz_y16 = nz;
            self.up_mb[mbx].nz_y16 = nz;
            self.inverse_wht16();
            plane = PLANE_Y1_WITH_Y2;
        }

        let mut nz_dc = [0u8; 4];
        let mut nz_ac = [0u8; 4];
        let mut nz_dc_mask: u32 = 0;
        let mut nz_ac_mask: u32 = 0;
        let mut coeff_base = 0usize;

        let mut lnz = UNPACK[(self.left_mb.nz_mask & 0x0f) as usize];
        let mut unz = UNPACK[(self.up_mb[mbx].nz_mask & 0x0f) as usize];
        for y in 0..4 {
            let mut nz = lnz[y];
            for x in 0..4 {
                nz = parse_residuals4(
                    &mut part,
                    &self.token_prob[plane],
                    &mut self.coeff,
                    nz + unz[x],
                    quant.y1,
                    self.use_pred_y16,
                    coeff_base,
                );
                unz[x] = nz;
                nz_ac[x] = nz;
                nz_dc[x] = (self.coeff[coeff_base] != 0) as u8;
                coeff_base += 16;
            }
            lnz[y] = nz;
            nz_dc_mask |= pack(nz_dc, y * 4);
            nz_ac_mask |= pack(nz_ac, y * 4);
        }
        let mut lnz_mask = pack(lnz, 0);
        let mut unz_mask = pack(unz, 0);

        lnz = UNPACK[(self.left_mb.nz_mask >> 4) as usize];
        unz = UNPACK[(self.up_mb[mbx].nz_mask >> 4) as usize];
        let mut c = 0;
        while c < 4 {
            for y in 0..2 {
                let mut nz = lnz[y + c];
                for x in 0..2 {
                    nz = parse_residuals4(
                        &mut part,
                        &self.token_prob[PLANE_UV],
                        &mut self.coeff,
                        nz + unz[x + c],
                        quant.uv,
                        false,
                        coeff_base,
                    );
                    unz[x + c] = nz;
                    nz_ac[y * 2 + x] = nz;
                    nz_dc[y * 2 + x] = (self.coeff[coeff_base] != 0) as u8;
                    coeff_base += 16;
                }
                lnz[y + c] = nz;
            }
            nz_dc_mask |= pack(nz_dc, 16 + c * 2);
            nz_ac_mask |= pack(nz_ac, 16 + c * 2);
            c += 2;
        }
        lnz_mask |= pack(lnz, 4);
        unz_mask |= pack(unz, 4);

        self.op[pidx] = part;
        self.left_mb.nz_mask = lnz_mask as u8;
        self.up_mb[mbx].nz_mask = unz_mask as u8;
        self.nz_dc_mask = nz_dc_mask;
        self.nz_ac_mask = nz_ac_mask;

        nz_dc_mask == 0 && nz_ac_mask == 0
    }

    fn reconstruct_macroblock(&mut self, mbx: usize, mby: usize) {
        if self.use_pred_y16 {
            let p = check_top_left_pred(mbx, mby, self.pred_y16);
            self.pred_func16(p, 1, 8);
            for j in 0..4 {
                for i in 0..4 {
                    let n = 4 * j + i;
                    let y = 4 * j + 1;
                    let x = 4 * i + 8;
                    let mask = 1u32 << n;
                    if self.nz_ac_mask & mask != 0 {
                        self.inverse_dct4(y, x, 16 * n);
                    } else if self.nz_dc_mask & mask != 0 {
                        self.inverse_dct4_dc_only(y, x, 16 * n);
                    }
                }
            }
        } else {
            for j in 0..4 {
                for i in 0..4 {
                    let n = 4 * j + i;
                    let y = 4 * j + 1;
                    let x = 4 * i + 8;
                    self.pred_func4(self.pred_y4[j][i], y, x);
                    let mask = 1u32 << n;
                    if self.nz_ac_mask & mask != 0 {
                        self.inverse_dct4(y, x, 16 * n);
                    } else if self.nz_dc_mask & mask != 0 {
                        self.inverse_dct4_dc_only(y, x, 16 * n);
                    }
                }
            }
        }
        let p = check_top_left_pred(mbx, mby, self.pred_c8);
        self.pred_func8(p, YBR_BY, YBR_BX);
        if self.nz_ac_mask & 0x0f0000 != 0 {
            self.inverse_dct8(YBR_BY, YBR_BX, B_COEFF_BASE);
        } else if self.nz_dc_mask & 0x0f0000 != 0 {
            self.inverse_dct8_dc_only(YBR_BY, YBR_BX, B_COEFF_BASE);
        }
        self.pred_func8(p, YBR_RY, YBR_RX);
        if self.nz_ac_mask & 0xf00000 != 0 {
            self.inverse_dct8(YBR_RY, YBR_RX, R_COEFF_BASE);
        } else if self.nz_dc_mask & 0xf00000 != 0 {
            self.inverse_dct8_dc_only(YBR_RY, YBR_RX, R_COEFF_BASE);
        }
    }

    fn reconstruct(&mut self, mbx: usize, mby: usize) -> bool {
        if self.segment_header.update_map {
            if !self.fp.read_bit(self.segment_header.prob[0]) {
                self.segment = self.fp.read_uint(self.segment_header.prob[1], 1) as usize;
            } else {
                self.segment = self.fp.read_uint(self.segment_header.prob[2], 1) as usize + 2;
            }
        }
        let mut skip = false;
        if self.use_skip_prob {
            skip = self.fp.read_bit(self.skip_prob);
        }
        self.coeff = [0; 400];
        self.prepare_ybr(mbx, mby);
        self.use_pred_y16 = self.fp.read_bit(145);
        if self.use_pred_y16 {
            self.parse_pred_mode_y16(mbx);
        } else {
            self.parse_pred_mode_y4(mbx);
        }
        self.parse_pred_mode_c8();
        if !skip {
            skip = self.parse_residuals(mbx, mby);
        } else {
            if self.use_pred_y16 {
                self.left_mb.nz_y16 = 0;
                self.up_mb[mbx].nz_y16 = 0;
            }
            self.left_mb.nz_mask = 0;
            self.up_mb[mbx].nz_mask = 0;
            self.nz_dc_mask = 0;
            self.nz_ac_mask = 0;
        }
        self.reconstruct_macroblock(mbx, mby);
        let ys = self.y_stride;
        let mut i = (mby * ys + mbx) * 16;
        for y in 0..16 {
            self.img_y[i..i + 16].copy_from_slice(&self.ybr[YBR_YY + y][YBR_YX..YBR_YX + 16]);
            i += ys;
        }
        let cs = self.c_stride;
        let mut i = (mby * cs + mbx) * 8;
        for y in 0..8 {
            self.img_cb[i..i + 8].copy_from_slice(&self.ybr[YBR_BY + y][YBR_BX..YBR_BX + 8]);
            self.img_cr[i..i + 8].copy_from_slice(&self.ybr[YBR_RY + y][YBR_RX..YBR_RX + 8]);
            i += cs;
        }
        skip
    }

    // -----------------------------------------------------------------------
    // idct.go

    fn inverse_dct4(&mut self, y: usize, x: usize, mut coeff_base: usize) {
        const C1: i32 = 85627;
        const C2: i32 = 35468;
        let co = &self.coeff;
        let mut m = [[0i32; 4]; 4];
        for row in m.iter_mut() {
            let c0 = co[coeff_base] as i32;
            let c4 = co[coeff_base + 4] as i32;
            let c8 = co[coeff_base + 8] as i32;
            let c12 = co[coeff_base + 12] as i32;
            let a = c0.wrapping_add(c8);
            let b = c0.wrapping_sub(c8);
            let c = (c4.wrapping_mul(C2) >> 16).wrapping_sub(c12.wrapping_mul(C1) >> 16);
            let d = (c4.wrapping_mul(C1) >> 16).wrapping_add(c12.wrapping_mul(C2) >> 16);
            row[0] = a.wrapping_add(d);
            row[1] = b.wrapping_add(c);
            row[2] = b.wrapping_sub(c);
            row[3] = a.wrapping_sub(d);
            coeff_base += 1;
        }
        for j in 0..4 {
            let dc = m[0][j].wrapping_add(4);
            let a = dc.wrapping_add(m[2][j]);
            let b = dc.wrapping_sub(m[2][j]);
            let c = (m[1][j].wrapping_mul(C2) >> 16).wrapping_sub(m[3][j].wrapping_mul(C1) >> 16);
            let d = (m[1][j].wrapping_mul(C1) >> 16).wrapping_add(m[3][j].wrapping_mul(C2) >> 16);
            let row = &mut self.ybr[y + j];
            row[x] = clip8((row[x] as i32).wrapping_add(a.wrapping_add(d) >> 3));
            row[x + 1] = clip8((row[x + 1] as i32).wrapping_add(b.wrapping_add(c) >> 3));
            row[x + 2] = clip8((row[x + 2] as i32).wrapping_add(b.wrapping_sub(c) >> 3));
            row[x + 3] = clip8((row[x + 3] as i32).wrapping_add(a.wrapping_sub(d) >> 3));
        }
    }

    fn inverse_dct4_dc_only(&mut self, y: usize, x: usize, coeff_base: usize) {
        let dc = (self.coeff[coeff_base] as i32 + 4) >> 3;
        for j in 0..4 {
            for i in 0..4 {
                self.ybr[y + j][x + i] = clip8(self.ybr[y + j][x + i] as i32 + dc);
            }
        }
    }

    fn inverse_dct8(&mut self, y: usize, x: usize, coeff_base: usize) {
        self.inverse_dct4(y, x, coeff_base);
        self.inverse_dct4(y, x + 4, coeff_base + 16);
        self.inverse_dct4(y + 4, x, coeff_base + 2 * 16);
        self.inverse_dct4(y + 4, x + 4, coeff_base + 3 * 16);
    }

    fn inverse_dct8_dc_only(&mut self, y: usize, x: usize, coeff_base: usize) {
        self.inverse_dct4_dc_only(y, x, coeff_base);
        self.inverse_dct4_dc_only(y, x + 4, coeff_base + 16);
        self.inverse_dct4_dc_only(y + 4, x, coeff_base + 2 * 16);
        self.inverse_dct4_dc_only(y + 4, x + 4, coeff_base + 3 * 16);
    }

    fn inverse_wht16(&mut self) {
        let co = &mut self.coeff;
        let mut m = [0i32; 16];
        for i in 0..4 {
            let a0 = co[384 + i] as i32 + co[384 + 12 + i] as i32;
            let a1 = co[384 + 4 + i] as i32 + co[384 + 8 + i] as i32;
            let a2 = co[384 + 4 + i] as i32 - co[384 + 8 + i] as i32;
            let a3 = co[384 + i] as i32 - co[384 + 12 + i] as i32;
            m[i] = a0 + a1;
            m[8 + i] = a0 - a1;
            m[4 + i] = a3 + a2;
            m[12 + i] = a3 - a2;
        }
        let mut out = 0;
        for i in 0..4 {
            let dc = m[i * 4] + 3;
            let a0 = dc + m[3 + i * 4];
            let a1 = m[1 + i * 4] + m[2 + i * 4];
            let a2 = m[1 + i * 4] - m[2 + i * 4];
            let a3 = dc - m[3 + i * 4];
            co[out] = ((a0 + a1) >> 3) as i16;
            co[out + 16] = ((a3 + a2) >> 3) as i16;
            co[out + 32] = ((a0 - a1) >> 3) as i16;
            co[out + 48] = ((a3 - a2) >> 3) as i16;
            out += 64;
        }
    }

    // -----------------------------------------------------------------------
    // predfunc.go

    fn pred_func4(&mut self, p: u8, y: usize, x: usize) {
        let z = &mut self.ybr;
        macro_rules! v {
            ($yy:expr, $xx:expr) => {
                z[$yy][$xx] as i32
            };
        }
        match p {
            PRED_DC => {
                let mut sum: u32 = 4;
                for i in 0..4 {
                    sum += z[y - 1][x + i] as u32;
                }
                for j in 0..4 {
                    sum += z[y + j][x - 1] as u32;
                }
                let avg = (sum / 8) as u8;
                for j in 0..4 {
                    for i in 0..4 {
                        z[y + j][x + i] = avg;
                    }
                }
            }
            PRED_TM => {
                let delta0 = -(z[y - 1][x - 1] as i32);
                for j in 0..4 {
                    let delta1 = delta0 + z[y + j][x - 1] as i32;
                    for i in 0..4 {
                        let delta2 = delta1 + z[y - 1][x + i] as i32;
                        z[y + j][x + i] = clip(delta2, 0, 255) as u8;
                    }
                }
            }
            PRED_VE => {
                let a = v!(y - 1, x - 1);
                let b = v!(y - 1, x);
                let c = v!(y - 1, x + 1);
                let d = v!(y - 1, x + 2);
                let e = v!(y - 1, x + 3);
                let f = v!(y - 1, x + 4);
                let abc = ((a + 2 * b + c + 2) / 4) as u8;
                let bcd = ((b + 2 * c + d + 2) / 4) as u8;
                let cde = ((c + 2 * d + e + 2) / 4) as u8;
                let def = ((d + 2 * e + f + 2) / 4) as u8;
                for j in 0..4 {
                    z[y + j][x] = abc;
                    z[y + j][x + 1] = bcd;
                    z[y + j][x + 2] = cde;
                    z[y + j][x + 3] = def;
                }
            }
            PRED_HE => {
                let s = v!(y + 3, x - 1);
                let r = v!(y + 2, x - 1);
                let q = v!(y + 1, x - 1);
                let p = v!(y, x - 1);
                let a = v!(y - 1, x - 1);
                let ssr = ((s + 2 * s + r + 2) / 4) as u8;
                let srq = ((s + 2 * r + q + 2) / 4) as u8;
                let rqp = ((r + 2 * q + p + 2) / 4) as u8;
                let apq = ((a + 2 * p + q + 2) / 4) as u8;
                for i in 0..4 {
                    z[y][x + i] = apq;
                    z[y + 1][x + i] = rqp;
                    z[y + 2][x + i] = srq;
                    z[y + 3][x + i] = ssr;
                }
            }
            PRED_RD => {
                let s = v!(y + 3, x - 1);
                let r = v!(y + 2, x - 1);
                let q = v!(y + 1, x - 1);
                let p = v!(y, x - 1);
                let a = v!(y - 1, x - 1);
                let b = v!(y - 1, x);
                let c = v!(y - 1, x + 1);
                let d = v!(y - 1, x + 2);
                let e = v!(y - 1, x + 3);
                let srq = ((s + 2 * r + q + 2) / 4) as u8;
                let rqp = ((r + 2 * q + p + 2) / 4) as u8;
                let qpa = ((q + 2 * p + a + 2) / 4) as u8;
                let pab = ((p + 2 * a + b + 2) / 4) as u8;
                let abc = ((a + 2 * b + c + 2) / 4) as u8;
                let bcd = ((b + 2 * c + d + 2) / 4) as u8;
                let cde = ((c + 2 * d + e + 2) / 4) as u8;
                z[y][x] = pab;
                z[y][x + 1] = abc;
                z[y][x + 2] = bcd;
                z[y][x + 3] = cde;
                z[y + 1][x] = qpa;
                z[y + 1][x + 1] = pab;
                z[y + 1][x + 2] = abc;
                z[y + 1][x + 3] = bcd;
                z[y + 2][x] = rqp;
                z[y + 2][x + 1] = qpa;
                z[y + 2][x + 2] = pab;
                z[y + 2][x + 3] = abc;
                z[y + 3][x] = srq;
                z[y + 3][x + 1] = rqp;
                z[y + 3][x + 2] = qpa;
                z[y + 3][x + 3] = pab;
            }
            PRED_VR => {
                let r = v!(y + 2, x - 1);
                let q = v!(y + 1, x - 1);
                let p = v!(y, x - 1);
                let a = v!(y - 1, x - 1);
                let b = v!(y - 1, x);
                let c = v!(y - 1, x + 1);
                let d = v!(y - 1, x + 2);
                let e = v!(y - 1, x + 3);
                let ab = ((a + b + 1) / 2) as u8;
                let bc = ((b + c + 1) / 2) as u8;
                let cd = ((c + d + 1) / 2) as u8;
                let de = ((d + e + 1) / 2) as u8;
                let rqp = ((r + 2 * q + p + 2) / 4) as u8;
                let qpa = ((q + 2 * p + a + 2) / 4) as u8;
                let pab = ((p + 2 * a + b + 2) / 4) as u8;
                let abc = ((a + 2 * b + c + 2) / 4) as u8;
                let bcd = ((b + 2 * c + d + 2) / 4) as u8;
                let cde = ((c + 2 * d + e + 2) / 4) as u8;
                z[y][x] = ab;
                z[y][x + 1] = bc;
                z[y][x + 2] = cd;
                z[y][x + 3] = de;
                z[y + 1][x] = pab;
                z[y + 1][x + 1] = abc;
                z[y + 1][x + 2] = bcd;
                z[y + 1][x + 3] = cde;
                z[y + 2][x] = qpa;
                z[y + 2][x + 1] = ab;
                z[y + 2][x + 2] = bc;
                z[y + 2][x + 3] = cd;
                z[y + 3][x] = rqp;
                z[y + 3][x + 1] = pab;
                z[y + 3][x + 2] = abc;
                z[y + 3][x + 3] = bcd;
            }
            PRED_LD => {
                let a = v!(y - 1, x);
                let b = v!(y - 1, x + 1);
                let c = v!(y - 1, x + 2);
                let d = v!(y - 1, x + 3);
                let e = v!(y - 1, x + 4);
                let f = v!(y - 1, x + 5);
                let g = v!(y - 1, x + 6);
                let h = v!(y - 1, x + 7);
                let abc = ((a + 2 * b + c + 2) / 4) as u8;
                let bcd = ((b + 2 * c + d + 2) / 4) as u8;
                let cde = ((c + 2 * d + e + 2) / 4) as u8;
                let def = ((d + 2 * e + f + 2) / 4) as u8;
                let efg = ((e + 2 * f + g + 2) / 4) as u8;
                let fgh = ((f + 2 * g + h + 2) / 4) as u8;
                let ghh = ((g + 2 * h + h + 2) / 4) as u8;
                z[y][x] = abc;
                z[y][x + 1] = bcd;
                z[y][x + 2] = cde;
                z[y][x + 3] = def;
                z[y + 1][x] = bcd;
                z[y + 1][x + 1] = cde;
                z[y + 1][x + 2] = def;
                z[y + 1][x + 3] = efg;
                z[y + 2][x] = cde;
                z[y + 2][x + 1] = def;
                z[y + 2][x + 2] = efg;
                z[y + 2][x + 3] = fgh;
                z[y + 3][x] = def;
                z[y + 3][x + 1] = efg;
                z[y + 3][x + 2] = fgh;
                z[y + 3][x + 3] = ghh;
            }
            PRED_VL => {
                let a = v!(y - 1, x);
                let b = v!(y - 1, x + 1);
                let c = v!(y - 1, x + 2);
                let d = v!(y - 1, x + 3);
                let e = v!(y - 1, x + 4);
                let f = v!(y - 1, x + 5);
                let g = v!(y - 1, x + 6);
                let h = v!(y - 1, x + 7);
                let ab = ((a + b + 1) / 2) as u8;
                let bc = ((b + c + 1) / 2) as u8;
                let cd = ((c + d + 1) / 2) as u8;
                let de = ((d + e + 1) / 2) as u8;
                let abc = ((a + 2 * b + c + 2) / 4) as u8;
                let bcd = ((b + 2 * c + d + 2) / 4) as u8;
                let cde = ((c + 2 * d + e + 2) / 4) as u8;
                let def = ((d + 2 * e + f + 2) / 4) as u8;
                let efg = ((e + 2 * f + g + 2) / 4) as u8;
                let fgh = ((f + 2 * g + h + 2) / 4) as u8;
                z[y][x] = ab;
                z[y][x + 1] = bc;
                z[y][x + 2] = cd;
                z[y][x + 3] = de;
                z[y + 1][x] = abc;
                z[y + 1][x + 1] = bcd;
                z[y + 1][x + 2] = cde;
                z[y + 1][x + 3] = def;
                z[y + 2][x] = bc;
                z[y + 2][x + 1] = cd;
                z[y + 2][x + 2] = de;
                z[y + 2][x + 3] = efg;
                z[y + 3][x] = bcd;
                z[y + 3][x + 1] = cde;
                z[y + 3][x + 2] = def;
                z[y + 3][x + 3] = fgh;
            }
            PRED_HD => {
                let s = v!(y + 3, x - 1);
                let r = v!(y + 2, x - 1);
                let q = v!(y + 1, x - 1);
                let p = v!(y, x - 1);
                let a = v!(y - 1, x - 1);
                let b = v!(y - 1, x);
                let c = v!(y - 1, x + 1);
                let d = v!(y - 1, x + 2);
                let sr = ((s + r + 1) / 2) as u8;
                let rq = ((r + q + 1) / 2) as u8;
                let qp = ((q + p + 1) / 2) as u8;
                let pa = ((p + a + 1) / 2) as u8;
                let srq = ((s + 2 * r + q + 2) / 4) as u8;
                let rqp = ((r + 2 * q + p + 2) / 4) as u8;
                let qpa = ((q + 2 * p + a + 2) / 4) as u8;
                let pab = ((p + 2 * a + b + 2) / 4) as u8;
                let abc = ((a + 2 * b + c + 2) / 4) as u8;
                let bcd = ((b + 2 * c + d + 2) / 4) as u8;
                z[y][x] = pa;
                z[y][x + 1] = pab;
                z[y][x + 2] = abc;
                z[y][x + 3] = bcd;
                z[y + 1][x] = qp;
                z[y + 1][x + 1] = qpa;
                z[y + 1][x + 2] = pa;
                z[y + 1][x + 3] = pab;
                z[y + 2][x] = rq;
                z[y + 2][x + 1] = rqp;
                z[y + 2][x + 2] = qp;
                z[y + 2][x + 3] = qpa;
                z[y + 3][x] = sr;
                z[y + 3][x + 1] = srq;
                z[y + 3][x + 2] = rq;
                z[y + 3][x + 3] = rqp;
            }
            PRED_HU => {
                let s = v!(y + 3, x - 1);
                let r = v!(y + 2, x - 1);
                let q = v!(y + 1, x - 1);
                let p = v!(y, x - 1);
                let pq = ((p + q + 1) / 2) as u8;
                let qr = ((q + r + 1) / 2) as u8;
                let rs = ((r + s + 1) / 2) as u8;
                let pqr = ((p + 2 * q + r + 2) / 4) as u8;
                let qrs = ((q + 2 * r + s + 2) / 4) as u8;
                let rss = ((r + 2 * s + s + 2) / 4) as u8;
                let sss = s as u8;
                z[y][x] = pq;
                z[y][x + 1] = pqr;
                z[y][x + 2] = qr;
                z[y][x + 3] = qrs;
                z[y + 1][x] = qr;
                z[y + 1][x + 1] = qrs;
                z[y + 1][x + 2] = rs;
                z[y + 1][x + 3] = rss;
                z[y + 2][x] = rs;
                z[y + 2][x + 1] = rss;
                z[y + 2][x + 2] = sss;
                z[y + 2][x + 3] = sss;
                z[y + 3][x] = sss;
                z[y + 3][x + 1] = sss;
                z[y + 3][x + 2] = sss;
                z[y + 3][x + 3] = sss;
            }
            // Go's predFunc4 table holds nil here; mode values never reach it.
            _ => unreachable!("vp8: nil predFunc4"),
        }
    }

    /// predFunc8 (n = 8) and predFunc16 (n = 16) share their shape.
    fn pred_func_n(&mut self, n: usize, p: u8, y: usize, x: usize) {
        let z = &mut self.ybr;
        let fill = |z: &mut [[u8; 32]; 26], v: u8| {
            for j in 0..n {
                for i in 0..n {
                    z[y + j][x + i] = v;
                }
            }
        };
        let shift = if n == 8 { 3 } else { 4 };
        match p {
            PRED_DC => {
                let mut sum: u32 = n as u32;
                for i in 0..n {
                    sum += z[y - 1][x + i] as u32;
                }
                for j in 0..n {
                    sum += z[y + j][x - 1] as u32;
                }
                let avg = (sum / (2 * n as u32)) as u8;
                fill(z, avg);
            }
            PRED_TM => {
                let delta0 = -(z[y - 1][x - 1] as i32);
                for j in 0..n {
                    let delta1 = delta0 + z[y + j][x - 1] as i32;
                    for i in 0..n {
                        let delta2 = delta1 + z[y - 1][x + i] as i32;
                        z[y + j][x + i] = clip(delta2, 0, 255) as u8;
                    }
                }
            }
            PRED_VE => {
                for j in 0..n {
                    for i in 0..n {
                        z[y + j][x + i] = z[y - 1][x + i];
                    }
                }
            }
            PRED_HE => {
                for j in 0..n {
                    for i in 0..n {
                        z[y + j][x + i] = z[y + j][x - 1];
                    }
                }
            }
            PRED_DC_TOP => {
                let mut sum: u32 = (n / 2) as u32;
                for j in 0..n {
                    sum += z[y + j][x - 1] as u32;
                }
                let avg = (sum >> shift) as u8;
                fill(z, avg);
            }
            PRED_DC_LEFT => {
                let mut sum: u32 = (n / 2) as u32;
                for i in 0..n {
                    sum += z[y - 1][x + i] as u32;
                }
                let avg = (sum >> shift) as u8;
                fill(z, avg);
            }
            PRED_DC_TOP_LEFT => fill(z, 0x80),
            _ => unreachable!("vp8: nil predFunc8/16"),
        }
    }

    fn pred_func8(&mut self, p: u8, y: usize, x: usize) {
        self.pred_func_n(8, p, y, x)
    }

    fn pred_func16(&mut self, p: u8, y: usize, x: usize) {
        self.pred_func_n(16, p, y, x)
    }

    // -----------------------------------------------------------------------
    // filter.go

    fn simple_filter(&mut self) {
        let ys = self.y_stride;
        for mby in 0..self.mbh {
            for mbx in 0..self.mbw {
                let f = self.per_mb_filter_params[self.mbw * mby + mbx];
                if f.level == 0 {
                    continue;
                }
                let l = f.level as i32;
                let y_index = (mby * ys + mbx) * 16;
                let y = &mut self.img_y[..];
                if mbx > 0 {
                    filter2(y, l + 4, y_index, ys, 1);
                }
                if f.inner {
                    filter2(y, l, y_index + 0x4, ys, 1);
                    filter2(y, l, y_index + 0x8, ys, 1);
                    filter2(y, l, y_index + 0xc, ys, 1);
                }
                if mby > 0 {
                    filter2(y, l + 4, y_index, 1, ys);
                }
                if f.inner {
                    filter2(y, l, y_index + ys * 0x4, 1, ys);
                    filter2(y, l, y_index + ys * 0x8, 1, ys);
                    filter2(y, l, y_index + ys * 0xc, 1, ys);
                }
            }
        }
    }

    fn normal_filter(&mut self) {
        let ys = self.y_stride;
        let cs = self.c_stride;
        for mby in 0..self.mbh {
            for mbx in 0..self.mbw {
                let f = self.per_mb_filter_params[self.mbw * mby + mbx];
                if f.level == 0 {
                    continue;
                }
                let (l, il, hl) = (f.level as i32, f.ilevel as i32, f.hlevel as i32);
                let y_index = (mby * ys + mbx) * 16;
                let c_index = (mby * cs + mbx) * 8;
                let (iy, icb, icr) = (&mut self.img_y[..], &mut self.img_cb[..], &mut self.img_cr[..]);
                if mbx > 0 {
                    filter246(iy, 16, l + 4, il, hl, y_index, ys, 1, false);
                    filter246(icb, 8, l + 4, il, hl, c_index, cs, 1, false);
                    filter246(icr, 8, l + 4, il, hl, c_index, cs, 1, false);
                }
                if f.inner {
                    filter246(iy, 16, l, il, hl, y_index + 0x4, ys, 1, true);
                    filter246(iy, 16, l, il, hl, y_index + 0x8, ys, 1, true);
                    filter246(iy, 16, l, il, hl, y_index + 0xc, ys, 1, true);
                    filter246(icb, 8, l, il, hl, c_index + 0x4, cs, 1, true);
                    filter246(icr, 8, l, il, hl, c_index + 0x4, cs, 1, true);
                }
                if mby > 0 {
                    filter246(iy, 16, l + 4, il, hl, y_index, 1, ys, false);
                    filter246(icb, 8, l + 4, il, hl, c_index, 1, cs, false);
                    filter246(icr, 8, l + 4, il, hl, c_index, 1, cs, false);
                }
                if f.inner {
                    filter246(iy, 16, l, il, hl, y_index + ys * 0x4, 1, ys, true);
                    filter246(iy, 16, l, il, hl, y_index + ys * 0x8, 1, ys, true);
                    filter246(iy, 16, l, il, hl, y_index + ys * 0xc, 1, ys, true);
                    filter246(icb, 8, l, il, hl, c_index + cs * 0x4, 1, cs, true);
                    filter246(icr, 8, l, il, hl, c_index + cs * 0x4, 1, cs, true);
                }
            }
        }
    }

    fn compute_filter_params(&mut self) {
        for i in 0..N_SEGMENT {
            let mut base_level = self.filter_header.level;
            if self.segment_header.use_segment {
                base_level = self.segment_header.filter_strength[i];
                if self.segment_header.relative_delta {
                    base_level = base_level.wrapping_add(self.filter_header.level);
                }
            }
            for j in 0..2 {
                let p = &mut self.filter_params[i][j];
                p.inner = j != 0;
                let mut level = base_level;
                if self.filter_header.use_lf_delta {
                    level = level.wrapping_add(self.filter_header.ref_lf_delta[0]);
                    if j != 0 {
                        level = level.wrapping_add(self.filter_header.mode_lf_delta[0]);
                    }
                }
                if level <= 0 {
                    p.level = 0;
                    continue;
                }
                if level > 63 {
                    level = 63;
                }
                let mut ilevel = level;
                if self.filter_header.sharpness > 0 {
                    if self.filter_header.sharpness > 4 {
                        ilevel >>= 2;
                    } else {
                        ilevel >>= 1;
                    }
                    let x = 9u8.wrapping_sub(self.filter_header.sharpness) as i8;
                    if ilevel > x {
                        ilevel = x;
                    }
                }
                if ilevel < 1 {
                    ilevel = 1;
                }
                p.ilevel = ilevel as u8;
                p.level = level.wrapping_mul(2).wrapping_add(ilevel) as u8;
                if self.frame_header.key_frame {
                    p.hlevel = if level < 15 {
                        0
                    } else if level < 40 {
                        1
                    } else {
                        2
                    };
                } else {
                    p.hlevel = if level < 15 {
                        0
                    } else if level < 20 {
                        1
                    } else if level < 40 {
                        2
                    } else {
                        3
                    };
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// partition.go

const UNIFORM_PROB: u8 = 128;

/// Arithmetic-coded bits (Go's `partition`).
#[derive(Clone, Copy, Default)]
struct Partition<'a> {
    buf: &'a [u8],
    r: usize,
    range_m1: u32,
    bits: u32,
    n_bits: u8,
    unexpected_eof: bool,
}

impl<'a> Partition<'a> {
    fn init(&mut self, buf: &'a [u8]) {
        self.buf = buf;
        self.r = 0;
        self.range_m1 = 254;
        self.bits = 0;
        self.n_bits = 0;
        self.unexpected_eof = false;
    }

    #[inline]
    fn read_bit(&mut self, prob: u8) -> bool {
        if self.n_bits < 8 {
            if self.r >= self.buf.len() {
                self.unexpected_eof = true;
                return false;
            }
            let x = self.buf[self.r] as u32;
            self.bits |= x << (8 - self.n_bits);
            self.r += 1;
            self.n_bits += 8;
        }
        let split = ((self.range_m1.wrapping_mul(prob as u32)) >> 8) + 1;
        let bit = self.bits >= split << 8;
        if bit {
            self.range_m1 = self.range_m1.wrapping_sub(split);
            self.bits = self.bits.wrapping_sub(split << 8);
        } else {
            self.range_m1 = split - 1;
        }
        if self.range_m1 < 127 {
            let shift = LUT_SHIFT[self.range_m1 as usize];
            self.range_m1 = LUT_RANGE_M1[self.range_m1 as usize] as u32;
            self.bits <<= shift;
            self.n_bits = self.n_bits.wrapping_sub(shift);
        }
        bit
    }

    fn read_uint(&mut self, prob: u8, mut n: u8) -> u32 {
        let mut u = 0u32;
        while n > 0 {
            n -= 1;
            if self.read_bit(prob) {
                u |= 1 << n;
            }
        }
        u
    }

    fn read_int(&mut self, prob: u8, n: u8) -> i32 {
        let u = self.read_uint(prob, n);
        let b = self.read_bit(prob);
        if b {
            -(u as i32)
        } else {
            u as i32
        }
    }

    fn read_optional_int(&mut self, prob: u8, n: u8) -> i32 {
        if !self.read_bit(prob) {
            return 0;
        }
        self.read_int(prob, n)
    }
}

// ---------------------------------------------------------------------------
// quant.go

#[derive(Clone, Copy, Default)]
struct Quant {
    y1: [u16; 2],
    y2: [u16; 2],
    uv: [u16; 2],
}

fn clip(x: i32, min: i32, max: i32) -> i32 {
    if x < min {
        return min;
    }
    if x > max {
        return max;
    }
    x
}

// ---------------------------------------------------------------------------
// token.go

const PLANE_Y1_WITH_Y2: usize = 0;
const PLANE_Y2: usize = 1;
const PLANE_UV: usize = 2;
const PLANE_Y1_SANS_Y2: usize = 3;
const N_PLANE: usize = 4;

const N_BAND: usize = 8;
const N_CONTEXT: usize = 3;
const N_PROB: usize = 11;

// ---------------------------------------------------------------------------
// pred.go

pub(super) const N_PRED: usize = 10;

const PRED_DC: u8 = 0;
const PRED_TM: u8 = 1;
const PRED_VE: u8 = 2;
const PRED_HE: u8 = 3;
const PRED_RD: u8 = 4;
const PRED_VR: u8 = 5;
const PRED_LD: u8 = 6;
const PRED_VL: u8 = 7;
const PRED_HD: u8 = 8;
const PRED_HU: u8 = 9;
const PRED_DC_TOP: u8 = 10;
const PRED_DC_LEFT: u8 = 11;
const PRED_DC_TOP_LEFT: u8 = 12;

fn check_top_left_pred(mbx: usize, mby: usize, p: u8) -> u8 {
    if p != PRED_DC {
        return p;
    }
    if mbx == 0 {
        if mby == 0 {
            return PRED_DC_TOP_LEFT;
        }
        return PRED_DC_LEFT;
    }
    if mby == 0 {
        return PRED_DC_TOP;
    }
    PRED_DC
}

// ---------------------------------------------------------------------------
// reconstruct.go

const B_COEFF_BASE: usize = 16 * 16;
const R_COEFF_BASE: usize = 16 * 16 + 8 * 8;
const WHT_COEFF_BASE: usize = 16 * 16 + 2 * 8 * 8;

const YBR_YX: usize = 8;
const YBR_YY: usize = 1;
const YBR_BX: usize = 8;
const YBR_BY: usize = 18;
const YBR_RX: usize = 24;
const YBR_RY: usize = 18;

fn pack(x: [u8; 4], shift: usize) -> u32 {
    let u = (x[0] as u32) | (x[1] as u32) << 1 | (x[2] as u32) << 2 | (x[3] as u32) << 3;
    u << shift
}

/// Go's `parseResiduals4`, with the decoder fields it touches passed in.
#[inline]
fn parse_residuals4(
    r: &mut Partition,
    prob: &[[[u8; N_PROB]; N_CONTEXT]; N_BAND],
    coeff: &mut [i16; 400],
    context: u8,
    quant: [u16; 2],
    skip_first_coeff: bool,
    coeff_base: usize,
) -> u8 {
    let mut n = if skip_first_coeff { 1usize } else { 0 };
    let mut p = &prob[BANDS[n] as usize][context as usize];
    if !r.read_bit(p[0]) {
        return 0;
    }
    while n != 16 {
        n += 1;
        if !r.read_bit(p[1]) {
            p = &prob[BANDS[n] as usize][0];
            continue;
        }
        let mut v: u32;
        if !r.read_bit(p[2]) {
            v = 1;
            p = &prob[BANDS[n] as usize][1];
        } else {
            if !r.read_bit(p[3]) {
                if !r.read_bit(p[4]) {
                    v = 2;
                } else {
                    v = 3 + r.read_uint(p[5], 1);
                }
            } else if !r.read_bit(p[6]) {
                if !r.read_bit(p[7]) {
                    v = 5 + r.read_uint(159, 1);
                } else {
                    v = 7 + 2 * r.read_uint(165, 1) + r.read_uint(145, 1);
                }
            } else {
                let b1 = r.read_uint(p[8], 1);
                let b0 = r.read_uint(p[9 + b1 as usize], 1);
                let cat = 2 * b1 + b0;
                let tab = &CAT3456[cat as usize];
                v = 0;
                let mut i = 0;
                while tab[i] != 0 {
                    v *= 2;
                    v += r.read_uint(tab[i], 1);
                    i += 1;
                }
                v += 3 + (8 << cat);
            }
            p = &prob[BANDS[n] as usize][2];
        }
        let z = ZIGZAG[n - 1];
        let mut c = (v as i32).wrapping_mul(quant[(z > 0) as usize] as i32);
        if r.read_bit(UNIFORM_PROB) {
            c = c.wrapping_neg();
        }
        coeff[coeff_base + z as usize] = c as i16;
        if n == 16 || !r.read_bit(p[0]) {
            return 1;
        }
    }
    1
}

// ---------------------------------------------------------------------------
// idct.go

#[inline]
fn clip8(i: i32) -> u8 {
    if i < 0 {
        return 0;
    }
    if i > 255 {
        return 255;
    }
    i as u8
}

// ---------------------------------------------------------------------------
// filter.go

#[inline]
fn filter2(pix: &mut [u8], level: i32, mut index: usize, i_step: usize, j_step: usize) {
    for _ in 0..16 {
        let p1 = pix[index - 2 * j_step] as i32;
        let p0 = pix[index - j_step] as i32;
        let q0 = pix[index] as i32;
        let q1 = pix[index + j_step] as i32;
        if ((p0 - q0).abs() << 1) + ((p1 - q1).abs() >> 1) <= level {
            let a = 3 * (q0 - p0) + clamp127(p1 - q1);
            let a1 = clamp15((a + 4) >> 3);
            let a2 = clamp15((a + 3) >> 3);
            pix[index - j_step] = clamp255(p0 + a2);
            pix[index] = clamp255(q0 - a1);
        }
        index += i_step;
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn filter246(
    pix: &mut [u8],
    n: usize,
    level: i32,
    ilevel: i32,
    hlevel: i32,
    mut index: usize,
    i_step: usize,
    j_step: usize,
    four_not_six: bool,
) {
    for _ in 0..n {
        let cur = index;
        index += i_step;
        let p3 = pix[cur - 4 * j_step] as i32;
        let p2 = pix[cur - 3 * j_step] as i32;
        let p1 = pix[cur - 2 * j_step] as i32;
        let p0 = pix[cur - j_step] as i32;
        let q0 = pix[cur] as i32;
        let q1 = pix[cur + j_step] as i32;
        let q2 = pix[cur + 2 * j_step] as i32;
        let q3 = pix[cur + 3 * j_step] as i32;
        if ((p0 - q0).abs() << 1) + ((p1 - q1).abs() >> 1) > level {
            continue;
        }
        if (p3 - p2).abs() > ilevel
            || (p2 - p1).abs() > ilevel
            || (p1 - p0).abs() > ilevel
            || (q1 - q0).abs() > ilevel
            || (q2 - q1).abs() > ilevel
            || (q3 - q2).abs() > ilevel
        {
            continue;
        }
        if (p1 - p0).abs() > hlevel || (q1 - q0).abs() > hlevel {
            let a = 3 * (q0 - p0) + clamp127(p1 - q1);
            let a1 = clamp15((a + 4) >> 3);
            let a2 = clamp15((a + 3) >> 3);
            pix[cur - j_step] = clamp255(p0 + a2);
            pix[cur] = clamp255(q0 - a1);
        } else if four_not_six {
            let a = 3 * (q0 - p0);
            let a1 = clamp15((a + 4) >> 3);
            let a2 = clamp15((a + 3) >> 3);
            let a3 = (a1 + 1) >> 1;
            pix[cur - 2 * j_step] = clamp255(p1 + a3);
            pix[cur - j_step] = clamp255(p0 + a2);
            pix[cur] = clamp255(q0 - a1);
            pix[cur + j_step] = clamp255(q1 - a3);
        } else {
            let a = clamp127(3 * (q0 - p0) + clamp127(p1 - q1));
            let a1 = (27 * a + 63) >> 7;
            let a2 = (18 * a + 63) >> 7;
            let a3 = (9 * a + 63) >> 7;
            pix[cur - 3 * j_step] = clamp255(p2 + a3);
            pix[cur - 2 * j_step] = clamp255(p1 + a2);
            pix[cur - j_step] = clamp255(p0 + a1);
            pix[cur] = clamp255(q0 - a1);
            pix[cur + j_step] = clamp255(q1 - a2);
            pix[cur + 2 * j_step] = clamp255(q2 - a3);
        }
    }
}

#[derive(Clone, Copy, Default)]
struct FilterParam {
    level: u8,
    ilevel: u8,
    hlevel: u8,
    inner: bool,
}

#[inline]
fn clamp15(x: i32) -> i32 {
    x.clamp(-16, 15)
}

#[inline]
fn clamp127(x: i32) -> i32 {
    x.clamp(-128, 127)
}

#[inline]
fn clamp255(x: i32) -> u8 {
    x.clamp(0, 255) as u8
}
