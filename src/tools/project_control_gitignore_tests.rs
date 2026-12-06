//! Tests for the `.gitignore` rule that `project_control on` adds, and `off` leaves alone.
use super::tests::{activation_dir, off_request, on_request, temp_project_with_source};
use super::*;
use slugaudit_test_check::{Check, TestResult, ensure, ensure_eq};
use std::fs;

#[test]
fn on_action_reports_the_gitignore_rule_it_added() -> TestResult {
    let (project, path) = temp_project_with_source()?;
    let manager = sync::SourceSyncManager::new();
    let response = project_control(
        &on_request(&path),
        &crate::progress::NoopProgressSink,
        &manager,
    )
    .check("enable succeeds")?;

    let report = response
        .0
        .gitignore
        .check("enable reports the gitignore guard")?;
    let expected = project
        .path()
        .canonicalize()
        .check("tempdir canonicalizes")?
        .join(".planning/slugaudit/.gitignore");
    ensure_eq(
        &report.status,
        &GitignoreStatus::Added,
        "report.status == GitignoreStatus::Added",
    )?;
    ensure_eq(
        &report.path,
        &expected.to_string_lossy(),
        "report.path == expected.to_string_lossy()",
    )?;
    ensure(
        report.error.is_none(),
        "a successful write carries no error",
    )?;
    ensure_eq(
        &fs::read_to_string(&expected).check("read .gitignore")?,
        &"*\n",
        "the rule is on disk",
    )?;
    ensure(
        !project.path().join(".gitignore").exists(),
        "root .gitignore is never created",
    )?;
    Ok(())
}

#[test]
fn on_action_reports_an_already_ignored_project_without_duplicating_the_rule() -> TestResult {
    let (project, path) = temp_project_with_source()?;
    let manager = sync::SourceSyncManager::new();
    let root_gitignore = project.path().join(".gitignore");
    let original = b"/target\n";
    fs::write(&root_gitignore, original).check("write root .gitignore")?;
    let activation_gitignore = activation_dir(&project).join(".gitignore");
    fs::create_dir_all(activation_gitignore.parent().check("parent")?).check("mkdir")?;
    fs::write(&activation_gitignore, b"*\n").check("seed activation .gitignore")?;

    let response = project_control(
        &on_request(&path),
        &crate::progress::NoopProgressSink,
        &manager,
    )
    .check("enable succeeds")?;

    let report = response
        .0
        .gitignore
        .check("enable reports the gitignore guard")?;
    ensure_eq(
        &report.status,
        &GitignoreStatus::AlreadyIgnored,
        "report.status == GitignoreStatus::AlreadyIgnored",
    )?;
    ensure_eq(
        &response.0.status,
        &ProjectControlStatus::Enabled,
        "response.0.status == ProjectControlStatus::Enabled",
    )?;
    response.0.import.as_ref().check("the import still ran")?;
    ensure_eq(
        &fs::read(&root_gitignore).check("read root .gitignore")?,
        &original.to_vec(),
        "root .gitignore stays byte-identical",
    )?;
    ensure_eq(
        &fs::read(&activation_gitignore).check("read activation .gitignore")?,
        &b"*\n".to_vec(),
        "activation .gitignore stays byte-identical",
    )?;
    Ok(())
}

#[test]
fn on_action_enables_the_project_even_when_the_gitignore_cannot_be_written() -> TestResult {
    let (project, path) = temp_project_with_source()?;
    let manager = sync::SourceSyncManager::new();
    fs::create_dir_all(activation_dir(&project).join(".gitignore"))
        .check("block the ignore file")?;

    let response = project_control(
        &on_request(&path),
        &crate::progress::NoopProgressSink,
        &manager,
    )
    .check("the convenience guard must not fail the enable")?;

    let report = response
        .0
        .gitignore
        .check("enable reports the gitignore guard")?;
    ensure_eq(
        &report.status,
        &GitignoreStatus::NotWritten,
        "report.status == GitignoreStatus::NotWritten",
    )?;
    report.error.as_ref().check("the reason is reported")?;
    ensure_eq(
        &response.0.status,
        &ProjectControlStatus::Enabled,
        "response.0.status == ProjectControlStatus::Enabled",
    )?;
    ensure(
        activation_dir(&project).join("project.db").exists(),
        "the project is enabled regardless of the ignore guard",
    )?;
    Ok(())
}

#[test]
fn off_action_does_not_touch_the_gitignore() -> TestResult {
    let (project, path) = temp_project_with_source()?;
    let manager = sync::SourceSyncManager::new();
    let gitignore = project.path().join(".gitignore");
    fs::write(&gitignore, b"/target\n").check("write root .gitignore")?;
    project_control(
        &on_request(&path),
        &crate::progress::NoopProgressSink,
        &manager,
    )
    .check("enable")?;
    let after_enable = fs::read(&gitignore).check("read .gitignore")?;

    let response = project_control(
        &off_request(&path),
        &crate::progress::NoopProgressSink,
        &manager,
    )
    .check("disable succeeds")?;

    ensure_eq(
        &response.0.status,
        &ProjectControlStatus::Disabled,
        "response.0.status == ProjectControlStatus::Disabled",
    )?;
    ensure(
        response.0.gitignore.is_none(),
        "off omits the gitignore field",
    )?;
    ensure_eq(
        &fs::read(&gitignore).check("read .gitignore")?,
        &after_enable,
        "off leaves the user's ignore file alone",
    )?;
    Ok(())
}

#[test]
fn an_unknown_profile_is_refused_before_anything_is_enabled() -> TestResult {
    let (project, path) = temp_project_with_source()?;
    let manager = sync::SourceSyncManager::new();
    let req = Parameters(ProjectControlRequest {
        path: Some(path),
        action: ProjectControlAction::On,
        profile: Some("strict".to_string()),
    });

    let error = project_control(&req, &crate::progress::NoopProgressSink, &manager)
        .err()
        .check("a profile that does not exist must not enable on the default")?;

    ensure(
        error.message.contains("unknown profile `strict`"),
        format!("{}", error.message),
    )?;
    ensure(
        !activation_dir(&project).exists(),
        "the refused call must leave the project disabled",
    )?;
    Ok(())
}
