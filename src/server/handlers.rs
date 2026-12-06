// slugaudit-line-exception: approved-by=split-judge; reason=Single declarative MCP #[tool_router] handler registry (input_schema helper, register_tools! forwarding macro, and 10-tool wire metadata/description table); length is advertised tool descriptions, not mixed concerns or duplication.
//! The `#[tool]` handler registry for [`SlugAuditServer`].
//!
//! Every handler is declarative: it names the tool and forwards its request
//! to `crate::tools` through `SlugAuditServer::dispatch` (or `dispatch_health`
//! for `health`). The titles, descriptions, annotations, and `_meta` here are
//! the advertised wire surface checked by `check_mcp_surface`.

use crate::server::SlugAuditServer;
use crate::tools;
use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::model::{CallToolResult, ContentBlock, RequestMetaObject};
use rmcp::{ErrorData, Peer, RoleServer, tool, tool_router};
use std::sync::Arc;

/// The `inputSchema` of a tool whose arguments are `T`: the generated schema
/// without its top-level `title` and `description`.
pub(super) fn input_schema<T: schemars::JsonSchema + std::any::Any>() -> Arc<rmcp::model::JsonObject>
{
    let mut schema = rmcp::handler::server::common::schema_for_type::<T>()
        .as_ref()
        .clone();
    schema.remove("title");
    schema.remove("description");
    Arc::new(schema)
}

/// Eager-loading `_meta` advertised on every tool in `tools/list` so clients
/// that defer MCP tools behind tool search load this tool set upfront.
fn eager_tool_meta() -> rmcp::model::MetaObject {
    let mut meta = rmcp::model::MetaObject::new();
    meta.insert(
        "anthropic/alwaysLoad".to_owned(),
        serde_json::Value::Bool(true),
    );
    meta.insert(
        "antigravity/alwaysLoad".to_owned(),
        serde_json::Value::Bool(true),
    );
    meta
}

fn json_text_result<T: serde::Serialize>(response: &T) -> Result<CallToolResult, ErrorData> {
    let text = serde_json::to_string(response).map_err(|error| {
        ErrorData::internal_error(format!("failed to serialize tool response: {error}"), None)
    })?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

macro_rules! register_tools {
    (@call $self:ident, $fn_name:ident, $meta:ident, $peer:ident, $op:expr, dispatch) => {
        $self
            .dispatch($meta, $peer, stringify!($fn_name), $op)
            .await
    };
    (@call $self:ident, $fn_name:ident, $meta:ident, $peer:ident, $op:expr, dispatch_health) => {
        $self.dispatch_health($meta, $peer, $op).await
    };
    (
        $(
            $fn_name:ident ( $req:ty => $resp:ty ) via $dispatch:ident {
                title = $title:literal,
                read_only = $ro:literal,
                destructive = $destr:literal,
                description = $desc:literal $(,)?
            }
        ),* $(,)?
    ) => {
        #[tool_router(vis = "pub(crate)")]
        impl SlugAuditServer {
            $(
                #[tool(
                    input_schema = input_schema::<$req>(),
                    title = $title,
                    annotations(read_only_hint = $ro, destructive_hint = $destr),
                    meta = eager_tool_meta(),
                    description = $desc
                )]
                async fn $fn_name(
                    &self,
                    meta: RequestMetaObject,
                    peer: Peer<RoleServer>,
                    request: Parameters<$req>,
                ) -> Result<CallToolResult, ErrorData> {
                    let Json(response) = register_tools!(
                        @call self,
                        $fn_name,
                        meta,
                        peer,
                        move |sink, manager| {
                            tools::$fn_name(&request, sink.as_ref(), &manager)
                        },
                        $dispatch
                    )?;
                    json_text_result(&response)
                }
            )*
        }
    };
}

