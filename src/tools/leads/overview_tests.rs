//! First-call setup overview on `leads`: delivery before `mechanic add`,
//! suppression after `mechanic add`, error/inactive preservation, and
//! per-project / `project_control off` isolation.

use super::tests::{activate, full_rows, request, rust_fixture};
use super::*;
use crate::tools::mechanic::{MechanicAction, MechanicRequest, mechanic};
use crate::tools::project_control::{ProjectControlAction, ProjectControlRequest, project_control};
use rmcp::handler::server::wrapper::Parameters;
use slugaudit_test_check::{Check, TestResult, ensure, ensure_eq};
use std::fs;
use std::path::Path;

fn call_leads(
    manager: &sync::SourceSyncManager,
    req: LeadsRequest,
) -> Result<LeadsResponse, ErrorData> {
    leads(
        &Parameters(req),
        &crate::progress::NoopProgressSink,
        manager,
    )
    .map(|Json(response)| response)
}

fn add_rust_fn_mechanic(
    manager: &sync::SourceSyncManager,
    path: &Path,
    query: &str,
) -> Result<(), ErrorData> {
    mechanic(
        &Parameters(MechanicRequest {
            path: Some(path.to_string_lossy().into_owned()),
            action: Some(MechanicAction::Add),
            cursor: None,
            legacy_paging: LegacyPaging::default(),
            id: Some("fn_items".to_owned()),
            language: Some("rust".to_owned()),
            weight: None,
            query: Some(query.to_owned()),
            note: Some("rust functions".to_owned()),
            limit: Some(0),
            page_bytes: None,
        }),
        &crate::progress::NoopProgressSink,
        manager,
    )
    .map(|_| ())
}

#[test]
fn first_leads_call_without_mechanic_add_returns_overview_and_next_call_returns_counts()
-> TestResult {
    let project = rust_fixture()?;
    let manager = sync::SourceSyncManager::default();

    let first = call_leads(&manager, request(project.path(), None))
        .check("first leads call returns overview")?;
    let overview = first
        .overview
        .as_deref()
        .check("first call carries overview")?;

    ensure(
        overview.contains("mechanic")
            && overview.contains("\"add\"")
            && overview.contains("rust")
            && overview.contains("EXACTLY ONE capture"),
        format!("overview missing expected setup guidance: {overview}"),
    )?;
    ensure(
        first.mechanic_counts.is_empty(),
        "first call returns empty mechanic_counts",
    )?;
    ensure(
        full_rows(&first)?.is_empty(),
        "first call returns empty rows",
    )?;
    ensure_eq(
        &(
            first.page.returned,
            first.page.total,
            first.page.complete,
            first.page.revision_id.as_str(),
        ),
        &(0, Some(0), true, "rev-1"),
        "first call syncs and returns complete empty page",
    )?;
    ensure_eq(&first.page.cursor, &None, "first call returns no cursor")?;
    ensure(
        manager
            .result_stores()
            .current()
            .check("read result store slot")?
            .is_none(),
        "overview response does not materialise a ResultStore",
    )?;

    let second = call_leads(&manager, request(project.path(), None))
        .check("second empty leads call still returns overview")?;
    ensure(
        second.overview.is_some() && second.mechanic_counts.is_empty(),
        "empty session repeats setup overview",
    )?;

    add_rust_fn_mechanic(
        &manager,
        project.path(),
        "(function_item name: (identifier) @name)",
    )
    .check("register rust fn mechanic")?;

    let after_add = call_leads(&manager, request(project.path(), None))
        .check("leads after mechanic add returns counts")?;
    ensure_eq(&after_add.overview, &None, "leads after add omits overview")?;
    ensure(
        !after_add.mechanic_counts.is_empty(),
        "leads after add returns mechanic_counts",
    )?;
    let rows = call_leads(&manager, request(project.path(), Some("fn_items")))
        .check("subsequent mechanic row query succeeds")?;
    ensure_eq(&rows.overview, &None, "subsequent row query omits overview")?;
    ensure(
        !full_rows(&rows)?.is_empty(),
        "subsequent row query returns rows",
    )?;
    Ok(())
}

#[test]
fn removing_last_mechanic_restores_overview_while_other_projects_keep_counts() -> TestResult {
    let project_a = rust_fixture()?;
    let project_b = rust_fixture()?;
    let manager = sync::SourceSyncManager::default();
    let fn_query = "(function_item name: (identifier) @name)";

    add_rust_fn_mechanic(&manager, project_a.path(), fn_query).check("add on project A")?;
    let leads_a = call_leads(&manager, request(project_a.path(), None))
        .check("leads after add on project A")?;
    ensure_eq(
        &leads_a.overview,
        &None,
        "leads after mechanic add skips overview",
    )?;
    ensure(
        leads_a
            .mechanic_counts
            .iter()
            .any(|count| count.mechanic == "fn_items"),
        "leads after mechanic add includes the registered mechanic",
    )?;

    add_rust_fn_mechanic(&manager, project_b.path(), fn_query).check("add on project B")?;
    mechanic(
        &Parameters(MechanicRequest {
            path: Some(project_b.path().to_string_lossy().into_owned()),
            action: Some(MechanicAction::Remove),
            cursor: None,
            legacy_paging: LegacyPaging::default(),
            id: Some("fn_items".to_owned()),
            language: None,
            weight: None,
            query: None,
            note: None,
            limit: None,
            page_bytes: None,
        }),
        &crate::progress::NoopProgressSink,
        &manager,
    )
    .check("remove on project B")?;

    let leads_b = call_leads(&manager, request(project_b.path(), None))
        .check("leads after add+remove on project B")?;
    ensure(
        leads_b.overview.is_some(),
        "removing the last mechanic restores setup overview",
    )?;
    ensure(
        leads_b.mechanic_counts.is_empty(),
        "leads after removing all mechanics returns empty mechanic_counts",
    )?;
    Ok(())
}

