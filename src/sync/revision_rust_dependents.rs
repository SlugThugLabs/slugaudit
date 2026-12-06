// slugaudit-line-exception: approved-by=split-judge; reason=Collects Rust External root-ident and shadowed workspace-crate dependent file IDs when new .rs files or crate roots are added.
//! Rust 2018-edition `External` root-ident matching and workspace-crate
//! shadowing invalidation when new `.rs` files or crate roots are added.

use crate::graph::resolver::{normalize_join, parent_dir};
use crate::graph::{WorkspaceCrates, file_stem, join_dir_file, strip_raw_ident};
use rusqlite::{OptionalExtension, Transaction, params};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

pub(super) fn collect_external_rust_dependents(
    tx: &Transaction<'_>,
    path_to_id: &HashMap<String, i64>,
    added_rust_paths: &[String],
    out: &mut BTreeSet<i64>,
) -> Result<(), rusqlite::Error> {
    let added_stems = collect_added_rust_stems(tx, path_to_id, added_rust_paths)?;
    if added_stems.is_empty() {
        return Ok(());
    }
    collect_dependents_matching_root_ident(tx, "External", &added_stems, true, out)
}

/// Collects `from_file_id` values of Rust files holding `Resolved` dependency
/// edges whose unqualified root identifier matches a workspace crate or Cargo
/// dependency alias shadowed by `added_rust_paths`.
pub(super) fn collect_shadowed_workspace_dependents(
    tx: &Transaction<'_>,
    workspace_crates: &WorkspaceCrates,
    added_rust_paths: &[String],
    out: &mut BTreeSet<i64>,
) -> Result<(), rusqlite::Error> {
    if added_rust_paths.is_empty() || workspace_crates.is_empty() {
        return Ok(());
    }
    let mut added_stems = HashSet::new();
    for path in added_rust_paths {
        add_path_module_stems(path, &mut added_stems);
    }
    let shadowed_stems: HashSet<String> = added_stems
        .into_iter()
        .filter(|stem| workspace_crates.has_crate_or_alias_ident(stem))
        .collect();
    if shadowed_stems.is_empty() {
        return Ok(());
    }
    collect_dependents_matching_root_ident(tx, "Resolved", &shadowed_stems, false, out)
}

fn collect_dependents_matching_root_ident(
    tx: &Transaction<'_>,
    resolution_kind: &str,
    stems: &HashSet<String>,
    allow_leading_colons: bool,
    out: &mut BTreeSet<i64>,
) -> Result<(), rusqlite::Error> {
    let mut stmt = tx.prepare_cached(
        "SELECT de.from_file_id, de.raw_import_text \
         FROM dependency_edges de \
         JOIN files f ON f.id = de.from_file_id \
         WHERE f.language = 'rust' AND de.resolution_kind = ?1",
    )?;
    let mut rows = stmt.query(params![resolution_kind])?;
    while let Some(row) = rows.next()? {
        let from_file_id: i64 = row.get(0)?;
        if out.contains(&from_file_id) {
            continue;
        }
        let raw_import: String = row.get(1)?;
        if stems.iter().any(|stem| raw_import.contains(stem.as_str()))
            && import_has_root_ident(&raw_import, stems, allow_leading_colons)
        {
            out.insert(from_file_id);
        }
    }
    Ok(())
}

fn import_has_root_ident(
    raw_import: &str,
    stems: &HashSet<String>,
    allow_leading_colons: bool,
) -> bool {
    let Some(specs) = crate::graph::rust_use_tree::parse_rust_import(raw_import) else {
        return false;
    };
    for spec in specs {
        let trimmed = spec.trim();
        let root_spec = match trimmed.strip_prefix("::") {
            Some(rest) if allow_leading_colons => rest,
            Some(_) => continue,
            None => trimmed,
        };
        let Some(seg) = root_spec.split("::").next() else {
            continue;
        };
        if stems.contains(strip_raw_ident(seg.trim())) {
            return true;
        }
    }
    false
}

fn collect_added_rust_stems(
    tx: &Transaction<'_>,
    path_to_id: &HashMap<String, i64>,
    added_rust_paths: &[String],
) -> Result<HashSet<String>, rusqlite::Error> {
    let mut stems = HashSet::new();
    for path in added_rust_paths {
        add_path_module_stems_with_boundary(
            path,
            |dir| path_to_id.contains_key(&join_dir_file(dir, "Cargo.toml")),
            &mut stems,
        );
    }
    add_cargo_lib_stems(tx, path_to_id, added_rust_paths, &mut stems)?;
    Ok(stems)
}

fn add_path_module_stems(path: &str, stems: &mut HashSet<String>) {
    add_path_module_stems_with_boundary(path, |_| false, stems);
}

fn add_path_module_stems_with_boundary(
    path: &str,
    is_pkg_boundary: impl Fn(&str) -> bool,
    stems: &mut HashSet<String>,
) {
    add_leaf_module_stem(path, stems);
    add_ancestor_module_stems(path, is_pkg_boundary, stems);
}

fn parent_dir_name(path: &Path) -> Option<&str> {
    path.parent()
        .and_then(|dir| dir.file_name())
        .and_then(|name| name.to_str())
}

fn insert_normalized_ident(raw: &str, stems: &mut HashSet<String>) {
    let normalized = strip_raw_ident(raw).replace('-', "_");
    if !normalized.is_empty() {
        stems.insert(normalized);
    }
}

