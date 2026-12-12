//! End-to-end tests: run the built binary on fixture files.
//!
//! Fixtures are stored XOR-ed with 0xA5 (`*.xor`) so that tools which rewrite
//! image files in place leave them alone. Expected hashes were produced by the
//! Go version of mltlint.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_mltlint");

fn fixture(name: &str) -> Vec<u8> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/e2e").join(format!("{name}.xor"));
    fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())).iter().map(|b| b ^ 0xA5).collect()
}

struct Env {
    base: PathBuf,
}

impl Env {
    fn new(name: &str) -> Env {
        let base = std::env::temp_dir().join(format!("mltlint-e2e-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for d in ["originals", "unsorted", "output"] {
            fs::create_dir_all(base.join(d)).unwrap();
        }
        Env { base }
    }
    fn put(&self, dir: &str, fixture_name: &str, as_name: &str) {
        let p = self.base.join(dir).join(as_name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, fixture(fixture_name)).unwrap();
    }
    fn run(&self, extra: &[&str]) -> Output {
        self.run_env(extra, &[])
    }
    fn run_env(&self, extra: &[&str], env: &[(&str, &str)]) -> Output {
        let b = |d: &str| self.base.join(d).to_str().unwrap().to_string();
        let mut args = vec![
            format!("--originals={}", b("originals")),
            format!("--unsorted={}", b("unsorted")),
            format!("--dups={}", b("dups")),
            format!("--output={}", b("output")),
            format!("--cache={}", b("cache.db")),
        ];
        args.extend(extra.iter().map(|s| s.to_string()));
        Command::new(BIN).args(&args).envs(env.iter().copied()).output().unwrap()
    }
    fn json(&self) -> String {
        fs::read_to_string(self.base.join("output/mltlint.json")).unwrap()
    }
    fn sh(&self) -> String {
        fs::read_to_string(self.base.join("output/mltlint.sh")).unwrap()
    }
    fn footer(&self, key: &str) -> String {
        let j = self.json();
        let f = &j[j.rfind("\"aborted\"").unwrap()..];
        let i = f.find(&format!("\"{key}\": ")).unwrap() + key.len() + 4;
        f[i..].split([',', '\n']).next().unwrap().to_string()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn ok(o: &Output) {
    assert!(o.status.success(), "exit {:?}\n{}{}", o.status, String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
}

#[test]
fn e2e_basic_flow() {
    let e = Env::new("basic");
    e.put("originals", "1.jpg", "1.jpg");
    e.put("originals", "9.png", "9.png");
    e.put("unsorted", "dull.jpg", "dull.jpg");
    e.put("unsorted", "10.jpg", "10.jpg");
    let o = e.run(&[]);
    ok(&o);

    let j = e.json();
    assert!(j.starts_with("[\n  {\n    \"args\": \"mltlint --originals="));
    assert!(j.contains("\"type\": \"header\""));
    assert!(j.contains("\"checksum_type\": \"phash-dct64\""));
    assert!(j.contains("\"is_original\": true"));
    assert!(j.contains("\"is_original\": false"));
    assert!(j.contains("\"level\": \"similar\""));
    assert!(j.ends_with("    \"type\": \"footer\"\n  }\n]\n"));
    assert_eq!(e.footer("duplicates"), "1");
    assert_eq!(e.footer("duplicate_sets"), "1");
    assert_eq!(e.footer("total_files"), "4");
    assert_eq!(e.footer("aborted"), "false");
    // dull.jpg is byte-identical to 1.jpg, so both carry the same MD5.
    assert_eq!(j.matches("\"checksum\": \"").count(), 2);
    assert!(!j.contains("\"checksum\": \"\""));

    let sh = e.sh();
    assert!(sh.starts_with("#!/usr/bin/env bash\n"));
    assert!(sh.contains("move_cmd()"));
    let unsorted = e.base.join("unsorted/dull.jpg");
    let orig = e.base.join("originals/1.jpg");
    let dest = e.base.join("dups/similar/dull.jpg");
    assert!(sh.contains(&format!(
        "move_cmd '{}' '{}' '{}' # similar (dist=0)",
        unsorted.display(),
        orig.display(),
        dest.display()
    )));

    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.starts_with("# Duplicate(s):\n"));
    assert!(out.contains("Wrote a json file to: "));
    assert!(out.contains("Wrote a sh file to: "));
}

#[test]
fn e2e_empty_originals() {
    let e = Env::new("empty");
    e.put("unsorted", "1.jpg", "1.jpg");
    ok(&e.run(&[]));
    assert_eq!(e.footer("duplicates"), "0");
    assert_eq!(e.footer("duplicate_sets"), "0");
}

#[test]
fn e2e_rotated_duplicate() {
    // rotated.jpg is 10.jpg turned 90° and re-encoded by Go's image/jpeg.
    let e = Env::new("rot");
    e.put("originals", "10.jpg", "10.jpg");
    e.put("unsorted", "rotated.jpg", "rotated.jpg");
    ok(&e.run(&[]));
    assert_eq!(e.footer("duplicates"), "1");
    assert!(e.sh().contains("rotated.jpg' # similar (dist=0)"));
}

#[test]
fn e2e_downscaled_photo() {
    // small.jpg is 10.jpg scaled down and re-encoded by Go.
    let e = Env::new("resize");
    e.put("originals", "10.jpg", "10.jpg");
    e.put("unsorted", "small.jpg", "small.jpg");
    ok(&e.run(&[]));
    assert_eq!(e.footer("duplicates"), "1");
    assert!(e.sh().contains("small.jpg' # similar (dist=0)"));
}

#[test]
fn e2e_alpha_different_drawings() {
    let e = Env::new("alpha-diff");
    e.put("originals", "corner_alpha.png", "a.png");
    e.put("unsorted", "ring_alpha.png", "b.png");
    ok(&e.run(&[]));
    assert_eq!(e.footer("duplicates"), "0");
}

#[test]
fn e2e_alpha_identical_drawings() {
    let e = Env::new("alpha-same");
    e.put("originals", "ring_alpha.png", "a.png");
    e.put("unsorted", "ring_alpha.png", "b.png");
    ok(&e.run(&[]));
    assert_eq!(e.footer("duplicates"), "1");
}

#[test]
fn e2e_alpha_matches_white_background() {
    let e = Env::new("alpha-white");
    e.put("originals", "ring_alpha.png", "a.png");
    e.put("unsorted", "ring_white.png", "b.png");
    ok(&e.run(&[]));
    assert_eq!(e.footer("duplicates"), "1");
}

#[test]
fn threshold_gives_doubtful_match() {
    // The ring is 30 bits away from the nearest turn of the corner drawing.
    let e = Env::new("threshold");
    e.put("originals", "corner_alpha.png", "a.png");
    e.put("unsorted", "ring_alpha.png", "b.png");
    ok(&e.run(&["--threshold=29"]));
    assert_eq!(e.footer("duplicates"), "0");
    ok(&e.run(&["--threshold=30"]));
    let j = e.json();
    assert!(j.contains("\"level\": \"doubtful\""));
    assert!(j.contains("\"distance\": 30"));
    // 1 - 30/31, rounded to two places.
    assert!(j.contains("\"score\": 0.03"));
    assert!(j.contains("--threshold=30"));
    assert!(e.sh().contains("/dups/doubtful/b.png' # doubtful (dist=30)"));
}

#[test]
fn cli_exit_2() {
    let e = Env::new("broken");
    e.put("originals", "1.jpg", "1.jpg");
    e.put("unsorted", "truncated.jpg", "t.jpg");
    // Not an image by content: skipped, not counted.
    e.put("unsorted", "6_broken.jpg", "6.jpg");
    fs::write(e.base.join("unsorted/empty.jpg"), b"").unwrap();
    fs::write(e.base.join("unsorted/notes.txt"), b"hello").unwrap();
    let o = e.run(&[]);
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(e.footer("ignored_files"), "1");
    assert_eq!(e.footer("total_files"), "2");
}

#[test]
fn broken_unsorted_stays() {
    // An unsorted GIF that fails to decode ("gif: too much image data") has
    // no hash. It is counted as ignored and is not moved, even though its
    // empty hash 0 equals the hash of a solid-black original.
    let e = Env::new("brokenstays");
    // A 1x1 black 24-bit BMP: hash 0, aspect ratio 1.
    let mut bmp = b"BM".to_vec();
    bmp.extend_from_slice(&58u32.to_le_bytes());
    bmp.extend_from_slice(&[0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0]);
    bmp.extend_from_slice(&1i32.to_le_bytes());
    bmp.extend_from_slice(&1i32.to_le_bytes());
    bmp.extend_from_slice(&[1, 0, 24, 0]);
    bmp.extend_from_slice(&[0; 24]);
    bmp.extend_from_slice(&[0, 0, 0, 0]);
    fs::write(e.base.join("originals/black.bmp"), bmp).unwrap();
    let gif: Vec<u8> = fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gif_err_too_much.gif.xor"))
        .unwrap()
        .iter()
        .map(|b| b ^ 0xA5)
        .collect();
    fs::write(e.base.join("unsorted/broken.gif"), gif).unwrap();
    let o = e.run(&[]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr_of(&o));
    assert_eq!(e.footer("duplicates"), "0");
    assert_eq!(e.footer("ignored_files"), "1");
    assert!(!e.sh().contains("broken.gif"), "{}", e.sh());
}

#[test]
fn cache_is_reused() {
    let e = Env::new("cache");
    e.put("originals", "10.jpg", "10.jpg");
    e.put("unsorted", "rotated.jpg", "r.jpg");
    ok(&e.run(&[]));
    let first = e.sh();
    assert!(first.contains("r.jpg' # similar (dist=0)"));
    // Keep the original's JPEG header (so it is still found, with the same
    // size in pixels) but zero out the image data, keep the file size and
    // put the old mtime back. Only the cached hashes can still match it now.
    let orig = e.base.join("originals/10.jpg");
    let mtime = fs::metadata(&orig).unwrap().modified().unwrap();
    let mut data = fs::read(&orig).unwrap();
    data[2000..].fill(0);
    fs::write(&orig, data).unwrap();
    fs::File::options().write(true).open(&orig).unwrap().set_modified(mtime).unwrap();
    ok(&e.run(&[]));
    assert_eq!(e.sh(), first);
    // With a fresh cache the damaged file is decoded, fails, and is ignored.
    let o = e.run(&[&format!("--cache={}", e.base.join("fresh.db").display())]);
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(e.footer("duplicates"), "0");
    assert_eq!(e.footer("ignored_files"), "1");
}

#[test]
fn e2e_version() {
    // Go 2.0.1 printed "mltlint 2.0.1"; the Rust build is 3.1.0 and adds
    // "(rust, <branch> <commit>)"
    // so the binaries can be told apart.
    let o = Command::new(BIN).arg("--version").output().unwrap();
    ok(&o);
    let v = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(v.starts_with("mltlint 3.1.0 (rust") && v.ends_with(")\n"), "{v:?}");
    // --version wins over the required-flags check, even with other flags.
    let o = Command::new(BIN).args(["--version", "--workers=3"]).output().unwrap();
    ok(&o);
    assert_eq!(String::from_utf8_lossy(&o.stdout), v);
}

#[test]
fn cli_flags_req() {
    let o = Command::new(BIN).output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.starts_with("mltlint: --originals, --unsorted, and --dups are required\nUsage of "));
    assert!(err.contains("  -workers int\n    \tNumber of parallel workers (default "));
    // Any one of the three missing is the same error.
    let all = ["--originals=/o", "--unsorted=/u", "--dups=/d"];
    for skip in 0..3 {
        let args: Vec<&str> = all.iter().enumerate().filter(|(i, _)| *i != skip).map(|(_, a)| *a).collect();
        let o = Command::new(BIN).args(&args).output().unwrap();
        assert_eq!(o.status.code(), Some(1), "without {}", all[skip]);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains("are required\nUsage of "), "without {}: {err}", all[skip]);
    }
}

/// Perceptual hashes (0°, 90°, 180°, 270°) as the Go version computes them.
#[test]
fn hashes_match_go() {
    let dir = std::env::temp_dir().join(format!("mltlint-hash-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for (name, want) in [
        ("1.jpg", Some([0xeb93b692683a8d32u64, 0xa7d9f820db748097, 0xbe39e3383d90d898, 0xf273ad8a8e84551d])),
        ("10.jpg", Some([0xbf31c0cc3f338c8c, 0xe6249999cece8999, 0xea9995646a99d926, 0xb38ecc339b648c33])),
        ("2_smaller.jpg", Some([0xeb93b692683a8d32, 0xa7d9f820db748097, 0xbe39e3383d90d898, 0xf273ad8a8e84d519])),
        ("rotated.jpg", Some([0xe6249999cece8999, 0xea9995646a99d926, 0xb38ecc339b648c33, 0xbf31c0cc3f338c8c])),
        ("small.jpg", Some([0xbf31c0cc3f338c8c, 0xe6649999ccce8999, 0xea9995646a99d926, 0xb3cecc3399648c33])),
        ("9.png", Some([0xbec553c32463991e, 0xa720d9f6d69ce023, 0xeb4f066971c9cc94, 0xf28b8d5c8336b589])),
        ("corner_alpha.png", Some([0x9c1ce3e31ce1e31c, 0xe363639c9c986363, 0xc9b6b6494949b2b6, 0xb6c93636c93236c9])),
        ("ring_alpha.png", Some([0xe39c8c52926f6b8c, 0xbcc3d30d3230cbd3, 0xb626d8b8c7c53626, 0xe96986a7259a9e19])),
        ("ring_white.png", Some([0xe39c8c52926f6b8c, 0xbcc3d30d3230cbd3, 0xb626d8b8c7c53626, 0xe96986a7259a9e19])),
        ("8_broken_phash.gif", Some([0xb36f8dd8d1b0f030, 0xeb0e92ca25359cad, 0xe6c5d873861aa798, 0xbea4c760709fc907])),
        ("truncated.jpg", None),
        ("6_broken.jpg", None),
    ] {
        let p = dir.join(name);
        fs::write(&p, fixture(name)).unwrap();
        let got = mltlint::hash::file_phash_rotations(&p).ok();
        assert_eq!(got, want, "{name}");
    }
    let _ = fs::remove_dir_all(&dir);
}

// ---- Requirements of the CLI layer, written for the Rust port ----------------

fn stderr_of(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn stdout_of(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Many copies of a large photo, so that a run takes long enough to be
/// interrupted at a known point.
fn many(e: &Env, dir: &str, n: usize) {
    let data = fixture("10.jpg");
    for i in 0..n {
        let p = e.base.join(dir).join(format!("p{i:04}.jpg"));
        // Append a counter past the end of the image data so that every
        // file has its own MD5 but decodes the same.
        let mut d = data.clone();
        d.extend_from_slice(&(i as u32).to_le_bytes());
        fs::write(p, d).unwrap();
    }
}

/// Starts a run, waits until a line of stderr contains `when`, sends
/// `signal`, and returns the exit code and the whole stderr.
fn interrupt(e: &Env, when: &str, signal: i32) -> (Option<i32>, String) {
    interrupt_with(e, when, &[signal])
}

/// Sends `signals` once `when` shows on stderr. Several signals are sent
/// while the process is stopped, so all of them arrive together.
fn interrupt_with(e: &Env, when: &str, signals: &[i32]) -> (Option<i32>, String) {
    use std::io::{BufRead, BufReader};
    let b = |d: &str| e.base.join(d).to_str().unwrap().to_string();
    let mut child = Command::new(BIN)
        .args([
            format!("--originals={}", b("originals")),
            format!("--unsorted={}", b("unsorted")),
            format!("--dups={}", b("dups")),
            format!("--output={}", b("output")),
            format!("--cache={}", b("cache.db")),
            "--workers=1".to_string(),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = String::new();
    let mut sent = false;
    for line in BufReader::new(child.stderr.take().unwrap()).lines() {
        let line = line.unwrap();
        if !sent && line.contains(when) {
            let pid = child.id() as i32;
            unsafe {
                if signals.len() > 1 {
                    libc::kill(pid, libc::SIGSTOP);
                }
                for &s in signals {
                    libc::kill(pid, s);
                }
                if signals.len() > 1 {
                    libc::kill(pid, libc::SIGCONT);
                }
            }
            sent = true;
        }
        log.push_str(&line);
        log.push('\n');
    }
    assert!(sent, "never saw {when:?} in:\n{log}");
    (child.wait().unwrap().code(), log)
}

#[test]
fn cli_flags() {
    let e = Env::new("flags");
    e.put("originals", "1.jpg", "1.jpg");
    e.put("unsorted", "dull.jpg", "dull.jpg");
    let o = e.run(&["--workers=2", "--scan-workers=3", "--debug", "--threshold=2"]);
    ok(&o);
    assert_eq!(e.footer("duplicates"), "1");
    let j = e.json();
    let args = j[j.find("\"args\": \"").unwrap() + 9..].split('"').next().unwrap();
    assert!(args.ends_with(" --workers=2 --scan-workers=3 --threshold=2 --debug"), "{args}");
    // Every flag shows up in the usage text.
    let help = Command::new(BIN).arg("-h").output().unwrap();
    let usage = stderr_of(&help);
    for f in ["originals", "unsorted", "dups", "output", "cache", "workers", "scan-workers", "debug", "version", "threshold"] {
        assert!(usage.contains(&format!("\n  -{f}")), "-{f} missing from usage:\n{usage}");
    }
}

#[test]
fn cli_threshold_negative() {
    let e = Env::new("neg");
    let o = e.run(&["--threshold=-1"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(stderr_of(&o), "mltlint: --threshold must be >= 0\n");
}

#[test]
fn cli_pipeline() {
    let e = Env::new("pipeline");
    e.put("originals", "1.jpg", "1.jpg");
    e.put("unsorted", "dull.jpg", "dull.jpg");
    let o = e.run(&[]);
    ok(&o);
    let err = stderr_of(&o);
    let order = [
        "[phase 1/2] Scanning originals...",
        "[phase 1/2] originals: scanned 1, computing phash (4 rotations)...",
        "[phase 1/2] originals: indexed 1 files",
        "[phase 2/2] Scanning unsorted...",
        "[phase 2/2] unsorted: scanned 1, computing phash...",
    ];
    let mut at = 0;
    for line in order {
        let i = err[at..].find(line).unwrap_or_else(|| panic!("{line:?} missing or out of order in:\n{err}"));
        at += i + line.len();
    }
}

#[test]
fn cli_progress() {
    let e = Env::new("progress");
    e.put("originals", "1.jpg", "1.jpg");
    e.put("originals", "9.png", "9.png");
    e.put("unsorted", "dull.jpg", "dull.jpg");
    let o = e.run(&[]);
    ok(&o);
    // stderr is a pipe here, so each step ends with one plain final line.
    let err = stderr_of(&o);
    for line in [
        "[phase 1/2] originals: scanning: 2\n",
        "[phase 1/2] originals: phash: 2/2 (100%)\n",
        "[phase 2/2] unsorted: scanning: 1\n",
        "[phase 2/2] unsorted: phash: 1/1 (100%)\n",
    ] {
        assert!(err.contains(line), "{line:?} missing in:\n{err}");
    }
    assert!(!err.contains('\r'), "no in-place redraw without a TTY");
}

#[test]
fn cli_signal() {
    // SIGTERM is trapped the same way as SIGINT: the run stops cleanly and
    // still writes its report.
    let e = Env::new("sigterm");
    e.put("originals", "1.jpg", "1.jpg");
    many(&e, "unsorted", 300);
    let (code, log) = interrupt(&e, "unsorted: scanned", libc::SIGTERM);
    assert_eq!(code, Some(130), "{log}");
    assert_eq!(e.footer("aborted"), "true");
}

#[test]
fn cli_abort() {
    // Interrupted in phase 2: partial results are written, marked aborted.
    let e = Env::new("abort2");
    e.put("originals", "1.jpg", "1.jpg");
    many(&e, "unsorted", 300);
    let (code, log) = interrupt(&e, "unsorted: scanned", libc::SIGINT);
    assert_eq!(code, Some(130), "{log}");
    assert_eq!(e.footer("aborted"), "true");
    assert!(e.sh().starts_with("#!/usr/bin/env bash\n"));
}

#[test]
fn cli_abort_phase_1() {
    // Interrupted in phase 1 there is nothing to report yet.
    let e = Env::new("abort1");
    many(&e, "originals", 300);
    e.put("unsorted", "1.jpg", "1.jpg");
    let (code, log) = interrupt(&e, "originals: scanned", libc::SIGINT);
    assert_eq!(code, Some(130), "{log}");
    assert!(log.ends_with("mltlint: interrupted during phase 1\n"), "{log}");
    assert!(!e.base.join("output/mltlint.json").exists());
}

#[test]
fn cli_signal_twice() {
    // A second signal while the first is being handled exits at once: no
    // report is written.
    let e = Env::new("sigtwice");
    e.put("originals", "1.jpg", "1.jpg");
    many(&e, "unsorted", 300);
    let (code, log) = interrupt_with(&e, "unsorted: scanned", &[libc::SIGINT, libc::SIGTERM]);
    assert_eq!(code, Some(130), "{log}");
    assert!(!e.base.join("output/mltlint.json").exists(), "{log}");
}

#[test]
fn cli_exit_1() {
    // A fatal error: the output directory cannot be created under a file.
    let e = Env::new("exit1");
    e.put("originals", "1.jpg", "1.jpg");
    fs::write(e.base.join("file"), b"x").unwrap();
    let out = format!("--output={}", e.base.join("file/out").display());
    let o = e.run(&[&out]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr_of(&o).contains("mltlint: create output dir: mkdir "), "{}", stderr_of(&o));
}

#[test]
fn cli_cache_xdg() {
    let e = Env::new("xdg");
    e.put("originals", "1.jpg", "1.jpg");
    let b = |d: &str| e.base.join(d).to_str().unwrap().to_string();
    let args = [
        format!("--originals={}", b("originals")),
        format!("--unsorted={}", b("unsorted")),
        format!("--dups={}", b("dups")),
        format!("--output={}", b("output")),
    ];
    // XDG_CACHE_HOME set: the cache goes there.
    let o = Command::new(BIN).args(&args).env("XDG_CACHE_HOME", b("xdg")).output().unwrap();
    ok(&o);
    assert!(e.base.join("xdg/mltlint/cache.db").exists());
    // Not set: ~/.cache, the same file as Go's.
    let o = Command::new(BIN).args(&args).env_remove("XDG_CACHE_HOME").env("HOME", b("home")).output().unwrap();
    ok(&o);
    assert!(e.base.join("home/.cache/mltlint/cache.db").exists());
}

#[test]
fn out_atomic() {
    let e = Env::new("atomic");
    e.put("originals", "1.jpg", "1.jpg");
    e.put("unsorted", "dull.jpg", "dull.jpg");
    // Old reports, each with a second hard link. Writing in place would
    // change the linked file too; a temp file renamed over the name leaves
    // it alone.
    for f in ["mltlint.json", "mltlint.sh"] {
        fs::write(e.base.join("output").join(f), b"old").unwrap();
        fs::hard_link(e.base.join("output").join(f), e.base.join(format!("{f}.link"))).unwrap();
    }
    ok(&e.run(&[]));
    for f in ["mltlint.json", "mltlint.sh"] {
        assert_eq!(fs::read(e.base.join(format!("{f}.link"))).unwrap(), b"old");
        assert_ne!(fs::read(e.base.join("output").join(f)).unwrap(), b"old");
    }
    // No temp files are left behind.
    let mut names: Vec<String> = fs::read_dir(e.base.join("output")).unwrap().map(|d| d.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["mltlint.json", "mltlint.sh"]);
}

#[test]
fn out_con_paths() {
    let e = Env::new("paths");
    e.put("originals", "1.jpg", "1.jpg");
    e.put("unsorted", "dull.jpg", "dull.jpg");
    let o = e.run(&[]);
    ok(&o);
    let out = stdout_of(&o);
    let tail = format!(
        "Wrote a json file to: {}\nWrote a sh file to: {}\n",
        e.base.join("output/mltlint.json").display(),
        e.base.join("output/mltlint.sh").display()
    );
    assert!(out.ends_with(&tail), "{out}");
    // The paths come after the summary lines.
    assert!(out.find("Scanning took in total").unwrap() < out.find("Wrote a json file").unwrap());
}

/// The default worker count printed by `-h`.
fn default_workers() -> i64 {
    let o = Command::new(BIN).arg("-h").output().unwrap();
    let u = String::from_utf8(o.stderr).unwrap();
    let tail = &u[u.find("Number of parallel workers (default ").unwrap() + 36..];
    tail[..tail.find(')').unwrap()].parse().unwrap()
}

#[test]
fn cli_workers_default() {
    // Like Go's runtime.NumCPU: on Linux, the CPUs this process may run on.
    #[cfg(target_os = "linux")]
    let n = unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        assert_eq!(libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set), 0);
        libc::CPU_COUNT(&set) as i64
    };
    // On macOS, sysctl hw.ncpu.
    #[cfg(target_os = "macos")]
    let n = {
        let o = Command::new("sysctl").args(["-n", "hw.ncpu"]).output().unwrap();
        String::from_utf8(o.stdout).unwrap().trim().parse::<i64>().unwrap()
    };
    assert_eq!(default_workers(), n);
}

#[test]
fn out_json_args() {
    // The header repeats the command line, leaving out flags at their
    // defaults and the cache path, like Go.
    let e = Env::new("args");
    e.put("originals", "1.jpg", "1.jpg");
    e.put("unsorted", "dull.jpg", "dull.jpg");
    let b = |d: &str| e.base.join(d).to_str().unwrap().to_string();
    let n = default_workers();
    let head = format!("mltlint --originals={} --unsorted={} --dups={}", b("originals"), b("unsorted"), b("dups"));
    let args_of = |j: String| j[j.find("\"args\": \"").unwrap() + 9..].split('"').next().unwrap().to_string();

    ok(&e.run(&[&format!("--workers={}", n + 1), "--threshold=3", "--debug"]));
    assert_eq!(args_of(e.json()), format!("{head} --output={} --workers={} --threshold=3 --debug", b("output"), n + 1));

    ok(&e.run(&[&format!("--workers={n}")]));
    assert_eq!(args_of(e.json()), format!("{head} --output={}", b("output")));

    // With the default output "." the flag is left out too.
    let o = Command::new(BIN)
        .current_dir(e.base.join("output"))
        .args([
            format!("--originals={}", b("originals")),
            format!("--unsorted={}", b("unsorted")),
            format!("--dups={}", b("dups")),
            format!("--cache={}", b("cache.db")),
        ])
        .output()
        .unwrap();
    ok(&o);
    assert_eq!(args_of(e.json()), head);
}

#[test]
fn out_json_cwd() {
    // Like Go's os.Getwd: $PWD when it names the current directory (even
    // through a symlink), the real path otherwise.
    let e = Env::new("cwd");
    e.put("originals", "1.jpg", "1.jpg");
    e.put("unsorted", "dull.jpg", "dull.jpg");
    let b = |d: &str| e.base.join(d).to_str().unwrap().to_string();
    std::os::unix::fs::symlink(e.base.join("output"), e.base.join("link")).unwrap();
    let cwd_with = |pwd: &str| {
        let o = Command::new(BIN)
            .current_dir(e.base.join("output"))
            .env("PWD", pwd)
            .args([
                format!("--originals={}", b("originals")),
                format!("--unsorted={}", b("unsorted")),
                format!("--dups={}", b("dups")),
                format!("--cache={}", b("cache.db")),
            ])
            .output()
            .unwrap();
        ok(&o);
        let j = e.json();
        j[j.find("\"cwd\": \"").unwrap() + 8..].split('"').next().unwrap().to_string()
    };
    assert_eq!(cwd_with(&b("link")), b("link"));
    assert_eq!(cwd_with(&b("output")), b("output"));
    assert_eq!(cwd_with(&b("originals")), b("output"));
    assert_eq!(cwd_with("output"), b("output"));
}

#[test]
fn cli_progress_tty() {
    // With a terminal on stderr each progress line is redrawn in place.
    let e = Env::new("progress-tty");
    e.put("originals", "1.jpg", "1.jpg");
    e.put("originals", "9.png", "9.png");
    e.put("unsorted", "dull.jpg", "dull.jpg");
    let (master, slave) = unsafe {
        let (mut m, mut s) = (0, 0);
        assert_eq!(libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), 0);
        use std::os::fd::FromRawFd;
        (std::fs::File::from_raw_fd(m), std::os::fd::OwnedFd::from_raw_fd(s))
    };
    let b = |d: &str| e.base.join(d).to_str().unwrap().to_string();
    let mut child = Command::new(BIN)
        .args([
            format!("--originals={}", b("originals")),
            format!("--unsorted={}", b("unsorted")),
            format!("--dups={}", b("dups")),
            format!("--output={}", b("output")),
            format!("--cache={}", b("cache.db")),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(slave))
        .spawn()
        .unwrap();
    // Read until the child closes the terminal (EIO), so it never blocks.
    let mut out = Vec::new();
    let mut master = master;
    let mut buf = [0u8; 4096];
    loop {
        match std::io::Read::read(&mut master, &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(k) => out.extend_from_slice(&buf[..k]),
        }
    }
    assert!(child.wait().unwrap().success());
    let err = String::from_utf8(out).unwrap();
    for line in ["\r[phase 1/2] originals: phash: 2/2 (100%)\r\n", "\r[phase 2/2] unsorted: phash: 1/1 (100%)\r\n"] {
        assert!(err.contains(line), "{line:?} missing in:\n{err:?}");
    }
}

#[test]
fn out_json_inode() {
    // Each file record carries the file's inode and device, as stat(2) gives
    // them (Go's syscall.Stat_t).
    use std::os::unix::fs::MetadataExt;
    let e = Env::new("inode");
    e.put("originals", "1.jpg", "1.jpg");
    e.put("unsorted", "dull.jpg", "dull.jpg");
    ok(&e.run(&[]));
    let j: serde_json::Value = serde_json::from_str(&e.json()).unwrap();
    let recs: Vec<&serde_json::Value> = j.as_array().unwrap().iter().filter(|r| r["type"] == "duplicate_file").collect();
    assert_eq!(recs.len(), 2);
    for r in recs {
        let m = fs::metadata(r["path"].as_str().unwrap()).unwrap();
        assert_eq!(r["inode"].as_u64(), Some(m.ino()), "{r}");
        assert_eq!(r["disk_id"].as_u64(), Some(m.dev()), "{r}");
    }
}

// ---- videos (--video) ----

/// Video tests need ffmpeg and ffprobe; without them they are skipped.
fn have_ffmpeg() -> bool {
    let ok = ["ffmpeg", "ffprobe"]
        .iter()
        .all(|p| Command::new(p).arg("-version").output().map(|o| o.status.success()).unwrap_or(false));
    if !ok {
        eprintln!("skipped: ffmpeg/ffprobe not found");
    }
    ok
}

/// The JSON record whose path ends with `/name` (records are objects at
/// the top level of the array, closed by "\n  }").
fn record<'a>(j: &'a str, name: &str) -> Option<&'a str> {
    let i = j.find(&format!("/{name}\""))?;
    let start = j[..i].rfind("\n  {")?;
    let end = i + j[i..].find("\n  }")?;
    Some(&j[start..end])
}

#[test]
fn video_off_by_default() {
    // Without --video, videos are not read and ffmpeg is never run.
    let e = Env::new("video_off");
    e.put("originals", "v_orig.mp4", "a.mp4");
    e.put("unsorted", "v_orig.mp4", "b.mp4");
    let o = e.run_env(&[], &[("MLTLINT_FFMPEG", "/nonexistent/ffmpeg"), ("MLTLINT_FFPROBE", "/nonexistent/ffprobe")]);
    ok(&o);
    assert_eq!(e.footer("duplicates"), "0");
    assert!(!e.json().contains("b.mp4"));
}

#[test]
fn video_needs_ffmpeg() {
    let e = Env::new("video_noff");
    // Both missing: failure must name ffmpeg first.
    let o = e.run_env(
        &["--video"],
        &[
            ("MLTLINT_FFMPEG", "/nonexistent/ffmpeg"),
            ("MLTLINT_FFPROBE", "/nonexistent/ffprobe"),
        ],
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(
        stderr_of(&o).starts_with("mltlint: --video needs ffmpeg and ffprobe in PATH: ffmpeg: "),
        "{}",
        stderr_of(&o)
    );
    // ffmpeg "present" (true -version succeeds), ffprobe missing — do not rely on PATH.
    let o = e.run_env(
        &["--video"],
        &[
            ("MLTLINT_FFMPEG", "true"),
            ("MLTLINT_FFPROBE", "/nonexistent/ffprobe"),
        ],
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(
        stderr_of(&o).starts_with("mltlint: --video needs ffmpeg and ffprobe in PATH: ffprobe: "),
        "{}",
        stderr_of(&o)
    );
}

#[test]
fn video_same_and_rotated() {
    if !have_ffmpeg() {
        return;
    }
    let e = Env::new("video_same");
    e.put("originals", "v_orig.mp4", "orig.mp4");
    e.put("unsorted", "v_orig.mp4", "copy.mp4"); // byte-identical
    e.put("unsorted", "v_rot.mp4", "rot.mp4"); // same stream, rotation in metadata
    let o = e.run(&["--video"]);
    ok(&o);
    assert_eq!(e.footer("duplicates"), "2");
    let j = e.json();
    // A byte-identical copy is found by size and MD5, like an image.
    let r = record(&j, "copy.mp4").unwrap_or_else(|| panic!("copy.mp4 not reported\n{j}"));
    assert!(r.contains("\"level\": \"similar\""), "{r}");
    // The rotated one by its frames: all 10 at distance 0.
    let r = record(&j, "rot.mp4").unwrap_or_else(|| panic!("rot.mp4 not reported\n{j}"));
    assert!(r.contains("\"level\": \"similar\""), "{r}");
    assert!(r.contains("\"frames\": 10"), "{r}");
    assert!(r.contains("\"frame_count\": 100"), "{r}");
    assert!(r.contains("\"duration_us\": 4000000"), "{r}");
    assert!(r.contains("\"width\": 96"), "{r}");
}

#[test]
fn video_length_must_match() {
    if !have_ffmpeg() {
        return;
    }
    // The first 3 s of the original: 75 frames against 100, no match at any threshold.
    let e = Env::new("video_len");
    e.put("originals", "v_orig.mp4", "orig.mp4");
    e.put("unsorted", "v_short.mp4", "short.mp4");
    ok(&e.run(&["--video", "--threshold=64"]));
    assert_eq!(e.footer("duplicates"), "0");
    // Same 100 frames, other content: frame distances 22 and up.
    let e = Env::new("video_other");
    e.put("originals", "v_orig.mp4", "orig.mp4");
    e.put("unsorted", "v_other.mp4", "other.mp4");
    ok(&e.run(&["--video", "--threshold=10"]));
    assert_eq!(e.footer("duplicates"), "0");
    // The original with its last frame repeated once: 101 frames against 100,
    // within 1%, and the frames taken are the same.
    let e = Env::new("video_len101");
    e.put("originals", "v_orig.mp4", "orig.mp4");
    e.put("unsorted", "v_len101.mp4", "len101.mp4");
    ok(&e.run(&["--video"]));
    assert_eq!(e.footer("duplicates"), "1");
    let j = e.json();
    let r = record(&j, "len101.mp4").unwrap();
    assert!(r.contains("\"level\": \"similar\""), "{r}");
    assert!(r.contains("\"frame_count\": 101"), "{r}");
    // Repeated twice: 102 against 100 is 2%, no match at any threshold.
    let e = Env::new("video_len102");
    e.put("originals", "v_orig.mp4", "orig.mp4");
    e.put("unsorted", "v_len102.mp4", "len102.mp4");
    ok(&e.run(&["--video", "--threshold=64"]));
    assert_eq!(e.footer("duplicates"), "0");
    // The original's video with a 4.1 s audio track: the file is 4.1 s long,
    // the video is the same 100 frames, so the same frames are taken.
    let e = Env::new("video_audio");
    e.put("originals", "v_orig.mp4", "orig.mp4");
    e.put("unsorted", "v_audio.mp4", "audio.mp4");
    ok(&e.run(&["--video"]));
    assert_eq!(e.footer("duplicates"), "1");
    let j = e.json();
    let r = record(&j, "audio.mp4").unwrap();
    assert!(r.contains("\"level\": \"similar\""), "{r}");
    assert!(r.contains("\"frames\": 10"), "{r}");
    assert!(r.contains("\"frame_count\": 100"), "{r}");
    assert!(r.contains("\"duration_us\": 4100000"), "{r}");
}

#[test]
fn video_threshold_and_frames() {
    if !have_ffmpeg() {
        return;
    }
    // A re-encode: frame distances 0,2,2,4,6,6,6,6,8,8. The 8th smallest (6)
    // is the video's distance.
    let e = Env::new("video_thr");
    e.put("originals", "v_orig.mp4", "orig.mp4");
    e.put("originals", "v_other.mp4", "other.mp4");
    e.put("unsorted", "v_reenc.mp4", "reenc.mp4");
    ok(&e.run(&["--video", "--threshold=5"]));
    assert_eq!(e.footer("duplicates"), "0");
    ok(&e.run(&["--video", "--threshold=6"]));
    assert_eq!(e.footer("duplicates"), "1");
    let j = e.json();
    let r = record(&j, "reenc.mp4").unwrap();
    assert!(r.contains("\"level\": \"doubtful\""), "{r}");
    assert!(r.contains("\"distance\": 6"), "{r}");
    assert!(r.contains("\"frames\": 8"), "{r}");
    assert!(j[..j.find("reenc.mp4").unwrap()].contains("/orig.mp4"));
}

#[test]
fn video_images_unchanged() {
    if !have_ffmpeg() {
        return;
    }
    // With --video, image results stay the same and image records carry no
    // video fields (only the file count includes the video).
    let e = Env::new("video_img");
    e.put("originals", "1.jpg", "1.jpg");
    e.put("unsorted", "dull.jpg", "dull.jpg");
    e.put("originals", "v_orig.mp4", "orig.mp4");
    ok(&e.run(&[]));
    let plain = e.json();
    ok(&e.run(&["--video"]));
    let with = e.json();
    let strip = |j: &str| j.lines().filter(|l| !l.contains("\"args\"") && !l.contains("\"total_files\"")).collect::<Vec<_>>().join("\n");
    assert_eq!(strip(&plain), strip(&with));
    assert!(!with.contains("\"video\""));
}

#[test]
fn video_cache() {
    if !have_ffmpeg() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    // A wrapper that logs each frame taken (`-ss`) and can report another
    // version line, as after an ffmpeg upgrade.
    let e = Env::new("video_cache");
    let log = e.base.join("calls.log");
    let wrap = e.base.join("ffmpeg-wrap");
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in *\" -ss \"*) echo frame >> '{}';; esac\nif [ \"$1\" = -version ] && [ -n \"$FAKE_VERSION\" ]; then echo \"$FAKE_VERSION\"; exit 0; fi\nexec ffmpeg \"$@\"\n",
        log.display()
    );
    fs::write(&wrap, script).unwrap();
    fs::set_permissions(&wrap, fs::Permissions::from_mode(0o755)).unwrap();
    e.put("originals", "v_orig.mp4", "orig.mp4");
    e.put("unsorted", "v_rot.mp4", "rot.mp4");
    let frames = || fs::read_to_string(&log).unwrap_or_default().lines().count();
    let w = wrap.to_str().unwrap();
    ok(&e.run_env(&["--video"], &[("MLTLINT_FFMPEG", w)]));
    assert_eq!(frames(), 20); // 10 per video
    ok(&e.run_env(&["--video"], &[("MLTLINT_FFMPEG", w)]));
    assert_eq!(frames(), 20); // all from the cache
    assert_eq!(e.footer("duplicates"), "1");
    ok(&e.run_env(&["--video"], &[("MLTLINT_FFMPEG", w), ("FAKE_VERSION", "ffmpeg version 99")]));
    assert_eq!(frames(), 40); // another ffmpeg: taken again
}
