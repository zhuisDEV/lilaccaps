use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::runtime::{UV_DEPENDENCY, ensure_dependency, models_dir};
use crate::subtitles::{SubtitleCue, TimedSegment, TimedWord, is_silence_marker};

const HELPER_SOURCE: &str = include_str!("../python/faster_whisper_helper.py");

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
    let mut command = helper_command(runtime_home, audio_path, model)?;
    if let Some(path) = levelled_audio {
        command.arg("--levelled-audio").arg(path);
    }
    if let Some(language) = language {
        command.arg("--language").arg(language);
    }
    if for_review {
        command.arg("--second-listen");
    }
    let output =
        run_helper(&mut command).context("failed to run uv-managed faster-whisper helper")?;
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
    Ok(decode_output(decoded))
}

fn decode_output(decoded: HelperOutput) -> FasterWhisperOutput {
    let mut legacy = decoded.words.into_iter().peekable();
    let mut segments = Vec::new();
    let mut scored_words = Vec::new();
    for (index, segment) in decoded.segments.into_iter().enumerate() {
        let Some(cue) = subtitle_cue(index + 1, segment.text, segment.start, segment.end) else {
            continue;
        };
        if is_silence_marker(&cue.text) {
            continue;
        }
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
        let words = words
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
        segments.push(TimedSegment { cue, words });
    }
    FasterWhisperOutput {
        second_listens: decoded.second_listens,
        language_probability: decoded
            .language_probability
            .filter(|value| (0.0..=1.0).contains(value)),
        language: decoded.language,
        duration_cs: seconds_to_centiseconds(decoded.duration),
        duration_after_vad_cs: seconds_to_centiseconds(decoded.duration_after_vad),
        segments,
        scored_words,
    }
}

pub fn check(runtime_home: &Path) -> Result<()> {
    // The dependency check decodes an in-memory PCM fixture; argparse still
    // requires an audio argument, which the check never opens.
    let mut command = helper_command(runtime_home, Path::new("-"), "large-v3-turbo")?;
    let output = run_helper(command.arg("--check"))
        .context("failed to run faster-whisper dependency check")?;
    if !output.status.success() {
        bail!(
            "faster-whisper dependency check failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn helper_command(runtime_home: &Path, audio: &Path, model: &str) -> Result<Command> {
    ensure_dependency(UV_DEPENDENCY)?;
    let model_root = models_dir(runtime_home).join("faster-whisper");
    fs::create_dir_all(&model_root).with_context(|| {
        format!(
            "failed to create faster-whisper model directory {}",
            model_root.display()
        )
    })?;
    let mut command = Command::new("uv");
    // uv keys file-based script environments by path. Stdin keeps the same
    // script identity across jobs while uv resolves the embedded PEP 723 pins.
    command
        .args(["run", "--script", "-", "--audio"])
        .arg(audio)
        .arg("--model")
        .arg(model)
        .arg("--download-root")
        .arg(model_root);
    Ok(command)
}

fn run_helper(command: &mut Command) -> Result<Output> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("piped helper stdin");
    // Drain the result and diagnostics while feeding uv, including on short
    // reads or an early subprocess exit.
    let writer = std::thread::spawn(move || stdin.write_all(HELPER_SOURCE.as_bytes()));
    let output = child.wait_with_output()?;
    let written = writer
        .join()
        .map_err(|_| anyhow::anyhow!("helper stdin writer failed"))?;
    if output.status.success()
        && let Err(error) = written
        && error.kind() != ErrorKind::BrokenPipe
    {
        return Err(error).context("failed to send faster-whisper helper to uv");
    }
    Ok(output)
}

fn seconds_to_centiseconds(seconds: f64) -> i64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    (seconds * 100.0).round().min(i64::MAX as f64) as i64
}

fn timed_word(text: String, start: f64, end: f64) -> Option<TimedWord> {
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
        return None;
    }
    let start_cs = seconds_to_centiseconds(start);
    let end_cs = seconds_to_centiseconds(end);
    (end_cs > start_cs && !text.is_empty()).then_some(TimedWord {
        start_cs,
        end_cs,
        text,
    })
}

fn subtitle_cue(index: usize, text: String, start: f64, end: f64) -> Option<SubtitleCue> {
    let start_cs = seconds_to_centiseconds(start);
    let end_cs = seconds_to_centiseconds(end);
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
            let output = decode_output(serde_json::from_value(payload.clone()).unwrap());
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
        let output = decode_output(serde_json::from_value(payload).unwrap());
        assert_eq!(output.segments[0].words[0].text, " First.");
        assert!(output.segments[1].words.is_empty());
        assert_eq!(output.segments[2].words[0].start_cs, 1020);
        assert!(output.language_probability.is_none());
        assert!(output.scored_words.is_empty());
    }
}
