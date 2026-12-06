//! Setup overview for `leads` when no session mechanics are registered for the project.

use super::{LeadMode, LeadRows, LeadsResponse};
use crate::progress::ProgressSink;
use crate::sync::SourceSyncManager;
use crate::tools::context::{ensure_synced, operation_error, with_verified_read};
use crate::tools::page::{Page, PageLimit, PageSize};
use crate::tools::untested_language_notices;
use rmcp::ErrorData;
use rusqlite::Transaction;

/// Syncs `path`, reads the indexed code languages, and returns the setup
/// overview response while no session mechanics are registered.
pub(super) fn serve(
    path: &str,
    mode: LeadMode,
    size: PageSize,
    sink: &dyn ProgressSink,
    manager: &SourceSyncManager,
) -> Result<LeadsResponse, ErrorData> {
    let synced = ensure_synced(path, sink, manager)?;
    let languages = with_verified_read(&synced, read_indexed_languages)?;
    let overview = format_overview(&languages);
    let notices = untested_language_notices(languages.iter().map(|lang| (lang.as_str(), None)));
    let rows = match mode {
        LeadMode::Full => LeadRows::Full(Vec::new()),
        LeadMode::Compact => LeadRows::Compact(Vec::new()),
    };
    tracing::info!(
        revision_id = %synced.revision_id,
        languages = languages.len(),
        "leads setup overview delivered"
    );
    Ok(LeadsResponse {
        page: Page {
            returned: 0,
            total: Some(0),
            complete: true,
            cursor: None,
            completeness: None,
            page_bytes: size.bytes,
            bytes_used: 0,
            limited_by: PageLimit::None,
            revision_id: synced.revision_id,
            current_disk_revision_id: None,
            database_discard: synced.discard,
        },
        overview: Some(overview),
        mechanic_counts: Vec::new(),
        ranked_files: Vec::new(),
        notices,
        files_not_parsed: 0,
        rows,
        files_total: 0,
        files_covered: 0,
        page_file_counts: Vec::new(),
        oversized_row: false,
    })
}

fn read_indexed_languages(tx: &Transaction<'_>) -> Result<Vec<String>, ErrorData> {
    let mut statement = tx
        .prepare(
            "SELECT DISTINCT language FROM files \
             WHERE file_kind = 'indexed' AND language IS NOT NULL AND language != 'prose' \
             ORDER BY language",
        )
        .map_err(|error| operation_error("reading indexed languages for leads overview", error))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| operation_error("reading indexed languages for leads overview", error))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| operation_error("reading indexed languages for leads overview", error))
}

fn format_overview(languages: &[String]) -> String {
    let language_list = if languages.is_empty() {
        "none (no non-prose code files are currently indexed)".to_owned()
    } else {
        languages.join(", ")
    };
    format!(
        "No mechanics are registered for this project yet (`mechanic_counts`, `ranked_files`, and `rows` are empty).\n\
         \n\
         SlugAudit ships zero preset leads or canned risk scores: you define and weight the exact signals you want to hunt for.\n\
         \n\
         Indexed code languages in this project: {language_list}\n\
         \n\
         How to set up your leads:\n\
         1. Register each signal with `mechanic` (`action: \"add\"`):\n\
            - `path`: any path in this project\n\
            - `id`: 1-64 chars of `a-z`, `0-9`, `_`\n\
            - `language`: exact lowercase language name from the list above (never `prose` or an alias like `shell`)\n\
            - `query`: a Tree-sitter S-expression with EXACTLY ONE capture (test node/field names on one file with `structure` if unsure)\n\
            - `note`: 1-1024 bytes explaining what it counts\n\
            - `weight`: optional priority `1..=1000` (default `1`) used by `leads` to score and rank hotspot files\n\
            - `limit`: optional for `first_count` (`0` for counts-only, small number to sample, or omit for a full page)\n\
         2. Valid 1-capture `query` examples:\n\
            - Rust scoped call: `(call_expression function: (scoped_identifier) @c (#eq? @c \"Command::new\"))`\n\
            - Rust method call: `(call_expression function: (field_expression field: (field_identifier) @m (#eq? @m \"unwrap\")))`\n\
            - Python call: `(call function: (identifier) @c (#eq? @c \"eval\"))`\n\
         3. Call `leads` again once your mechanics are registered:\n\
            - `mechanic_counts` reports per-mechanic `count`, `weight`, `score`, `files`, `covers`, and `note`\n\
            - `ranked_files` lists top hotspot files ranked by `sum(matches * weight)`\n\
            - Pass `mechanic` (or `mode: \"compact\"`) for rows sorted by `score` (default, hottest files first) or `path`\n\
         \n\
         Recipes and schema resources: `slugaudit://queries/README.md`, `slugaudit://schema.sql`."
    )
}
