//! Command-line parsing that behaves like Go's `flag` package: `-name` or
//! `--name`, values as `=value` or the next argument, parsing stops at the
//! first non-flag argument or `--`.

pub struct Options {
    pub originals: Vec<u8>,
    pub unsorted: Vec<u8>,
    pub dups: Vec<u8>,
    pub output: Vec<u8>,
    pub cache_path: Vec<u8>,
    pub workers: i64,
    /// Threads that read files while scanning directories.
    pub scan_workers: i64,
    pub threshold: i64,
    pub debug: bool,
    pub version: bool,
    pub video: bool,
}

/// Outcome of parsing that ends the program before the pipeline runs.
pub enum Exit {
    /// `-h`/`-help`: usage was printed, exit 0.
    Help,
    /// A bad flag: the message and usage were printed, exit 2.
    Error,
}

enum Kind {
    Str,
    Int,
    Bool,
}

struct Flag {
    name: &'static str,
    kind: Kind,
    usage: &'static str,
}

const FLAGS: [Flag; 11] = [
    Flag { name: "cache", kind: Kind::Str, usage: "Path to cache database" },
    Flag { name: "debug", kind: Kind::Bool, usage: "Verbose logging to stderr" },
    Flag { name: "dups", kind: Kind::Str, usage: "Directory for move destinations (required)" },
    Flag { name: "originals", kind: Kind::Str, usage: "Directory with existing originals (required)" },
    Flag { name: "output", kind: Kind::Str, usage: "Where to write mltlint.json/sh" },
    Flag { name: "scan-workers", kind: Kind::Int, usage: "Number of files read in parallel while scanning" },
    Flag {
        name: "threshold",
        kind: Kind::Int,
        usage: "Max phash Hamming distance for a doubtful match (0 = exact only)",
    },
    Flag { name: "unsorted", kind: Kind::Str, usage: "Directory with files to check (required)" },
    Flag { name: "version", kind: Kind::Bool, usage: "Print version and exit" },
    Flag { name: "video", kind: Kind::Bool, usage: "Also find similar videos (needs ffmpeg and ffprobe in PATH)" },
    Flag { name: "workers", kind: Kind::Int, usage: "Number of parallel workers" },
];

/// Files read at once while scanning; 1 reads them one by one, as Go did.
pub const DEFAULT_SCAN_WORKERS: i64 = 1;

pub fn defaults(cache_path: Vec<u8>, num_cpu: i64) -> Options {
    Options {
        originals: Vec::new(),
        unsorted: Vec::new(),
        dups: Vec::new(),
        output: b".".to_vec(),
        cache_path,
        workers: num_cpu,
        scan_workers: DEFAULT_SCAN_WORKERS,
        threshold: crate::comparator::DEFAULT_THRESHOLD,
        debug: false,
        version: false,
        video: false,
    }
}

/// Go's `flag.PrintDefaults` output, preceded by "Usage of <prog>:".
pub fn usage(prog: &[u8], o: &Options) -> Vec<u8> {
    let mut out = b"Usage of ".to_vec();
    out.extend_from_slice(prog);
    out.extend_from_slice(b":\n");
    for f in &FLAGS {
        let mut line = format!("  -{}", f.name).into_bytes();
        match f.kind {
            Kind::Str => line.extend_from_slice(b" string"),
            Kind::Int => line.extend_from_slice(b" int"),
            Kind::Bool => {}
        }
        if line.len() <= 4 {
            line.push(b'\t');
        } else {
            line.extend_from_slice(b"\n    \t");
        }
        line.extend_from_slice(f.usage.as_bytes());
        let def: Option<Vec<u8>> = match f.name {
            "cache" => Some(go_quote(&o.cache_path)),
            "output" => Some(go_quote(b".")),
            "workers" if o.workers != 0 => Some(o.workers.to_string().into_bytes()),
            "scan-workers" if o.scan_workers != 0 => Some(o.scan_workers.to_string().into_bytes()),
            _ => None,
        };
        if let Some(d) = def {
            if !(f.name == "cache" && o.cache_path.is_empty()) {
                line.extend_from_slice(b" (default ");
                line.extend_from_slice(&d);
                line.push(b')');
            }
        }
        out.extend_from_slice(&line);
        out.push(b'\n');
    }
    out
}

