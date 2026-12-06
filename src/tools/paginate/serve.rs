// slugaudit-line-exception: approved-by=split-judge; reason=Handles fresh-request execution and cursor-based continuation serving for paginate.
//! Fresh-request execution and cursor continuation for [`super`].
//!
//! Fresh requests sync the project, run the producer into a [`SinkTarget`],
//! and serve page one either directly from memory or by spilling into
//! [`ResultStore`]. Continuations read stored pages by cursor without syncing.

use super::PageSpec;
use super::Produced;
use super::cut::{CutStep, PageContext, RowCutter, ServedMeta, ServedRows, stored_row_from_raw};
use super::sink::{RowSink, SinkMode, SinkTarget, StoreSession, map_store};
use crate::error_codes::store_error;
use crate::progress::ProgressSink;
use crate::store::{
    Cell, ResultId, ResultMeta, ResultStore, ResultStoreError, ResultWriter, StoredRow, Take,
};
use crate::sync::{DatabaseDiscard, SourceSyncManager};
use crate::tools::context::{ensure_synced, internal_error, synced_root, with_verified_read_setup};
use crate::tools::page::{Completeness, Page};
use rmcp::ErrorData;
use rusqlite::Transaction;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

#[derive(Serialize, Deserialize)]
struct Stored<E> {
    completeness: Completeness,
    extra: E,
    page_bytes: usize,
    ceiling: usize,
    #[serde(default)]
    max_rows: Option<usize>,
    #[serde(default)]
    database_path: Option<PathBuf>,
}

impl<E: Serialize> Stored<E> {
    fn encode(&self) -> Result<serde_json::Value, ErrorData> {
        serde_json::to_value(self)
            .map_err(|error| internal_error("encoding the result extras", error))
    }
}

