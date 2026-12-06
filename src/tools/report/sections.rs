// slugaudit-line-exception: approved-by=split-judge; reason=Runs the SQLite section queries that populate a report snapshot's scope, completeness, parser failures, and graph totals.
//! The per-section queries that fill a `report` snapshot: scope, parser
//! failures, and dependency-edge totals.

use super::{
    CompletenessCount, CompletenessEnvelope, DependencyEdgeTotals, EvidenceKindCount,
    FileClassCount, FileKindCount, ImportResolutionCount, LanguageCount, ParserFailureFile,
    SkipReasonCount,
};
use crate::tools::{CREDENTIAL_PATH_PREDICATE, PARSER_FAILURE_PREDICATE};
use rusqlite::Transaction;

pub(super) const MAX_PARSER_FAILURE_FILES: usize = 20;

pub(super) struct ScopeSections {
    pub(super) file_count: i64,
    pub(super) completeness: CompletenessEnvelope,
    pub(super) languages: Vec<LanguageCount>,
    pub(super) evidence_counts: Vec<EvidenceKindCount>,
    pub(super) parser_failure_count: i64,
    pub(super) parser_failure_files: Vec<ParserFailureFile>,
}

pub(super) struct GraphSections {
    pub(super) import_resolution: Vec<ImportResolutionCount>,
    pub(super) dependency_edges: DependencyEdgeTotals,
    pub(super) diagnostic_count: i64,
    pub(super) unsupported_language_unresolved_count: i64,
    pub(super) credential_pattern_file_count: i64,
}

pub(super) struct ReportSections {
    pub(super) scope: ScopeSections,
    pub(super) graph: GraphSections,
}

pub(super) fn read_sections(
    connection: &Transaction<'_>,
) -> Result<ReportSections, rusqlite::Error> {
    let scope = read_scope_sections(connection)?;
    let graph = read_graph_sections(connection, &scope.evidence_counts)?;
    Ok(ReportSections { scope, graph })
}

fn read_scope_sections(conn: &Transaction<'_>) -> Result<ScopeSections, rusqlite::Error> {
    let file_count = count_where(conn, "files", None)?;
    let completeness = build_completeness(conn)?;
    let languages = grouped_column_counts(
        conn,
        "files",
        "language",
        Some("language IS NOT NULL"),
        |language, file_count| LanguageCount {
            tested: crate::parse::is_tested_language(&language),
            language,
            file_count,
        },
    )?;
    let evidence_counts = grouped_column_counts(conn, "evidence", "kind", None, |kind, count| {
        EvidenceKindCount { kind, count }
    })?;
    let (parser_failure_count, parser_failure_files) = parser_failures(conn)?;
    Ok(ScopeSections {
        file_count,
        completeness,
        languages,
        evidence_counts,
        parser_failure_count,
        parser_failure_files,
    })
}

fn read_graph_sections(
    conn: &Transaction<'_>,
    evidence_counts: &[EvidenceKindCount],
) -> Result<GraphSections, rusqlite::Error> {
    let import_resolution = grouped_column_counts(
        conn,
        "dependency_edges",
        "resolution_kind",
        None,
        |kind, count| ImportResolutionCount { kind, count },
    )?;
    let dependency_edges = DependencyEdgeTotals {
        outbound_edge_count: count_where(conn, "dependency_edges", None)?,
        inbound_edge_count: count_where(conn, "dependency_edges", Some("to_file_id IS NOT NULL"))?,
        outbound_file_count: scalar_sql(
            conn,
            "SELECT count(DISTINCT from_file_id) FROM dependency_edges",
        )?,
        inbound_file_count: scalar_sql(
            conn,
            "SELECT count(DISTINCT to_file_id) FROM dependency_edges",
        )?,
    };
    let diagnostic_count = evidence_counts
        .iter()
        .find(|entry| entry.kind == "Diagnostic")
        .map_or(0, |entry| entry.count);
    let unsupported_language_unresolved_count = count_where(
        conn,
        "dependency_edges",
        Some("resolution_kind = 'Unresolved' AND syntax_unmodeled = 1"),
    )?;
    let credential_pattern_file_count =
        count_where(conn, "files", Some(CREDENTIAL_PATH_PREDICATE))?;
    Ok(GraphSections {
        import_resolution,
        dependency_edges,
        diagnostic_count,
        unsupported_language_unresolved_count,
        credential_pattern_file_count,
    })
}

