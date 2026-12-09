// slugaudit-line-exception: approved-by=split-judge; reason=Rust mod/#[path] declaration evidence extraction and SQLite rust_mod_path metadata queries
//! Rust `mod` / `#[path = "..."]` declaration evidence extraction and SQLite
//! `rust_mod_path` metadata queries for incremental edge resolution.

use super::FileRecord;
use super::revision::{RevisionError, check_deadline};
use super::revision_edges::{UpsertedEdgeInput, load_path_to_id, load_workspace_crates};
use crate::graph::{ImportSource, RustModuleParents, WorkspaceCrates};
use crate::model::{EvidenceItem, EvidencePayload};
use crate::util::Deadline;
use rusqlite::{Transaction, params};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

const RUST_PATH_ATTR_EVIDENCE_FILTER_SQL: &str = "e.kind = 'Structure' AND instr(e.payload, 'rust_mod_path') > 0 \
    AND (json_extract(e.payload, '$.rust_mod_path.path_attr') IS NOT NULL \
         OR json_array_length(COALESCE(json_extract(e.payload, '$.rust_mod_path.extra_path_attrs'), '[]')) > 0)";

/// External Rust `mod <name>;` declaration metadata extracted from a
/// `Structure` `Module` evidence item carrying `rust_mod_path`.
#[derive(Debug, Clone)]
pub(super) struct RustModDecl {
    pub(super) name: String,
    pub(super) path_attr: Option<String>,
    pub(super) inline_segments: Vec<String>,
}

/// Canonical `(name, path_attr, inline_dir, inline_segments)` tuple for a Rust
/// `mod` declaration with an explicit `#[path = "..."]` attribute, sorted to
/// detect actual `#[path]` changes across revisions.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RustPathAttrTuple {
    name: String,
    path_attr: String,
    inline_dir: String,
    inline_segments: Vec<String>,
}

pub(super) fn is_rust_path(relative_path: &str) -> bool {
    Path::new(relative_path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
}

fn push_rust_mod_decls(
    decls: &mut Vec<RustModDecl>,
    name: String,
    inline_segments: Vec<String>,
    attrs: impl IntoIterator<Item = String>,
) {
    let mut iter = attrs.into_iter().peekable();
    if iter.peek().is_none() {
        decls.push(RustModDecl {
            name,
            path_attr: None,
            inline_segments,
        });
        return;
    }
    for attr in iter {
        decls.push(RustModDecl {
            name: name.clone(),
            path_attr: Some(attr),
            inline_segments: inline_segments.clone(),
        });
    }
}

fn extract_rust_mod_info(evidence: &[EvidenceItem]) -> (Vec<RustModDecl>, Vec<RustPathAttrTuple>) {
    let mut decls = Vec::new();
    let mut path_attrs = Vec::new();
    for item in evidence {
        let EvidencePayload::Structure(structure) = &item.payload else {
            continue;
        };
        let Some(mod_path) = &structure.rust_mod_path else {
            continue;
        };
        let Some(name) = &structure.name else {
            continue;
        };
        let inline_segments =
            resolve_inline_segments(&mod_path.inline_dir, Some(&mod_path.inline_segments));
        let attrs: Vec<String> = mod_path
            .path_attr
            .iter()
            .chain(mod_path.extra_path_attrs.iter())
            .cloned()
            .collect();
        for attr in &attrs {
            path_attrs.push(RustPathAttrTuple {
                name: name.clone(),
                path_attr: attr.clone(),
                inline_dir: mod_path.inline_dir.clone(),
                inline_segments: inline_segments.clone(),
            });
        }
        push_rust_mod_decls(&mut decls, name.clone(), inline_segments, attrs);
    }
    path_attrs.sort();
    (decls, path_attrs)
}

fn resolve_inline_segments(inline_dir: &str, explicit: Option<&[String]>) -> Vec<String> {
    if let Some(segments) = explicit
        && (!segments.is_empty() || inline_dir.is_empty())
    {
        return segments.to_vec();
    }
    inline_dir
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(super) fn decode_json_string_vec(
    col_index: usize,
    raw: Option<&str>,
) -> Result<Option<Vec<String>>, rusqlite::Error> {
    match raw {
        Some(s) => serde_json::from_str::<Vec<String>>(s)
            .map(Some)
            .map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    col_index,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            }),
        None => Ok(None),
    }
}

fn decode_inline_segments(
    col_index: usize,
    inline_dir: &str,
    inline_segments_json: Option<&str>,
) -> Result<Vec<String>, rusqlite::Error> {
    let parsed = decode_json_string_vec(col_index, inline_segments_json)?;
    Ok(resolve_inline_segments(inline_dir, parsed.as_deref()))
}

