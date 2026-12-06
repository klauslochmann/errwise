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
