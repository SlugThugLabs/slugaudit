//! Tests for weighted `mechanic` registration, `ranked_files` hotspot ranking,
//! `LeadSort::Score` vs `LeadSort::Path`, and empty-catalogue `overview` persistence.

use super::tests::activate;
use super::*;
use crate::project::{DEFAULT_MECHANIC_WEIGHT, MAX_MECHANIC_WEIGHT};
use crate::tools::mechanic::{MechanicAction, MechanicRequest, mechanic};
use rmcp::handler::server::wrapper::Parameters;
use slugaudit_test_check::{Check, CheckErr, TestResult, ensure, ensure_eq};
use std::fs;
use std::path::Path;

fn add_mechanic(
    manager: &crate::sync::SourceSyncManager,
    path: &Path,
    id: &str,
    weight: Option<u32>,
    query: &str,
) -> Result<crate::tools::mechanic::MechanicResponse, ErrorData> {
    mechanic(
        &Parameters(MechanicRequest {
            path: Some(path.to_string_lossy().into_owned()),
            action: Some(MechanicAction::Add),
            cursor: None,
            legacy_paging: LegacyPaging::default(),
            id: Some(id.to_owned()),
            language: Some("rust".to_owned()),
            weight,
            query: Some(query.to_owned()),
            note: Some(format!("test {id}")),
            limit: None,
            page_bytes: None,
        }),
        &crate::progress::NoopProgressSink,
        manager,
    )
    .map(|Json(r)| r)
}

fn call_leads(
    manager: &crate::sync::SourceSyncManager,
    req: LeadsRequest,
) -> Result<LeadsResponse, ErrorData> {
    leads_with_limits(
        &Parameters(req),
        &ResourceLimits::default(),
        &crate::progress::NoopProgressSink,
        manager,
    )
    .map(|Json(r)| r)
}

fn leads_req(path: &Path, mode: LeadMode, sort: LeadSort, limit: Option<usize>) -> LeadsRequest {
    LeadsRequest {
        path: Some(path.to_string_lossy().into_owned()),
        mechanic: None,
        pattern: None,
        limit,
        cursor: None,
        mode,
        sort,
        page_bytes: None,
        legacy_paging: LegacyPaging::default(),
    }
}

#[test]
fn empty_catalogue_leads_keeps_returning_setup_overview_until_mechanic_added() -> TestResult {
    let dir = tempfile::tempdir().check("tempdir")?;
    activate(dir.path())?;
    fs::write(
        dir.path().join("lib.rs"),
        "pub fn f() { let _ = Some(1).unwrap(); }\n",
    )
    .check("write lib.rs")?;

    let manager = crate::sync::SourceSyncManager::default();
    let first = call_leads(
        &manager,
        leads_req(dir.path(), LeadMode::Full, LeadSort::Score, None),
    )
    .check("first empty leads")?;
    let second = call_leads(
        &manager,
        leads_req(dir.path(), LeadMode::Full, LeadSort::Score, None),
    )
    .check("second empty leads")?;

    let msg1 = first.overview.check("first overview present")?;
    let msg2 = second.overview.check("second overview present")?;
    ensure_eq(&msg1, &msg2, "empty catalogue repeats setup overview")?;
    ensure(msg1.contains("mechanic"), "overview mentions mechanic tool")?;
    ensure(first.mechanic_counts.is_empty(), "no mechanic counts yet")?;
    ensure(first.ranked_files.is_empty(), "no ranked files yet")?;

    add_mechanic(
        &manager,
        dir.path(),
        "unwrap_calls",
        None,
        "((call_expression function: (field_expression field: (field_identifier) @m)) (#eq? @m \"unwrap\"))",
    )
    .check("register mechanic")?;
    let after = call_leads(
        &manager,
        leads_req(dir.path(), LeadMode::Full, LeadSort::Score, None),
    )
    .check("leads after register")?;
    ensure(
        after.overview.is_none(),
        "registered catalogue omits setup overview",
    )?;
    ensure_eq(&after.mechanic_counts.len(), &1, "one mechanic count")?;
    ensure_eq(
        &after
            .mechanic_counts
            .first()
            .check("mechanic_counts[0]")?
            .weight,
        &DEFAULT_MECHANIC_WEIGHT,
        "default weight is 1",
    )?;
    Ok(())
}

