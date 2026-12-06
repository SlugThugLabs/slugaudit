//! `mechanic` — the auditor registers, removes and lists its own mechanics.
//!
//! SlugAudit ships no preset leads or built-in checklists: what counts as a
//! signal in a codebase is the auditor's decision, and this tool is where it
//! records and weights them. An entry is a Tree-sitter query with exactly one
//! capture over one language; `leads` counts and ranks files by the model's
//! weights, and `report` lists every registered entry. Entries are scoped per
//! canonical project root in memory and end when `project_control off` runs or
//! this server exits.

pub(in crate::tools) mod catalog;
mod list;
mod register;
pub(in crate::tools) mod scan;
mod scan_files;

use super::leads::LeadsResponse;
use super::{LegacyPaging, Page, check_bytes_limit, check_optional_path_bytes};
use crate::error_codes::{ErrorCode, invalid_params_with_code};
use crate::progress::ProgressSink;
use crate::sync;
use catalog as mechanic_catalog;
use register::{add, remove};
use rmcp::ErrorData;
use rmcp::handler::server::wrapper::{Json, Parameters};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Generous byte cap on every free-form field before the precise rules
/// (`mechanic_catalog`) run, so an oversized value is never copied or echoed.
const MAX_FIELD_BYTES: usize = 64 * 1024;

/// One session mechanic in the catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MechanicListing {
    /// The id `leads` takes as `mechanic`.
    pub id: String,
    /// The grammar this entry runs on (`rust`, `python`, ...).
    pub language: String,
    /// Relative priority weight (`1..=1000`) used by `leads` to score files.
    pub weight: u32,
    /// Tree-sitter S-expression with one capture.
    pub query: String,
    /// The auditor's note describing what it counts.
    pub note: String,
}

/// What a `mechanic` call does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MechanicAction {
    /// Register `{id, language, query, note}` and return its first count.
    Add,
    /// Remove the registered entry `id`.
    Remove,
    /// List every mechanic for this project.
    List,
}

#[derive(Debug, Deserialize, JsonSchema)]
/// One `mechanic` call: the action, the entry for `add`, the id for
/// `remove`, and the first page's size for `add`.
pub struct MechanicRequest {
    /// Any path inside the active project. Required unless `cursor` is given.
    #[serde(default)]
    pub path: Option<String>,
    /// `add`, `remove`, or `list`. Required unless `cursor` is given; ignored
    /// when `cursor` is given: a cursor only ever continues a stored `list`,
    /// and never registers or removes anything.
    #[serde(default)]
    pub action: Option<MechanicAction>,
    /// `list` only: the `page.cursor` of the previous page, copied exactly.
    /// It continues the list as it was when the first page was read, without
    /// a `path`; every other field except `page_bytes` is ignored. To page
    /// the first count `add` returns, use that response's own `page.cursor`
    /// with `leads`.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Refuses `offset` and `expected_revision` with a message
    /// that names `cursor`.
    #[serde(flatten, default)]
    #[schemars(skip)]
    pub legacy_paging: LegacyPaging,
    /// `add`/`remove`: the entry id, 1-64 characters of `a-z`, `0-9`, `_`.
    /// Must be unique within this project's session.
    #[serde(default)]
    pub id: Option<String>,
    /// `add`: the grammar the query compiles against and the indexed files
    /// it reads: exactly the lowercase name the index stores for a file
    /// (`python`, `rust`, `javascript`, `tsx`), never a capitalised name or
    /// a pack alias such as `shell` (use `bash`). Prose is refused.
    #[serde(default)]
    pub language: Option<String>,
    /// `add`: optional relative priority weight (`1..=1000`, default `1`) used
    /// by `leads` to compute per-file scores (`sum(matches * weight)`).
    #[serde(default)]
    pub weight: Option<u32>,
    /// `add`: a Tree-sitter S-expression with exactly one capture, e.g.
    /// `(call function: (identifier) @callee (#eq? @callee "eval"))`. Each
    /// distinct captured node is one row. At most `max_structure_query_bytes`
    /// bytes (16384 by default). A query that does not compile or whose trial
    /// scan is incomplete is refused.
    #[serde(default)]
    pub query: Option<String>,
    /// `add`: what this entry counts, in your words (1-1024 bytes). It is
    /// listed beside the entry in `leads`, `report` and `list`.
    #[serde(default)]
    pub note: Option<String>,
    /// `add`: maximum rows in the first page of `first_count`. Omit for
    /// everything that fits `page_bytes`, pass `0` for counts-only in
    /// `mechanic_counts` (`rows: []`, no cursor), or pass a small number (e.g.
    /// `10`) to sample rows.
    #[serde(default)]
    pub limit: Option<usize>,
    /// `add`: first page size in serialized JSON bytes, as `leads`'
    /// `page_bytes`. `list`: the size of each page of listings.
    #[serde(default)]
    pub page_bytes: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema)]
