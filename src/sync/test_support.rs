//! Shared fixture helpers for `sync` tests, so a change to how fixture files
//! are written or queried lives in exactly one place.
use super::FileRecord;
use super::revision::{RevisionInputs, SkippedRecord, publish_revision};
use super::revision_edge_invalidation::{EdgeChangeScope, is_cargo_toml_path};
use crate::model::{
    EvidenceItem, EvidenceKind, EvidenceOrigin, EvidencePayload, ExtractionCompleteness,
    ImportPayload, ParseOutcome, ParserAvailability, ParserRun, RustModPathPayload, SourceIdentity,
    SpanAvailability, StructurePayload,
};
use crate::progress::NoopProgressSink;
use crate::store::open_read_write;
use crate::sync::publish::publish;
use crate::sync::{SourceSyncManager, SyncedProject};
use slugaudit_test_check::{Check, TestResult, ensure_eq};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

use rusqlite::{Connection, Transaction, params};
use tempfile::TempDir;

/// Writes `relative` under `root`, creating parent directories on demand.
pub(crate) fn write(root: &Path, relative: &str, content: &[u8]) -> TestResult {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).check("create parent dirs")?;
    }
    fs::write(path, content).check("write fixture file")?;
    Ok(())
}

/// TempDir-flavored [`write`] for tests that hold a `TempDir` project.
pub(crate) fn write_file(project: &TempDir, relative: &str, content: &[u8]) -> TestResult {
    write(project.path(), relative, content)?;
    Ok(())
}

/// Creates a tempdir with a `.planning/slugaudit` activation directory — the
/// minimum shape of an enabled project.
pub(crate) fn create_project() -> TestResult<TempDir> {
    let dir = tempfile::tempdir().check("create temp dir")?;
    fs::create_dir_all(dir.path().join(".planning").join("slugaudit"))
        .check("create activation dir")?;
    crate::project::write_database_marker(&dir.path().join(".planning").join("slugaudit"))?;
    Ok(dir)
}

/// A tempdir project, a tempdir db, and a connection carrying an initial
/// publish of `a.rs`/`b.rs`. Returns the baseline revision id so the
/// publish suites can assert against it.
pub(crate) fn setup_project() -> TestResult<(TempDir, TempDir, Connection, String)> {
    let project = tempfile::tempdir().check("project dir")?;
    let db_dir = tempfile::tempdir().check("db dir")?;
    let mut connection = open_read_write(&db_dir.path().join("project.db")).check("open db")?;

    // Initial publish to establish a baseline revision.
    write(project.path(), "a.rs", b"fn a() {}")?;
    write(project.path(), "b.rs", b"fn b() {}")?;
    let report = publish(&mut connection, project.path(), "1.0", &NoopProgressSink)
        .check("initial publish")?;
    Ok((project, db_dir, connection, report.revision_id))
}

/// Runs a full `ensure_current` for `project` on `manager`.
pub(crate) fn sync_project(
    manager: &SourceSyncManager,
    project: &TempDir,
) -> TestResult<SyncedProject> {
    manager
        .ensure_current(&project.path().to_string_lossy(), &NoopProgressSink)
        .check("sync succeeds")
}

/// Returns a generous sync/parse deadline for non-timeout tests.
pub(crate) fn generous_deadline() -> crate::util::Deadline {
    crate::util::Deadline::after(std::time::Duration::from_mins(10))
}

/// Reads every stored path in the `files` table, sorted.
pub(crate) fn stored_paths(connection: &Connection) -> TestResult<Vec<String>> {
    let mut statement = connection
        .prepare("SELECT path FROM files ORDER BY path")
        .check("prepare")?;
    statement
        .query_map([], |row| row.get(0))
        .check("query")?
        .collect::<Result<_, _>>()
        .check("collect")
}

