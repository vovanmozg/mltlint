//! Perceptual-hash cache keyed by (path, mtime, size).
//!
//! The file is a bbolt database in the same layout as the Go version's:
//! key `[mtime: 8 bytes BE][size: 8 bytes BE][path]`, value the hash as 8
//! bytes BE. A lookup hits only when path, mtime and size all match, and
//! storing a hash drops any older entry for the same path.
//!
//! Large JPEGs are hashed from a reduced decode (see `hash::MIN_SIDE`), so
//! some hashes differ from the Go version's. They go to bucket `phash-v2`;
//! Go's bucket `phash-v1` in the same file is left alone, so both versions
//! can still share one `cache.db` without reading each other's hashes.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use bbolt_rs::{Bolt, BucketApi, BucketRwApi, DbApi, DbRwAPI, TxApi, TxRwRefApi};

const BUCKET: &[u8] = b"phash-v2";

pub struct Cache {
    db: Mutex<Bolt>,
    /// path -> keys stored for it, so that storing a hash can drop the older
    /// entries without scanning the bucket (Go scans it on every store).
    keys: Mutex<HashMap<Vec<u8>, Vec<Vec<u8>>>>,
}

/// Go's `makeKey`: `[mtime][size][path]`, big-endian.
fn make_key(path: &[u8], mtime: i64, size: i64) -> Vec<u8> {
    [&mtime.to_be_bytes()[..], &size.to_be_bytes(), path].concat()
}

/// A bbolt error worded like Go's bbolt.
fn bolt_err(path: &Path, e: bbolt_rs::Error) -> String {
    use bbolt_rs::Error as E;
    match e {
        E::InvalidDatabase(_) => "invalid database".to_string(),
        E::VersionMismatch => "version mismatch".to_string(),
        E::ChecksumMismatch => "checksum error".to_string(),
        E::FileSizeTooSmall(n) => format!("file size too small {n}"),
        E::IO(io) => {
            let msg = match io.raw_os_error() {
                Some(code) => {
                    let s = unsafe { std::ffi::CStr::from_ptr(libc::strerror(code)) }.to_string_lossy().into_owned();
                    let mut c = s.chars();
                    match c.next() {
                        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
                        None => s,
                    }
                }
                None => io.to_string(),
            };
            format!("open {}: {msg}", path.display())
        }
        e => e.to_string(),
    }
}

