# mlt3 Requirements

mltlint — CLI utility that scans an unsorted directory, finds images that are duplicates or near-duplicates of images in an originals directory, and generates a JSON report and shell script for moving duplicates. Works natively (no Docker).

This is the Rust port. Each requirement lists the Rust tests that cover it as `file:test_name`; `tests/requirements.rs` fails if a requirement has no test or a reference points to a test that does not exist. Requirement texts are kept as in the Go version. The cache is a bbolt file of the same format as in Go (`cache.db`, same keys and values), but the hashes live in their own bucket, `phash-v2`: large JPEGs are hashed from a reduced decode (SCAN.PHASH.FAST), so their hashes differ from Go's. In a cache file left by Go, Go's `phash-v1` entries are not read and are left untouched; each file is hashed once more. Where the Rust port differs: `.tif`/`.tiff` files are not found, as in Go, because the content check has no TIFF signature (SCAN.FIND).

## SCAN

Scanning directories and collecting image metadata.

## SCAN.FIND

All image files (jpg, jpeg, png, gif, bmp, tif, tiff, webp) in a directory are found during scanning.
tests/scanner.rs:scan_find
tests/scanner.rs:scan_sniff

## SCAN.READ

While scanning, each file is opened and read as in Go: 512 bytes for the content check, then the header 4 KB at a time until the dimensions are found. With --scan-workers above 1 the files are read on that many threads; the files found and their order stay the same.
tests/scanner.rs:scan_reads_like_go
tests/scanner.rs:header_prefixes_end_in_eof
tests/scanner.rs:scan_workers_keep_order

## SCAN.META

For each file, size, modification time, and relative path are collected.
tests/scanner.rs:scan_meta

## SCAN.DIM

For each image, width and height are determined.
tests/scanner.rs:scan_dim

## SCAN.RELPATH

The relative path is stored from the root of the scanned directory.
tests/scanner.rs:scan_relpath

## SCAN.SKIP

Files that are not images (by content, not by extension) are skipped.
tests/scanner.rs:scan_skip

## SCAN.SKIP.EMPTY

Empty files (0 bytes) are skipped during scanning.
tests/scanner.rs:scan_skip_empty

## SCAN.LAZY

MD5 and phash are not computed during scanning — only on demand.
tests/scanner.rs:scan_lazy_md5
tests/scanner.rs:scan_lazy_phash

## SCAN.LAZY.MD5

MD5 is not computed at scan time.
tests/scanner.rs:scan_lazy_md5

## SCAN.LAZY.PHASH

Perceptual hash is not computed at scan time.
tests/scanner.rs:scan_lazy_phash

## SCAN.MD5

MD5 is computed on demand and is identical for byte-identical files.
tests/scanner.rs:scan_md5

## SCAN.PHASH

Perceptual hash is computed on demand for determining visual similarity.
tests/scanner.rs:scan_phash
tests/scanner.rs:phash_bad_palette

## SCAN.PHASH.ALPHA

An image with transparency is hashed as seen on a white background, so different dark drawings on a transparent background are not duplicates. Opaque images are hashed unchanged. Known limit: a white drawing on a transparent background becomes a solid white image, and such files match each other (degenerate phash is not handled).
tests/e2e.rs:e2e_alpha_different_drawings
tests/e2e.rs:e2e_alpha_identical_drawings
tests/e2e.rs:e2e_alpha_matches_white_background

## SCAN.PHASH.ROT

Perceptual hashes for all four cardinal rotations (0/90/180/270°) are computed for an original from a single decode.
tests/scanner.rs:scan_phash_rot

## SCAN.PHASH.FAST

