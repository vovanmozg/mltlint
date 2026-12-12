//! Scanner and comparator tests on the Go project's testdata/media files.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use mltlint::cache::Cache;
use mltlint::comparator::{build_indexes, classify, prefetch_md5, Level};
use mltlint::scanner::{FileInfo, Scanner};

fn fixture(name: &str) -> Vec<u8> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/e2e").join(format!("{name}.xor"));
    fs::read(p).unwrap().iter().map(|b| b ^ 0xA5).collect()
}

/// A fresh copy of testdata/media (plus a non-image file) in a temp dir.
fn media(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("mltlint-scan-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(d.join("sub")).unwrap();
    for (f, as_name) in [
        ("1.jpg", "1.jpg"),
        ("10.jpg", "10.jpg"),
        ("2_smaller.jpg", "2 smaller.jpg"),
        ("6_broken.jpg", "6 broken.jpg"),
        ("8_broken_phash.gif", "8 broken phash.gif"),
        ("9.png", "9.png"),
        ("dull.jpg", "dull.jpg"),
    ] {
        fs::write(d.join(as_name), fixture(f)).unwrap();
    }
    fs::write(d.join("7 broken.jpg"), b"").unwrap();
    fs::write(d.join("readme.txt"), b"not an image").unwrap();
    fs::write(d.join("sub/UPPER.JPG"), fixture("1.jpg")).unwrap();
    d
}

fn bytes(p: &Path) -> Vec<u8> {
    p.as_os_str().as_bytes().to_vec()
}

fn scanner(cache: Option<Cache>) -> Scanner {
    Scanner::new(cache, 2, false, Arc::new(AtomicBool::new(false)))
}

fn names(files: &[FileInfo]) -> Vec<String> {
    files.iter().map(|f| String::from_utf8_lossy(&f.relative_path).into_owned()).collect()
}

fn find<'a>(files: &'a mut [FileInfo], rel: &str) -> &'a mut FileInfo {
    files.iter_mut().find(|f| f.relative_path == rel.as_bytes()).unwrap()
}

fn find_ref<'a>(files: &'a [FileInfo], rel: &str) -> Option<&'a FileInfo> {
    files.iter().find(|f| f.relative_path == rel.as_bytes())
}

// Ported one to one from the Go project's internal/scanner/scanner_test.go.
// Each test is named after the requirement in docs/REQUIREMENTS.md.

