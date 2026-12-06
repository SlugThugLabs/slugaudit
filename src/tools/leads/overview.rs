//! First-call setup overview for `leads` when `mechanic` `add` has not yet
//! run for the project in this server session.

use super::{LeadMode, LeadRows, LeadsResponse};
use crate::progress::ProgressSink;
use crate::sync::SourceSyncManager;
use crate::tools::context::{ensure_synced, operation_error, with_verified_read};
use crate::tools::page::{Page, PageLimit, PageSize};
use crate::tools::untested_language_notices;
use rmcp::ErrorData;
use rusqlite::Transaction;
use std::path::Path;

/// Syncs `path`, reads the indexed code languages, claims the one-time `leads`
/// overview for `project_root`, and returns the setup overview response.
/// Returns `Ok(None)` if a concurrent call or `mechanic add` claimed it first.
pub(super) fn try_serve(
    path: &str,
    project_root: &Path,
    mode: LeadMode,
    size: PageSize,
    sink: &dyn ProgressSink,
    manager: &SourceSyncManager,
) -> Result<Option<LeadsResponse>, ErrorData> {
    let synced = ensure_synced(path, sink, manager)?;
    let languages = with_verified_read(&synced, read_indexed_languages)?;
    // Claimed last so a failed sync or database read never consumes the
    // first-call overview.
    if !manager
        .session_mechanics()
        .claim_leads_overview(project_root)?
    {
        return Ok(None);
    }
    let overview = format_overview(&languages);
    let notices = untested_language_notices(languages.iter().map(|lang| (lang.as_str(), None)));
    let rows = match mode {
        LeadMode::Full => LeadRows::Full(Vec::new()),
        LeadMode::Compact => LeadRows::Compact(Vec::new()),
    };
    tracing::info!(
        revision_id = %synced.revision_id,
        languages = languages.len(),
        "leads first-call overview delivered"
    );
    Ok(Some(LeadsResponse {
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
        notices,
        files_not_parsed: 0,
        rows,
        files_total: 0,
        files_covered: 0,
        page_file_counts: Vec::new(),
        oversized_row: false,
    }))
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
        "First-call `leads` overview (`mechanic_counts` and `rows` are intentionally empty on this call):\n\
         \n\
         The built-in `leads` mechanics (`unwrap_calls`, `expect_calls`, `panic_calls`, `todo_calls`, \
         `assert_calls`, `diagnostics`, `comment_markers`, `credential_files`) are generic counting \
         primitives, not an audit checklist. Deciding what counts as a signal in this codebase is your call.\n\
         \n\
         Indexed code languages in this project: {language_list}\n\
         \n\
         How to set up your own leads:\n\
         1. Inspect the project's shape with `report` or `query` if you haven't already. If you are unsure \
         of Tree-sitter node or field names, test a pattern on one file with `structure` (`path`, `file`, `query`).\n\
         2. Register each custom mechanic with `mechanic` (`action: \"add\"`):\n\
            - `path`: any path in this project\n\
            - `id`: 1-64 chars of `a-z`, `0-9`, `_` (cannot match a built-in or an existing session id)\n\
            - `language`: exact lowercase language name from the index above (never `prose` or a pack alias like `shell`)\n\
            - `query`: a Tree-sitter S-expression with EXACTLY ONE capture (predicates like `#eq?` or `#match?` must reuse that single `@capture` name)\n\
            - `note`: 1-1024 bytes explaining what it counts\n\
            - `limit`: optional for `first_count` (`0` for counts-only `rows: []`, a small number like `5` or `10` to sample, or omit for a full page)\n\
         3. Valid 1-capture `query` examples:\n\
            - Rust scoped call: `(call_expression function: (scoped_identifier) @callee (#eq? @callee \"Command::new\"))`\n\
            - Rust method call: `(call_expression function: (field_expression field: (field_identifier) @m (#eq? @m \"execute\")))`\n\
            - Python call: `(call function: (identifier) @callee (#eq? @callee \"eval\"))`\n\
         4. Call `leads` again (or read `first_count` returned by `mechanic` `add`): subsequent `leads` calls \
         return `mechanic_counts` (your session mechanics first, then built-ins) and paged `rows`.\n\
         \n\
         Session mechanics live in server memory until the server exits or `project_control` `off` runs."
    )
}
