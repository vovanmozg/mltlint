//! Go's `path/filepath` helpers (Unix flavour) on raw byte paths.
//!
//! Paths are kept as bytes, like Go strings, so file names that are not valid
//! UTF-8 survive the round trip into the reports unchanged.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Borrow a byte path as a `Path` for system calls.
pub fn as_path(p: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(p))
}

/// Go's `filepath.Clean`.
pub fn clean(path: &[u8]) -> Vec<u8> {
    if path.is_empty() {
        return b".".to_vec();
    }
    let rooted = path[0] == b'/';
    let n = path.len();
    let mut out: Vec<u8> = Vec::with_capacity(n);
    let mut r = 0;
    let mut dotdot = 0;
    if rooted {
        out.push(b'/');
        r = 1;
        dotdot = 1;
    }
    while r < n {
        if path[r] == b'/' || (path[r] == b'.' && (r + 1 == n || path[r + 1] == b'/')) {
            // Empty element or ".".
            r += 1;
        } else if path[r] == b'.' && path[r + 1] == b'.' && (r + 2 == n || path[r + 2] == b'/') {
            r += 2;
            if out.len() > dotdot {
                let mut w = out.len() - 1;
                while w > dotdot && out[w] != b'/' {
                    w -= 1;
                }
                out.truncate(w);
            } else if !rooted {
                if !out.is_empty() {
                    out.push(b'/');
                }
                out.extend_from_slice(b"..");
                dotdot = out.len();
            }
        } else {
            if (rooted && out.len() != 1) || (!rooted && !out.is_empty()) {
                out.push(b'/');
            }
            while r < n && path[r] != b'/' {
                out.push(path[r]);
                r += 1;
            }
        }
    }
    if out.is_empty() {
        out.push(b'.');
    }
    out
}

/// Go's `filepath.Join` for two elements.
pub fn join(a: &[u8], b: &[u8]) -> Vec<u8> {
    if a.is_empty() && b.is_empty() {
        return Vec::new();
    }
    if a.is_empty() {
        return clean(b);
    }
    if b.is_empty() {
        return clean(a);
    }
    let mut s = a.to_vec();
    s.push(b'/');
    s.extend_from_slice(b);
    clean(&s)
}

/// Go's `filepath.Dir`.
pub fn dir(path: &[u8]) -> Vec<u8> {
    let i = path.iter().rposition(|&c| c == b'/').map(|i| i + 1).unwrap_or(0);
    clean(&path[..i])
}

/// Go's `filepath.Base`.
pub fn base(path: &[u8]) -> Vec<u8> {
    if path.is_empty() {
        return b".".to_vec();
    }
    let mut p = path;
    while p.len() > 1 && p[p.len() - 1] == b'/' {
        p = &p[..p.len() - 1];
    }
    if let Some(i) = p.iter().rposition(|&c| c == b'/') {
        if p.len() > 1 || i != 0 {
            p = &p[i + 1..];
        }
    }
    if p.is_empty() {
        return b"/".to_vec();
    }
    p.to_vec()
}

/// Go's `filepath.Ext`.
pub fn ext(path: &[u8]) -> &[u8] {
    let mut i = path.len();
    while i > 0 && path[i - 1] != b'/' {
        i -= 1;
        if path[i] == b'.' {
            return &path[i..];
        }
    }
    &[]
}

/// Go's `filepath.Rel` (Unix).
pub fn rel(basepath: &[u8], targpath: &[u8]) -> Result<Vec<u8>, String> {
    let base = clean(basepath);
    let targ = clean(targpath);
    if targ == base {
        return Ok(b".".to_vec());
    }
    let base: &[u8] = if base == b"." { b"" } else { &base };
    let targ: &[u8] = if targ == b"." { b"" } else { &targ };
    let base_slashed = !base.is_empty() && base[0] == b'/';
    let targ_slashed = !targ.is_empty() && targ[0] == b'/';
    if base_slashed != targ_slashed {
        return Err("Rel: can't make target relative to base".into());
    }
    let bl = base.len();
    let tl = targ.len();
    let (mut b0, mut bi, mut t0, mut ti) = (0, 0, 0, 0);
    loop {
        while bi < bl && base[bi] != b'/' {
            bi += 1;
        }
        while ti < tl && targ[ti] != b'/' {
            ti += 1;
        }
        if targ[t0..ti] != base[b0..bi] {
            break;
        }
        if bi < bl {
            bi += 1;
        }
        if ti < tl {
            ti += 1;
        }
        b0 = bi;
        t0 = ti;
        if b0 >= bl && t0 >= tl {
            break;
        }
    }
    if &base[b0..bi] == b".." {
        return Err("Rel: can't make target relative to base".into());
    }
    if b0 != bl {
        let seps = base[b0..bl].iter().filter(|&&c| c == b'/').count();
        let mut buf = b"..".to_vec();
        for _ in 0..seps {
            buf.extend_from_slice(b"/..");
        }
        if t0 != tl {
            buf.push(b'/');
            buf.extend_from_slice(&targ[t0..]);
        }
        return Ok(buf);
    }
    Ok(targ[t0..].to_vec())
}