A JPEG whose width and height are both divisible by 2, 4 or 8 is decoded straight at 1/2, 1/4 or 1/8 of its size: the smallest of these whose shorter side is still at least 256 pixels. Each pixel of the reduced image is the mean of its cell in the full image, and the cell grid lines up with the sampling of the 64x64 resize, so the hash stays close to the full-size one. Other JPEGs and all other formats are decoded at full size, as in Go. Blocks of sequential scans are read by a fast entropy decoder that gives exactly the same coefficients and errors as the slow one.
src/goimage/jpeg.rs:pick_scale_divides_both_sides
src/goimage/jpeg.rs:reduced_is_box_mean_of_full
src/goimage/jpeg.rs:fast_path_matches_slow_path

## SCAN.PROGRESS

During Scan, a progress callback (if set) is invoked for each found file with the running count; the total is reported as 0 (unknown).
tests/scanner.rs:scan_progress

## SCAN.PROGRESS.PHASH

During ComputePHash and ComputePHashRotations, the progress callback is invoked once per finished file with done/total; it may be called concurrently from workers.
tests/scanner.rs:scan_progress_phash
tests/scanner.rs:scan_progress_phash_rot

## PROG

Rendering phase progress to stderr.

## PROG.TTY

On a TTY, each update redraws a single line in place via \r ("label: done/total (pct%)"), without newlines.
src/progress.rs:progress_tty

## PROG.TTY.FIN

Finish redraws the final state and terminates the line with a newline.
src/progress.rs:progress_tty_finish

## PROG.TTY.UNK

With unknown total (<= 0) only the running count is shown.
src/progress.rs:progress_tty_unknown

## PROG.PLAIN

Without a TTY, a plain full line is printed only when progress crosses the next 10% step; intermediate updates are silent.
src/progress.rs:progress_plain

## PROG.PLAIN.UNK

Without a TTY and with unknown total, a line is printed every 10000 files.
src/progress.rs:progress_plain_unknown

## PROG.PLAIN.FIN

Finish always prints the final line in plain mode.
src/progress.rs:progress_plain_finish

## CACHE

Caching phash in bbolt for faster repeated runs.

## CACHE.MISS

For an unknown file, the cache returns no result.
src/cache.rs:cache_miss

## CACHE.HIT

A previously stored phash is returned from the cache without recomputation.
src/cache.rs:cache_hit
src/cache.rs:shares_go_file
src/cache.rs:new_file_is_go_bbolt
tests/e2e.rs:cache_is_reused

## CACHE.INV.MTIME

When a file's modification time changes, the cache entry is invalidated.
src/cache.rs:cache_inv_mtime

## CACHE.INV.SIZE

When a file's size changes, the cache entry is invalidated.
src/cache.rs:cache_inv_size

## CACHE.UPD

When phash is stored again for the same path, the entry is updated.
src/cache.rs:cache_upd

## CACHE.ROT

Rotation hashes are cached as separate entries under NUL-suffixed derived keys (path+"\x00r90"/"\x00r180"/"\x00r270"); they sit in the same bucket with the same 8-byte values. When all four keys are cached, the file is not decoded.
tests/scanner.rs:scan_phash_rot_cache
tests/scanner.rs:scan_phash_rot_cache_partial

## CMP

Classifying unsorted files against originals.

## CMP.SIM

Files with identical phash (distance=0) are marked as similar.
src/comparator.rs:cmp_sim

## CMP.SIM.MD5

If MD5 of two files matches, they are marked as similar (distance=0, score=1.0) without computing phash.
src/comparator.rs:cmp_sim_md5
src/comparator.rs:cmp_sim_md5_missing

## CMP.SIM.NODUP

A file found as a similar match is not also reported as doubtful.
src/comparator.rs:cmp_sim_nodup

## CMP.DOUBT

Files with phash distance in [1, threshold] are marked as doubtful (the tests exercise threshold=2).
src/comparator.rs:cmp_doubt

## CMP.THRESHOLD

The doubtful cutoff is the configurable `--threshold` (max Hamming distance). It defaults to 0, so out of the box only exact phash matches (distance 0) are reported; a wider threshold admits more distant near-matches. Negative values are rejected.
src/comparator.rs:cmp_threshold_zero
src/comparator.rs:cmp_threshold_wide
tests/e2e.rs:cli_threshold_negative