#[test]
fn mechanic_weight_validation_rejects_zero_and_above_max() -> TestResult {
    let dir = tempfile::tempdir().check("tempdir")?;
    activate(dir.path())?;
    let manager = crate::sync::SourceSyncManager::default();
    let query = "(call_expression) @c";

    let zero = add_mechanic(&manager, dir.path(), "w0", Some(0), query).check_err("0 rejected")?;
    ensure(zero.message.contains("weight"), &zero.message)?;

    let over = add_mechanic(
        &manager,
        dir.path(),
        "w_over",
        Some(MAX_MECHANIC_WEIGHT + 1),
        query,
    )
    .check_err("over-max rejected")?;
    ensure(over.message.contains("weight"), &over.message)?;

    let ok =
        add_mechanic(&manager, dir.path(), "w10", Some(10), query).check("weight 10 accepted")?;
    ensure_eq(&ok.mechanics.len(), &1, "one mechanic listed")?;
    ensure_eq(
        &ok.mechanics.first().check("mechanics[0]")?.weight,
        &10,
        "weight persisted on listing",
    )?;
    Ok(())
}

fn setup_weighted_project() -> TestResult<(tempfile::TempDir, crate::sync::SourceSyncManager)> {
    let dir = tempfile::tempdir().check("tempdir")?;
    activate(dir.path())?;
    // a.rs: 3 low-weight hits => score 3, hits 3
    fs::write(
        dir.path().join("a.rs"),
        "fn a() {\n    let _ = 1;\n    let _ = 2;\n    let _ = 3;\n}\n",
    )
    .check("write a.rs")?;
    // b.rs: 1 high-weight hit (10) => score 10, hits 1
    fs::write(
        dir.path().join("b.rs"),
        "fn b() {\n    panic!(\"boom\");\n}\n",
    )
    .check("write b.rs")?;
    // c.rs: 1 high-weight hit (10) + 1 low-weight hit (1) => score 11, hits 2
    fs::write(
        dir.path().join("c.rs"),
        "fn c() {\n    let _ = 1;\n    panic!(\"boom\");\n}\n",
    )
    .check("write c.rs")?;

    let manager = crate::sync::SourceSyncManager::default();
    add_mechanic(
        &manager,
        dir.path(),
        "lets",
        Some(1),
        "(let_declaration) @l",
    )
    .check("add lets")?;
    add_mechanic(
        &manager,
        dir.path(),
        "panics",
        Some(10),
        "((macro_invocation macro: (identifier) @m) (#eq? @m \"panic\"))",
    )
    .check("add panics")?;
    Ok((dir, manager))
}

#[test]
fn ranked_files_and_score_sort_order_hotspots() -> TestResult {
    let (dir, manager) = setup_weighted_project()?;
    let full = call_leads(
        &manager,
        leads_req(dir.path(), LeadMode::Full, LeadSort::Score, None),
    )
    .check("full score sort")?;
    let ranked: Vec<(&str, i64, i64)> = full
        .ranked_files
        .iter()
        .map(|r| (r.file.as_str(), r.score, r.hits))
        .collect();
    ensure_eq(
        &ranked,
        &vec![("c.rs", 11, 2), ("b.rs", 10, 1), ("a.rs", 3, 3)],
        "ranked_files ordered by score DESC, hits DESC, file ASC",
    )?;

    let LeadRows::Full(rows) = &full.rows else {
        return Err("expected full rows".to_owned()).check("wrong mode");
    };
    ensure(
        rows.is_empty(),
        "LeadMode::Full without mechanic returns counts and ranked_files only",
    )?;
    Ok(())
}