/// The catalogue after the call, and for `add` the new entry's first count.
pub struct MechanicResponse {
    /// The action that ran.
    pub action: MechanicAction,
    /// `add`/`remove`: the id the action applied to; `null` for `list`.
    pub id: Option<String>,
    /// Every registered mechanic for this project after the call, oldest first.
    pub mechanics: Vec<MechanicListing>,
    /// `add` only: the `leads` response for `mechanic` = `id` at the current
    /// revision (or `rows: []` with no cursor when `limit` is `0`). Page on
    /// with `leads`, passing `page.cursor`.
    pub first_count: Option<LeadsResponse>,
    /// `list` only: the shared paging block for `mechanics`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<Page>,
}

/// Adds, removes, or lists auditor-registered mechanics.
///
/// # Errors
///
/// `invalid_params` for an inactive project, a missing or oversized field, an
/// id already registered, invalid `weight`, a query that does not compile,
/// does not name exactly one capture, or produces an incomplete trial scan, an
/// unknown or prose language, a full session list, or a `remove` of an unknown
/// id; an internal error for a failed sync or read.
pub fn mechanic(
    request: &Parameters<MechanicRequest>,
    sink: &dyn ProgressSink,
    manager: &sync::SourceSyncManager,
) -> Result<Json<MechanicResponse>, ErrorData> {
    let request = &request.0;
    request.legacy_paging.refuse()?;
    validate(request)?;
    if request.cursor.is_some() {
        return list::list(request, sink, manager).map(Json);
    }
    let path = request.path.as_deref().ok_or_else(|| {
        invalid_params_with_code(
            "path is required when no cursor is given",
            ErrorCode::InvalidInput,
        )
    })?;
    let action = request.action.ok_or_else(|| {
        invalid_params_with_code(
            "action is required when no cursor is given",
            ErrorCode::InvalidInput,
        )
    })?;
    let root = super::project_root(path)?;
    let limits = super::limits_for_root(&root)?;
    let (id, first_count) = match action {
        MechanicAction::List => return list::list(request, sink, manager).map(Json),
        MechanicAction::Add => {
            let (id, first_count) = add(request, path, root.as_path(), &limits, sink, manager)?;
            (Some(id), Some(first_count))
        }
        MechanicAction::Remove => {
            let id = remove(request, path, root.as_path(), sink, manager)?;
            (Some(id), None)
        }
    };
    let catalog = mechanic_catalog::load(manager.session_mechanics(), root.as_path())?;
    tracing::info!(
        action = ?action,
        registered = catalog.custom.len(),
        "mechanic call completed"
    );
    Ok(Json(MechanicResponse {
        action,
        id,
        mechanics: catalog.listings(),
        first_count,
        page: None,
    }))
}

fn validate(request: &MechanicRequest) -> Result<(), ErrorData> {
    check_optional_path_bytes(request.path.as_deref())?;
    for (name, value) in [
        ("id", &request.id),
        ("language", &request.language),
        ("query", &request.query),
        ("note", &request.note),
    ] {
        if let Some(text) = value.as_deref() {
            check_bytes_limit(text, name, MAX_FIELD_BYTES)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod catalog_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod refusal_tests;

#[cfg(test)]
mod paged_tests;

#[cfg(test)]
mod scan_tests;

#[cfg(test)]
mod scan_stop_tests;
