# Rust port

mltlint was ported from Go (version 2.0.1) to Rust (version 3.1.0). Flags, output files,
console text, progress lines, exit codes and the default cache path are the
same. The image decoders (JPEG, PNG, GIF, BMP, WebP) and the resize are ports
of Go's own, so the hashes are the same as Go's, except for large JPEGs: these
are decoded straight at a reduced size (see Speed), and their hashes differ
slightly. The cache is the same bbolt file (`~/.cache/mltlint/cache.db`), but
the hashes go to their own bucket (`phash-v2`): Go's entries are not read and
are left untouched, so the two versions can still share one file.

## Tests

```bash
cargo test --release
```

- unit tests per module (path functions, flags and `-h` text, number parsing, JSON encoder, output directory creation, comparator, cache, progress); expected values come from the Go version or Go's standard library;
- golden tests: JSON, shell and console output compared byte for byte with files produced by the Go version (`tests/golden/`);
- `tests/scanner.rs`: ported from Go's scanner and comparator tests;
- `tests/e2e.rs`: runs the binary on the Go test images, including hashes checked against Go's values, and checks the CLI: flags, exit codes, signals, progress (with and without a terminal), cache location, atomic writes, `args`, `cwd` and inode fields in the JSON;
- `tests/requirements.rs`: every requirement in `docs/REQUIREMENTS.md` lists its tests as `file:test_name`; this test fails if a requirement has no test or a listed test does not exist.

Tests ported from Go keep the Go names in snake case (`TestScan_FIND` → `scan_find`). `cargo clippy --all-targets` gives no warnings.

The tests were checked with [cargo-mutants](https://mutants.rs): for the scanner, comparator, cache, report, progress, flags, hashing and `main.rs`, it changes the code one operator at a time and checks that some test fails.

Test images are stored XOR-ed with 0xA5 (`tests/fixtures/e2e/*.xor`) so that
file sync tools don't rewrite them.

`examples/hashdump.rs` prints the four rotation hashes for any files, in the
format of the Go checker, to compare the two versions on your own photos:
`cargo run --release --example hashdump -- FILE...`.

## Speed

On 4 cores the Rust version is about 4 times faster than Go on a cold
cache. The output stays byte for byte the same:

- the turned copies of an original (90°, 180°, 270°) are not built: the
  resize reads the source through the turn, which gives the same bytes;
- the resize filters run with taps that land on the same pixel merged, and
  chroma rows are filtered once per chroma row; the integer arithmetic is
  Go's, and its sums do not depend on order;
- the JPEG IDCT, the colour conversion and the resize use AVX2 where the CPU
  has it, with the same int32 arithmetic as Go;
- each file's MD5 and hash are computed once per run, and the MD5s that the
  comparison will need are computed in parallel before it.

Large JPEGs go faster still, at the cost of hashes that differ slightly from
Go's. Most of the time on a camera photo went to reading the compressed data
and the full-size IDCT, only for the resize to shrink the picture to 64×64.
So:

- a JPEG whose width and height are both divisible by 2, 4 or 8 is decoded
  straight at 1/2, 1/4 or 1/8 of its size: the smallest of these whose shorter
  side is still at least 256 pixels. Each reduced pixel is the exact mean of
  its cell in the full picture, computed from the block's coefficients. The
  cell grid lines up with the 64×64 resize, so the hash stays close to the
  full-size one. Other JPEGs, and all other formats, are decoded at full size
  as before;
- blocks of sequential scans are read by a fast entropy decoder: it reads 64
  bits at a time from the scan with stuffed bytes removed and falls back to
  the plain decoder near the end of the data and on anything unusual. It gives
  exactly the same coefficients and errors as the plain one.

On 12 to 16 MP camera photos this halves the time again: 3.2 s instead of
6.7 s for a cold run that Go does in 36.7 s. Other formats run as fast as
before.

Unit tests compare each fast path with the plain one, and the four hashes were
checked against the plain version on 14,665 files (JPEG, PNG, GIF, BMP, WebP,
broken files included); for the fast entropy decoder this check ran with the
reduced decode turned off.

The reduced decode was checked on real photos: 414 originals (114 camera
photos of 12 to 16 MP from Open Images and 300 photos of 1024 px) and 5,468
files to sort: 4,368 copies of the originals (recompressed, progressive,
smaller, enlarged, PNG, turned) and 1,100 other photos. With the default
threshold 0 the full-size version misses 196 copies and the reduced one 179;
with threshold 4 they miss 5 and 6, with threshold 8 both miss 1. Neither
version matched any of the other photos at any of these thresholds.

## Differences from the Go version

- **Hashes of large JPEGs** differ slightly from Go's (see Speed), and the
  cache keeps them in the `phash-v2` bucket instead of Go's `phash-v1`. The
  first run after switching from Go hashes every file again.
- **Version and new flags.** The version is 3.1.0 (Go: 2.0.1), in `--version`
  and in the JSON header. `--version` also names the branch and commit, as in
  `mltlint 3.1.0 (rust, fast-phash 1234567)`. `--scan-workers` (default 1)
  reads files on several threads while scanning; Go had no such flag. Ctrl+C
  stops the directory walk too, and a second Ctrl+C exits at once; in Go the
  walk ran to the end.
- **Empty images (0×N or N×0).** Go's hash for these is arbitrary (goimagehash
  reuses a pooled pixel buffer); here it is 0.
- **Malformed files that crash Go.** Some broken files (for example paletted
  images with out-of-range indexes) make the Go version panic and the whole run
  dies. Here such a file is reported as ignored and the run goes on (exit 2).
- **Error texts** for broken files may be worded slightly differently.
- **Broken unsorted files are not compared** (since 3.0.1). Go gave a file
  that failed to decode hash 0 and compared it anyway, so it matched
  solid-black originals and was moved to dups. Here it is counted as ignored
  and stays in unsorted.
- Kept as in Go on purpose: paths containing `'` are not escaped in
  `mltlint.sh`.