#[test]
fn scan_skip_empty() {
    let d = media("skip-empty");
    let files = scanner(None).scan(&bytes(&d));
    assert!(!names(&files).contains(&"7 broken.jpg".to_string()));
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_skip() {
    let d = media("skip");
    let files = scanner(None).scan(&bytes(&d));
    // "6 broken.jpg" has a .jpg name but no image content.
    assert!(!names(&files).contains(&"6 broken.jpg".to_string()));
    assert!(!names(&files).contains(&"readme.txt".to_string()));
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_find() {
    let d = media("find-each");
    // One file of each supported extension, in any letter case.
    let png = fixture("9.png");
    let jpg = fixture("1.jpg");
    let gif = fixture("8_broken_phash.gif");
    // Files are recognised by their first bytes, so a bare BMP or WebP
    // signature is enough to be found.
    let bmp = b"BM\0\0\0\0".to_vec();
    let webp = b"RIFF\0\0\0\0WEBPVP8 \0\0\0\0".to_vec();
    let tiff = b"II*\0\x08\0\0\0".to_vec();
    for (name, data) in [
        ("a.jpeg", &jpg),
        ("b.JPG", &jpg),
        ("c.gif", &gif),
        ("d.Png", &png),
        ("e.bmp", &bmp),
        ("f.webp", &webp),
        ("g.tif", &tiff),
        ("h.tiff", &tiff),
    ] {
        fs::write(d.join(name), data).unwrap();
    }
    let files = scanner(None).scan(&bytes(&d));
    let n = names(&files);
    for want in ["1.jpg", "dull.jpg", "9.png", "a.jpeg", "b.JPG", "c.gif", "d.Png", "e.bmp", "f.webp"] {
        assert!(n.contains(&want.to_string()), "{want} not found in {n:?}");
    }
    // Known gap, the same as in Go: Go's content sniffer has no TIFF
    // signature, so .tif and .tiff files are skipped despite the extension.
    assert!(!n.contains(&"g.tif".to_string()) && !n.contains(&"h.tiff".to_string()));
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_meta() {
    let d = media("meta-each");
    let files = scanner(None).scan(&bytes(&d));
    let f = find_ref(&files, "1.jpg").unwrap();
    assert_eq!(f.size, 8359);
    let mtime = fs::metadata(d.join("1.jpg")).unwrap().modified().unwrap();
    assert_eq!(f.mtime, mtime.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64);
    assert_eq!(f.relative_path, b"1.jpg");
    assert_eq!(f.path, bytes(&d.join("1.jpg")));
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_dim() {
    let d = media("dim");
    let files = scanner(None).scan(&bytes(&d));
    let f = find_ref(&files, "1.jpg").unwrap();
    assert_eq!((f.width, f.height), (250, 250));
    let f = find_ref(&files, "10.jpg").unwrap();
    assert_eq!((f.width, f.height), (2480, 476));
    let f = find_ref(&files, "9.png").unwrap();
    assert_eq!((f.width, f.height), (545, 545));
    let _ = fs::remove_dir_all(d);

    // A JPEG whose header runs past the first 256 KiB read: Go's
    // image.DecodeConfig reads on, and so does the Rust version.
    let d = std::env::temp_dir().join(format!("mltlint-scan-{}-bighead", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    let jpg = fixture("1.jpg");
    let mut big = jpg[..2].to_vec(); // SOI
    for _ in 0..5 {
        big.extend_from_slice(&[0xFF, 0xEB, 0xFF, 0xFF]); // APP11, 65535 bytes
        big.extend(std::iter::repeat_n(0u8, 0xFFFD));
    }
    big.extend_from_slice(&jpg[2..]);
    assert!(big.len() > 300 * 1024);
    fs::write(d.join("big.jpg"), &big).unwrap();
    let files = scanner(None).scan(&bytes(&d));
    assert_eq!((files[0].width, files[0].height), (250, 250));
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_relpath() {
    let d = media("relpath");
    let files = scanner(None).scan(&bytes(&d));
    assert_eq!(find_ref(&files, "9.png").unwrap().relative_path, b"9.png");
    // Nested files keep the path from the scanned root.
    assert!(find_ref(&files, "sub/UPPER.JPG").is_some());
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_lazy_md5() {
    let d = media("lazy-md5");
    let files = scanner(None).scan(&bytes(&d));
    assert!(!files.is_empty());
    assert!(files.iter().all(|f| f.md5.is_empty()));
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_lazy_phash() {
    let d = media("lazy-phash");
    let files = scanner(None).scan(&bytes(&d));
    assert!(!files.is_empty());
    assert!(files.iter().all(|f| [f.phash, f.phash90, f.phash180, f.phash270] == [0; 4]));
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_md5() {
    let d = media("md5-each");
    let sc = scanner(None);
    let all = sc.scan(&bytes(&d));
    let mut two: Vec<FileInfo> = ["1.jpg", "dull.jpg"].iter().map(|n| find_ref(&all, n).unwrap().clone()).collect();
    sc.compute_md5(&mut two);
    assert_eq!(two[0].md5, "63f3c713a01010bbcafdfafa3d688566"); // md5sum of the file
    assert_eq!(two[0].md5, two[1].md5); // byte-identical files
    // A file larger than one read buffer (64 KiB).
    let mut big = vec![find_ref(&all, "9.png").unwrap().clone()];
    sc.compute_md5(&mut big);
    assert_eq!(big[0].md5, "b29ad8613d515af86fd41455373302ca");
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_phash() {
    let d = media("phash-each");
    let sc = scanner(None);
    let all = sc.scan(&bytes(&d));
    let mut one = vec![find_ref(&all, "1.jpg").unwrap().clone()];
    sc.compute_phash(&mut one);
    // The value the Go version computes; the rotations stay untouched.
    assert_eq!(one[0].phash, 0xeb93b692683a8d32);
    assert_eq!(one[0].phash90, 0);
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_phash_rot() {
    let d = media("phash-rot");
    let sc = scanner(None);
    let all = sc.scan(&bytes(&d));
    let mut f = vec![find_ref(&all, "10.jpg").unwrap().clone()]; // 2480x476, rotations differ
    sc.compute_phash_rotations(&mut f);
    let f = &f[0];
    assert!(f.phash != 0 && f.phash90 != 0 && f.phash180 != 0 && f.phash270 != 0);
    assert_ne!(f.phash, f.phash90);
    assert_ne!(f.phash, f.phash180);
    // 0° equals what plain compute_phash gives for the same file.
    let mut g = vec![find_ref(&all, "10.jpg").unwrap().clone()];
    sc.compute_phash(&mut g);
    assert_eq!(g[0].phash, f.phash);
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_phash_rot_cache() {
    let d = media("rot-cache");
    let c = Cache::open(&d.join("c.db")).unwrap();
    let sc = scanner(Some(c));
    let dir = d.join("one");
    fs::create_dir_all(&dir).unwrap();
    let dst = dir.join("10.jpg");
    fs::write(&dst, fixture("10.jpg")).unwrap();
    let mut files = sc.scan(&bytes(&dir));
    sc.compute_phash_rotations(&mut files);
    let f = files[0].clone();
    let want = [f.phash, f.phash90, f.phash180, f.phash270];
    let c = sc.cache().unwrap();
    for (suffix, h) in [("", want[0]), ("\0r90", want[1]), ("\0r180", want[2]), ("\0r270", want[3])] {
        let mut key = f.path.clone();
        key.extend_from_slice(suffix.as_bytes());
        assert_eq!(c.get(&key, f.mtime, f.size), Some(h), "key suffix {suffix:?}");
    }
    // With the source gone, a full cache hit still succeeds: no decode.
    fs::remove_file(&dst).unwrap();
    let mut g = vec![FileInfo { phash: 0, phash90: 0, phash180: 0, phash270: 0, ..f.clone() }];
    sc.compute_phash_rotations(&mut g);
    assert!(g[0].err.is_none());
    assert_eq!([g[0].phash, g[0].phash90, g[0].phash180, g[0].phash270], want);
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_phash_rot_cache_partial() {
    let d = media("rot-partial");
    let c = Cache::open(&d.join("c.db")).unwrap();
    let sc = scanner(Some(c));
    let dir = d.join("one");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("10.jpg"), fixture("10.jpg")).unwrap();
    let mut files = sc.scan(&bytes(&dir));
    let f = files[0].clone();
    // Seed only two of the four keys with bogus values.
    let c = sc.cache().unwrap();
    c.set(&f.path, f.mtime, f.size, 1).unwrap();
    let mut k90 = f.path.clone();
    k90.extend_from_slice(b"\0r90");
    c.set(&k90, f.mtime, f.size, 2).unwrap();
    sc.compute_phash_rotations(&mut files);
    let f = &files[0];
    assert!(f.err.is_none());
    assert_ne!(f.phash, 1);
    assert_ne!(f.phash90, 2);
    assert_ne!(f.phash180, 0);
    assert_ne!(f.phash270, 0);
    let _ = fs::remove_dir_all(d);
}

type Calls = Arc<Mutex<Vec<(usize, usize)>>>;

fn record(sc: &Scanner) -> Calls {
    let calls: Calls = Arc::default();
    let c2 = calls.clone();
    sc.set_progress(Some(Arc::new(move |done, total| c2.lock().unwrap().push((done, total)))));
    calls
}

#[test]
fn scan_progress() {
    let d = media("prog");
    let sc = scanner(None);
    let calls = record(&sc);
    let files = sc.scan(&bytes(&d));
    assert!(!files.is_empty());
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), files.len());
    for (i, c) in calls.iter().enumerate() {
        assert_eq!(*c, (i + 1, 0)); // done grows 1..N, total unknown
    }
    let _ = fs::remove_dir_all(d);
}

fn check_phash_progress(rot: bool) {
    let d = media(if rot { "prog-rot" } else { "prog-phash" });
    let sc = Scanner::new(None, 4, false, Arc::new(AtomicBool::new(false)));
    let mut files = sc.scan(&bytes(&d));
    assert!(!files.is_empty());
    let calls = record(&sc);
    if rot {
        sc.compute_phash_rotations(&mut files);
    } else {
        sc.compute_phash(&mut files);
    }
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), files.len());
    assert_eq!(calls.iter().map(|c| c.0).max(), Some(files.len()));
    assert!(calls.iter().all(|c| c.1 == files.len()));
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_progress_phash() {
    check_phash_progress(false);
}

#[test]
fn scan_progress_phash_rot() {
    check_phash_progress(true);
}

// Further checks written for the Rust port.

#[test]
fn finds_images_in_lexical_order_and_skips_others() {
    let d = media("find");
    let files = scanner(None).scan(&bytes(&d));
    // Empty file, a text file named .jpg and a .txt file are skipped.
    assert_eq!(names(&files), ["1.jpg", "10.jpg", "2 smaller.jpg", "8 broken phash.gif", "9.png", "dull.jpg", "sub/UPPER.JPG"]);
    let _ = fs::remove_dir_all(d);
}

/// What the pipeline in main.rs produces, with or without the MD5 prefetch
/// and the per-run memo: matches and every file's hashes and errors.
type Matches = Vec<Option<(usize, Level, u32)>>;
type Hashes = Vec<(String, u64, Option<String>)>;

fn pipeline(d: &Path, prefetch: bool) -> (Matches, Hashes) {
    let sc = scanner(None);
    let mut origs = sc.scan(&bytes(d));
    sc.compute_phash_rotations(&mut origs);
    let ix = build_indexes(&origs);
    let mut unsorted = sc.scan(&bytes(d));
    sc.compute_phash(&mut unsorted);
    if prefetch {
        prefetch_md5(&mut unsorted, &mut origs, &ix, &sc);
    } else {
        for f in unsorted.iter_mut().chain(origs.iter_mut()) {
            f.md5_done = None;
            f.phash_done = None;
        }
    }
    let matches = unsorted
        .iter_mut()
        .map(|u| {
            if !prefetch {
                u.phash_done = None;
            }
            classify(u, &mut origs, &ix, &sc, 5).map(|m| (m.original, m.level, m.distance))
        })
        .collect();
    let files = origs.iter().chain(&unsorted).map(|f| (f.md5.clone(), f.phash, f.err.clone())).collect();
    (matches, files)
}

#[test]
fn md5_prefetch_and_memo_change_nothing() {
    let d = media("prefetch");
    let one = fixture("1.jpg");
    fs::write(d.join("cut.jpg"), &one[..one.len() / 2]).unwrap();
    let with = pipeline(&d, true);
    assert_eq!(with, pipeline(&d, false));
    // Something was matched by MD5, and a broken file kept its error.
    assert!(with.1.iter().any(|f| !f.0.is_empty()));
    assert!(with.1.iter().any(|f| f.2.is_some()));
    let _ = fs::remove_dir_all(d);
}

#[test]
fn md5_fast_path_and_phash_match() {
    let d = media("cmp");
    let sc = scanner(None);
    let mut all = sc.scan(&bytes(&d));
    let mut origs: Vec<FileInfo> = all.iter().filter(|f| f.relative_path == b"1.jpg" || f.relative_path == b"10.jpg").cloned().collect();
    sc.compute_phash_rotations(&mut origs);
    let ix = build_indexes(&origs);

    // Byte-identical: found through MD5.
    let mut dull = find(&mut all, "dull.jpg").clone();
    let m = classify(&mut dull, &mut origs, &ix, &sc, 0).unwrap();
    assert_eq!((m.level, m.distance, m.score), (Level::Similar, 0, 1.0));
    assert_eq!(origs[m.original].relative_path, b"1.jpg");
    assert!(!dull.md5.is_empty());

    // Same picture, other bytes and size: found through the perceptual hash.
    let mut smaller = find(&mut all, "2 smaller.jpg").clone();
    let m = classify(&mut smaller, &mut origs, &ix, &sc, 0).unwrap();
    assert_eq!(m.level, Level::Similar);
    assert!(smaller.md5.is_empty());

    // Different picture: no match.
    let mut png = find(&mut all, "9.png").clone();
    assert!(classify(&mut png, &mut origs, &ix, &sc, 0).is_none());
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_sniff() {
    // What Go's http.DetectContentType calls "image/...".
    use mltlint::scanner::sniff_image;
    let cases: &[(&[u8], bool)] = &[
        (b"\x00\x00\x01\x00rest", true),
        (b"\x00\x00\x02\x00rest", true),
        (b"\x00\x00\x03\x00rest", false),
        (b"BMxx", true),
        (b"GIF87a..", true),
        (b"GIF89a..", true),
        (b"GIF88a..", false),
        (b"RIFF\x00\x00\x00\x00WEBPVP8 ", true),
        (b"RIFF\x00\x00\x00\x00WEBPXX", false),
        (b"RIFF\x00\x00\x00\x00WEBPV", false),
        (b"\x89PNG\r\n\x1a\nxx", true),
        (b"\x89PNG\r\n", false),
        (b"\xff\xd8\xff\xe0", true),
        (b"\xff\xd8\xfe", false),
        (b"II*\x00", false),
        (b"", false),
    ];
    for &(head, want) in cases {
        assert_eq!(sniff_image(head), want, "{head:?}");
    }
}

#[test]
fn scan_aborted() {
    // Once the run is aborted, files not yet hashed fail with Go's
    // "context canceled" instead of being hashed.
    let d = media("aborted");
    let abort = Arc::new(AtomicBool::new(false));
    let sc = Scanner::new(None, 2, false, abort.clone());
    let files = sc.scan(&bytes(&d));
    assert!(!files.is_empty());
    abort.store(true, Ordering::SeqCst);
    let mut f = files.clone();
    sc.compute_md5(&mut f);
    assert!(f.iter().all(|f| f.md5.is_empty() && f.err.as_deref() == Some("context canceled")));
    let mut f = files.clone();
    sc.compute_phash(&mut f);
    assert!(f.iter().all(|f| f.phash == 0 && f.err.as_deref() == Some("context canceled")));
    let mut files = files;
    sc.compute_phash_rotations(&mut files);
    assert!(files.iter().all(|f| f.phash == 0 && f.err.as_deref() == Some("context canceled")));
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_stops_when_aborted() {
    // The directory walk checks the abort flag before each entry, so Ctrl+C
    // stops a scan of a large tree instead of letting it run to the end.
    let d = media("walkabort");
    let abort = Arc::new(AtomicBool::new(true));
    let sc = Scanner::new(None, 2, false, abort);
    assert!(sc.scan(&bytes(&d)).is_empty());
    let _ = fs::remove_dir_all(d);
}

#[test]
fn phash_bad_palette() {
    // An 8-bit BMP whose pixel points past its 2-colour palette. Go panics
    // in image.Paletted.At and the whole run dies; here the file fails with
    // an error and is counted as ignored.
    let d = std::env::temp_dir().join(format!("mltlint-scan-{}-palette", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    // Rows are stored bottom-up. The bad index 7 sits at Pix offset 11 (last
    // pixel of the bottom row) or 4 (first pixel of the middle row), so a row
    // walk with a wrong stride misses one of them.
    let stored: [[[u8; 4]; 3]; 2] = [
        [[0, 0, 0, 7], [1, 0, 1, 0], [0, 1, 0, 1]],
        [[0, 0, 0, 1], [7, 0, 1, 0], [0, 1, 0, 1]],
    ];
    for (k, rows) in stored.iter().enumerate() {
        let pix: Vec<u8> = rows.concat();
        let (w, h) = (4u32, 3u32);
        let off = 14 + 40 + 8u32;
        let mut bmp = b"BM".to_vec();
        for v in [off + pix.len() as u32, 0, off] {
            bmp.extend_from_slice(&v.to_le_bytes());
        }
        for v in [40u32, w, h] {
            bmp.extend_from_slice(&v.to_le_bytes());
        }
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&8u16.to_le_bytes());
        for v in [0u32, pix.len() as u32, 2835, 2835, 2, 0] {
            bmp.extend_from_slice(&v.to_le_bytes());
        }
        bmp.extend_from_slice(&[0, 0, 0, 0, 255, 255, 255, 0]);
        bmp.extend_from_slice(&pix);
        let p = d.join(format!("bad{k}.bmp"));
        fs::write(&p, &bmp).unwrap();
        assert_eq!(mltlint::hash::file_phash(&p), Err("palette index out of range".to_string()), "bad{k}.bmp");
    }
    let _ = fs::remove_dir_all(d);
}

/// The e2e fixtures plus a JPEG whose size marker sits behind a 40 000-byte
/// APP1 segment, as large EXIF blocks do in camera photos.
fn read_set(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("mltlint-scan-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/e2e");
    for e in fs::read_dir(dir).unwrap() {
        let n = e.unwrap().file_name().into_string().unwrap();
        let plain = n.strip_suffix(".xor").unwrap();
        fs::write(d.join(plain), fixture(plain)).unwrap();
    }
    let small = fixture("small.jpg");
    let mut big = small[..2].to_vec();
    big.extend_from_slice(&[0xFF, 0xE1, 0x9C, 0x42]); // APP1, length 40002
    big.extend((0..40000u32).map(|i| (i * 7) as u8));
    big.extend_from_slice(&small[2..]);
    fs::write(d.join("big_exif.jpg"), big).unwrap();
    d
}

#[test]
fn scan_reads_like_go() {
    // Opens and bytes read per file while scanning, measured with the Go
    // version's own steps (http.DetectContentType on 512 bytes, then
    // image.DecodeConfig on the opened file, which reads through a 4 KB
    // bufio.Reader until the dimensions are found). Reading more than Go
    // makes the scan slow on hard disks.
    let go: [(&str, u64, u64, i32, i32); 14] = [
        ("1.jpg", 2, 4608, 250, 250),
        ("10.jpg", 2, 4608, 2480, 476),
        ("2_smaller.jpg", 2, 8704, 240, 240),
        ("6_broken.jpg", 1, 512, 0, 0),
        ("8_broken_phash.gif", 2, 2832, 299, 270),
        ("9.png", 2, 4608, 545, 545),
        ("big_exif.jpg", 2, 41472, 1240, 238),
        ("corner_alpha.png", 2, 802, 128, 128),
        ("dull.jpg", 2, 4608, 250, 250),
        ("ring_alpha.png", 2, 1344, 128, 128),
        ("ring_white.png", 2, 1313, 128, 128),
        ("rotated.jpg", 2, 4608, 476, 2480),
        ("small.jpg", 2, 4608, 1240, 238),
        ("truncated.jpg", 2, 4512, 2480, 476),
    ];
    let d = read_set("readgo");
    for (name, opens, read, w, h) in go {
        let sc = scanner(None);
        let files = sc.scan(&bytes(&d.join(name)));
        assert_eq!(sc.scan_io(), (opens, read), "{name}");
        if opens == 2 {
            assert_eq!((files[0].width, files[0].height), (w, h), "{name}");
        } else {
            assert!(files.is_empty(), "{name}");
        }
    }
    let _ = fs::remove_dir_all(d);
}

#[test]
fn scan_workers_keep_order() {
    // Reading files on several threads finds the same files, with the same
    // dimensions, in the same order as reading them one by one.
    let d = read_set("workers");
    fs::create_dir_all(d.join("sub/deeper")).unwrap();
    for i in 0..40 {
        fs::write(d.join(format!("sub/deeper/{i:02}.jpg")), fixture("1.jpg")).unwrap();
    }
    fs::write(d.join("sub/empty.jpg"), b"").unwrap();
    let one = scanner(None).scan(&bytes(&d));
    let key = |f: &FileInfo| (f.relative_path.clone(), f.size, f.width, f.height);
    for n in [2, 4, 16] {
        let mut sc = scanner(None);
        sc.set_scan_workers(n);
        let many = sc.scan(&bytes(&d));
        assert_eq!(many.iter().map(key).collect::<Vec<_>>(), one.iter().map(key).collect::<Vec<_>>(), "{n}");
    }
    assert_eq!(one.len(), 13 + 40);
    let _ = fs::remove_dir_all(d);
}

#[test]
fn header_prefixes_end_in_eof() {
    // The scan reads a header 4 KB at a time and reads on only while the
    // decoder says the data ended too early. So every cut of a file whose
    // header parses must either parse to the same dimensions or fail with
    // an error that says the data ended (Go's EOF errors, or the riff
    // reader's in WebP), once the cut is past the format's magic.
    let mut dirs = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")];
    dirs.push(dirs[0].join("e2e"));
    let mut checked = 0;
    for dir in dirs {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_none_or(|x| x != "xor") {
                continue;
            }
            let data: Vec<u8> = fs::read(&p).unwrap().iter().map(|b| b ^ 0xA5).collect();
            let Ok(full) = mltlint::goimage::decode_config(&data) else { continue };
            for cut in 0..data.len() {
                match mltlint::goimage::decode_config(&data[..cut]) {
                    Ok(d) => assert_eq!(d, full, "{} cut {cut}", p.display()),
                    // Under 16 bytes the format's magic may be cut too.
                    Err(e) => assert!(
                        cut < 16 || e.ends_with("EOF") || e.starts_with("riff: short chunk"),
                        "{} cut {cut}: {e}",
                        p.display()
                    ),
                }
            }
            checked += 1;
        }
    }
    assert!(checked >= 40, "{checked}");
}
