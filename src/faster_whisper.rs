use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::runtime::{UV_DEPENDENCY, atomic_write, ensure_dependency, finish_sha256, models_dir};
use crate::subtitles::{SubtitleCue, TimedSegment, TimedWord, is_silence_marker};

const HELPER_SOURCE: &str = include_str!("../python/faster_whisper_helper.py");
const HELPER_LOCK: &str = include_str!("../python/faster_whisper_helper.py.lock");

#[derive(Deserialize)]
struct DecoderReport {
    status: String,
    python: String,
    faster_whisper: String,
    av: String,
    ctranslate2: String,
    decoded_samples: usize,
}

#[derive(Debug, Deserialize)]
struct HelperWord {
    confidence: Option<f32>,
    text: String,
    start: f64,
    end: f64,
}

#[derive(Debug, Deserialize)]
struct HelperSegment {
    words: Option<Vec<HelperWord>>,
    text: String,
    start: f64,
    end: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AudioChoice {
    Original,
    Levelled,
}

#[derive(Debug, Deserialize)]
struct HelperOutput {
    audio_choice: Option<AudioChoice>,
    #[serde(default)]
    second_listens: Vec<LocalReading>,
    language_probability: Option<f32>,
    language: String,
    duration: f64,
    duration_after_vad: f64,
    segments: Vec<HelperSegment>,
    #[serde(default)]
    words: Vec<HelperWord>,
}

#[derive(Debug, Clone)]
pub struct ScoredWord {
    pub segment_id: usize,
    pub start_cs: i64,
    pub end_cs: i64,
    pub text: String,
    pub probability: f32,
}

#[derive(Debug, Deserialize)]
pub struct LocalReading {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Debug)]
pub struct FasterWhisperOutput {
    pub second_listens: Vec<LocalReading>,
    pub language_probability: Option<f32>,
    pub scored_words: Vec<ScoredWord>,
    pub language: String,
    pub duration_cs: i64,
    pub duration_after_vad_cs: i64,
    pub segments: Vec<TimedSegment>,
}

pub fn transcribe(
    runtime_home: &Path,
    audio_path: &Path,
    levelled_audio: Option<&Path>,
    model: &str,
    language: Option<&str>,
    for_review: bool,
) -> Result<FasterWhisperOutput> {
    ensure_dependency(UV_DEPENDENCY)?;
    let script = helper_script(runtime_home, true)?;
    let model_root = models_dir(runtime_home).join("faster-whisper");
    fs::create_dir_all(&model_root).context("creating faster-whisper model directory")?;
    let mut command = locked_uv("run", &script, &[]);
    command
        .arg("--audio")
        .arg(std::path::absolute(audio_path)?)
        .arg("--model")
        .arg(model)
        .arg("--download-root")
        .arg(std::path::absolute(model_root)?);
    if let Some(path) = levelled_audio {
        command
            .arg("--levelled-audio")
            .arg(std::path::absolute(path)?);
    }
    if let Some(language) = language {
        command.arg("--language").arg(language);
    }
    if for_review {
        command.arg("--second-listen");
    }
    let output = command
        .output()
        .context("failed to run uv-managed faster-whisper helper")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "faster-whisper helper failed with {}: {}",
            output.status,
            stderr.trim()
        );
    }
    let decoded: HelperOutput = serde_json::from_slice(&output.stdout)
        .context("failed to decode faster-whisper helper JSON")?;
    if levelled_audio.is_some()
        && let Some(choice) = &decoded.audio_choice
    {
        let result = match choice {
            AudioChoice::Original => "kept_original",
            AudioChoice::Levelled => "applied",
        };
        eprintln!("transcribe_audio_levelling = {result}");
    }
    decode_output(decoded)
}