/// Derives [`EdgeChangeScope`] for `publish_revision` test inputs by checking
/// which `upserts` are newly added vs already stored in `files`.
pub(super) fn scope_for_test_inputs(
    tx: &Transaction<'_>,
    upserts: &[FileRecord],
    deletions: &[String],
    re_resolve_unresolved: bool,
) -> Result<EdgeChangeScope, rusqlite::Error> {
    let mut scope = EdgeChangeScope {
        cargo_toml_touched: upserts.iter().any(|f| is_cargo_toml_path(&f.relative_path))
            || deletions.iter().any(|p| is_cargo_toml_path(p)),
        ..EdgeChangeScope::default()
    };
    if !re_resolve_unresolved {
        return Ok(scope);
    }
    let mut exists_stmt =
        tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM files WHERE path = ?1)")?;
    for file in upserts {
        let already_exists: bool =
            exists_stmt.query_row(params![file.relative_path], |row| row.get(0))?;
        if !already_exists {
            scope.record_path(&file.relative_path, true);
        }
    }
    for path in deletions {
        scope.record_path(path, false);
    }
    Ok(scope)
}

pub(super) fn rust_run() -> ParserRun {
    ParserRun {
        availability: ParserAvailability::Available,
        outcome: ParseOutcome::Succeeded,
        completeness: ExtractionCompleteness::Full,
    }
}

pub(super) fn file_record(
    path: &str,
    hash: &str,
    content: &str,
    language: Option<&str>,
    run: ParserRun,
    evidence: Vec<EvidenceItem>,
) -> FileRecord {
    FileRecord {
        relative_path: path.to_owned(),
        is_binary: false,
        content: Some(content.to_owned()),
        identity: SourceIdentity {
            relative_path: path.to_owned(),
            content_hash: hash.to_owned(),
            hash_algorithm: "blake3".to_owned(),
        },
        byte_len: content.len() as u64,
        modified_unix_seconds: None,
        language: language.map(str::to_owned),
        language_detected: language.is_some(),
        run,
        evidence,
    }
}

pub(super) fn unparsed_record(
    path: &str,
    hash: &str,
    content: &str,
    lang: Option<&str>,
) -> FileRecord {
    let completeness = if lang.is_some() {
        ExtractionCompleteness::ContentOnly
    } else {
        ExtractionCompleteness::Unavailable
    };
    file_record(
        path,
        hash,
        content,
        lang,
        ParserRun {
            availability: ParserAvailability::Unavailable,
            outcome: ParseOutcome::NotAttempted,
            completeness,
        },
        Vec::new(),
    )
}

pub(super) fn rust_record(path: &str, hash: &str, evidence: Vec<EvidenceItem>) -> FileRecord {
    file_record(path, hash, "", Some("rust"), rust_run(), evidence)
}

pub(super) fn lib_record() -> FileRecord {
    rust_record("src/lib.rs", "hl1", vec![])
}

pub(super) fn import_evidence(index: usize, source: &str) -> EvidenceItem {
    import_evidence_in_inline_mod(&format!("import:{index}"), source, &[])
}

pub(super) fn import_evidence_in_inline_mod(
    key: &str,
    source: &str,
    inline_segments: &[&str],
) -> EvidenceItem {
    EvidenceItem {
        key: key.to_owned(),
        kind: EvidenceKind::Import,
        origin: EvidenceOrigin::PackStructure,
        span: SpanAvailability::PackOmitted,
        payload: EvidencePayload::Import(ImportPayload {
            source: source.to_owned(),
            items: Vec::new(),
            alias: None,
            is_wildcard: source.contains('*'),
            inline_segments: inline_segments.iter().map(|s| (*s).to_owned()).collect(),
        }),
    }
}

