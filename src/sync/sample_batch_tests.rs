//! Tests for the Pass 2 chunked sampling and parsing pass.

use super::*;
use crate::model::SourceIdentity;
use crate::sync::discovery::FileKind;
use crate::sync::test_support::write;
use slugaudit_test_check::{Check, CheckErr, TestResult, ensure, ensure_eq};

pub(super) fn run_pass2(
    discovered: &[DiscoveredFile],
    identities: &[SourceIdentity],
    limits: &ResourceLimits,
    sink: &dyn ProgressSink,
    deadline: &Deadline,
) -> Result<(Vec<FileRecord>, Vec<SkippedFile>), PublishError> {
    let pass1_hashes: HashMap<&str, &str> = identities
        .iter()
        .map(|id| (id.relative_path.as_str(), id.content_hash.as_str()))
        .collect();
    let total_bytes = AtomicU64::new(0);
    let ctx = Pass2ChunkContext {
        total_files: discovered.len(),
        pass1_hashes: &pass1_hashes,
        limits,
        total_bytes: &total_bytes,
        sink,
        deadline,
    };
    let mut records = Vec::new();
    let mut skipped = Vec::new();
    run_pass2_chunks(discovered, &ctx, |outcomes| {
        for outcome in outcomes {
            match outcome {
                ChunkOutcome::Parsed(record) => records.push(record),
                ChunkOutcome::Skipped(skip) => skipped.push(skip),
            }
        }
        Ok(())
    })?;
    skipped.sort_by(|a, b| a.absolute_path.cmp(&b.absolute_path));
    Ok((records, skipped))
}

fn indexed(project: &std::path::Path, relative_path: &str) -> DiscoveredFile {
    DiscoveredFile {
        relative_path: relative_path.to_owned(),
        absolute_path: project.join(relative_path),
        kind: FileKind::Indexed,
    }
}

fn generous() -> Deadline {
    Deadline::after(std::time::Duration::from_mins(1))
}

#[test]
fn a_file_deleted_since_the_walk_is_a_change_the_sample_pass_reports() -> TestResult {
    let project = tempfile::tempdir().check("project dir")?;
    write(project.path(), "keep.rs", b"fn keep() {}\n")?;
    let discovered = [
        indexed(project.path(), "gone.rs"),
        indexed(project.path(), "keep.rs"),
    ];

    let error = run_pass2(
        &discovered,
        &[],
        &ResourceLimits::default(),
        &crate::progress::NoopProgressSink,
        &generous(),
    )
    .check_err("a vanished file must fail the pass")?;

    ensure(
        matches!(&error, PublishError::ChangedDuringSample { path } if path == "gone.rs"),
        format!("got {error:?}"),
    )?;
    Ok(())
}

#[test]
fn a_file_the_sample_pass_cannot_read_fails_with_its_read_error() -> TestResult {
    let project = tempfile::tempdir().check("project dir")?;
    std::fs::create_dir(project.path().join("dir.rs")).check("create a directory")?;
    let discovered = [indexed(project.path(), "dir.rs")];

    let error = run_pass2(
        &discovered,
        &[],
        &ResourceLimits::default(),
        &crate::progress::NoopProgressSink,
        &generous(),
    )
    .check_err("a directory cannot be sampled")?;

    ensure(
        matches!(&error, PublishError::Sample(SampleError::Read { path, .. })
            if *path == project.path().join("dir.rs")),
        format!("got {error:?}"),
    )?;
    Ok(())
}

#[test]
fn per_file_skips_are_returned_sorted_with_their_codes() -> TestResult {
    let project = tempfile::tempdir().check("project dir")?;
    write(project.path(), "b-not-utf8.rs", &[0xff, 0xfe, b'a'])?;
    write(project.path(), "a-big.rs", &[b'x'; 64])?;
    write(project.path(), "c-ok.rs", b"fn ok() {}\n")?;
    let discovered = [
        indexed(project.path(), "b-not-utf8.rs"),
        indexed(project.path(), "a-big.rs"),
        indexed(project.path(), "c-ok.rs"),
    ];
    let limits = ResourceLimits {
        max_file_bytes: 32,
        ..ResourceLimits::default()
    };

    let (records, skipped) = run_pass2(
        &discovered,
        &[],
        &limits,
        &crate::progress::NoopProgressSink,
        &generous(),
    )
    .check("sample")?;

    let sampled_paths: Vec<&str> = records.iter().map(|s| s.relative_path.as_str()).collect();
    ensure_eq(
        &sampled_paths,
        &["c-ok.rs"],
        "only valid in-cap file is parsed",
    )?;
    let codes: Vec<(std::path::PathBuf, &str)> = skipped
        .iter()
        .map(|skip| (skip.absolute_path.clone(), skip.code))
        .collect();
    ensure_eq(
        &codes,
        &[
            (project.path().join("a-big.rs"), SKIP_REASON_OVERSIZE),
            (project.path().join("b-not-utf8.rs"), SKIP_REASON_NOT_UTF8),
        ],
        "skipped files are sorted by path with oversize and not_utf8 codes",
    )?;
    Ok(())
}

