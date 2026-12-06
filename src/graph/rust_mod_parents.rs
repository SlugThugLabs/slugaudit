// slugaudit-line-exception: approved-by=split-judge; reason=Rust #[path = "..."] module-parent map, inline segment normalization, bounded parent-hop traversal, and out-of-line mod declaration resolution
//! Rust `#[path = "..."]` module-parent map, inline `mod` segment path
//! normalization, bounded parent-hop traversal, and out-of-line `mod <name>;`
//! declaration resolution.

use super::resolver::{self, KnownPaths, normalize_join, parent_dir};
use super::rust_crate_anchor::is_non_stem_crate_root;
#[cfg(test)]
use super::rust_paths::rust_module_dir;
use super::rust_paths::{effective_rust_module_dir, strip_raw_ident};
use super::{ResolvedEdge, WorkspaceCrates};
use std::collections::{BTreeMap, HashSet};
use std::hash::BuildHasher;
use std::path::Path;

/// Maximum `#[path]` parent hops before stopping to guard against cycles.
const MAX_RUST_PARENT_HOPS: usize = 32;

/// Declaring file and inline module nesting for a Rust file included via
/// `#[path = "..."] mod name;`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RustModuleParent {
    /// Project-relative path of the file containing the `#[path]` `mod` item.
    pub(crate) declaring_file: String,
    /// Enclosing inline `mod` names between `declaring_file` and the `#[path]`
    /// `mod` item (`inline_dir` split on `/`).
    pub(crate) inline_ancestors: Vec<String>,
}

/// Map from `#[path]` target file path to its declaring parent module info.
pub(crate) type RustModuleParents = BTreeMap<String, RustModuleParent>;

/// Outcome of walking `#[path]` parent hops for a `super::` chain.
pub(crate) enum SuperParentWalk {
    /// Stopped inside an inline ancestor or directly on `declaring_file`.
    InParent {
        /// Project-relative path of the declaring file.
        declaring_file: String,
        /// Effective module directory where remaining segments resolve.
        base_dir: String,
    },
    /// Exhausted `#[path]` entries (or hit the hop cap) with `supers` hops left.
    Remaining {
        /// File reached after exhausting `#[path]` parent hops.
        file: String,
        /// Number of `super::` hops remaining from `file`.
        supers: usize,
    },
}

enum ParentHop<'a> {
    PathAttr(&'a RustModuleParent),
    Ordinary(String),
}

/// Joins each inline ancestor segment onto `start_dir` via `normalize_join`,
/// rejecting any absolute segment (starting with `/`) or any step that escapes
/// above the project root.
pub(crate) fn join_inline_segments<'a>(
    start_dir: &str,
    inline_segments: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let mut dir = start_dir.to_owned();
    for segment in inline_segments {
        if segment.starts_with('/') {
            return None;
        }
        if !segment.is_empty() {
            dir = normalize_join(&dir, segment)?;
        }
    }
    Some(dir)
}

fn resolve_rust_path_attr_inner(
    declaring_file: &str,
    path_attr: &str,
    inline_segments: &[String],
    mod_dir: impl FnOnce(&str) -> String,
) -> Option<String> {
    if path_attr.is_empty() || path_attr.starts_with('/') {
        return None;
    }
    let declaring_dir = if inline_segments.is_empty() {
        parent_dir(declaring_file)
    } else {
        mod_dir(declaring_file)
    };
    let base_dir =
        join_inline_segments(&declaring_dir, inline_segments.iter().map(String::as_str))?;
    let joined = normalize_join(&base_dir, path_attr)?;
    (!joined.is_empty()).then_some(joined)
}

#[cfg(test)]
#[must_use]
pub(super) fn resolve_rust_path_attr_segments(
    declaring_file: &str,
    path_attr: &str,
    inline_segments: &[String],
) -> Option<String> {
    resolve_rust_path_attr_inner(declaring_file, path_attr, inline_segments, rust_module_dir)
}

fn resolve_rust_path_attr_segments_in_context(
    declaring_file: &str,
    path_attr: &str,
    inline_segments: &[String],
    known_paths: &dyn KnownPaths,
    workspace_crates: &WorkspaceCrates,
) -> Option<String> {
    resolve_rust_path_attr_inner(declaring_file, path_attr, inline_segments, |file| {
        effective_rust_module_dir(file, known_paths, workspace_crates)
    })
}

fn extensionless_path_attr_targets(child_path: &str) -> [String; 2] {
    [format!("{child_path}.rs"), format!("{child_path}/mod.rs")]
}

pub(super) fn insert_rust_mod_parent_resolved(
    parents: &mut RustModuleParents,
    declaring_file: &str,
    path_attr: &str,
    inline_segments: Vec<String>,
    child_path: Option<String>,
) {
    let Some(child_path) = child_path else {
        return;
    };
    let parent = RustModuleParent {
        declaring_file: declaring_file.to_owned(),
        inline_ancestors: inline_segments,
    };
    if Path::new(path_attr).extension().is_some() {
        parents.entry(child_path).or_insert(parent);
    } else {
        let [rs_target, mod_target] = extensionless_path_attr_targets(&child_path);
        parents.entry(rs_target).or_insert_with(|| parent.clone());
        parents.entry(mod_target).or_insert(parent);
    }
}

