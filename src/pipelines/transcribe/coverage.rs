use std::path::Path;

use anyhow::{Context, Result};
use hound::WavReader;

use crate::subtitles::SubtitleCue;

// The extraction contract is mono, 16 kHz, signed 16-bit PCM.
const SAMPLES_PER_CS: usize = 160;
const FRAME: usize = 10 * SAMPLES_PER_CS;
const MIN_NOISE_POWER: f64 = 8.0 * 8.0;

struct Candidate {
    start: i64,
    end: i64,
    windows: usize,
}

impl Candidate {
    fn corroborated(&self, previous: i64, next: i64, duration: i64) -> bool {
        // Breathing and room sound at a caption boundary can give one or two
        // brief fluctuations. A short adjacent gap needs repeated evidence.
        let at_edge = (previous > 0 && self.start - previous <= 20)
            || (next < duration && next - self.end <= 20);
        !at_edge || self.end - self.start >= 400 || self.windows >= 3
    }
}

/// Whisper can spread a single sound description or production credit across
/// timed fragments. Keep those captions, but do not use them as evidence that
/// spoken words have been transcribed at that time.
fn annotation_len(cues: &[SubtitleCue]) -> usize {
    let Some(first) = cues.first() else { return 0 };
    let text = first.text.trim_start();
    let Some(open) = text.chars().next() else {
        return 0;
    };
    let close = match open {
        '[' => ']',
        '(' => ')',
        '（' => '）',
        '【' => '】',
        _ => return 0,
    };
    let brackets = &['[', ']', '(', ')', '（', '）', '【', '】'][..];
    let mut size = 0;
    for (i, cue) in cues.iter().take(16).enumerate() {
        if i > 0 && cue.start_cs.saturating_sub(cues[i - 1].end_cs) > 50 {
            break;
        }
        let part = if i == 0 {
            &text[open.len_utf8()..]
        } else {
            cue.text.as_str()
        }
        .trim();
        size += part.len();
        if size > 256 {
            break;
        }
        if let Some(inner) = part.strip_suffix(close) {
            return if size > close.len_utf8() && !inner.contains(brackets) {
                i + 1
            } else {
                0
            };
        }
        if part.contains(brackets) {
            break;
        }
    }
    0
}

fn spoken_intervals(mut cues: &[SubtitleCue]) -> impl Iterator<Item = (i64, i64)> + '_ {
    std::iter::from_fn(move || {
        loop {
            let (cue, rest) = cues.split_first()?;
            let skip = annotation_len(cues);
            if skip == 0 {
                cues = rest;
                return Some((cue.start_cs, cue.end_cs));
            }
            cues = &cues[skip..];
        }
    })
}

/// Inspect only uncovered audio. A stable broadband floor alongside fluctuating
/// low-frequency energy can mask speech from both Whisper and its VAD. This
/// flags a listening interval, without inferring words or a speaker.
pub(super) fn suspect_gaps(wav: &Path, cues: &[SubtitleCue]) -> Result<Vec<(i64, i64)>> {
    let mut reader = WavReader::open(wav).context("checking audio between captions")?;
    let length_cs = i64::from(reader.duration()) / SAMPLES_PER_CS as i64;
    let mut ranges = Vec::new();
    let mut previous = 0;
    for (start, end) in spoken_intervals(cues).chain(std::iter::once((length_cs, length_cs))) {
        let stop = start.min(length_cs);
        if stop - previous >= 100 {
            reader.seek((previous * SAMPLES_PER_CS as i64) as u32)?;
            let mut samples = reader.samples::<i16>();
            let mut frame = [0_i16; FRAME];
            let mut window = Vec::with_capacity(10);
            let mut pos = previous;
            let mut noise_start = previous;
            let mut extend_until = previous;
            let mut candidates = Vec::<Candidate>::new();
            while pos + 10 <= stop {
                for sample in &mut frame {
                    *sample = samples
                        .next()
                        .context("unexpected end of extracted audio")??;
                }
                pos += 10;
                let energy = band_energy(&frame);
                if energy.0 < MIN_NOISE_POWER {
                    // Stop at a pause, including one inside the same caption gap.
                    window.clear();
                    noise_start = pos;
                    extend_until = pos;
                    continue;
                }
                if pos <= extend_until
                    && let Some(last) = candidates.last_mut()
                {
                    last.end = pos;
                }
                window.push(energy);
                if window.len() == 10 {
                    if masked_audio(&window) {
                        // Quiet consonants can disappear into the noise either
                        // side of a voiced passage. Always stop at the caption.
                        let left = (pos - 100 - 300).max(noise_start);
                        extend_until = pos + 300;
                        if let Some(last) = candidates.last_mut()
                            && last.end >= left
                        {
                            last.end = pos;
                            last.windows += 1;
                        } else {
                            candidates.push(Candidate {
                                start: left,
                                end: pos,
                                windows: 1,
                            });
                        }
                    }
                    window.drain(..5);
                }
            }
            ranges.extend(
                candidates
                    .into_iter()
                    .filter(|hit| hit.corroborated(previous, stop, length_cs))
                    .map(|hit| (hit.start, hit.end)),
            );
        }
        previous = previous.max(end.min(length_cs));
    }
    Ok(ranges)
}