fn decode_extra_path_attrs(
    col_index: usize,
    extra_json: &str,
) -> Result<Vec<String>, rusqlite::Error> {
    if extra_json == "[]" {
        return Ok(Vec::new());
    }
    match decode_json_string_vec(col_index, Some(extra_json))? {
        Some(paths) => Ok(paths),
        None => Ok(Vec::new()),
    }
}

/// Fast check via `idx_evidence_rust_mod_path` for whether `evidence` stores
/// any explicit Rust `#[path = "..."]` / `#[cfg_attr(..., path = "...")]`
/// metadata.
fn any_stored_rust_path_attr_exists(tx: &Transaction<'_>) -> Result<bool, rusqlite::Error> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM evidence e WHERE {RUST_PATH_ATTR_EVIDENCE_FILTER_SQL})"
    );
    tx.prepare_cached(&sql)?.query_row([], |row| row.get(0))
}

/// Loads sorted stored `#[path]` tuples grouped by declaring `files.path`
/// BEFORE `apply_deletions`, `copy_staged_files_to_tx`, or `upsert_skipped_files`
/// mutate `evidence`.
fn load_all_stored_rust_path_attrs(
    tx: &Transaction<'_>,
) -> Result<HashMap<String, Vec<RustPathAttrTuple>>, rusqlite::Error> {
    let sql = format!(
        "SELECT f.path, \
                COALESCE(json_extract(e.payload, '$.name'), ''), \
                json_extract(e.payload, '$.rust_mod_path.path_attr'), \
                COALESCE(json_extract(e.payload, '$.rust_mod_path.extra_path_attrs'), '[]'), \
                COALESCE(json_extract(e.payload, '$.rust_mod_path.inline_dir'), ''), \
                json_extract(e.payload, '$.rust_mod_path.inline_segments') \
         FROM files f \
         JOIN evidence e ON e.file_id = f.id \
         WHERE f.language = 'rust' AND {RUST_PATH_ATTR_EVIDENCE_FILTER_SQL}"
    );
    let mut stmt = tx.prepare_cached(&sql)?;
    let rows = stmt.query_map([], |row| {
        let file_path: String = row.get(0)?;
        let name: String = row.get(1)?;
        let primary: Option<String> = row.get(2)?;
        let extra_json: String = row.get(3)?;
        let inline_dir: String = row.get(4)?;
        let seg_json: Option<String> = row.get(5)?;
        let extra_path_attrs = decode_extra_path_attrs(3, &extra_json)?;
        let inline_segments = decode_inline_segments(5, &inline_dir, seg_json.as_deref())?;
        Ok((
            file_path,
            name,
            primary,
            extra_path_attrs,
            inline_dir,
            inline_segments,
        ))
    })?;
    let mut by_file: HashMap<String, Vec<RustPathAttrTuple>> = HashMap::new();
    for row in rows {
        let (file_path, name, primary, extra_path_attrs, inline_dir, inline_segments) = row?;
        let entry = by_file.entry(file_path).or_default();
        for path_attr in primary.into_iter().chain(extra_path_attrs) {
            entry.push(RustPathAttrTuple {
                name: name.clone(),
                path_attr,
                inline_dir: inline_dir.clone(),
                inline_segments: inline_segments.clone(),
            });
        }
    }
    for tuples in by_file.values_mut() {
        tuples.sort();
    }
    Ok(by_file)
}

pub(super) fn load_rust_module_parents(
    tx: &Transaction<'_>,
    known_paths: &HashSet<&str>,
    workspace_crates: &WorkspaceCrates,
) -> Result<RustModuleParents, rusqlite::Error> {
    let sql = format!(
        "SELECT f.path, \
                json_extract(e.payload, '$.rust_mod_path.path_attr'), \
                COALESCE(json_extract(e.payload, '$.rust_mod_path.extra_path_attrs'), '[]'), \
                COALESCE(json_extract(e.payload, '$.rust_mod_path.inline_dir'), ''), \
                json_extract(e.payload, '$.rust_mod_path.inline_segments') \
         FROM evidence e JOIN files f ON f.id = e.file_id \
         WHERE f.language = 'rust' AND {RUST_PATH_ATTR_EVIDENCE_FILTER_SQL} \
         ORDER BY f.path, e.start_byte"
    );
    let mut statement = tx.prepare_cached(&sql)?;
    let rows = statement.query_map([], |row| {
        let declaring_file: String = row.get(0)?;
        let primary: Option<String> = row.get(1)?;
        let extra_json: String = row.get(2)?;
        let inline_dir: String = row.get(3)?;
        let seg_json: Option<String> = row.get(4)?;
        let extra_path_attrs = decode_extra_path_attrs(2, &extra_json)?;
        let segments = decode_inline_segments(4, &inline_dir, seg_json.as_deref())?;
        Ok((declaring_file, primary, extra_path_attrs, segments))
    })?;
    let mut parents = RustModuleParents::new();
    for row in rows {
        let (declaring_file, primary, extra_path_attrs, segments) = row?;
        for path_attr in primary.into_iter().chain(extra_path_attrs) {
            crate::graph::insert_rust_mod_parent_segments_in_context(
                &mut parents,
                &declaring_file,
                &path_attr,
                segments.clone(),
                known_paths,
                workspace_crates,
            );
        }
    }
    Ok(parents)
}

