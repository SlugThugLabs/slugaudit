// slugaudit-line-exception: approved-by=split-judge; reason=Implements the finding write path: input validation, indexed-file lookup, line-range verification, and session DB persistence.
//! The `finding` write path: request/response types, input validation,
//! indexed-file lookup, line-range verification, and insert-or-refresh
//! persistence in the session findings DB.

use super::store::with_findings_write;
use crate::error_codes::{ErrorCode, invalid_params_with_code};
use crate::sync;
use crate::tools::context::{ensure_synced, internal_error, with_verified_read};
use crate::tools::{check_bytes_limit, check_path_bytes};
use rmcp::ErrorData;
use rmcp::handler::server::wrapper::{Json, Parameters};
use rusqlite::{OptionalExtension, Transaction, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub(super) const MAX_TITLE_CHARS: usize = 200;
pub(super) const MAX_DESCRIPTION_CHARS: usize = 10_000;
pub(super) const MAX_SEVERITY_CHARS: usize = 100;
pub(super) const MAX_CATEGORY_CHARS: usize = 100;
pub(in crate::tools) const MAX_FILE_BYTES: usize = 8 * 1024;

#[derive(Debug, Deserialize, JsonSchema)]
/// One AI-authored finding to store verbatim. SlugAudit validates shape and
/// bounds only; every judgment-bearing field is the caller's text.
pub struct FindingRequest {
    /// Any path inside the active project — used to select which project's
    /// database to write to. Must be a path inside an enabled project.
    #[schemars(description = "Any path inside the active project, used to select the database")]
    pub path: String,
    /// Project-relative path of the file the finding is about. Must be a file
    /// that SlugAudit has already indexed (i.e. it exists in the project at
    /// the time of the last `report`/`publish`).
    #[schemars(description = "Project-relative path of the file this finding is about")]
    pub file: String,
    /// One-based line number where the finding starts (inclusive).
    #[schemars(description = "One-based inclusive start line of the finding")]
    pub line_start: u32,
    /// One-based line number where the finding ends (inclusive). Must be >= `line_start`.
    #[schemars(description = "One-based inclusive end line of the finding")]
    pub line_end: u32,
    /// How serious the finding is, in your own words — e.g. "critical",
    /// "high", "medium", "low", "informational".
    #[schemars(
        description = "Severity of the finding, e.g. critical/high/medium/low/informational"
    )]
    pub severity: String,
    /// A short label for what kind of issue this is — e.g. "security",
    /// "performance", "correctness", "style", "maintainability".
    #[schemars(
        description = "Category label for the finding, e.g. security/performance/correctness/style"
    )]
    pub category: String,
    /// A concise, one-line title summarizing the finding. Max 200 characters.
    #[schemars(description = "Concise one-line title summarizing the finding (max 200 chars)")]
    pub title: String,
    /// A fuller explanation of what the issue is, why it matters, and (if
    /// relevant) how to fix it. Max 10,000 characters.
    #[schemars(
        description = "Detailed description of the finding, its impact, and any remediation (max 10000 chars)"
    )]
    pub description: String,
}

/// Persists exactly the conclusion the AI supplied — nothing here is generated.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FindingResponse {
    /// Row id of the stored finding in this session's findings.
    pub id: i64,
    /// Revision id the finding was recorded against.
    pub revision_id: String,
    /// Content hash of the indexed file the finding was attached to.
    pub source_hash: String,
    /// `current` for every successful write.
    pub status: &'static str,
    /// Present only when this call discarded and rebuilt the project database.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database_discard: Option<crate::sync::DatabaseDiscard>,
}

/// Records or refreshes one reviewed session finding.
///
/// # Errors
///
/// Returns an error if `request.path` isn't an active project, `request.file`
/// isn't indexed with real content, text or line bounds fail, or writing fails.
pub fn finding(
    request: &Parameters<FindingRequest>,
    sink: &dyn crate::progress::ProgressSink,
    manager: &sync::SourceSyncManager,
) -> Result<Json<FindingResponse>, ErrorData> {
    let request = &request.0;
    validate_text_fields(request)?;

    let synced = ensure_synced(&request.path, sink, manager)?;
    let (source_hash, content) = with_verified_read(&synced, |tx| fetch_file(tx, &request.file))?;
    validate_line_range(request, &content)?;
    let mut response = with_findings_write(&synced, |tx| {
        insert_finding(tx, request, source_hash, &synced.revision_id)
    })?;
    response.database_discard = synced.discard;
    Ok(Json(response))
}

/// Bounds every caller-supplied text field and basic line ordering before sync.
fn validate_text_fields(request: &FindingRequest) -> Result<(), ErrorData> {
    check_path_bytes(&request.path)?;
    check_bytes_limit(&request.file, "file", MAX_FILE_BYTES)?;
    reject_nul("file", &request.file)?;
    check_field("title", &request.title, MAX_TITLE_CHARS)?;
    check_field("description", &request.description, MAX_DESCRIPTION_CHARS)?;
    check_field("severity", &request.severity, MAX_SEVERITY_CHARS)?;
    check_field("category", &request.category, MAX_CATEGORY_CHARS)?;
    if request.line_start == 0 || request.line_end == 0 {
        return Err(invalid_params_with_code(
            "line_start and line_end are one-based; zero is not a valid line",
            ErrorCode::InvalidInput,
        ));
    }
    if request.line_start > request.line_end {
        return Err(invalid_params_with_code(
            "line_start must not exceed line_end",
            ErrorCode::InvalidInput,
        ));
    }
    Ok(())
}

