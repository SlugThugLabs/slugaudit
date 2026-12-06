//! Activation-directory `.gitignore` helper: writes `*\n` to
//! `<root>/.planning/slugaudit/.gitignore` atomically unless `*` is already
//! active, reporting [`GitignoreOutcome::NotWritten`] instead of failing
//! activation when the file cannot be read or updated.

use super::activation::{ProjectRoot, activation_dir};
use crate::util::{
    CappedReadError, MAX_FOREIGN_TEXT_BYTES, read_file_capped_bytes, sync_directory,
    write_atomic_chunks_with,
};
use std::path::{Path, PathBuf};

pub(super) const GITIGNORE_FILE: &str = ".gitignore";
pub(super) const IGNORE_ALL_RULE: &[u8] = b"*\n";

/// Outcome of [`ensure_gitignore`].
#[derive(Debug, PartialEq, Eq)]
pub enum GitignoreOutcome {
    /// `*` was written to `<root>/.planning/slugaudit/.gitignore`.
    Added(PathBuf),
    /// A `*` rule was already active in `<root>/.planning/slugaudit/.gitignore`.
    AlreadyIgnored(PathBuf),
    /// `.gitignore` was left untouched; activation still succeeded.
    NotWritten {
        /// Path that was left untouched.
        path: PathBuf,
        /// Reason the rule was not written.
        reason: String,
    },
}

/// Ensures `<root>/.planning/slugaudit/.gitignore` contains `*` so Git ignores
/// SlugAudit's scratch directory without touching `<root>/.gitignore`.
#[must_use]
pub fn ensure_gitignore(root: &ProjectRoot) -> GitignoreOutcome {
    let path = activation_dir(root).join(GITIGNORE_FILE);
    let existing = match read_existing_gitignore(&path) {
        Ok(contents) => contents,
        Err(error) => {
            return GitignoreOutcome::NotWritten {
                path,
                reason: error.to_string(),
            };
        }
    };
    if ignores_all(&existing) {
        return GitignoreOutcome::AlreadyIgnored(path);
    }
    match write_gitignore_atomically(&path, &existing, IGNORE_ALL_RULE, sync_directory) {
        Ok(()) => GitignoreOutcome::Added(path),
        Err(error) => GitignoreOutcome::NotWritten {
            path,
            reason: error.to_string(),
        },
    }
}

fn read_existing_gitignore(path: &Path) -> Result<Vec<u8>, CappedReadError> {
    match read_file_capped_bytes(path, MAX_FOREIGN_TEXT_BYTES) {
        Err(CappedReadError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(Vec::new())
        }
        result => result,
    }
}

fn write_gitignore_atomically(
    path: &Path,
    existing: &[u8],
    addition: &[u8],
    sync_dir: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let separator: &[u8] = if existing.is_empty() || existing.ends_with(b"\n") {
        b""
    } else {
        b"\n"
    };
    write_atomic_chunks_with(
        path,
        &[existing, separator, addition],
        std::fs::File::sync_all,
        sync_dir,
    )
}

fn ignores_all(contents: &[u8]) -> bool {
    let mut ignored = false;
    for line in String::from_utf8_lossy(contents).lines() {
        let rule = line.trim_end();
        if rule.starts_with('#') {
            continue;
        }
        let (negated, pattern) = match rule.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, rule),
        };
        let anchored = match pattern.strip_prefix('/') {
            Some(rest) => rest,
            None => pattern,
        };
        if matches!(anchored, "*" | "**") {
            ignored = !negated;
        }
    }
    ignored
}

#[cfg(test)]
#[path = "gitignore_tests.rs"]
mod tests;
