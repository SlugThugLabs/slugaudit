//! Request and response schema types for the `leads` tool.

use super::super::page::{LegacyPaging, Page};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Longest `detail` string returned per row.
pub(in crate::tools) const MAX_DETAIL_CHARS: usize = 200;

/// Maximum top-scoring hotspot files included in `LeadsResponse::ranked_files`.
pub(in crate::tools) const MAX_RANKED_FILES: usize = 25;

/// Clips a row's `detail` to `MAX_DETAIL_CHARS` characters on a char boundary.
pub(in crate::tools) fn clip_detail(row: &mut LeadRow) {
    if row.detail.chars().count() <= MAX_DETAIL_CHARS {
        return;
    }
    row.detail = row.detail.chars().take(MAX_DETAIL_CHARS).collect();
    row.detail_clipped = true;
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Which mechanical counts to run, optional pattern narrowing, the page to
/// read, and the row mode.
pub struct LeadsRequest {
    /// Any path inside the active project — required unless `cursor` is given.
    #[schemars(
        description = "Any path inside the active project, used to select the database; required unless `cursor` is given"
    )]
    #[serde(default)]
    pub path: Option<String>,
    /// Optional mechanic id; omit (with default `mode: full`) for counts only
    /// (`rows: []`), or pass one id to fetch rows.
    #[schemars(
        description = "Optional mechanic id; omit (with default mode `full`) for counts only (`rows: []`), or pass one id to fetch rows"
    )]
    #[serde(default)]
    pub mechanic: Option<String>,
    /// Optional path filter: substring match without `*`/`?` (e.g. `src/`
    /// matches nested subdirectories recursively); path GLOB with `*`/`?`
    /// (`src/*` matches direct children only; `src/**` or `src/**/*.rs`
    /// matches recursively).
    #[schemars(
        description = "Optional path filter: substring match without `*`/`?` (e.g. `src/` matches nested subdirectories recursively); path GLOB with `*`/`?` (`src/*` matches direct children only; `src/**` or `src/**/*.rs` matches recursively)"
    )]
    #[serde(default)]
    pub pattern: Option<String>,
    /// Maximum rows in this page; omit for everything that fits `page_bytes`.
    #[schemars(
        description = "Max rows in this page; omit for everything that fits the byte budget (`0` clamps to `1`)"
    )]
    #[serde(default)]
    pub limit: Option<usize>,
    /// Previous page's `page.cursor`; omit for a fresh request.
    #[schemars(
        description = "The previous page's `page.cursor`, copied exactly; omit for a new request"
    )]
    #[serde(default)]
    pub cursor: Option<String>,
    /// Row representation: `full` (default) returns counts only when `mechanic`
    /// is omitted, or `detail` rows for the chosen `mechanic`; `compact`
    /// enumerates `mechanic`/`file`/`line` rows up to `page_bytes`.
    #[schemars(
        description = "Row shape: `full` (default) returns counts only when `mechanic` is omitted, or `file`/`line`/`detail` rows when `mechanic` is given; `compact` enumerates `mechanic`/`file`/`line` triples up to `page_bytes`"
    )]
    #[serde(default)]
    pub mode: LeadMode,
    /// Row ordering: `score` (default) orders rows by highest-scoring hotspot
    /// file first; `path` orders alphabetically by file path.
    #[schemars(
        description = "Row ordering: `score` (default, highest-scoring files first) or `path` (alphabetical)"
    )]
    #[serde(default)]
    pub sort: LeadSort,
    /// Page size in serialized JSON bytes for `rows`.
    #[schemars(
        description = "Page size in bytes of serialized rows; omit for the server default, clamped to the ceiling (reported)"
    )]
    #[serde(default)]
    pub page_bytes: Option<usize>,
    /// Removed `offset` / `expected_revision` parameters, accepted only to be refused.
    #[serde(flatten, default)]
    #[schemars(skip)]
    pub legacy_paging: LegacyPaging,
}

