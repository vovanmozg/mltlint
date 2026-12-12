//! Video support (`--video`): frames are taken with the system `ffmpeg` and
//! hashed with the same perceptual hash as images.
//!
//! A video is described by the number of frames in its first video stream
//! (packets listed by ffprobe) and the hashes of 10 of those frames, picked
//! by number: the middle frame of each tenth. Each is decoded exactly and
//! turned the way a player shows it. Only the luma plane is used, as the
//! decoder gives it, so ffmpeg versions agree. Picking by number keeps the
//! same frames when a remux or an audio track moves the file's duration.

use std::path::Path;
use std::process::{Command, Stdio};

use crate::goimage::{draw, Image, Plain, Rect};
use crate::phash::perception_hash;

/// Frames hashed per video.
pub const FRAMES: usize = 10;

/// Extensions treated as videos with `--video` (compared lower-cased).
pub const VIDEO_EXTS: [&[u8]; 16] = [
    b".mp4", b".m4v", b".mov", b".3gp", b".mkv", b".webm", b".avi", b".wmv", b".asf", b".flv", b".mpg", b".mpeg",
    b".ts", b".mts", b".m2ts", b".ogv",
];

/// Program names; tests may point them elsewhere through the environment.
fn ffmpeg() -> std::ffi::OsString {
    std::env::var_os("MLTLINT_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}
fn ffprobe() -> std::ffi::OsString {
    std::env::var_os("MLTLINT_FFPROBE").unwrap_or_else(|| "ffprobe".into())
}

/// Hashes of one video: per frame, the frame turned 0°, 90°, 180° and 270°
/// clockwise (as [`crate::hash::file_phash_rotations`] does for images).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoHashes {
    /// Frames in the first video stream; two videos match only when equal.
    pub frame_count: i64,
    /// Container duration; frame times are taken from it.
    pub duration_us: i64,
    pub width: i32,
    pub height: i32,
    pub frames: [[u64; 4]; FRAMES],
}

/// Checks that ffmpeg and ffprobe can be run. Returns the first line of
/// `ffmpeg -version` (e.g. "ffmpeg version 6.1.1-3ubuntu5 ...").
pub fn check_tools() -> Result<String, String> {
    let mut first = String::new();
    for (name, prog) in [("ffmpeg", ffmpeg()), ("ffprobe", ffprobe())] {
        let out = Command::new(&prog)
            .arg("-version")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("{name}: {e}"))?;
        if !out.status.success() {
            return Err(format!("{name}: `{name} -version` failed ({})", out.status));
        }
        if first.is_empty() {
            first = String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").to_string();
        }
    }
    // A frame through the same options as real videos: an old or cut-down
    // ffmpeg fails here, not on every video.
    let input = ["-f", "lavfi", "-i", "color=c=gray:s=16x16:r=25:d=1"];
    if run_frame(&input).is_none() {
        return Err(format!("ffmpeg: cannot take frames ({first}); needs ffmpeg 5.1 or newer with lavfi, extractplanes and showinfo"));
    }
    Ok(first)
}

/// Parses ffprobe's duration ("60.095011") into microseconds, digit by digit
/// so the value is exact.
pub fn parse_duration_us(s: &str) -> Option<i64> {
    let s = s.trim();
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    if int.is_empty() || !int.bytes().all(|c| c.is_ascii_digit()) || !frac.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut us: i64 = int.parse::<i64>().ok()?.checked_mul(1_000_000)?;
    let mut scale = 100_000;
    for c in frac.bytes().take(6) {
        us += (c - b'0') as i64 * scale;
        scale /= 10;
    }
    Some(us)
}

/// Container duration in microseconds.
pub fn duration_us(path: &Path) -> Result<i64, String> {
    let out = Command::new(ffprobe())
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("ffprobe: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    match parse_duration_us(&text) {
        Some(d) if d > 0 => Ok(d),
        _ => Err("video: no duration".to_string()),
    }
}

/// Parses an ffprobe time ("12.345678", "-0.040000") into microseconds.
pub fn parse_time_us(s: &str) -> Option<i64> {
    let s = s.trim();
    match s.strip_prefix('-') {
        Some(rest) => parse_duration_us(rest).map(|v| -v),
        None => parse_duration_us(s),
    }
}

/// Presentation times (microseconds, as the file stores them) of all frames
/// of the first video stream, sorted, and the file's start time, which `-ss`
/// counts from. Read from the packets, without decoding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrameTimes {
    pub start_us: i64,
    pub pts_us: Vec<i64>,
}

