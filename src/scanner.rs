//! Walks directories and computes MD5 and perceptual hashes, in parallel.

use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, RwLock};

use md5::{Digest, Md5};

use crate::cache::Cache;
use crate::gopath;
use crate::hash;
use crate::video::{self, VideoHashes, FRAMES};

/// Extensions we consider candidates (compared lower-cased).
const SUPPORTED_EXTS: [&[u8]; 8] = [b".jpg", b".jpeg", b".png", b".gif", b".bmp", b".tif", b".tiff", b".webp"];

/// Rotation cache-key suffixes. NUL never occurs in a real path, so these keys
/// cannot collide with a real file's key.
const ROT_SUFFIX_90: &[u8] = b"\x00r90";
const ROT_SUFFIX_180: &[u8] = b"\x00r180";
const ROT_SUFFIX_270: &[u8] = b"\x00r270";

/// The error Go reports for work skipped after an interrupt.
pub const CANCELED: &str = "context canceled";

/// Metadata and lazily computed hashes of one media file.
#[derive(Debug, Clone, Default)]
pub struct FileInfo {
    pub path: Vec<u8>,
    pub relative_path: Vec<u8>,
    pub size: i64,
    pub mtime: i64,
    pub width: i32,
    pub height: i32,
    /// Empty until `compute_md5`.
    pub md5: String,
    /// 0° hash; zero until computed.
    pub phash: u64,
    pub phash90: u64,
    pub phash180: u64,
    pub phash270: u64,
    /// Per-file soft error.
    pub err: Option<String>,
    /// Results already computed in this run. Hashing the same file again
    /// gives the same result, so the second call reuses it.
    pub md5_done: Option<Result<String, String>>,
    pub phash_done: Option<Result<u64, String>>,
    /// A video (only found with `--video`); its hashes are in `video`.
    pub is_video: bool,
    pub video: Option<Box<VideoHashes>>,
}

pub type ProgressFn = Arc<dyn Fn(usize, usize) + Send + Sync>;

pub struct Scanner {
    cache: Option<Cache>,
    workers: usize,
    #[allow(dead_code)]
    debug: bool,
    abort: Arc<AtomicBool>,
    /// Called after each processed file. During `scan`, done is the number of
    /// files found so far and total is 0. During the hash phases, done counts
    /// finished files and total is the batch size; calls come from worker
    /// threads, possibly out of order.
    progress: RwLock<Option<ProgressFn>>,
    /// Threads that read files during `scan`.
    scan_workers: usize,
    scan_opens: AtomicU64,
    scan_bytes: AtomicU64,
    /// With `--video`: the first line of `ffmpeg -version`. Videos are then
    /// scanned, and their cache entries are tied to this ffmpeg build.
    video_tool: Option<String>,
}

/// A file found by the directory walk, before it is read.
struct Candidate {
    path: Vec<u8>,
    entry: Option<fs::DirEntry>,
    meta: Option<fs::Metadata>,
}


impl Scanner {
    pub fn new(cache: Option<Cache>, workers: i64, debug: bool, abort: Arc<AtomicBool>) -> Scanner {
        let workers = if workers <= 0 { 1 } else { workers as usize };
        Scanner {
            cache,
            workers,
            debug,
            abort,
            progress: RwLock::new(None),
            scan_workers: 1,
            scan_opens: AtomicU64::new(0),
            scan_bytes: AtomicU64::new(0),
            video_tool: None,
        }
    }

    /// Sets how many threads read files during `scan` (at least 1).
    pub fn set_scan_workers(&mut self, n: i64) {
        self.scan_workers = if n <= 0 { 1 } else { n as usize };
    }

    /// An image extension, or with `--video` a video extension.
    fn supported(&self, path: &[u8]) -> bool {
        let ext = gopath::to_lower(gopath::ext(path));
        SUPPORTED_EXTS.contains(&ext.as_slice()) || (self.video_tool.is_some() && video::is_video_ext(&ext))
    }

    pub fn set_progress(&self, f: Option<ProgressFn>) {
        *self.progress.write().unwrap() = f;
    }

