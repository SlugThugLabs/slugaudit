// slugaudit-line-exception: approved-by=split-judge; reason=Provides RowSink and StoreSession to buffer page-one rows in memory and spill to ResultStore when needed.
//! Producer row sink and lazy [`ResultStore`] session for [`super`]:
//! buffers page-one rows in memory first and spills to `ResultStore` only when
//! a result crosses the in-memory cap or spans multiple pages.

use crate::error_codes::store_error;
use crate::store::{
    Cell, Materialize, ResultHandle, ResultSpec, ResultStore, ResultStoreError, ResultStoreLimits,
    ResultWriter,
};
use crate::sync::SourceSyncManager;
use crate::tools::context::internal_error;
use rmcp::ErrorData;
use std::path::Path;
use std::sync::{Arc, OnceLock};

const MAX_RESULT_COLUMNS: usize = 1_000;
const MIN_BUFFER_BYTES: usize = 4 * 1024;
const MAX_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const MAX_BUFFER_ROWS: usize = 65_536;
const MIN_ROW_OVERHEAD_BYTES: usize = 8;

pub(super) fn map_store<T>(result: Result<T, ResultStoreError>) -> Result<T, ErrorData> {
    result.map_err(|error| store_error(&error))
}

/// Lazy [`ResultStore`] handle and metadata for one fresh `paginate_rows` call.
pub(super) struct StoreSession<'s> {
    manager: &'s SourceSyncManager,
    runtime_dir: &'s Path,
    store_limits: ResultStoreLimits,
    opened_store: &'s OnceLock<Arc<ResultStore>>,
    tool: &'static str,
    project: String,
    revision_id: String,
}

impl<'s> StoreSession<'s> {
    pub(super) fn new(
        manager: &'s SourceSyncManager,
        runtime_dir: &'s Path,
        store_limits: ResultStoreLimits,
        opened_store: &'s OnceLock<Arc<ResultStore>>,
        tool: &'static str,
        project: String,
        revision_id: String,
    ) -> Self {
        Self {
            manager,
            runtime_dir,
            store_limits,
            opened_store,
            tool,
            project,
            revision_id,
        }
    }

    fn open_store(&self) -> Result<&'s ResultStore, ErrorData> {
        if let Some(store) = self.opened_store.get() {
            return Ok(store.as_ref());
        }
        let opened = map_store(
            self.manager
                .result_stores()
                .for_dir_with_limits(self.runtime_dir, self.store_limits),
        )?;
        Ok(self.opened_store.get_or_init(|| opened).as_ref())
    }

    pub(super) fn begin_and_drain(
        &self,
        columns: &[String],
        buffered_rows: &[Vec<Cell>],
    ) -> Result<(&'s ResultStore, ResultWriter<'s>), ErrorData> {
        let store = self.open_store()?;
        let mut writer = map_store(store.begin(ResultSpec {
            tool: self.tool.to_owned(),
            project: self.project.clone(),
            revision_id: self.revision_id.clone(),
            columns: columns.to_vec(),
        }))?;
        for row in buffered_rows {
            map_store(writer.push(row))?;
        }
        Ok((store, writer))
    }

    pub(super) fn materialize_buffered(
        &self,
        columns: &[String],
        rows: &[Vec<Cell>],
        completeness: &serde_json::Value,
    ) -> Result<(&'s ResultStore, ResultHandle), ErrorData> {
        let (store, writer) = self.begin_and_drain(columns, rows)?;
        let handle = map_store(writer.finish(completeness))?;
        Ok((store, handle))
    }
}

#[derive(Debug, thiserror::Error)]
enum SinkError {
    #[error("the result columns were already declared")]
    ColumnsAlreadyDeclared,
    #[error("a row was pushed before the result columns were declared")]
    ColumnsNotDeclared,
}

pub(super) enum SinkMode<'s> {
    Buffered {
        rows: Vec<Vec<Cell>>,
        est_bytes: usize,
    },
    Spilled(Box<ResultWriter<'s>>),
}

pub(super) struct SinkTarget<'s> {
    store: &'s StoreSession<'s>,
    columns: Option<Vec<String>>,
    buffer_byte_cap: usize,
    mode: SinkMode<'s>,
}

pub(super) struct FinishedSink<'s> {
    pub(super) columns: Vec<String>,
    pub(super) mode: SinkMode<'s>,
}