pub fn frame_times(path: &Path) -> Result<FrameTimes, String> {
    let probe = |args: &[&str]| -> Result<String, String> {
        let out = Command::new(ffprobe())
            .args(["-v", "error"])
            .args(args)
            .args(["-of", "default=nw=1:nk=1"])
            .arg(path)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("ffprobe: {e}"))?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let start = probe(&["-show_entries", "format=start_time"])?;
    let start_us = parse_time_us(start.lines().next().unwrap_or("")).unwrap_or(0);
    let text = probe(&["-select_streams", "v:0", "-show_entries", "packet=pts_time"])?;
    let mut pts_us = Vec::new();
    for line in text.lines() {
        match parse_time_us(line) {
            Some(v) => pts_us.push(v),
            None => return Err("video: frame without a time".to_string()),
        }
    }
    if pts_us.is_empty() {
        return Err("video: no video frames".to_string());
    }
    pts_us.sort_unstable();
    Ok(FrameTimes { start_us, pts_us })
}

/// Which frame is taken for position `i` of [`FRAMES`]: the frame in the
/// middle of the i-th tenth of all `count` frames.
pub fn frame_index(count: usize, i: usize) -> usize {
    count * (2 * i + 1) / (2 * FRAMES)
}

/// Halfway between frame `k` and the frame before; frames from there on are
/// kept, so rounding of times cannot pick a neighbour. None for the first.
pub fn cut_us(pts: &[i64], k: usize) -> Option<i64> {
    (k > 0).then(|| pts[k - 1] + (pts[k] - pts[k - 1]) / 2)
}

/// How far before frame `k` reading starts, tried in turn: some demuxers
/// (MPEG-TS) land after the asked time, so a frame that comes out later than
/// frame `k` is taken again from further back, the last time from the start.
const SEEK_BACK_US: [Option<i64>; 4] = [Some(0), Some(3_000_000), Some(20_000_000), None];

/// Frame `k` of the first video stream as the decoder gives it: reading
/// starts at a keyframe before it, frames before it are dropped by their own
/// timestamps (`-copyts`, `trim`), and the frame that comes out is checked
/// against frame `k`'s time.
pub fn frame_k(path: &Path, t: &FrameTimes, k: usize) -> Result<Image, String> {
    let pts = &t.pts_us;
    let cut = cut_us(pts, k);
    let next = pts.get(k + 1).map(|n| pts[k] + (n - pts[k]) / 2);
    let mut last = None;
    for back in SEEK_BACK_US {
        let mut args: Vec<std::ffi::OsString> = vec!["-copyts".into(), "-noaccurate_seek".into()];
        if let (Some(c), Some(back)) = (cut, back) {
            let ss = (c - back - t.start_us).max(0);
            if ss > 0 {
                args.push("-ss".into());
                args.push(seconds(ss).into());
            }
        }
        args.push("-i".into());
        args.push(path.as_os_str().to_owned());
        let filter = match cut {
            Some(c) => format!("trim=start={},extractplanes=y,showinfo", seconds_signed(c)),
            None => "extractplanes=y,showinfo".to_string(),
        };
        let got = run_frame_with(&args, &filter);
        let on_time = match &got {
            Some((_, Some(at))) => next.is_none_or(|n| *at < n),
            _ => false,
        };
        if on_time {
            return Ok(got.unwrap().0);
        }
        if got.is_some() {
            last = got;
        }
        if cut.is_none() || back.is_none() {
            break;
        }
    }
    last.map(|g| g.0)
        .ok_or_else(|| format!("video: no frame {k}"))
}

fn seconds_signed(us: i64) -> String {
    if us < 0 {
        format!("-{}", seconds(-us))
    } else {
        seconds(us)
    }
}

/// Where frame `i` of [`FRAMES`] is taken: the middle of the i-th tenth.
pub fn frame_time_us(duration_us: i64, i: usize) -> i64 {
    (duration_us as i128 * (2 * i as i128 + 1) / (2 * FRAMES as i128)) as i64
}

fn seconds(us: i64) -> String {
    format!("{}.{:06}", us / 1_000_000, us % 1_000_000)
}

/// Output part of every frame command: the first decoded frame, as it is
/// (`-fps_mode passthrough`, else frames before the seek point are dropped
/// and a later frame comes out), its luma plane raw, and a `showinfo` line.
const FRAME_ARGS: [&str; 11] =
    ["-map", "0:v:0", "-frames:v", "1", "-fps_mode", "passthrough", "-vf", "extractplanes=y,showinfo", "-f", "rawvideo", "-"];

