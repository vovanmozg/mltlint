//! Reports: an rmlint-style JSON file, a shell script that moves the
//! duplicates, and a console summary. Output matches the Go version byte for
//! byte (apart from timings and file-system ids).

use std::io::{self, Write};
use std::time::Duration;

use crate::comparator::Level;
use crate::gopath;
use crate::scanner::FileInfo;

/// The release version, printed by `--version` and in the JSON header.
/// It comes from `version` in Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub args: Vec<u8>,
    pub cwd: Vec<u8>,
    pub originals: Vec<u8>,
    pub unsorted: Vec<u8>,
    pub dups: Vec<u8>,
}

/// One duplicate in a group.
#[derive(Debug, Clone)]
pub struct Dup<'a> {
    pub file: &'a FileInfo,
    pub level: Level,
    pub distance: u32,
    pub score: f64,
    /// Videos: frames within the threshold.
    pub frames: Option<u32>,
}

/// One original and its duplicates.
#[derive(Debug, Clone)]
pub struct Group<'a> {
    pub original: &'a FileInfo,
    pub duplicates: Vec<Dup<'a>>,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub total_files: usize,
    pub ignored_files: usize,
    pub ignored_folders: usize,
    pub aborted: bool,
    pub progress: i64,
    pub elapsed: Duration,
}

// ---- JSON ------------------------------------------------------------------

