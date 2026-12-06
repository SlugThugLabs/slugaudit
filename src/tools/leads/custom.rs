// slugaudit-line-exception: approved-by=split-judge; reason=Executes single-pass registered-mechanic scans for leads, tallying counts, weighted per-file scores, and sorted hits.
//! Single-pass registered-mechanic scan inside `leads`: tallies counts and
//! per-file weighted scores, optionally retains hits, and feeds them in
//! `LeadSort` order.

use super::types::MAX_RANKED_FILES;
use super::{
    CompactLeadRow, LeadMode, LeadRow, LeadSort, MAX_DETAIL_CHARS, MechanicCount, RankedFile,
    clip_detail, produce::LanguagesRead, stored::Feed,
};
use crate::tools::context::internal_error;
use crate::tools::mechanic::catalog::Catalog;
use crate::tools::mechanic::scan::{self as mechanic_scan, ScanEnd};
use crate::tools::page::Completeness;
use rmcp::ErrorData;
use rusqlite::Transaction;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

/// Accumulated match count and weighted score for one file.
#[derive(Debug, Clone, Copy, Default)]
struct FileScore {
    hits: i64,
    score: i64,
}

/// One retained Tree-sitter hit with its entry index for multi-mechanic sorting.
struct RetainedHit {
    entry: usize,
    file: String,
    line: i64,
    text: String,
}

/// Accumulates per-file `hits` and `score` (`sum(matches * weight)`) across
/// scanned session mechanics.
#[derive(Debug, Default)]
struct ScoreBoard {
    by_file: HashMap<String, FileScore>,
}