pub(super) fn load_file_rust_mod_decls(
    tx: &Transaction<'_>,
    file_id: i64,
) -> Result<Vec<RustModDecl>, rusqlite::Error> {
    let mut mod_stmt = tx.prepare_cached(
        "SELECT json_extract(payload, '$.name'), \
                json_extract(payload, '$.rust_mod_path.path_attr'), \
                COALESCE(json_extract(payload, '$.rust_mod_path.extra_path_attrs'), '[]'), \
                COALESCE(json_extract(payload, '$.rust_mod_path.inline_dir'), ''), \
                json_extract(payload, '$.rust_mod_path.inline_segments') \
         FROM evidence \
         WHERE file_id = ?1 AND kind = 'Structure' AND instr(payload, 'rust_mod_path') > 0 \
         ORDER BY id",
    )?;
    let rows = mod_stmt.query_map(params![file_id], |row| {
        let name: Option<String> = row.get(0)?;
        let primary: Option<String> = row.get(1)?;
        let extra_json: String = row.get(2)?;
        let inline_dir: String = row.get(3)?;
        let seg_json: Option<String> = row.get(4)?;
        let extras = decode_extra_path_attrs(2, &extra_json)?;
        let inline_segments = decode_inline_segments(4, &inline_dir, seg_json.as_deref())?;
        Ok((name, primary, extras, inline_segments))
    })?;
    let mut decls = Vec::new();
    for row in rows {
        let (Some(name), primary, extras, inline_segments) = row? else {
            continue;
        };
        push_rust_mod_decls(
            &mut decls,
            name,
            inline_segments,
            primary.into_iter().chain(extras),
        );
    }
    Ok(decls)
}

/// Pre-mutation `#[path]` invalidation state captured before `apply_deletions`,
/// `copy_staged_files_to_tx`, and `upsert_skipped_files` alter `evidence`.
#[derive(Debug, Default)]
pub(super) struct PriorPathAttrInvalidation {
    pub(super) deleted_or_skipped_had_path_attr: bool,
    pub(super) prior_child_paths: Vec<String>,
}

/// Complete pre-mutation `#[path]` change and invalidation state for one commit
/// transaction.
#[derive(Debug, Default)]
pub(super) struct PriorRustPathState {
    pub(super) invalidation: PriorPathAttrInvalidation,
    pub(super) changed_staged_seqs: HashSet<i64>,
}

/// Lightweight per-file edge metadata captured during Pass 2 staging before
/// dropping the full [`FileRecord`].
#[derive(Debug, Clone)]
pub(super) struct StagedFileEdgeMeta {
    pub(super) seq: i64,
    pub(super) relative_path: String,
    pub(super) language: Option<String>,
    pub(super) import_sources: Vec<ImportSource>,
    pub(super) rust_mod_decls: Vec<RustModDecl>,
    rust_path_attrs: Vec<RustPathAttrTuple>,
}

