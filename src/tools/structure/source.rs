// slugaudit-line-exception: approved-by=split-judge; reason=Handles single-file source loading, indexed-language validation, and memory-bounded multi-file source windowing for structure.
//! Single-file source loading, target selection, and indexed-language checks
//! for `structure`.

use super::StructureRequest;
use crate::error_codes::{ErrorCode, invalid_params_with_code};
use crate::parse::PROSE_LANGUAGE;
use crate::tools::context::internal_error;
use crate::tools::grammar::prose_refusal_reason;
use rmcp::ErrorData;
use rusqlite::OptionalExtension;

pub(super) const INDEXED_WITH_CONTENT: &str = "file_kind = 'indexed' AND content IS NOT NULL";
pub(super) const SELECT_CONTENT_SQL: &str = "SELECT content FROM files WHERE path = ?1";

pub(super) fn prose_not_parsed_error(language: &str) -> ErrorData {
    invalid_params_with_code(prose_refusal_reason(language), ErrorCode::InvalidInput)
}

/// Loads `(content, language)` for a single named `file`.
pub(super) fn fetch_source(
    connection: &rusqlite::Connection,
    file: &str,
    explicit_language: Option<&str>,
    max_parse_bytes: u64,
) -> Result<(String, String), ErrorData> {
    let row: Option<(Option<i64>, Option<String>)> = connection
        .query_row(
            "SELECT octet_length(content), language FROM files WHERE path = ?1",
            [file],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|error| internal_error("reading the indexed file row", error))?;
    let Some((content_bytes, detected_language)) = row else {
        return Err(invalid_params_with_code(
            format!("{file} is not indexed in the current revision"),
            ErrorCode::FileNotIndexed,
        ));
    };
    if detected_language.as_deref() == Some(PROSE_LANGUAGE) {
        return Err(prose_not_parsed_error(PROSE_LANGUAGE));
    }
    let effective_language = explicit_language.or(detected_language.as_deref());
    if effective_language == Some(PROSE_LANGUAGE) {
        return Err(prose_not_parsed_error(PROSE_LANGUAGE));
    }
    let content_bytes = content_bytes
        .ok_or_else(|| {
            invalid_params_with_code(
                format!("{file} has no indexed source content"),
                ErrorCode::FileNotIndexed,
            )
        })
        .and_then(|bytes| {
            u64::try_from(bytes)
                .map_err(|error| internal_error("reading the indexed file size", error))
        })?;
    let language = effective_language.map(str::to_owned).ok_or_else(|| {
        invalid_params_with_code(
            format!("{file} has no detected language"),
            ErrorCode::InvalidInput,
        )
    })?;
    if content_bytes > max_parse_bytes {
        return Err(invalid_params_with_code(
            format!(
                "{file} is {content_bytes} bytes, over max_parse_bytes ({max_parse_bytes}): it is \
                 stored and searchable via `query` but not parsed, so `structure` cannot run on it"
            ),
            ErrorCode::InvalidInput,
        ));
    }
    let content: String = connection
        .query_row(SELECT_CONTENT_SQL, [file], |row| row.get(0))
        .map_err(|error| internal_error("reading the indexed file content", error))?;
    Ok((content, language))
}

pub(super) fn load_targets(
    connection: &rusqlite::Connection,
    request: &StructureRequest,
    bounds: WindowBounds,
) -> Result<(String, SourceWindow), ErrorData> {
    if let Some(file) = &request.file {
        let (content, detected) = fetch_source(
            connection,
            file,
            request.language.as_deref(),
            bounds.max_parse_bytes,
        )?;
        return Ok((
            detected,
            SourceWindow::complete(vec![(file.clone(), content)]),
        ));
    }
    let language = request.language.as_deref().ok_or_else(|| {
        invalid_params_with_code(
            "structure request without 'file' must specify 'language'",
            ErrorCode::InvalidInput,
        )
    })?;
    ensure_indexed_language(connection, language)?;
    let window = fetch_sources_for_language(
        connection,
        language,
        request.pattern.as_deref(),
        request.start_after_file.as_deref(),
        bounds,
    )?;
    Ok((language.to_owned(), window))
}

fn ensure_indexed_language(
    connection: &rusqlite::Connection,
    language: &str,
) -> Result<(), ErrorData> {
    let scannable = format!("{INDEXED_WITH_CONTENT} AND language IS NOT NULL AND language <> ?1");
    let present: bool = connection
        .query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM files WHERE language = ?2 AND {scannable})"),
            [PROSE_LANGUAGE, language],
            |row| row.get(0),
        )
        .map_err(|error| internal_error("checking the requested language is indexed", error))?;
    if present {
        return Ok(());
    }
    let listed = list_indexed_languages(connection, &scannable)?;
    Err(invalid_params_with_code(
        format!(
            "unknown language: no indexed file in this project has the requested language; \
             languages indexed here: {listed}"
        ),
        ErrorCode::UnknownLanguage,
    ))
}

fn list_indexed_languages(
    connection: &rusqlite::Connection,
    scannable: &str,
) -> Result<String, ErrorData> {
    let mut statement = connection
        .prepare(&format!(
            "SELECT DISTINCT language FROM files WHERE {scannable} ORDER BY language"
        ))
        .map_err(|error| internal_error("preparing the indexed-language list", error))?;
    let indexed = statement
        .query_map([PROSE_LANGUAGE], |row| row.get::<_, String>(0))
        .and_then(Iterator::collect::<rusqlite::Result<Vec<String>>>)
        .map_err(|error| internal_error("listing the indexed languages", error))?;
    Ok(if indexed.is_empty() {
        "none (no parsed source files are indexed)".to_owned()
    } else {
        indexed.join(", ")
    })
}

