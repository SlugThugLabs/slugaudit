// slugaudit-line-exception: approved-by=split-judge; reason=Collects scoped Rust super:: and Low-confidence dependent file IDs for incremental edge invalidation.
//! Scoped Rust `super::` and `Low`-confidence dependent collection for
//! incremental edge invalidation.

use super::revision_edge_invalidation::{EdgeChangeScope, RUST_ROOT_FILES, collect_ids_query};
use crate::graph::resolver::{KnownPaths, normalize_join, parent_dir};
use crate::graph::{
    NAMED_TARGET_DIRS, RustModuleParents, SuperParentWalk, WorkspaceCrates,
    effective_rust_module_dir, join_inline_segments, rust_module_dir, split_leading_supers,
    strip_raw_ident, strip_trailing_glob, walk_super_parents,
};
use rusqlite::Transaction;
use std::collections::{BTreeSet, HashSet};
use std::path::Path;

const PRIOR_REVISION_FILTER: &str = " AND f.last_revision_id < (SELECT max(id) FROM revisions)";
const LOW_CONF_RUST_FROM: &str = "FROM dependency_edges de JOIN files f ON de.from_file_id = f.id";
const LOW_CONF_RUST_WHERE: &str = "WHERE f.language = 'rust' AND de.confidence = 'Low'";
const SUPER_IMPORT_FROM_WHERE: &str = "FROM files f JOIN evidence e ON e.file_id = f.id \
     WHERE f.language = 'rust' AND e.kind = 'Import' AND e.payload LIKE '%super%'";

fn prior_revision_suffix(only_prior_revisions: bool) -> &'static str {
    if only_prior_revisions {
        PRIOR_REVISION_FILTER
    } else {
        ""
    }
}

pub(super) fn collect_rust_dependents(
    tx: &Transaction<'_>,
    only_prior_revisions: bool,
    any_rust_path_attr_changed: bool,
    scope: &EdgeChangeScope,
    view: &RustScopeView<'_>,
    upserted_ids: &HashSet<i64>,
    out: &mut BTreeSet<i64>,
) -> Result<(), rusqlite::Error> {
    let suffix = prior_revision_suffix(only_prior_revisions);
    if scope.cargo_toml_touched || any_rust_path_attr_changed {
        let low_conf_sql = format!(
            "SELECT DISTINCT de.from_file_id {LOW_CONF_RUST_FROM} {LOW_CONF_RUST_WHERE}{suffix}"
        );
        let super_sql = format!("SELECT DISTINCT f.id {SUPER_IMPORT_FROM_WHERE}{suffix}");
        collect_ids_query(tx, &low_conf_sql, out)?;
        return collect_ids_query(tx, &super_sql, out);
    }
    if scope.added_rust_paths.is_empty() && scope.deleted_rust_paths.is_empty() {
        return Ok(());
    }

    let changed = ChangedRustPaths::new(&scope.added_rust_paths, &scope.deleted_rust_paths);
    collect_scoped_low_conf_dependents(tx, suffix, &changed, view, upserted_ids, out)?;
    collect_scoped_super_dependents(tx, suffix, &changed, view, upserted_ids, out)
}