impl Cache {
    /// Opens (or creates) the cache file and makes sure the bucket exists.
    /// Like bbolt, waits while another process (Go or Rust) holds the file.
    pub fn open(path: &Path) -> Result<Cache, String> {
        // bbolt.Open(path, 0600): a new file is readable by its owner only.
        {
            use std::os::unix::fs::OpenOptionsExt;
            match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(bolt_err(path, e.into())),
            }
        }
        // A file that is not a bbolt database can make the library panic;
        // report it as an invalid database instead.
        let mut db = crate::hash::guarded(|| Ok(Bolt::open(path).map_err(|e| bolt_err(path, e))))
            .unwrap_or_else(|_| Err("invalid database".to_string()))?;
        db.update(|mut tx| {
            tx.create_bucket_if_not_exists(BUCKET)?;
            Ok(())
        })
        .map_err(|e| bolt_err(path, e))?;
        let mut keys: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
        db.view(|tx| {
            if let Some(b) = tx.bucket(BUCKET) {
                for (k, _) in b.iter_entries() {
                    if k.len() >= 16 {
                        keys.entry(k[16..].to_vec()).or_default().push(k.to_vec());
                    }
                }
            }
            Ok(())
        })
        .map_err(|e| bolt_err(path, e))?;
        Ok(Cache { db: Mutex::new(db), keys: Mutex::new(keys) })
    }

    /// Returns the cached hash for (path, mtime, size), if any.
    pub fn get(&self, path: &[u8], mtime: i64, size: i64) -> Option<u64> {
        let key = make_key(path, mtime, size);
        let db = self.db.lock().unwrap().clone();
        let mut out = None;
        let _ = db.view(|tx| {
            if let Some(b) = tx.bucket(BUCKET) {
                if let Some(v) = b.get(&key) {
                    out = v.get(..8).map(|v| u64::from_be_bytes(v.try_into().unwrap()));
                }
            }
            Ok(())
        });
        out
    }

    /// Stores hashes for several keys in one transaction, dropping any older
    /// entries for the same paths.
    pub fn set_many(&self, entries: &[(&[u8], i64, i64, u64)]) -> Result<(), String> {
        let mut keys = self.keys.lock().unwrap();
        let mut db = self.db.lock().unwrap();
        let mut stored: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        db.update(|mut tx| {
            stored.clear();
            let mut b = tx.bucket_mut(BUCKET).ok_or(bbolt_rs::Error::BucketNotFound)?;
            for &(path, mtime, size, hash) in entries {
                let key = make_key(path, mtime, size);
                for old in keys.get(path).into_iter().flatten() {
                    if *old != key {
                        b.delete(old)?;
                    }
                }
                b.put(&key, hash.to_be_bytes())?;
                stored.push((path.to_vec(), key));
            }
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        for (path, key) in stored {
            keys.insert(path, vec![key]);
        }
        Ok(())
    }

    /// Stores one hash.
    pub fn set(&self, path: &[u8], mtime: i64, size: i64, hash: u64) -> Result<(), String> {
        self.set_many(&[(path, mtime, size, hash)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mltlint-cache-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("cache.db")
    }

    // Ported from the Go project's internal/cache/cache_test.go; named
    // after the requirements in docs/REQUIREMENTS.md.

    #[test]
    fn cache_miss() {
        let c = Cache::open(&tmp("req-miss")).unwrap();
        assert_eq!(c.get(b"/no/such/file", 100, 12345), None);
    }

    #[test]
    fn cache_hit() {
        let c = Cache::open(&tmp("req-hit")).unwrap();
        c.set(b"/some/file.jpg", 100, 12345, 9876543210).unwrap();
        assert_eq!(c.get(b"/some/file.jpg", 100, 12345), Some(9876543210));
    }

    #[test]
    fn cache_inv_mtime() {
        let c = Cache::open(&tmp("req-mtime")).unwrap();
        c.set(b"/some/file.jpg", 100, 12345, 9876543210).unwrap();
        assert_eq!(c.get(b"/some/file.jpg", 200, 12345), None); // different mtime
    }

    #[test]
    fn cache_inv_size() {
        let c = Cache::open(&tmp("req-size")).unwrap();
        c.set(b"/some/file.jpg", 100, 12345, 9876543210).unwrap();
        assert_eq!(c.get(b"/some/file.jpg", 100, 99999), None); // different size
    }

    #[test]
    fn cache_upd() {
        let c = Cache::open(&tmp("req-upd")).unwrap();
        c.set(b"/some/file.jpg", 100, 12345, 111).unwrap();
        c.set(b"/some/file.jpg", 200, 12345, 222).unwrap();
        assert_eq!(c.get(b"/some/file.jpg", 200, 12345), Some(222));
        assert_eq!(c.get(b"/some/file.jpg", 100, 12345), None); // old entry gone
    }

    #[test]
    fn persists_across_open() {
        let p = tmp("persist");
        {
            let c = Cache::open(&p).unwrap();
            c.set(b"/a.jpg", 1, 2, 3).unwrap();
        }
        let c = Cache::open(&p).unwrap();
        assert_eq!(c.get(b"/a.jpg", 1, 2), Some(3));
    }

    // The Go version's cache file stays usable: tests/fixtures/go-cache.db
    // was written by Go with go.etcd.io/bbolt v1.4.3. Its hashes are not
    // read (some are computed differently here), and writing ours leaves
    // them in place for Go.
    #[test]
    fn shares_go_file() {
        let p = tmp("go-file");
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/go-cache.db"), &p).unwrap();
        {
            let c = Cache::open(&p).unwrap();
            assert_eq!(c.get(b"a/b.jpg", 1700000000, 1234), None);
            assert_eq!(c.get(b"a/b.jpg\x00r90", 1700000000, 1234), None);
            c.set(b"a/b.jpg", 1700000000, 1234, 7).unwrap();
            assert_eq!(c.get(b"a/b.jpg", 1700000000, 1234), Some(7));
        }
        let db = Bolt::open(&p).unwrap();
        let mut go = None;
        db.view(|tx| {
            let b = tx.bucket(b"phash-v1").unwrap();
            let key = make_key(b"a/b.jpg", 1700000000, 1234);
            go = b.get(&key).map(|v| u64::from_be_bytes(v[..8].try_into().unwrap()));
            Ok(())
        })
        .unwrap();
        assert_eq!(go, Some(0x0123456789abcdef));
    }

    // A new file has bbolt's magic, so Go opens it, and mode 0600 as in Go.
    #[test]
    fn new_file_is_go_bbolt() {
        use std::os::unix::fs::PermissionsExt;
        let p = tmp("new-file");
        Cache::open(&p).unwrap().set(b"/a.jpg", 1, 2, 3).unwrap();
        let data = std::fs::read(&p).unwrap();
        assert_eq!(data[16..20], 0xED0CDAEDu32.to_le_bytes());
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