fn decode_output(decoded: HelperOutput) -> Result<FasterWhisperOutput> {
    let mut legacy = decoded.words.into_iter().peekable();
    let mut segments = Vec::new();
    let mut scored_words = Vec::new();
    for (index, segment) in decoded.segments.into_iter().enumerate() {
        if segment.text.trim().is_empty() || is_silence_marker(&segment.text) {
            continue;
        }
        let cue = subtitle_cue(index + 1, segment.text, segment.start, segment.end)
            .context("faster-whisper returned invalid timing for recognised segment text")?;
        let words = segment
            .words
            .filter(|group| !group.is_empty())
            .unwrap_or_else(|| {
                // Older helpers emitted one chronological list. Assign each word once
                // by its midpoint, so a mismatched segment cannot shift later text.
                let mut group = Vec::new();
                while let Some(word) = legacy.peek() {
                    let middle = f64::midpoint(word.start, word.end);
                    if middle >= segment.end {
                        break;
                    }
                    let word = legacy.next().expect("peeked word");
                    if middle >= segment.start {
                        group.push(word);
                    }
                }
                group
            });
        // If any decoder word has no usable interval, keep the complete segment
        // caption. Filtering one token (including punctuation) can otherwise
        // make the remaining fragment appear to be a valid timed transcript.
        let timing_complete = words.iter().all(|w| timed_bounds(w.start, w.end).is_some());
        let mut words: Vec<_> = words
            .into_iter()
            .filter_map(|word| {
                let timed = timed_word(word.text, word.start, word.end)?;
                if let Some(probability) =
                    word.confidence.filter(|value| (0.0..=1.0).contains(value))
                {
                    scored_words.push(ScoredWord {
                        segment_id: cue.index,
                        start_cs: timed.start_cs,
                        end_cs: timed.end_cs,
                        text: timed.text.clone(),
                        probability,
                    });
                }
                Some(timed)
            })
            .collect();
        if !timing_complete
            || words
                .iter()
                .any(|w| w.start_cs < cue.start_cs || w.end_cs > cue.end_cs)
            || words
                .windows(2)
                .any(|pair| pair[0].end_cs > pair[1].start_cs)
        {
            words.clear();
        }
        segments.push(TimedSegment { cue, words });
    }
    Ok(FasterWhisperOutput {
        second_listens: decoded.second_listens,
        language_probability: decoded
            .language_probability
            .filter(|value| (0.0..=1.0).contains(value)),
        language: decoded.language,
        duration_cs: seconds_to_centiseconds(decoded.duration),
        duration_after_vad_cs: seconds_to_centiseconds(decoded.duration_after_vad),
        segments,
        scored_words,
    })
}

/// Provision a single locked script environment and exercise the PyAV decoder.
pub fn check(runtime_home: &Path) -> Result<()> {
    ensure_dependency(UV_DEPENDENCY)?;
    let script = helper_script(runtime_home, true)?;
    let report = check_decoder(locked_uv("run", &script, &[]))?;
    eprintln!(
        "faster_whisper_decoder = ready python={} faster_whisper={} av={} ctranslate2={} model_inference=not-checked",
        report.python, report.faster_whisper, report.av, report.ctranslate2
    );
    Ok(())
}

/// Inspect the installed helper without provisioning a runtime, model or packages.
/// uv chooses its own environment; no executable path is read from runtime files.
pub fn dependency_ready(runtime_home: &Path) -> Result<()> {
    let script = helper_script(runtime_home, false)?;
    let output = locked_uv(
        "sync",
        &script,
        &["--offline", "--check", "--output-format", "json"],
    )
    .output()
    .context("checking installed faster-whisper environment offline")?;
    require_success(
        &output,
        "faster-whisper environment is not provisioned; run lilaccaps install",
    )?;
    // uv run --no-sync does not apply to PEP 723 scripts. Execute only the
    // interpreter reported by this live, offline uv check, so eviction never
    // triggers a sync and a file in the runtime cannot select an executable.
    let synced: serde_json::Value = serde_json::from_slice(&output.stdout)
        .context("uv returned an invalid script environment report")?;
    let interpreter = synced
        .pointer("/sync/environment/python/path")
        .and_then(serde_json::Value::as_str)
        .map(Path::new)
        .filter(|p| p.is_absolute() && p.is_file())
        .context("locked faster-whisper interpreter is unavailable; run lilaccaps install")?;
    let mut command = Command::new(interpreter);
    command.args(["-I", "-B"]).arg(script);
    check_decoder(command)?;
    Ok(())
}

