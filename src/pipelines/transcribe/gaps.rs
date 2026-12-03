//! User-facing evidence of speech potentially obscured by noise in ASR output.
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::caption_agent::ReviewIssue;
use crate::subtitles::{SrtCue, format_timestamp};

const MAX_INTERVALS: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MediaInterval {
    start_ms: i64,
    end_ms: i64,
}

impl fmt::Display for MediaInterval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}–{}",
            format_timestamp(self.start_ms),
            format_timestamp(self.end_ms)
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct CoverageGaps {
    intervals: Vec<MediaInterval>,
    #[serde(default, skip_serializing_if = "is_zero")]
    omitted: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl CoverageGaps {
    pub(super) fn from_audio(mut intervals: Vec<(i64, i64)>, start_cs: i64) -> Self {
        intervals.retain(|&(start, end)| start >= 0 && start < end);
        intervals.sort_unstable_by_key(|&(start, end)| (std::cmp::Reverse(end - start), start));
        let omitted = intervals.len().saturating_sub(MAX_INTERVALS);
        intervals.truncate(MAX_INTERVALS);
        intervals.sort_unstable();
        let to_ms = |cs: i64| cs.saturating_add(start_cs).saturating_mul(10);
        Self {
            intervals: intervals
                .into_iter()
                .map(|(start, end)| MediaInterval {
                    start_ms: to_ms(start),
                    end_ms: to_ms(end),
                })
                .collect(),
            omitted,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.intervals.is_empty()
    }

    pub fn valid(&self) -> bool {
        self.intervals.len() <= MAX_INTERVALS
            && (self.omitted == 0 || self.intervals.len() == MAX_INTERVALS)
            && self
                .intervals
                .iter()
                .all(|gap| gap.start_ms >= 0 && gap.start_ms < gap.end_ms)
    }

    pub fn total(&self) -> usize {
        self.intervals.len().saturating_add(self.omitted)
    }

    pub fn warnings(&self) -> impl Iterator<Item = String> + '_ {
        (0..self.intervals.len()).map(|i| self.warning(i))
    }

    fn warning(&self, i: usize) -> String {
        let mut message = format!(
            "Possible missed speech in noisy audio at {}. Listen there to check what was said.",
            self.intervals[i]
        );
        if i == 0 && self.omitted > 0 {
            message.push_str(&format!(
                " Showing the {} longest of {} suspected gaps.",
                self.intervals.len(),
                self.total()
            ));
        }
        message
    }

    /// A user may change cue IDs or timings while reviewing a source SRT.
    /// Recompute the pointer from the fixed media interval before each review.
    pub fn reanchor(&self, issues: &mut Vec<ReviewIssue>, cues: &[SrtCue]) {
        if !self.is_empty() {
            issues.retain(|issue| issue.kind != "coverage_gap");
            issues.extend(
                self.issues_for(cues.iter().map(|cue| (cue.index, cue.start_ms, cue.end_ms))),
            );
        }
    }

    pub fn issues_for(
        &self,
        cues: impl Iterator<Item = (usize, i64, i64)> + Clone,
    ) -> Vec<ReviewIssue> {
        self.intervals
            .iter()
            .enumerate()
            .filter_map(|(i, gap)| {
                // The cue ID locates the interval in text review. A warning does
                // not imply there is anything wrong with the neighbouring words.
                let (cue_id, _, _) = cues.clone().min_by_key(|&(_, start, end)| {
                    gap.start_ms
                        .saturating_sub(end)
                        .max(start.saturating_sub(gap.end_ms))
                        .max(0)
                })?;
                Some(ReviewIssue {
                    cue_id,
                    kind: "coverage_gap".into(),
                    message: self.warning(i),
                })
            })
            .collect()
    }
}

impl fmt::Display for CoverageGaps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "No captions were produced. Review the indicated audio intervals before retrying transcription or supplying subtitles."
        )
    }
}

impl std::error::Error for CoverageGaps {}

#[derive(Debug)]
pub(super) struct EmptyDecode(pub String);

impl fmt::Display for EmptyDecode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EmptyDecode {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_longest_gaps_once_and_uses_nearest_cue_only_as_pointer() {
        let gaps =
            CoverageGaps::from_audio((0..10).map(|i| (100 * i, 100 * i + i + 1)).collect(), 100);
        assert_eq!(gaps.intervals.len(), 8);
        assert_eq!(gaps.total(), 10);
        let cues = [(7, 0, 2000), (22, 4050, 4200)];
        let issues = gaps.issues_for(cues.into_iter());
        assert_eq!(issues[0].cue_id, 7);
        assert!(issues[0].message.contains("00:00:03,000–00:00:03,030"));
        assert_eq!(issues[1].cue_id, 22);
        assert!(issues[0].message.contains("8 longest of 10"));
    }
}
