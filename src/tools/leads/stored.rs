// slugaudit-line-exception: approved-by=split-judge; reason=Defines StoredLead materialization, response byte sizing, row Feed, page cutting, and LeadsResponse assembly for leads.
//! Stored row layout, response byte sizing, result extras, row [`Feed`],
//! page cutting, and [`LeadsResponse`] assembly for `leads` pagination.

use super::produce::{Scope, produce};
use super::{FileCount, LeadRows, LeadsResponse};
use crate::error_codes::store_error;
use crate::store::{Cell, Materialize, ResultStoreError, StoredRow};
use crate::sync::SourceSyncManager;
use crate::tools::context::internal_error;
use crate::tools::leads::{CompactLeadRow, LeadRow, MechanicCount, RankedFile};
use crate::tools::page::{PageLimit, PageSize};
use crate::tools::paginate::{
    CutStep, PageRequest, PageSpec, RowSink, ServedRows, byte_cut_step, paginate_rows,
};
use crate::util::serialized_len;
use rmcp::ErrorData;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// One stored row of either mode: the response row's fields (`detail` and
/// `detail_clipped` stay empty in compact mode; the extras say which mode the
/// result is) plus what a page needs without reading earlier rows.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct StoredLead {
    pub(super) mechanic: String,
    pub(super) file: String,
    pub(super) line: i64,
    pub(super) detail: String,
    pub(super) detail_clipped: bool,
    /// Distinct files in this row and every row before it.
    pub(super) files_seen: i64,
}

impl StoredLead {
    /// Whether this is a compact row: a compact row names its mechanic, a
    /// full row (the mechanic is selected by the request) leaves it empty.
    pub(super) fn is_compact(&self) -> bool {
        !self.mechanic.is_empty()
    }

    /// The response's compact form of this row.
    pub(super) fn into_compact(self) -> CompactLeadRow {
        CompactLeadRow {
            mechanic: self.mechanic,
            file: self.file,
            line: self.line,
        }
    }

    /// The response's full form of this row.
    pub(super) fn into_full(self) -> LeadRow {
        LeadRow {
            file: self.file,
            line: self.line,
            detail: self.detail,
            detail_clipped: self.detail_clipped,
        }
    }

    /// Serialized JSON bytes of this row as the response carries it, measured
    /// on a borrowed view with the same fields as [`CompactLeadRow`] or
    /// [`LeadRow`], without copying the row.
    pub(in crate::tools) fn response_bytes(&self) -> Result<usize, ErrorData> {
        #[derive(Serialize)]
        struct CompactView<'a> {
            mechanic: &'a str,
            file: &'a str,
            line: i64,
        }
        #[derive(Serialize)]
        struct FullView<'a> {
            file: &'a str,
            line: i64,
            detail: &'a str,
            detail_clipped: bool,
        }
        if self.is_compact() {
            serialized_len(&CompactView {
                mechanic: &self.mechanic,
                file: &self.file,
                line: self.line,
            })
        } else {
            serialized_len(&FullView {
                file: &self.file,
                line: self.line,
                detail: &self.detail,
                detail_clipped: self.detail_clipped,
            })
        }
        .map_err(|error| internal_error("measuring a leads row", error))
    }
}

const COLUMNS: &[&str] = &[
    "mechanic",
    "file",
    "line",
    "detail",
    "detail_clipped",
    "files_seen",
];

impl Materialize for StoredLead {
    fn columns() -> &'static [&'static str] {
        COLUMNS
    }

    fn to_values(&self) -> Vec<Cell> {
        vec![
            Cell::Text(self.mechanic.clone()),
            Cell::Text(self.file.clone()),
            Cell::Int(self.line),
            Cell::Text(self.detail.clone()),
            Cell::Int(i64::from(self.detail_clipped)),
            Cell::Int(self.files_seen),
        ]
    }

    fn from_values(values: &[Cell]) -> Result<Self, ResultStoreError> {
        match values {
            [
                Cell::Text(mechanic),
                Cell::Text(file),
                Cell::Int(line),
                Cell::Text(detail),
                Cell::Int(clipped),
                Cell::Int(files_seen),
            ] => Ok(Self {
                mechanic: mechanic.clone(),
                file: file.clone(),
                line: *line,
                detail: detail.clone(),
                detail_clipped: *clipped != 0,
                files_seen: *files_seen,
            }),
            _ => Err(ResultStoreError::Invalid {
                reason: "leads row layout",
            }),
        }
    }
}

/// What is stored with the result and returned unchanged on every page.
#[derive(Serialize, Deserialize)]
pub(super) struct Extras {
    pub(super) counts: Vec<MechanicCount>,
    pub(super) ranked_files: Vec<RankedFile>,
    pub(super) notices: Vec<String>,
    pub(super) files_not_parsed: i64,
    /// Distinct files across every stored row; `0` for a counts-only call.
    pub(super) files_total: i64,
    /// Whether the rows are compact triples.
    pub(super) compact: bool,
    /// The row `limit` page one was asked for; a continuation without a
    /// `limit` of its own keeps it.
    pub(super) limit: Option<usize>,
}

/// Stores rows, tracking the distinct files.
pub(in crate::tools) struct Feed<'a, 'w, 's> {
    sink: &'a mut RowSink<'w, 's>,
    seen: HashSet<String>,
}