impl<E> Stored<E> {
    fn cutter<R, C>(
        &self,
        columns: &[String],
        cut_for: impl FnOnce(&PageContext<'_, E>) -> Result<C, ErrorData>,
    ) -> Result<(RowCutter<R, C>, bool), ErrorData>
    where
        C: FnMut(&StoredRow, usize, usize) -> Result<CutStep<R>, ErrorData>,
    {
        let at_ceiling = self.page_bytes >= self.ceiling;
        let cut = cut_for(&PageContext {
            page_bytes: self.page_bytes,
            at_ceiling,
            columns,
            extra: &self.extra,
        })?;
        Ok((RowCutter::new(cut, self.max_rows), at_ceiling))
    }
}

pub(super) fn fresh_rows_with_setup<E, R, S, P, C>(
    manager: &SourceSyncManager,
    spec: &PageSpec,
    path: &str,
    progress: &dyn ProgressSink,
    setup: S,
    produce: P,
    cut_for: impl FnOnce(&PageContext<'_, E>) -> Result<C, ErrorData>,
) -> Result<ServedRows<R, E>, ErrorData>
where
    E: Serialize + DeserializeOwned,
    S: FnOnce(&mut rusqlite::Connection) -> Result<(), ErrorData>,
    P: FnOnce(&Transaction<'_>, &mut RowSink<'_, '_>) -> Result<Produced<E>, ErrorData>,
    C: FnMut(&StoredRow, usize, usize) -> Result<CutStep<R>, ErrorData>,
{
    let synced = ensure_synced(path, progress, manager)?;
    let root = synced_root(&synced)?;
    let runtime_dir = synced
        .database_path
        .parent()
        .ok_or_else(|| internal_error("locating the runtime directory", "no parent directory"))?;
    let store_limits = match spec.store_limits {
        Some(limits) => limits,
        None => crate::store::ResultStoreLimits::from(&crate::tools::limits_for_root(root)?),
    };
    let opened_store: OnceLock<Arc<ResultStore>> = OnceLock::new();
    let store_session = StoreSession::new(
        manager,
        runtime_dir,
        store_limits,
        &opened_store,
        spec.tool,
        root.display().to_string(),
        synced.revision_id.clone(),
    );
    let mut target = SinkTarget::new(&store_session, &spec.columns, spec.page_bytes)?;
    let produced = with_verified_read_setup(&synced, setup, |tx| {
        produce(
            tx,
            &mut RowSink {
                target: &mut target,
            },
        )
    })?;
    let finished = target.finish()?;
    if spec.discard_on_partial
        && let Completeness::Partial { limited_by, .. } = &produced.completeness
    {
        let limited_by = *limited_by;
        #[cfg(test)]
        let columns = finished.columns;
        drop(finished.mode);
        return Ok(ServedRows {
            rows: Vec::new(),
            page: Page {
                returned: 0,
                total: None,
                complete: false,
                cursor: None,
                completeness: Some(produced.completeness),
                page_bytes: spec.page_bytes,
                bytes_used: 0,
                limited_by,
                revision_id: synced.revision_id,
                current_disk_revision_id: None,
                database_discard: synced.discard,
            },
            meta: produced.extra,
            #[cfg(test)]
            columns,
            #[cfg(test)]
            at_ceiling: spec.page_bytes >= spec.ceiling,
        });
    }
    let stored = Stored {
        completeness: produced.completeness,
        extra: produced.extra,
        page_bytes: spec.page_bytes,
        ceiling: spec.ceiling,
        max_rows: spec.max_rows,
        database_path: Some(synced.database_path.clone()),
    };

    match finished.mode {
        SinkMode::Buffered { rows, .. } => serve_buffered(
            &store_session,
            stored,
            &finished.columns,
            &rows,
            synced.revision_id,
            synced.discard,
            cut_for,
        ),
        SinkMode::Spilled(writer) => {
            serve_spilled(&opened_store, *writer, stored, synced.discard, cut_for)
        }
    }
}

fn serve_buffered<E, R, C>(
    store_session: &StoreSession<'_>,
    stored: Stored<E>,
    columns: &[String],
    raw_rows: &[Vec<Cell>],
    revision_id: String,
    database_discard: Option<DatabaseDiscard>,
    cut_for: impl FnOnce(&PageContext<'_, E>) -> Result<C, ErrorData>,
) -> Result<ServedRows<R, E>, ErrorData>
where
    E: Serialize,
    C: FnMut(&StoredRow, usize, usize) -> Result<CutStep<R>, ErrorData>,
{
    let (mut cutter, at_ceiling) = stored.cutter(columns, cut_for)?;
    let mut next_ord = None;
    for (index, raw) in raw_rows.iter().enumerate() {
        let ord = u64::try_from(index)
            .map_err(|error| internal_error("numbering a buffered row", error))?;
        if !cutter.accept(&stored_row_from_raw(ord, raw))? {
            next_ord = Some(ord);
            break;
        }
    }
    let total_rows = u64::try_from(raw_rows.len())
        .map_err(|error| internal_error("counting result rows", error))?;
    let cursor = match next_ord {
        None => None,
        Some(ord) => {
            let encoded = stored.encode()?;
            let (store, handle) =
                store_session.materialize_buffered(columns, raw_rows, &encoded)?;
            Some(store.cursor(handle.id, ord).to_string())
        }
    };
    Ok(cutter.into_served(ServedMeta {
        total_rows,
        cursor,
        completeness: stored.completeness,
        page_bytes: stored.page_bytes,
        at_ceiling,
        revision_id,
        current_disk_revision_id: None,
        database_discard,
        extra: stored.extra,
        #[cfg(test)]
        columns: columns.to_vec(),
    }))
}

fn serve_spilled<E, R, C>(
    opened_store: &OnceLock<Arc<ResultStore>>,
    writer: ResultWriter<'_>,
    stored: Stored<E>,
    database_discard: Option<DatabaseDiscard>,
    cut_for: impl FnOnce(&PageContext<'_, E>) -> Result<C, ErrorData>,
) -> Result<ServedRows<R, E>, ErrorData>
where
    E: Serialize,
    C: FnMut(&StoredRow, usize, usize) -> Result<CutStep<R>, ErrorData>,
{
    let encoded = stored.encode()?;
    let handle = map_store(writer.finish(&encoded))?;
    let store = opened_store
        .get()
        .ok_or_else(|| internal_error("storing the result", "spilled store missing"))?;
    let meta = map_store(store.meta_of(handle.id))?;
    let mut served = serve_stored(store, handle.id, 0, stored, meta.as_ref(), cut_for)?;
    served.page.database_discard = database_discard;
    Ok(served)
}

pub(super) fn continue_rows<E, R, C>(
    manager: &SourceSyncManager,
    spec: &PageSpec,
    token: &str,
    cut_for: impl FnOnce(&PageContext<'_, E>) -> Result<C, ErrorData>,
) -> Result<ServedRows<R, E>, ErrorData>
where
    E: DeserializeOwned,
    C: FnMut(&StoredRow, usize, usize) -> Result<CutStep<R>, ErrorData>,
{
    let Some(store) = manager.result_stores().store_for_continuation()? else {
        tracing::info!("cursor refused: no result was ever stored");
        return Err(store_error(&ResultStoreError::Unknown));
    };
    let cursor = map_store(store.decode_cursor(token))?;
    let meta = map_store(store.meta_of(cursor.result))?;
    if meta.tool != spec.tool {
        tracing::info!(
            tool = spec.tool,
            "cursor refused: it belongs to another tool"
        );
        return Err(store_error(&store.refuse_foreign_tool()));
    }
    let mut stored: Stored<E> = serde::Deserialize::deserialize(&meta.completeness)
        .map_err(|error| internal_error("decoding the stored result extras", error))?;
    if let Some(requested) = spec.requested_page_bytes {
        stored.page_bytes = requested.min(stored.ceiling);
    }
    let disk_revision = current_disk_revision_of(stored.database_path.as_deref());
    let mut served = serve_stored(
        &store,
        cursor.result,
        cursor.ord,
        stored,
        meta.as_ref(),
        cut_for,
    )?;
    served.page.current_disk_revision_id = disk_revision;
    Ok(served)
}

fn serve_stored<E, R, C>(
    store: &ResultStore,
    id: ResultId,
    from_ord: u64,
    stored: Stored<E>,
    meta: &ResultMeta,
    cut_for: impl FnOnce(&PageContext<'_, E>) -> Result<C, ErrorData>,
) -> Result<ServedRows<R, E>, ErrorData>
where
    C: FnMut(&StoredRow, usize, usize) -> Result<CutStep<R>, ErrorData>,
{
    let (mut cutter, at_ceiling) = stored.cutter(&meta.columns, cut_for)?;
    let mut cut_error: Option<ErrorData> = None;

    let read = map_store(store.read_page(id, from_ord, |row| {
        if cut_error.is_some() {
            return Take::No;
        }
        match cutter.accept(row) {
            Ok(true) => Take::Yes,
            Ok(false) => Take::No,
            Err(error) => {
                cut_error = Some(error);
                Take::No
            }
        }
    }))?;
    if let Some(error) = cut_error {
        return Err(error);
    }
    Ok(cutter.into_served(ServedMeta {
        total_rows: read.row_count,
        cursor: read.next_ord.map(|ord| store.cursor(id, ord).to_string()),
        completeness: stored.completeness,
        page_bytes: stored.page_bytes,
        at_ceiling,
        revision_id: read.meta.revision_id.clone(),
        current_disk_revision_id: None,
        database_discard: None,
        extra: stored.extra,
        #[cfg(test)]
        columns: read.meta.columns.clone(),
    }))
}

fn current_disk_revision_of(database_path: Option<&Path>) -> Option<String> {
    let path = database_path?;
    let connection = match crate::store::open_existing(path) {
        Ok(connection) => connection,
        Err(error) => {
            tracing::debug!(error = %error, "continuation could not open project database");
            return None;
        }
    };
    match crate::sync::current_revision_id(&connection) {
        Ok(revision) => revision,
        Err(error) => {
            tracing::debug!(error = %error, "continuation could not read current_disk_revision_id");
            None
        }
    }
}