impl StagedFileEdgeMeta {
    pub(super) fn from_record(seq: i64, file: &FileRecord) -> Self {
        let import_sources = if file.language.is_some() {
            file.evidence
                .iter()
                .filter_map(|item| match &item.payload {
                    EvidencePayload::Import(import) => Some(ImportSource {
                        source: import.source.clone(),
                        inline_segments: import.inline_segments.clone(),
                    }),
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        let (rust_mod_decls, rust_path_attrs) = if file.language.as_deref() == Some("rust") {
            extract_rust_mod_info(&file.evidence)
        } else {
            (Vec::new(), Vec::new())
        };
        Self {
            seq,
            relative_path: file.relative_path.clone(),
            language: file.language.clone(),
            import_sources,
            rust_mod_decls,
            rust_path_attrs,
        }
    }

    pub(super) fn to_edge_input(
        &self,
        file_id: i64,
        rust_path_attr_changed: bool,
    ) -> UpsertedEdgeInput {
        UpsertedEdgeInput {
            file_id,
            relative_path: self.relative_path.clone(),
            language: self.language.clone(),
            import_sources: self.import_sources.clone(),
            rust_mod_decls: self.rust_mod_decls.clone(),
            rust_path_attr_changed,
        }
    }
}

/// Records prior `#[path]` host changes and child paths BEFORE
/// `apply_deletions`, `copy_staged_files_to_tx`, and `upsert_skipped_files`
/// mutate `evidence`.
pub(super) fn collect_prior_rust_path_state<'a>(
    tx: &Transaction<'_>,
    removed_or_skipped_paths: impl IntoIterator<Item = &'a str>,
    staged_metas: &[StagedFileEdgeMeta],
    deadline: Option<&Deadline>,
) -> Result<PriorRustPathState, RevisionError> {
    check_deadline(deadline)?;
    if !any_stored_rust_path_attr_exists(tx)? {
        return Ok(PriorRustPathState {
            invalidation: PriorPathAttrInvalidation::default(),
            changed_staged_seqs: staged_metas
                .iter()
                .filter(|m| m.language.as_deref() == Some("rust") && !m.rust_path_attrs.is_empty())
                .map(|m| m.seq)
                .collect(),
        });
    }

    let all_stored = load_all_stored_rust_path_attrs(tx)?;
    let mut deleted_or_skipped_had_path_attr = false;
    let mut changed_hosts = HashSet::new();
    for path in removed_or_skipped_paths {
        if is_rust_path(path) && all_stored.contains_key(path) {
            deleted_or_skipped_had_path_attr = true;
            changed_hosts.insert(path.to_owned());
        }
    }
    let mut changed_staged_seqs = HashSet::new();
    for meta in staged_metas {
        check_deadline(deadline)?;
        if meta.language.as_deref() != Some("rust") {
            continue;
        }
        let old_tuples = match all_stored.get(&meta.relative_path) {
            Some(tuples) => tuples.as_slice(),
            None => &[],
        };
        if old_tuples != meta.rust_path_attrs.as_slice() {
            changed_staged_seqs.insert(meta.seq);
            if !old_tuples.is_empty() {
                changed_hosts.insert(meta.relative_path.clone());
            }
        }
    }
    let prior_child_paths = if changed_hosts.is_empty() {
        Vec::new()
    } else {
        collect_prior_child_paths_for_hosts(tx, &all_stored, &changed_hosts)?
    };
    Ok(PriorRustPathState {
        invalidation: PriorPathAttrInvalidation {
            deleted_or_skipped_had_path_attr,
            prior_child_paths,
        },
        changed_staged_seqs,
    })
}

fn collect_prior_child_paths_for_hosts(
    tx: &Transaction<'_>,
    all_stored: &HashMap<String, Vec<RustPathAttrTuple>>,
    changed_hosts: &HashSet<String>,
) -> Result<Vec<String>, rusqlite::Error> {
    let pre_path_to_id = load_path_to_id(tx)?;
    let pre_known_paths: HashSet<&str> = pre_path_to_id.keys().map(String::as_str).collect();
    let pre_crates = load_workspace_crates(tx, &pre_path_to_id, &pre_known_paths)?;
    let mut pre_parents = RustModuleParents::new();
    for (declaring_file, tuples) in all_stored {
        for tuple in tuples {
            crate::graph::insert_rust_mod_parent_segments_in_context(
                &mut pre_parents,
                declaring_file,
                &tuple.path_attr,
                tuple.inline_segments.clone(),
                &pre_known_paths,
                &pre_crates,
            );
        }
    }

    let mut children = BTreeSet::new();
    for path in pre_known_paths.iter().copied().filter(|p| is_rust_path(p)) {
        if crate::graph::reaches_declaring_host(
            path,
            &pre_parents,
            &pre_known_paths,
            &pre_crates,
            |host| changed_hosts.contains(host),
        ) {
            children.insert(path.to_owned());
        }
    }
    let mut direct_parents = RustModuleParents::new();
    for host in changed_hosts {
        if let Some(tuples) = all_stored.get(host) {
            for tuple in tuples {
                crate::graph::insert_rust_mod_parent_segments_in_context(
                    &mut direct_parents,
                    host,
                    &tuple.path_attr,
                    tuple.inline_segments.clone(),
                    &pre_known_paths,
                    &pre_crates,
                );
            }
        }
    }
    children.extend(direct_parents.into_keys());
    Ok(children.into_iter().collect())
}
