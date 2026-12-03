use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::caption_agent::ReviewIssue;
use crate::faster_whisper::{LocalReading, ScoredWord};
use crate::subtitles::{SubtitleCue, is_cjk_character};

pub(super) fn language_issues(
    language: &str,
    probability: Option<f32>,
    cues: &[SubtitleCue],
) -> Vec<ReviewIssue> {
    match (probability.filter(|p| *p < 0.60), cues.first()) {
        (Some(p), Some(cue)) => vec![ReviewIssue {
            cue_id: cue.index,
            kind: "uncertain_transcript".into(),
            message: format!(
                "The recogniser identified {language} with {:.0}% confidence. Check the spoken language against the recording.",
                p * 100.0
            ),
        }],
        _ => Vec::new(),
    }
}

pub(super) fn faster_review(
    cues: &[SubtitleCue],
    language: &str,
    probability: Option<f32>,
    words: &[ScoredWord],
    readings: &[LocalReading],
    origins: &[Vec<usize>],
) -> Vec<ReviewIssue> {
    let mut issues = language_issues(language, probability, cues);
    let mut uncertain = BTreeMap::<usize, Vec<&ScoredWord>>::new();
    for word in words.iter().filter(|word| word.probability < 0.50) {
        uncertain.entry(word.segment_id).or_default().push(word);
    }
    let mut by_segment = HashMap::<usize, Vec<&SubtitleCue>>::new();
    for (cue, segments) in cues.iter().zip(origins) {
        for id in segments.iter().filter(|id| uncertain.contains_key(id)) {
            by_segment.entry(*id).or_default().push(cue);
        }
    }
    for (segment, weak) in uncertain {
        if let Some(candidates) = by_segment.get(&segment) {
            segment_issues(candidates, &weak, readings, &mut issues);
        }
    }
    issues.sort_by_key(|issue| issue.cue_id);
    issues
}

#[derive(Default)]
enum CueMatch {
    #[default]
    Missing,
    Unique(usize),
    Ambiguous,
}

fn segment_issues(
    cues: &[&SubtitleCue],
    weak: &[&ScoredWord],
    readings: &[LocalReading],
    issues: &mut Vec<ReviewIssue>,
) {
    // A fallback segment is split in proportion to text length. Its synthetic
    // times can disagree with real word times. Search the final text once for
    // each distinct token length, restricted to this segment's descendant cues.
    let keys: Vec<_> = weak.iter().map(|word| lexical_tokens(&word.text)).collect();
    let mut locations: HashMap<&[String], CueMatch> = keys
        .iter()
        .filter(|key| !key.is_empty())
        .map(|key| (key.as_slice(), CueMatch::Missing))
        .collect();
    let widths: BTreeSet<_> = locations.keys().map(|key| key.len()).collect();
    for cue in cues {
        let tokens = lexical_tokens(&cue.text);
        for width in &widths {
            for window in tokens.windows(*width) {
                if let Some(found) = locations.get_mut(window) {
                    match *found {
                        CueMatch::Missing => *found = CueMatch::Unique(cue.index),
                        CueMatch::Unique(id) if id != cue.index => *found = CueMatch::Ambiguous,
                        _ => {}
                    }
                }
            }
        }
    }
    let mut anchored = BTreeMap::<usize, Vec<&ScoredWord>>::new();
    let mut ambiguous = Vec::new();
    for (word, key) in weak.iter().zip(&keys) {
        if let Some(CueMatch::Unique(id)) = locations.get(key.as_slice()) {
            anchored.entry(*id).or_default().push(*word);
        } else {
            ambiguous.push(*word);
        }
    }
    for (id, words) in anchored {
        issues.push(word_evidence(id, &words, readings));
    }
    if !ambiguous.is_empty() {
        let first = cues[0].index;
        let mut evidence = word_evidence(first, &ambiguous, readings);
        evidence
            .message
            .push_str(" The wording could not be located uniquely within this ASR segment.");
        issues.push(evidence);
        // Keep full scores and alternatives once, and protect every possible
        // cue when a word repeats, crosses a cue break or differs from the ASR text.
        for cue in &cues[1..] {
            issues.push(ReviewIssue {
                cue_id: cue.index,
                kind: "uncertain_transcript".into(),
                message: format!("The ASR segment contains uncertain wording. See the scores and recording evidence at cue {first}."),
            });
        }
    }
}

fn lexical_tokens(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut word = String::new();
    for c in text.chars() {
        if !c.is_alphanumeric() || is_cjk_character(c) {
            if !word.is_empty() {
                result.push(std::mem::take(&mut word));
            }
            if is_cjk_character(c) {
                result.push(c.to_string());
            }
        } else {
            word.extend(c.to_lowercase());
        }
    }
    if !word.is_empty() {
        result.push(word);
    }
    result
}