/// The luma plane of a frame at `at_us`: the keyframe at or before it, or
/// with `exact` the frame at that time (decoded on from the keyframe).
///
/// The plane is taken as decoded (`extractplanes=y`, raw output), without
/// ffmpeg's pixel-format conversion: decoders give the same pixels in every
/// ffmpeg version, the conversion code does not. Frame size and format come
/// from the `showinfo` line. Deeper than 8 bits is cut to the top 8 bits.
pub fn frame_at(path: &Path, at_us: i64, exact: bool) -> Result<Image, String> {
    let at = seconds(at_us);
    let mut input = vec!["-ss", &at, "-i"];
    if !exact {
        input.insert(0, "-noaccurate_seek");
    }
    let mut args: Vec<std::ffi::OsString> = input.iter().map(|a| a.into()).collect();
    args.push(path.as_os_str().to_owned());
    run_frame(&args).ok_or_else(|| format!("video: no frame at {at}s"))
}

/// Runs ffmpeg with `input` (options and `-i` source) and [`FRAME_ARGS`].
fn run_frame<A: AsRef<std::ffi::OsStr>>(input: &[A]) -> Option<Image> {
    run_frame_with(input, "extractplanes=y,showinfo").map(|g| g.0)
}

/// As [`run_frame`] with another filter chain (ending in `showinfo`); also
/// returns the frame's time in microseconds when showinfo gives it.
fn run_frame_with<A: AsRef<std::ffi::OsStr>>(
    input: &[A],
    filter: &str,
) -> Option<(Image, Option<i64>)> {
    let mut tail: Vec<&str> = FRAME_ARGS.to_vec();
    tail[7] = filter;
    let out = Command::new(ffmpeg())
        .args(["-hide_banner", "-nostats", "-v", "info", "-nostdin"])
        .args(input)
        .args(tail)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let info = String::from_utf8_lossy(&out.stderr);
    let img = luma_from_raw(&out.stdout, &info)?;
    Some((img, frame_time_from_info(&info)))
}

/// The first frame's time from showinfo: "config in time_base: 1/90000" and
/// "pts: 172800", in microseconds (rounded down).
pub fn frame_time_from_info(info: &str) -> Option<i64> {
    let tb = info.lines().find_map(|l| {
        let i = l.find("config in time_base: ")? + "config in time_base: ".len();
        let (n, d) = l[i..].split(',').next()?.trim().split_once('/')?;
        Some((n.parse::<i128>().ok()?, d.parse::<i128>().ok()?))
    })?;
    let line = info
        .lines()
        .find(|l| l.contains("showinfo") && l.contains(" pts:") && l.contains(" fmt:"))?;
    let i = line.find(" pts:")? + " pts:".len();
    let pts: i128 = line[i..].split_whitespace().next()?.parse().ok()?;
    if tb.1 <= 0 {
        return None;
    }
    Some((pts * tb.0 * 1_000_000).div_euclid(tb.1) as i64)
}

/// Builds the luma image from raw plane bytes and ffmpeg's `showinfo` line
/// for the first frame ("... fmt:gray10le ... s:1280x720 ... checksum:89ABCDEF ...").
/// The bytes must carry that checksum, so they are that frame.
pub fn luma_from_raw(raw: &[u8], info: &str) -> Option<Image> {
    let line = info.lines().find(|l| l.contains("showinfo") && l.contains(" fmt:") && l.contains(" s:"))?;
    let field = |name: &str| -> Option<&str> {
        let i = line.find(name)? + name.len();
        line[i..].split_whitespace().next()
    };
    let fmt = field(" fmt:")?;
    let (w, h) = field(" s:")?.split_once('x')?;
    let (w, h): (usize, usize) = (w.parse().ok()?, h.parse().ok()?);
    if w == 0 || h == 0 {
        return None;
    }
    let n = w * h;
    let size = if fmt == "gray" { n } else { 2 * n };
    let sum = u32::from_str_radix(field(" checksum:")?, 16).ok()?;
    if adler32(raw.get(..size)?) != sum {
        return None;
    }
    let pix: Vec<u8> = if fmt == "gray" {
        raw.get(..n)?.to_vec()
    } else {
        let depth: u32 = fmt.strip_prefix("gray")?.get(..2)?.parse().ok()?;
        if !(9..=16).contains(&depth) {
            return None;
        }
        let le = fmt.ends_with("le");
        raw.get(..2 * n)?
            .chunks_exact(2)
            .map(|c| {
                let v = if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) };
                (v >> (depth - 8)) as u8
            })
            .collect()
    };
    Some(Image::Gray(Plain { pix, stride: w, rect: Rect::wh(w as i32, h as i32) }))
}

