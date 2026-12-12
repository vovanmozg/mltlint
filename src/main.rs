//! mltlint: finds files in an "unsorted" folder that duplicate pictures already
//! kept in an "originals" folder, and writes a script that moves them aside.

use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use mltlint::cache::Cache;
use mltlint::cli::{self, Exit, Options};
use mltlint::comparator::{self, Match};
use mltlint::gopath;
use mltlint::progress::Printer;
use mltlint::report::{self, Config, Dup, Group, Stats};
use mltlint::scanner::Scanner;

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let mut argv: Vec<Vec<u8>> = std::env::args_os().map(|a| a.into_vec()).collect();
    let prog = if argv.is_empty() { b"mltlint".to_vec() } else { argv.remove(0) };
    let defaults = cli::defaults(default_cache_path(), num_cpu());
    let mut o = cli::defaults(default_cache_path(), num_cpu());
    let mut stderr = std::io::stderr();

    match cli::parse(&argv, &mut o) {
        Ok(()) => {}
        Err((Exit::Help, _)) => {
            let _ = stderr.write_all(&cli::usage(&prog, &defaults));
            return 0;
        }
        Err((Exit::Error, msg)) => {
            if let Some(m) = msg {
                let _ = stderr.write_all(&m);
                let _ = stderr.write_all(b"\n");
            }
            let _ = stderr.write_all(&cli::usage(&prog, &defaults));
            return 2;
        }
    }

    if o.version {
        // Go prints only "mltlint <version>"; the Rust build adds what it was
        // built from, so the Go, rust-port and fast-phash binaries differ.
        let build = env!("MLTLINT_BUILD");
        if build.is_empty() {
            println!("mltlint {} (rust)", report::VERSION);
        } else {
            println!("mltlint {} (rust, {build})", report::VERSION);
        }
        return 0;
    }
    if o.originals.is_empty() || o.unsorted.is_empty() || o.dups.is_empty() {
        let _ = writeln!(stderr, "mltlint: --originals, --unsorted, and --dups are required");
        let _ = stderr.write_all(&cli::usage(&prog, &defaults));
        return 1;
    }
    if o.threshold < 0 {
        let _ = writeln!(stderr, "mltlint: --threshold must be >= 0");
        return 1;
    }
    let video_tool = if o.video {
        match mltlint::video::check_tools() {
            Ok(v) => Some(v),
            Err(e) => {
                let _ = writeln!(stderr, "mltlint: --video needs ffmpeg and ffprobe in PATH: {e}");
                return 1;
            }
        }
    } else {
        None
    };
    run_pipeline(&o, video_tool)
}

/// `$XDG_CACHE_HOME/mltlint/cache.db`, or `~/.cache/mltlint/cache.db`.
fn default_cache_path() -> Vec<u8> {
    let mut base = std::env::var_os("XDG_CACHE_HOME").map(|v| v.into_vec()).unwrap_or_default();
    if base.is_empty() {
        let mut home = std::env::var_os("HOME").map(|v| v.into_vec()).unwrap_or_default();
        if home.is_empty() {
            home = b".".to_vec();
        }
        base = gopath::join(&home, b".cache");
    }
    gopath::join(&gopath::join(&base, b"mltlint"), b"cache.db")
}

/// Go's `runtime.NumCPU`: on Linux, the CPUs this process may run on.
#[cfg(target_os = "linux")]
fn num_cpu() -> i64 {
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) == 0 {
            let n = libc::CPU_COUNT(&set);
            if n > 0 {
                return n as i64;
            }
        }
    }
    std::thread::available_parallelism().map(|n| n.get() as i64).unwrap_or(1)
}