/// Inserts a `#[path = "..."]` module edge into `parents` using explicit
/// per-module `inline_segments` and context-aware `effective_rust_module_dir`
/// when the target path stays inside the project root.
pub(crate) fn insert_rust_mod_parent_segments_in_context<S: BuildHasher>(
    parents: &mut RustModuleParents,
    declaring_file: &str,
    path_attr: &str,
    inline_segments: Vec<String>,
    known_paths: &HashSet<&str, S>,
    workspace_crates: &WorkspaceCrates,
) {
    let child_path = resolve_rust_path_attr_segments_in_context(
        declaring_file,
        path_attr,
        &inline_segments,
        known_paths,
        workspace_crates,
    );
    insert_rust_mod_parent_resolved(
        parents,
        declaring_file,
        path_attr,
        inline_segments,
        child_path,
    );
}

fn ordinary_parent_module_file(
    file_path: &str,
    known_paths: &dyn KnownPaths,
    workspace_crates: &WorkspaceCrates,
) -> Option<String> {
    if is_non_stem_crate_root(file_path, known_paths, workspace_crates) {
        return None;
    }
    let dir = effective_rust_module_dir(file_path, known_paths, workspace_crates);
    let parent_mod_dir = parent_dir(&dir);
    if dir.is_empty() || parent_mod_dir.is_empty() || parent_mod_dir == dir {
        return None;
    }
    extensionless_path_attr_targets(&parent_mod_dir)
        .into_iter()
        .find(|c| c != file_path && known_paths.contains_path(c))
}

fn next_ordinary_reaches_parent(
    file_path: &str,
    rust_parents: &RustModuleParents,
    known_paths: &dyn KnownPaths,
    workspace_crates: &WorkspaceCrates,
    max_hops: usize,
) -> Option<String> {
    if rust_parents.is_empty() || max_hops == 0 {
        return None;
    }
    let first = ordinary_parent_module_file(file_path, known_paths, workspace_crates)?;
    let mut probe = first.clone();
    for _ in 0..max_hops {
        if rust_parents.contains_key(probe.as_str()) {
            return Some(first);
        }
        probe = ordinary_parent_module_file(&probe, known_paths, workspace_crates)?;
    }
    None
}

fn next_parent_step<'a>(
    current_file: &str,
    hops: &mut usize,
    rust_parents: &'a RustModuleParents,
    known_paths: &dyn KnownPaths,
    workspace_crates: &WorkspaceCrates,
) -> Option<ParentHop<'a>> {
    if rust_parents.is_empty() || *hops >= MAX_RUST_PARENT_HOPS {
        return None;
    }
    let hop = if let Some(parent) = rust_parents.get(current_file) {
        ParentHop::PathAttr(parent)
    } else {
        let remaining_hops = MAX_RUST_PARENT_HOPS.checked_sub(*hops)?;
        let ordinary_parent = next_ordinary_reaches_parent(
            current_file,
            rust_parents,
            known_paths,
            workspace_crates,
            remaining_hops,
        )?;
        ParentHop::Ordinary(ordinary_parent)
    };
    *hops = hops.checked_add(1)?;
    Some(hop)
}

fn walk_parent_hops(
    start_file: &str,
    rust_parents: &RustModuleParents,
    known_paths: &dyn KnownPaths,
    workspace_crates: &WorkspaceCrates,
    mut matches_host: impl FnMut(&str) -> bool,
) -> (String, bool) {
    let mut current = start_file.to_owned();
    let mut hops: usize = 0;
    while let Some(step) = next_parent_step(
        &current,
        &mut hops,
        rust_parents,
        known_paths,
        workspace_crates,
    ) {
        let next = match step {
            ParentHop::PathAttr(parent) => parent.declaring_file.clone(),
            ParentHop::Ordinary(ordinary_parent) => ordinary_parent,
        };
        if matches_host(&next) {
            return (next, true);
        }
        current = next;
    }
    (current, false)
}

/// Walks `rust_parents` (and ordinary submodule ancestors reaching a `#[path]`
/// entry) up to `MAX_RUST_PARENT_HOPS` to find the top-most declaring file
/// owning `start_file`.
#[must_use]
pub(crate) fn root_declaring_file(
    start_file: &str,
    rust_parents: &RustModuleParents,
    known_paths: &dyn KnownPaths,
    workspace_crates: &WorkspaceCrates,
) -> String {
    walk_parent_hops(
        start_file,
        rust_parents,
        known_paths,
        workspace_crates,
        |_| false,
    )
    .0
}

/// Returns `true` when `start_file` reaches a declaring host matching
/// `matches_host` along `rust_parents` and ordinary submodule ancestors.
#[must_use]
pub(crate) fn reaches_declaring_host(
    start_file: &str,
    rust_parents: &RustModuleParents,
    known_paths: &dyn KnownPaths,
    workspace_crates: &WorkspaceCrates,
    matches_host: impl Fn(&str) -> bool,
) -> bool {
    walk_parent_hops(
        start_file,
        rust_parents,
        known_paths,
        workspace_crates,
        matches_host,
    )
    .1
}

