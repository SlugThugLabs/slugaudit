//! The `.gitignore` guard `enable` adds inside `.planning/slugaudit/.gitignore`:
//! writes `*\n` without touching `<root>/.gitignore`, is idempotent when `*` is
//! already active, and reports unreadable/oversized files without failing enable.

use super::*;
use crate::project::gitignore::{GITIGNORE_FILE, GitignoreOutcome, ensure_gitignore};

fn enabled_root(directory: &tempfile::TempDir) -> TestResult<ProjectRoot> {
    let root = ProjectRoot::resolve(directory.path()).check("valid root")?;
    enable(&root).check("enable creates .planning/slugaudit")?;
    Ok(root)
}

#[test]
fn ensure_gitignore_writes_star_inside_activation_dir_and_leaves_root_alone() -> TestResult {
    let directory = tempfile::tempdir().check("temp dir")?;
    let root = enabled_root(&directory)?;
    let path = activation_dir(&root).join(GITIGNORE_FILE);

    let outcome = ensure_gitignore(&root);

    ensure_eq(
        &outcome,
        &GitignoreOutcome::Added(path.clone()),
        "outcome == GitignoreOutcome::Added(path)",
    )?;
    ensure_eq(
        &fs::read(&path).check("read .planning/slugaudit/.gitignore")?,
        &b"*\n".to_vec(),
        "activation .gitignore contains *",
    )?;
    ensure(
        !root.as_path().join(GITIGNORE_FILE).exists(),
        "root .gitignore is never created",
    )?;
    Ok(())
}

#[test]
fn ensure_gitignore_is_idempotent_and_preserves_root_gitignore() -> TestResult {
    let directory = tempfile::tempdir().check("temp dir")?;
    let root = enabled_root(&directory)?;
    let root_gitignore = root.as_path().join(GITIGNORE_FILE);
    fs::write(&root_gitignore, b"/target\n").check("write root .gitignore")?;

    let first = ensure_gitignore(&root);
    let second = ensure_gitignore(&root);

    let path = activation_dir(&root).join(GITIGNORE_FILE);
    ensure_eq(
        &first,
        &GitignoreOutcome::Added(path.clone()),
        "first Added",
    )?;
    ensure_eq(
        &second,
        &GitignoreOutcome::AlreadyIgnored(path),
        "second AlreadyIgnored",
    )?;
    ensure_eq(
        &fs::read(&root_gitignore).check("read root .gitignore")?,
        &b"/target\n".to_vec(),
        "root .gitignore stays byte-identical",
    )?;
    Ok(())
}

#[test]
fn an_unreadable_or_oversized_activation_gitignore_is_reported_not_fatal() -> TestResult {
    let directory = tempfile::tempdir().check("temp dir")?;
    let root = enabled_root(&directory)?;
    let path = activation_dir(&root).join(GITIGNORE_FILE);

    let over_cap = usize::try_from(MAX_FOREIGN_TEXT_BYTES)
        .check("cap fits")?
        .checked_add(1)
        .check("cap + 1 fits")?;
    let big = vec![b'#'; over_cap];
    fs::write(&path, &big).check("write oversized .gitignore")?;

    let outcome = ensure_gitignore(&root);
    match outcome {
        GitignoreOutcome::NotWritten {
            path: reported,
            reason,
        } => {
            ensure_eq(&reported, &path, "reports blocked path")?;
            ensure(!reason.is_empty(), "reports reason")?;
        }
        other => {
            return Err(format!("expected NotWritten, got {other:?}")).check("unexpected");
        }
    }
    ensure_eq(
        &fs::read(&path).check("read back")?,
        &big,
        "oversized file left untouched",
    )?;
    Ok(())
}
