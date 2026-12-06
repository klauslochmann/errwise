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

    pub fn blob(&self, revision: &str, path: &str) -> Result<Option<Vec<u8>>> {
        let spec = format!("{revision}:{path}");
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["cat-file", "blob", &spec])
            .output()
            .with_context(|| format!("run git cat-file blob {spec}"))?;
        if !output.status.success() {
            return Ok(None);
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

    #[test]
    fn discovers_a_repository() {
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
        std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        run(&["add", "a.txt"]);
        run(&["commit", "-q", "-m", "initial"]);
        let repo = GitRepo::discover(dir.path()).unwrap();
        // git reports the resolved path (e.g. /private/var on macOS, an
        // extended-length path on Windows), so compare canonical forms.
        assert_eq!(
            repo.root().canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
        assert_eq!(repo.head().unwrap().len(), 40);
        assert_eq!(repo.tracked_files().unwrap(), vec!["a.txt"]);
    }
}
