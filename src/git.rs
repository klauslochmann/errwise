use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

/// The deadline for one `git` invocation.
///
/// A review runs a handful of git commands. A hung one — a lock held by another
/// process, a network mount that stopped answering, a filter or smudge driver
/// waiting on input — would otherwise block the whole run forever, because
/// `std::process::Command::output` waits without a bound. The value is generous:
/// a real `git diff` over a large repository on a slow disk takes seconds, not
/// minutes.
const GIT_TIMEOUT: Duration = Duration::from_secs(120);

/// How often the wait checks whether the child has exited.
const GIT_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// A `git` command rooted at `root`, before it is run.
fn git(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(root).args(args);
    command
}

/// Run a prepared `git` command with a bounded wait, killing it on timeout.
///
/// `Command::output` blocks until the child exits, with no bound and no way out;
/// this polls `try_wait` against [`GIT_TIMEOUT`] instead. `stdin` is null so a
/// git subcommand that decides to prompt — an askpass hook, a credential helper
/// — fails fast rather than waiting for a terminal that will never answer.
///
/// The pipes are drained on their own threads. Polling `try_wait` while a child
/// writes to an unread pipe would deadlock the moment the output passes the pipe
/// buffer — a `git diff` on a large pull request is well past that — and the
/// false "timeout" would fail a review that was working. Reading concurrently
/// keeps `try_wait` honest: it only reports "still running" for a child that is
/// genuinely still working.
fn git_output(command: Command, what: &str) -> Result<std::process::Output> {
    git_output_with_timeout(command, what, GIT_TIMEOUT)
}

fn git_output_with_timeout(
    mut command: Command,
    what: &str,
    timeout: Duration,
) -> Result<std::process::Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().with_context(|| format!("run {what}"))?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    // Each reader reports through a channel rather than a join handle, so the
    // wait for it can have a deadline too.
    let (out_sender, out_receiver) = std::sync::mpsc::channel();
    let (err_sender, err_receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = out_sender.send(drain(stdout));
    });
    std::thread::spawn(move || {
        let _ = err_sender.send(drain(stderr));
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                // The cleanup the timeout path does, on this path too: a child
                // that cannot be waited on is still a running process.
                stop(&mut child);
                return Err(error).with_context(|| format!("wait for {what}"));
            }
        }
        if Instant::now() >= deadline {
            stop(&mut child);
            // The reader threads are deliberately not waited for. A killed
            // child may still have a descendant holding the write end of the
            // pipe open (a hung filter or diff driver), and waiting would block
            // on exactly the hang this deadline exists to escape. They end on
            // their own once the last writer closes.
            bail!(
                "{what} did not finish within {}s and was killed",
                timeout.as_secs()
            );
        }
        std::thread::sleep(GIT_POLL_INTERVAL);
    };

    // The child has exited, but a descendant it left behind can keep the
    // pipes open. The deadline covers the rest of the output as well.
    let remaining = |deadline: Instant| deadline.saturating_duration_since(Instant::now());
    let unfinished = || {
        anyhow::anyhow!(
            "{what} exited, but its output was still open after {}s (a process it started \
             holds the pipe)",
            timeout.as_secs()
        )
    };
    let stdout = out_receiver
        .recv_timeout(remaining(deadline))
        .map_err(|_| unfinished())?
        .with_context(|| format!("read the output of {what}"))?;
    let stderr = err_receiver
        .recv_timeout(remaining(deadline))
        .map_err(|_| unfinished())?
        .with_context(|| format!("read the error output of {what}"))?;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// How long a killed child is given to be reaped. A process stuck in
/// uninterruptible I/O (a hung network mount) does not die on SIGKILL until the
/// I/O returns, and an unbounded `wait` would hang the run on it anyway.
const GIT_REAP_GRACE: Duration = Duration::from_secs(5);

/// Kill the child and reap it, waiting at most [`GIT_REAP_GRACE`]. A child that
/// outlives the grace is left to the operating system rather than waited for.
fn stop(child: &mut std::process::Child) {
    let _ = child.kill();
    let until = Instant::now() + GIT_REAP_GRACE;
    while Instant::now() < until {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => std::thread::sleep(GIT_POLL_INTERVAL),
        }
    }
}

/// Read a child pipe to the end. A read error is returned, not swallowed: the
/// child can exit successfully while its output was cut short, and the bytes
/// read so far are not the whole diff or file list.
fn drain(mut pipe: impl std::io::Read) -> std::io::Result<Vec<u8>> {
    let mut buffer = Vec::new();
    pipe.read_to_end(&mut buffer)?;
    Ok(buffer)
}