fn word_evidence(cue_id: usize, words: &[&ScoredWord], readings: &[LocalReading]) -> ReviewIssue {
    let doubtful = words
        .iter()
        .map(|w| format!("“{}” ({:.0}%)", w.text.trim(), 100.0 * w.probability))
        .collect::<Vec<_>>()
        .join(", ");
    let mut message = format!("Check low-confidence ASR wording against the audio: {doubtful}.");
    for r in readings.iter().filter(|r| {
        !r.text.trim().is_empty()
            && words.iter().any(|w| {
                w.start_cs < (100.0 * r.end).round() as i64
                    && w.end_cs > (100.0 * r.start).round() as i64
            })
    }) {
        message.push_str(&format!(
            " Local second listen, including surrounding words: “{}”.",
            r.text.trim()
        ));
    }
    ReviewIssue {
        cue_id,
        kind: "uncertain_transcript".into(),
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn associates_confidence_with_originating_segments_and_readings_with_word_times() {
        let cue = |index, start_cs, end_cs| SubtitleCue {
            index,
            start_cs,
            end_cs,
            text: "original".into(),
        };
        let word = |segment_id, start_cs, end_cs, probability| ScoredWord {
            segment_id,
            start_cs,
            end_cs,
            probability,
            text: "heard".into(),
        };
        let cues = [cue(1, 0, 70), cue(2, 120, 200)];
        let words = [
            word(1, 10, 24, 0.95),
            word(99, 80, 90, 0.05),
            word(2, 130, 150, 0.21),
        ];
        let readings = [LocalReading {
            start: 1.3,
            end: 1.5,
            text: "another reading".into(),
        }];
        let issues = faster_review(
            &cues,
            "en",
            Some(0.48),
            &words,
            &readings,
            &[vec![1], vec![2]],
        );
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].cue_id, 1);
        assert!(issues[0].message.contains("48%"));
        assert_eq!(issues[1].cue_id, 2);
        assert!(issues[1].message.contains("21%"));
        assert!(issues[1].message.contains("another reading"));
        assert!(faster_review(&cues, "en", None, &[], &[], &[]).is_empty());
    }
    #[test]
    fn split_fallback_anchors_uncertainty_in_its_own_final_text() {
        use crate::pipelines::transcribe::{WordCueOptions, select_segment_cues};
        use crate::subtitles::{CuePolicy, TimedSegment, TimedWord, optimize_cues_with_origins};
        let cue = |index, start_cs, end_cs, text: &str| SubtitleCue {
            index,
            start_cs,
            end_cs,
            text: text.into(),
        };
        let policy = CuePolicy {
            min_duration_cs: 1,
            max_duration_cs: 600,
            end_padding_cs: 0,
            max_chars_per_line: 16,
            max_cjk_chars_per_line: 10,
            max_lines: 1,
        };
        let weak = ScoredWord {
            segment_id: 11,
            text: " Mara".into(),
            start_cs: 450,
            end_cs: 480,
            probability: 0.2,
        };
        let segments = vec![
            TimedSegment {
                cue: cue(
                    11,
                    0,
                    600,
                    "Call Mara tomorrow and send the signed confirmation by email.",
                ),
                words: vec![TimedWord {
                    text: weak.text.clone(),
                    start_cs: weak.start_cs,
                    end_cs: weak.end_cs,
                }],
            },
            TimedSegment {
                cue: cue(12, 600, 800, "Mara went home."),
                words: vec![],
            },
        ];
        let selected = select_segment_cues(
            segments,
            WordCueOptions {
                policy,
                pause_split_cs: 50,
            },
        );
        assert_eq!(selected.fallback_segments, 2);
        let mut origins = Vec::new();
        let cues = optimize_cues_with_origins(selected.cues, 800, policy, Some(&mut origins));
        let warned = faster_review(&cues, "en", None, &[weak], &[], &origins);
        assert_eq!(warned.len(), 1);
        assert_eq!(warned[0].cue_id, cues[0].index);
        assert!(cues[0].text.contains("Mara"));
        assert!(cues[0].end_cs < 450);
    }

    #[test]
    fn ambiguous_word_protects_only_descendants_of_its_originating_segment() {
        use crate::subtitles::{CuePolicy, optimize_cues_with_origins};
        let cue = |index, text: &str| SubtitleCue {
            index,
            start_cs: 0,
            end_cs: 800,
            text: text.into(),
        };
        let policy = CuePolicy {
            min_duration_cs: 1,
            max_duration_cs: 800,
            end_padding_cs: 0,
            max_chars_per_line: 10,
            max_cjk_chars_per_line: 6,
            max_lines: 1,
        };
        let mut origins = Vec::new();
        let cues = optimize_cues_with_origins(
            vec![cue(4, "Mara came. Mara left."), cue(5, "Mara stayed here.")],
            800,
            policy,
            Some(&mut origins),
        );
        let weak = ScoredWord {
            segment_id: 4,
            text: "Mara".into(),
            start_cs: 400,
            end_cs: 420,
            probability: 0.2,
        };
        let issues = faster_review(&cues, "en", None, &[weak], &[], &origins);
        let expected: Vec<_> = cues
            .iter()
            .zip(&origins)
            .filter(|(_, ids)| ids.contains(&4))
            .map(|(c, _)| c.index)
            .collect();
        assert!(expected.len() > 1 && expected.len() < cues.len());
        assert_eq!(
            issues.iter().map(|i| i.cue_id).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            issues.iter().filter(|i| i.message.contains("20%")).count(),
            1
        );
        assert!(
            cues.iter()
                .zip(&origins)
                .any(|(c, ids)| c.text.contains("here") && ids == &[5])
        );
        assert_eq!(lexical_tokens("小明來了"), ["小", "明", "來", "了"]);
        assert_ne!(lexical_tokens("Tamara"), lexical_tokens("Mara"));
    }
}
