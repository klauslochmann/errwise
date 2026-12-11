use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::git::GitRepo;

/// Read-only view of the files that are being reviewed.
///
/// Diff reviews use the Git blob at the requested head revision, not whatever
/// happens to be checked out. Repository reviews use the work tree.
pub trait Source {
    fn read(&self, path: &str) -> Result<Option<Vec<u8>>>;

    /// The size of a file without reading it, when the source can tell. A size
    /// cap is only a cap if it is checked before the bytes are in memory.
    fn size(&self, _path: &str) -> Result<Option<u64>> {
        Ok(None)
    }
}

#[derive(Debug, Clone)]
pub struct WorktreeSource {
    root: PathBuf,
}

impl WorktreeSource {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

impl Source for WorktreeSource {
    fn size(&self, path: &str) -> Result<Option<u64>> {
        if !safe_relative_path(path) {
            return Ok(None);
        }
        let absolute = self.root.join(path);
        match std::fs::symlink_metadata(&absolute) {
            Ok(metadata) if metadata.file_type().is_file() => Ok(Some(metadata.len())),
            Ok(_) => Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => {
                Err(error).with_context(|| format!("inspect source file {}", absolute.display()))
            }
        }
    }

    fn read(&self, path: &str) -> Result<Option<Vec<u8>>> {
        if !safe_relative_path(path) {
            return Ok(None);
        }
        let absolute = self.root.join(path);
        let metadata = match std::fs::symlink_metadata(&absolute) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect source file {}", absolute.display()))
            }
        };
        if !metadata.file_type().is_file() {
            return Ok(None);
        }
        match std::fs::read(&absolute) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => {
                Err(error).with_context(|| format!("read source file {}", absolute.display()))
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct GitSource<'a> {
    repo: &'a GitRepo,
    revision: String,
}

impl<'a> GitSource<'a> {
    pub fn new(repo: &'a GitRepo, revision: impl Into<String>) -> Self {
        Self {
            repo,
            revision: revision.into(),
        }
    }
}

impl Source for GitSource<'_> {
    fn size(&self, path: &str) -> Result<Option<u64>> {
        if !safe_relative_path(path) {
            return Ok(None);
        }
        self.repo.blob_size(&self.revision, path)
    }

    fn read(&self, path: &str) -> Result<Option<Vec<u8>>> {
        if !safe_relative_path(path) {
            return Ok(None);
        }
        self.repo.blob(&self.revision, path)
    }
}

pub fn safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.split('/').any(|part| part == "." || part == "..")
}

#[allow(dead_code)]
fn _assert_path_is_used(_: &Path) {}

#[cfg(test)]
mod size_tests {
    use super::*;

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/review.rs:685:
    /// the size cap must be checkable before a file is read, so an oversized
    /// file is never loaded only to be skipped.
    #[test]
    fn a_source_reports_the_size_without_reading() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("big.rs"), vec![b'x'; 4096]).unwrap();
        let worktree = WorktreeSource::new(dir.path());
        assert_eq!(worktree.size("big.rs").unwrap(), Some(4096));
        assert_eq!(worktree.size("missing.rs").unwrap(), None);
        assert_eq!(worktree.size("../escape.rs").unwrap(), None);

        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "errwise@example.invalid"]);
        git(&["config", "user.name", "Errwise Test"]);
        git(&["add", "big.rs"]);
        git(&["commit", "-q", "-m", "big"]);
        let repo = GitRepo::discover(dir.path()).unwrap();
        let blob = GitSource::new(&repo, "HEAD");
        assert_eq!(blob.size("big.rs").unwrap(), Some(4096));
        assert_eq!(blob.size("missing.rs").unwrap(), None);
    }
}