## CMP.DOUBT.RATIO

Files with different aspect ratios are not marked as doubtful.
src/comparator.rs:cmp_doubt_ratio

## CMP.DOUBT.RATIO.OK

Files with the same aspect ratio and close phash are marked as doubtful.
src/comparator.rs:cmp_doubt_ratio_ok

## CMP.CLOSEST

For each unsorted file, the closest original (minimum hamming distance over all indexed orientations) is selected. An original contributes multiple candidate entries (one per rotation); ties are broken by stable path order.
src/comparator.rs:cmp_closest
src/comparator.rs:cmp_rot_tie

## CMP.ROT

An original rotated 90/180/270° and placed in unsorted is matched as a duplicate (distance ~0) against that original.
src/comparator.rs:cmp_rot

## CMP.ROT.RATIO

A rotation that inverts the aspect ratio (90/270°) is still found via the inverted ratio bucket.
src/comparator.rs:cmp_rot_ratio
src/comparator.rs:cmp_rot_noratio

## CMP.SCORE

Each result includes a similarity score: 1.0 for an exact (similar) match, and `1 - dist/(threshold+1)` for a doubtful match (e.g. at threshold=2: 0.67 for dist=1, 0.33 for dist=2). The score is never negative.
src/comparator.rs:cmp_score

## CMP.BROKEN

An unsorted file that cannot be read or decoded is not compared with originals: it is counted as ignored and stays in unsorted, even when an original's hash is 0 (a solid-black image). Go compared it with hash 0 and could move it to dups.
src/comparator.rs:cmp_broken_not_compared
tests/e2e.rs:broken_unsorted_stays

## CMP.EMPTY

If no duplicates are found, an empty result is returned.
src/comparator.rs:cmp_empty

## OUT

Generating output files with classification results.

## OUT.JSON

JSON report is a valid JSON array.
src/report.rs:out_json

## OUT.JSON.HDR

JSON starts with a header (type: header) containing description and checksum type.
src/report.rs:out_json_hdr
tests/e2e.rs:out_json_args
tests/e2e.rs:out_json_cwd

## OUT.JSON.FTR

JSON ends with a footer containing total statistics: file count, duplicates, sets, lint size.
src/report.rs:out_json_ftr

## OUT.JSON.REC

Each duplicate record contains path, size, checksum, is_original, and move_to.
src/report.rs:out_json_rec
tests/e2e.rs:out_json_inode

## OUT.JSON.SIM

Each duplicate record contains a similarity field with level, distance, and score.
src/report.rs:out_json_sim

## OUT.JSON.ORIG

For each duplicate group, the original is emitted as its own is_original: true record.
src/report.rs:out_json_orig

## OUT.JSON.TWINS

Each duplicate_file record includes a twins field equal to the group size.
src/report.rs:out_json_twins

## OUT.JSON.HOST

All paths in JSON are real filesystem paths, not docker paths.
src/report.rs:out_json_host

## OUT.SH

Shell script starts with a shebang.
src/report.rs:out_sh

## OUT.SH.FUNC

Shell script contains a move_cmd function for moving files.
src/report.rs:out_sh_func

## OUT.SH.ORIGCMD

For each duplicate group, an original_cmd marker line is emitted.
src/report.rs:out_sh_origcmd

## OUT.SH.GROUP

Move commands are grouped by original, separated by blank lines.
src/report.rs:out_sh_group

## OUT.SH.CHK

Before moving, the original's existence is checked — if missing, the duplicate is not moved.
src/report.rs:out_sh_chk

## OUT.SH.CMD

Move commands use real paths: duplicate, original, destination.
src/report.rs:out_sh_cmd

## OUT.SH.CMT

Each move command is accompanied by a comment with original info.
src/report.rs:out_sh_cmt

