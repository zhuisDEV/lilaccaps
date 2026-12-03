use std::path::Path;

use anyhow::{Context, Result};

use crate::caption_agent::{ReviewContext, ReviewIssue, review_transcript};
use crate::config::TranscribeCleanupConfig;
use crate::subtitles::{SrtCue, SubtitleCue};

/// The legacy cleanup entry point now shares the same bounded agent generation
/// and independent verification as the review workflow.
pub fn clean_cues(
    runtime_home: &Path,
    language: &str,
    config: &TranscribeCleanupConfig,
    cues: &[SubtitleCue],
    issues: &[ReviewIssue],
) -> Result<(Vec<SubtitleCue>, Vec<ReviewIssue>)> {
    let source = cues
        .iter()
        .map(|cue| {
            Ok(SrtCue {
                index: cue.index,
                start_ms: cue
                    .start_cs
                    .checked_mul(10)
                    .context("cue start timestamp is too large")?,
                end_ms: cue
                    .end_cs
                    .checked_mul(10)
                    .context("cue end timestamp is too large")?,
                text: cue.text.clone(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let glossary = format!("Transcript language: {language}");
    let mut context = ReviewContext::new(&glossary, &source);
    context.prior_issues = issues;
    let reviewed = review_transcript(runtime_home, config, &source, context)?;
    eprintln!("cleanup_review_issues = {}", reviewed.report.issues.len());
    let cleaned = cues
        .iter()
        .zip(reviewed.cues)
        .map(|(source, reviewed)| SubtitleCue {
            text: reviewed.text,
            ..source.clone()
        })
        .collect();
    Ok((cleaned, reviewed.report.issues))
}

pub(crate) fn is_wholesale_rewrite(source: &str, cleaned: &str) -> bool {
    let source = comparison_chars(source);
    let cleaned = comparison_chars(cleaned);
    let longest = source.len().max(cleaned.len());
    edit_distance(&source, &cleaned) > longest / 2
}

fn comparison_chars(text: &str) -> Vec<char> {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn edit_distance(left: &[char], right: &[char]) -> usize {
    let mut previous = (0..=right.len()).collect::<Vec<_>>();
    let mut current = vec![0; right.len() + 1];
    for (left_index, left_character) in left.iter().enumerate() {
        current[0] = left_index + 1;
        for (right_index, right_character) in right.iter().enumerate() {
            let substitution =
                previous[right_index] + usize::from(left_character != right_character);
            current[right_index + 1] = (current[right_index] + 1)
                .min(previous[right_index + 1] + 1)
                .min(substitution);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

#[cfg(test)]
mod tests {
    use super::is_wholesale_rewrite;

    #[test]
    fn cleanup_rejects_wholesale_rewrites_but_allows_conservative_edits() {
        assert!(!is_wholesale_rewrite("hello world", "Hello, world."));
        assert!(!is_wholesale_rewrite("今天天气很好", "今天天气真好。"));
        assert!(is_wholesale_rewrite("hello world", "完全不同内容"));
        assert!(is_wholesale_rewrite("yes", "no"));
        assert!(is_wholesale_rewrite("是", "否"));
        assert!(!is_wholesale_rewrite("no", "No!"));
    }
}