/// Go's `runtime.NumCPU`: on macOS, sysctl `hw.ncpu`.
#[cfg(target_os = "macos")]
fn num_cpu() -> i64 {
    let mut n: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    let ok = unsafe {
        libc::sysctlbyname(c"hw.ncpu".as_ptr(), &mut n as *mut _ as *mut libc::c_void, &mut len, std::ptr::null_mut(), 0)
    } == 0;
    if ok && n > 0 {
        n as i64
    } else {
        1
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn num_cpu() -> i64 {
    std::thread::available_parallelism().map(|n| n.get() as i64).unwrap_or(1)
}

fn stderr_is_tty() -> bool {
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        libc::fstat(2, &mut st) == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFCHR
    }
}

/// An OS error worded like Go's: "op path: message".
fn go_err(op: &str, path: &[u8], e: &std::io::Error) -> String {
    let msg = match e.raw_os_error() {
        Some(code) => {
            let s = unsafe { std::ffi::CStr::from_ptr(libc::strerror(code)) }.to_string_lossy().into_owned();
            let mut c = s.chars();
            match c.next() {
                Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
                None => s,
            }
        }
        None => e.to_string(),
    };
    format!("{op} {}: {msg}", String::from_utf8_lossy(path))
}

/// Go's `os.MkdirAll(path, 0755)`.
fn mkdir_all(path: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    let p = gopath::as_path(path);
    match std::fs::metadata(p) {
        Ok(m) if m.is_dir() => return Ok(()),
        Ok(_) => return Err(go_err("mkdir", path, &std::io::Error::from_raw_os_error(libc::ENOTDIR))),
        Err(_) => {}
    }
    let mut i = path.len();
    while i > 0 && path[i - 1] == b'/' {
        i -= 1;
    }
    let mut j = i;
    while j > 0 && path[j - 1] != b'/' {
        j -= 1;
    }
    if j > 1 {
        mkdir_all(&path[..j - 1])?;
    }
    match std::fs::DirBuilder::new().mode(0o755).create(p) {
        Ok(()) => Ok(()),
        Err(e) => match std::fs::symlink_metadata(p) {
            Ok(m) if m.is_dir() => Ok(()),
            _ => Err(go_err("mkdir", path, &e)),
        },
    }
}

/// Go's `os.Getwd`: `$PWD` when it names the current directory.
fn getwd() -> Vec<u8> {
    use std::os::unix::fs::MetadataExt;
    if let (Some(pwd), Ok(dot)) = (std::env::var_os("PWD"), std::fs::metadata(".")) {
        let pb = pwd.as_bytes();
        if pb.first() == Some(&b'/') {
            if let Ok(d) = std::fs::metadata(&pwd) {
                if d.dev() == dot.dev() && d.ino() == dot.ino() {
                    return pb.to_vec();
                }
            }
        }
    }
    std::env::current_dir().map(|p| p.into_os_string().into_vec()).unwrap_or_default()
}

/// Runs `f` while a progress line for `label` is drawn on stderr twice a
/// second, then prints the final line.
fn track_progress<R>(sc: &Scanner, label: &str, f: impl FnOnce() -> R) -> R {
    let done = Arc::new(AtomicUsize::new(0));
    let total = Arc::new(AtomicUsize::new(0));
    {
        let (done, total) = (done.clone(), total.clone());
        sc.set_progress(Some(Arc::new(move |_, t| {
            done.fetch_add(1, Ordering::SeqCst);
            total.store(t, Ordering::SeqCst);
        })));
    }
    let (stop, stopped) = mpsc::channel::<()>();
    let tty = stderr_is_tty();
    let label = label.to_string();
    let (d2, t2) = (done.clone(), total.clone());
    let ticker = std::thread::spawn(move || {
        let mut p = Printer::new(std::io::stderr(), tty, &label);
        while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_millis(500)) {
            p.update(d2.load(Ordering::SeqCst), t2.load(Ordering::SeqCst));
        }
        p
    });
    let r = f();
    drop(stop);
    let mut p = ticker.join().unwrap();
    p.finish(done.load(Ordering::SeqCst), total.load(Ordering::SeqCst));
    sc.set_progress(None);
    r
}