#[test]
fn score_sort_compact_and_cursor_pagination() -> TestResult {
    let (dir, manager) = setup_weighted_project()?;

    // Compact mode respects LeadSort::Score and LeadSort::Path.
    let compact_score = call_leads(
        &manager,
        leads_req(dir.path(), LeadMode::Compact, LeadSort::Score, None),
    )
    .check("compact score sort")?;
    let LeadRows::Compact(c_score_rows) = compact_score.rows else {
        return Err("expected compact rows".to_owned()).check("wrong mode");
    };
    let c_score_files: Vec<&str> = c_score_rows.iter().map(|r| r.file.as_str()).collect();
    ensure_eq(
        &c_score_files,
        &vec!["c.rs", "c.rs", "b.rs", "a.rs", "a.rs", "a.rs"],
        "compact LeadSort::Score orders rows by file score DESC",
    )?;

    let compact_path = call_leads(
        &manager,
        leads_req(dir.path(), LeadMode::Compact, LeadSort::Path, None),
    )
    .check("compact path sort")?;
    let LeadRows::Compact(c_path_rows) = compact_path.rows else {
        return Err("expected compact rows".to_owned()).check("wrong mode");
    };
    let c_path_files: Vec<&str> = c_path_rows.iter().map(|r| r.file.as_str()).collect();
    ensure_eq(
        &c_path_files,
        &vec!["a.rs", "a.rs", "a.rs", "c.rs", "b.rs", "c.rs"],
        "compact LeadSort::Path orders rows by (entry, file, line)",
    )?;

    // Cursor continuation preserves LeadSort::Score across pages.
    let page1 = call_leads(
        &manager,
        leads_req(dir.path(), LeadMode::Compact, LeadSort::Score, Some(2)),
    )
    .check("page 1")?;
    let cursor = page1.page.cursor.check("page 1 has cursor")?;
    let mut p2_req = leads_req(dir.path(), LeadMode::Compact, LeadSort::Score, Some(4));
    p2_req.cursor = Some(cursor);
    let page2 = call_leads(&manager, p2_req).check("page 2")?;
    let LeadRows::Compact(p2_rows) = page2.rows else {
        return Err("expected compact rows on page 2".to_owned()).check("wrong mode");
    };
    let p2_files: Vec<&str> = p2_rows.iter().map(|r| r.file.as_str()).collect();
    ensure_eq(
        &p2_files,
        &vec!["b.rs", "a.rs", "a.rs", "a.rs"],
        "page 2 continues score-sorted order",
    )?;
    Ok(())
}

#[test]
fn ranked_files_is_capped_at_max_ranked_files() -> TestResult {
    let dir = tempfile::tempdir().check("tempdir")?;
    activate(dir.path())?;
    for i in 0..30 {
        fs::write(
            dir.path().join(format!("f{i:02}.rs")),
            "fn f() { let _ = 1; }\n",
        )
        .check("write file")?;
    }
    let manager = crate::sync::SourceSyncManager::default();
    add_mechanic(
        &manager,
        dir.path(),
        "lets",
        Some(2),
        "(let_declaration) @l",
    )
    .check("add lets")?;
    let resp = call_leads(
        &manager,
        leads_req(dir.path(), LeadMode::Full, LeadSort::Score, None),
    )
    .check("leads")?;
    ensure_eq(
        &resp.ranked_files.len(),
        &types::MAX_RANKED_FILES,
        "ranked_files capped at MAX_RANKED_FILES",
    )?;
    Ok(())
}

#[test]
fn compact_page_file_counts_merges_non_adjacent_files_in_first_appearance_order() -> TestResult {
    let counts = super::stored::page_file_counts(
        ["a.rs", "b.rs", "a.rs", "c.rs", "b.rs", "a.rs"].into_iter(),
    )
    .check("page_file_counts succeeds")?;
    let pairs: Vec<(&str, i64)> = counts.iter().map(|c| (c.file.as_str(), c.count)).collect();
    ensure_eq(
        &pairs,
        &[("a.rs", 3), ("b.rs", 2), ("c.rs", 1)],
        "non-adjacent files are merged without duplicates in first-appearance order",
    )?;
    Ok(())
}