## OUT.SH.HOST

Shell script does not contain docker paths — only real filesystem paths.
src/report.rs:out_sh_host

## OUT.CON

Console summary is printed to stdout with colored output.
src/report.rs:out_con

## OUT.CON.HDR

Console output starts with "# Duplicate(s):" header.
src/report.rs:out_con_hdr

## OUT.CON.GRP

Each original is printed in green with its path.
src/report.rs:out_con_grp

## OUT.CON.DUP

Each duplicate is printed in yellow with level, path, and distance.
src/report.rs:out_con_dup

## OUT.CON.STATS

Summary lines prefixed with blue "==>" showing file count, duplicates, lint size, and elapsed time.
src/report.rs:out_con_stats

## OUT.CON.PATHS

After the summary, paths of written json and sh files are printed.
tests/e2e.rs:out_con_paths

## OUT.ATOMIC

JSON and shell files are written to a temp file first, then atomically renamed.
tests/e2e.rs:out_atomic

## CLI

Command-line interface and orchestration.

## CLI.FLAGS

mltlint accepts flags: --originals, --unsorted, --dups (required), --output, --cache, --workers, --scan-workers, --debug, --version, --video (optional). --scan-workers (default 1) is new in the Rust port.
tests/e2e.rs:cli_flags
src/cli.rs:usage_matches_go
src/cli.rs:usage_hides_zero_defaults
src/cli.rs:bools_and_signs
tests/e2e.rs:cli_workers_default

## CLI.FLAGS.REQ

If --originals, --unsorted, or --dups is missing, exit with error and usage.
tests/e2e.rs:cli_flags_req

## CLI.VERSION

`mltlint --version` prints "mltlint <version> (rust, <branch> <commit>)" and exits 0, before the required-flags check. The Rust build is version 3.0.1; Go 2.0.1 printed only "mltlint 2.0.1".
tests/e2e.rs:e2e_version

## CLI.PIPELINE

Execution runs in two phases: phase 1 scans originals and computes phash, phase 2 scans unsorted and computes phash.
tests/e2e.rs:cli_pipeline

## CLI.PROGRESS

Scan and phash steps of both phases show live progress on stderr (sampled twice a second), using in-place redraw on a TTY and occasional plain lines otherwise; each step ends with a final progress line.
tests/e2e.rs:cli_progress
tests/e2e.rs:cli_progress_tty

## CLI.SIGNAL

SIGINT and SIGTERM are trapped for graceful abort. The directory walk stops too, before the next entry. A second signal while the first is handled exits at once with code 130, without a report.
tests/e2e.rs:cli_signal
tests/e2e.rs:cli_signal_twice
tests/scanner.rs:scan_stops_when_aborted

## CLI.ABORT

When interrupted, partial results are written with aborted=true in JSON footer.
tests/e2e.rs:cli_abort
tests/e2e.rs:cli_abort_phase_1
tests/scanner.rs:scan_aborted

## CLI.EXIT.0

Exit code 0 on success.
tests/e2e.rs:e2e_basic_flow
tests/e2e.rs:cli_pipeline

## CLI.EXIT.1

Exit code 1 on fatal error.
tests/e2e.rs:cli_exit_1

## CLI.EXIT.2

Exit code 2 when ignored files are present.
tests/e2e.rs:cli_exit_2

## CLI.EXIT.130

Exit code 130 on interrupt (SIGINT/SIGTERM).
tests/e2e.rs:cli_abort
tests/e2e.rs:cli_abort_phase_1
tests/e2e.rs:cli_signal

## CLI.CACHE.XDG

Default cache path uses XDG_CACHE_HOME, fallback to ~/.cache/mltlint/cache.db.
tests/e2e.rs:cli_cache_xdg

## E2E

End-to-end tests.

## E2E.BASIC

