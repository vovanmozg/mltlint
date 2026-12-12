# mltlint — project instructions

CLI that scans an `unsorted` dir, finds visual duplicates of images in an
`originals` dir (perceptual-hash based, rotation-aware), and emits a JSON
report + a shell script to move the duplicates.

## Versioning & build (required on every code change)

When you change code (anything under `src/`), you MUST:

1. **Bump the version** following semver:
   - patch (x.y.**Z**) — bug fix, no behavior change
   - minor (x.**Y**.0) — new backward-compatible feature
   - major (**X**.0.0) — breaking change
   The version string is `version` in [Cargo.toml](Cargo.toml) (single source
   of truth — it feeds both the report header and `mltlint --version`). Update
   it (`cargo build` then updates Cargo.lock), and create a matching
   annotated git tag `vX.Y.Z` (`git tag -a vX.Y.Z -m "..."`). Pushing the tag
   triggers the GitHub release workflow.

2. **Rebuild** the binary:
   ```bash
   make build      # cargo build --release, copied to bin/mltlint
   ```
   The build is pure Rust (no C dependencies). Release binaries for Linux are
   static (musl target).

Docs-only changes (README, docs/, this file) do not need a version bump.

## Git commits

- Make normal incremental commits and leave history alone. Do **not** squash,
  rebase, or amend existing commits on your own initiative — only when I
  explicitly ask for it.
- Reason: a commit may already be pushed. Rewriting it makes the local and
  remote histories diverge, which then needs a force-push to reconcile and is
  an unwelcome surprise. Default to additive history.

## Tests

```bash
make test         # cargo test --release
```

Every requirement in [docs/REQUIREMENTS.md](docs/REQUIREMENTS.md) maps to a test;
keep them in sync when adding behavior.