/// Parses `args` (without the program name) into `o`. On failure the error
/// text (to be followed by usage) is returned.
pub fn parse(args: &[Vec<u8>], o: &mut Options) -> Result<(), (Exit, Option<Vec<u8>>)> {
    let mut i = 0;
    while i < args.len() {
        let s = &args[i];
        if s.len() < 2 || s[0] != b'-' {
            return Ok(());
        }
        let mut minuses = 1;
        if s[1] == b'-' {
            minuses = 2;
            if s.len() == 2 {
                return Ok(());
            }
        }
        let mut name: &[u8] = &s[minuses..];
        if name.is_empty() || name[0] == b'-' || name[0] == b'=' {
            return Err((Exit::Error, Some([b"bad flag syntax: ", &s[..]].concat())));
        }
        i += 1;
        let mut value: Option<&[u8]> = None;
        if let Some(eq) = name[1..].iter().position(|&c| c == b'=') {
            value = Some(&name[eq + 2..]);
            name = &name[..eq + 1];
        }
        let Some(flag) = FLAGS.iter().find(|f| f.name.as_bytes() == name) else {
            if name == b"help" || name == b"h" {
                return Err((Exit::Help, None));
            }
            return Err((Exit::Error, Some([b"flag provided but not defined: -", name].concat())));
        };
        match flag.kind {
            Kind::Bool => {
                let v = match value {
                    None => true,
                    Some(v) => match parse_bool(v) {
                        Some(b) => b,
                        None => {
                            let msg = [
                                b"invalid boolean value ".as_slice(),
                                &go_quote(v),
                                b" for -",
                                name,
                                b": parse error",
                            ]
                            .concat();
                            return Err((Exit::Error, Some(msg)));
                        }
                    },
                };
                match flag.name {
                    "debug" => o.debug = v,
                    "video" => o.video = v,
                    _ => o.version = v,
                }
            }
            Kind::Str | Kind::Int => {
                let v: Vec<u8> = match value {
                    Some(v) => v.to_vec(),
                    None if i < args.len() => {
                        i += 1;
                        args[i - 1].clone()
                    }
                    None => {
                        return Err((Exit::Error, Some([b"flag needs an argument: -", name].concat())));
                    }
                };
                match flag.kind {
                    Kind::Str => match flag.name {
                        "cache" => o.cache_path = v,
                        "dups" => o.dups = v,
                        "originals" => o.originals = v,
                        "output" => o.output = v,
                        _ => o.unsorted = v,
                    },
                    _ => match parse_int(&v) {
                        Ok(n) => match flag.name {
                            "threshold" => o.threshold = n,
                            "scan-workers" => o.scan_workers = n,
                            _ => o.workers = n,
                        },
                        Err(e) => {
                            let msg = [
                                b"invalid value ".as_slice(),
                                &go_quote(&v),
                                b" for flag -",
                                name,
                                b": ",
                                e.as_bytes(),
                            ]
                            .concat();
                            return Err((Exit::Error, Some(msg)));
                        }
                    },
                }
            }
        }
    }
    Ok(())
}

/// Go's `strconv.ParseBool`.
fn parse_bool(v: &[u8]) -> Option<bool> {
    match v {
        b"1" | b"t" | b"T" | b"TRUE" | b"true" | b"True" => Some(true),
        b"0" | b"f" | b"F" | b"FALSE" | b"false" | b"False" => Some(false),
        _ => None,
    }
}

/// Go's `strconv.ParseInt(s, 0, 64)` with the flag package's error words.
pub fn parse_int(s: &[u8]) -> Result<i64, &'static str> {
    const SYNTAX: &str = "parse error";
    const RANGE: &str = "value out of range";
    if s.is_empty() {
        return Err(SYNTAX);
    }
    let (neg, body) = match s[0] {
        b'+' => (false, &s[1..]),
        b'-' => (true, &s[1..]),
        _ => (false, s),
    };
    if !underscore_ok(s) {
        return Err(SYNTAX);
    }
    let (base, digits): (u32, &[u8]) = if body.len() >= 2 && body[0] == b'0' {
        match body[1].to_ascii_lowercase() {
            b'x' => (16, &body[2..]),
            b'b' => (2, &body[2..]),
            b'o' => (8, &body[2..]),
            _ => (8, &body[1..]),
        }
    } else {
        (10, body)
    };
    if digits.is_empty() {
        return Err(SYNTAX);
    }
    let mut n: u64 = 0;
    let mut any = false;
    for &c in digits {
        if c == b'_' {
            continue;
        }
        let d = match c {
            b'0'..=b'9' => (c - b'0') as u32,
            b'a'..=b'z' => (c - b'a' + 10) as u32,
            b'A'..=b'Z' => (c - b'A' + 10) as u32,
            _ => return Err(SYNTAX),
        };
        if d >= base {
            return Err(SYNTAX);
        }
        any = true;
        n = match n.checked_mul(base as u64).and_then(|m| m.checked_add(d as u64)) {
            Some(m) => m,
            None => return Err(RANGE),
        };
    }
    if !any {
        return Err(SYNTAX);
    }
    if neg {
        if n > 1u64 << 63 {
            return Err(RANGE);
        }
        Ok((n as i64).wrapping_neg())
    } else {
        if n > i64::MAX as u64 {
            return Err(RANGE);
        }
        Ok(n as i64)
    }
}