fn band_energy(frame: &[i16]) -> (f64, f64) {
    let mut high = 0.0;
    let mut low = 0.0;
    for group in frame.as_chunks::<8>().0 {
        let sum: i32 = group.iter().map(|&s| i32::from(s)).sum();
        low += f64::from(sum).powi(2);
        for &[first, second] in group.as_chunks::<2>().0 {
            high += (f64::from(first) - f64::from(second)).powi(2);
        }
    }
    // These two filters give equal expected energy for white noise.
    (high / FRAME as f64, low / FRAME as f64)
}

fn masked_audio(window: &[(f64, f64)]) -> bool {
    let mut high = [0.0; 10];
    let mut ratio = [0.0; 10];
    for (i, &(h, l)) in window.iter().enumerate() {
        high[i] = h;
        ratio[i] = l / h.max(1.0);
    }
    high.sort_unstable_by(f64::total_cmp);
    ratio.sort_unstable_by(f64::total_cmp);
    // Ignore dither, changing broadband volume, and narrowband tonal beds.
    // Compare quieter and louder 100 ms frames within this same second.
    high[1] >= MIN_NOISE_POWER
        && high[7] <= 2.5 * high[1]
        && ratio[1] < 8.0
        && ratio[8] > 1.6_f64.max(1.7 * ratio[1])
}

