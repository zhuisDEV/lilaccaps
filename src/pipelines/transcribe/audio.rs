use std::ops::Range;
use std::path::Path;

use anyhow::{Context, Result};

use crate::runtime::ScopedTempPath;

/// The standalone command reports silence as an outcome. Projects retain a
/// checkpoint so status/resume can report it without re-running inference.
#[derive(Debug)]
pub(crate) struct NoSpeech;

impl std::fmt::Display for NoSpeech {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no speech detected")
    }
}

impl std::error::Error for NoSpeech {}

#[derive(Default)]
struct Passage {
    start: usize,
    end: usize,
    frames: usize,
    peak: u16,
    rms_sum: f64,
    rms_squared_sum: f64,
}

struct Gain {
    samples: Range<usize>,
    factor: f64,
}

impl Passage {
    fn record(&mut self, samples: Range<usize>, rms: f64, peak: u16) {
        if self.frames == 0 {
            self.start = samples.start;
        }
        self.end = samples.end;
        self.frames += 1;
        self.peak = self.peak.max(peak);
        self.rms_sum += rms;
        self.rms_squared_sum += rms * rms;
    }

    fn gain(&self, fade: usize, length: usize) -> Option<Gain> {
        // Treat the whole utterance as one recording. Even quiet tails of a
        // normally recorded speaker must retain their original dynamics.
        if self.frames < 5 || self.peak > 1_465 {
            return None; // Fewer than 100 ms of activity or a peak above -27 dBFS.
        }
        let mean = self.rms_sum / self.frames as f64;
        let mean_square = self.rms_squared_sum / self.frames as f64;
        // Steady low-level room noise has low variation across 20 ms frames.
        if mean < 0.00012 || mean_square < 1.25 * mean * mean {
            return None;
        }
        Some(Gain {
            samples: self.start.saturating_sub(fade)..self.end.saturating_add(fade).min(length),
            factor: (16_384.0 / f64::from(self.peak)).min(50.0),
        })
    }
}

pub(super) fn prepare(
    wav: &Path,
    temp_dir: &Path,
    enabled: bool,
) -> Result<Option<ScopedTempPath>> {
    let mut reader = hound::WavReader::open(wav).context("reading extracted audio levels")?;
    let frame_size = (reader.spec().sample_rate / 50).max(1) as usize;
    let length = reader.duration() as usize;
    let pause = frame_size * 40; // Bridge pauses shorter than 800 ms within an utterance.
    let mut passage = Passage::default();
    let mut gains = Vec::new();
    let mut audible = false;
    let mut frame_sum = 0.0;
    let mut frame_peak = 0;
    let mut frame_start = 0;
    for (position, sample) in reader.samples::<i16>().enumerate() {
        let sample = sample?;
        audible |= sample != 0;
        if audible && !enabled {
            return Ok(None);
        }
        frame_sum += f64::from(sample).powi(2);
        frame_peak = frame_peak.max(sample.unsigned_abs());
        let end = position + 1;
        if end - frame_start != frame_size && end < length {
            continue;
        }
        let rms = (frame_sum / (end - frame_start) as f64).sqrt() / 32768.0;
        if rms > 0.00008 {
            if frame_start.saturating_sub(passage.end) >= pause && passage.frames > 0 {
                gains.extend(passage.gain(frame_size, length));
                passage = Passage::default();
            }
            passage.record(frame_start..end, rms, frame_peak);
        }
        frame_start = end;
        frame_sum = 0.0;
        frame_peak = 0;
    }
    if !audible {
        return Err(NoSpeech.into());
    }
    gains.extend(passage.gain(frame_size, length));
    if gains.is_empty() {
        return Ok(None);
    }

    reader.seek(0)?;
    let (levelled, file) = ScopedTempPath::private_file(temp_dir, "levelled", Some("wav"))?;
    let mut writer = hound::WavWriter::new(std::io::BufWriter::new(file), reader.spec())?;
    let mut windows = gains.iter().peekable();
    for (position, sample) in reader.samples::<i16>().enumerate() {
        let mut sample = sample?;
        if windows.peek().is_some_and(|g| position == g.samples.end) {
            windows.next();
        }
        if let Some(gain) = windows.peek().filter(|g| g.samples.contains(&position)) {
            let distance = (position + 1 - gain.samples.start)
                .min(gain.samples.end - position)
                .min(frame_size);
            let factor = 1.0 + (gain.factor - 1.0) * distance as f64 / frame_size as f64;
            sample = (f64::from(sample) * factor).round() as i16;
        }
        writer.write_sample(sample)?;
    }
    writer.finalize()?;
    Ok(Some(levelled))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_is_confined_to_a_quiet_utterance_and_preserves_normal_speech_tails() {
        let dir = ScopedTempPath::directory(&std::env::temp_dir(), "local-gain").unwrap();
        let wav = dir.path().join("mixed.wav");
        let mut file = hound::WavWriter::create(
            &wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        let original: Vec<i16> = (0..80_000)
            .map(|i| {
                let soft = if (i / 320) % 4 < 2 { 12 } else { 110 };
                match i {
                    0..16_000 => 10_000,
                    16_000..32_000 | 48_000..80_000 => soft,
                    _ => 0,
                }
            })
            .collect();
        for sample in &original {
            file.write_sample(*sample).unwrap();
        }
        file.finalize().unwrap();
        let output = prepare(&wav, dir.path(), true).unwrap().unwrap();
        let samples = hound::WavReader::open(output.path())
            .unwrap()
            .samples::<i16>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(samples.len(), original.len());
        assert_eq!(&samples[..48_000], &original[..48_000]);
        assert!(samples[48_000..].iter().copied().max().unwrap() > 1_000);
    }

    #[test]
    fn level_quiet_speech_preserves_samples_and_leaves_steady_sound_alone() {
        let dir = ScopedTempPath::directory(&std::env::temp_dir(), "speech-levels").unwrap();
        let wav = dir.path().join("input.wav");
        let write = |quiet: bool| {
            let mut file = hound::WavWriter::create(
                &wav,
                hound::WavSpec {
                    channels: 1,
                    sample_rate: 16_000,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )
            .unwrap();
            for i in 0..32_000 {
                let envelope = if quiet && (i / 320) % 5 < 2 { 4 } else { 80 };
                file.write_sample(if i % 2 == 0 {
                    envelope as i16
                } else {
                    -(envelope as i16)
                })
                .unwrap();
            }
            file.finalize().unwrap();
        };
        write(false);
        assert!(prepare(&wav, dir.path(), true).unwrap().is_none());
        write(true);
        assert!(prepare(&wav, dir.path(), false).unwrap().is_none());
        let result = prepare(&wav, dir.path(), true).unwrap().unwrap();
        let mut boosted = hound::WavReader::open(result.path()).unwrap();
        assert_eq!(boosted.duration(), 32_000);
        assert!(boosted.samples::<i16>().any(|s| s.unwrap() > 800));
        assert!(
            hound::WavReader::open(wav)
                .unwrap()
                .samples::<i16>()
                .all(|s| s.unwrap().unsigned_abs() <= 80)
        );
    }
}