fn reject_nul(name: &str, value: &str) -> Result<(), ErrorData> {
    if value.contains('\0') {
        return Err(invalid_params_with_code(
            format!("{name} must not contain NUL bytes"),
            ErrorCode::InvalidInput,
        ));
    }
    Ok(())
}

fn check_field(name: &str, value: &str, max_chars: usize) -> Result<(), ErrorData> {
    reject_nul(name, value)?;
    if value.trim().is_empty() {
        return Err(invalid_params_with_code(
            format!("{name} must not be empty"),
            ErrorCode::InvalidInput,
        ));
    }
    if value.chars().count() > max_chars {
        return Err(invalid_params_with_code(
            format!("{name} exceeds {max_chars} characters"),
            ErrorCode::InvalidInput,
        ));
    }
    Ok(())
}

fn validate_line_range(request: &FindingRequest, content: &str) -> Result<(), ErrorData> {
    let line_count = u32::try_from(content.lines().count()).map_err(|error| {
        invalid_params_with_code(
            format!(
                "{} has too many lines to attach a finding to: {error}",
                request.file
            ),
            ErrorCode::InvalidInput,
        )
    })?;
    if line_count == 0 {
        return Err(invalid_params_with_code(
            format!("{} has no lines to attach a finding to", request.file),
            ErrorCode::InvalidInput,
        ));
    }
    if request.line_end > line_count {
        return Err(invalid_params_with_code(
            format!(
                "line_end {} exceeds {}'s length ({line_count} lines)",
                request.line_end, request.file
            ),
            ErrorCode::InvalidInput,
        ));
    }
    Ok(())
}

/// Reads the indexed file's `(content_hash, content)`.
pub(super) fn fetch_file(tx: &Transaction<'_>, file: &str) -> Result<(String, String), ErrorData> {
    let row: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT content_hash, content FROM files WHERE path = ?1",
            [file],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|error| internal_error("reading the indexed file row", error))?;
    let Some((source_hash, content)) = row else {
        return Err(invalid_params_with_code(
            format!("{file} is not indexed in the current revision"),
            ErrorCode::FileNotIndexed,
        ));
    };
    let content = content.ok_or_else(|| {
        invalid_params_with_code(
            format!("{file} has no indexed source content"),
            ErrorCode::FileNotIndexed,
        )
    })?;
    Ok((source_hash, content))
}

/// Stores or refreshes one validated finding in the session findings DB.
pub(super) fn insert_finding(
    tx: &Transaction<'_>,
    request: &FindingRequest,
    source_hash: String,
    revision_id: &str,
) -> Result<FindingResponse, ErrorData> {
    let id = match find_restated(tx, request, &source_hash)? {
        Some(existing) => {
            refresh_restated(tx, request, existing)?;
            existing
        }
        None => insert_new(tx, request, &source_hash)?,
    };

    tracing::info!(
        target: "slugaudit_mcp_rust::tools::finding",
        revision_id,
        file = ?request.file,
        id,
        "finding recorded"
    );
    Ok(FindingResponse {
        database_discard: None,
        id,
        revision_id: revision_id.to_owned(),
        source_hash,
        status: "current",
    })
}

fn find_restated(
    tx: &Transaction<'_>,
    request: &FindingRequest,
    source_hash: &str,
) -> Result<Option<i64>, ErrorData> {
    tx.query_row(
        "SELECT id FROM findings \
         WHERE path = ?1 AND source_hash = ?2 AND line_start = ?3 \
           AND line_end = ?4 AND category = ?5 AND title = ?6 \
         ORDER BY id LIMIT 1",
        params![
            request.file,
            source_hash,
            request.line_start,
            request.line_end,
            request.category,
            request.title,
        ],
        |row| row.get(0),
    )
    .optional()
    .map_err(|error| internal_error("reading stored findings", error))
}

fn refresh_restated(
    tx: &Transaction<'_>,
    request: &FindingRequest,
    id: i64,
) -> Result<(), ErrorData> {
    tx.execute(
        "UPDATE findings SET severity = ?1, description = ?2 WHERE id = ?3",
        params![request.severity, request.description, id],
    )
    .map_err(|error| internal_error("updating a restated finding", error))?;
    Ok(())
}

fn insert_new(
    tx: &Transaction<'_>,
    request: &FindingRequest,
    source_hash: &str,
) -> Result<i64, ErrorData> {
    tx.execute(
        "INSERT INTO findings (\
            path, source_hash, line_start, line_end, severity, category, title, description\
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            request.file,
            source_hash,
            request.line_start,
            request.line_end,
            request.severity,
            request.category,
            request.title,
            request.description,
        ],
    )
    .map_err(|error| internal_error("inserting a session finding", error))?;
    Ok(tx.last_insert_rowid())
}