fn run_pipeline(o: &Options, video_tool: Option<String>) -> i32 {
    let start = Instant::now();
    let abort = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        // The first signal sets the flag and the run stops after the current
        // file; a second one, with the flag already set, exits at once.
        let _ = signal_hook::flag::register_conditional_shutdown(sig, 130, abort.clone());
        let _ = signal_hook::flag::register(sig, abort.clone());
    }
    let interrupted = || abort.load(Ordering::SeqCst);
    let mut stderr = std::io::stderr();

    if let Err(e) = mkdir_all(&gopath::dir(&o.cache_path)) {
        let _ = writeln!(stderr, "mltlint: create cache dir: {e}");
        return 1;
    }
    let cache = match Cache::open(gopath::as_path(&o.cache_path)) {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(stderr, "mltlint: open cache: {e}");
            return 1;
        }
    };
    let mut sc = Scanner::new(Some(cache), o.workers, o.debug, abort.clone());
    sc.set_scan_workers(o.scan_workers);
    sc.set_video(video_tool);
    let sc = sc;

    // Phase 1: originals.
    let _ = writeln!(stderr, "[phase 1/2] Scanning originals...");
    let mut origs = track_progress(&sc, "[phase 1/2] originals: scanning", || sc.scan(&o.originals));
    if interrupted() {
        let _ = writeln!(stderr, "mltlint: interrupted during phase 1");
        return 130;
    }
    let _ = writeln!(stderr, "[phase 1/2] originals: scanned {}, computing phash (4 rotations)...", origs.len());
    track_progress(&sc, "[phase 1/2] originals: phash", || sc.compute_phash_rotations(&mut origs));
    if interrupted() {
        let _ = writeln!(stderr, "mltlint: interrupted during phase 1");
        return 130;
    }
    let ix = comparator::build_indexes(&origs);
    let _ = writeln!(stderr, "[phase 1/2] originals: indexed {} files", origs.len());

    // Phase 2: unsorted.
    let _ = writeln!(stderr, "[phase 2/2] Scanning unsorted...");
    let mut unsorted = track_progress(&sc, "[phase 2/2] unsorted: scanning", || sc.scan(&o.unsorted));
    let mut aborted = interrupted();
    if !aborted {
        let _ = writeln!(stderr, "[phase 2/2] unsorted: scanned {}, computing phash...", unsorted.len());
        track_progress(&sc, "[phase 2/2] unsorted: phash", || sc.compute_phash(&mut unsorted));
        aborted = interrupted();
    }

    if !aborted {
        comparator::prefetch_md5(&mut unsorted, &mut origs, &ix, &sc);
    }

    // Classify, grouping by original in order of first appearance.
    let mut order: Vec<usize> = Vec::new();
    let mut by_orig: std::collections::HashMap<usize, Vec<(usize, Match)>> = Default::default();
    for (i, u) in unsorted.iter_mut().enumerate() {
        if aborted || interrupted() {
            aborted = true;
            break;
        }
        if let Some(m) = comparator::classify(u, &mut origs, &ix, &sc, o.threshold) {
            by_orig
                .entry(m.original)
                .or_insert_with(|| {
                    order.push(m.original);
                    Vec::new()
                })
                .push((i, m));
        }
    }

    let ignored = unsorted.iter().chain(origs.iter()).filter(|f| f.err.is_some()).count();
    let stats = Stats {
        total_files: origs.len() + unsorted.len(),
        ignored_files: ignored,
        ignored_folders: 0,
        aborted,
        progress: 100,
        elapsed: start.elapsed(),
    };
    let groups: Vec<Group> = order
        .iter()
        .map(|oi| Group {
            original: &origs[*oi],
            duplicates: by_orig[oi]
                .iter()
                .map(|(ui, m)| Dup { file: &unsorted[*ui], level: m.level, distance: m.distance, score: m.score, frames: m.frames })
                .collect(),
        })
        .collect();

    let cfg = Config {
        args: build_args(o),
        cwd: getwd(),
        originals: o.originals.clone(),
        unsorted: o.unsorted.clone(),
        dups: o.dups.clone(),
    };
    let json_path = gopath::join(&o.output, b"mltlint.json");
    let sh_path = gopath::join(&o.output, b"mltlint.sh");

    if let Err(e) = mkdir_all(&o.output) {
        let _ = writeln!(stderr, "mltlint: create output dir: {e}");
        return 1;
    }
    if let Err(e) = write_atomic(&json_path, |w| report::write_json_report(w, &cfg, &groups, &stats)) {
        let _ = writeln!(stderr, "mltlint: write json: {e}");
        return 1;
    }
    if let Err(e) = write_atomic(&sh_path, |w| report::write_shell(w, &cfg, &groups)) {
        let _ = writeln!(stderr, "mltlint: write shell: {e}");
        return 1;
    }

    let mut stdout = std::io::stdout().lock();
    if let Err(e) = report::write_console_summary(&mut stdout, &groups, &stats) {
        let _ = writeln!(stderr, "mltlint: write console summary: {e}");
    }
    let _ = stdout.write_all(b"Wrote a json file to: ");
    let _ = stdout.write_all(&json_path);
    let _ = stdout.write_all(b"\nWrote a sh file to: ");
    let _ = stdout.write_all(&sh_path);
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();

    if aborted {
        130
    } else if ignored > 0 {
        2
    } else {
        0
    }
}