fn locked_uv(subcommand: &str, script: &Path, options: &[&str]) -> Command {
    let mut cmd = Command::new("uv");
    cmd.current_dir(script.parent().expect("installed helper directory"))
        .arg(subcommand)
        .args([
            "--no-config",
            "--no-python-downloads",
            "--no-build",
            "--locked",
        ])
        .env_remove("UV_EXCLUDE_NEWER")
        .env_remove("UV_FROZEN")
        .env_remove("UV_NO_SYNC")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PYTHONNOUSERSITE", "1")
        .env_remove("PYTHONPATH")
        .env_remove("PYTHONHOME");
    if subcommand == "run" {
        cmd.arg("--no-env-file");
    }
    cmd.args(options).arg("--script").arg(script);
    cmd
}

fn check_decoder(mut command: Command) -> Result<DecoderReport> {
    let output = command
        .arg("--check")
        .env("HF_HUB_OFFLINE", "1")
        .env("TRANSFORMERS_OFFLINE", "1")
        .output()
        .context("running faster-whisper decoder check")?;
    require_success(&output, "faster-whisper decoder check")?;
    let report: DecoderReport =
        serde_json::from_slice(&output.stdout).context("invalid faster-whisper decoder report")?;
    let mut version = report.python.split('.');
    if report.status != "decoder-ok"
        || report.decoded_samples != 1600
        || version.next() != Some("3")
        || !version
            .next()
            .and_then(|minor| minor.parse::<u32>().ok())
            .is_some_and(|minor| (10..14).contains(&minor))
    {
        bail!("faster-whisper decoder fixture or Python compatibility check failed");
    }
    let lock: toml::Value = toml::from_str(HELPER_LOCK).context("invalid embedded decoder lock")?;
    for (name, actual) in [
        ("faster-whisper", &report.faster_whisper),
        ("av", &report.av),
        ("ctranslate2", &report.ctranslate2),
    ] {
        if !lock["package"].as_array().is_some_and(|packages| {
            packages
                .iter()
                .any(|p| p["name"].as_str() == Some(name) && p["version"].as_str() == Some(actual))
        }) {
            bail!("installed {name} differs from its embedded decoder lock; run lilaccaps install");
        }
    }
    Ok(report)
}