fn collect_matching_file_ids(
    tx: &Transaction<'_>,
    sql: &str,
    upserted_ids: &HashSet<i64>,
    out: &mut BTreeSet<i64>,
    mut should_include: impl FnMut(&rusqlite::Row<'_>) -> Result<bool, rusqlite::Error>,
) -> Result<(), rusqlite::Error> {
    let mut stmt = tx.prepare_cached(sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let file_id: i64 = row.get(0)?;
        if upserted_ids.contains(&file_id) || out.contains(&file_id) {
            continue;
        }
        if should_include(row)? {
            out.insert(file_id);
        }
    }
    Ok(())
}

fn collect_scoped_low_conf_dependents(
    tx: &Transaction<'_>,
    suffix: &str,
    changed: &ChangedRustPaths<'_>,
    view: &RustScopeView<'_>,
    upserted_ids: &HashSet<i64>,
    out: &mut BTreeSet<i64>,
) -> Result<(), rusqlite::Error> {
    let sql = format!(
        "SELECT de.from_file_id, f.path, t.path, de.raw_import_text \
         {LOW_CONF_RUST_FROM} LEFT JOIN files t ON de.to_file_id = t.id \
         {LOW_CONF_RUST_WHERE}{suffix}"
    );
    collect_matching_file_ids(tx, &sql, upserted_ids, out, |row| {
        let file_path: String = row.get(1)?;
        let target_path: Option<String> = row.get(2)?;
        let raw_import: String = row.get(3)?;
        Ok(low_conf_edge_affected(
            &file_path,
            target_path.as_deref(),
            &raw_import,
            changed,
            view,
        ))
    })
}

fn collect_scoped_super_dependents(
    tx: &Transaction<'_>,
    suffix: &str,
    changed: &ChangedRustPaths<'_>,
    view: &RustScopeView<'_>,
    upserted_ids: &HashSet<i64>,
    out: &mut BTreeSet<i64>,
) -> Result<(), rusqlite::Error> {
    let sql = format!(
        "SELECT f.id, f.path, json_extract(e.payload, '$.source'), \
                json_extract(e.payload, '$.inline_segments') \
         {SUPER_IMPORT_FROM_WHERE}{suffix}"
    );
    collect_matching_file_ids(tx, &sql, upserted_ids, out, |row| {
        let file_path: String = row.get(1)?;
        let Some(source) = row.get::<_, Option<String>>(2)? else {
            return Ok(false);
        };
        let seg_json: Option<String> = row.get(3)?;
        let inline_segments =
            super::revision_edges::decode_import_inline_segments(3, seg_json.as_deref())?;
        Ok(super_import_targets_any_changed_path(
            &file_path,
            &source,
            &inline_segments,
            changed,
            view,
        ))
    })
}

/// Graph scope context needed to trace Rust `super::` hops and crate roots
/// during incremental edge invalidation.
pub(super) struct RustScopeView<'a> {
    pub(super) known_paths: &'a dyn KnownPaths,
    pub(super) rust_parents: &'a RustModuleParents,
    pub(super) workspace_crates: &'a WorkspaceCrates,
}

/// Pre-indexed added and deleted Rust paths for constant-time directory and
/// `super::` lookups.
pub(super) struct ChangedRustPaths<'a> {
    pub(super) exact_paths: HashSet<&'a str>,
    pub(super) ancestor_dirs: HashSet<String>,
}

impl<'a> ChangedRustPaths<'a> {
    pub(super) fn new(added: &'a [String], deleted: &'a [String]) -> Self {
        // KEEP saturating: allocation capacity hint only
        let mut exact_paths = HashSet::with_capacity(added.len().saturating_add(deleted.len()));
        let mut ancestor_dirs = HashSet::new();
        for path in added.iter().chain(deleted.iter()) {
            if path.is_empty() {
                continue;
            }
            exact_paths.insert(path.as_str());
            let mut dir = parent_dir(path);
            loop {
                if dir.is_empty() {
                    ancestor_dirs.insert(dir);
                    break;
                }
                let next = parent_dir(&dir);
                if !ancestor_dirs.insert(dir) {
                    break;
                }
                dir = next;
            }
        }
        Self {
            exact_paths,
            ancestor_dirs,
        }
    }
}

fn parse_super_aware_import(raw: &str) -> Option<Vec<String>> {
    if raw.trim() == "use super::*;" {
        Some(vec!["super::*".to_owned()])
    } else {
        crate::graph::rust_use_tree::parse_rust_import(raw)
    }
}

fn is_super_spec(spec: &str) -> bool {
    spec == "super" || spec.starts_with("super::")
}

fn target_dir_affected(
    target_path: Option<&str>,
    changed: &ChangedRustPaths<'_>,
    default_if_none: bool,
) -> bool {
    match target_path {
        Some(target) => {
            let dir = parent_dir(target);
            any_changed_in_dir(&dir, changed)
        }
        None => default_if_none,
    }
}

pub(super) fn low_conf_edge_affected(
    file_path: &str,
    target_path: Option<&str>,
    raw_import: &str,
    changed: &ChangedRustPaths<'_>,
    view: &RustScopeView<'_>,
) -> bool {
    let Some(specs) = parse_super_aware_import(raw_import) else {
        return target_dir_affected(target_path, changed, false);
    };

    let mut has_non_super = false;
    let mut has_segmented_super = false;
    for spec in &specs {
        let trimmed = spec.trim();
        if is_super_spec(trimmed) {
            if super_spec_targets_any_changed_path(file_path, trimmed, &[], changed, view) {
                return true;
            }
            has_segmented_super |= split_leading_supers(trimmed)
                .is_some_and(|(_, rest)| !strip_trailing_glob(rest).is_empty());
        } else {
            has_non_super = true;
        }
    }
    if has_non_super {
        return target_dir_affected(target_path, changed, true);
    }
    if has_segmented_super {
        return target_path
            .is_some_and(|target| any_changed_in_dir(&rust_module_dir(target), changed));
    }
    // Bare `use super::*;` checks exact roots above; skip `parent_dir(crate_root_fallback)`.
    false
}

