//! Matches unsorted files against the originals.

use std::collections::{BTreeMap, HashMap};

use crate::scanner::{FileInfo, Scanner};

/// Computes hashes on demand for [`classify`]. [`Scanner`] is the real one;
/// tests can pass a stub that computes nothing.
pub trait HashComputer {
    fn compute_md5(&self, files: &mut [FileInfo]);
    fn compute_phash(&self, files: &mut [FileInfo]);
    /// Computes MD5 ahead of time without changing what callers see.
    fn prefetch_md5(&self, _files: &mut [FileInfo]) {}
}

impl HashComputer for Scanner {
    fn compute_md5(&self, files: &mut [FileInfo]) {
        Scanner::compute_md5(self, files)
    }
    fn compute_phash(&self, files: &mut [FileInfo]) {
        Scanner::compute_phash(self, files)
    }
    fn prefetch_md5(&self, files: &mut [FileInfo]) {
        Scanner::prefetch_md5(self, files)
    }
}

/// Computes in parallel every MD5 that [`classify`] will need for `unsorted`:
/// each file whose size matches an original, and those originals. Results go
/// to `md5_done` only, so the output stays as if `classify` computed them.
pub fn prefetch_md5(unsorted: &mut [FileInfo], originals: &mut [FileInfo], ix: &Indexes, sc: &impl HashComputer) {
    let mut u_idx = Vec::new();
    let mut o_idx = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (i, f) in unsorted.iter().enumerate() {
        if let Some(c) = ix.by_size.get(&f.size).filter(|c| !c.is_empty()) {
            u_idx.push(i);
            if seen.insert(f.size) {
                o_idx.extend_from_slice(c);
            }
        }
    }
    let mut batch: Vec<FileInfo> =
        u_idx.iter().map(|&i| unsorted[i].clone()).chain(o_idx.iter().map(|&i| originals[i].clone())).collect();
    sc.prefetch_md5(&mut batch);
    let (bu, bo) = batch.split_at_mut(u_idx.len());
    for (&i, f) in u_idx.iter().zip(bu) {
        unsorted[i].md5_done = f.md5_done.take();
    }
    for (&i, f) in o_idx.iter().zip(bo) {
        originals[i].md5_done = f.md5_done.take();
    }
}

/// Hamming-distance cutoff when none is given: only exact matches count.
pub const DEFAULT_THRESHOLD: i64 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Similar,
    Doubtful,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Similar => "similar",
            Level::Doubtful => "doubtful",
        }
    }
}

/// Classification of one unsorted file. `original` indexes the originals.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    pub original: usize,
    pub level: Level,
    pub distance: u32,
    pub score: f64,
    /// Videos only: how many of the frames are within the threshold.
    pub frames: Option<u32>,
}

/// Lookup indexes over the originals (by position in the originals slice).
#[derive(Debug, Default)]
pub struct Indexes {
    pub by_size: HashMap<i64, Vec<usize>>,
    /// Ratio (as f64 bits) -> (rotation hash, original). Images only.
    pub by_ratio: HashMap<u64, Vec<(u64, usize)>>,
    /// Video frame count -> originals, in path order.
    pub videos_by_frames: BTreeMap<i64, Vec<usize>>,
}

/// A video matches an original when at least this many of its frames are
/// within the threshold of the original's frames at the same positions.
/// 8 of 10 lets one or two frames differ (a scene cut near a frame time),
/// while two shots of one person in one room still differ in 3+ frames.
pub const VIDEO_MIN_FRAMES: usize = 8;

/// Two videos' frame counts may differ by at most 1% of the larger one.
/// A re-encode often adds a frame or two at the end (1442 frames against
/// 1440); on a 60-frame clip 1% is less than a frame, so short clips must
/// still be equal.
pub fn video_lengths_match(a: i64, b: i64) -> bool {
    100 * (a - b).abs() <= a.max(b)
}