fn parser_failures(
    conn: &Transaction<'_>,
) -> Result<(i64, Vec<ParserFailureFile>), rusqlite::Error> {
    let total = count_where(conn, "files", Some(PARSER_FAILURE_PREDICATE))?;
    let mut stmt = conn.prepare(&format!(
        "SELECT path, parse_outcome, parse_error_reason, extraction_completeness, parser_availability \
         FROM files WHERE {PARSER_FAILURE_PREDICATE} ORDER BY path LIMIT ?1"
    ))?;
    let limit = i64::try_from(MAX_PARSER_FAILURE_FILES)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let files = stmt
        .query_map([limit], |row| {
            Ok(ParserFailureFile {
                path: row.get(0)?,
                parse_outcome: row.get(1)?,
                parse_error_reason: row.get(2)?,
                extraction_completeness: row.get(3)?,
                parser_availability: row.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    Ok((total, files))
}

fn build_completeness(conn: &Transaction<'_>) -> Result<CompletenessEnvelope, rusqlite::Error> {
    let unrepresentable_path_count = count_where(conn, "unrepresentable_paths", None)?;
    let file_kind_counts =
        grouped_column_counts(conn, "files", "file_kind", None, |kind, count| {
            FileKindCount { kind, count }
        })?;
    let file_class_counts =
        grouped_column_counts(conn, "files", "file_class", None, |class, count| {
            FileClassCount { class, count }
        })?;
    let skipped_by_reason = grouped_column_counts(
        conn,
        "files",
        "skip_reason",
        Some("file_kind = 'skipped'"),
        |reason, count| SkipReasonCount { reason, count },
    )?;
    let extraction_completeness_counts = grouped_column_counts(
        conn,
        "files",
        "extraction_completeness",
        None,
        |extraction_completeness, count| CompletenessCount {
            extraction_completeness,
            count,
        },
    )?;
    let skipped_file_count = file_kind_counts
        .iter()
        .find(|entry| entry.kind == "skipped")
        .map_or(0, |entry| entry.count);
    let evidence_capped_file_count = count_where(
        conn,
        "evidence",
        Some("kind = 'Diagnostic' AND key = 'evidence:truncated'"),
    )?;
    let indexed_files_without_evidence = count_where(
        conn,
        "files f",
        Some(
            "f.file_kind = 'indexed' AND NOT EXISTS (SELECT 1 FROM evidence e WHERE e.file_id = f.id)",
        ),
    )?;
    let prose_files_not_parsed: i64 = conn.query_row(
        "SELECT count(*) FROM files WHERE file_kind = 'indexed' AND language = ?1",
        [crate::parse::PROSE_LANGUAGE],
        |row| row.get(0),
    )?;
    let (oversize_for_parse_file_count, parse_timeout_file_count) = conn.query_row(
        "SELECT count(*) FILTER (WHERE parse_error_reason = ?1), \
                count(*) FILTER (WHERE parse_error_reason = ?2) \
         FROM files WHERE file_kind = 'indexed'",
        [
            crate::model::ParseOutcome::OVERSIZE_FOR_PARSE,
            crate::model::ParseOutcome::PARSE_TIMEOUT,
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(CompletenessEnvelope {
        file_kind_counts,
        file_class_counts,
        skipped_file_count,
        skipped_by_reason,
        extraction_completeness_counts,
        index_partial: skipped_file_count > 0 || unrepresentable_path_count > 0,
        unrepresentable_path_count,
        evidence_capped_file_count,
        indexed_files_without_evidence,
        prose_files_not_parsed,
        oversize_for_parse_file_count,
        parse_timeout_file_count,
    })
}

fn scalar_sql(conn: &Transaction<'_>, sql: &str) -> Result<i64, rusqlite::Error> {
    conn.query_row(sql, [], |row| row.get(0))
}

fn count_where(
    conn: &Transaction<'_>,
    table: &str,
    filter: Option<&str>,
) -> Result<i64, rusqlite::Error> {
    match filter {
        Some(pred) => scalar_sql(conn, &format!("SELECT count(*) FROM {table} WHERE {pred}")),
        None => scalar_sql(conn, &format!("SELECT count(*) FROM {table}")),
    }
}

fn grouped_column_counts<T>(
    conn: &Transaction<'_>,
    table: &str,
    col: &str,
    filter: Option<&str>,
    make: impl Fn(String, i64) -> T,
) -> Result<Vec<T>, rusqlite::Error> {
    let where_clause = match filter {
        Some(pred) => format!(" WHERE {pred}"),
        None => String::new(),
    };
    let sql =
        format!("SELECT {col}, count(*) FROM {table}{where_clause} GROUP BY {col} ORDER BY {col}");
    let mut stmt = conn.prepare(&sql)?;
    stmt.query_map([], |row| Ok(make(row.get(0)?, row.get(1)?)))?
        .collect()
}