/// Adler-32 as ffmpeg's `showinfo` prints it (started from 0, not 1).
fn adler32(d: &[u8]) -> u32 {
    let (mut a, mut b) = (0u32, 0u32);
    for c in d.chunks(5552) {
        for &x in c {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

pub fn rotations(img: &Image) -> [u64; 4] {
    let r1 = draw::rotate90(img);
    let r2 = draw::rotate90(&r1);
    let r3 = draw::rotate90(&r2);
    [perception_hash(img), perception_hash(&r1), perception_hash(&r2), perception_hash(&r3)]
}

/// Frame count, duration, frame size and the hashes of all [`FRAMES`] frames.
pub fn video_hashes(path: &Path) -> Result<VideoHashes, String> {
    let duration_us = duration_us(path)?;
    let times = frame_times(path)?;
    let n = times.pts_us.len();
    let mut v = VideoHashes { frame_count: n as i64, duration_us, ..Default::default() };
    for i in 0..FRAMES {
        let img = frame_k(path, &times, frame_index(n, i))?;
        if i == 0 {
            let b = img.bounds();
            v.width = b.dx();
            v.height = b.dy();
        }
        v.frames[i] = rotations(&img);
    }
    Ok(v)
}

/// Video files are recognised by extension; anything ffmpeg cannot read is
/// reported as ignored later.
pub fn is_video_ext(ext_lower: &[u8]) -> bool {
    VIDEO_EXTS.contains(&ext_lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_parsing_is_exact() {
        assert_eq!(parse_duration_us("60.095011\n"), Some(60_095_011));
        assert_eq!(parse_duration_us("61"), Some(61_000_000));
        assert_eq!(parse_duration_us("0.5"), Some(500_000));
        assert_eq!(parse_duration_us("1.1234567"), Some(1_123_456));
        assert_eq!(parse_duration_us("N/A"), None);
        assert_eq!(parse_duration_us(""), None);
        assert_eq!(parse_duration_us("-1.0"), None);
    }

    #[test]
    fn frame_picks() {
        assert_eq!(parse_time_us("-0.040000"), Some(-40_000));
        assert_eq!(parse_time_us("1.5"), Some(1_500_000));
        assert_eq!(parse_time_us("N/A"), None);
        let k: Vec<usize> = (0..FRAMES).map(|i| frame_index(100, i)).collect();
        assert_eq!(k, vec![5, 15, 25, 35, 45, 55, 65, 75, 85, 95]);
        assert_eq!(frame_index(7, 0), 0);
        assert_eq!(frame_index(7, 9), 6);
        let t = [0, 40_000, 80_000, 120_000];
        assert_eq!(cut_us(&t, 0), None);
        assert_eq!(cut_us(&t, 2), Some(60_000));
        assert_eq!(cut_us(&[-80_000, -40_000, 0], 1), Some(-60_000));
        assert_eq!(seconds_signed(-60_000), "-0.060000");
        let info = "[Parsed_showinfo_2 @ 0x1] config in time_base: 1/90000, frame_rate: 25/1\n\
                    [Parsed_showinfo_2 @ 0x1] n:   0 pts: 172800 pts_time:1.92 duration: 3600 fmt:gray s:2x1 checksum:0\n";
        assert_eq!(frame_time_from_info(info), Some(1_920_000));
        assert_eq!(frame_time_from_info("no info"), None);
    }

    #[test]
    fn frame_times_are_tenths_middles() {
        let t: Vec<i64> = (0..FRAMES).map(|i| frame_time_us(10_000_000, i)).collect();
        assert_eq!(t, vec![500_000, 1_500_000, 2_500_000, 3_500_000, 4_500_000, 5_500_000, 6_500_000, 7_500_000, 8_500_000, 9_500_000]);
        assert_eq!(seconds(1_500_000), "1.500000");
        assert_eq!(seconds(60_095_011), "60.095011");
    }

    #[test]
    fn luma_from_showinfo() {
        let info = "[Parsed_showinfo_1 @ 0x1] n:   0 pts: 0 pts_time:0 fmt:gray sar:1/1 s:2x1 i:P iskey:1 type:I checksum:00400030 plane_checksum:[00400030]\n";
        let img = luma_from_raw(b"\x10\x20", info).unwrap();
        assert_eq!((img.bounds().dx(), img.bounds().dy()), (2, 1));
        let info10 = "[Parsed_showinfo_1 @ 0x1] n:   0 fmt:gray10le cl:left sar:1/1 s:1x1 i:P iskey:1 type:I checksum:02010102\n";
        match luma_from_raw(&[0xff, 0x03], info10).unwrap() {
            Image::Gray(p) => assert_eq!(p.pix, vec![0xff]),
            _ => panic!("not gray"),
        }
        // other bytes than the frame showinfo saw, short data, no info
        assert!(luma_from_raw(b"\x10\x21", info).is_none());
        assert!(luma_from_raw(b"\x10", info).is_none());
        assert!(luma_from_raw(b"\x10\x20", "no info").is_none());
    }
}
