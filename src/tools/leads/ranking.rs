//! Per-file weighted hotspot scoring and row ordering for `leads`.

use super::types::MAX_RANKED_FILES;
use super::{LeadSort, RankedFile};
use crate::tools::context::internal_error;
use rmcp::ErrorData;
use std::cmp::Reverse;
use std::collections::HashMap;

/// Accumulated match count and weighted score for one file.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct FileScore {
    pub(super) hits: i64,
    pub(super) score: i64,
}

/// One retained Tree-sitter hit with its entry index for multi-mechanic sorting.
pub(super) struct RetainedHit {
    pub(super) entry: usize,
    pub(super) file: String,
    pub(super) line: i64,
    pub(super) text: String,
}

/// Accumulates per-file `hits` and `score` (`sum(matches * weight)`) across
/// scanned session mechanics.
#[derive(Debug, Default)]
pub(super) struct ScoreBoard {
    by_file: HashMap<String, FileScore>,
}

impl ScoreBoard {
    /// Adds one match in `file` for a mechanic with `weight`.
    pub(super) fn record(&mut self, file: &str, weight: u32) -> Result<(), ErrorData> {
        let entry = self.by_file.entry(file.to_owned()).or_default();
        entry.hits = entry
            .hits
            .checked_add(1)
            .ok_or_else(|| internal_error("recording file score", "file hit count overflowed"))?;
        entry.score = entry
            .score
            .checked_add(i64::from(weight))
            .ok_or_else(|| internal_error("recording file score", "file score overflowed"))?;
        Ok(())
    }

    /// Returns the score/hits for `file`, or zero when absent.
    pub(super) fn of(&self, file: &str) -> FileScore {
        match self.by_file.get(file) {
            Some(score) => *score,
            None => FileScore::default(),
        }
    }

    /// Returns the top [`MAX_RANKED_FILES`] hotspot files sorted by
    /// `score DESC, hits DESC, file ASC`.
    pub(super) fn ranked_files(&self) -> Vec<RankedFile> {
        let mut ranked: Vec<RankedFile> = self
            .by_file
            .iter()
            .filter(|(_, tally)| tally.hits > 0)
            .map(|(file, tally)| RankedFile {
                file: file.clone(),
                score: tally.score,
                hits: tally.hits,
            })
            .collect();
        ranked.sort_by(|a, b| {
            (Reverse(a.score), Reverse(a.hits), a.file.as_str()).cmp(&(
                Reverse(b.score),
                Reverse(b.hits),
                b.file.as_str(),
            ))
        });
        ranked.truncate(MAX_RANKED_FILES);
        ranked
    }
}

/// Orders retained hits according to `sort` using `board` scores.
pub(super) fn sort_hits(hits: &mut [RetainedHit], board: &ScoreBoard, sort: LeadSort) {
    match sort {
        LeadSort::Score => hits.sort_by(|a, b| {
            let sa = board.of(&a.file);
            let sb = board.of(&b.file);
            (
                Reverse(sa.score),
                Reverse(sa.hits),
                a.file.as_str(),
                a.entry,
                a.line,
            )
                .cmp(&(
                    Reverse(sb.score),
                    Reverse(sb.hits),
                    b.file.as_str(),
                    b.entry,
                    b.line,
                ))
        }),
        LeadSort::Path => hits.sort_by(|a, b| {
            (a.entry, a.file.as_str(), a.line).cmp(&(b.entry, b.file.as_str(), b.line))
        }),
    }
}
