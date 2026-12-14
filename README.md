# lilaccaps

[![CI](https://github.com/zhuisDEV/lilaccaps/actions/workflows/ci.yml/badge.svg)](https://github.com/zhuisDEV/lilaccaps/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/language-Rust-orange.svg)](https://rust-lang.org/)

`lilaccaps` transcribes local recordings, reviews and translates subtitles with Codex, and renders
captioned video. **v1.1.1** defaults to GPT-6.1 Terra for source cleanup, translation and verification.
It retains the improvements to quiet speech recognition and caption review from v1.1.0.
See the [upgrade instructions](#update) to change saved model settings.

## Caption projects

A project records the raw transcript, source review and optional translation. Generation and
verification use separate Codex requests. Check your login with `codex login status` before
starting. Review the captions and record acceptance before rendering.

```bash
lilaccaps workflow start input.mp4 --project input.captions --to zh-hans
lilaccaps workflow status input.captions --json

# Read input.captions/review.md, listen to flagged intervals and review the selected SRT.
lilaccaps workflow accept input.captions --note "Checked names, amounts and uncertain phrases against the recording."
lilaccaps workflow render input.captions --font "Noto Sans CJK SC" --size 32
```

Choose a font available on your system; `--font auto` uses automatic discovery. A review note
should describe checks you actually performed. Acceptance does not claim that an agent heard the
audio or that every phrase is correct.

- `--subs existing.srt` starts from existing source captions and skips ASR.
- Add `--subs-reviewed` when those source captions have already been reviewed. This skips the
  source agent pass. A requested translation still goes through generation and verification.
- `--context-file glossary.txt` supplies names, terminology and context (at most 32,000 characters
  and 64 KiB). This text goes to Codex together with the captions.
- Use `--source-context-file` for source-only guidance and `--translation-context-file` for
  target-language instructions. Each stage receives its own context plus the shared glossary.
- `--to` is optional. With a target, only that translated SRT is selected for rendering; otherwise
  the reviewed source is selected. Standalone `translate` still supports multilingual output.
- The example uses your configured transcription engine. Add `--engine faster-whisper --model large-v3-turbo`
  to use the optional `uv` backend, or `--watermark NAME` to copy a saved watermark into the project.
- `workflow resume <project>` retries missing stages. Completed source review is reused after a
  failed translation. Source edits create a new target revision; older translations and manual
  edits stay on disk. Editing a target's timing requires keeping it aligned with the source.
  Use `resume --review-source` for a new source agent pass, or `resume --retranslate` to retry
  translation after adjusting a project's model settings; both keep prior revisions.
- Review executables, Codex profiles, batch limits, runtime storage and custom ASR model paths come from your local settings.
  If you started with a custom config, pass the same trusted file with `--config-path` when
  resuming or rendering. The project snapshot supplies caption settings such as language and model ID.
- If an older project reports `input_required`, use `workflow resume <project> --subs original.srt`
  to restore its imported captions, or `workflow resume <project> --transcribe` to run ASR.
- A zero-cue project stays at `no_speech` or `coverage_review_required` until you choose a new input.
  For `coverage_review_required`, listen to the media intervals listed in `review.md`. Use
  `lilaccaps workflow resume input.captions --subs checked.srt` to supply captions or
  `lilaccaps workflow resume input.captions --transcribe` to rerun recognition.
- `workflow accept` records the current captions, watermark assets, review note and acknowledged
  issues. Later edits invalidate that acceptance. Nothing renders implicitly.
- `workflow render` burns the selected captions and watermark in one successful video encode,
  copies all audio tracks, checks dimensions and duration, and compares audio packet data and
  timing relative to the media origin. It counts decoded source frames and fully decodes the
  candidate before publishing a new output file.
  A retry recognises an already published output by its saved verification and hash. Unrelated
  existing outputs are protected. Inspect the final video for clipping, placement and appearance.
- On volumes such as macOS exFAT, the new output can be visible while the verified video is
  being copied. If copying stops, open the latest `render-*/verification.json` in the project.
  It records the complete candidate's path and SHA-256. Copy that candidate to a fresh filename
  and check its SHA-256 against the record before using it.

Projects retain `raw.srt`, numbered source/target revisions with `captions.srt` and `review.json`,
`review.md`, a config snapshot, an optional independent watermark copy, and rendering evidence.
`project.json` records checkpoints and SHA-256 fingerprints. Edit the numbered revision’s
`captions.srt`. Run `lilaccaps workflow status input.captions --json` for the selected paths,
current issues and next action. Invalid or changed source media makes the command fail.

### Reusable watermark library

```bash
lilaccaps watermark-preset save logo --image logo.png --size 180 --position top-right
lilaccaps watermark-preset list --json
lilaccaps watermark-preset show logo --json
lilaccaps watermark input.mp4 --preset logo --output branded.mp4
lilaccaps watermark-preset remove logo
```

Presets live under `$LILACCAPS_HOME/watermarks` (or the configured runtime home), using lowercase
names such as `lilac` or `company-logo`. Save rejects duplicate names. `--config-path` is supported
on each preset subcommand and on `watermark`. A saved preset cannot be combined with explicit
inline style/source flags; create another name for a variant. Removing a library preset does not
remove copies already stored in caption projects. Images and explicit font files are copied;
font family names still depend on fonts installed on the rendering computer.

### Agent quality checks

Every requested cue ID must occur exactly once; response order does not control alignment.
Original IDs and millisecond timestamps are copied by Rust. Requests use bounded batches with
neighbouring cues and joined source utterances. A separate verification pass checks
meaning, comparison direction, negation, numbers, names and sentence continuations. Invalid structured
responses retry and split into smaller batches; execution, authentication and timeout failures stop
immediately. Completed workflow stages remain resumable.

Each review stage can reuse validated batches after an interruption. A stage normally runs two
batches concurrently. Its request budget covers both generation and verification. Progress reports
include completed cues, requests, retries and cache hits. To repeat an entire pass, use
`workflow resume --review-source` or `--retranslate` with the project path.

If the source reviewer or translator uses a different Codex login from the calling agent, set
`codex_home` for that stage. It selects an existing profile for the child process. For example,
these settings select the same profile for both stages and limit translation to one worker.

```toml
[transcribe.cleanup]
codex_home = "~/.codex"

[translate]
codex_home = "~/.codex"

[translate.batch]
max_cues = 64
max_characters = 8000
concurrency = 1
max_requests = 1024
checkpoint = true
```

`[transcribe.cleanup.batch]` accepts the same fields. Checkpoints contain caption text and live
under the local runtime. Changes to caption content, relevant context, model or instructions can
require fresh batches. Check `review.md` and the selected revision before accepting.

Review keeps the raw wording, unresolved findings and glossary across revisions. The bilingual
reviewer sees source uncertainties and any alternative wording from a local second listen.
Checks flag changes to quantities, currencies and their owners, and recognisable untranslated
sentences. Equivalent forms such as `20 trillion` and `20万亿` are supported. Listen to any
`coverage_gap` at its reported media timestamps, including passages containing only a bracketed
credit or description. After edits, run `lilaccaps workflow status input.captions --json` before
accepting the current captions and acknowledging any remaining uncertainty.

The integration uses authenticated, ephemeral, read-only `codex exec` with structured outputs.
See the official [non-interactive Codex documentation](https://learn.chatgpt.com/docs/non-interactive-mode).
It sends caption text, the supplied glossary, review findings and available alternative readings
through the existing ChatGPT login. Audio and video stay local. Generation and verification use
account usage separately.

The command model stays explicit:

- `lilaccaps --version` reports the installed version and recommends `lilaccaps update` when a newer
  stable release is available
- `lilaccaps doctor` inspects local prerequisites and setup health
- `lilaccaps doctor --fix` installs or repairs unhealthy macOS packages through Homebrew
- `lilaccaps update` updates managed Homebrew dependencies before updating the CLI
- `lilaccaps transcribe` generates subtitle artifacts such as `.srt`
- `lilaccaps translate` adds one or more translated lines to subtitle cues
- `lilaccaps burnin` is render-only and never hides transcription inside the command
- `lilaccaps watermark` applies text or image watermarks without touching subtitles

## Project Cards

| Transcribe | Translate | Burn-in | Watermark | Lifecycle |
| --- | --- | --- | --- | --- |
| Extract audio with `ffmpeg`, transcribe with `whisper-rs` or faster-whisper, write `.srt` | Generate and verify translations with GPT-6.1 Terra through Codex | Render an existing subtitle file into video | Apply text or image watermarks with ffmpeg plus ImageMagick fallback | Install, status, update, and uninstall support |
| Local-first subtitle timing, VAD, QA, and optional text-only Codex cleanup | Cue timing and indexes stay unchanged | Primary renderer uses `ffmpeg` subtitle filters when available | Position, opacity, size, and margin are explicit | Configured with `lilaccaps.toml` and `LILACCAPS_HOME` |
| Output path is explicit | Translation output is explicit | Fallback renderer uses ImageMagick overlays when needed | Output path is explicit | Codex/OpenClaw skill bootstrap is supported |

## Features

- Unified CLI under `lilaccaps`
- `transcribe`, `translate`, `burnin`, and `watermark` kept as separate first-class workflows
- Managed Whisper model/cache storage under the runtime home
- Rust-native `whisper-rs` default plus an opt-in uv-managed faster-whisper 1.2.1 backend with
  `large-v3`/`large-v3-turbo`, Silero VAD, and word timestamps
- Optional conservative Codex text cleanup that preserves cue count, order, and timing and rejects
  malformed results and retains source wording when unsafe rewrites are proposed
- Streamed, atomic model downloads and staged subtitle and video outputs
- Runtime health checks through `lilaccaps status`
- Automatic Homebrew dependency refresh during `lilaccaps update`
- Repo-root `SKILL.md` quick start plus this README as the full manual
- Generated Codex/OpenClaw skill bootstrap
- Clean primary and fallback separation for rendering
- Subtitle translation through Codex using your existing ChatGPT OAuth login

## Quick Start and Manual

- [SKILL.md](./SKILL.md) is the quick start for basic settings, common CLI usage, and where to find advanced options.
- This README is the full manual for installation, command behavior, configuration, renderer choices, and troubleshooting.

## Requirements

- Rust 1.89 or newer with `cargo`
- `ffmpeg`
- `ffprobe`
- `cmake`
- ImageMagick `magick`

Caption projects, translation and optional transcription cleanup use an authenticated `codex`
CLI supporting `--ignore-user-config`. Check the existing ChatGPT login with `codex login status`.
The optional faster-whisper engine uses an existing `uv` and compatible Python 3.10–3.13 to
provision its locked helper environment on demand.

For native `burnin` rendering, prefer an `ffmpeg` build that includes the `subtitles` or
`ass` filters through `libass`. On macOS with Homebrew, `ffmpeg-full` is the reliable option.
Without those filters, `lilaccaps` falls back to ImageMagick overlay rendering.

On macOS with Homebrew:

```bash
brew install ffmpeg-full cmake imagemagick
```

Install `uv` as well when using faster-whisper:

```bash
brew install uv
```

## Install

For an existing installation, follow the [upgrade instructions](#update).

### New installation

New setup uses `CODEX_HOME/skills/lilaccaps` or `~/.codex/skills/lilaccaps` by default.
An explicit `OPENCLAW_HOME` selects its skill directory instead. Existing `agent.skill_path`
settings and customised skills are preserved. Generated skills and their generated manuals
are refreshed together.

Install v1.1.1 on macOS with managed Homebrew dependencies.

```bash
curl -fsSL https://raw.githubusercontent.com/zhuisDEV/lilaccaps/v1.1.1/install.sh | sh -s -- --tag v1.1.1 --fix
```

The script builds the tagged release with Cargo, then runs the installed binary to initialise
the runtime, model and skill. On Linux and systems with externally managed dependencies, omit `--fix`.

```bash
curl -fsSL https://raw.githubusercontent.com/zhuisDEV/lilaccaps/v1.1.1/install.sh | sh -s -- --tag v1.1.1
```

Set `LILACCAPS_INSTALL_ROOT` to an absolute path to use a Cargo install root other than
`CARGO_HOME` or `~/.cargo`. Lifecycle commands honour this override too. Without it, an
installed binary uses the root containing its `bin` directory, so later updates and uninstalls
keep targeting that installation. Development builds fall back to `CARGO_HOME` or `~/.cargo`.

You can also install the same release directly with Cargo on macOS.

```bash
brew install ffmpeg-full cmake imagemagick
cargo install --git https://github.com/zhuisDEV/lilaccaps.git --tag v1.1.1 --locked --force lilaccaps
"${CARGO_HOME:-$HOME/.cargo}/bin/lilaccaps" install
```

For local development, build from a checkout and install with cargo:

```bash
brew install ffmpeg-full cmake imagemagick
cargo install --path . --locked
"${CARGO_HOME:-$HOME/.cargo}/bin/lilaccaps" install
```

If `cmake` is missing, `cargo install` fails while compiling `whisper-rs-sys` before the
`lilaccaps` binary exists. Install prerequisites first, then rerun `cargo install`.

`doctor` executes each dependency's version command, so a binary with broken dynamic-library
links is reported as unhealthy instead of available. On macOS, `doctor --fix` installs or
reinstalls the mapped package and prefers `ffmpeg-full` for native subtitle rendering.

After the binary exists, you can inspect or repair prerequisites with:

```bash
lilaccaps doctor
lilaccaps doctor --fix
lilaccaps install --fix
```

`--fix` currently supports macOS through Homebrew and repairs only packages that `lilaccaps`
maps explicitly.

After installation, `lilaccaps status` reports:

- core runtime readiness (`healthy`, `missing`)
- build/update readiness (`cargo_available`, `cmake_available`, `build_ready`)
- fallback renderer readiness (`magick_available`, `fallback_renderer_ready`)
- optional engine readiness (`uv_available`, `transcription_engine_ready`)
- readiness of source review, translation and rendering (`source_review_ready`, `translation_ready`,
  `render_ready`). Agent checks inspect CLI capabilities and the selected login. Model access
  requires an actual review or translation request.
- optional cleanup readiness (`codex_available`, `cleanup_ready`)
- fixability (`brew_packages`, `can_fix_with_brew`)
- dependency probe status, resolved executable path, detected version, and startup error
- release-check errors separately from the last known version fields

## Update

Upgrade an existing installation to the latest stable GitHub release and verify the installed version.

```bash
lilaccaps update
lilaccaps --version
```

The updater builds the release tag with Cargo and runs the new binary’s setup. It requires
Rust 1.89 or newer and CMake. With macOS Homebrew it also refreshes `ffmpeg-full`, `cmake` and
`imagemagick`. On Linux it skips system package updates. To leave system dependencies under
your own management, use `lilaccaps update --skip-dependencies`. For a custom configuration,
pass the same `--config-path /path/to/lilaccaps.toml` to `update`.

Check the first line of `lilaccaps --version` for the installed version. It reads `lilaccaps 1.1.1`
for this release. Version checks can also report a newer release when GitHub is reachable.
Setup refreshes generated skill and manual files and preserves local edits. Projects created
with earlier releases can be reopened with `lilaccaps workflow status <project> --json`.
This includes projects from `1.0.2-dev` with reviewed imports, separate stage contexts and
saved acceptance. For a project started with a custom profile or runtime, supply the original
trusted `--config-path` when resuming or rendering.

Upgrading preserves saved Codex model choices, including GPT-5.6 models. To switch all three
settings to GPT-6.1 Terra, edit the corresponding entries in `~/.lilac/lilaccaps/lilaccaps.toml`
or your custom config. Add any missing keys to the existing sections.

```toml
[transcribe.cleanup]
model = "gpt-6.1-terra"

[translate]
model = "gpt-6.1-terra"
review_model = "gpt-6.1-terra"
```

On Linux, an updater through v1.0.0 can replace the binary and then report
`failed to resolve the installed executable`. If the new version is present, run
`lilaccaps install` with the same config path to finish setup.

For translation, use the Codex CLI with your existing Codex app ChatGPT login. Check that the
CLI can access that login:

```bash
codex login status
```

If it is not logged in, run `codex login` and select ChatGPT login. Keep the same Codex home as
the app so the CLI reuses its cached authentication. Lilaccaps delegates authentication to Codex;
there is no translation API key or `.env` credential setup.
Translation ignores Codex user configuration while retaining authentication from the inherited
`CODEX_HOME`. It explicitly selects the OpenAI provider and ChatGPT login method.

## Usage

Transcribe into subtitles:

```bash
lilaccaps transcribe ./input.mp4
lilaccaps transcribe ./input.mp4 --lang zh
lilaccaps transcribe ./input.mp4 --lang zh --engine faster-whisper --model large-v3-turbo
lilaccaps transcribe ./input.mp4 --lang zh --engine faster-whisper --cleanup
```

Translate an existing `.srt` into one or more target languages:

```bash
lilaccaps translate ./input.srt --to en --append true
lilaccaps translate ./input.srt --to en --to ja --append true
```

That produces multilingual cue text such as:

```text
原文中文
English translation
日本語訳
```

Burn in an existing subtitle file:

```bash
lilaccaps burnin ./input.mp4 --subs ./input.srt
lilaccaps burnin ./input.mp4 --subs ./input.srt --font "PingFang SC" --size 42
lilaccaps burnin ./input.mp4 --subs ./input.srt --outline-colour black --outline-width 3
```

`lilaccaps burnin` reports the actual renderer it used:
- `renderer = ffmpeg-subtitles`
- `renderer = overlay-fallback`

When the overlay fallback is used, `renderer_reason` shows why, for example
`per_line_styles,line_spacing,colour` or `outline_colour`.

Apply a watermark to a video:

```bash
lilaccaps watermark ./input.mp4 --text "lilac"
lilaccaps watermark ./input.mp4 --text "lilac" --position top-right --opacity 0.35 --size 42
lilaccaps watermark ./input.mp4 --text "Lilac Captions" --font Verdana --colour "#E19CFF" --outline-width 2
lilaccaps watermark ./input.mp4 --image ./logo.png --position bottom-right --opacity 0.45 --size 180
lilaccaps watermark ./input.mp4 --image ./logo.svg --position top-left --opacity 0.45
```

`watermark` accepts exactly one of `--text` or `--image`. `--position` supports `top-left`,
`top-right`, `bottom-left`, `bottom-right`, and `center`. For text watermarks, `--size` is the
font size and `0` means the default size. For image watermarks, `--size` is the target image width
and `0` keeps the original image width. `--margin` controls the edge offset. Text watermarks use
the `ffmpeg` `drawtext` filter when available, and automatically fall back to rendering the text as
a PNG with ImageMagick before applying the existing image overlay path when `drawtext` is missing
or fails. SVG image watermarks are also converted to PNG with ImageMagick before overlaying when
needed. `--outline-width` and `--outline-colour`/`--outline-color` add a text watermark outline.
Common font names such as `Arial`, `Verdana`, `Helvetica`, and `PingFang SC` are resolved to font
files for the ImageMagick fallback.

Check environment health:

```bash
lilaccaps status
lilaccaps doctor
```

Subtitle and video commands finish writing to a temporary path before publishing. Commands
reject an output that resolves to an input file, including through a symlink or hard link.
Workflow renders keep a verified candidate if copying to a removable volume fails. Audio,
overlay, and watermark scratch files use separate per-run paths.

## Configuration

The default config file is `~/.lilac/lilaccaps/lilaccaps.toml`.

Important values:

- `runtime.home`
- `agent.skill_path`
- `release.github_repo`
- `transcribe.engine`
- `transcribe.language`
- `transcribe.level_quiet_audio`
- `transcribe.segmentation.chunk_seconds`
- `transcribe.segmentation.overlap_seconds`
- `transcribe.segmentation.mode`
- `transcribe.segmentation.min_speech_ms`
- `transcribe.segmentation.min_silence_ms`
- `transcribe.segmentation.padding_ms`
- `transcribe.segmentation.max_window_seconds`
- `transcribe.cues.min_duration_ms`
- `transcribe.cues.max_duration_ms`
- `transcribe.cues.end_padding_ms`
- `transcribe.cues.pause_split_ms`
- `transcribe.cues.max_chars_per_line`
- `transcribe.cues.max_cjk_chars_per_line`
- `transcribe.cues.max_lines`
- `transcribe.model.id`
- `transcribe.model.path`
- `transcribe.cleanup.enabled`
- `transcribe.cleanup.command`
- `transcribe.cleanup.model`
- `transcribe.cleanup.reasoning_effort`
- `translate.command`
- `translate.model`
- `translate.review_model`
- `translate.review_reasoning_effort`
- `translate.reasoning_effort`
- `translate.append`
- `translate.default_targets`
- `translate.line_order`
- `burnin.font`
- `burnin.colour`
- `burnin.size`
- `burnin.line_spacing`
- `burnin.advanced_styling`
- `burnin.outline.enabled`
- `burnin.outline.colour`
- `burnin.outline.width`

`LILACCAPS_HOME` overrides the runtime home at runtime.
An explicit `--config-path` must exist for commands that read configuration; `install`, `update`,
and `transcribe` can initialise a new config. New configs use this package's release repository,
independently of the current Git checkout; configure `release.github_repo` explicitly for a fork.
Runtime, skill, and explicit model paths must be absolute or begin with `~`; relative managed paths
are rejected so lifecycle commands cannot change meaning with the current working directory.

`transcribe.language` defaults to `"auto"`. Set it to a Whisper language code such as
`"en"`, `"zh"`, or `"ja"` to force transcription in a specific language. `--lang` on
`lilaccaps transcribe` overrides the config value for a single run.

With the default `whisper-rs` engine, `language = "auto"` samples up to 30 seconds from detected
speech for language identification. This also applies to fixed-window decoding. Faster-whisper
performs its own language detection. Both engines report the effective language.

When you force a language on `whisper-rs`, `lilaccaps` tries:

- requested language with beam search
- requested language with greedy decoding
- detected language with beam search, if the requested attempts produce no text and detection
  succeeds with a different language
- detected language with greedy decoding, if the requested attempts produce no text and detection
  succeeds with a different language

Silent audio returns `status = no_speech` and leaves the output path untouched. When the
recogniser returns no captions and there are suspected noisy gaps, the standalone command
returns `status = coverage_review_required`, prints the media timestamps and exits unsuccessfully.
An existing subtitle file is preserved.

### Transcription engines

Both engines keep gaps between audio packets and add the track's start time to generated cues.
A track that begins two seconds into a video shifts its captions by two seconds.
The default `level_quiet_audio = true` raises individually quiet passages in a temporary
recognition copy. It preserves the original samples in normally recorded passages, including
their quiet tails. When a gain copy exists, faster-whisper compares both readings with the
same local model. It adopts the levelled reading only when it recovers well-supported wording
and preserves most of the reliable wording from the original. Set the option to `false` to
decode once at the original volume.

`whisper-rs` remains the zero-Python default and supports `tiny`, `base`, `small`, `medium`, and
their `.en` variants. It is the simpler installation and retains deterministic local adaptive-RMS
segmentation. For higher transcription quality, select faster-whisper with `large-v3-turbo` or
`large-v3`:

```bash
lilaccaps transcribe input.mp4 --engine faster-whisper --model large-v3-turbo --lang zh
```

The embedded PEP 723 helper ships with a dependency lock. Transcription reuses its `uv`
environment. After provisioning, readiness checks decode a short local audio fixture offline.
The first transcription downloads the model into
`$LILACCAPS_HOME/models/faster-whisper` on first use. It enables faster-whisper word timestamps and
Silero VAD, reports `segmentation_strategy = silero-vad`, and feeds the same deterministic cue
builder and QA path as `whisper-rs`. Selecting `--engine faster-whisper` without `--model`
automatically chooses `large-v3-turbo` when the configured model is incompatible.

| Engine | Models | Segmentation | Best fit |
| --- | --- | --- | --- |
| `whisper-rs` (default) | `tiny`, `base`, `small`, `medium`, `.en` variants | adaptive RMS, padded overlapping windows | simplest Rust-native local setup |
| `faster-whisper` | `large-v3-turbo`, `large-v3` | Silero VAD in faster-whisper | higher-quality Mandarin and long-form transcription |

The default `whisper-rs` path uses a deterministic 20 ms RMS analysis to derive an adaptive speech
threshold, bridge short pauses, reject isolated steady bursts, and retain short, varying syllables
with their surrounding context. Continuous speech is split into bounded 30-second windows with two seconds of
overlap. If no speech regions are detected, the command falls back to fixed overlapping windows.

The overlap gives Whisper context on both sides of long-speech boundaries. Each overlapping region
has one deterministic owner, and repeated or contained boundary cues are deduplicated before output,
so shared context does not produce double subtitles. Set `mode = "fixed"` to always use fixed overlapping windows.
Successful `whisper-rs` output reports `segmentation_strategy` (`speech`, `fixed`, or
`fixed-fallback`) and `window_count`; stderr reports detected regions, threshold, and speech
coverage. The segmentation settings below apply to `whisper-rs`; faster-whisper owns its Silero VAD
pass.

Whisper token timestamps are the default cue source. UTF-8 token fragments are reassembled safely,
special tokens are ignored, and cues are rebuilt at punctuation and pauses with balanced,
language-aware character and duration limits. This is especially important for CJK text, where cue
boundaries cannot rely on spaces. When word timing conflicts with recognised wording, just that
segment uses the original text and segment timing. The `cue_timing` field reports `word`,
`mixed` or `segment-fallback`. Distinct utterances with the same start time share a multiline cue.

Faster-whisper flags word confidence below 50%. For caption projects and `--cleanup`, it
locally rechecks up to eight uncertain passages with fresh context. The readings and scores are
available in the caption project's review. An uncertain language identification is also flagged.
Confidence is a prompt to listen.

Both engines also check intervals of at least one second for changes in low-frequency sound
against a steady noise floor. They check gaps and passages containing only a bracketed
description or credit. The generated captions keep their wording and timing. Brief fluctuations next to a spoken cue
need repeated evidence. A `coverage_gap` finding gives the media
timestamps to listen to. With partial captions, the nearest cue points to the gap in
source and translation review. Up to eight intervals are shown, prioritising the longest.
Speech fully buried in noise or covered by incorrect spoken text can still escape this check.

Generated cues then pass through deterministic timing cleanup. Empty cues are removed, indexes are
renumbered, timestamps are clamped to the media duration, short cues are extended when space permits,
a small end padding is applied, and overlaps are eliminated. Structural SRT QA failures stop
publication; remaining readability findings are reported as
`transcribe_qa_warning` without discarding an otherwise valid transcript. Successful command output
includes `cue_count` and `qa_warning_count`.

For inputs longer than one minute, the command prints the extracted audio duration to stderr, and
multi-window runs print progress while preserving the normal stdout summary. This makes accidentally
long media, such as a downloaded file whose metadata says it is an hour long, visible instead of
looking like a post-audio-prep hang.

Default quality settings:

```toml
[transcribe]
engine = "whisper-rs"
language = "auto"
level_quiet_audio = true

[transcribe.segmentation]
mode = "speech"
chunk_seconds = 30
overlap_seconds = 2
min_speech_ms = 400
min_silence_ms = 350
padding_ms = 300
max_window_seconds = 30

[transcribe.cues]
min_duration_ms = 800
max_duration_ms = 6000
end_padding_ms = 150
pause_split_ms = 500
max_chars_per_line = 42
max_cjk_chars_per_line = 18
max_lines = 2

[transcribe.cleanup]
enabled = false
command = "codex"
model = "gpt-6.1-terra"
reasoning_effort = "medium"
```

To make the higher-quality engine persistent, set both engine and model:

```toml
[transcribe]
engine = "faster-whisper"

[transcribe.model]
id = "large-v3-turbo"
```

Omit `transcribe.model.path` to use the managed model cache. An explicit path is useful for an
already-downloaded local model directory.

### Optional conservative text cleanup

`transcribe.cleanup.reasoning_effort` defaults to `"medium"` and is always passed explicitly
to Codex, overriding its global reasoning default. Set a reasoning level supported by your
chosen cleanup model (for example, `"low"`, `"medium"`, or `"high"`).

`--cleanup` enables text-only Codex generation and verification after local transcription and timing optimization.
Use `--cleanup MODEL` to override the configured cleanup model for one run. The subprocess uses
`codex exec` in an isolated temporary working directory with a read-only sandbox, ephemeral session,
and a strict JSON schema. Validation requires every cue index exactly once, preserves all timestamps,
rejects empty text, and retains original wording when an edit changes quantities, adds lines, or
rewrites more than half of a cue. Unsafe edits and uncertainty are reported for review. An execution
failure or invalid schema after bounded retries aborts without publishing the output SRT. Caption
projects retain the complete review report; standalone cleanup prints issue counts.

Cleanup is disabled by default because subtitle text is sent to the configured Codex provider. It
does not send the source audio or video, but the transcript may still be sensitive. Keep it disabled
for fully local work or when the recognition text must not leave the machine. The local deterministic
QA pass always runs, regardless of cleanup. `transcribe.cleanup.command` may be an executable name
on `PATH` or an absolute path to a specific Codex binary; relative command paths are rejected.

### Translation through Codex

`translate.command` defaults to `"codex"`. Generation (`translate.model`) and verification
(`translate.review_model`) both default to `"gpt-6.1-terra"`. You can configure each stage
independently. The review report records both model names.
The routing-prefixed form `"openai/gpt-6.1-terra"` is also accepted. `translate.reasoning_effort`
and `translate.review_reasoning_effort` default to `"medium"` and accept `"low"`, `"medium"`,
`"high"`, `"xhigh"`, or `"max"`.
Lilaccaps passes the effort explicitly so translation does not inherit a different global Codex
reasoning setting. `translate.command` may be an executable name on `PATH` or an absolute path
to a Codex binary.

Gemini translation is retired. Existing `gemini-*` translation model settings are automatically
mapped to `"gpt-6.1-terra"` when configuration loads. Install and update save that migration.

`translate.append` defaults to `true`, which means translated lines are appended below the original cue text.
`translate.default_targets` can provide default `--to` languages for `lilaccaps translate`.
`translate.line_order` controls top-to-bottom line order inside each multilingual cue.

Example:

```toml
[translate]
command = "codex"
model = "gpt-6.1-terra"
reasoning_effort = "medium"
review_model = "gpt-6.1-terra"
review_reasoning_effort = "medium"
append = true
default_targets = ["en", "ja"]
line_order = ["source", "ja", "en"]
```

`lilaccaps translate` uses your existing Codex authentication and sends subtitle text to the
configured model. It keeps cue timing and indexes unchanged and only rewrites cue text.
Translation also writes `<output.srt>.review.json` containing per-target generation/verification
reports, remaining issues and the SHA-256 of the published SRT. Each output has a hidden sibling
directory for its lock and publication journal. After an interruption, rerun the same translation
command to finish a pending publication. If you edited either output during recovery, the command
preserves your edits and identifies the recovery directory. Review both files before burn-in.

## Uninstall

Preview the owned paths, then confirm removal explicitly:

```bash
lilaccaps uninstall
lilaccaps uninstall --yes
```

Choose a dedicated directory for a new custom runtime. Install can claim an empty directory or
one containing only the selected config. Uninstall removes managed caches and generated files,
preserves unrelated entries and reports any remaining runtime directory. For legacy markers
and the historical unmarked default, it keeps nonempty cache directories because their original
ownership is unknown. Edited skills and manuals are preserved across updates and uninstall.

`burnin.font` defaults to `"auto"`, which lets the renderer choose a suitable font. The
ImageMagick fallback prefers a CJK-capable font for CJK subtitles and a lighter Latin font
otherwise. Set `burnin.font` to a system font name such as `"PingFang SC"` or `"Arial"` to
force a specific font for burn-in, or pass `--font` on the CLI for a single run.

`burnin.colour` defaults to `"auto"`, which keeps the renderer's default caption colour.
Set it to an ImageMagick colour string such as `"yellow"`, `"#ffd54f"`, or `"rgb(255,220,120)"`
to change subtitle fill colour, or pass `--colour` on the CLI for a single run. The CLI also
accepts `--color` as an alias. Explicit colour values are applied through the overlay renderer
so the configured fill colour is honored consistently. The overlay renderer preserves colour by
rendering outline, fill, and shadow as separate layers.

`burnin.size` defaults to `0`, which selects the renderer default. Native FFmpeg/libass uses
ASS script units (SRT usually defaults to size 16 at PlayResY 288); `--size 32` is twice that
default, not 32 screen pixels. The ImageMagick overlay renderer uses point size and auto-scales
from video height when size is zero. SRT files contain no font-size metadata. CLI values
override TOML values for a single run.

`burnin.line_spacing` defaults to `0`, which means auto spacing. Set a positive number in
`lilaccaps.toml` to control the vertical gap between lines in multiline burn-in subtitles.
This setting is applied by the ImageMagick overlay renderer; when you set it explicitly,
`lilaccaps` prefers that renderer so the spacing value is honored.

The ImageMagick overlay renderer wraps long subtitle lines to a safe width inside the
video frame before centering them. Explicit line breaks already present in the `.srt`
are preserved, and long single lines are wrapped so the beginning and end do not run
outside the visible video area.

`burnin.outline.enabled` defaults to `true`, `burnin.outline.colour` defaults to `"black"`,
and `burnin.outline.width` defaults to `2`. This draws a readable border around burn-in
subtitle text for videos where the background changes from dark to light. Set `width = 0`
or `enabled = false` to disable it, or pass `--no-outline` for a single run. You can also
override one run with `--outline-colour black --outline-width 3`; `--outline-color` is an
alias. The default black outline is compatible with the primary `ffmpeg` subtitle renderer;
unusual outline colour strings may use the ImageMagick overlay fallback so the colour is honored.

`burnin.advanced_styling` defaults to `true`. Set it to `false` to ignore configured custom
colour, custom line spacing, and all `burnin.styles.<role>` per-line styling so `lilaccaps`
can stay on the primary `ffmpeg` subtitle path when your `ffmpeg` build supports it. An
explicit CLI `--colour` still overrides config for that single run.

For per-language burn-in styling, define keyed styles under `burnin.styles` using the same
labels that appear in `translate.line_order`, such as `source`, `en`, or `ja`. Set
`font = "auto"` or omit `font` to keep renderer font selection per line. Set
`colour = "auto"` or omit `colour` to keep the renderer's default colour per line.

Example:

```toml
[translate]
append = true
default_targets = ["en", "ja"]
line_order = ["source", "ja", "en"]

[burnin]
# Keep this `true` for per-line styles, custom colours, and custom spacing.
# Set it to `false` to ignore those advanced settings and prefer ffmpeg/libass.
advanced_styling = true
font = "auto"
colour = "auto"
size = 0
line_spacing = 1

[burnin.outline]
enabled = true
colour = "black"
width = 2

[burnin.styles.source]
font = "auto"
colour = "auto"
size = 42

[burnin.styles.ja]
font = "auto"
colour = "auto"
size = 38

[burnin.styles.en]
font = "auto"
colour = "auto"
size = 34
```

With that config, the first line in each cue uses the `source` style, the second uses `ja`,
and the third uses `en`.

## Repository Layout

```text
src/
  commands/
  pipelines/
  media.rs
  model.rs
  render.rs
  subtitles.rs
```

Supporting planning docs:

- [lilaccaps-plan.md](./lilaccaps-plan.md)
- [handoff.md](./handoff.md)
- [video-subtitle-pipeline-proposal.md](./video-subtitle-pipeline-proposal.md)

## Status

This project is usable now for:

- local transcription to `.srt`
- subtitle translation with preserved cue timing
- burn-in rendering from existing `.srt`
- text and image watermark rendering
- installation and environment health reporting

Caption projects retain reviewed files, their revisions and the verification record for each render.

## License

MIT. See [LICENSE](./LICENSE).
