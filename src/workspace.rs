//! The tree a review reads.
//!
//! A review of a git work tree reads what is tracked. When the target is a
//! plain directory — no `.git` — the tree is walked instead, so a review is not
//! limited to what a repository knows. Only a diff needs git: it asks for a
//! merge base and a revision, which a plain directory cannot answer.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

use crate::git::GitRepo;

/// Directories the walk never descends into. They are the heavy, generated or
/// vendored trees a review does not want, and pruning them keeps the walk from
/// reading a `node_modules` only to drop it again at the filter.
const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "vendor",
    "dist",
    "build",
    ".venv",
];

/// The tree under review: a git work tree when there is one, a plain directory
/// otherwise.
#[derive(Debug, Clone)]
pub enum Workspace {
    Git(GitRepo),
    Plain(PathBuf),
}

impl Workspace {
    /// Discover the tree at `start`.
    ///
    /// Inside a work tree the repository root is used — the same root `git
    /// rev-parse --show-toplevel` reports — so a review pointed at a
    /// subdirectory still covers the repository. Outside one, `start` itself is
    /// the tree, so a review runs on a plain directory too.
    ///
    /// Only "no repository here" falls back to a plain directory. git reports
    /// a corrupt repository with the same words, so the difference is read off
    /// the tree: a `.git` at `start` or above it that git cannot use is an
    /// error, not a plain directory — reviewing it as one would walk untracked
    /// files and change the review without a word.
    pub fn discover(start: &Path) -> Result<Self> {
        match GitRepo::discover(start) {
            Ok(repo) => return Ok(Self::Git(repo)),
            Err(error) => {
                if let Some(marker) = git_marker(start) {
                    return Err(error).with_context(|| {
                        format!(
                            "{} is in a git work tree ({} exists), but git cannot use it",
                            start.display(),
                            marker.display()
                        )
                    });
                }
            }
        }
        let root = start
            .canonicalize()
            .with_context(|| format!("resolve review root {}", start.display()))?;
        if !root.is_dir() {
            bail!(
                "{} is neither a directory nor a git work tree",
                start.display()
            );
        }
        Ok(Self::Plain(root))
    }

    pub fn root(&self) -> &Path {
        match self {
            Self::Git(repo) => repo.root(),
            Self::Plain(root) => root,
        }
    }

    /// The git repository, when the tree is one. Only a diff needs it.
    pub fn git(&self) -> Option<&GitRepo> {
        match self {
            Self::Git(repo) => Some(repo),
            Self::Plain(_) => None,
        }
    }

    /// `HEAD`, when the tree has one. A plain directory and a repository with
    /// no commit yet have none, and the caller falls back to the tree digest for
    /// the revision. A git failure is an error, not a missing `HEAD`: it would
    /// otherwise silently change the recorded revision.
    pub fn head(&self) -> Result<Option<String>> {
        match self.git() {
            Some(repo) => repo.head_commit(),
            None => Ok(None),
        }
    }

    /// Every file the tree carries, relative to [`root`](Self::root). A git tree
    /// lists what is tracked; a plain directory is walked, skipping the heavy
    /// directories [`SKIP_DIRS`] names.
    pub fn files(&self) -> Result<Vec<String>> {
        match self {
            Self::Git(repo) => repo.tracked_files(),
            Self::Plain(root) => walk(root),
        }
    }

    /// A digest over the paths and the contents of `files` as they are on disk,
    /// so an answer about the code is not reused after an edit nobody has
    /// committed. Files below `skip` are left out: an output directory inside
    /// a plain tree changes with every run. A tracked file that was deleted, or
    /// that is not a regular file, counts by its path and that fact alone.
    pub fn content_digest(&self, files: &[String], skip: &Path) -> Result<String> {
        let mut hasher = Sha256::new();
        for file in files {
            let path = self.root().join(file);
            if path.starts_with(skip) {
                continue;
            }
            hasher.update((file.len() as u64).to_le_bytes());
            hasher.update(file.as_bytes());
            let content = match std::fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => {
                    let mut handle = std::fs::File::open(&path)
                        .with_context(|| format!("open {}", path.display()))?;
                    let mut content = Sha256::new();
                    std::io::copy(&mut handle, &mut content)
                        .with_context(|| format!("read {}", path.display()))?;
                    Some(content.finalize())
                }
                Ok(_) => None,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(error).with_context(|| format!("read {}", path.display()))
                }
            };
            match content {
                Some(digest) => {
                    hasher.update([1]);
                    hasher.update(digest);
                }
                None => hasher.update([0]),
            }
        }
        Ok(format!("sha256:{:x}", hasher.finalize()))
    }
}