/// A JSON value, written the way Go's `encoding/json` writes
/// `map[string]interface{}`: keys sorted, HTML characters escaped.
enum J {
    Str(Vec<u8>),
    Int(i128),
    Float(f64),
    Bool(bool),
    Obj(Vec<(&'static str, J)>),
}

fn s(v: &[u8]) -> J {
    J::Str(v.to_vec())
}

/// Go's `encodeState.string` with HTML escaping on.
fn write_json_string(out: &mut Vec<u8>, v: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(b'"');
    let mut i = 0;
    while i < v.len() {
        let b = v[i];
        if b < 0x80 {
            match b {
                b'"' => out.extend_from_slice(b"\\\""),
                b'\\' => out.extend_from_slice(b"\\\\"),
                b'\x08' => out.extend_from_slice(b"\\b"),
                b'\x0c' => out.extend_from_slice(b"\\f"),
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\r' => out.extend_from_slice(b"\\r"),
                b'\t' => out.extend_from_slice(b"\\t"),
                b'<' | b'>' | b'&' | 0..=0x1f => {
                    out.extend_from_slice(b"\\u00");
                    out.push(HEX[(b >> 4) as usize]);
                    out.push(HEX[(b & 0xf) as usize]);
                }
                _ => out.push(b),
            }
            i += 1;
            continue;
        }
        // Multi-byte: copy valid sequences, replace each invalid byte.
        let rest = &v[i..];
        let len = match std::str::from_utf8(&rest[..rest.len().min(4)]) {
            Ok(st) => st.chars().next().map(|c| c.len_utf8()).unwrap_or(1),
            Err(e) if e.valid_up_to() > 0 => {
                std::str::from_utf8(&rest[..e.valid_up_to()]).unwrap().chars().next().unwrap().len_utf8()
            }
            Err(_) => 0,
        };
        if len == 0 {
            out.extend_from_slice(b"\\ufffd");
            i += 1;
            continue;
        }
        let ch = std::str::from_utf8(&rest[..len]).unwrap().chars().next().unwrap();
        if ch == '\u{2028}' || ch == '\u{2029}' {
            out.extend_from_slice(if ch == '\u{2028}' { b"\\u2028" } else { b"\\u2029" });
        } else {
            out.extend_from_slice(&rest[..len]);
        }
        i += len;
    }
    out.push(b'"');
}

fn write_json(out: &mut Vec<u8>, v: &J, indent: usize) {
    match v {
        J::Str(b) => write_json_string(out, b),
        J::Int(n) => out.extend_from_slice(n.to_string().as_bytes()),
        // Go writes the shortest round-trip form, like Rust's `{}`; the
        // scores here never need an exponent.
        J::Float(f) => out.extend_from_slice(format!("{f}").as_bytes()),
        J::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        J::Obj(fields) => {
            let mut fields: Vec<&(&str, J)> = fields.iter().collect();
            fields.sort_by(|a, b| a.0.cmp(b.0));
            out.extend_from_slice(b"{\n");
            for (n, (k, val)) in fields.iter().enumerate() {
                out.extend(std::iter::repeat_n(b' ', (indent + 1) * 2));
                write_json_string(out, k.as_bytes());
                out.extend_from_slice(b": ");
                write_json(out, val, indent + 1);
                if n + 1 < fields.len() {
                    out.push(b',');
                }
                out.push(b'\n');
            }
            out.extend(std::iter::repeat_n(b' ', indent * 2));
            out.push(b'}');
        }
    }
}

/// Inode and device of a path (following symlinks), or zeros.
fn inode_info(path: &[u8]) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata(gopath::as_path(path)) {
        Ok(m) => (m.ino(), m.dev()),
        Err(_) => (0, 0),
    }
}

fn path_id(path: &[u8]) -> u32 {
    crc32fast::hash(path)
}

fn depth_of(rel: &[u8]) -> usize {
    rel.iter().filter(|&&c| c == b'/').count() + 1
}

fn file_record(f: &FileInfo, stats: &Stats, twins: usize, is_original: bool) -> Vec<(&'static str, J)> {
    let (inode, disk) = inode_info(&f.path);
    let mut rec = vec![
        ("id", J::Int(path_id(&f.path) as i128)),
        ("type", s(b"duplicate_file")),
        ("progress", J::Int(stats.progress as i128)),
        ("checksum", s(f.md5.as_bytes())),
        ("path", s(&f.path)),
        ("size", J::Int(f.size as i128)),
        ("twins", J::Int(twins as i128)),
        ("depth", J::Int(depth_of(&f.relative_path) as i128)),
        ("inode", J::Int(inode as i128)),
        ("disk_id", J::Int(disk as i128)),
        ("is_original", J::Bool(is_original)),
        ("mtime", J::Int(f.mtime as i128)),
    ];
    if let Some(v) = &f.video {
        rec.push((
            "video",
            J::Obj(vec![
                ("frame_count", J::Int(v.frame_count as i128)),
                ("duration_us", J::Int(v.duration_us as i128)),
                ("width", J::Int(v.width as i128)),
                ("height", J::Int(v.height as i128)),
            ]),
        ));
    }
    rec
}

/// The `move_to` destination: `<dups>/<level>/<relative path>`.
pub fn move_to(dups: &[u8], level: Level, rel: &[u8]) -> Vec<u8> {
    [dups, b"/", level.as_str().as_bytes(), b"/", rel].concat()
}

/// Writes the rmlint-compatible JSON array.
pub fn write_json_report<W: Write>(w: &mut W, cfg: &Config, groups: &[Group], stats: &Stats) -> io::Result<()> {
    let mut records: Vec<J> = Vec::new();
    records.push(J::Obj(vec![
        ("description", s(b"mlt3 duplicate report")),
        ("cwd", s(&cfg.cwd)),
        ("args", s(&cfg.args)),
        ("version", s(VERSION.as_bytes())),
        ("rev", s(b"")),
        ("progress", J::Int(0)),
        ("checksum_type", s(b"phash-dct64")),
        ("type", s(b"header")),
    ]));

    let mut total_dups = 0usize;
    let mut dup_sets = 0usize;
    for g in groups {
        if g.duplicates.is_empty() {
            continue;
        }
        dup_sets += 1;
        let twins = 1 + g.duplicates.len();
        records.push(J::Obj(file_record(g.original, stats, twins, true)));
        for d in &g.duplicates {
            total_dups += 1;
            let mut rec = file_record(d.file, stats, twins, false);
            rec.push(("move_to", J::Str(move_to(&cfg.dups, d.level, &d.file.relative_path))));
            let mut sim = vec![
                ("level", s(d.level.as_str().as_bytes())),
                ("distance", J::Int(d.distance as i128)),
                ("score", J::Float(d.score)),
            ];
            if let Some(n) = d.frames {
                sim.push(("frames", J::Int(n as i128)));
            }
            rec.push(("similarity", J::Obj(sim)));
            records.push(J::Obj(rec));
        }
    }
    let total_lint_size: i64 = groups.iter().flat_map(|g| g.duplicates.iter()).map(|d| d.file.size).sum();

    records.push(J::Obj(vec![
        ("aborted", J::Bool(stats.aborted)),
        ("progress", J::Int(100)),
        ("total_files", J::Int(stats.total_files as i128)),
        ("ignored_files", J::Int(stats.ignored_files as i128)),
        ("ignored_folders", J::Int(stats.ignored_folders as i128)),
        ("duplicates", J::Int(total_dups as i128)),
        ("duplicate_sets", J::Int(dup_sets as i128)),
        ("total_lint_size", J::Int(total_lint_size as i128)),
        ("type", s(b"footer")),
    ]));

    let mut out = Vec::new();
    out.extend_from_slice(b"[\n");
    for (n, r) in records.iter().enumerate() {
        out.extend_from_slice(b"  ");
        write_json(&mut out, r, 1);
        if n + 1 < records.len() {
            out.push(b',');
        }
        out.push(b'\n');
    }
    out.extend_from_slice(b"]\n");
    w.write_all(&out)
}

// ---- Shell -----------------------------------------------------------------

const SHELL_HEAD: &str = r#"#!/usr/bin/env bash
# This file was autogenerated by mlt3 mltlint
# Your command line was: {ARGS}

DUPS_DIR="{DUPS}"

handle_emptydir() { :; }
handle_emptyfile() { :; }
original_cmd() { :; }

move_cmd() {
  local duplicate="$1"
  local original="$2"
  local dest="$3"
  if [ ! -e "$original" ]; then
    echo "SKIP (original missing): $original"
    return
  fi
  local dest_dir
  dest_dir="$(dirname "$dest")"
  mkdir -p "$dest_dir"
  mv "$duplicate" "$dest"
}

######### START OF AUTOGENERATED OUTPUT #########
"#;

/// Writes the bash script that moves each duplicate under the dups folder.
/// Paths are put in single quotes as they are, as the Go version does.
pub fn write_shell<W: Write>(w: &mut W, cfg: &Config, groups: &[Group]) -> io::Result<()> {
    let head = SHELL_HEAD.split("{ARGS}").collect::<Vec<_>>();
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(head[0].as_bytes());
    out.extend_from_slice(&cfg.args);
    let rest = head[1].split("{DUPS}").collect::<Vec<_>>();
    out.extend_from_slice(rest[0].as_bytes());
    out.extend_from_slice(&cfg.dups);
    out.extend_from_slice(rest[1].as_bytes());
    for g in groups {
        out.extend_from_slice(b"\noriginal_cmd '");
        out.extend_from_slice(&g.original.path);
        out.extend_from_slice(b"' # original");
        for d in &g.duplicates {
            out.extend_from_slice(b"\nmove_cmd '");
            out.extend_from_slice(&d.file.path);
            out.extend_from_slice(b"' '");
            out.extend_from_slice(&g.original.path);
            out.extend_from_slice(b"' '");
            out.extend_from_slice(&move_to(&cfg.dups, d.level, &d.file.relative_path));
            out.extend_from_slice(format!("' # {} (dist={})", d.level.as_str(), d.distance).as_bytes());
        }
        out.push(b'\n');
    }
    out.extend_from_slice(b"\n######### END OF AUTOGENERATED OUTPUT #########\n");
    w.write_all(&out)
}

// ---- Console ---------------------------------------------------------------

const GREEN: &str = "\x1b[0;32m";
const YELLOW: &str = "\x1b[0;33m";
const BLUE: &str = "\x1b[1;34m";
const RESET: &str = "\x1b[0m";

/// Writes the human-readable summary.
pub fn write_console_summary<W: Write>(w: &mut W, groups: &[Group], stats: &Stats) -> io::Result<()> {
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"# Duplicate(s):\n");
    let mut total_dups = 0usize;
    let mut total_lint: i64 = 0;
    for g in groups {
        if g.duplicates.is_empty() {
            continue;
        }
        out.extend_from_slice(format!("    {GREEN}original{RESET} '").as_bytes());
        out.extend_from_slice(&g.original.path);
        out.extend_from_slice(b"'\n");
        for d in &g.duplicates {
            total_dups += 1;
            total_lint += d.file.size;
            out.extend_from_slice(format!("    {YELLOW}{:<8}{RESET} '", d.level.as_str()).as_bytes());
            out.extend_from_slice(&d.file.path);
            out.extend_from_slice(format!("' (dist={})\n", d.distance).as_bytes());
        }
        out.push(b'\n');
    }
    let dup_sets = groups.iter().filter(|g| !g.duplicates.is_empty()).count();
    let size_kb = total_lint as f64 / 1024.0;
    let elapsed = stats.elapsed.as_secs_f64();
    out.extend_from_slice(
        format!("{BLUE}==>{RESET} Note: Please use the saved script below for moving, not the above output.\n")
            .as_bytes(),
    );
    out.extend_from_slice(
        format!(
            "{BLUE}==>{RESET} In total {YELLOW}{}{RESET} files, whereof {YELLOW}{}{RESET} are duplicates in {YELLOW}{}{RESET} groups.\n",
            stats.total_files, total_dups, dup_sets
        )
        .as_bytes(),
    );
    out.extend_from_slice(
        format!("{BLUE}==>{RESET} This equals {YELLOW}{size_kb:.2} KB{RESET} of duplicates which could be moved.\n")
            .as_bytes(),
    );
    out.extend_from_slice(format!("{BLUE}==>{RESET} Scanning took in total {YELLOW}{elapsed:.1}s{RESET}.\n").as_bytes());
    w.write_all(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            args: b"mltlint --originals=/orig --unsorted=/unso --dups=/dups".to_vec(),
            cwd: b"/work".to_vec(),
            originals: b"/orig".to_vec(),
            unsorted: b"/unso".to_vec(),
            dups: b"/dups".to_vec(),
        }
    }

    fn orig() -> FileInfo {
        FileInfo {
            path: b"/orig/2023/photo.jpg".to_vec(),
            relative_path: b"2023/photo.jpg".to_vec(),
            size: 8000,
            mtime: 1700000000,
            md5: "aaa".into(),
            phash: 100,
            width: 250,
            height: 250,
            ..Default::default()
        }
    }

    fn dup() -> FileInfo {
        FileInfo {
            path: b"/unso/2023/photo.jpg".to_vec(),
            relative_path: b"2023/photo.jpg".to_vec(),
            size: 8000,
            mtime: 1690000000,
            md5: "aaa".into(),
            phash: 100,
            width: 250,
            height: 250,
            ..Default::default()
        }
    }

    fn stats() -> Stats {
        Stats { total_files: 10, progress: 100, ..Default::default() }
    }

    fn json_of(groups: &[Group]) -> String {
        let mut b = Vec::new();
        write_json_report(&mut b, &cfg(), groups, &stats()).unwrap();
        String::from_utf8(b).unwrap()
    }

    // Ported from the Go project's internal/report/json_test.go and
    // shell_test.go; named after the requirements in docs/REQUIREMENTS.md.

    fn sample_json() -> Vec<serde_json::Value> {
        let (o, d) = (orig(), dup());
        let g = Group { original: &o, duplicates: vec![Dup { file: &d, level: Level::Similar, distance: 0, score: 1.0, frames: None }] };
        match serde_json::from_str(&json_of(&[g])).expect("valid JSON") {
            serde_json::Value::Array(a) => a,
            v => panic!("not an array: {v}"),
        }
    }

    fn record(recs: &[serde_json::Value], is_original: bool) -> serde_json::Value {
        recs.iter()
            .find(|r| r["type"] == "duplicate_file" && r["is_original"] == is_original)
            .cloned()
            .expect("record not found")
    }

    fn sample_sh(groups: &[Group]) -> String {
        let mut b = Vec::new();
        write_shell(&mut b, &cfg(), groups).unwrap();
        String::from_utf8(b).unwrap()
    }

    fn sh_of_sample() -> String {
        let (o, d) = (orig(), dup());
        let g = Group { original: &o, duplicates: vec![Dup { file: &d, level: Level::Similar, distance: 0, score: 1.0, frames: None }] };
        sample_sh(&[g])
    }

    #[test]
    fn out_json() {
        // Header, the original, its duplicate, footer.
        let types: Vec<_> = sample_json().iter().map(|r| r["type"].as_str().unwrap().to_string()).collect();
        assert_eq!(types, ["header", "duplicate_file", "duplicate_file", "footer"]);
    }

    #[test]
    fn out_json_hdr() {
        let hdr = &sample_json()[0];
        assert_eq!(hdr["type"], "header");
        assert!(!hdr["description"].as_str().unwrap().is_empty());
        assert_eq!(hdr["checksum_type"], "phash-dct64");
    }

    #[test]
    fn out_json_ftr() {
        let recs = sample_json();
        let ftr = recs.last().unwrap();
        assert_eq!(ftr["type"], "footer");
        assert_eq!(ftr["total_files"], 10);
        assert_eq!(ftr["duplicates"], 1);
        assert_eq!(ftr["duplicate_sets"], 1);
        assert_eq!(ftr["total_lint_size"], 8000);
    }

    #[test]
    fn out_json_rec() {
        let d = record(&sample_json(), false);
        assert_eq!(d["path"], "/unso/2023/photo.jpg");
        assert_eq!(d["size"], 8000);
        assert_eq!(d["checksum"], "aaa");
        assert_eq!(d["is_original"], false);
        assert_eq!(d["move_to"], "/dups/similar/2023/photo.jpg");
    }

    #[test]
    fn out_json_sim() {
        let d = record(&sample_json(), false);
        let sim = d["similarity"].as_object().expect("similarity should be an object");
        assert_eq!(sim["level"], "similar");
        assert_eq!(sim["distance"], 0);
        assert_eq!(sim["score"], 1.0);
    }

    #[test]
    fn out_json_orig() {
        let o = record(&sample_json(), true);
        assert_eq!(o["path"], "/orig/2023/photo.jpg");
        // The original is listed before its duplicate.
        let recs = sample_json();
        assert_eq!(recs[1]["is_original"], true);
        assert_eq!(recs[2]["is_original"], false);
    }

    #[test]
    fn out_json_twins() {
        for r in sample_json().iter().filter(|r| r["type"] == "duplicate_file") {
            assert_eq!(r["twins"], 2, "twins is the group size: original + 1 duplicate");
        }
    }

    #[test]
    fn out_json_host() {
        // Every path is a real path from the input, with no rewriting (the
        // Go version once ran in Docker and mapped paths to /vt/).
        let recs = sample_json();
        let paths: Vec<_> = recs.iter().filter(|r| r["type"] == "duplicate_file").map(|r| r["path"].as_str().unwrap()).collect();
        assert_eq!(paths, ["/orig/2023/photo.jpg", "/unso/2023/photo.jpg"]);
        assert_eq!(recs[0]["cwd"], "/work");
        assert!(!serde_json::to_string(&recs).unwrap().contains("/vt/"));
    }

    #[test]
    fn out_sh() {
        assert!(sh_of_sample().starts_with("#!/usr/bin/env bash"));
    }

    #[test]
    fn out_sh_func() {
        assert!(sh_of_sample().contains("move_cmd()"));
    }

    #[test]
    fn out_sh_origcmd() {
        assert!(sh_of_sample().contains("original_cmd '/orig/2023/photo.jpg' # original"));
    }

    #[test]
    fn out_sh_group() {
        let (o, d) = (orig(), dup());
        let o2 = FileInfo { path: b"/orig/beach.jpg".to_vec(), relative_path: b"beach.jpg".to_vec(), size: 9000, ..Default::default() };
        let d2 = FileInfo { path: b"/unso/beach_copy.jpg".to_vec(), relative_path: b"beach_copy.jpg".to_vec(), size: 9000, ..Default::default() };
        let g1 = Group { original: &o, duplicates: vec![Dup { file: &d, level: Level::Similar, distance: 0, score: 1.0, frames: None }] };
        let g2 = Group { original: &o2, duplicates: vec![Dup { file: &d2, level: Level::Similar, distance: 0, score: 1.0, frames: None }] };
        let out = sample_sh(&[g1, g2]);
        assert!(out.contains("original_cmd '/orig/2023/photo.jpg' # original"));
        // Groups are separated by a blank line.
        assert!(out.contains("# similar (dist=0)\n\noriginal_cmd '/orig/beach.jpg' # original\n"));
    }

    #[test]
    fn out_sh_chk() {
        assert!(sh_of_sample().contains(r#"if [ ! -e "$original" ]"#));
    }

    #[test]
    fn out_sh_cmd() {
        assert!(sh_of_sample().contains("move_cmd '/unso/2023/photo.jpg' '/orig/2023/photo.jpg' '/dups/similar/2023/photo.jpg'"));
    }

    #[test]
    fn out_sh_cmt() {
        assert!(sh_of_sample().contains("# similar (dist=0)"));
    }

    #[test]
    fn out_sh_host() {
        // Every quoted path in the commands is one of the real input paths.
        let sh = sh_of_sample();
        let real = ["/unso/2023/photo.jpg", "/orig/2023/photo.jpg", "/dups/similar/2023/photo.jpg"];
        for line in sh.lines().filter(|l| l.starts_with("move_cmd '") || l.starts_with("original_cmd '")) {
            for (i, part) in line.split('\'').enumerate() {
                if i % 2 == 1 {
                    assert!(real.contains(&part), "unexpected path {part:?} in {line:?}");
                }
            }
        }
        assert!(sh.contains("DUPS_DIR=\"/dups\""));
        assert!(!sh.contains("/vt/"));
    }

    fn console() -> String {
        let (o, d) = (orig(), dup());
        let g = Group { original: &o, duplicates: vec![Dup { file: &d, level: Level::Doubtful, distance: 2, score: 0.33, frames: None }] };
        let st = Stats { total_files: 10, elapsed: Duration::from_millis(1234), ..Default::default() };
        let mut b = Vec::new();
        write_console_summary(&mut b, &[g], &st).unwrap();
        String::from_utf8(b).unwrap()
    }

    #[test]
    fn out_con() {
        let c = console();
        assert!(c.contains("\x1b[0;32m") && c.contains("\x1b[0;33m") && c.contains("\x1b[1;34m"));
    }

    #[test]
    fn out_con_hdr() {
        assert!(console().starts_with("# Duplicate(s):\n"));
    }

    #[test]
    fn out_con_grp() {
        assert!(console().contains("    \x1b[0;32moriginal\x1b[0m '/orig/2023/photo.jpg'\n"));
    }

    #[test]
    fn out_con_dup() {
        assert!(console().contains("    \x1b[0;33mdoubtful\x1b[0m '/unso/2023/photo.jpg' (dist=2)\n"));
    }

    #[test]
    fn out_con_stats() {
        let c = console();
        let arrow = "\x1b[1;34m==>\x1b[0m";
        assert!(c.contains(&format!("{arrow} In total \x1b[0;33m10\x1b[0m files, whereof \x1b[0;33m1\x1b[0m are duplicates")));
        assert!(c.contains(&format!("{arrow} This equals \x1b[0;33m7.81 KB\x1b[0m of duplicates")));
        assert!(c.contains(&format!("{arrow} Scanning took in total \x1b[0;33m1.2s\x1b[0m.")));
    }

    /// Golden output produced by the Go version's WriteJSON for the same
    /// sample (paths do not exist, so inode and disk_id are 0), with the
    /// version changed from Go's 2.0.1 to 3.1.0.
    #[test]
    fn json_matches_go() {
        let (o, d) = (orig(), dup());
        let g = Group { original: &o, duplicates: vec![Dup { file: &d, level: Level::Similar, distance: 0, score: 1.0, frames: None }] };
        assert_eq!(json_of(&[g]), include_str!("../tests/golden/sample.json"));
    }

    #[test]
    fn json_doubtful_score_and_escaping() {
        let mut o = orig();
        o.path = b"/orig/<a&b>\"q\"\x01\xff\xe2\x80\xa8.jpg".to_vec();
        let d = dup();
        let g = Group { original: &o, duplicates: vec![Dup { file: &d, level: Level::Doubtful, distance: 3, score: 0.67, frames: None }] };
        assert_eq!(json_of(&[g]), include_str!("../tests/golden/escaping.json"));
    }

    #[test]
    fn json_empty() {
        assert_eq!(json_of(&[]), include_str!("../tests/golden/empty.json"));
    }

    #[test]
    fn shell_matches_go() {
        let (o, d) = (orig(), dup());
        let mut d2 = dup();
        d2.path = b"/unso/x/y.jpg".to_vec();
        d2.relative_path = b"x/y.jpg".to_vec();
        let g = Group {
            original: &o,
            duplicates: vec![
                Dup { file: &d, level: Level::Similar, distance: 0, score: 1.0, frames: None },
                Dup { file: &d2, level: Level::Doubtful, distance: 2, score: 0.5, frames: None },
            ],
        };
        let mut b = Vec::new();
        write_shell(&mut b, &cfg(), &[g.clone(), g]).unwrap();
        assert_eq!(String::from_utf8(b).unwrap(), include_str!("../tests/golden/sample.sh"));
        let mut b = Vec::new();
        write_shell(&mut b, &cfg(), &[]).unwrap();
        assert_eq!(String::from_utf8(b).unwrap(), include_str!("../tests/golden/empty.sh"));
    }

    #[test]
    fn console_matches_go() {
        let (o, d) = (orig(), dup());
        let g = Group { original: &o, duplicates: vec![Dup { file: &d, level: Level::Similar, distance: 0, score: 1.0, frames: None }] };
        let st = Stats { total_files: 10, elapsed: Duration::from_millis(1234), ..Default::default() };
        let mut b = Vec::new();
        write_console_summary(&mut b, &[g], &st).unwrap();
        assert_eq!(String::from_utf8(b).unwrap(), include_str!("../tests/golden/console.txt"));
    }
    #[test]
    fn json_string_matches_go() {
        // Pairs from Go's json.Marshal of the same bytes.
        let cases: &[(&[u8], &[u8])] = &[
        (b"/a b/c.db", b"\x22/a b/c.db\x22"),
        (b"q\x22\x5c", b"\x22q\x5c\x22\x5c\x5c\x22"),
        (b"\x07\x08\x0c\x0a\x0d\x09\x0b", b"\x22\x5cu0007\x5cb\x5cf\x5cn\x5cr\x5ct\x5cu000b\x22"),
        (b"\x00\x1f\x7f", b"\x22\x5cu0000\x5cu001f\x7f\x22"),
        (b"\xc3\xa9\xe6\x97\xa5\xe6\x9c\xac", b"\x22\xc3\xa9\xe6\x97\xa5\xe6\x9c\xac\x22"),
        (b"\xc2\xa0\xc2\xad\xe2\x80\xa8\xe2\x80\xa9\xef\xbb\xbf", b"\x22\xc2\xa0\xc2\xad\x5cu2028\x5cu2029\xef\xbb\xbf\x22"),
        (b"\xf0\x9f\x98\x80", b"\x22\xf0\x9f\x98\x80\x22"),
        (b"\xff", b"\x22\x5cufffd\x22"),
        (b"\x80", b"\x22\x5cufffd\x22"),
        (b"a\x80b", b"\x22a\x5cufffdb\x22"),
        (b"\xc3", b"\x22\x5cufffd\x22"),
        (b"a\xe6\x97", b"\x22a\x5cufffd\x5cufffd\x22"),
        (b"\xe6\x97\xa5\xff", b"\x22\xe6\x97\xa5\x5cufffd\x22"),
        (b"\xc2\x85\xc2\x9f", b"\x22\xc2\x85\xc2\x9f\x22"),
        (b"<>&", b"\x22\x5cu003c\x5cu003e\x5cu0026\x22"),
        (b"\xf3\xa0\x80\x81", b"\x22\xf3\xa0\x80\x81\x22"),
        ];
        for &(input, want) in cases {
            let mut out = Vec::new();
            write_json_string(&mut out, input);
            assert_eq!(out, want.to_vec(), "{:?}", String::from_utf8_lossy(input));
        }
    }
}