pub(super) fn mod_evidence(index: usize, name: &str, path_attr: Option<&str>) -> EvidenceItem {
    EvidenceItem {
        key: format!("structure:{index}"),
        kind: EvidenceKind::Structure,
        origin: EvidenceOrigin::PackStructure,
        span: SpanAvailability::PackOmitted,
        payload: EvidencePayload::Structure(StructurePayload {
            kind: "Module".to_owned(),
            name: Some(name.to_owned()),
            visibility: None,
            decorators: Vec::new(),
            signature: None,
            doc_comment: None,
            rust_mod_path: Some(RustModPathPayload {
                path_attr: path_attr.map(str::to_owned),
                extra_path_attrs: Vec::new(),
                inline_dir: String::new(),
                inline_depth: 0,
                inline_segments: Vec::new(),
            }),
        }),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct StoredEdge {
    from: String,
    to: Option<String>,
    kind: String,
    syntax_unmodeled: bool,
}

impl StoredEdge {
    fn new(from: &str, to: Option<&str>, kind: &str, syntax_unmodeled: bool) -> Self {
        Self {
            from: from.to_owned(),
            to: to.map(str::to_owned),
            kind: kind.to_owned(),
            syntax_unmodeled,
        }
    }

    pub(super) fn resolved(from: &str, to: &str) -> Self {
        Self::new(from, Some(to), "Resolved", false)
    }

    pub(super) fn unresolved(from: &str) -> Self {
        Self::new(from, None, "Unresolved", false)
    }

    pub(super) fn external(from: &str) -> Self {
        Self::new(from, None, "External", false)
    }

    pub(super) fn unmodeled(from: &str) -> Self {
        Self::new(from, None, "Unresolved", true)
    }
}

pub(super) struct EdgeTestHarness {
    _db_dir: tempfile::TempDir,
    conn: Connection,
    rev: Option<String>,
    live_paths: HashSet<String>,
}

impl EdgeTestHarness {
    pub(super) fn new() -> TestResult<Self> {
        let db_dir = tempfile::tempdir().check("create temporary db directory")?;
        let conn = open_read_write(&db_dir.path().join("project.db")).check("open database")?;
        Ok(Self {
            _db_dir: db_dir,
            conn,
            rev: None,
            live_paths: HashSet::new(),
        })
    }

    pub(super) fn connection(&self) -> &Connection {
        &self.conn
    }

    pub(super) fn publish(&mut self, upserts: &[FileRecord], re_resolve: bool) -> TestResult {
        self.publish_with_deletions(upserts, &[], re_resolve)
    }

    pub(super) fn publish_with_deletions(
        &mut self,
        upserts: &[FileRecord],
        deletions: &[String],
        re_resolve: bool,
    ) -> TestResult {
        self.publish_with_skipped(upserts, deletions, &[], re_resolve)
    }

    pub(super) fn publish_with_skipped(
        &mut self,
        upserts: &[FileRecord],
        deletions: &[String],
        skipped: &[SkippedRecord],
        re_resolve: bool,
    ) -> TestResult {
        for path in deletions {
            self.live_paths.remove(path);
        }
        for file in upserts {
            self.live_paths.insert(file.relative_path.clone());
        }
        for skip in skipped {
            self.live_paths.insert(skip.relative_path.clone());
        }
        let unrepresentable = HashSet::new();
        let next = publish_revision(
            &mut self.conn,
            &RevisionInputs {
                expected_current: self.rev.as_deref(),
                parser_pack_version: "1.0.0",
                upserts,
                deletions,
                skipped,
                discovered_paths: &self.live_paths,
                re_resolve_unresolved: re_resolve,
                unrepresentable_paths: &unrepresentable,
                deadline: None,
            },
        )
        .check("publish revision")?;
        self.rev = Some(next);
        Ok(())
    }

    pub(super) fn edge_row_ids_for(&self, from_path: &str) -> TestResult<Vec<i64>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT e.id FROM dependency_edges e \
                 JOIN files f ON f.id = e.from_file_id \
                 WHERE f.path = ?1 ORDER BY e.id",
            )
            .check("prepare edge row id query")?;
        stmt.query_map([from_path], |row| row.get(0))
            .check("query edge row ids")?
            .collect::<Result<_, _>>()
            .check("collect edge row ids")
    }

    #[track_caller]
    pub(super) fn assert_edge_row_ids_unchanged(
        &self,
        path: &str,
        before: &[i64],
        msg: &str,
    ) -> TestResult {
        ensure_eq(&self.edge_row_ids_for(path)?.as_slice(), &before, msg)
    }

    pub(super) fn assert_edges(&self, expected: &[StoredEdge], context: &str) -> TestResult {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT f.path, t.path, e.resolution_kind, e.syntax_unmodeled \
                 FROM dependency_edges e \
                 JOIN files f ON f.id = e.from_file_id \
                 LEFT JOIN files t ON t.id = e.to_file_id \
                 ORDER BY f.path, COALESCE(t.path, ''), e.resolution_kind",
            )
            .check("prepare edge query")?;
        let actual: Vec<StoredEdge> = stmt
            .query_map([], |row| {
                Ok(StoredEdge {
                    from: row.get(0)?,
                    to: row.get(1)?,
                    kind: row.get(2)?,
                    syntax_unmodeled: row.get(3)?,
                })
            })
            .check("run edge query")?
            .collect::<Result<_, _>>()
            .check("collect stored edges")?;
        ensure_eq(&actual.as_slice(), &expected, context)
    }
}
