# Contributing

## Scope

Keep the project aligned with the core design:

- `lilaccaps burnin` is render-only
- subtitle generation stays separate from burn-in
- primary flow first, fallback second
- Rust-first implementation unless a narrow external-runtime boundary is justified; the
  faster-whisper helper stays pinned, self-contained, and uv-managed

## Development Setup

Required tools:

- Rust 1.89 or newer with `cargo`
- `ffmpeg`
- `ffprobe`
- `cmake`
- `magick`
- `shellcheck`
- `actionlint`
- `gitleaks`
- `uv`
- `ruff` and `ty` through `uvx`

On macOS:

```bash
brew install ffmpeg-full cmake imagemagick shellcheck actionlint gitleaks uv
brew link --overwrite --force ffmpeg-full
```

Run the main checks before opening a pull request:

```bash
cargo fmt --all --check
uvx ruff format --check python
uvx ruff check python
uvx ty@1.0.0 check python
python3 -m unittest discover -s python
uv run --script python/faster_whisper_helper.py --audio python/faster_whisper_helper.py --model large-v3-turbo --download-root /tmp/lilaccaps-model-check --check
shellcheck install.sh
actionlint
gitleaks detect --source . --no-banner --redact
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo test --all-targets --all-features --locked
cargo audit
```

Build and smoke-test the release shape with `cargo build --release --locked`. Media-path changes
should be exercised with real FFmpeg inputs, and output files should be checked with `ffprobe`.
Changes to the faster-whisper path require a real uv-managed transcription fixture; cleanup changes
require subprocess/schema tests that prove cue indexes, order, timestamps, and failure behavior.

For changes to speech recognition, compare both local engines on the same recordings, model and
language settings before and after the change. Include quiet speech, silence and noisy speech.
Score recognised words and coverage warnings separately. Check each warning against the reference
audio and report how often clean controls were flagged.

## Releases

1. Set the package version in `Cargo.toml` and `Cargo.lock`. Update `README.md` and `SKILL.md`
   together. The installer embeds both files.
2. Run the checks above, open a pull request and verify the macOS and Linux CI results. Merge the
   reviewed change and check the CI run for the resulting `main` commit.
3. Create an annotated `vX.Y.Z` tag on that commit, push it and publish a stable GitHub Release
   for the tag. The updater discovers the release through GitHub and builds the tagged source.
4. Exercise the published update in an existing installation. Use `lilaccaps update --skip-dependencies`
   when dependencies are managed separately. Check `lilaccaps --version`, `lilaccaps status --json`
   and the generated skill and manual at the configured agent path.

## Pull Requests

- keep changes focused
- avoid mixing primary and fallback logic in the same branch when a cleaner split is possible
- update docs when command behavior changes
- include verification notes in the PR description
- update `Cargo.lock` intentionally and keep all release builds locked

## Code Style

- keep modules small and explicit
- prefer direct command semantics over hidden behavior
- preserve the separation between transcription and rendering
