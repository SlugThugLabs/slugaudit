//! Phase 9 golden responses for `leads`; see `golden_phase9_support`.
use super::golden_phase9_support::{check_case, path_of, rust_project};
use crate::progress::NoopProgressSink;
use crate::sync::SourceSyncManager;
use crate::tools::{
    LeadMode, LeadSort, LeadsRequest, LegacyPaging, MechanicAction, MechanicRequest, leads,
    mechanic,
};
use rmcp::handler::server::wrapper::Parameters;
use serde_json::{Value, json};
use slugaudit_test_check::{Check, TestResult};

fn leads_request(project: &tempfile::TempDir, mechanic: Option<&str>) -> TestResult<LeadsRequest> {
    Ok(LeadsRequest {
        path: Some(path_of(project)?),
        mechanic: mechanic.map(str::to_owned),
        pattern: None,
        limit: None,
        cursor: None,
        mode: LeadMode::Full,
        sort: LeadSort::Score,
        page_bytes: None,
        legacy_paging: LegacyPaging::default(),
    })
}

fn run_leads(request: &LeadsRequest, manager: &SourceSyncManager) -> TestResult<Value> {
    let response = leads(
        &Parameters(LeadsRequest {
            path: request.path.clone(),
            mechanic: request.mechanic.clone(),
            pattern: request.pattern.clone(),
            limit: request.limit,
            cursor: request.cursor.clone(),
            mode: request.mode,
            sort: request.sort,
            page_bytes: request.page_bytes,
            legacy_paging: LegacyPaging::default(),
        }),
        &NoopProgressSink,
        manager,
    )
    .check("leads succeeds")?
    .0;
    serde_json::to_value(response).check("response serializes")
}

fn leads_case(
    name: &str,
    project: &tempfile::TempDir,
    request: &LeadsRequest,
    manager: &SourceSyncManager,
) -> TestResult<Value> {
    let response = run_leads(request, manager)?;
    let echoed = json!({
        "mechanic": request.mechanic, "limit": request.limit, "cursor": request.cursor,
        "compact": request.mode == LeadMode::Compact,
    });
    check_case(name, project, &echoed, &response)?;
    Ok(response)
}

#[test]
fn golden_phase9_leads_counts_rows_pages_and_compact() -> TestResult {
    let project = rust_project()?;
    let manager = SourceSyncManager::default();

    leads_case(
        "leads_overview",
        &project,
        &leads_request(&project, None)?,
        &manager,
    )?;
    for (id, query, note) in [
        (
            "unwrap_calls",
            r#"((call_expression function: (field_expression field: (field_identifier) @m)) (#eq? @m "unwrap"))"#,
            "unwrap calls",
        ),
        (
            "comment_markers",
            r#"([(line_comment) (block_comment)] @m (#match? @m "TODO|FIXME"))"#,
            "TODO/FIXME comments",
        ),
    ] {
        let mut req = mechanic_request(&project, MechanicAction::Add)?;
        req.id = Some(id.to_owned());
        req.language = Some("rust".to_owned());
        req.query = Some(query.to_owned());
        req.note = Some(note.to_owned());
        req.limit = Some(0);
        mechanic(&Parameters(req), &NoopProgressSink, &manager).check("seed golden mechanic")?;
    }
    leads_case(
        "leads_counts_only",
        &project,
        &leads_request(&project, None)?,
        &manager,
    )?;
    let mut first = leads_request(&project, Some("comment_markers"))?;
    first.limit = Some(5);
    let page_one = leads_case("leads_rows_page1", &project, &first, &manager)?;
    let mut second = leads_request(&project, Some("comment_markers"))?;
    second.limit = Some(5);
    second.path = None;
    second.cursor = page_one
        .get("page")
        .check("page_one[\"page\"][\"cursor\"]")?
        .get("cursor")
        .check("page_one[\"page\"][\"cursor\"]")?
        .as_str()
        .map(str::to_owned);
    leads_case("leads_rows_page2", &project, &second, &manager)?;
    let mut compact = leads_request(&project, None)?;
    compact.mode = LeadMode::Compact;
    compact.limit = Some(8);
    leads_case("leads_compact", &project, &compact, &manager)?;
    Ok(())
}

fn mechanic_request(
    project: &tempfile::TempDir,
    action: MechanicAction,
) -> TestResult<MechanicRequest> {
    Ok(MechanicRequest {
        path: Some(path_of(project)?),
        action: Some(action),
        cursor: None,
        legacy_paging: LegacyPaging::default(),
        id: None,
        language: None,
        weight: None,
        query: None,
        note: None,
        limit: None,
        page_bytes: None,
    })
}

fn add_println_mechanic(
    project: &tempfile::TempDir,
    manager: &SourceSyncManager,
) -> TestResult<(MechanicRequest, Value)> {
    let mut add = mechanic_request(project, MechanicAction::Add)?;
    add.id = Some("println_calls".to_owned());
    add.language = Some("rust".to_owned());
    add.query = Some(r#"(macro_invocation macro: (identifier) @m (#eq? @m "println"))"#.to_owned());
    add.note = Some("println macro calls".to_owned());
    add.limit = Some(2);
    let response = mechanic(
        &Parameters(clone_mechanic(&add)),
        &NoopProgressSink,
        manager,
    )
    .check("mechanic add succeeds")?
    .0;
    Ok((
        add,
        serde_json::to_value(response).check("response serializes")?,
    ))
}

fn clone_mechanic(request: &MechanicRequest) -> MechanicRequest {
    MechanicRequest {
        path: request.path.clone(),
        action: request.action,
        cursor: request.cursor.clone(),
        legacy_paging: LegacyPaging::default(),
        id: request.id.clone(),
        language: request.language.clone(),
        weight: request.weight,
        query: request.query.clone(),
        note: request.note.clone(),
        limit: request.limit,
        page_bytes: request.page_bytes,
    }
}

#[test]
fn golden_phase9_leads_custom_mechanic_rows() -> TestResult {
    let project = rust_project()?;
    let manager = SourceSyncManager::default();
    add_println_mechanic(&project, &manager)?;

    let mut request = leads_request(&project, Some("println_calls"))?;
    request.limit = Some(2);
    leads_case("leads_custom_mechanic", &project, &request, &manager)?;
    Ok(())
}