#[test]
fn an_expired_deadline_names_the_file_being_processed() -> TestResult {
    let project = tempfile::tempdir().check("project dir")?;
    write(project.path(), "lib.rs", b"fn a() {}\n")?;
    let discovered = [indexed(project.path(), "lib.rs")];

    let error = run_pass2(
        &discovered,
        &[],
        &ResourceLimits::default(),
        &crate::progress::NoopProgressSink,
        &Deadline::after(std::time::Duration::ZERO),
    )
    .check_err("the deadline must trip")?;

    ensure(
        matches!(
            &error,
            PublishError::TimeBudgetExceeded {
                activity: "processing",
                path: Some(p),
                ..
            } if p == "lib.rs"
        ),
        format!("got {error:?}"),
    )?;
    ensure(
        error.to_string().contains("while processing lib.rs"),
        format!("display message names processing and lib.rs: {error}"),
    )?;
    Ok(())
}

#[test]
fn claim_bytes_names_a_total_that_overflows_u64() -> TestResult {
    let total = AtomicU64::new(u64::MAX);

    let error = claim_bytes(&total, 1, 10).check_err("the sum does not fit u64")?;

    ensure(
        matches!(error, PublishError::ImportTotalOverflow { limit: 10 }),
        format!("got {error:?}"),
    )?;
    ensure_eq(
        &total.load(Ordering::Acquire),
        &u64::MAX,
        "a refused claim leaves the total unchanged",
    )?;
    Ok(())
}

#[test]
fn claim_bytes_accepts_up_to_the_limit_and_refuses_past_it() -> TestResult {
    let total = AtomicU64::new(0);

    claim_bytes(&total, 6, 10).check("under the limit")?;
    claim_bytes(&total, 4, 10).check("exactly at the limit")?;
    let error = claim_bytes(&total, 1, 10).check_err("one byte past the limit")?;

    ensure(
        matches!(
            error,
            PublishError::ImportTooLarge {
                total: 11,
                limit: 10
            }
        ),
        format!("got {error:?}"),
    )?;
    ensure_eq(
        &total.load(Ordering::Acquire),
        &10,
        "a refused claim adds nothing",
    )?;
    Ok(())
}

#[test]
fn pass2_treats_too_large_and_not_utf8_hash_mismatch_as_changed_during_sample() -> TestResult {
    let project = tempfile::tempdir().check("project dir")?;
    write(project.path(), "grew.rs", &[b'x'; 64])?;
    write(project.path(), "corrupted.rs", &[0xff, 0xfe, b'a'])?;
    let limits = ResourceLimits {
        max_file_bytes: 32,
        ..ResourceLimits::default()
    };

    let grew = [indexed(project.path(), "grew.rs")];
    let grew_id = [SourceIdentity::new(
        "grew.rs".to_owned(),
        "pass1-h".to_owned(),
    )];
    let grew_err = run_pass2(
        &grew,
        &grew_id,
        &limits,
        &crate::progress::NoopProgressSink,
        &generous(),
    )
    .check_err("TooLarge in Pass 2 must trigger retry")?;
    ensure(
        matches!(&grew_err, PublishError::ChangedDuringSample { path } if path == "grew.rs"),
        format!("got {grew_err:?}"),
    )?;

    let bad = [indexed(project.path(), "corrupted.rs")];
    let stale_id = [SourceIdentity::new(
        "corrupted.rs".to_owned(),
        "stale-pass1-hash".to_owned(),
    )];
    let bad_err = run_pass2(
        &bad,
        &stale_id,
        &ResourceLimits::default(),
        &crate::progress::NoopProgressSink,
        &generous(),
    )
    .check_err("NotUtf8 with mismatched Pass 1 hash must trigger retry")?;
    ensure(
        matches!(&bad_err, PublishError::ChangedDuringSample { path } if path == "corrupted.rs"),
        format!("got {bad_err:?}"),
    )?;
    Ok(())
}