/// Walks `#[path]` parent hops (and ordinary submodule ancestors reaching a
/// `#[path]` entry) for `initial_supers` leading `super::` segments.
/// Returns `None` if an inline ancestor path escapes the project root.
#[must_use]
pub(crate) fn walk_super_parents(
    start_file: &str,
    initial_supers: usize,
    rust_parents: &RustModuleParents,
    known_paths: &dyn KnownPaths,
    workspace_crates: &WorkspaceCrates,
) -> Option<SuperParentWalk> {
    let mut current_file = start_file.to_owned();
    let mut remaining_supers = initial_supers;
    let mut hops: usize = 0;

    while remaining_supers > 0 {
        let Some(step) = next_parent_step(
            &current_file,
            &mut hops,
            rust_parents,
            known_paths,
            workspace_crates,
        ) else {
            break;
        };
        let (declaring_file, inline_ancestors): (&str, &[String]) = match &step {
            ParentHop::PathAttr(parent) => (&parent.declaring_file, &parent.inline_ancestors),
            ParentHop::Ordinary(ordinary_parent) => (ordinary_parent.as_str(), &[]),
        };
        let Some(levels) = inline_ancestors.len().checked_add(1) else {
            break;
        };
        if let Some(keep) = levels.checked_sub(remaining_supers) {
            let parent_mod_dir =
                effective_rust_module_dir(declaring_file, known_paths, workspace_crates);
            let base_dir = if keep == 0 {
                parent_mod_dir
            } else {
                let ancestors = inline_ancestors.iter().take(keep).map(String::as_str);
                join_inline_segments(&parent_mod_dir, ancestors)?
            };
            return Some(SuperParentWalk::InParent {
                declaring_file: declaring_file.to_owned(),
                base_dir,
            });
        }
        let Some(after) = remaining_supers.checked_sub(levels) else {
            break;
        };
        remaining_supers = after;
        current_file = declaring_file.to_owned();
    }
    Some(SuperParentWalk::Remaining {
        file: current_file,
        supers: remaining_supers,
    })
}

/// Resolves an out-of-line Rust `mod <name>;` declaration to its target file.
#[must_use]
pub(crate) fn resolve_rust_mod_declaration<S: BuildHasher>(
    declaring_relative_path: &str,
    mod_name: &str,
    path_attr: Option<&str>,
    inline_segments: &[String],
    known_paths: &HashSet<&str, S>,
    workspace_crates: &WorkspaceCrates,
) -> ResolvedEdge {
    let candidates = match path_attr {
        Some(attr) => path_attr_candidates(
            declaring_relative_path,
            attr,
            inline_segments,
            known_paths,
            workspace_crates,
        ),
        None => named_mod_candidates(
            declaring_relative_path,
            mod_name,
            inline_segments,
            known_paths,
            workspace_crates,
        ),
    };
    let resolution = resolver::pick(&candidates, known_paths);
    ResolvedEdge {
        raw_import_text: format!("mod {mod_name};"),
        resolution_kind: resolution.kind.as_sql_text(),
        confidence: resolution.confidence,
        to_relative_path: resolution.to_relative_path,
        syntax_unmodeled: false,
    }
}

fn path_attr_candidates(
    declaring_relative_path: &str,
    attr: &str,
    inline_segments: &[String],
    known_paths: &dyn KnownPaths,
    workspace_crates: &WorkspaceCrates,
) -> Vec<String> {
    let Some(child_path) = resolve_rust_path_attr_segments_in_context(
        declaring_relative_path,
        attr,
        inline_segments,
        known_paths,
        workspace_crates,
    ) else {
        return Vec::new();
    };
    if Path::new(attr).extension().is_some() {
        return vec![child_path];
    }
    let [rs_target, mod_target] = extensionless_path_attr_targets(&child_path);
    vec![rs_target, mod_target, child_path]
}

fn named_mod_candidates(
    declaring_relative_path: &str,
    mod_name: &str,
    inline_segments: &[String],
    known_paths: &dyn KnownPaths,
    workspace_crates: &WorkspaceCrates,
) -> Vec<String> {
    let clean_name = strip_raw_ident(mod_name.trim());
    if clean_name.is_empty() || clean_name == "." || clean_name == ".." || clean_name.contains('/')
    {
        return Vec::new();
    }
    let mod_dir = effective_rust_module_dir(declaring_relative_path, known_paths, workspace_crates);
    let Some(base_dir) = join_inline_segments(&mod_dir, inline_segments.iter().map(String::as_str))
    else {
        return Vec::new();
    };
    let Some(joined) = normalize_join(&base_dir, clean_name) else {
        return Vec::new();
    };
    extensionless_path_attr_targets(&joined).to_vec()
}

#[cfg(test)]
#[path = "rust_path_attr_tests.rs"]
mod path_attr_tests;