/// Go's `strings.ToLower`, enough to compare file extensions: Go uses simple
/// one-to-one case mapping, so `İ` becomes `i`, which Rust's full mapping does
/// not do.
pub fn to_lower(s: &[u8]) -> Vec<u8> {
    let st = String::from_utf8_lossy(s);
    let mut out = String::with_capacity(st.len());
    for c in st.chars() {
        if c == '\u{130}' {
            out.push('i');
        } else {
            let mut l = c.to_lowercase();
            match (l.next(), l.next()) {
                (Some(a), None) => out.push(a),
                _ => out.push(c),
            }
        }
    }
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: Vec<u8>) -> String {
        String::from_utf8(v).unwrap()
    }

    #[test]
    fn clean_cases() {
        for (i, o) in [
            ("", "."),
            ("abc", "abc"),
            ("abc/def", "abc/def"),
            (".", "."),
            ("..", ".."),
            ("../..", "../.."),
            ("../../abc", "../../abc"),
            ("/abc", "/abc"),
            ("/", "/"),
            ("abc/", "abc"),
            ("abc/def/", "abc/def"),
            ("abc//def//ghi", "abc/def/ghi"),
            ("//abc", "/abc"),
            ("abc/./def", "abc/def"),
            ("/./abc/def", "/abc/def"),
            ("abc/def/ghi/../jkl", "abc/def/jkl"),
            ("abc/def/../ghi/../jkl", "abc/jkl"),
            ("abc/def/..", "abc"),
            ("abc/def/../..", "."),
            ("/abc/def/../..", "/"),
            ("abc/def/../../..", ".."),
            ("/abc/def/../../..", "/"),
            ("abc/def/../../../ghi/jkl/../../../mno", "../../mno"),
            ("/../abc", "/abc"),
            ("a/../b:/../../c", "../c"),
        ] {
            assert_eq!(s(clean(i.as_bytes())), o, "clean({i:?})");
        }
    }

    #[test]
    fn rel_cases() {
        for (b, t, o) in [
            ("a/b", "a/b", "."),
            ("a/b/.", "a/b", "."),
            ("a/b", "a/b/.", "."),
            ("./a/b", "a/b", "."),
            ("a/b", "./a/b", "."),
            ("ab/cd", "ab/cde", "../cde"),
            ("ab/cd", "ab/c", "../c"),
            ("a/b", "a/b/c/d", "c/d"),
            ("a/b", "a/b/../c", "../c"),
            ("a/b/../c", "a/b", "../b"),
            ("a/b/c", "a/c/d", "../../c/d"),
            ("a/b", "c/d", "../../c/d"),
            ("a/b/c/d", "a/b", "../.."),
            ("a/b/c/d", "a/b/", "../.."),
            (".", "a/b", "a/b"),
            ("/a/b", "/a/b/c", "c"),
            ("/", "/a/b", "a/b"),
            ("testdata/media/", "testdata/media/x/1.jpg", "x/1.jpg"),
        ] {
            assert_eq!(s(rel(b.as_bytes(), t.as_bytes()).unwrap()), o, "rel({b:?},{t:?})");
        }
        assert!(rel(b"a", b"/a").is_err());
        assert!(rel(b"..", b"a").is_err());
        assert!(rel(b"../a", b"b").is_err());
    }

    #[test]
    fn ext_base_dir() {
        assert_eq!(ext(b"a/b.JPG"), b".JPG");
        assert_eq!(ext(b"a.b/c"), b"");
        assert_eq!(ext(b".jpg"), b".jpg");
        assert_eq!(s(base(b"a/b/")), "b");
        assert_eq!(s(base(b"/")), "/");
        assert_eq!(s(dir(b"/home/x/.cache/mltlint/cache.db")), "/home/x/.cache/mltlint");
        assert_eq!(s(dir(b"cache.db")), ".");
        assert_eq!(s(join(b".", b"a.jpg")), "a.jpg");
        assert_eq!(s(join(b"testdata/media/", b"1.jpg")), "testdata/media/1.jpg");
        assert_eq!(to_lower("x.TİF".as_bytes()), b"x.tif");
    }
}