impl<'a, 'w, 's> Feed<'a, 'w, 's> {
    pub(super) fn new(sink: &'a mut RowSink<'w, 's>) -> Self {
        Self {
            sink,
            seen: HashSet::new(),
        }
    }

    /// Distinct files across the rows stored so far.
    pub(super) fn files(&self) -> usize {
        self.seen.len()
    }

    /// Stores one full-mode row.
    pub(in crate::tools) fn full(&mut self, row: LeadRow) -> Result<(), ErrorData> {
        self.store(StoredLead {
            mechanic: String::new(),
            file: row.file,
            line: row.line,
            detail: row.detail,
            detail_clipped: row.detail_clipped,
            files_seen: 0,
        })
    }

    /// Stores one compact row.
    pub(in crate::tools) fn compact(&mut self, row: CompactLeadRow) -> Result<(), ErrorData> {
        self.store(StoredLead {
            mechanic: row.mechanic,
            file: row.file,
            line: row.line,
            detail: String::new(),
            detail_clipped: false,
            files_seen: 0,
        })
    }

    fn store(&mut self, mut row: StoredLead) -> Result<(), ErrorData> {
        self.seen.insert(row.file.clone());
        row.files_seen = to_i64(self.seen.len())?;
        self.sink.push(&row)
    }
}

pub(super) fn to_i64(value: usize) -> Result<i64, ErrorData> {
    i64::try_from(value).map_err(|error| internal_error("counting leads rows", error))
}

#[derive(Clone, Copy)]
pub(super) struct Cut {
    pub(super) limit: Option<usize>,
    pub(super) size: PageSize,
    pub(super) requested_bytes: Option<usize>,
    pub(super) ceiling: usize,
    pub(super) store_limits: Option<crate::store::ResultStoreLimits>,
    pub(super) discard_on_partial: bool,
}

pub(super) fn page(
    manager: &SourceSyncManager,
    request: PageRequest<'_>,
    cut: Cut,
    scope: Option<&Scope<'_>>,
) -> Result<LeadsResponse, ErrorData> {
    let mut spec = PageSpec::typed::<StoredLead>("leads", cut.size.bytes);
    spec.requested_page_bytes = cut.requested_bytes;
    spec.ceiling = cut.ceiling;
    spec.store_limits = cut.store_limits;
    spec.discard_on_partial = cut.discard_on_partial;
    let served = paginate_rows::<Extras, StoredLead, _, _>(
        manager,
        &spec,
        request,
        |tx, sink| match scope {
            Some(scope) => produce(tx, sink, scope, cut.limit),
            None => Err(internal_error(
                "serving a leads continuation",
                "a continuation produces no rows",
            )),
        },
        |ctx| {
            let limit = cut.limit.or(ctx.extra.limit);
            let budget = ctx.page_bytes;
            Ok(move |row: &StoredRow, taken: usize, bytes_so_far: usize| {
                cut_lead_row(row, taken, bytes_so_far, limit, budget)
            })
        },
    )?;
    respond(served)
}

fn respond(served: ServedRows<StoredLead, Extras>) -> Result<LeadsResponse, ErrorData> {
    let rows = served.rows;
    let extras = served.meta;
    let page = served.page;
    let oversized_row = page.bytes_used > page.page_bytes;
    let files_covered = if page.complete {
        extras.files_total
    } else {
        match rows.last() {
            Some(row) => row.files_seen,
            None => 0,
        }
    };
    let page_file_counts: Vec<FileCount> = page_file_counts(rows.iter().map(|r| r.file.as_str()))?;
    let rows = if extras.compact {
        LeadRows::Compact(rows.into_iter().map(StoredLead::into_compact).collect())
    } else {
        LeadRows::Full(rows.into_iter().map(StoredLead::into_full).collect())
    };
    Ok(LeadsResponse {
        oversized_row,
        page,
        overview: None,
        mechanic_counts: extras.counts,
        ranked_files: extras.ranked_files,
        notices: extras.notices,
        files_not_parsed: extras.files_not_parsed,
        rows,
        files_total: extras.files_total,
        files_covered,
        page_file_counts,
    })
}

fn cut_lead_row(
    row: &StoredRow,
    taken: usize,
    bytes_so_far: usize,
    limit: Option<usize>,
    budget: usize,
) -> Result<CutStep<StoredLead>, ErrorData> {
    if taken > 0 && limit.is_some_and(|max_rows| taken >= max_rows) {
        return Ok(CutStep::Stop {
            limit: Some(PageLimit::Limit),
        });
    }
    let stored = StoredLead::from_values(&row.cells).map_err(|error| store_error(&error))?;
    let size = stored.response_bytes()?;
    Ok(byte_cut_step(stored, size, taken, bytes_so_far, budget))
}

pub(super) fn page_file_counts<'a>(
    files: impl Iterator<Item = &'a str>,
) -> Result<Vec<FileCount>, ErrorData> {
    let mut counts: Vec<FileCount> = Vec::new();
    let mut index_by_file: HashMap<&'a str, usize> = HashMap::new();
    for file in files {
        if let Some(&index) = index_by_file.get(file)
            && let Some(entry) = counts.get_mut(index)
        {
            entry.count = entry.count.checked_add(1).ok_or_else(|| {
                ErrorData::internal_error("a page's per-file row count overflowed", None)
            })?;
        } else {
            index_by_file.insert(file, counts.len());
            counts.push(FileCount {
                file: file.to_owned(),
                count: 1,
            });
        }
    }
    Ok(counts)
}