fn require_success(output: &Output, label: &str) -> Result<()> {
    if !output.status.success() {
        bail!(
            "{label} failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn helper_script(home: &Path, provision: bool) -> Result<PathBuf> {
    if provision {
        fs::create_dir_all(home)?;
    }
    let mut root = home
        .canonicalize()
        .context("faster-whisper runtime is not provisioned")?;
    if !trusted_owner(&fs::metadata(&root)?) {
        bail!(
            "faster-whisper runtime must be owned by the current user and writable only by its owner"
        );
    }
    let mut hash = Sha256::new();
    hash.update(HELPER_SOURCE.as_bytes());
    hash.update([0]);
    hash.update(HELPER_LOCK.as_bytes());
    // The stable absolute path gives uv one reusable environment across working
    // directories and invocations. A different reviewed helper gets its own pair.
    let identity = finish_sha256(hash);
    for part in ["helpers", "faster-whisper", &identity] {
        root.push(part);
        if provision {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            if let Err(error) = builder.create(&root)
                && error.kind() != ErrorKind::AlreadyExists
            {
                return Err(error).context("creating private faster-whisper helper directory");
            }
        }
        let meta = fs::symlink_metadata(&root)
            .context("faster-whisper helper is not provisioned; run lilaccaps install")?;
        if !meta.is_dir() || !trusted_owner(&meta) {
            bail!("unsafe faster-whisper helper directory: {}", root.display());
        }
    }
    let script = root.join("faster_whisper_helper.py");
    for (path, expected) in [
        (&script, HELPER_SOURCE),
        (&script.with_extension("py.lock"), HELPER_LOCK),
    ] {
        match fs::symlink_metadata(path) {
            Err(err) if err.kind() == ErrorKind::NotFound && provision => {
                atomic_write(path, expected)?
            }
            Err(err) => {
                return Err(err)
                    .context("faster-whisper helper/lock not provisioned; run lilaccaps install");
            }
            Ok(meta) => {
                if !meta.is_file()
                    || !trusted_owner(&meta)
                    || meta.len() != expected.len() as u64
                    || fs::read(path)? != expected.as_bytes()
                {
                    bail!(
                        "faster-whisper helper/lock identity mismatch at {}",
                        path.display()
                    );
                }
            }
        }
    }
    Ok(script)
}

#[cfg(unix)]
fn trusted_owner(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid takes no arguments and cannot fail.
    metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o022 == 0
}

#[cfg(not(unix))]
fn trusted_owner(_: &fs::Metadata) -> bool {
    true
}

fn seconds_to_centiseconds(seconds: f64) -> i64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    (seconds * 100.0).round().min(i64::MAX as f64) as i64
}

fn timed_word(text: String, start: f64, end: f64) -> Option<TimedWord> {
    let (start_cs, end_cs) = timed_bounds(start, end)?;
    (!text.is_empty()).then_some(TimedWord {
        start_cs,
        end_cs,
        text,
    })
}

fn timed_bounds(start: f64, end: f64) -> Option<(i64, i64)> {
    let start_cs = seconds_to_centiseconds(start);
    let end_cs = seconds_to_centiseconds(end);
    (start.is_finite() && end.is_finite() && start >= 0.0 && end_cs > start_cs)
        .then_some((start_cs, end_cs))
}

fn subtitle_cue(index: usize, text: String, start: f64, end: f64) -> Option<SubtitleCue> {
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end < start {
        return None;
    }
    let start_cs = seconds_to_centiseconds(start);
    let end_cs = seconds_to_centiseconds(end).max(start_cs.saturating_add(1));
    let text = text.trim().to_string();
    (end_cs > start_cs && !text.is_empty()).then_some(SubtitleCue {
        index,
        start_cs,
        end_cs,
        text,
    })
}

#[cfg(test)]
mod tests {
    use super::{decode_output, seconds_to_centiseconds, subtitle_cue, timed_word};
    use serde_json::json;

    #[test]
    fn converts_faster_whisper_seconds_to_centiseconds() {
        assert_eq!(seconds_to_centiseconds(1.235), 124);
        assert_eq!(seconds_to_centiseconds(f64::NAN), 0);
    }

    #[test]
    fn rejects_empty_or_invalid_helper_items() {
        assert!(timed_word(String::new(), 0.0, 1.0).is_none());
        assert!(timed_word("word".into(), -0.1, 1.0).is_none());
        assert!(timed_word("word".into(), f64::NAN, 1.0).is_none());
        assert!(subtitle_cue(1, "hello".to_string(), 2.0, 1.0).is_none());
    }

    #[test]
    fn impossible_word_intervals_fall_back_locally_without_dropping_segment_text() {
        for (first_end, second_start, second_end) in [
            (0.5, 0.5, 0.5),
            (0.5, 0.5, 0.504),
            (1.2, 0.8, 1.5),
            (0.9, 1.0, 2.1),
        ] {
            let payload = json!({"language":"en","duration":4.0,"duration_after_vad":3.0,
                "segments":[{"text":"Wait.","start":0.0,"end":2.0,"words":[{"text":" Wait","start":0.0,"end":first_end},{"text":".","start":second_start,"end":second_end}]},
                            {"text":"Go.","start":3.0,"end":3.0,"words":[]},
                            {"text":"Yes.","start":3.5,"end":4.0,"words":[{"text":" Yes.","start":3.6,"end":3.9,"confidence":0.3}]}]});
            let output = decode_output(serde_json::from_value(payload).unwrap()).unwrap();
            assert_eq!(output.segments[0].cue.text, "Wait.");
            assert!(output.segments[0].words.is_empty());
            assert_eq!(output.segments[1].cue.end_cs, 301);
            assert_eq!(output.segments[2].words[0].start_cs, 360);
            assert_eq!(output.scored_words[0].segment_id, 3);
        }
        let invalid = json!({"language":"en","duration":3,"duration_after_vad":2,
            "segments":[{"text":"Keep this text.","start":2.0,"end":1.0}]});
        assert!(decode_output(serde_json::from_value(invalid).unwrap()).is_err());
    }

    #[test]
    fn offline_readiness_keeps_absent_and_modified_helper_assets_intact() {
        let home =
            crate::runtime::ScopedTempPath::directory(&std::env::temp_dir(), "locked-helper-test")
                .unwrap();
        assert!(super::dependency_ready(home.path()).is_err());
        assert!(!home.path().join("helpers").exists());
        let script = super::helper_script(home.path(), true).unwrap();
        assert_eq!(super::helper_script(home.path(), true).unwrap(), script);
        let lock = script.with_extension("py.lock");
        std::fs::write(&lock, "replaced").unwrap();
        assert!(
            super::dependency_ready(home.path())
                .unwrap_err()
                .to_string()
                .contains("identity mismatch")
        );
        assert!(super::helper_script(home.path(), true).is_err());
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), "replaced");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_helper_directory_is_never_used_or_written() {
        let home =
            crate::runtime::ScopedTempPath::directory(&std::env::temp_dir(), "locked-helper-link")
                .unwrap();
        let elsewhere = home.path().join("unrelated");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.path().join("helpers")).unwrap();
        assert!(super::helper_script(home.path(), true).is_err());
        assert_eq!(std::fs::read_dir(elsewhere).unwrap().count(), 0);
    }

    #[test]
    fn nested_words_preserve_native_times_and_optional_confidence_once() {
        let words = json!([
            {"text":" Hello","start":1.2,"end":1.5,"confidence":0.98},
            {"text":" world.","start":1.5,"end":1.95}
        ]);
        let mut payload = json!({"language":"en","language_probability":0.96,"duration":6.0,"duration_after_vad":2.0,
            "segments":[{"text":"Hello world.","start":0.0,"end":3.0,"words":words}]});
        for duplicate_flat_words in [false, true] {
            if duplicate_flat_words {
                payload["words"] = words.clone();
            }
            let output = decode_output(serde_json::from_value(payload.clone()).unwrap()).unwrap();
            assert_eq!(output.segments[0].words.len(), 2);
            assert_eq!(output.language_probability, Some(0.96));
            assert_eq!(output.scored_words.len(), 1);
            let scored = &output.scored_words[0];
            assert_eq!((scored.start_cs, scored.end_cs), (120, 150));
            assert_eq!(scored.text, " Hello");
            assert_eq!(scored.probability, 0.98);
        }
    }

    #[test]
    fn legacy_flat_words_are_assigned_by_time_without_losing_later_segments() {
        let payload = json!({"language":"en","duration":12.0,"duration_after_vad":4.0,
            "segments":[{"text":"First.","start":0.0,"end":2.0,"words":[]},
                        {"text":"Missing.","start":3.0,"end":4.0},
                        {"text":"Last.","start":10.0,"end":12.0}],
            "words":[{"text":" First.","start":0.2,"end":1.0},
                     {"text":" Last.","start":10.2,"end":11.5,"confidence":1.2}]});
        let output = decode_output(serde_json::from_value(payload).unwrap()).unwrap();
        assert_eq!(output.segments[0].words[0].text, " First.");
        assert!(output.segments[1].words.is_empty());
        assert_eq!(output.segments[2].words[0].start_cs, 1020);
        assert!(output.language_probability.is_none());
        assert!(output.scored_words.is_empty());
    }
}