/// The frame counts that [`video_lengths_match`] accepts against `n`.
fn video_length_range(n: i64) -> std::ops::RangeInclusive<i64> {
    (n - n / 100)..=(n * 100 / 99)
}

/// width/height rounded to one decimal; 0 if either dimension is 0.
pub fn ratio(f: &FileInfo) -> f64 {
    if f.width == 0 || f.height == 0 {
        return 0.0;
    }
    (f.width as f64 / f.height as f64 * 10.0).round() / 10.0
}

/// The ratio after a 90°/270° turn, computed from the dimensions.
pub fn ratio_swapped(f: &FileInfo) -> f64 {
    if f.width == 0 || f.height == 0 {
        return 0.0;
    }
    (f.height as f64 / f.width as f64 * 10.0).round() / 10.0
}

fn key(r: f64) -> u64 {
    // Ratios are never negative or NaN, so bits compare like the values.
    r.to_bits()
}

/// Builds the indexes. Originals with an error are skipped; the rest are taken
/// in path order so ties go to the first path. The 0° hash is always indexed,
/// the other turns only when non-zero.
pub fn build_indexes(originals: &[FileInfo]) -> Indexes {
    let mut sorted: Vec<usize> = (0..originals.len()).filter(|&i| originals[i].err.is_none()).collect();
    sorted.sort_by(|&a, &b| originals[a].path.cmp(&originals[b].path));

    let mut ix = Indexes::default();
    for i in sorted {
        let o = &originals[i];
        ix.by_size.entry(o.size).or_default().push(i);
        if o.is_video {
            if let Some(v) = &o.video {
                ix.videos_by_frames.entry(v.frame_count).or_default().push(i);
            }
            continue;
        }
        let r = key(ratio(o));
        let rs = key(ratio_swapped(o));
        ix.by_ratio.entry(r).or_default().push((o.phash, i));
        if o.phash180 != 0 {
            ix.by_ratio.entry(r).or_default().push((o.phash180, i));
        }
        if o.phash90 != 0 {
            ix.by_ratio.entry(rs).or_default().push((o.phash90, i));
        }
        if o.phash270 != 0 {
            ix.by_ratio.entry(rs).or_default().push((o.phash270, i));
        }
    }
    ix
}

fn round_score(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Classifies one unsorted file: an identical file of the same size first
/// (by MD5), then the nearest perceptual hash among originals with the same
/// aspect ratio. Hashes are computed on demand through `sc`. A file whose
/// hash fails is not compared by hash.
pub fn classify(
    file: &mut FileInfo,
    originals: &mut [FileInfo],
    ix: &Indexes,
    sc: &impl HashComputer,
    threshold: i64,
) -> Option<Match> {
    let threshold = threshold.max(0);

    if let Some(cands) = ix.by_size.get(&file.size) {
        if !cands.is_empty() {
            sc.compute_md5(std::slice::from_mut(file));
            let mut cand_files: Vec<FileInfo> = cands.iter().map(|&i| originals[i].clone()).collect();
            sc.compute_md5(&mut cand_files);
            for (&i, c) in cands.iter().zip(cand_files) {
                originals[i].md5 = c.md5;
                originals[i].md5_done = c.md5_done;
                if c.err.is_some() {
                    originals[i].err = c.err;
                }
            }
            for &i in cands {
                let c = &originals[i];
                if !file.md5.is_empty() && !c.md5.is_empty() && file.md5 == c.md5 {
                    return Some(Match { original: i, level: Level::Similar, distance: 0, score: 1.0, frames: None });
                }
            }
        }
    }

    sc.compute_phash(std::slice::from_mut(file));
    // A file that could not be read or decoded has no real hash (it stays
    // 0), so it is not compared: it is counted as ignored and stays where it
    // is. Go compared it anyway, and hash 0 matched solid-colour originals.
    if file.err.is_some() {
        return None;
    }

    if file.is_video {
        return classify_video(file, originals, ix, threshold);
    }

    let cands = ix.by_ratio.get(&key(ratio(file)))?;
    let mut best: Option<(u32, usize)> = None;
    for &(h, i) in cands {
        let d = (file.phash ^ h).count_ones();
        if best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, i));
        }
    }
    let (d, i) = best?;
    if d == 0 {
        Some(Match { original: i, level: Level::Similar, distance: 0, score: 1.0, frames: None })
    } else if (d as i64) <= threshold {
        let score = round_score(1.0 - d as f64 / (threshold + 1) as f64);
        Some(Match { original: i, level: Level::Doubtful, distance: d, score, frames: None })
    } else {
        None
    }
}