/// Go's `underscoreOK`: underscores only between digits or after a prefix.
fn underscore_ok(s: &[u8]) -> bool {
    let mut saw = b'^';
    let mut i = 0;
    let s = if !s.is_empty() && (s[0] == b'-' || s[0] == b'+') { &s[1..] } else { s };
    let mut hex = false;
    if s.len() >= 2 && s[0] == b'0' && matches!(s[1].to_ascii_lowercase(), b'b' | b'o' | b'x') {
        i = 2;
        saw = b'0';
        hex = s[1].eq_ignore_ascii_case(&b'x');
    }
    while i < s.len() {
        let c = s[i];
        if c.is_ascii_digit() || (hex && c.is_ascii_hexdigit()) {
            saw = b'0';
        } else if c == b'_' {
            if saw != b'0' {
                return false;
            }
            saw = b'_';
        } else {
            if saw == b'_' {
                return false;
            }
            saw = b'!';
        }
        i += 1;
    }
    saw != b'_'
}

/// Go's `strconv.IsPrint`.
fn is_print(c: char) -> bool {
    let c = c as u32;
    crate::goprint::NOT_PRINT
        .binary_search_by(|&(lo, hi)| {
            if hi < c {
                std::cmp::Ordering::Less
            } else if lo > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_err()
}

/// Go's `strconv.Quote`.
pub fn go_quote(s: &[u8]) -> Vec<u8> {
    let mut out = vec![b'"'];
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        let ch = match std::str::from_utf8(&rest[..rest.len().min(4)]) {
            Ok(st) => st.chars().next(),
            Err(e) if e.valid_up_to() > 0 => std::str::from_utf8(&rest[..e.valid_up_to()]).unwrap().chars().next(),
            Err(_) => None,
        };
        let Some(c) = ch else {
            out.extend_from_slice(format!("\\x{:02x}", s[i]).as_bytes());
            i += 1;
            continue;
        };
        i += c.len_utf8();
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\x07' => out.extend_from_slice(b"\\a"),
            '\x08' => out.extend_from_slice(b"\\b"),
            '\x0c' => out.extend_from_slice(b"\\f"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\x0b' => out.extend_from_slice(b"\\v"),
            c if (c as u32) < 0x20 || c == '\x7f' => out.extend_from_slice(format!("\\x{:02x}", c as u32).as_bytes()),
            c if !is_print(c) && (c as u32) < 0x10000 => out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes()),
            c if !is_print(c) => out.extend_from_slice(format!("\\U{:08x}", c as u32).as_bytes()),
            c => {
                let mut b = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            }
        }
    }
    out.push(b'"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<Vec<u8>> {
        v.iter().map(|s| s.as_bytes().to_vec()).collect()
    }

    fn parsed(v: &[&str]) -> Options {
        let mut o = defaults(b"/c".to_vec(), 4);
        assert!(parse(&args(v), &mut o).is_ok());
        o
    }

    fn err(v: &[&str]) -> String {
        let mut o = defaults(b"/c".to_vec(), 4);
        match parse(&args(v), &mut o) {
            Err((Exit::Error, Some(m))) => String::from_utf8(m).unwrap(),
            _ => panic!("expected error"),
        }
    }

    #[test]
    fn forms() {
        let o = parsed(&["--originals=/o", "-unsorted", "/u", "--dups", "/d", "-workers=0x10", "--debug", "--threshold", "3"]);
        assert_eq!(o.originals, b"/o");
        assert_eq!(o.unsorted, b"/u");
        assert_eq!(o.dups, b"/d");
        assert_eq!(o.workers, 16);
        assert_eq!(o.threshold, 3);
        assert!(o.debug);
        let o = parsed(&["--version=false", "x", "--originals=/o"]);
        assert!(!o.version);
        assert!(o.originals.is_empty());
        let o = parsed(&["--", "--originals=/o"]);
        assert!(o.originals.is_empty());
        let o = parsed(&["--originals=a=b", "--threshold=-1"]);
        assert_eq!(o.originals, b"a=b");
        assert_eq!(o.threshold, -1);
    }

    #[test]
    fn errors() {
        assert_eq!(err(&["--nope"]), "flag provided but not defined: -nope");
        assert_eq!(err(&["---x"]), "bad flag syntax: ---x");
        assert_eq!(err(&["--originals"]), "flag needs an argument: -originals");
        assert_eq!(err(&["--workers=abc"]), "invalid value \"abc\" for flag -workers: parse error");
        assert_eq!(
            err(&["--workers=99999999999999999999"]),
            "invalid value \"99999999999999999999\" for flag -workers: value out of range"
        );
        assert_eq!(err(&["--debug=yes"]), "invalid boolean value \"yes\" for -debug: parse error");
        let mut o = defaults(Vec::new(), 1);
        assert!(matches!(parse(&args(&["-h"]), &mut o), Err((Exit::Help, None))));
    }

    #[test]
    fn ints() {
        assert_eq!(parse_int(b"10"), Ok(10));
        assert_eq!(parse_int(b"010"), Ok(8));
        assert_eq!(parse_int(b"0b101"), Ok(5));
        assert_eq!(parse_int(b"0o17"), Ok(15));
        assert_eq!(parse_int(b"1_000"), Ok(1000));
        assert_eq!(parse_int(b"-9223372036854775808"), Ok(i64::MIN));
        assert_eq!(parse_int(b"9223372036854775808"), Err("value out of range"));
        assert_eq!(parse_int(b"1__0"), Err("parse error"));
        assert_eq!(parse_int(b"0x"), Err("parse error"));
        assert_eq!(parse_int(b"08"), Err("parse error"));
        assert_eq!(parse_int(b" 1"), Err("parse error"));
        // Expected values from Go's strconv.ParseInt(s, 0, 64).
        assert_eq!(parse_int(b"0x1F"), Ok(31));
        assert_eq!(parse_int(b"0XaB"), Ok(171));
        assert_eq!(parse_int(b"0xff"), Ok(255));
        assert_eq!(parse_int(b"0b_1"), Ok(1));
        assert_eq!(parse_int(b"_1"), Err("parse error"));
        assert_eq!(parse_int(b"1_"), Err("parse error"));
        assert_eq!(parse_int(b"0x_1f"), Ok(31));
        assert_eq!(parse_int(b"-_1"), Err("parse error"));
        assert_eq!(parse_int(b"+0x_1"), Ok(1));
        assert_eq!(parse_int(b"0_7"), Ok(7));
        assert_eq!(parse_int(b"9223372036854775807"), Ok(9223372036854775807));
        assert_eq!(parse_int(b"-9223372036854775809"), Err("value out of range"));
        assert_eq!(parse_int(b"0xG"), Err("parse error"));
        assert_eq!(parse_int(b"1a"), Err("parse error"));
        assert_eq!(parse_int(b"0x1_"), Err("parse error"));
        assert_eq!(parse_int(b"1_2_3"), Ok(123));
        assert_eq!(parse_int(b"0b2"), Err("parse error"));
        assert_eq!(parse_int(b"0o8"), Err("parse error"));
        assert_eq!(parse_int(b"-0b11"), Ok(-3));
        assert_eq!(parse_int(b"0x7FFFFFFFFFFFFFFF"), Ok(9223372036854775807));
        assert_eq!(parse_int(b"0x8000000000000000"), Err("value out of range"));
        assert_eq!(parse_int(b"-0x8000000000000000"), Ok(i64::MIN));
        assert_eq!(parse_int(b"0x_"), Err("parse error"));
        assert_eq!(parse_int(b"1__2"), Err("parse error"));
        assert_eq!(parse_int(b"0o_7"), Ok(7));
        assert_eq!(parse_int(b"+_1"), Err("parse error"));
    }
    #[test]
    fn usage_matches_go() {
        // Go's `-h` for the same defaults, the cache file name aside, plus
        // -scan-workers, which Go did not have.
        let want = "Usage of mltlint:
  -cache string
    \tPath to cache database (default \"/root/.cache/mltlint/cache.db\")
  -debug
    \tVerbose logging to stderr
  -dups string
    \tDirectory for move destinations (required)
  -originals string
    \tDirectory with existing originals (required)
  -output string
    \tWhere to write mltlint.json/sh (default \".\")
  -scan-workers int
    \tNumber of files read in parallel while scanning (default 1)
  -threshold int
    \tMax phash Hamming distance for a doubtful match (0 = exact only)
  -unsorted string
    \tDirectory with files to check (required)
  -version
    \tPrint version and exit
  -video
    \tAlso find similar videos (needs ffmpeg and ffprobe in PATH)
  -workers int
    \tNumber of parallel workers (default 4)
";
        let o = defaults(b"/root/.cache/mltlint/cache.db".to_vec(), 4);
        assert_eq!(String::from_utf8(usage(b"mltlint", &o)).unwrap(), want);
    }

    #[test]
    fn usage_hides_zero_defaults() {
        // Like Go, an empty string or a zero int prints no "(default ...)".
        let o = defaults(Vec::new(), 0);
        let u = String::from_utf8(usage(b"p", &o)).unwrap();
        assert!(u.contains("\tPath to cache database\n"), "{u}");
        assert!(u.contains("\tNumber of parallel workers\n"), "{u}");
        assert!(u.contains("(default \".\")"), "{u}");
    }

    #[test]
    fn bools_and_signs() {
        for v in ["1", "t", "T", "TRUE", "true", "True"] {
            assert!(parsed(&[&format!("--debug={v}")]).debug, "{v}");
        }
        for v in ["0", "f", "F", "FALSE", "false", "False"] {
            assert!(!parsed(&["--debug", &format!("--debug={v}")]).debug, "{v}");
        }
        assert_eq!(parse_int(b"+5"), Ok(5));
        assert_eq!(parse_int(b"-0x10"), Ok(-16));
        // A non-flag argument longer than one character also stops parsing.
        let o = parsed(&["abc", "--originals=/o"]);
        assert!(o.originals.is_empty());
        let o = parsed(&["-", "--originals=/o"]);
        assert!(o.originals.is_empty());
    }
    #[test]
    fn go_quote_matches_go() {
        // Pairs from Go's strconv.Quote; the cache path is shown this way in usage.
        let cases: &[(&[u8], &[u8])] = &[
        (b"/a b/c.db", b"\x22/a b/c.db\x22"),
        (b"q\x22\x5c", b"\x22q\x5c\x22\x5c\x5c\x22"),
        (b"\x07\x08\x0c\x0a\x0d\x09\x0b", b"\x22\x5ca\x5cb\x5cf\x5cn\x5cr\x5ct\x5cv\x22"),
        (b"\x00\x1f\x7f", b"\x22\x5cx00\x5cx1f\x5cx7f\x22"),
        (b"\xc3\xa9\xe6\x97\xa5\xe6\x9c\xac", b"\x22\xc3\xa9\xe6\x97\xa5\xe6\x9c\xac\x22"),
        (b"\xc2\xa0\xc2\xad\xe2\x80\xa8\xe2\x80\xa9\xef\xbb\xbf", b"\x22\x5cu00a0\x5cu00ad\x5cu2028\x5cu2029\x5cufeff\x22"),
        (b"\xf0\x9f\x98\x80", b"\x22\xf0\x9f\x98\x80\x22"),
        (b"\xff", b"\x22\x5cxff\x22"),
        (b"a\xe6\x97", b"\x22a\x5cxe6\x5cx97\x22"),
        (b"\xe6\x97\xa5\xff", b"\x22\xe6\x97\xa5\x5cxff\x22"),
        (b"\xc2\x85\xc2\x9f", b"\x22\x5cu0085\x5cu009f\x22"),
        (b"<>&", b"\x22<>&\x22"),
        (b"\xf3\xa0\x80\x81", b"\x22\x5cU000e0001\x22"),
        ];
        for &(input, want) in cases {
            assert_eq!(go_quote(input), want.to_vec(), "{:?}", String::from_utf8_lossy(input));
        }
    }
}