fn add_leaf_module_stem(path: &str, stems: &mut HashSet<String>) {
    let stem = file_stem(path);
    let clean_stem = strip_raw_ident(&stem);
    if clean_stem.is_empty() {
        return;
    }
    let path_ref = Path::new(path);
    if clean_stem == "mod" {
        if let Some(dir_name) = parent_dir_name(path_ref) {
            let clean_dir = strip_raw_ident(dir_name);
            if !clean_dir.is_empty() {
                stems.insert(clean_dir.to_owned());
            }
        }
    } else if clean_stem == "lib" || clean_stem == "main" {
        if let Some(src_dir) = path_ref.parent()
            && src_dir.file_name().and_then(|name| name.to_str()) == Some("src")
            && let Some(crate_dir) = parent_dir_name(src_dir)
        {
            insert_normalized_ident(crate_dir, stems);
        }
    } else {
        stems.insert(clean_stem.to_owned());
    }
}

fn add_ancestor_module_stems(
    path: &str,
    is_pkg_boundary: impl Fn(&str) -> bool,
    stems: &mut HashSet<String>,
) {
    let mut ancestor = Path::new(path).parent();
    while let Some(dir) = ancestor {
        let Some(name) = dir.file_name().and_then(|part| part.to_str()) else {
            break;
        };
        if name == "src" || dir.to_str().is_none_or(&is_pkg_boundary) {
            break;
        }
        insert_normalized_ident(name, stems);
        ancestor = dir.parent();
    }
}

#[derive(Default)]
struct ParsedCargoLib {
    crate_ident: Option<String>,
    lib_path: Option<String>,
}

static EMPTY_CARGO_LIB: ParsedCargoLib = ParsedCargoLib {
    crate_ident: None,
    lib_path: None,
};

fn add_cargo_lib_stems(
    tx: &Transaction<'_>,
    path_to_id: &HashMap<String, i64>,
    paths: &[String],
    stems: &mut HashSet<String>,
) -> Result<(), rusqlite::Error> {
    let mut toml_cache: HashMap<String, ParsedCargoLib> = HashMap::new();
    let mut read_content = tx.prepare_cached("SELECT content FROM files WHERE id = ?1")?;
    for path in paths {
        add_enclosing_cargo_lib_stems(path, path_to_id, &mut toml_cache, &mut read_content, stems)?;
    }
    Ok(())
}

fn load_cached_cargo_lib<'a>(
    dir: &str,
    toml_path: &str,
    toml_id: i64,
    toml_cache: &'a mut HashMap<String, ParsedCargoLib>,
    read_content: &mut rusqlite::Statement<'_>,
) -> Result<&'a ParsedCargoLib, rusqlite::Error> {
    if !toml_cache.contains_key(toml_path) {
        let parsed = match read_content
            .query_row(params![toml_id], |row| row.get::<_, Option<String>>(0))
            .optional()?
            .flatten()
        {
            Some(content) => parse_cargo_lib_for_dir(dir, &content),
            None => ParsedCargoLib::default(),
        };
        toml_cache.insert(toml_path.to_owned(), parsed);
    }
    Ok(toml_cache
        .get(toml_path)
        .map_or(&EMPTY_CARGO_LIB, |parsed| parsed))
}

fn add_enclosing_cargo_lib_stems(
    path: &str,
    path_to_id: &HashMap<String, i64>,
    toml_cache: &mut HashMap<String, ParsedCargoLib>,
    read_content: &mut rusqlite::Statement<'_>,
    stems: &mut HashSet<String>,
) -> Result<(), rusqlite::Error> {
    let mut dir = parent_dir(path);
    loop {
        let toml_path = join_dir_file(&dir, "Cargo.toml");
        if let Some(&toml_id) = path_to_id.get(&toml_path) {
            let parsed =
                load_cached_cargo_lib(&dir, &toml_path, toml_id, toml_cache, read_content)?;
            if parsed.lib_path.as_deref() == Some(path)
                && let Some(ident) = parsed.crate_ident.as_deref()
            {
                stems.insert(ident.to_owned());
            }
        }
        if dir.is_empty() {
            break;
        }
        dir = parent_dir(&dir);
    }
    Ok(())
}

fn toml_non_empty_str<'a>(table: Option<&'a toml::Table>, key: &str) -> Option<&'a str> {
    table?
        .get(key)
        .and_then(toml::Value::as_str)
        .filter(|s| !s.is_empty())
}

fn parse_cargo_lib_for_dir(pkg_dir: &str, content: &str) -> ParsedCargoLib {
    let Ok(table) = toml::from_str::<toml::Table>(content) else {
        return ParsedCargoLib::default();
    };
    let pkg_table = table.get("package").and_then(toml::Value::as_table);
    let lib_table = table.get("lib").and_then(toml::Value::as_table);
    let crate_ident = toml_non_empty_str(lib_table, "name")
        .or_else(|| toml_non_empty_str(pkg_table, "name"))
        .map(|s| s.replace('-', "_"));
    let rel_lib = toml_non_empty_str(lib_table, "path").map_or("src/lib.rs", |custom| custom);
    let lib_path = if rel_lib.starts_with('/') {
        None
    } else {
        normalize_join(pkg_dir, rel_lib).filter(|joined| !joined.is_empty())
    };
    ParsedCargoLib {
        crate_ident,
        lib_path,
    }
}