/// With no detected voice, Whisper can spread one bracketed sound description
/// over several cues. Discard it only on sustained, steady, uncorrelated noise.
pub(super) fn noise_annotation(cues: &[SubtitleCue], audio: &[f32]) -> bool {
    if audio.len() < 16_000 || cues.is_empty() || annotation_len(cues) != cues.len() {
        return false;
    }
    let mut lowest = f64::INFINITY;
    let mut highest = 0.0_f64;
    for frame in audio.chunks(4_000) {
        let mut energy = 0.0;
        let mut correlation = 0.0;
        let mut previous = 0.0;
        for &sample in frame {
            let value = f64::from(sample);
            energy += value * value;
            correlation += previous * value;
            previous = value;
        }
        if energy == 0.0 || correlation.abs() > 0.07 * energy {
            return false;
        }
        let mean = energy / frame.len() as f64;
        lowest = lowest.min(mean);
        highest = highest.max(mean);
    }
    highest < 1.6 * lowest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::ScopedTempPath;

    #[test]
    fn annotations_do_not_hide_gaps_or_absorb_surrounding_speech() {
        let cue = |start, end, text: &str| SubtitleCue {
            index: 1,
            start_cs: start,
            end_cs: end,
            text: text.into(),
        };
        let cues = [
            cue(0, 100, "（ 字"),
            cue(100, 200, "幕：製作 ）"),
            cue(200, 300, "Spoken (aside)."),
            cue(300, 400, "[music] followed by words"),
            cue(400, 500, "(unfinished"),
            cue(750, 800, "elsewhere)"),
            cue(800, 850, "[music]"),
            cue(850, 910, "Last words."),
        ];
        assert_eq!(
            spoken_intervals(&cues).collect::<Vec<_>>(),
            vec![(200, 300), (300, 400), (400, 500), (750, 800), (850, 910)]
        );
    }

    #[test]
    fn short_caption_edges_need_more_evidence_than_separate_passages() {
        let mut candidate = Candidate {
            start: 300,
            end: 550,
            windows: 1,
        };
        assert!(!candidate.corroborated(290, 900, 1000));
        assert!(!candidate.corroborated(0, 560, 1000));
        assert!(candidate.corroborated(0, 900, 1000));
        candidate.windows = 3;
        assert!(candidate.corroborated(290, 560, 1000));
    }

    #[test]
    fn only_discards_an_annotation_when_the_whole_signal_is_stationary_noise() {
        let mk = |text: &str| SubtitleCue {
            index: 1,
            start_cs: 0,
            end_cs: 100,
            text: text.into(),
        };
        let mut rng = 761_u32;
        let mut noise: Vec<_> = (0..32_000)
            .map(|_| {
                rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((rng >> 24) as f32 - 128.0) / 32768.0
            })
            .collect();
        let parts = [mk("[M"), mk("otor]")];
        assert!(noise_annotation(&parts, &noise));
        assert!(!noise_annotation(&[mk("Motor")], &noise));
        assert!(!noise_annotation(&[mk("[A] spoken words [B]")], &noise));
        for (i, sample) in noise[8000..12000].iter_mut().enumerate() {
            *sample += 0.01 * (i as f32 / 12.0).sin();
        }
        assert!(!noise_annotation(&parts, &noise));
    }

    #[test]
    fn broadband_level_changes_and_steady_coloured_noise_do_not_imply_missing_words() {
        let mut seed = 1_637_u32;
        let mut previous = 0.0;
        let mut window = Vec::new();
        let mut frame = [0_i16; FRAME];
        // Exercise correlated noise and slow broadband amplitude modulation.
        for i in 0..600 {
            for (j, value) in frame.iter_mut().enumerate() {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let white = f64::from((seed >> 24) as i16 - 128);
                previous = 0.65 * previous + 0.8 * white;
                let envelope = if i < 300 {
                    1.0
                } else {
                    1.3 + 0.7 * ((i * FRAME + j) as f64 / 1_000.0).sin()
                };
                *value = ((previous + 0.45 * white) * envelope) as i16;
            }
            window.push(band_energy(&frame));
            if window.len() == 10 {
                assert!(!masked_audio(&window), "spurious finding at {} ms", i * 100);
                window.drain(..5);
            }
        }
    }

    #[test]
    fn marks_uncovered_modulated_sound_and_excludes_covered_speech_and_stationary_noise() {
        let temp = ScopedTempPath::directory(&std::env::temp_dir(), "masked-speech").unwrap();
        let path = temp.path().join("original.wav");
        let mut writer = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        let mut rng = 9021_u32;
        for i in 0..16_000 * 17 {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = f64::from((rng >> 24) as i16 - 128);
            let modulated = (3..=6).contains(&(i / 16_000)) || (11..=14).contains(&(i / 16_000));
            let amplitude = if modulated && (i / 3200) % 2 == 0 {
                125.0
            } else {
                0.0
            };
            let sample = if (7..=10).contains(&(i / 16_000)) {
                0.0
            } else {
                noise + amplitude * (std::f64::consts::TAU * i as f64 / 80.0).sin()
            };
            writer.write_sample(sample as i16).unwrap();
        }
        writer.finalize().unwrap();
        let cue = SubtitleCue {
            index: 1,
            start_cs: 260,
            end_cs: 710,
            text: "heard".into(),
        };
        let ranges = suspect_gaps(&path, &[cue]).unwrap();
        assert_eq!(ranges.len(), 1);
        assert!(ranges[0].0 >= 900 && ranges[0].0 <= 1150);
        assert!(ranges[0].1 >= 1450);
        let uncovered = suspect_gaps(&path, &[]).unwrap();
        assert_eq!(uncovered.len(), 2);
        assert!(uncovered[0].1 <= 700 && uncovered[1].0 >= 1100);
    }
}
