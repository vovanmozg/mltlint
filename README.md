# mltlint

Like [rmlint](https://github.com/sahib/rmlint), but for visually similar images. Uses perceptual hashing instead of byte-exact comparison, so it catches re-compressed and re-saved duplicates too.

Scans an **unsorted** directory, compares against **originals**, and generates a shell script to move duplicates out.

## Motivation

I keep all my photos organized by year on a personal NAS. When adding new photos — say, from my wife's phone — some of them are already in the archive. I don't want duplicates, but I can't just compare bytes: the same photo might have been rotated, re-compressed, or re-saved with different metadata.

rmlint is great for finding exact copies, but it misses these cases. mltlint solves this by comparing how images *look*, not how they're stored.

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/vovanmozg/mltlint/main/install.sh | bash
```

Or download a binary from [Releases](../../releases), or build from source:

```bash
cargo build --release
# binary: target/release/mltlint
```

## Usage

```bash
mltlint --originals=/path/to/originals --unsorted=/path/to/unsorted --dups=/path/to/dups
```

This produces two files:
- `mltlint.json` — machine-readable report
- `mltlint.sh` — review and run to move duplicates

### Flags

| Flag | Default | Description |
|------|---------|-------------|
| `--originals` | required | Directory with existing originals |
| `--unsorted` | required | Directory with files to check |
| `--dups` | required | Destination directory for duplicates |
| `--output` | `.` | Where to write mltlint.json/sh |
| `--cache` | `~/.cache/mltlint/cache.db` | Path to phash cache |
| `--workers` | NumCPU | Number of parallel workers |
| `--scan-workers` | 1 | Number of files read in parallel while scanning |
| `--debug` | false | Verbose logging to stderr |
| `--threshold` | 0 | Max pHash distance for a doubtful match (0 = exact only) |
| `--video` | false | Also find similar videos (needs `ffmpeg` and `ffprobe` in PATH) |

## How it works

1. Scans originals and computes perceptual hashes (DCT-based pHash)
2. Scans unsorted files and compares against originals
3. Classifies matches: **similar** (distance=0), **doubtful** (distance 1-2), or unique
4. Byte-identical files are detected via MD5 fast path without computing pHash

Computing perceptual hashes is CPU-heavy, so mltlint caches them in a local database. The first run takes longer, but subsequent runs skip already-hashed files and finish much faster.

Large JPEGs are decoded straight at 1/2, 1/4 or 1/8 of their size, which makes hashing them about twice as fast. Their hashes differ slightly from those of the Go version (2.0.1), so the cache keeps them in a section of its own (`phash-v2`): with a cache left by the Go version, every file is hashed once more.

## Videos (`--video`)

Without the flag mltlint works on images only and does not need ffmpeg. With it, mltlint checks at start that `ffmpeg` and `ffprobe` (5.1 or newer) run, and exits with code 1 if they don't.

Each video is described by the number of frames in its video stream and 10 of those frames, one in the middle of each tenth: with 1000 frames, frames 50, 150, …, 950. Each is decoded exactly and turned as a player shows it. Each frame gets the same pHash as an image, from the luma plane exactly as decoded, so ffmpeg versions give the same hashes. Picking frames by number, not by seconds, means a remux or another audio track (which change the file's duration by milliseconds) still gives the same frames.

Two videos match when their frame counts differ by at most 1% (a re-encode may add a frame or two; clips under 100 frames must be equal) and at least 8 of the 10 frames, compared position by position, are within `--threshold`. The distance is the 8th smallest frame distance; levels and score are the same as for images. A rotated original is checked too. Hashes are cached; the cache key includes the ffmpeg version, so an upgrade takes the frames again.

## Example output

```
# Duplicate(s):
    original '/photos/originals/IMG_1234.jpg'
    similar  '/photos/unsorted/copy.jpg' (dist=0)
    similar  '/photos/unsorted/resaved.jpg' (dist=0)

==> In total 150 files, whereof 12 are duplicates in 5 groups.
==> This equals 45.20 KB of duplicates which could be moved.
==> Scanning took in total 2.3s.
```

## Supported formats

jpg, jpeg, png, gif, bmp, tif, tiff, webp

With `--video`: mp4, m4v, mov, 3gp, mkv, webm, avi, wmv, asf, flv, mpg, mpeg, ts, mts, m2ts, ogv (whatever the installed ffmpeg can decode)

## Credits

Inspired by [rmlint](https://github.com/sahib/rmlint).
