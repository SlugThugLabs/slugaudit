use super::*;
use slugaudit_test_check::{Check, TestResult, ensure};

#[test]
fn claim_report_note_is_scoped_per_project_and_resets_on_clear() -> TestResult {
    let session = SessionMechanics::default();
    let shared = session.clone();
    let root_a = Path::new("/session-mechanics-test/a");
    let root_b = Path::new("/session-mechanics-test/b");

    ensure(
        session.claim_report_note(root_a).check("first claim a")?,
        "first claim on project A delivers the note",
    )?;
    ensure(
        !shared.claim_report_note(root_a).check("second claim a")?,
        "second claim on project A does not repeat the note",
    )?;
    ensure(
        shared.claim_report_note(root_b).check("first claim b")?,
        "project B has its own independent report note claim",
    )?;
    session.clear_project(root_a).check("clear project a")?;
    ensure(
        session
            .claim_report_note(root_a)
            .check("claim after clear")?,
        "clear_project resets the claim for project A",
    )
}

#[test]
fn leads_overview_claim_and_mark_are_scoped_per_project_and_reset_on_clear() -> TestResult {
    let session = SessionMechanics::default();
    let shared = session.clone();
    let root_a = Path::new("/session-mechanics-test/overview-a");
    let root_b = Path::new("/session-mechanics-test/overview-b");

    ensure(
        session
            .needs_leads_overview(root_a)
            .check("initial needs a")?,
        "project A initially needs the leads overview",
    )?;
    ensure(
        session
            .claim_leads_overview(root_a)
            .check("first claim a")?,
        "first claim on project A delivers the leads overview",
    )?;
    ensure(
        !shared
            .needs_leads_overview(root_a)
            .check("needs after claim a")?,
        "needs_leads_overview is false after claim",
    )?;
    ensure(
        !shared
            .claim_leads_overview(root_a)
            .check("second claim a")?,
        "second claim on project A does not repeat the overview",
    )?;
    ensure(
        shared
            .needs_leads_overview(root_b)
            .check("initial needs b")?,
        "project B has its own independent leads overview state",
    )?;

    shared
        .mark_leads_overview_delivered(root_b)
        .check("mark delivered b")?;
    ensure(
        !session
            .needs_leads_overview(root_b)
            .check("needs after mark b")?,
        "mark_leads_overview_delivered satisfies needs_leads_overview",
    )?;
    ensure(
        !session
            .claim_leads_overview(root_b)
            .check("claim after mark b")?,
        "mark_leads_overview_delivered prevents claim_leads_overview",
    )?;

    session.clear_project(root_a).check("clear project a")?;
    ensure(
        session
            .needs_leads_overview(root_a)
            .check("needs after clear a")?,
        "clear_project resets the leads overview flag for project A",
    )?;
    ensure(
        !session
            .needs_leads_overview(root_b)
            .check("needs b unchanged")?,
        "clear_project on A does not reset project B",
    )
}
