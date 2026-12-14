# Security Policy

## Supported Versions

Security fixes are released on the latest stable release. Older tags are not maintained
as separate support branches. Confirm the installed and current release with `lilaccaps status`,
then use `lilaccaps update` to upgrade.

## Reporting

Report vulnerabilities privately through
[GitHub Security Advisories](https://github.com/zhuisDEV/lilaccaps/security/advisories/new). Do not
open a public issue containing credentials, private media paths, exploit details, or user data.

Include the lilaccaps version, operating system, relevant command, and a minimal reproduction that
does not contain private media or API keys.

## Security Boundaries

- Translation delegates authentication to the Codex CLI and reuses the existing ChatGPT OAuth
  login from the inherited `CODEX_HOME`. Lilaccaps does not read or copy OAuth tokens, and Gemini
  API credentials are no longer used. Translation ignores Codex user configuration and explicitly
  selects the OpenAI provider, ChatGPT login method, and configured reasoning effort (default
  `medium` for `gpt-6.1-terra`).
- Translation sends cue IDs, timings and subtitle text to Codex in an ephemeral session with a read-only sandbox and
  a dedicated temporary working directory. Structured output is validated before publication;
  cue timing and indexes are preserved. Source audio and video are not sent for translation.
- Faster-whisper is optional. Its pinned PEP 723 helper is executed by `uv`, which downloads Python
  packages and the selected model on first use; review the pinned dependency before changing it.
- Faster-whisper rechecks uncertain passages locally for caption review. The text reviewer receives
  the alternative wording, confidence findings and original cue text. Routine terminal warnings
  identify the affected cues without printing those passages.
- Codex cleanup is disabled by default because it sends subtitle text to the configured Codex
  provider. It runs with an ephemeral session, a read-only sandbox, a dedicated temporary working
  directory, and strict structured output. Source media stays local. A cleanup prompt can include
  the time ranges of audio flagged for possible missed speech. lilaccaps filters subprocess failure
  text so echoed subtitle prompts are not reported.
- Cleanup output must preserve cue count, indexes, order, and exact timestamps. Empty/multiline text
  and edits that replace more than half of a cue are rejected before any output SRT is published.
- Model downloads use HTTPS, stream to a temporary sibling file, verify the transmitted length when
  available, and are renamed into place only after completion.
- Subtitle and video outputs use temporary files and reject an output that aliases an input through
  a path, symlink, or hard link.
- Replacement transcripts, configs and videos retain their existing Unix access bits. New text
  outputs and agent scratch directories request owner-only Unix permissions.
- Resuming a caption project takes executable paths, Codex profiles and batch limits from local user settings.
  Validated review checkpoints can contain subtitle text and are stored under the runtime with private permissions. A custom trusted
  config can be supplied explicitly from outside the project. Project files retain language,
  model and review settings.
- Temporary audio and overlay assets use unique per-process names and are removed automatically.
- Uninstall requires `--yes` and validates the runtime before deletion. New installations require
  a dedicated custom runtime. Legacy runtimes keep nonempty caches, and generated documents are
  refreshed or removed only when their contents match the installed baseline.
- External programs are invoked with structured argument lists rather than shell interpolation.

## Dependency Policy

Release preparation requires locked tests, strict Clippy, ShellCheck, actionlint, gitleaks, and
`cargo audit`. CI pins third-party actions to immutable commits. On macOS, `lilaccaps update`
refreshes the explicitly
managed Homebrew packages (`ffmpeg-full`, `cmake`, and `imagemagick`) before updating the CLI;
`--skip-dependencies` is available for externally managed systems.

## Scope Notes

Areas that deserve extra care:

- shell command invocation
- external binary discovery
- downloaded model artifacts
- file deletion during uninstall
- media path handling and subtitle file parsing
- Codex authentication reuse
- subtitle disclosure through translation and optional Codex cleanup
- uv-managed Python dependency and model downloads
- release and installer supply-chain changes