/// How a response renders its rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LeadMode {
    /// Returns counts only (`rows: []`) when `mechanic` is omitted, or clipped
    /// `detail` rows when `mechanic` is given.
    #[default]
    Full,
    /// Each row is a [`CompactLeadRow`] triple with no `detail` text; omitting
    /// `mechanic` enumerates every mechanic's rows up to `page_bytes`.
    Compact,
}

/// Row ordering for `leads` row responses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LeadSort {
    /// Highest-scoring hotspot files first (`score DESC, hits DESC, file ASC, line ASC`).
    #[default]
    Score,
    /// Alphabetical path order (`file ASC, line ASC`).
    Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
/// One hotspot file ranked by the sum of `matches * weight` across session mechanics.
pub struct RankedFile {
    /// Project-relative file path.
    pub file: String,
    /// Weighted score (`sum(matches * mechanic.weight)`).
    pub score: i64,
    /// Total mechanic matches in `file`.
    pub hits: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
/// One registered mechanic's complete counts under the request's pattern.
pub struct MechanicCount {
    /// Stable mechanic id.
    pub mechanic: String,
    /// Configured priority weight (`1..=1000`).
    pub weight: u32,
    /// Total observations under `pattern`.
    pub count: i64,
    /// Weighted contribution (`count * weight`).
    pub score: i64,
    /// Distinct files containing at least one observation.
    pub files: i64,
    /// Sorted languages covered by this mechanic under `pattern`.
    pub covers: Vec<String>,
    /// Author's note describing what this mechanic counts.
    pub note: String,
}

#[derive(Debug, Serialize, JsonSchema)]
/// One full-mode lead observation.
pub struct LeadRow {
    /// Project-relative file path.
    pub file: String,
    /// One-based start line, or `0` when the evidence carries no span.
    pub line: i64,
    /// Clipped observation text.
    pub detail: String,
    /// True when `detail` was clipped to `MAX_DETAIL_CHARS`.
    pub detail_clipped: bool,
}

/// One compact-mode lead triple.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CompactLeadRow {
    /// Mechanic id.
    pub mechanic: String,
    /// Project-relative file path.
    pub file: String,
    /// One-based start line, or `0`.
    pub line: i64,
}

/// The rows of a page, shaped by `mode`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum LeadRows {
    /// Full rows carrying `detail`.
    Full(Vec<LeadRow>),
    /// Compact triples without `detail`.
    Compact(Vec<CompactLeadRow>),
}

/// One file's row count on this page.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FileCount {
    /// Project-relative path.
    pub file: String,
    /// Rows on this page belonging to `file`.
    pub count: i64,
}

#[derive(Debug, Serialize, JsonSchema)]
/// One `leads` response: complete counts, paged rows, and coverage denominators.
pub struct LeadsResponse {
    /// Paging metadata for `rows`.
    pub page: Page,
    /// Present when no session mechanics are registered for this project yet:
    /// setup guidance for registering weighted mechanics, returned with empty
    /// `mechanic_counts`, `ranked_files`, and `rows`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
    /// Per-mechanic counts and weighted scores for this session's mechanics.
    pub mechanic_counts: Vec<MechanicCount>,
    /// Top hotspot files ranked by `sum(matches * weight)` across session mechanics.
    pub ranked_files: Vec<RankedFile>,
    /// Untested-language notices for languages covered by this answer.
    pub notices: Vec<String>,
    /// Indexed code files under `pattern` whose grammar did not run or failed.
    pub files_not_parsed: i64,
    /// This page's rows.
    pub rows: LeadRows,
    /// Distinct files holding at least one observation in scope.
    pub files_total: i64,
    /// Distinct files covered through the end of this page.
    pub files_covered: i64,
    /// Per-file histogram for this page only.
    pub page_file_counts: Vec<FileCount>,
    /// True when row 0 alone exceeded `page.page_bytes`.
    pub oversized_row: bool,
}
