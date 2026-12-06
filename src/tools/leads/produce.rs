//! Read-transaction producer for a fresh `leads` call: runs session-mechanic
//! scans, weighted hotspot ranking, untested-language notices, and row streaming.

use super::coverage::{files_not_parsed, languages_read};
use super::custom::{self as leads_custom, index_out_of_range};
use super::stored::{Extras, Feed, to_i64};
use super::{LeadMode, LeadSort, MechanicCount};
use crate::tools::mechanic::catalog::Catalog;
use crate::tools::paginate::{Produced, RowSink};
use crate::tools::untested_language_notices;
use rmcp::ErrorData;
use rusqlite::Transaction;
use std::collections::BTreeSet;
use std::time::Instant;

/// Everything a fresh `leads` request asks of the read-transaction producer.
pub(in crate::tools) struct Scope<'a> {
    pub(in crate::tools) catalog: &'a Catalog,
    pub(in crate::tools) selected: Option<usize>,
    pub(in crate::tools) mode: LeadMode,
    pub(in crate::tools) sort: LeadSort,
    pub(in crate::tools) pattern: Option<&'a str>,
    pub(in crate::tools) deadline: Option<Instant>,
    pub(in crate::tools) counts_only: bool,
}

pub(super) fn produce(
    tx: &Transaction<'_>,
    sink: &mut RowSink<'_, '_>,
    scope: &Scope<'_>,
    limit: Option<usize>,
) -> Result<Produced<Extras>, ErrorData> {
    let glob_ref = scope.pattern;
    let read = languages_read(tx, glob_ref)?;
    let scanned = scanned_entries(scope);
    let retain_rows =
        !scope.counts_only && (scope.selected.is_some() || scope.mode == LeadMode::Compact);
    let found = leads_custom::scan_entries(
        tx,
        scope.catalog,
        &scanned,
        retain_rows,
        glob_ref,
        scope.deadline,
        &read,
    )?;
    let counts = found.counts.clone();
    let ranked_files = found.ranked_files.clone();
    let completeness = found.completeness.clone();
    let notices = notices_for(scope, &counts)?;
    let files_not_parsed = files_not_parsed(tx, glob_ref)?;
    let mut feed = Feed::new(sink);
    if retain_rows {
        found.feed_rows(scope.catalog, scope.mode, scope.sort, &mut feed)?;
    }
    Ok(Produced {
        completeness,
        extra: Extras {
            counts,
            ranked_files,
            notices,
            files_not_parsed,
            files_total: to_i64(feed.files())?,
            compact: scope.mode == LeadMode::Compact,
            limit,
        },
    })
}

fn notices_for(scope: &Scope<'_>, counts: &[MechanicCount]) -> Result<Vec<String>, ErrorData> {
    let selected_id = match scope.selected {
        None => None,
        Some(index) => {
            let registered =
                scope.catalog.custom.get(index).ok_or_else(|| {
                    index_out_of_range("custom", index, scope.catalog.custom.len())
                })?;
            Some(registered.entry.id.as_str())
        }
    };
    let languages: BTreeSet<&str> = counts
        .iter()
        .filter(|count| selected_id.is_none_or(|id| count.mechanic == id))
        .flat_map(|count| count.covers.iter().map(String::as_str))
        .collect();
    Ok(untested_language_notices(
        languages.into_iter().map(|language| (language, None)),
    ))
}

fn scanned_entries(scope: &Scope<'_>) -> Vec<usize> {
    match scope.selected {
        None => (0..scope.catalog.custom.len()).collect(),
        Some(index) => vec![index],
    }
}