#[test]
fn invalid_or_inactive_first_leads_call_does_not_consume_overview() -> TestResult {
    let inactive = tempfile::tempdir().check("inactive dir")?;
    fs::write(inactive.path().join("lib.rs"), b"pub fn a() {}\n").check("write lib.rs")?;
    let manager = sync::SourceSyncManager::default();
    let path_str = inactive.path().to_string_lossy().into_owned();

    let inactive_err = call_leads(&manager, request(inactive.path(), None))
        .err()
        .check("inactive project fails")?;
    ensure_eq(
        &inactive_err
            .data
            .as_ref()
            .and_then(|d| d.get("code"))
            .and_then(serde_json::Value::as_str),
        &Some("project_not_enabled"),
        "inactive project returns project_not_enabled",
    )?;

    project_control(
        &Parameters(ProjectControlRequest {
            path: Some(path_str),
            action: ProjectControlAction::On,
            profile: None,
        }),
        &crate::progress::NoopProgressSink,
        &manager,
    )
    .check("enable project")?;

    let legacy_req: LeadsRequest = serde_json::from_value(serde_json::json!({
        "path": inactive.path().to_string_lossy(),
        "offset": 1
    }))
    .check("deserialize legacy request")?;
    call_leads(&manager, legacy_req)
        .err()
        .check("legacy paging is refused")?;

    let mut zero_bytes = request(inactive.path(), None);
    zero_bytes.page_bytes = Some(0);
    call_leads(&manager, zero_bytes)
        .err()
        .check("page_bytes 0 is refused")?;

    let valid = call_leads(&manager, request(inactive.path(), None))
        .check("first valid leads call succeeds")?;
    ensure(
        valid.overview.is_some(),
        "failed/refused calls did not consume the first-call overview",
    )?;
    Ok(())
}

#[test]
fn refused_mechanic_add_leaves_leads_overview_pending() -> TestResult {
    let project = rust_fixture()?;
    let manager = sync::SourceSyncManager::default();

    let refused = add_rust_fn_mechanic(
        &manager,
        project.path(),
        "(function_item name: (identifier) @a body: (block) @b)",
    )
    .err()
    .check("two-capture query must be refused")?;
    ensure(
        refused.message.contains("exactly one capture"),
        format!("unexpected refusal message: {}", refused.message),
    )?;

    let first = call_leads(&manager, request(project.path(), None))
        .check("leads after refused add still returns overview")?;
    ensure(
        first.overview.is_some(),
        "refused mechanic add does not skip the leads overview",
    )?;
    Ok(())
}

#[test]
fn leads_overview_is_isolated_per_project_resets_on_off_and_flags_untested_languages() -> TestResult
{
    let project_a = crate::tools::test_support::activated_project("lib.rs", b"pub fn a() {}\n")?;
    let project_b = tempfile::tempdir().check("project b dir")?;
    activate(project_b.path())?;
    fs::write(project_b.path().join("app.py"), b"def f():\n    return 1\n")
        .check("write python file")?;
    let manager = sync::SourceSyncManager::default();

    let first_a =
        call_leads(&manager, request(project_a.path(), None)).check("first leads on project A")?;
    ensure(
        first_a.overview.is_some(),
        "project A gets overview on first call",
    )?;
    ensure(
        first_a.notices.is_empty(),
        "rust-only project A has no untested-language notices",
    )?;

    let compact_b = call_leads(
        &manager,
        LeadsRequest {
            mode: LeadMode::Compact,
            ..request(project_b.path(), None)
        },
    )
    .check("first leads on project B in compact mode")?;
    let overview_b = compact_b
        .overview
        .as_deref()
        .check("project B gets its own overview")?;
    ensure(
        overview_b.contains("python"),
        format!("project B overview names python: {overview_b}"),
    )?;
    ensure(
        compact_b
            .notices
            .iter()
            .any(|notice| notice.contains("python")),
        format!(
            "project B notices flag python as untested: {:?}",
            compact_b.notices
        ),
    )?;
    ensure(
        matches!(&compact_b.rows, LeadRows::Compact(rows) if rows.is_empty()),
        "compact-mode overview returns empty LeadRows::Compact",
    )?;

    let path_a = project_a.path().to_string_lossy().into_owned();
    project_control(
        &Parameters(ProjectControlRequest {
            path: Some(path_a.clone()),
            action: ProjectControlAction::Off,
            profile: None,
        }),
        &crate::progress::NoopProgressSink,
        &manager,
    )
    .check("disable project A")?;
    project_control(
        &Parameters(ProjectControlRequest {
            path: Some(path_a),
            action: ProjectControlAction::On,
            profile: None,
        }),
        &crate::progress::NoopProgressSink,
        &manager,
    )
    .check("re-enable project A")?;

    let after_reset = call_leads(&manager, request(project_a.path(), None))
        .check("leads after off+on on project A")?;
    ensure(
        after_reset.overview.is_some(),
        "project_control off+on resets the leads overview for that project",
    )?;
    Ok(())
}