/// Writes to `path.tmp`, then renames it over `path`.
fn write_atomic(path: &[u8], f: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>) -> Result<(), String> {
    let tmp = [path, b".tmp"].concat();
    let tp = gopath::as_path(&tmp);
    let mut file = std::fs::File::create(tp).map_err(|e| go_err("open", &tmp, &e))?;
    if let Err(e) = f(&mut file) {
        drop(file);
        let _ = std::fs::remove_file(tp);
        return Err(go_err("write", &tmp, &e));
    }
    drop(file);
    std::fs::rename(tp, gopath::as_path(path)).map_err(|e| {
        let msg = go_err("rename", &tmp, &e);
        // Go words it as "rename old new: msg".
        msg.replacen(": ", &format!(" {}: ", String::from_utf8_lossy(path)), 1)
    })
}

/// The command line as reported in the JSON header and the script.
fn build_args(o: &Options) -> Vec<u8> {
    let mut parts: Vec<Vec<u8>> = vec![b"mltlint".to_vec()];
    parts.push([b"--originals=".as_slice(), &o.originals].concat());
    parts.push([b"--unsorted=".as_slice(), &o.unsorted].concat());
    parts.push([b"--dups=".as_slice(), &o.dups].concat());
    if o.output != b"." {
        parts.push([b"--output=".as_slice(), &o.output].concat());
    }
    if o.workers != num_cpu() {
        parts.push(format!("--workers={}", o.workers).into_bytes());
    }
    if o.scan_workers != cli::DEFAULT_SCAN_WORKERS {
        parts.push(format!("--scan-workers={}", o.scan_workers).into_bytes());
    }
    if o.threshold != comparator::DEFAULT_THRESHOLD {
        parts.push(format!("--threshold={}", o.threshold).into_bytes());
    }
    if o.debug {
        parts.push(b"--debug".to_vec());
    }
    parts.join(&b' ')
}


#[cfg(test)]
mod tests {
    use super::mkdir_all;

    fn dir(name: &str) -> String {
        let d = std::env::temp_dir().join(format!("mltlint-mkdir-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        d.to_str().unwrap().to_string()
    }

    // Expected results come from Go's os.MkdirAll on the same paths.
    #[test]
    fn mkdir_all_nested() {
        let d = dir("nested");
        mkdir_all(format!("{d}/a/b/c/").as_bytes()).unwrap();
        assert!(std::path::Path::new(&format!("{d}/a/b/c")).is_dir());
        mkdir_all(format!("{d}/x//y///").as_bytes()).unwrap();
        assert!(std::path::Path::new(&format!("{d}/x/y")).is_dir());
        // An existing directory is fine.
        mkdir_all(format!("{d}/a/b").as_bytes()).unwrap();
        // The last mkdir fails with "file exists" on a directory: still fine.
        mkdir_all(format!("{d}/new/.").as_bytes()).unwrap();
        assert!(std::path::Path::new(&format!("{d}/new")).is_dir());
        mkdir_all(format!("{d}/p/q/..").as_bytes()).unwrap();
        assert!(std::path::Path::new(&format!("{d}/p/q")).is_dir());
    }

    #[test]
    fn mkdir_all_errors() {
        let d = dir("errors");
        std::fs::write(format!("{d}/f"), b"").unwrap();
        std::os::unix::fs::symlink("nowhere", format!("{d}/dangling")).unwrap();
        let err = |p: String| mkdir_all(p.as_bytes()).unwrap_err();
        assert_eq!(err(format!("{d}/f")), format!("mkdir {d}/f: not a directory"));
        assert_eq!(err(format!("{d}/f/sub")), format!("mkdir {d}/f: not a directory"));
        assert_eq!(err(format!("{d}/dangling")), format!("mkdir {d}/dangling: file exists"));
        assert_eq!(err(format!("{d}/dangling/sub")), format!("mkdir {d}/dangling: file exists"));
    }
}