register_tools! {
    report(tools::ReportRequest => tools::ReportResponse) via dispatch {
        title = "Project snapshot",
        read_only = true,
        destructive = false,
        description = "SlugAudit indexes this repo into SQLite (files, AST symbols/calls/imports/comments, dependency edges), re-synced from disk before every call — query it instead of reading files one by one. Start here (`project_control` `on` first if not enabled), define weighted signals with `mechanic` `add`, inspect hotspots in `leads`, drill in with `query`/`structure`, and record reviewed conclusions with `finding`. Returns file/language counts, parser failures, evidence/edge counts, open findings, and `notices` (only Rust is tested). Recipes & schema: `slugaudit://queries/README.md`, `slugaudit://schema.sql`.",
    },
    leads(tools::LeadsRequest => tools::LeadsResponse) via dispatch {
        title = "Weighted mechanical leads",
        read_only = true,
        destructive = false,
        description = "Counts, weighted hotspot `ranked_files`, and paged rows from the session mechanics you registered with `mechanic` `add` (zero preset leads or canned scores; calling while none are registered returns setup instructions). Calling with ONLY `path` returns `mechanic_counts` (`count`, `weight`, `score`, `files`, `covers`, `note`) and `ranked_files` with `rows: []` — no rows dumped. Pass one `mechanic` id for `file`/`line`/`detail` rows, or `mode: compact` for `mechanic`/`file`/`line` triples. `sort` orders rows by `score` (default, hottest files first) or `path`. `pattern` narrows by substring (`\"src/\"` recursive) or segment GLOB (`\"src/*\"` direct, `\"src/**\"` recursive). Page with `page.cursor`; recipes: `slugaudit://queries/README.md`.",
    },
    mechanic(tools::MechanicRequest => tools::MechanicResponse) via dispatch {
        title = "Register auditor mechanics",
        read_only = false,
        destructive = false,
        description = "Register, remove, or list your own weighted Tree-sitter signals for `leads` (zero preset leads). `action: add` takes `id` (`a-z`, `0-9`, `_`), `language` (exact lowercase index name), `query` (Tree-sitter S-expression with exactly one capture), `note`, and optional `weight` (`1..=1000`, default `1`); returns `first_count` (`limit: 0` for counts-only `rows: []`, or small `limit` to sample). Session-scoped until server exit or `project_control` `off`. `action: remove` deletes `id`; `action: list` pages registered mechanics.",
    },
    query(tools::QueryRequest => tools::QueryResponse) via dispatch {
        title = "Read-only SQL query",
        read_only = true,
        destructive = false,
        description = "Query the indexed codebase with read-only SQL (`SELECT`/`WITH`). Key tables: \
         files (id, path, language, byte_len, content), \
         evidence (id, file_id, kind, start_line, end_line [1-based, inclusive], payload; kind is Structure, Import, Export, Comment, Docstring, Symbol, Diagnostic, Call), \
         dependency_edges (from_file_id, to_file_id, raw_import_text, resolution_kind, confidence, syntax_unmodeled). \
         Read files via `files.content`, `line_count(text)`, or `line_range(text, start, end)`. JOIN `evidence` to `files` on `file_id` and read `payload` with `json_extract`. Schema & payload keys: `slugaudit://schema.sql`, `slugaudit://queries/evidence_payload_keys.md`, `slugaudit://queries/README.md`.",
    },
    structure(tools::StructureRequest => tools::StructureResponse) via dispatch {
        title = "AST structure query",
        read_only = true,
        destructive = false,
        description = "Inspect and extract code AST structures from a file or across the project using Tree-sitter. \
         Specify `file` to search a single file, or omit `file` and specify `language` (with optional `pattern`) \
         to search across matching project files (a `language` no indexed file has fails with \
         `unknown_language`, listing the languages indexed here). Returns matched AST nodes with `file`, `start_line`, `end_line` (1-based, inclusive), \
         and `text` snippet. The `query` must name at least one capture with `@name`. \
         Examples: Rust `(function_item name: (identifier) @name body: (block) @body)`, \
         Python `(function_definition name: (identifier) @name body: (block) @body)`, \
         TypeScript/JS `(function_declaration name: (identifier) @name)`, \
         or whole-node `(class_definition) @cls`. `notices` warns when the language is untested (only Rust is).",
    },
    finding(tools::FindingRequest => tools::FindingResponse) via dispatch {
        title = "Record a finding",
        read_only = false,
        destructive = false,
        description = "Persist a conclusion you have personally reviewed about a specific file \
         and line range. Supply `path` (any path in the active project, to select the database), \
         `file` (project-relative path of the file), `line_start`/`line_end` (one-based inclusive), \
         plus `severity`, `category`, `title`, and `description` (all your own judgment — SlugAudit \
         never generates these). The finding is bound to the file's current content hash and \
         `finding_read` reports it `stale` the moment that file changes. Findings last until \
         this server exits. Use this to record reviewed issues, not raw diagnostics.",
    },
    finding_read(tools::FindingReadRequest => tools::FindingReadResponse) via dispatch {
        title = "Read session findings",
        read_only = true,
        destructive = false,
        description = "Retrieve the findings recorded in this session (since this server \
         started); a restart begins with none. Each carries `status`: `current` while its file \
         still has the content hash it was written against, `stale` once that file changed or \
         is gone. Supply `path` (any path in the active project) to select the project, and \
         optionally `file` to filter to a specific file. Results are byte-cut pages under the \
         shared `page`; call again with only `page.cursor` for the next page.",
    },
    finding_clear(tools::FindingClearRequest => tools::FindingClearResponse) via dispatch {
        title = "Clear session findings",
        read_only = false,
        destructive = true,
        description = "Delete every finding recorded in this session for the project and report \
         how many were removed (`removed`). Supply `path` (any path in the active project). Use \
         it to start clean when the user asks, for example after switching models mid-session. \
         A restart of this server already begins with no findings.",
    },
    project_control(tools::ProjectControlRequest => tools::ProjectControlResponse) via dispatch {
        title = "Enable or disable a project",
        read_only = false,
        destructive = true,
        description = "Enable (`\"action\": \"on\"`) or disable (`\"off\"`) SlugAudit for a project root (creates/deletes `.planning/slugaudit/` and updates `.gitignore` on `on`). Call `report` after enabling. Optional session `profile` (`lean`, `audit`, `adaptive`).",
    },
    health(tools::HealthRequest => tools::HealthResponse) via dispatch_health {
        title = "Operational health",
        read_only = true,
        destructive = false,
        description = "What state the server is in and what to do next: `phase`, `remedy` (the \
         call to make when no project is served), and `database.revision_id` / \
         `database.file_count`. Read-only: never syncs, never mutates, and answers a path that \
         is not an enabled project with `phase: disabled` instead of an error. Pass `path` for \
         a project's database state; without it no project is selected. `verbose: true` adds \
         `detail`, the operator view (parser pack version, skipped files, process counters, \
         host memory, result store).",
    },
}
