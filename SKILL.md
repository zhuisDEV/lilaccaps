---
name: lilaccaps
description: Use lilaccaps to transcribe media, review and translate captions with an agent, resume caption projects, burn reviewed subtitles into video, and save or reuse text/image watermarks. Also use for lilaccaps health checks, settings and updates.
---

# LilacCaps

Use the installed CLI. For a complete captioning task, use `lilaccaps workflow` to keep review
evidence alongside the captions. Stop at the SRT for caption-only requests. If the user authorised
burn-in, finish the review, record acceptance and render within that scope.

## Environment and upgrades

- Read the [local manual](README.md) or the [repository manual](https://github.com/zhuisDEV/lilaccaps#readme).
- The default config is `~/.lilac/lilaccaps/lilaccaps.toml`. Use `--config-path` to select another file.
  `LILACCAPS_HOME` overrides runtime storage, including the `models/` and `watermarks/` directories.
  Preserve the configured `agent.skill_path` for Codex or OpenClaw.
- Use `lilaccaps doctor` to check prerequisites and `lilaccaps status` for installation health.
- Check `source_review_ready` and `translation_ready` for agent work. Each stage can select its
  existing login with `transcribe.cleanup.codex_home` or `translate.codex_home`. Preserve those
  settings when invoking lilaccaps from Codex or OpenClaw.
- Source cleanup, translation and verification default to `gpt-6.1-terra` with `medium` reasoning.
  Upgrades preserve saved Codex model choices. To switch all three, set `transcribe.cleanup.model`,
  `translate.model` and `translate.review_model` to `"gpt-6.1-terra"` in the active config.
- When the user requests an upgrade, run `lilaccaps update`, then check the first line of
  `lilaccaps --version`. This release reports `lilaccaps 1.1.1`. Building requires Rust 1.89+
  and CMake. Use `--skip-dependencies` to skip managed Homebrew updates and pass
  `--config-path` if the user has a custom configuration. Linux package management is separate.

## Caption project

```bash
lilaccaps workflow start input.mp4 --project captions --to zh-hans
lilaccaps workflow status captions --json
```

Omit `--to` for source captions only. With a target, the translated SRT is selected for rendering.
Use `--subs input.srt` to import existing captions, `--watermark NAME` to copy a saved preset, or
`--context-file glossary.txt` to supply names and terminology (up to 32,000 characters and 64 KiB).
The configured engine is used by default. For faster-whisper, add
`--engine faster-whisper --model large-v3-turbo`. It requires `uv` and Python 3.10–3.13 and may download the model.

Use `--source-context-file` for source-only guidance and `--translation-context-file` for the
target language or style. Add `--subs-reviewed` to `--subs` only for an explicitly reviewed SRT.
This skips its source pass and still verifies the requested translation. If a batch fails, resume
the project to reuse validated work. Check request counts and cache hits in the review report.

Source review and translation each have a generation and a verification pass. They send caption
text, glossary and review evidence through the existing Codex ChatGPT login. Audio and video stay
local. Each pass uses account capacity. A successful project stops at `review_required` with
numbered revisions, agent reports and `review.md`.

### Perform the review

1. Use `lilaccaps workflow status captions --json` to find the source and selected SRTs, the review
   file and current issues. Read `review.md` and the `review.json` beside each caption revision.
2. Check names, amounts and currencies, who did what, negation, sentence continuations and natural
   target-language phrasing. Listen to uncertain wording and local second-listen alternatives.
   For `coverage_gap`, listen at the media timestamps. The interval can contain only a bracketed
   annotation, and its cue ID is a pointer. Record any uncertainty that listening cannot resolve.
3. If there are zero cues, `no_speech` and `coverage_review_required` are resumable states.
   Inspect any reported intervals, then use `lilaccaps workflow resume captions --subs checked.srt`
   to import checked captions or `lilaccaps workflow resume captions --transcribe` to retry recognition.
4. Edit the numbered SRTs as needed. Check wrapping and short cues, and keep target IDs and
   millisecond timings aligned with the source. After editing the source of a translation,
   run `lilaccaps workflow resume captions` for a new target revision. Recheck current issues
   with `lilaccaps workflow status captions --json`.
5. When review is complete and rendering is in scope, note the checks actually performed and any
   remaining uncertainty. Acceptance acknowledges outstanding issues for the current files.

```bash
lilaccaps workflow accept captions --note "Describe the checks performed and remaining uncertainty."
lilaccaps workflow render captions --font "Noto Sans CJK SC" --size 32
```

Use an installed font or `--font auto`. Native FFmpeg/libass sizes use ASS script units.
ImageMagick overlays use point sizes. The default black outline width is `2`.

Rendering combines captions and any saved watermark in one successful encode. Before publication
it verifies dimensions, duration, decoded frame counts, audio packet data and timing, and a full decode. Inspect representative rendered frames, including the longest caption, for clipping,
placement and watermark appearance. Technical checks do not replace visual or linguistic review.
Report the final paths and verification limits. Caption/watermark edits invalidate earlier acceptance.
Use a new `--output` path when rendering another copy; existing output files are preserved.
If a removable-volume copy is interrupted, the latest `render-*/verification.json` identifies the
verified candidate and its SHA-256. Recover it to a fresh filename and check the digest.

`workflow resume` finishes missing stages after an error. It does not redo a completed source pass
when only translation failed. Use `resume --review-source` to review current source captions again,
or `resume --retranslate` to generate a new target revision after changing model settings.
For custom runtime or agent settings, pass the user's trusted local `--config-path` again on
resume or render. A legacy `input_required` state needs the original SRT via `resume --subs`
or an explicit choice to run ASR via `resume --transcribe`.
Prior revisions and manual edits remain in their numbered directories.

## Reusable watermark

```bash
lilaccaps watermark-preset save lilac --text LILAC --position top-right --size 48 --opacity 0.7 --margin 40
lilaccaps watermark-preset save logo --image logo.png --size 180 --position top-right
lilaccaps watermark-preset list --json
lilaccaps watermark-preset show lilac --json
lilaccaps watermark input.mp4 --preset lilac --output branded.mp4
```

Presets copy images and explicit font files into owned storage. Names use lowercase letters,
digits, hyphens or underscores; duplicate saves fail. Project copies survive removal of library
presets. Do not combine `--preset` with inline text/image/style flags; save a differently named variant.
Use `watermark-preset remove NAME` only when removal is requested.

## Individual transformations

```bash
lilaccaps transcribe input.mp4 --lang en --engine faster-whisper --model large-v3-turbo --output draft.srt
lilaccaps transcribe input.mp4 --cleanup --output reviewed.srt
lilaccaps translate draft.srt --to zh-hans --append false --output chinese.srt
lilaccaps translate draft.srt --to zh-hans --to en --append true --output multilingual.srt
lilaccaps burnin input.mp4 --subs chinese.srt --font "Noto Sans CJK SC" --size 32 --output captioned.mp4
lilaccaps watermark input.mp4 --text LILAC --position top-right --output branded.mp4
```

Standalone transcription remains local by default. `--cleanup` enables conservative text generation
and verification using `transcribe.cleanup` settings. Translation uses `translate` model/effort settings
and writes `<output.srt>.review.json`; inspect it with the SRT. Invalid structured responses retry in
bounded smaller batches; process/authentication/timeout failures stop. Inputs are never outputs.

Rendering commands transform supplied files only. Prefer explicit output paths and preserve source
recordings, editable SRTs, and older user-reviewed copies. See the manual for outline, colour,
multilingual styles, engine settings and installation.