pub(super) const MAX_MULTI_FILE_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// One memory-bounded window of a multi-file scan.
#[derive(Debug)]
pub(super) struct SourceWindow {
    pub(super) files: Vec<(String, String)>,
    pub(super) files_not_scanned: usize,
    pub(super) bytes_not_scanned: u64,
    pub(super) files_over_parse_limit: usize,
    pub(super) next_start_after_file: Option<String>,
}

impl SourceWindow {
    pub(super) fn complete(files: Vec<(String, String)>) -> Self {
        Self {
            files,
            files_not_scanned: 0,
            bytes_not_scanned: 0,
            files_over_parse_limit: 0,
            next_start_after_file: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct WindowBounds {
    pub(super) window_bytes: usize,
    pub(super) max_parse_bytes: u64,
}

fn file_filter(
    language: &str,
    pattern: Option<&str>,
    after: Option<&str>,
) -> (String, Vec<String>) {
    let mut sql = format!("language = ?1 AND {INDEXED_WITH_CONTENT}");
    let mut params = vec![language.to_owned()];
    if let Some(pattern) = pattern {
        params.push(pattern.to_owned());
        sql.push_str(" AND slugaudit_path_match(path, ?");
        sql.push_str(&params.len().to_string());
        sql.push(')');
    }
    if let Some(after) = after {
        params.push(after.to_owned());
        sql.push_str(" AND path > ?");
        sql.push_str(&params.len().to_string());
    }
    (sql, params)
}

/// Loads matching files in path order strictly after `start_after` while their
/// content fits `bounds.window_bytes`.
pub(super) fn fetch_sources_for_language(
    connection: &rusqlite::Connection,
    language: &str,
    pattern: Option<&str>,
    start_after: Option<&str>,
    bounds: WindowBounds,
) -> Result<SourceWindow, ErrorData> {
    let per_file_limit = bounds.max_parse_bytes.min(bounds.window_bytes as u64);
    let (filter, params) = file_filter(language, pattern, start_after);
    let mut stmt = connection
        .prepare(&format!(
            "SELECT path, octet_length(content) FROM files WHERE {filter} ORDER BY path ASC"
        ))
        .map_err(|error| internal_error("preparing the indexed-file scan", error))?;
    let mut content_stmt = connection
        .prepare(SELECT_CONTENT_SQL)
        .map_err(|error| internal_error("preparing the indexed-file read", error))?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(params.iter()))
        .map_err(|error| internal_error("starting the indexed-file scan", error))?;
    let mut files = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut files_over_parse_limit = 0usize;
    let mut last_examined: Option<String> = None;
    let mut window_full = false;
    while let Some(row) = rows
        .next()
        .map_err(|error| internal_error("reading indexed files", error))?
    {
        let path: String = row
            .get(0)
            .map_err(|error| internal_error("reading an indexed file path", error))?;
        let size_raw: i64 = row
            .get(1)
            .map_err(|error| internal_error("reading an indexed file's size", error))?;
        let size = u64::try_from(size_raw)
            .map_err(|error| internal_error("reading an indexed file's size", error))?;
        if size > per_file_limit {
            files_over_parse_limit = files_over_parse_limit.checked_add(1).ok_or_else(|| {
                internal_error("counting oversized indexed files", "the count overflowed")
            })?;
            last_examined = Some(path);
            continue;
        }
        if total_bytes
            .checked_add(size)
            .is_none_or(|total| total > bounds.window_bytes as u64)
        {
            window_full = true;
            break;
        }
        let content: String = content_stmt
            .query_row([&path], |row| row.get(0))
            .map_err(|error| internal_error("reading an indexed file's content", error))?;
        total_bytes = total_bytes
            .checked_add(content.len() as u64)
            .ok_or_else(|| {
                internal_error("counting the structure window", "the byte count overflowed")
            })?;
        last_examined = Some(path.clone());
        files.push((path, content));
    }
    let (files_not_scanned, bytes_not_scanned) = if window_full {
        count_unscanned(connection, language, pattern, last_examined.as_deref())?
    } else {
        (0, 0)
    };
    Ok(SourceWindow {
        next_start_after_file: if files_not_scanned > 0 {
            last_examined
        } else {
            None
        },
        files,
        files_not_scanned,
        bytes_not_scanned,
        files_over_parse_limit,
    })
}

fn count_unscanned(
    connection: &rusqlite::Connection,
    language: &str,
    pattern: Option<&str>,
    after: Option<&str>,
) -> Result<(usize, u64), ErrorData> {
    let (rest, rest_params) = file_filter(language, pattern, after);
    let (count_raw, bytes_raw) = connection
        .query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM(octet_length(content)), 0) FROM files WHERE {rest}"
            ),
            rusqlite::params_from_iter(rest_params.iter()),
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .map_err(|error| internal_error("counting files past the scan window", error))?;
    let count = usize::try_from(count_raw)
        .map_err(|error| internal_error("counting files past the scan window", error))?;
    let bytes = u64::try_from(bytes_raw)
        .map_err(|error| internal_error("counting bytes past the scan window", error))?;
    Ok((count, bytes))
}