    /// Turns on video scanning; `tool` is the first line of `ffmpeg -version`.
    pub fn set_video(&mut self, tool: Option<String>) {
        self.video_tool = tool;
    }

    /// The cache, if one was set.
    pub fn cache(&self) -> Option<&Cache> {
        self.cache.as_ref()
    }

    fn report_progress(&self, done: usize, total: usize) {
        if let Some(f) = self.progress.read().unwrap().as_ref() {
            f(done, total);
        }
    }

    fn aborted(&self) -> bool {
        self.abort.load(Ordering::SeqCst)
    }

    /// Walks `dir` in lexical order without following symlinks and returns
    /// every non-empty file with a supported extension whose content sniffs
    /// as an image. Unreadable entries are skipped. The directory walk runs
    /// in this thread; reading the files runs on `scan_workers` threads, and
    /// the result keeps the walk order.
    pub fn scan(&self, dir: &[u8]) -> Vec<FileInfo> {
        let Ok(meta) = fs::symlink_metadata(gopath::as_path(dir)) else {
            return Vec::new();
        };
        let n = self.scan_workers;
        let (tx, rx) = mpsc::channel::<(usize, Candidate)>();
        let rx = Mutex::new(rx);
        let count = AtomicUsize::new(0);
        let mut found: Vec<(usize, FileInfo)> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..n)
                .map(|_| {
                    s.spawn(|| {
                        let mut out = Vec::new();
                        loop {
                            let next = rx.lock().unwrap().recv();
                            let Ok((i, c)) = next else { break };
                            if self.aborted() {
                                continue;
                            }
                            if let Some(fi) = self.visit_file(dir, c) {
                                out.push((i, fi));
                                self.report_progress(count.fetch_add(1, Ordering::SeqCst) + 1, 0);
                            }
                        }
                        out
                    })
                })
                .collect();
            let mut next_index = 0;
            // Moves `tx` in, so the workers stop once the walk is done.
            let mut send = move |c: Candidate| {
                let _ = tx.send((next_index, c));
                next_index += 1;
            };
            if meta.is_dir() {
                self.walk_dir(dir, &mut send);
            } else if self.supported(dir) {
                send(Candidate { path: dir.to_vec(), entry: None, meta: Some(meta) });
            }
            drop(send);
            handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
        });
        found.sort_by_key(|(i, _)| *i);
        found.into_iter().map(|(_, f)| f).collect()
    }

    fn walk_dir(&self, path: &[u8], send: &mut impl FnMut(Candidate)) {
        let mut entries: Vec<(Vec<u8>, fs::DirEntry)> = match fs::read_dir(gopath::as_path(path)) {
            Ok(rd) => rd.filter_map(|e| e.ok()).map(|e| (e.file_name().as_bytes().to_vec(), e)).collect(),
            Err(_) => return,
        };
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, entry) in entries {
            if self.aborted() {
                return;
            }
            let child = gopath::join(path, &name);
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                self.walk_dir(&child, send);
            } else if self.supported(&child) {
                send(Candidate { path: child, entry: Some(entry), meta: None });
            }
        }
    }

    fn visit_file(&self, root: &[u8], c: Candidate) -> Option<FileInfo> {
        let meta = match c.meta {
            Some(m) => m,
            None => c.entry?.metadata().ok()?,
        };
        let ext = gopath::to_lower(gopath::ext(&c.path));
        let is_video = !SUPPORTED_EXTS.contains(&ext.as_slice());
        if is_video && (self.video_tool.is_none() || !video::is_video_ext(&ext)) {
            return None;
        }
        if meta.len() == 0 {
            return None;
        }
        let path = c.path;
        if !is_video && !self.is_image_content(&path).unwrap_or(false) {
            return None;
        }
        // A video's frame size is known once its frames are read.
        let (width, height) = if is_video { (0, 0) } else { self.read_dimensions(&path) };
        let rel = gopath::rel(root, &path).unwrap_or_else(|_| gopath::base(&path));
        Some(FileInfo {
            path,
            relative_path: rel,
            size: meta.len() as i64,
            mtime: meta.mtime(),
            width,
            height,
            is_video,
            ..Default::default()
        })
    }

    /// Files opened and bytes read by `scan` so far, for checking how much
    /// a scan reads from disk.
    pub fn scan_io(&self) -> (u64, u64) {
        (self.scan_opens.load(Ordering::SeqCst), self.scan_bytes.load(Ordering::SeqCst))
    }

    fn open_counted(&self, path: &[u8]) -> std::io::Result<fs::File> {
        let f = fs::File::open(gopath::as_path(path))?;
        self.scan_opens.fetch_add(1, Ordering::SeqCst);
        Ok(f)
    }

    fn read_counted(&self, f: &mut fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            match f.read(buf) {
                Ok(n) => {
                    self.scan_bytes.fetch_add(n as u64, Ordering::SeqCst);
                    return Ok(n);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Go's `http.DetectContentType(first 512 bytes)` starts with "image/".
    fn is_image_content(&self, path: &[u8]) -> std::io::Result<bool> {
        let mut f = self.open_counted(path)?;
        let mut buf = [0u8; 512];
        let n = self.read_counted(&mut f, &mut buf)?;
        Ok(sniff_image(&buf[..n]))
    }

    /// Image dimensions from the header, or (0, 0) when they cannot be read.
    /// Like Go's `image.DecodeConfig` over a 4 KB `bufio.Reader`, the file is
    /// read 4 KB at a time and only until the dimensions are found.
    fn read_dimensions(&self, path: &[u8]) -> (i32, i32) {
        const CHUNK: usize = 4096;
        let Ok(mut f) = self.open_counted(path) else {
            return (0, 0);
        };
        let mut head = Vec::new();
        let mut chunk = [0u8; CHUNK];
        loop {
            let n = match self.read_counted(&mut f, &mut chunk) {
                Ok(n) => n,
                Err(_) => return (0, 0),
            };
            head.extend_from_slice(&chunk[..n]);
            match crate::hash::guarded(|| crate::goimage::decode_config(&head)) {
                Ok(d) => return d,
                // The header goes on past what was read: read more. Under 16
                // bytes the format's magic may be cut too; Go's bufio fills
                // its buffer before looking at it, so read more there as well.
                Err(e) if n > 0 && (head.len() < 16 || short_input(&e)) => {}
                Err(_) => return (0, 0),
            }
        }
    }

    /// Runs `work` for every file on up to `workers` threads and stores the
    /// results back with `apply`. `work` sees the file before any result of
    /// this batch is applied.
    fn parallel<R: Send>(
        &self,
        files: &mut [FileInfo],
        with_progress: bool,
        work: impl Fn(&FileInfo) -> R + Sync,
        mut apply: impl FnMut(&mut FileInfo, R),
    ) {
        let total = files.len();
        if total == 0 {
            return;
        }
        let next = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        let n = self.workers.min(total);
        let results: Vec<Vec<(usize, R)>> = {
            let files_ro: &[FileInfo] = files;
            std::thread::scope(|s| {
                let handles: Vec<_> = (0..n)
                    .map(|_| {
                        s.spawn(|| {
                            let mut out = Vec::new();
                            loop {
                                let i = next.fetch_add(1, Ordering::SeqCst);
                                if i >= total {
                                    break;
                                }
                                out.push((i, work(&files_ro[i])));
                                if with_progress {
                                    self.report_progress(done.fetch_add(1, Ordering::SeqCst) + 1, total);
                                }
                            }
                            out
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            })
        };
        for (i, r) in results.into_iter().flatten() {
            apply(&mut files[i], r);
        }
    }

    /// Fills in `md5` for each file.
    pub fn compute_md5(&self, files: &mut [FileInfo]) {
        self.parallel(
            files,
            false,
            |fi| {
                if self.aborted() {
                    return Err(CANCELED.to_string());
                }
                if let Some(r) = &fi.md5_done {
                    return r.clone();
                }
                file_md5(&fi.path)
            },
            |fi, r| {
                if !matches!(&r, Err(e) if e == CANCELED) {
                    fi.md5_done = Some(r.clone());
                }
                match r {
                    Ok(h) => fi.md5 = h,
                    Err(e) => fi.err = Some(e),
                }
            },
        );
    }

    /// Computes MD5 for each file ahead of time, in parallel, and keeps it
    /// only as `md5_done`: the fields that callers see change when
    /// `compute_md5` is called for the file later.
    pub fn prefetch_md5(&self, files: &mut [FileInfo]) {
        self.parallel(
            files,
            false,
            |fi| {
                if self.aborted() {
                    return None;
                }
                Some(fi.md5_done.clone().unwrap_or_else(|| file_md5(&fi.path)))
            },
            |fi, r| {
                if r.is_some() {
                    fi.md5_done = r;
                }
            },
        );
    }

    /// Fills in the 0° hash for each file, consulting the cache first.
    pub fn compute_phash(&self, files: &mut [FileInfo]) {
        self.parallel(
            files,
            true,
            |fi| {
                if self.aborted() {
                    return Err(CANCELED.to_string());
                }
                if fi.is_video {
                    return self.video_hashes(fi).map(Hashed::Video);
                }
                if let Some(r) = &fi.phash_done {
                    return r.clone().map(|h| Hashed::Image([h, 0, 0, 0]));
                }
                if let Some(c) = &self.cache {
                    if let Some(h) = c.get(&fi.path, fi.mtime, fi.size) {
                        return Ok(Hashed::Image([h, 0, 0, 0]));
                    }
                }
                let h = hash::file_phash(gopath::as_path(&fi.path))?;
                if let Some(c) = &self.cache {
                    let _ = c.set(&fi.path, fi.mtime, fi.size, h);
                }
                Ok(Hashed::Image([h, 0, 0, 0]))
            },
            |fi, r| match r {
                Ok(Hashed::Image(h)) => {
                    fi.phash_done = Some(Ok(h[0]));
                    fi.phash = h[0];
                }
                Ok(Hashed::Video(v)) => set_video(fi, v),
                Err(e) => {
                    if e != CANCELED && !fi.is_video {
                        fi.phash_done = Some(Err(e.clone()));
                    }
                    fi.err = Some(e);
                }
            },
        );
    }

    /// Fills in all four rotation hashes for each file. Each file is decoded
    /// once; the cache is used only when it holds all four hashes.
    pub fn compute_phash_rotations(&self, files: &mut [FileInfo]) {
        self.parallel(
            files,
            true,
            |fi| {
                if self.aborted() {
                    return Err(CANCELED.to_string());
                }
                if fi.is_video {
                    return self.video_hashes(fi).map(Hashed::Video);
                }
                let keys = [
                    fi.path.clone(),
                    [&fi.path[..], ROT_SUFFIX_90].concat(),
                    [&fi.path[..], ROT_SUFFIX_180].concat(),
                    [&fi.path[..], ROT_SUFFIX_270].concat(),
                ];
                if let Some(c) = &self.cache {
                    let hit: Vec<u64> = keys.iter().filter_map(|k| c.get(k, fi.mtime, fi.size)).collect();
                    if hit.len() == 4 {
                        return Ok(Hashed::Image([hit[0], hit[1], hit[2], hit[3]]));
                    }
                }
                let hs = hash::file_phash_rotations(gopath::as_path(&fi.path))?;
                if let Some(c) = &self.cache {
                    let entries: Vec<(&[u8], i64, i64, u64)> =
                        keys.iter().zip(hs).map(|(k, h)| (&k[..], fi.mtime, fi.size, h)).collect();
                    let _ = c.set_many(&entries);
                }
                Ok(Hashed::Image(hs))
            },
            |fi, r| match r {
                Ok(Hashed::Video(v)) => set_video(fi, v),
                Ok(Hashed::Image(h)) => {
                    fi.phash = h[0];
                    fi.phash90 = h[1];
                    fi.phash180 = h[2];
                    fi.phash270 = h[3];
                }
                Err(e) => fi.err = Some(e),
            },
        );
    }
}

/// Result of hashing one file.
enum Hashed {
    /// The 0°, 90°, 180° and 270° hashes (only the first for `compute_phash`).
    Image([u64; 4]),
    Video(Box<VideoHashes>),
}

fn set_video(fi: &mut FileInfo, v: Box<VideoHashes>) {
    fi.width = v.width;
    fi.height = v.height;
    fi.phash = v.frames[0][0];
    fi.video = Some(v);
}

/// Cache keys for a video: `path NUL "v" NUL <ffmpeg version line> NUL <field>`.
/// Fields: "dur" (microseconds), "wh" (width << 32 | height) and "f<i>r<turn>"
/// for each frame hash. Tying them to the ffmpeg build means an upgraded
/// ffmpeg recomputes them instead of mixing hashes from two builds.
fn video_keys(path: &[u8], tool: &str) -> Vec<Vec<u8>> {
    let mut prefix = path.to_vec();
    prefix.extend_from_slice(b"\x00v\x00");
    prefix.extend_from_slice(tool.as_bytes());
    prefix.push(0);
    // "t" keys: frames at exact times (2.2.0); older keyframe hashes are not reused.
    let mut keys =
        vec![[&prefix[..], b"n"].concat(), [&prefix[..], b"dur"].concat(), [&prefix[..], b"wh"].concat()];
    for i in 0..FRAMES {
        for r in 0..4 {
            keys.push([&prefix[..], format!("t{i}r{r}").as_bytes()].concat());
        }
    }
    keys
}

impl Scanner {
    /// A video's frame count, duration, size and frame hashes, from the cache when it
    /// holds all of them.
    fn video_hashes(&self, fi: &FileInfo) -> Result<Box<VideoHashes>, String> {
        let tool = self.video_tool.as_deref().unwrap_or("");
        let keys = video_keys(&fi.path, tool);
        if let Some(c) = &self.cache {
            let hit: Vec<u64> = keys.iter().map_while(|k| c.get(k, fi.mtime, fi.size)).collect();
            if hit.len() == keys.len() {
                let mut v = VideoHashes {
                    frame_count: hit[0] as i64,
                    duration_us: hit[1] as i64,
                    width: (hit[2] >> 32) as i32,
                    height: hit[2] as u32 as i32,
                    ..Default::default()
                };
                for (n, h) in hit[3..].iter().enumerate() {
                    v.frames[n / 4][n % 4] = *h;
                }
                return Ok(Box::new(v));
            }
        }
        let v = video::video_hashes(gopath::as_path(&fi.path))?;
        if let Some(c) = &self.cache {
            let mut vals =
                vec![v.frame_count as u64, v.duration_us as u64, ((v.width as u32 as u64) << 32) | v.height as u32 as u64];
            vals.extend(v.frames.iter().flatten());
            let entries: Vec<(&[u8], i64, i64, u64)> =
                keys.iter().zip(vals).map(|(k, h)| (&k[..], fi.mtime, fi.size, h)).collect();
            let _ = c.set_many(&entries);
        }
        Ok(Box::new(v))
    }
}

/// Image signatures are the only ones that `http.DetectContentType` maps to
/// "image/", so checking them alone gives the same answer.
pub fn sniff_image(d: &[u8]) -> bool {
    d.starts_with(b"\x00\x00\x01\x00")
        || d.starts_with(b"\x00\x00\x02\x00")
        || d.starts_with(b"BM")
        || d.starts_with(b"GIF87a")
        || d.starts_with(b"GIF89a")
        || (d.len() >= 14 && &d[0..4] == b"RIFF" && &d[8..14] == b"WEBPVP")
        || d.starts_with(b"\x89PNG\x0D\x0A\x1A\x0A")
        || d.starts_with(b"\xFF\xD8\xFF")
}

/// Whether a header decoder failed only because its input ended early: Go's
/// io errors, and the riff reader's errors for the same case in WebP.
fn short_input(e: &str) -> bool {
    e.ends_with("EOF")
        || matches!(
            e,
            "riff: short chunk header"
                | "riff: short chunk data"
                | "riff: missing padding byte"
                | "riff: missing RIFF chunk header"
        )
}

fn file_md5(path: &[u8]) -> Result<String, String> {
    let mut f = fs::File::open(gopath::as_path(path)).map_err(|e| e.to_string())?;
    let mut h = Md5::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
