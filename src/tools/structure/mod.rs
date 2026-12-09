// slugaudit-line-exception: approved-by=split-judge; reason=Defines the structure tool contract, request/response types, input validation, and cursor-paged query entry point.
//! The `structure` tool contract: request/response types, input validation,
//! and cursor-paged Tree-sitter query execution.

mod exec;
mod match_node;
mod runner;
pub(in crate::tools) mod source;
mod stored;

use super::grammar::check_non_alias_non_prose_language;
use super::page::{LegacyPaging, Page, PageSize};
use super::paginate::{PageSpec, page_request, paginate_rows};
use super::{MAX_CURSOR_BYTES, MAX_PATH_BYTES, check_bytes_limit, check_path_bytes};
use crate::error_codes::{ErrorCode, invalid_params_with_code};
use crate::model::ResourceLimits;
use crate::store::StoredRow;
use crate::sync;
use exec::produce;
#[cfg(test)]
use match_node::MAX_TEXT_BYTES;
use rmcp::ErrorData;
use rmcp::handler::server::wrapper::{Json, Parameters};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use source::MAX_MULTI_FILE_TOTAL_BYTES;
use std::borrow::Cow;
use stored::{StoredMatch, cut_match_row, structure_response};

const MAX_FILTER_BYTES: usize = 8 * 1024;

#[derive(Debug, Default, Deserialize, JsonSchema)]
/// A Tree-sitter query to run against one indexed file, or every indexed
/// file of one language. The matches are stored when the call runs; the
/// response's `page.cursor` pages through that stored answer.
pub struct StructureRequest {
    /// Any path inside the active project. Required without `cursor`;
    /// ignored with one.
    #[serde(default)]
    pub path: String,
    /// The `page.cursor` of a previous response, copied exactly. It
    /// continues that stored result: nothing is synced or re-scanned, and
    /// `path` and every other request-shaping parameter are ignored
    /// (`page_bytes` still applies).
    #[serde(default)]
    pub cursor: Option<String>,
    /// Project-relative path of a single file to match against.
    /// When omitted, matches all files in the project matching `language`.
    #[serde(default)]
    pub file: Option<String>,
    /// Language grammar to use (e.g. "rust", "python", "typescript").
    /// Required when `file` is omitted; optional if `file` is provided.
    #[serde(default)]
    pub language: Option<String>,
    /// Optional path pattern (e.g. "*auth*", "src/**/*.rs") to filter files.
    #[serde(default)]
    pub pattern: Option<String>,
    /// A tree-sitter S-expression query, e.g. `(function_item name: (identifier) @name)`.
    /// At most `max_structure_query_bytes` UTF-8 bytes (16384 by default).
    /// Required without `cursor`; ignored with one.
    #[serde(default)]
    pub query: String,
    /// Whether to include full matched source text up to `MAX_TEXT_BYTES`.
    /// Defaults to true for single-file queries, and false (lean 1-line snippet) for multi-file queries.
    #[serde(default)]
    pub full_text: Option<bool>,
    /// Page size in serialized JSON bytes of `matches`. Omit it for the server
    /// default (40 KiB unless configured otherwise; `page.page_bytes` says
    /// what applied). Clamped to `max_query_response_bytes`. Pages are cut on
    /// exact match boundaries at `min(page_bytes, max_structure_matches)`.
    #[serde(default)]
    pub page_bytes: Option<usize>,
    /// Multi-file queries only: scan only files whose path sorts strictly
    /// after this one.
    #[serde(default)]
    pub start_after_file: Option<String>,
    /// Refuses the `offset` and `expected_revision` parameters.
    #[serde(flatten, default)]
    #[schemars(skip)]
    pub legacy_paging: LegacyPaging,
}

