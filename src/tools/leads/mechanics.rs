//! Session `leads` mechanic-id resolution.

use crate::error_codes::{ErrorCode, invalid_params_with_code};
use crate::tools::mechanic::catalog::Catalog;
use rmcp::ErrorData;

fn comma_join<'a>(ids: impl IntoIterator<Item = &'a str>) -> String {
    ids.into_iter().collect::<Vec<_>>().join(", ")
}

/// Resolves an optional `mechanic` id against the project's registered session
/// mechanics, returning `UnknownMechanic` when `id` is not registered.
pub(in crate::tools) fn resolve_selected(
    requested: Option<&str>,
    catalog: &Catalog,
) -> Result<Option<usize>, ErrorData> {
    let Some(id) = requested else {
        return Ok(None);
    };
    catalog.position(id).map(Some).ok_or_else(|| {
        let registered = comma_join(catalog.custom.iter().map(|r| r.entry.id.as_str()));
        invalid_params_with_code(
            format!("unknown mechanic `{id}`; registered ids: {registered}"),
            ErrorCode::UnknownMechanic,
        )
    })
}