/// A path git reported, as a string. Errwise names files by `String`, so a path
/// that is not UTF-8 cannot be carried without changing it; changing it would
/// name a different file, so it is an error instead.
fn utf8_path(bytes: &[u8]) -> Result<String> {
    String::from_utf8(bytes.to_vec()).map_err(|_| {
        anyhow::anyhow!(
            "git reported a path that is not UTF-8, which errwise cannot name: {}",
            String::from_utf8_lossy(bytes)
        )
    })
}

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
        let output = git_output(
            git(start, &["rev-parse", "--show-toplevel"]),
            "git rev-parse --show-toplevel",
        )?;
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

    /// `HEAD`'s commit, or `None` for a repository with no commit yet. Any
    /// other git failure is an error.
    pub fn head_commit(&self) -> Result<Option<String>> {
        let output = git_output(
            git(&self.root, &["rev-parse", "--verify", "--quiet", "HEAD"]),
            "git rev-parse --verify HEAD",
        )?;
        if output.status.success() {
            return Ok(Some(
                String::from_utf8(output.stdout)
                    .context("git HEAD is not UTF-8")?
                    .trim()
                    .to_string(),
            ));
        }
        // `--quiet` makes an unborn HEAD exit 1 with nothing on stderr; a
        // broken repository exits 128 and says why.
        if output.status.code() == Some(1) && output.stderr.is_empty() {
            return Ok(None);
        }
        bail!(
            "git rev-parse --verify HEAD failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }

    pub fn head(&self) -> Result<String> {
        Ok(self.git_text(&["rev-parse", "HEAD"])?.trim().to_string())
    }

    /// Tracked files whose work-tree content differs from `HEAD`: staged or
    /// unstaged edits and deletions. Untracked files are not listed.
    pub fn dirty_files(&self) -> Result<Vec<String>> {
        let text = self.git_text(&["diff", "--no-ext-diff", "--name-only", "-z", "HEAD", "--"])?;
        let mut files: Vec<String> = text
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_string)
            .collect();
        files.sort();
        Ok(files)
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
        // `-z` keeps paths verbatim and gives a rename its own shape: the
        // counts, an empty path field, then the old and the new path, each
        // NUL-terminated. A renamed file is reported under its new path.
        let text = self.git_text(&[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--numstat",
            "-z",
            "--diff-filter=ACMR",
            base,
            head,
            "--",
        ])?;
        let mut files = Vec::new();
        let mut fields = text.split('\0');
        while let Some(record) = fields.next() {
            if record.is_empty() {
                continue;
            }
            let mut parts = record.splitn(3, '\t');
            let added = parts.next().unwrap_or("0");
            let deleted = parts.next().unwrap_or("0");
            let path = match parts.next() {
                Some("") => {
                    let _old = fields.next();
                    match fields.next() {
                        Some(new) => new,
                        None => continue,
                    }
                }
                Some(path) => path,
                None => continue,
            };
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
        let output = git_output(git(&self.root, &["ls-files", "-z"]), "git ls-files")?;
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
            .map(utf8_path)
            .collect::<Result<_>>()?;
        files.sort();
        Ok(files)
    }

    /// Sizes of every blob in the tree at `revision`, keyed by path.
    ///
    /// One `git ls-tree -r -l` instead of one `git cat-file -s` per file, so a
    /// caller can apply a size guard to a whole reach set without reading the
    /// files. Non-blob entries (submodules, trees) are omitted: an unknown path
    /// is treated as not a readable source file.
    pub fn blob_sizes(&self, revision: &str) -> Result<HashMap<String, u64>> {
        let output = git_output(
            git(&self.root, &["ls-tree", "-r", "-l", "-z", revision]),
            &format!("git ls-tree -r -l {revision}"),
        )?;
        if !output.status.success() {
            bail!(
                "git ls-tree -r -l {revision} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let mut sizes = HashMap::new();
        for record in output.stdout.split(|byte| *byte == 0) {
            if record.is_empty() {
                continue;
            }
            let line = utf8_path(record)?;
            // "<mode> <type> <oid> <size>\t<path>"; a non-blob size is "-".
            let Some((meta, path)) = line.split_once('\t') else {
                continue;
            };
            let mut fields = meta.split_whitespace();
            let _mode = fields.next();
            let kind = fields.next();
            let _oid = fields.next();
            let size = fields.next();
            if kind != Some("blob") {
                continue;
            }
            if let Some(size) = size.and_then(|value| value.parse::<u64>().ok()) {
                sizes.insert(path.to_string(), size);
            }
        }
        Ok(sizes)
    }

    /// The size of one blob at `revision`, without reading it. `None` when the
    /// path is absent or not a blob.
    pub fn blob_size(&self, revision: &str, path: &str) -> Result<Option<u64>> {
        let entry = git_output(
            git(
                &self.root,
                &["--literal-pathspecs", "ls-tree", "-l", revision, "--", path],
            ),
            &format!("git ls-tree -l {revision} -- {path}"),
        )?;
        if !entry.status.success() {
            bail!(
                "git ls-tree -l {revision} -- {path} failed: {}",
                String::from_utf8_lossy(&entry.stderr).trim()
            );
        }
        // "100644 blob <oid> <size>\t<path>"; empty output means it is absent.
        let listing = String::from_utf8_lossy(&entry.stdout);
        let mut fields = listing.split_whitespace();
        if fields.nth(1) != Some("blob") {
            return Ok(None);
        }
        let size = fields.nth(1).unwrap_or_default();
        size.parse().map(Some).with_context(|| {
            format!("git ls-tree -l {revision} -- {path} gave an unreadable size {size:?}")
        })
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
        let entry = git_output(
            git(
                &self.root,
                &["--literal-pathspecs", "ls-tree", revision, "--", path],
            ),
            &format!("git ls-tree {revision} -- {path}"),
        )?;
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
        let output = git_output(
            git(&self.root, &["cat-file", "blob", &spec]),
            &format!("git cat-file blob {spec}"),
        )?;
        if !output.status.success() {
            bail!(
                "git cat-file blob {spec} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(Some(output.stdout))
    }

    fn git_text(&self, args: &[&str]) -> Result<String> {
        let output = git_output(git(&self.root, args), &format!("git {}", args.join(" ")))?;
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
    fn blob_sizes_reports_every_blob_without_reading_it() {
        let (_dir, repo) = repo_with_sources();
        let head = repo.head().unwrap();
        let sizes = repo.blob_sizes(&head).unwrap();
        assert_eq!(
            sizes.get("src/lib.rs"),
            Some(&(b"pub fn f() {}\n".len() as u64))
        );
        assert_eq!(
            sizes.get("src/sub/deep.rs"),
            Some(&(b"pub fn g() {}\n".len() as u64))
        );
        // A directory is a tree, not a blob, and is not listed.
        assert_eq!(sizes.get("src"), None);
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

    /// A command that hangs must be killed at the deadline, not waited on.
    ///
    /// `sleep` is exec'd by the shell, so killing the direct child closes the
    /// pipes and the readers end; the point under test is that the wait itself
    /// is bounded. The sleep is short so a leaked orphan cannot outlive the run
    /// by much.
    #[cfg(unix)]
    #[test]
    fn a_git_command_that_hangs_is_killed_at_the_deadline() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 5"]);
        let started = Instant::now();
        let error = git_output_with_timeout(command, "hanging git", Duration::from_millis(300))
            .unwrap_err();
        assert!(
            error.to_string().contains("did not finish within"),
            "unexpected error: {error}"
        );
        // Far below the 5 s sleep: the child was killed, not waited out.
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the wait was not bounded: {:?}",
            started.elapsed()
        );
    }

    /// Output past the pipe buffer must not be mistaken for a timeout: the
    /// reader threads drain the pipes while `try_wait` polls, so a large diff
    /// comes back whole.
    #[cfg(unix)]
    #[test]
    fn a_large_output_does_not_look_like_a_timeout() {
        // 200 KB, well past a typical 64 KB pipe buffer, so a wait that did not
        // read concurrently would deadlock and hit the deadline.
        let mut command = Command::new("sh");
        command.args(["-c", "yes errwise | head -c 200000"]);
        let output = git_output_with_timeout(command, "large output", Duration::from_secs(30))
            .expect("a child that keeps writing must not be reported as a timeout");
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 200000);
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/git.rs:85.
    ///
    /// The deadline covers only the direct child. When it exits but leaves a
    /// descendant holding stdout open, the `join()` on the reader thread waits
    /// for that descendant, with no deadline at all.
    #[cfg(unix)]
    #[test]
    fn a_descendant_holding_the_pipe_cannot_outlast_the_deadline() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 6 & exit 0"]);
        let started = Instant::now();
        let _ = git_output_with_timeout(command, "test command", Duration::from_secs(1));
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(3),
            "a 1s deadline took {elapsed:?}: the joins waited for the background sleep"
        );
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/git.rs:200.
    ///
    /// `--diff-filter=ACMR` asks for renames, and then every numstat line of a
    /// rename (`old => new`) is skipped, so a renamed and edited file is missing.
    #[test]
    fn a_renamed_and_edited_file_is_a_changed_file() {
        let (dir, repo) = repo_with_sources();
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        // Large enough that git's rename detection (50% similarity) pairs the
        // old and new path after a one-line edit.
        let body: String = (0..20).map(|i| format!("pub fn f{i}() {{}}\n")).collect();
        std::fs::write(dir.path().join("src/big.rs"), &body).unwrap();
        run(&["add", "src"]);
        run(&["commit", "-q", "-m", "add big"]);
        let base = repo.head().unwrap();
        run(&["mv", "src/big.rs", "src/core.rs"]);
        std::fs::write(
            dir.path().join("src/core.rs"),
            format!("{body}pub fn added() {{}}\n"),
        )
        .unwrap();
        run(&["add", "src"]);
        run(&["commit", "-q", "-m", "rename with an edit"]);
        let head = repo.head().unwrap();

        let changed = repo.changed_files(&base, &head).unwrap();
        let paths: Vec<&str> = changed.iter().map(|file| file.path.as_str()).collect();
        assert!(
            paths.contains(&"src/core.rs"),
            "the renamed file is missing from {paths:?}"
        );
    }
}