fn any_changed_in_dir(dir: &str, changed: &ChangedRustPaths<'_>) -> bool {
    if dir.is_empty() {
        !changed.exact_paths.is_empty()
    } else {
        changed.exact_paths.contains(dir) || changed.ancestor_dirs.contains(dir)
    }
}

fn super_import_targets_any_changed_path(
    file_path: &str,
    source: &str,
    inline_segments: &[String],
    changed: &ChangedRustPaths<'_>,
    view: &RustScopeView<'_>,
) -> bool {
    let Some(specs) = parse_super_aware_import(source) else {
        return false;
    };
    specs.into_iter().any(|spec| {
        let trimmed = spec.trim();
        is_super_spec(trimmed)
            && super_spec_targets_any_changed_path(
                file_path,
                trimmed,
                inline_segments,
                changed,
                view,
            )
    })
}

fn super_spec_targets_any_changed_path(
    file_path: &str,
    spec: &str,
    inline_segments: &[String],
    changed: &ChangedRustPaths<'_>,
    view: &RustScopeView<'_>,
) -> bool {
    if changed.exact_paths.is_empty() {
        return false;
    }
    let Some((supers, rest)) = split_leading_supers(spec) else {
        return false;
    };
    let first_part = strip_trailing_glob(rest)
        .split("::")
        .filter(|part| !part.is_empty())
        .map(strip_raw_ident)
        .next();
    let bases = if supers <= inline_segments.len() {
        let Some(keep) = inline_segments.len().checked_sub(supers) else {
            return false;
        };
        inline_segments
            .get(..keep)
            .and_then(|slice| {
                let start =
                    effective_rust_module_dir(file_path, view.known_paths, view.workspace_crates);
                join_inline_segments(&start, slice.iter().map(String::as_str))
            })
            .into_iter()
            .collect()
    } else {
        let Some(remaining) = supers.checked_sub(inline_segments.len()) else {
            return false;
        };
        super_candidate_bases(file_path, remaining, view)
    };
    super_bases_can_match_path(&bases, first_part, changed, view.workspace_crates)
}

fn super_candidate_bases(file_path: &str, supers: usize, view: &RustScopeView<'_>) -> Vec<String> {
    if view.rust_parents.is_empty() {
        return module_tree_super_bases(file_path, supers, view);
    }
    match walk_super_parents(
        file_path,
        supers,
        view.rust_parents,
        view.known_paths,
        view.workspace_crates,
    ) {
        None => Vec::new(),
        Some(SuperParentWalk::InParent { base_dir, .. }) => vec![base_dir],
        Some(SuperParentWalk::Remaining { file, supers: rem }) => {
            module_tree_super_bases(&file, rem, view)
        }
    }
}

fn module_tree_super_bases(
    file_path: &str,
    supers: usize,
    view: &RustScopeView<'_>,
) -> Vec<String> {
    let mut strict = effective_rust_module_dir(file_path, view.known_paths, view.workspace_crates);
    let mut legacy = parent_dir(file_path);
    for _ in 0..supers {
        strict = parent_dir(&strict);
        legacy = parent_dir(&legacy);
    }
    let keep_legacy =
        !legacy.is_empty() && legacy != strict && !is_multi_target_boundary(&strict, &legacy);
    let mut bases = vec![strict];
    if keep_legacy {
        bases.push(legacy);
    }
    bases
}

fn super_bases_can_match_path(
    bases: &[String],
    first_part: Option<&str>,
    changed: &ChangedRustPaths<'_>,
    workspace_crates: &WorkspaceCrates,
) -> bool {
    for base in bases {
        if (!base.is_empty()
            && (changed.exact_paths.contains(format!("{base}.rs").as_str())
                || RUST_ROOT_FILES.iter().any(|root| {
                    changed
                        .exact_paths
                        .contains(format!("{base}/{root}").as_str())
                })))
            || workspace_crates
                .crate_roots_in_dir(base)
                .iter()
                .any(|root| changed.exact_paths.contains(*root))
        {
            return true;
        }
        if let Some(first) = first_part
            && let Some(p0) = normalize_join(base, first)
            && !p0.is_empty()
            && (changed.exact_paths.contains(format!("{p0}.rs").as_str())
                || changed.ancestor_dirs.contains(p0.as_str()))
        {
            return true;
        }
    }
    false
}

fn is_multi_target_boundary(strict: &str, legacy: &str) -> bool {
    if Path::new(strict).ends_with("src") {
        return true;
    }
    let legacy_path = Path::new(legacy);
    NAMED_TARGET_DIRS
        .iter()
        .any(|dir| legacy_path.ends_with(dir))
}