/// The video rule: frame counts within 1% ([`video_lengths_match`]), same aspect ratio (or
/// the swapped one for a 90°/270° turn), and at least [`VIDEO_MIN_FRAMES`]
/// frames within `threshold`. The distance of a match is the largest of those
/// [`VIDEO_MIN_FRAMES`] smallest frame distances, so a "similar" video has
/// at least that many identical frame hashes.
fn classify_video(file: &FileInfo, originals: &[FileInfo], ix: &Indexes, threshold: i64) -> Option<Match> {
    let v = file.video.as_ref()?;
    let mut cands: Vec<usize> = ix
        .videos_by_frames
        .range(video_length_range(v.frame_count))
        .filter(|(&n, _)| video_lengths_match(n, v.frame_count))
        .flat_map(|(_, is)| is.iter().copied())
        .collect();
    cands.sort_by(|&a, &b| originals[a].path.cmp(&originals[b].path));
    let r = key(ratio(file));
    let mut best: Option<(u32, usize, [u32; crate::video::FRAMES])> = None;
    for i in cands {
        let o = &originals[i];
        let Some(ov) = &o.video else { continue };
        for turn in 0..4 {
            let want = if turn % 2 == 0 { key(ratio(o)) } else { key(ratio_swapped(o)) };
            if want != r {
                continue;
            }
            let mut d = [0u32; crate::video::FRAMES];
            for (n, dn) in d.iter_mut().enumerate() {
                *dn = (v.frames[n][0] ^ ov.frames[n][turn]).count_ones();
            }
            let mut sorted = d;
            sorted.sort_unstable();
            let dist = sorted[VIDEO_MIN_FRAMES - 1];
            if best.is_none_or(|(bd, _, _)| dist < bd) {
                best = Some((dist, i, d));
            }
        }
    }
    let (dist, i, d) = best?;
    let frames = Some(d.iter().filter(|&&x| x as i64 <= threshold).count() as u32);
    if dist == 0 {
        Some(Match { original: i, level: Level::Similar, distance: 0, score: 1.0, frames })
    } else if (dist as i64) <= threshold {
        let score = round_score(1.0 - dist as f64 / (threshold + 1) as f64);
        Some(Match { original: i, level: Level::Doubtful, distance: dist, score, frames })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fi(path: &str, size: i64, w: i32, h: i32, phash: u64) -> FileInfo {
        FileInfo { path: path.into(), relative_path: path.into(), size, width: w, height: h, phash, ..Default::default() }
    }

    // Ported from the Go project's internal/comparator/comparator_test.go;
    // named after the requirements in docs/REQUIREMENTS.md.

    /// Computes nothing: the test files carry their hashes already.
    struct Noop;

    impl HashComputer for Noop {
        fn compute_md5(&self, _: &mut [FileInfo]) {}
        fn compute_phash(&self, _: &mut [FileInfo]) {}
    }

    fn gfi(path: &str, md5: &str, phash: u64, w: i32, h: i32, size: i64) -> FileInfo {
        FileInfo { md5: md5.into(), ..fi(path, size, w, h, phash) }
    }

    fn rot(path: &str, hashes: [u64; 4], w: i32, h: i32, size: i64) -> FileInfo {
        FileInfo { phash90: hashes[1], phash180: hashes[2], phash270: hashes[3], ..fi(path, size, w, h, hashes[0]) }
    }

    /// Classifies `u` against `origs` and returns the match with the
    /// original's path.
    fn run(origs: Vec<FileInfo>, mut u: FileInfo, threshold: i64) -> Option<(Match, Vec<u8>)> {
        let mut origs = origs;
        let ix = build_indexes(&origs);
        classify(&mut u, &mut origs, &ix, &Noop, threshold).map(|m| {
            let p = origs[m.original].path.clone();
            (m, p)
        })
    }

    fn photo() -> FileInfo {
        gfi("/originals/photo.jpg", "aaa", 100, 250, 250, 8000)
    }

    /// Fails every file it hashes, as a broken image does.
    struct Broken;

    impl HashComputer for Broken {
        fn compute_md5(&self, _: &mut [FileInfo]) {}
        fn compute_phash(&self, files: &mut [FileInfo]) {
            for f in files {
                f.err = Some("gif: too much image data".into());
            }
        }
    }

    #[test]
    fn cmp_broken_not_compared() {
        // The broken file keeps hash 0, which would match a solid-black
        // original at distance 0. It must not match.
        let mut origs = vec![gfi("/originals/black.gif", "aaa", 0, 32, 32, 5904)];
        let ix = build_indexes(&origs);
        let mut u = gfi("/unsorted/beer.gif", "bbb", 0, 32, 32, 96645);
        assert!(classify(&mut u, &mut origs, &ix, &Broken, 4).is_none());
        // With the hash computed fine, the same pair matches.
        let mut u = gfi("/unsorted/black.gif", "bbb", 0, 32, 32, 96645);
        assert!(classify(&mut u, &mut origs, &ix, &Noop, 4).is_some());
    }

    #[test]
    fn cmp_empty() {
        let o = gfi("/originals/photo.jpg", "aaa", 100, 250, 250, 8000);
        let u = gfi("/unsorted/unique.png", "ddd", 999, 545, 545, 370000);
        assert!(run(vec![o], u, 2).is_none());
    }

    #[test]
    fn cmp_sim() {
        let o = gfi("/originals/photo.jpg", "bbb", 100, 250, 250, 18000);
        let u = gfi("/unsorted/smaller.jpg", "bbb2", 100, 240, 240, 18001); // other size: no MD5 path
        let (m, _) = run(vec![o], u, 2).unwrap();
        assert_eq!((m.level, m.distance), (Level::Similar, 0));
    }

    #[test]
    fn cmp_sim_md5() {
        let u = gfi("/unsorted/photo.jpg", "aaa", 200, 250, 250, 8000); // same MD5 and size, other phash
        let (m, _) = run(vec![photo()], u, 2).unwrap();
        assert_eq!((m.level, m.distance, m.score), (Level::Similar, 0, 1.0));
    }

    #[test]
    fn cmp_sim_md5_missing() {
        // An MD5 that could not be computed (empty) never matches, not even
        // another empty one; the far-off phash then rules the file out.
        for (um, om) in [("", ""), ("aaa", ""), ("", "aaa")] {
            let o = gfi("/originals/photo.jpg", om, 100, 250, 250, 8000);
            let u = gfi("/unsorted/photo.jpg", um, !100, 250, 250, 8000);
            assert!(run(vec![o], u, 2).is_none(), "{um:?} vs {om:?}");
        }
    }

    #[test]
    fn cmp_sim_nodup() {
        let u = gfi("/unsorted/photo.jpg", "aaa", 100, 250, 250, 8000);
        let (m, _) = run(vec![photo()], u, 2).unwrap();
        assert_eq!(m.level, Level::Similar); // not doubtful
    }

    #[test]
    fn cmp_doubt() {
        let u = gfi("/unsorted/edited.jpg", "ccc", 101, 250, 250, 9000); // distance 1
        let (m, _) = run(vec![photo()], u, 2).unwrap();
        assert_eq!(m.level, Level::Doubtful);
        assert!(m.distance <= 2);
    }

    #[test]
    fn cmp_doubt_ratio() {
        let u = gfi("/unsorted/wide.jpg", "eee", 101, 400, 200, 9000); // ratio 2.0 vs 1.0
        assert!(run(vec![photo()], u, 2).is_none());
        // Not even an identical hash matches across ratios.
        let u = gfi("/unsorted/wide.jpg", "eee", 100, 400, 200, 9000);
        assert!(run(vec![photo()], u, 10).is_none());
    }

    #[test]
    fn cmp_doubt_ratio_ok() {
        let u = gfi("/unsorted/bigger.jpg", "fff", 101, 500, 500, 12000); // ratio 1.0, distance 1
        let (m, _) = run(vec![photo()], u, 2).unwrap();
        assert_eq!(m.level, Level::Doubtful);
    }

    #[test]
    fn cmp_closest() {
        let o1 = gfi("/originals/a.jpg", "x", 100, 250, 250, 8000);
        let o2 = gfi("/originals/b.jpg", "y", 103, 250, 250, 9000); // hamming(100,103)=2
        let u = gfi("/unsorted/u.jpg", "z", 101, 250, 250, 10000); // 1 to a, 2 to b
        let (m, p) = run(vec![o1, o2], u, 2).unwrap();
        assert_eq!(p, b"/originals/a.jpg");
        assert_eq!(m.distance, 1);
        // Equal distance: the lower path wins, whatever the input order.
        let b = gfi("/originals/b.jpg", "x", 100, 250, 250, 9000);
        let a = gfi("/originals/a.jpg", "y", 100, 250, 250, 8000);
        let (_, p) = run(vec![b, a], gfi("/unsorted/u.jpg", "z", 101, 250, 250, 10000), 2).unwrap();
        assert_eq!(p, b"/originals/a.jpg");
    }

    #[test]
    fn cmp_rot() {
        let o = rot("/originals/o.jpg", [100, 200, 300, 400], 250, 250, 8000);
        let u = gfi("/unsorted/u.jpg", "zzz", 200, 250, 250, 8123); // o turned 90°
        let (m, p) = run(vec![o], u, 2).unwrap();
        assert_eq!(p, b"/originals/o.jpg");
        assert_eq!((m.level, m.distance), (Level::Similar, 0));
    }

    #[test]
    fn cmp_rot_ratio() {
        let o = rot("/originals/wide.jpg", [100, 500, 110, 510], 400, 200, 8000);
        let u = gfi("/unsorted/tall.jpg", "yyy", 500, 200, 400, 8200); // rotated copy, ratio 0.5
        let (m, p) = run(vec![o], u, 2).unwrap();
        assert_eq!(p, b"/originals/wide.jpg");
        assert_eq!((m.level, m.distance), (Level::Similar, 0));
    }

    #[test]
    fn cmp_rot_tie() {
        let a = rot("/originals/a.jpg", [700, 600, 701, 601], 250, 250, 8000);
        let b = rot("/originals/b.jpg", [600, 800, 610, 810], 250, 250, 9000);
        // u matches a through a's 90° hash and b through b's 0° hash, both at 0.
        let u = gfi("/unsorted/u.jpg", "ttt", 600, 250, 250, 10000);
        let (m, p) = run(vec![b, a], u, 2).unwrap(); // input order shuffled
        assert_eq!(p, b"/originals/a.jpg"); // lower path wins
        assert_eq!(m.distance, 0);
    }

    #[test]
    fn cmp_rot_noratio() {
        let o = rot("/originals/wide.jpg", [100, 500, 110, 510], 400, 200, 8000);
        let u = gfi("/unsorted/tall.jpg", "uuu", 999, 200, 400, 8200);
        assert!(run(vec![o], u, 2).is_none());
    }

    #[test]
    fn cmp_score() {
        // similar
        let (m, _) = run(vec![photo()], gfi("/unsorted/same.jpg", "aaa", 100, 250, 250, 8000), 2).unwrap();
        assert_eq!((m.score, m.distance), (1.0, 0));
        // doubtful, distance 1
        let (m, _) = run(vec![photo()], gfi("/unsorted/close.jpg", "bbb", 101, 250, 250, 9000), 2).unwrap();
        assert_eq!((m.score, m.distance), (0.67, 1));
        // doubtful, distance 2: 100 ^ 97 = 0b101
        let (m, _) = run(vec![photo()], gfi("/unsorted/far.jpg", "ccc", 97, 250, 250, 10000), 2).unwrap();
        assert_eq!((m.score, m.distance), (0.33, 2));
    }

    #[test]
    fn cmp_threshold_zero() {
        let (m, _) = run(vec![photo()], gfi("/unsorted/same.jpg", "bbb", 100, 240, 240, 8001), 0).unwrap();
        assert_eq!((m.level, m.distance), (Level::Similar, 0));
        assert!(run(vec![photo()], gfi("/unsorted/close.jpg", "ccc", 101, 250, 250, 9000), 0).is_none());
    }

    #[test]
    fn cmp_threshold_wide() {
        let (m, _) = run(vec![photo()], gfi("/unsorted/far.jpg", "ccc", 97, 250, 250, 10000), 5).unwrap();
        assert_eq!((m.level, m.distance, m.score), (Level::Doubtful, 2, 0.67)); // 1 - 2/6
    }

    #[test]
    fn ratio_values() {
        assert_eq!(ratio(&fi("a", 1, 1920, 1080, 0)), 1.8);
        assert_eq!(ratio(&fi("a", 1, 1080, 1920, 0)), 0.6);
        assert_eq!(ratio(&fi("a", 1, 100, 100, 0)), 1.0);
        assert_eq!(ratio_swapped(&fi("a", 1, 1920, 1080, 0)), 0.6);
        // An unknown side gives 0 for either ratio, not infinity.
        for (w, h) in [(0, 1080), (1920, 0)] {
            assert_eq!(ratio(&fi("a", 1, w, h, 0)), 0.0);
            assert_eq!(ratio_swapped(&fi("a", 1, w, h, 0)), 0.0);
        }
        assert_eq!(ratio(&fi("a", 1, 0, 100, 0)), 0.0);
        assert_eq!(ratio(&fi("a", 1, 100, 0, 0)), 0.0);
        assert_eq!(ratio_swapped(&fi("a", 1, 1920, 1080, 0)), 0.6);
    }

    #[test]
    fn video_length_tolerance() {
        assert!(video_lengths_match(1440, 1440));
        assert!(video_lengths_match(1442, 1440));
        assert!(video_lengths_match(1440, 1454));
        assert!(!video_lengths_match(1440, 1455));
        assert!(!video_lengths_match(1457, 1440));
        assert!(video_lengths_match(100, 101));
        assert!(!video_lengths_match(100, 102));
        assert!(!video_lengths_match(65, 66));
        for n in [1, 7, 65, 99, 100, 101, 199, 1440, 5880, 123_457] {
            let r = video_length_range(n);
            for m in (n - n / 50 - 2).max(0)..=(n + n / 50 + 2) {
                assert_eq!(video_lengths_match(n, m), r.contains(&m), "{n} {m}");
            }
        }
    }

    #[test]
    fn indexes_skip_errors_and_sort() {
        let mut b = fi("/b.jpg", 10, 100, 100, 1);
        let a = fi("/a.jpg", 10, 100, 100, 2);
        let mut e = fi("/e.jpg", 10, 100, 100, 3);
        e.err = Some("x".into());
        b.phash90 = 7;
        let origs = vec![b, a, e];
        let ix = build_indexes(&origs);
        assert_eq!(ix.by_size[&10], vec![1, 0]);
        assert_eq!(ix.by_ratio[&key(1.0)], vec![(2, 1), (1, 0), (7, 0)]);
    }

}