impl<'s> SinkTarget<'s> {
    pub(super) fn new(
        store: &'s StoreSession<'s>,
        spec_columns: &[String],
        page_bytes: usize,
    ) -> Result<Self, ErrorData> {
        let columns = if spec_columns.is_empty() {
            None
        } else {
            validate_columns(spec_columns)?;
            Some(spec_columns.to_vec())
        };
        Ok(Self {
            store,
            columns,
            buffer_byte_cap: page_bytes.clamp(MIN_BUFFER_BYTES, MAX_BUFFER_BYTES),
            mode: SinkMode::Buffered {
                rows: Vec::new(),
                est_bytes: 0,
            },
        })
    }

    pub(super) fn finish(self) -> Result<FinishedSink<'s>, ErrorData> {
        let Some(columns) = self.columns else {
            return Err(internal_error(
                "storing the result",
                SinkError::ColumnsNotDeclared,
            ));
        };
        Ok(FinishedSink {
            columns,
            mode: self.mode,
        })
    }
}

fn validate_columns(columns: &[String]) -> Result<(), ErrorData> {
    if columns.is_empty() || columns.len() > MAX_RESULT_COLUMNS {
        return Err(store_error(&ResultStoreError::Invalid {
            reason: "a result needs between 1 and 1000 columns",
        }));
    }
    Ok(())
}

fn checked_row_bytes(cells: &[Cell]) -> Result<usize, ErrorData> {
    cells
        .iter()
        .try_fold(MIN_ROW_OVERHEAD_BYTES, |acc, cell| {
            acc.checked_add(cell.payload_len())
        })
        .ok_or_else(|| {
            store_error(&ResultStoreError::Invalid {
                reason: "a row is too large to measure",
            })
        })
}

/// The producer's handle for streaming rows into the page buffer or result store.
pub struct RowSink<'w, 's> {
    pub(super) target: &'w mut SinkTarget<'s>,
}

impl RowSink<'_, '_> {
    /// Declares the result's columns once, before the first push.
    ///
    /// # Errors
    ///
    /// An internal error when columns were already declared, or a mapped store error.
    pub fn set_columns(&mut self, columns: Vec<String>) -> Result<(), ErrorData> {
        if self.target.columns.is_some() {
            return Err(internal_error(
                "declaring the result columns",
                SinkError::ColumnsAlreadyDeclared,
            ));
        }
        validate_columns(&columns)?;
        self.target.columns = Some(columns);
        Ok(())
    }

    /// Stores one typed row.
    ///
    /// # Errors
    ///
    /// A store failure mapped to its wire code.
    pub fn push<R: Materialize>(&mut self, row: &R) -> Result<(), ErrorData> {
        self.push_cells(&row.to_values())
    }

    /// Stores one raw row (`query`).
    ///
    /// # Errors
    ///
    /// A store failure mapped to its wire code.
    pub fn push_cells(&mut self, cells: &[Cell]) -> Result<(), ErrorData> {
        let Some(columns) = self.target.columns.as_deref() else {
            return Err(internal_error(
                "storing a result row",
                SinkError::ColumnsNotDeclared,
            ));
        };
        if cells.len() != columns.len() {
            return Err(store_error(&ResultStoreError::Invalid {
                reason: "row width differs from the column count",
            }));
        }
        let row_est = checked_row_bytes(cells)?;
        if let SinkMode::Buffered { rows, est_bytes } = &self.target.mode
            && !rows.is_empty()
            && (rows.len() >= MAX_BUFFER_ROWS
                || est_bytes
                    .checked_add(row_est)
                    .is_none_or(|next| next > self.target.buffer_byte_cap))
        {
            let (_, mut writer) = self.target.store.begin_and_drain(columns, rows)?;
            map_store(writer.push(cells))?;
            self.target.mode = SinkMode::Spilled(Box::new(writer));
            return Ok(());
        }

        match &mut self.target.mode {
            SinkMode::Spilled(writer) => map_store(writer.push(cells)),
            SinkMode::Buffered { rows, est_bytes } => {
                *est_bytes = match est_bytes.checked_add(row_est) {
                    Some(next) => next,
                    None => self.target.buffer_byte_cap,
                };
                rows.push(cells.to_vec());
                Ok(())
            }
        }
    }
}
