use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

#[derive(Debug, Clone)]
pub struct GitRepo {
    root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    pub added: usize,
    pub deleted: usize,
}

impl GitRepo {
    pub fn discover(start: &Path) -> Result<Self> {
        let output = Command::new("git")
            .arg("-C")
            .arg(start)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .context("run git rev-parse")?;
        if !output.status.success() {
            bail!(
                "{} is not inside a git work tree: {}",
                start.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let root = String::from_utf8(output.stdout).context("git root is not UTF-8")?;
        Ok(Self {
            root: PathBuf::from(root.trim()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn head(&self) -> Result<String> {
        Ok(self.git_text(&["rev-parse", "HEAD"])?.trim().to_string())
    }

    pub fn merge_base(&self, base: &str, head: &str) -> Result<String> {
        Ok(self
            .git_text(&["merge-base", base, head])?
            .trim()
            .to_string())
    }

    pub fn resolve(&self, revision: &str) -> Result<String> {
        Ok(self
            .git_text(&["rev-parse", "--verify", &format!("{revision}^{{commit}}")])?
            .trim()
            .to_string())
    }

    pub fn diff_unified_zero(&self, base: &str, head: &str) -> Result<String> {
        self.git_text(&[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--unified=0",
            "--diff-filter=ACMR",
            base,
            head,
            "--",
        ])
    }

    pub fn changed_files(&self, base: &str, head: &str) -> Result<Vec<ChangedFile>> {
        let text = self.git_text(&[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--numstat",
            "--diff-filter=ACMR",
            base,
            head,
            "--",
        ])?;
        let mut files = Vec::new();
        for line in text.lines() {
            let mut parts = line.splitn(3, '\t');
            let added = parts.next().unwrap_or("0");
            let deleted = parts.next().unwrap_or("0");
            let Some(path) = parts.next() else {
                continue;
            };
            if path.contains(" => ") {
                continue;
            }
            files.push(ChangedFile {
                path: path.to_string(),
                added: added.parse().unwrap_or(0),
                deleted: deleted.parse().unwrap_or(0),
            });
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(files)
    }

    pub fn tracked_files(&self) -> Result<Vec<String>> {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["ls-files", "-z"])
            .output()
            .context("run git ls-files")?;
        if !output.status.success() {
            bail!(
                "git ls-files failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let mut files: Vec<String> = output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect();
        files.sort();
        Ok(files)
    }

    /// Read the blob at `revision:path`.
    ///
    /// Returns `Ok(None)` only when the path is genuinely absent from that
    /// revision, or names a tree rather than a blob. Anything that makes `git`
    /// itself fail — an unresolvable revision or a damaged object store — is an
    /// error, because `git cat-file blob` reports those with the same non-zero
    /// exit status as a missing path: the previous implementation mapped every
    /// failure to `Ok(None)`, so a corrupt repository was indistinguishable
    /// from a file that had been deleted. `git ls-tree` separates the two.
    pub fn blob(&self, revision: &str, path: &str) -> Result<Option<Vec<u8>>> {
        let entry = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["--literal-pathspecs", "ls-tree", revision, "--"])
            .arg(path)
            .output()
            .with_context(|| format!("run git ls-tree {revision} -- {path}"))?;
        if !entry.status.success() {
            bail!(
                "git ls-tree {revision} -- {path} failed: {}",
                String::from_utf8_lossy(&entry.stderr).trim()
            );
        }
        // "100644 blob <oid>\t<path>"; empty output means the path is absent.
        let listing = String::from_utf8_lossy(&entry.stdout);
        if listing.split_whitespace().nth(1) != Some("blob") {
            return Ok(None);
        }

        let spec = format!("{revision}:{path}");
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["cat-file", "blob", &spec])
            .output()
            .with_context(|| format!("run git cat-file blob {spec}"))?;
        if !output.status.success() {
            bail!(
                "git cat-file blob {spec} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(Some(output.stdout))
    }

    fn git_text(&self, args: &[&str]) -> Result<String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .output()
            .with_context(|| format!("run git {}", args.join(" ")))?;
        if !output.status.success() {
            bail!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        String::from_utf8(output.stdout).context("git output is not UTF-8")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// A repository with one committed file, plus a helper for running git in
    /// it. `src/lib.rs` and `src/sub/deep.rs` are committed; nothing else is.
    fn repo_with_sources() -> (TempDir, GitRepo) {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "errwise@example.invalid"]);
        run(&["config", "user.name", "Errwise Test"]);
        std::fs::create_dir_all(dir.path().join("src/sub")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        std::fs::write(dir.path().join("src/sub/deep.rs"), "pub fn g() {}\n").unwrap();
        run(&["add", "src"]);
        run(&["commit", "-q", "-m", "initial"]);
        let repo = GitRepo::discover(dir.path()).unwrap();
        (dir, repo)
    }

    #[test]
    fn discovers_a_repository() {
        let (dir, repo) = repo_with_sources();
        // git reports the resolved path (e.g. /private/var on macOS, an
        // extended-length path on Windows), so compare canonical forms.
        assert_eq!(
            repo.root().canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
        assert_eq!(repo.head().unwrap().len(), 40);
        assert_eq!(
            repo.tracked_files().unwrap(),
            vec!["src/lib.rs", "src/sub/deep.rs"]
        );
    }

    #[test]
    fn blob_reads_a_committed_file() {
        let (_dir, repo) = repo_with_sources();
        let head = repo.head().unwrap();
        assert_eq!(
            repo.blob(&head, "src/lib.rs").unwrap(),
            Some(b"pub fn f() {}\n".to_vec())
        );
        assert_eq!(
            repo.blob(&head, "src/sub/deep.rs").unwrap(),
            Some(b"pub fn g() {}\n".to_vec())
        );
    }

    #[test]
    fn blob_returns_none_for_a_missing_path() {
        let (_dir, repo) = repo_with_sources();
        let head = repo.head().unwrap();
        // Absent from the revision: a file that only exists on disk, one that
        // never existed, and a directory entry (a tree, not a blob).
        std::fs::write(repo.root().join("untracked.txt"), "x\n").unwrap();
        assert_eq!(repo.blob(&head, "untracked.txt").unwrap(), None);
        assert_eq!(repo.blob(&head, "src/nope.rs").unwrap(), None);
        assert_eq!(repo.blob(&head, "src").unwrap(), None);
    }

    #[test]
    fn blob_rejects_an_unresolvable_revision() {
        let (_dir, repo) = repo_with_sources();
        // Not `Ok(None)`: an invalid revision must surface as an error so a
        // broken run cannot be mistaken for a repository full of missing files.
        let error = repo.blob("deadbeefdeadbeef", "src/lib.rs").unwrap_err();
        assert!(
            error.to_string().contains("ls-tree"),
            "unexpected error: {error}"
        );
    }
}