/// Walk a plain directory, collecting the regular files below `root` as
/// `/`-separated paths. Hidden files are kept — a `.github/` workflow and an
/// `.eslintrc` are reviewable — while the directories a review never wants are
/// pruned. Directory symlinks are not followed, so the walk cannot leave the
/// tree, and a symlinked file is skipped rather than read through the link.
fn walk(root: &Path) -> Result<Vec<String>> {
    let mut out = Vec::new();
    walk_into(root, root, &mut out)?;
    out.sort();
    Ok(out)
}

fn walk_into(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
    let mut entries = std::fs::read_dir(dir)
        .with_context(|| format!("read directory {}", dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("read directory {}", dir.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        // Skip the heavy directories by name — and a `.git` file, the work-tree
        // pointer a linked checkout leaves behind, which is not source.
        let name = entry.file_name();
        if SKIP_DIRS.contains(&name.to_string_lossy().as_ref()) {
            continue;
        }
        let file_type = entry
            .file_type()
            .with_context(|| format!("inspect {}", entry.path().display()))?;
        if file_type.is_dir() {
            walk_into(root, &entry.path(), out)?;
        } else if file_type.is_file() {
            let relative = entry
                .path()
                .strip_prefix(root)
                .expect("entry is below root")
                .to_string_lossy()
                .replace('\\', "/");
            out.push(relative);
        }
    }
    Ok(())
}

/// The first `.git` entry at `start` or above it, if any.
fn git_marker(start: &Path) -> Option<PathBuf> {
    let start = start.canonicalize().unwrap_or_else(|_| start.to_path_buf());
    start
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|marker| std::fs::symlink_metadata(marker).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree with a source file, a vendored directory and a hidden one. It
    /// lives in the system temp directory, which is assumed not to be inside a
    /// git work tree: a broken `.git` no longer forces a plain tree, it is an
    /// error.
    fn plain_tree(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("errwise-{prefix}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(dir.join(".github/workflows")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("README.md"), "# x\n").unwrap();
        std::fs::write(dir.join("node_modules/pkg/index.js"), "x\n").unwrap();
        std::fs::write(dir.join(".github/workflows/ci.yml"), "x\n").unwrap();
        dir
    }

    #[test]
    fn walk_lists_files_and_prunes_the_heavy_directories() {
        let dir = plain_tree("workspace-walk");
        let files = walk(&dir).unwrap();
        assert!(files.contains(&"src/main.rs".to_string()));
        assert!(files.contains(&"README.md".to_string()));
        assert!(
            files.contains(&".github/workflows/ci.yml".to_string()),
            "hidden files are kept: {files:?}"
        );
        assert!(!files.iter().any(|file| file.starts_with("node_modules/")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plain_directory_is_discovered_as_a_plain_tree() {
        let dir = plain_tree("workspace-plain");
        let workspace = Workspace::discover(&dir).unwrap();
        assert!(workspace.git().is_none(), "a plain directory is not git");
        assert!(
            workspace.head().unwrap().is_none(),
            "a plain directory has no HEAD"
        );
        assert_eq!(workspace.root(), dir.canonicalize().unwrap());
        let files = workspace.files().unwrap();
        assert!(files.contains(&"src/main.rs".to_string()));
        assert!(!files.iter().any(|file| file.starts_with("node_modules/")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_git_work_tree_still_uses_git() {
        let dir =
            std::env::temp_dir().join(format!("errwise-workspace-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "test"]);
        std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
        git(&["add", "a.rs"]);
        git(&["commit", "-q", "-m", "init"]);

        let workspace = Workspace::discover(&dir).unwrap();
        assert!(workspace.git().is_some(), "a work tree is git");
        assert!(workspace.head().unwrap().is_some(), "a work tree has HEAD");
        assert_eq!(workspace.files().unwrap(), vec!["a.rs".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/workspace.rs:43.
    ///
    /// Every `GitRepo::discover` error becomes the plain-directory fallback. A
    /// real work tree whose `.git` cannot be read (here: its `HEAD` is garbage)
    /// is then walked as a plain directory, untracked files included, without
    /// a word.
    #[test]
    fn a_broken_work_tree_is_not_silently_reviewed_as_a_plain_directory() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::write(dir.path().join("untracked.rs"), "fn f() {}\n").unwrap();
        // Corrupt the repository: git no longer recognises it.
        std::fs::write(dir.path().join(".git/HEAD"), "garbage\n").unwrap();

        match Workspace::discover(dir.path()) {
            Ok(Workspace::Plain(_)) => panic!(
                "a corrupt work tree was reviewed as a plain directory: {:?}",
                Workspace::discover(dir.path()).unwrap().files().unwrap()
            ),
            Ok(Workspace::Git(_)) | Err(_) => {}
        }
    }
}