impl ScoreBoard {
    /// Adds one match in `file` for a mechanic with `weight`.
    fn record(&mut self, file: &str, weight: u32) -> Result<(), ErrorData> {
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
    fn of(&self, file: &str) -> FileScore {
        match self.by_file.get(file) {
            Some(score) => *score,
            None => FileScore::default(),
        }
    }

    /// Returns the top [`MAX_RANKED_FILES`] hotspot files sorted by
    /// `score DESC, hits DESC, file ASC`.
    fn ranked_files(&self) -> Vec<RankedFile> {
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
fn sort_hits(hits: &mut [RetainedHit], board: &ScoreBoard, sort: LeadSort) {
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

/// One entry's complete count under a pattern.
#[derive(Debug, Clone, Default)]
struct Tally {
    count: i64,
    files: i64,
    last_file: Option<String>,
}

impl Tally {
    fn record(&mut self, file: &str) -> Result<(), ErrorData> {
        let overflow =
            |what: &str| internal_error("counting mechanic hits", format!("{what} overflowed"));
        self.count = self
            .count
            .checked_add(1)
            .ok_or_else(|| overflow("the hit count"))?;
        if self.last_file.as_deref() != Some(file) {
            self.files = self
                .files
                .checked_add(1)
                .ok_or_else(|| overflow("the file count"))?;
            self.last_file = Some(file.to_owned());
        }
        Ok(())
    }
}

/// Output of one custom-mechanic scan pass over the current transaction.
pub(super) struct CustomScan {
    pub(super) counts: Vec<MechanicCount>,
    pub(super) ranked_files: Vec<RankedFile>,
    board: ScoreBoard,
    hits: Vec<RetainedHit>,
    pub(super) completeness: Completeness,
}

impl CustomScan {
    pub(super) fn feed_rows(
        mut self,
        catalog: &Catalog,
        mode: LeadMode,
        sort: LeadSort,
        feed: &mut Feed<'_, '_, '_>,
    ) -> Result<(), ErrorData> {
        sort_hits(&mut self.hits, &self.board, sort);
        for hit in self.hits {
            let registered = catalog
                .custom
                .get(hit.entry)
                .ok_or_else(|| index_out_of_range("custom", hit.entry, catalog.custom.len()))?;
            match mode {
                LeadMode::Full => feed.full(full_row(&hit.file, hit.line, &hit.text))?,
                LeadMode::Compact => feed.compact(CompactLeadRow {
                    mechanic: registered.entry.id.clone(),
                    file: hit.file,
                    line: hit.line,
                })?,
            }
        }
        Ok(())
    }
}

pub(super) fn scan_entries(
    tx: &Transaction<'_>,
    catalog: &Catalog,
    scanned: &[usize],
    retain_rows: bool,
    glob: Option<&str>,
    deadline: Option<Instant>,
    read: &LanguagesRead,
) -> Result<CustomScan, ErrorData> {
    let entry_len = catalog.custom.len();
    let mut tallies = vec![Tally::default(); entry_len];
    let mut board = ScoreBoard::default();
    let mut hits: Vec<RetainedHit> = Vec::new();
    let end = if scanned.is_empty() {
        ScanEnd::Finished
    } else {
        mechanic_scan::scan(tx, &catalog.custom, scanned, glob, deadline, &mut |hit| {
            let registered = catalog
                .custom
                .get(hit.entry)
                .ok_or_else(|| index_out_of_range("custom", hit.entry, entry_len))?;
            tallies
                .get_mut(hit.entry)
                .ok_or_else(|| index_out_of_range("tallies", hit.entry, entry_len))?
                .record(hit.file)?;
            board.record(hit.file, registered.entry.weight)?;
            if retain_rows {
                hits.push(RetainedHit {
                    entry: hit.entry,
                    file: hit.file.to_owned(),
                    line: hit.line,
                    text: hit.text.to_owned(),
                });
            }
            Ok(())
        })?
    };
    let covered_on_stop = match &end {
        ScanEnd::Finished => None,
        ScanEnd::Stopped(stop) => Some(&stop.covered_languages),
    };
    let counts = build_counts(catalog, scanned, &tallies, read, covered_on_stop)?;
    let ranked_files = board.ranked_files();
    let completeness = match end {
        ScanEnd::Finished => Completeness::Complete,
        ScanEnd::Stopped(stop) => Completeness::Partial {
            limited_by: stop.limited_by,
            resume_after_file: None,
            files_scanned: stop.files_scanned,
            files_total: stop.files_total,
        },
    };
    Ok(CustomScan {
        counts,
        ranked_files,
        board,
        hits,
        completeness,
    })
}

fn build_counts(
    catalog: &Catalog,
    scanned: &[usize],
    tallies: &[Tally],
    read: &LanguagesRead,
    covered_on_stop: Option<&HashSet<String>>,
) -> Result<Vec<MechanicCount>, ErrorData> {
    scanned
        .iter()
        .map(|&index| {
            let registered = catalog
                .custom
                .get(index)
                .ok_or_else(|| index_out_of_range("custom", index, catalog.custom.len()))?;
            let tally = tallies
                .get(index)
                .ok_or_else(|| index_out_of_range("tallies", index, tallies.len()))?;
            let covers = match covered_on_stop {
                Some(covered) if !covered.contains(registered.entry.language.as_str()) => vec![],
                _ => read.covers_language(&registered.entry.language),
            };
            let score = tally
                .count
                .checked_mul(i64::from(registered.entry.weight))
                .ok_or_else(|| internal_error("scoring mechanic hits", "score overflowed"))?;
            Ok(MechanicCount {
                mechanic: registered.entry.id.clone(),
                weight: registered.entry.weight,
                count: tally.count,
                score,
                files: tally.files,
                covers,
                note: registered.entry.note.clone(),
            })
        })
        .collect()
}

fn full_row(file: &str, line: i64, text: &str) -> LeadRow {
    let mut row = LeadRow {
        file: file.to_owned(),
        line,
        detail: text.chars().take(MAX_DETAIL_CHARS + 1).collect(),
        detail_clipped: false,
    };
    clip_detail(&mut row);
    row
}

pub(super) fn index_out_of_range(what: &str, index: usize, len: usize) -> ErrorData {
    internal_error(
        "indexing custom mechanics",
        format!("{what} index {index} >= {len}"),
    )
}

#[cfg(test)]
pub(in crate::tools) fn scan_entries_for_test(
    tx: &Transaction<'_>,
    catalog: &Catalog,
    scanned: &[usize],
    glob: Option<&str>,
    deadline: Option<Instant>,
) -> Result<(Vec<MechanicCount>, Completeness), ErrorData> {
    let read = super::produce::languages_read(tx, glob)?;
    let out = scan_entries(tx, catalog, scanned, false, glob, deadline, &read)?;
    Ok((out.counts, out.completeness))
}
