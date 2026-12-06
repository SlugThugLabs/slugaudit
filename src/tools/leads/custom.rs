//! Single-pass registered-mechanic scan inside `leads`: tallies counts and
//! per-file weighted scores, optionally retains hits, and feeds them in
//! `LeadSort` order.

use super::{
    CompactLeadRow, LeadMode, LeadRow, LeadSort, MAX_DETAIL_CHARS, MechanicCount, RankedFile,
    clip_detail,
    coverage::LanguagesRead,
    ranking::{RetainedHit, ScoreBoard, sort_hits},
    stored::Feed,
};
use crate::tools::context::internal_error;
use crate::tools::mechanic::catalog::Catalog;
use crate::tools::mechanic::scan::{self as mechanic_scan, ScanEnd};
use crate::tools::page::Completeness;
use rmcp::ErrorData;
use rusqlite::Transaction;
use std::collections::HashSet;
use std::time::Instant;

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
    let read = super::coverage::languages_read(tx, glob)?;
    let out = scan_entries(tx, catalog, scanned, false, glob, deadline, &read)?;
    Ok((out.counts, out.completeness))
}