#[derive(Debug, Serialize, JsonSchema)]
/// One capture match mapped back to source coordinates, with the
/// clipping/extraction flags that bound its `text`.
pub struct StructureMatch {
    /// Project-relative file path.
    pub file: String,
    /// Capture name without `@`.
    pub capture_name: String,
    /// Tree-sitter node kind.
    pub node_kind: String,
    /// Zero-based inclusive start byte offset.
    pub start_byte: u64,
    /// Zero-based exclusive end byte offset.
    pub end_byte: u64,
    /// One-based, inclusive line where the match starts.
    pub start_line: u32,
    /// Zero-based character column on `start_line`.
    pub start_column: u32,
    /// One-based, inclusive line where the match ends.
    pub end_line: u32,
    /// Zero-based character column on `end_line`.
    pub end_column: u32,
    /// Matched text or 1-line snippet.
    pub text: String,
    /// True when `text` was truncated to fit the text/snippet cap or spans multiple lines in snippet mode.
    pub text_truncated: bool,
    /// True when UTF-8 decoding or capture naming failed.
    pub extraction_failed: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
/// The matches for one structure call, the revision they were read from,
/// and every cut that bounded them, each with the way past it.
pub struct StructureResponse {
    /// Paging for `matches`. `cursor` pages through the stored result;
    /// `completeness` says whether the scan behind it covered everything.
    pub page: Page,
    /// The grammar this query ran against.
    pub language: String,
    /// One line when `language` is untested; empty otherwise.
    pub notices: Vec<String>,
    /// This page's matches in scan order.
    pub matches: Vec<StructureMatch>,
    /// Multi-file only: matching files past the memory window not loaded in this call.
    pub files_not_scanned: usize,
    /// Content bytes of those unscanned files.
    pub bytes_not_scanned: u64,
    /// The `start_after_file` for the new request that scans past this partial result.
    pub next_start_after_file: Option<String>,
    /// Multi-file only: files the parser produced no syntax tree for.
    pub unparsed_files: Vec<String>,
    /// Multi-file only: matching files larger than `max_parse_bytes` (or the scan window).
    pub files_over_parse_limit: usize,
    /// Multi-file only: set when the execution time budget ran out while this file was parsed.
    pub parse_timed_out_file: Option<String>,
}

/// # Errors
///
/// Returns an error if `request.path` isn't an active project, `request.file`
/// isn't indexed with a detected, pack-supported language, the query text
/// is empty/too large or fails to compile, the execution budget is already
/// exhausted, the request carries `offset` or `expected_revision`, or `cursor`
/// names no readable stored result.
pub fn structure(
    request: &Parameters<StructureRequest>,
    sink: &dyn crate::progress::ProgressSink,
    manager: &sync::SourceSyncManager,
) -> Result<Json<StructureResponse>, ErrorData> {
    let request_path = request.0.path.as_str();
    validate_entry(&request.0)?;
    let limits = if request.0.cursor.is_none() && !request_path.is_empty() {
        super::resolve_limits(request_path)?
    } else {
        ResourceLimits::default()
    };
    serve(request, &limits, MAX_MULTI_FILE_TOTAL_BYTES, sink, manager)
}

#[cfg(test)]
pub(super) fn structure_with_limits(
    request: &Parameters<StructureRequest>,
    limits: &ResourceLimits,
    window_bytes: usize,
    sink: &dyn crate::progress::ProgressSink,
    manager: &sync::SourceSyncManager,
) -> Result<Json<StructureResponse>, ErrorData> {
    validate_entry(&request.0)?;
    serve(request, limits, window_bytes, sink, manager)
}

fn serve(
    request: &Parameters<StructureRequest>,
    limits: &ResourceLimits,
    window_bytes: usize,
    sink: &dyn crate::progress::ProgressSink,
    manager: &sync::SourceSyncManager,
) -> Result<Json<StructureResponse>, ErrorData> {
    let request = &request.0;
    let page = PageSize::resolve(request.page_bytes, limits)?;
    let path = (!request.path.is_empty()).then_some(request.path.as_str());
    let page_request = page_request(request.cursor.as_deref(), path, sink)?;
    if request.cursor.is_none() {
        validate_content(request, limits)?;
    }
    let mut spec = PageSpec::typed::<StoredMatch>("structure", page.bytes);
    spec.requested_page_bytes = request.page_bytes;
    spec.ceiling = limits.max_query_response_bytes;
    spec.max_rows = Some(limits.max_structure_matches.max(1));
    spec.store_limits = matches!(page_request, super::paginate::PageRequest::Fresh { .. })
        .then(|| crate::store::ResultStoreLimits::from(limits));
    let served = paginate_rows(
        manager,
        &spec,
        page_request,
        |tx, rows| produce(tx, rows, request, limits, window_bytes),
        |ctx| {
            let budget = ctx.page_bytes;
            Ok(move |row: &StoredRow, taken: usize, bytes_so_far: usize| {
                cut_match_row(row, taken, bytes_so_far, budget)
            })
        },
    )?;
    Ok(structure_response(served))
}

fn invalid_input(reason: impl Into<Cow<'static, str>>) -> ErrorData {
    invalid_params_with_code(reason, ErrorCode::InvalidInput)
}

fn validate_entry(request: &StructureRequest) -> Result<(), ErrorData> {
    request.legacy_paging.refuse()?;
    if let Some(cursor) = request.cursor.as_deref() {
        return check_bytes_limit(cursor, "cursor", MAX_CURSOR_BYTES);
    }
    check_path_bytes(&request.path)?;
    for (name, value, max_bytes) in [
        ("file", request.file.as_deref(), MAX_FILTER_BYTES),
        ("language", request.language.as_deref(), MAX_FILTER_BYTES),
        ("pattern", request.pattern.as_deref(), MAX_FILTER_BYTES),
        (
            "start_after_file",
            request.start_after_file.as_deref(),
            MAX_PATH_BYTES,
        ),
    ] {
        if let Some(text) = value {
            check_bytes_limit(text, name, max_bytes)?;
        }
    }
    Ok(())
}

fn validate_content(request: &StructureRequest, limits: &ResourceLimits) -> Result<(), ErrorData> {
    if let Some(language) = request.language.as_deref()
        && let Err(reason) = check_non_alias_non_prose_language(language)
    {
        return Err(invalid_input(reason));
    }
    if request.query.trim().is_empty() {
        return Err(invalid_input("structure query must not be empty"));
    }
    if request.query.len() > limits.max_structure_query_bytes {
        return Err(invalid_input(format!(
            "structure query is {} bytes; the limit is {} (max_structure_query_bytes)",
            request.query.len(),
            limits.max_structure_query_bytes
        )));
    }
    if request.file.is_some() && request.pattern.is_some() {
        return Err(invalid_input(
            "pattern applies only to multi-file queries; omit it with `file`",
        ));
    }
    if request.file.is_some() && request.start_after_file.is_some() {
        return Err(invalid_input(
            "start_after_file applies only to multi-file queries; omit it with `file`",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod refusal_tests;

#[cfg(test)]
mod limit_tests;

#[cfg(test)]
mod limit_query_tests;

#[cfg(test)]
mod parse_bounds_tests;

#[cfg(test)]
mod language_tests;

#[cfg(test)]
mod paged_tests;