Basic flow: byte-identical match produces JSON with header/footer/records and shell with move_cmd.
tests/e2e.rs:e2e_basic_flow

## E2E.EMPTY

Empty originals: no duplicates found, footer has duplicates=0.
tests/e2e.rs:e2e_empty_originals

## E2E.ABORT

Interrupted run: if JSON is written, footer has aborted=true.
tests/e2e.rs:cli_abort

## E2E.ROT

A physically rotated copy of an original is detected as a duplicate end-to-end.
tests/e2e.rs:e2e_rotated_duplicate

## E2E.RESIZE

A downscaled copy of a photo is detected as a duplicate end-to-end.
tests/e2e.rs:e2e_downscaled_photo

## VIDEO

Similar videos (`--video`). Without the flag nothing below applies and ffmpeg is not needed.

## VIDEO.FLAG

Videos are read only with `--video`. Without it, video files are not reported and ffmpeg is never run. With it, image results are the same as without it. Video extensions: .mp4 .m4v .mov .3gp .mkv .webm .avi .wmv .asf .flv .mpg .mpeg .ts .mts .m2ts .ogv.
tests/e2e.rs:video_off_by_default
tests/e2e.rs:video_images_unchanged

## VIDEO.NOFFMPEG

With `--video`, mltlint first checks that `ffmpeg` and `ffprobe` run and that ffmpeg can take a frame (needs ffmpeg 5.1 or newer with lavfi, extractplanes and showinfo). If not, it prints `mltlint: --video needs ffmpeg and ffprobe in PATH: <reason>` to stderr and exits with code 1.
tests/e2e.rs:video_needs_ffmpeg

## VIDEO.FRAMES

A video is described by 10 of the frames of its first video stream. With N frames (packets, sorted by presentation time), frame i is number ⌊N × (2i+1)/20⌋ counted from 0: the middle of the i-th tenth. Each is decoded exactly (reading starts at a keyframe before it; frames before it are dropped by their own timestamps) and checked against that frame's time; if the demuxer started too late, reading starts further back, up to from the beginning. The frame is turned as a player shows it. Only the luma plane is hashed, as the decoder gives it (deeper than 8 bits: top 8 bits), with the image perceptual hash. The bytes must carry the checksum ffmpeg's showinfo prints for that frame.
src/video.rs:frame_picks
src/video.rs:luma_from_showinfo
tests/e2e.rs:video_length_must_match

## VIDEO.LENGTH

Two videos can match only when the frame counts of their first video streams (packets, counted by ffprobe without decoding) differ by at most 1% of the larger count: 100·|a − b| ≤ max(a, b). A re-encode may add a frame or two at the end; on clips shorter than 100 frames the counts must be equal. The container duration is not compared: a remux or another audio track changes it by milliseconds while the frames stay the same. It is reported, parsed digit by digit into whole microseconds.
src/video.rs:duration_parsing_is_exact
src/comparator.rs:video_length_tolerance
tests/e2e.rs:video_length_must_match

## VIDEO.THRESHOLD

Frames are compared position by position (frame i with frame i). The video's distance is the 8th smallest of the 10 frame distances, so at least 8 frames must be within it. Levels and score are the same as for images with the same `--threshold`: distance 0 is similar, up to the threshold is doubtful, score 1 − d/(threshold+1). The report adds `similarity.frames` (frames within the threshold) and a `video` object (frame_count, duration_us, width, height).
tests/e2e.rs:video_threshold_and_frames
tests/e2e.rs:video_same_and_rotated

## VIDEO.ROT

The original is also compared turned 90°, 180° and 270° (all frames turned alike), with width and height swapped for 90° and 270°. Rotation stored in the file's metadata is applied before hashing.
tests/e2e.rs:video_same_and_rotated

## VIDEO.CACHE

Video hashes are cached with the same mtime and size check as images. Keys include the first line of `ffmpeg -version`, so another ffmpeg takes the frames again.
tests/e2e.rs:video_cache
