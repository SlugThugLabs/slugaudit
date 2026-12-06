//! Unit tests for Pass 2 file selection and Pass 1 hash verification.

use super::*;
use crate::progress::NoopProgressSink;
use crate::sync::discovery::{DiscoveredFile, FileKind};
use crate::sync::hash::hash_bytes;
use crate::sync::sample::{Pass2ChunkContext, run_pass2_chunks};
use crate::sync::test_support::write;
use crate::util::Deadline;
use slugaudit_test_check::{Check, TestResult, ensure, ensure_eq};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::time::Duration;

fn file(path: &str) -> DiscoveredFile {
    DiscoveredFile {
        relative_path: path.to_owned(),
        absolute_path: PathBuf::from("/root").join(path),
        kind: FileKind::Indexed,
    }
}

fn identity(path: &str, hash: &str) -> SourceIdentity {
    SourceIdentity::new(path.to_owned(), hash.to_owned())
}

fn change(path: &str, status: ChangeStatus) -> FileChange {
    FileChange {
        relative_path: path.to_owned(),
        status,
    }
}

fn paths(files: &[DiscoveredFile]) -> Vec<&str> {
    files.iter().map(|f| f.relative_path.as_str()).collect()
}

fn disk_file(
    root: &Path,
    path: &str,
    bytes: &[u8],
) -> Result<DiscoveredFile, crate::sync::PublishError> {
    write(root, path, bytes)
        .map_err(|err| std::io::Error::other(err.to_string()))
        .map_err(|source| {
            crate::sync::PublishError::read_after_walk(path, root.join(path), source)
        })?;
    Ok(DiscoveredFile {
        relative_path: path.to_owned(),
        absolute_path: root.join(path),
        kind: FileKind::Indexed,
    })
}

fn check_pass2_hashes(
    discovered: &[DiscoveredFile],
    pass1_hashes: &HashMap<&str, &str>,
) -> Result<(), PublishError> {
    let limits = ResourceLimits::default();
    let total_bytes = AtomicU64::new(0);
    let sink = NoopProgressSink;
    let deadline = Deadline::after(Duration::from_mins(1));
    let ctx = Pass2ChunkContext {
        total_files: discovered.len(),
        pass1_hashes,
        limits: &limits,
        total_bytes: &total_bytes,
        sink: &sink,
        deadline: &deadline,
    };
    run_pass2_chunks(discovered, &ctx, |_| Ok(()))
}

#[test]
fn parser_version_change_samples_every_hashed_file() -> TestResult {
    let discovered = [file("a.rs"), file("b.rs"), file("unhashed.rs")];
    let identities = [identity("a.rs", "h1"), identity("b.rs", "h2")];
    let picked = files_to_sample(&discovered, &identities, &[], true);
    ensure_eq(
        &paths(&picked),
        &vec!["a.rs", "b.rs"],
        "parser pack version bump selects every hashed file",
    )?;
    Ok(())
}

#[test]
fn unchanged_parser_samples_only_changed_hashed_files() -> TestResult {
    let discovered = [
        file("added.rs"),
        file("same.rs"),
        file("modified.rs"),
        file("unhashed.rs"),
    ];
    let identities = [
        identity("added.rs", "h1"),
        identity("same.rs", "h2"),
        identity("modified.rs", "h3"),
    ];
    let changes = [
        change("added.rs", ChangeStatus::Added),
        change("modified.rs", ChangeStatus::Modified),
        change("unhashed.rs", ChangeStatus::Modified),
        change("gone.rs", ChangeStatus::Deleted),
    ];
    let picked = files_to_sample(&discovered, &identities, &changes, false);
    ensure_eq(
        &paths(&picked),
        &vec!["added.rs", "modified.rs"],
        "unchanged parser selects only added or modified hashed files",
    )?;
    Ok(())
}

#[test]
fn deleted_change_is_never_sampled() -> TestResult {
    let discovered = [file("a.rs")];
    let identities = [identity("a.rs", "h1")];
    let changes = [change("a.rs", ChangeStatus::Deleted)];
    ensure(
        files_to_sample(&discovered, &identities, &changes, false).is_empty(),
        "deleted paths are never queued for sampling",
    )?;
    Ok(())
}

#[test]
fn matching_sample_hashes_pass() -> TestResult {
    let dir = tempfile::tempdir().check("tempdir")?;
    let a = disk_file(dir.path(), "a.rs", b"fn a() {}").check("a.rs")?;
    let b = disk_file(dir.path(), "b.rs", b"fn b() {}").check("b.rs")?;
    let ha = hash_bytes("a.rs", b"fn a() {}").content_hash;
    let hb = hash_bytes("b.rs", b"fn b() {}").content_hash;
    let hashes = HashMap::from([("a.rs", ha.as_str()), ("b.rs", hb.as_str())]);
    check_pass2_hashes(&[a, b], &hashes).check("the samples match the first pass")?;
    Ok(())
}

#[test]
fn sample_absent_from_pass1_is_not_a_mismatch() -> TestResult {
    let dir = tempfile::tempdir().check("tempdir")?;
    let new_file = disk_file(dir.path(), "new.rs", b"fn n() {}").check("new.rs")?;
    let hashes = HashMap::from([("a.rs", "h1")]);
    check_pass2_hashes(&[new_file], &hashes).check("the samples match the first pass")?;
    Ok(())
}

#[test]
fn mismatched_sample_hash_is_changed_during_sample() -> TestResult {
    let dir = tempfile::tempdir().check("tempdir")?;
    let a = disk_file(dir.path(), "a.rs", b"fn a() {}").check("a.rs")?;
    let b = disk_file(dir.path(), "b.rs", b"fn b() {}").check("b.rs")?;
    let ha = hash_bytes("a.rs", b"fn a() {}").content_hash;
    let hashes = HashMap::from([("a.rs", ha.as_str()), ("b.rs", "other")]);
    match check_pass2_hashes(&[a, b], &hashes) {
        Err(PublishError::ChangedDuringSample { path }) => {
            ensure_eq(&path, &"b.rs", "mismatched hash names the mutated file")?;
        }
        other => {
            return Err(format!("expected ChangedDuringSample, got {other:?}"))
                .check("unexpected outcome");
        }
    }
    Ok(())
}
