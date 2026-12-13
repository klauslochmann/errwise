//! `--verify-with-tests`: a model writes a test per finding and runs it.
//!
//! The counter-check argues from the code; this pass asks the code itself. For
//! every finding the counter-check did not refute, one agent turn gets the
//! read-only inspectors on the project, a file writer and a shell — both rooted
//! in a scratch directory of its own under `<output>/verify/` — and reports
//! whether its test reproduced the defect.
//!
//! **This runs commands the model chose, as the user who started errwise.**
//! The scratch directory is where the tools start, not a boundary: `shell` is a
//! real shell, and nothing stops a command from leaving the directory, reading
//! a secret or reaching the network. Errwise builds no isolation of its own;
//! the command line demands `--unsafe` beside `--verify-with-tests`, and the
//! documentation says to run it inside a container.
//!
//! What errwise does hold the model to is the verdict. A test asserts the
//! correct behaviour, so it exits non-zero while the defect is present. Before
//! a `reproduced` or `not_reproduced` is accepted, errwise runs the submitted
//! command once more and refuses the verdict when the exit status contradicts
//! it; the refusal comes back as the tool's result, with the output, so the
//! model can fix its test. The status and the output of that run are recorded
//! with the verdict.
//!
//! A verification is informational. It never changes whether a finding
//! blocks: a reproduction is evidence for a human to look at.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thegan::tools::ToolRegistry;

use super::agent::{ExtraTool, Submit};
use super::refute::LiveLog;
use crate::model::{ScoredFinding, ScoredReport, Verification};
use crate::providers::{ReviewProvider, VERIFY_SCHEMA};

/// Findings verified per run unless the caller asks for a different count.
/// Each one is a long turn that writes and runs code, so the default is lower
/// than the counter-check's.
pub const DEFAULT_VERIFY_MAX: usize = 20;
/// Rounds one verification may spend. Writing a test, running it, reading the
/// failure and fixing the test takes more rounds than reading code does.
pub const DEFAULT_VERIFY_STEPS: usize = 60;
/// Verifications in flight at once. Each has its own directory, but tests can
/// still compete for a port or a lock, so fewer run side by side than
/// counter-checks do.
pub const DEFAULT_VERIFY_PARALLEL: usize = 2;

/// How much of a command's output a verdict keeps, and a refusal shows.
const OUTPUT_TAIL_BYTES: usize = 4000;

/// The marker errwise appends to its own run of the submitted command, so the
/// exit status survives the shell tool's text-only result.
const EXIT_MARKER: &str = "__errwise_exit=";

/// The tool names the turn offers besides the inspectors. Not `bash` and
/// `write`: those are Thegan's built-in names, and a built-in the filter lets
/// through would be advertised twice.
const SHELL_TOOL: &str = "shell";
const WRITE_TOOL: &str = "write_file";

#[derive(Debug, Clone)]
pub struct VerifyOptions {
    /// Off unless the command line asked for it, with `--unsafe`.
    pub enabled: bool,
    pub max: usize,
    pub steps: usize,
    pub parallel: usize,
}

impl Default for VerifyOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            max: DEFAULT_VERIFY_MAX,
            steps: DEFAULT_VERIFY_STEPS,
            parallel: DEFAULT_VERIFY_PARALLEL,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationSummary {
    /// `tests` when the pass ran, `off` otherwise.
    pub mode: String,
    pub model: String,
    pub candidates: usize,
    pub reproduced: usize,
    pub not_reproduced: usize,
    pub inconclusive: usize,
    /// Verifications that ended without an accepted verdict: a provider error,
    /// an exhausted round budget, or no submission.
    pub errors: usize,
    pub calls: usize,
    /// Findings `--verify-max` left unverified.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped: usize,
    pub usage: Vec<Value>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl VerificationSummary {
    fn off(model: &str) -> Self {
        Self {
            mode: "off".into(),
            model: model.into(),
            candidates: 0,
            reproduced: 0,
            not_reproduced: 0,
            inconclusive: 0,
            errors: 0,
            calls: 0,
            skipped: 0,
            usage: Vec::new(),
        }
    }

    /// True when the pass did not run, so `run.json` can leave it out.
    pub fn is_off(&self) -> bool {
        self.mode == "off"
    }
}

impl Default for VerificationSummary {
    fn default() -> Self {
        Self::off("")
    }
}

/// Write and run a test for every finding the counter-check did not refute, up
/// to `options.max`, and record the verdict on each.
pub async fn verify_findings(
    report: &mut ScoredReport,
    options: &VerifyOptions,
    repo_root: &Path,
    provider: &dyn ReviewProvider,
    output: &Path,
) -> Result<VerificationSummary> {
    let model = provider.model().to_string();
    // An earlier run's tests and log are this tool's own artefacts; a run that
    // reuses the output directory must not leave them beside its own, whether
    // or not it verifies.
    let verify_root = output.join("verify");
    if verify_root.is_dir() {
        std::fs::remove_dir_all(&verify_root)
            .with_context(|| format!("remove stale {}", verify_root.display()))?;
    }
    let log_path = output.join("verification.jsonl");
    if log_path.is_file() {
        std::fs::remove_file(&log_path)
            .with_context(|| format!("remove stale {}", log_path.display()))?;
    }
    if !options.enabled {
        return Ok(VerificationSummary::off(&model));
    }

    // A refuted finding is probably not a defect; a test for it is money spent
    // on the answer the counter-check already gave.
    let mut candidates: Vec<usize> = report
        .findings
        .iter()
        .enumerate()
        .filter(|(_, finding)| {
            !finding
                .refutation
                .as_ref()
                .is_some_and(|refutation| refutation.refuted())
        })
        .map(|(index, _)| index)
        .collect();
    let skipped = candidates.len().saturating_sub(options.max);
    candidates.truncate(options.max);
    if skipped > 0 {
        eprintln!(
            "errwise: warning: --verify-max {} left {skipped} finding(s) without a test",
            options.max
        );
    }
    let mut summary = VerificationSummary {
        mode: "tests".into(),
        model: model.clone(),
        candidates: candidates.len(),
        skipped,
        ..VerificationSummary::off(&model)
    };
    if candidates.is_empty() {
        return Ok(summary);
    }
    eprintln!(
        "errwise: verify: writing and running tests for {} finding(s); the model runs shell \
         commands as your user",
        candidates.len()
    );

    std::fs::create_dir_all(&verify_root)
        .with_context(|| format!("create {}", verify_root.display()))?;
    // Absolute, because the model is told where to write and from where to
    // import the project, and a relative path means nothing to it.
    let verify_root = verify_root
        .canonicalize()
        .with_context(|| format!("resolve {}", verify_root.display()))?;
    let repo_root = repo_root
        .canonicalize()
        .with_context(|| format!("resolve {}", repo_root.display()))?;

    let mut log = LiveLog::create(&log_path)?;
    let started = Instant::now();
    log.append(&json!({
        "record": "start",
        "model": model.clone(),
        "candidates": summary.candidates,
        "skipped": skipped,
    }))?;

    let mut items: Vec<(usize, usize, ScoredFinding, PathBuf)> = Vec::new();
    for (position, index) in candidates.into_iter().enumerate() {
        let directory = verify_root.join(format!("{:02}", position + 1));
        std::fs::create_dir_all(&directory)
            .with_context(|| format!("create {}", directory.display()))?;
        items.push((position, index, report.findings[index].clone(), directory));
    }

    let total = items.len();
    let repo_root = &repo_root;
    let mut outcomes: Vec<(usize, Outcome, u128)> =
        futures_util::stream::iter(items.iter().enumerate())
            .map(|(slot, (position, _, finding, directory))| async move {
                let candidate_started = Instant::now();
                eprintln!(
                    "errwise: verify {}/{total}: {}:{}",
                    position + 1,
                    finding.path,
                    finding.line_start
                );
                let outcome =
                    verify_one(finding, repo_root, directory, provider, options.steps).await;
                (slot, outcome, candidate_started.elapsed().as_millis())
            })
            .buffer_unordered(options.parallel.max(1))
            .collect()
            .await;
    outcomes.sort_by_key(|(slot, _, _)| *slot);

    for (slot, outcome, duration_ms) in outcomes {
        let (position, index, finding, directory) = &items[slot];
        summary.calls += outcome.calls;
        summary.usage.extend(outcome.usage.iter().cloned());
        match outcome.verdict.as_str() {
            "reproduced" => summary.reproduced += 1,
            "not_reproduced" => summary.not_reproduced += 1,
            "inconclusive" => summary.inconclusive += 1,
            _ => summary.errors += 1,
        }
        let verification = Verification {
            verdict: outcome.verdict,
            reason: outcome.reason,
            directory: directory.display().to_string(),
            test_files: outcome.test_files,
            command: outcome.command,
            exit_code: outcome.exit_code,
            output: outcome.output,
            model: model.clone(),
            usage: outcome.usage.last().cloned(),
        };
        log.append(&json!({
            "record": "candidate",
            "index": position + 1,
            "fingerprint": finding.fingerprint,
            "path": finding.path,
            "line_start": finding.line_start,
            "line_end": finding.line_end,
            "verdict": verification.verdict,
            "reason": verification.reason,
            "directory": verification.directory,
            "test_files": verification.test_files,
            "command": verification.command,
            "exit_code": verification.exit_code,
            "calls": outcome.calls,
            "duration_ms": duration_ms,
            "usage": outcome.usage,
        }))?;
        report.findings[*index].verification = Some(verification);
    }

    log.append(&json!({
        "record": "summary",
        "candidates": summary.candidates,
        "reproduced": summary.reproduced,
        "not_reproduced": summary.not_reproduced,
        "inconclusive": summary.inconclusive,
        "errors": summary.errors,
        "calls": summary.calls,
        "duration_ms": started.elapsed().as_millis(),
    }))?;
    Ok(summary)
}

/// What one verification produced.
struct Outcome {
    verdict: String,
    reason: String,
    test_files: Vec<String>,
    command: String,
    exit_code: Option<i32>,
    output: String,
    calls: usize,
    usage: Vec<Value>,
}

impl Outcome {
    fn failure(reason: String, calls: usize, usage: Vec<Value>) -> Self {
        Self {
            verdict: "error".into(),
            reason,
            test_files: Vec::new(),
            command: String::new(),
            exit_code: None,
            output: String::new(),
            calls,
            usage,
        }
    }
}

/// errwise's own run of a submitted command.
#[derive(Clone)]
struct Rerun {
    exit_code: Option<i32>,
    output: String,
}

/// One turn: inspect the project, write a test into `directory`, run it, and
/// submit a verdict errwise checks by running the command once more.
async fn verify_one(
    finding: &ScoredFinding,
    repo_root: &Path,
    directory: &Path,
    provider: &dyn ReviewProvider,
    steps: usize,
) -> Outcome {
    let contract = match crate::providers::verification_contract() {
        Ok(contract) => contract,
        Err(error) => {
            return Outcome::failure(
                format!("verification contract is unavailable: {error:#}"),
                0,
                Vec::new(),
            )
        }
    };
    let spec = json!({
        "type": "function",
        "function": {
            "name": contract.tool_name,
            "description": contract.description,
            "parameters": contract.parameters,
        }
    });

    let shell = Arc::new(Shell::new(directory));
    let commands_run = Arc::new(AtomicUsize::new(0));
    let rerun: Arc<Mutex<Option<Rerun>>> = Arc::new(Mutex::new(None));

    let extra_tools = vec![
        ExtraTool {
            name: SHELL_TOOL,
            spec: json!({
                "type": "function",
                "function": {
                    "name": SHELL_TOOL,
                    "description": format!(
                        "Run a shell command with `sh -c` in the scratch directory {} and return \
                         combined stdout and stderr. A command that runs too long is killed.",
                        directory.display()
                    ),
                    "parameters": {
                        "type": "object",
                        "properties": { "command": { "type": "string" } },
                        "required": ["command"]
                    }
                }
            }),
            handler: {
                let shell = shell.clone();
                let commands_run = commands_run.clone();
                Arc::new(move |args: &Value| {
                    let Some(command) = args.get("command").and_then(Value::as_str) else {
                        return "error: missing 'command'".to_string();
                    };
                    commands_run.fetch_add(1, Ordering::Relaxed);
                    shell.run(command)
                })
            },
        },
        ExtraTool {
            name: WRITE_TOOL,
            spec: json!({
                "type": "function",
                "function": {
                    "name": WRITE_TOOL,
                    "description": format!(
                        "Write text to a file in the scratch directory {}, creating or \
                         overwriting it and any missing parent directories. The path is \
                         relative to the scratch directory.",
                        directory.display()
                    ),
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "path": { "type": "string" },
                            "content": { "type": "string" }
                        },
                        "required": ["path", "content"]
                    }
                }
            }),
            handler: {
                let directory = directory.to_path_buf();
                Arc::new(move |args: &Value| write_file(&directory, args))
            },
        },
    ];

    let submit: Submit = {
        let shell = shell.clone();
        let commands_run = commands_run.clone();
        let rerun = rerun.clone();
        let directory = directory.to_path_buf();
        let tool_name = contract.tool_name;
        Arc::new(move |args: &Value| {
            let submission = parse_submission(args).map_err(|message| {
                format!("rejected: {message}. Fix it and call {tool_name} again.")
            })?;
            if submission.verdict == "inconclusive" {
                *rerun.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return Ok(accepted_line());
            }
            check_decisive(
                &submission,
                &directory,
                commands_run.load(Ordering::Relaxed),
            )
            .map_err(|message| format!("rejected: {message} Then call {tool_name} again."))?;
            let result = shell.run_checked(&submission.command);
            if let Some(message) = contradiction(&submission.verdict, &result) {
                return Err(format!(
                    "rejected: {message} Fix the test or the verdict, then call {tool_name} \
                     again.\n\nOutput of errwise's run:\n{}",
                    result.output
                ));
            }
            *rerun.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            Ok(accepted_line())
        })
    };

    let user_prompt = verification_prompt(finding, repo_root, directory);
    let turn = match super::agent::run_turn(super::agent::TurnRequest {
        provider,
        system_prompt: contract.system_prompt,
        user_prompt: &user_prompt,
        root: Some(repo_root),
        files: None,
        tool_name: contract.tool_name,
        spec,
        submit,
        max_steps: steps,
        // The gate that matters here is that a command ran, which the
        // submission checks itself; a test can be written from the finding's
        // own evidence without a `read`.
        require_inspection: false,
        trace: Some(&directory.join("trace.jsonl")),
        extra_tools,
    })
    .await
    {
        Ok(turn) => turn,
        Err(error) => {
            return Outcome::failure(format!("verification call failed: {error}"), 0, Vec::new())
        }
    };

    let calls = turn
        .usage
        .first()
        .and_then(|usage| usage["calls"].as_u64())
        .unwrap_or(0) as usize;
    let Some(arguments) = turn.accepted else {
        let reason = match (turn.error, turn.last_errors.first()) {
            (Some(error), _) => error,
            (None, Some(refusal)) => format!("no verdict was accepted; last refusal: {refusal}"),
            (None, None) => format!("the model never called {}", contract.tool_name),
        };
        return Outcome::failure(reason, calls, turn.usage);
    };
    let submission = match parse_submission(&arguments) {
        Ok(submission) => submission,
        Err(message) => return Outcome::failure(message, calls, turn.usage),
    };
    let rerun = rerun.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Outcome {
        verdict: submission.verdict,
        reason: submission.reason,
        test_files: submission.test_files,
        command: submission.command,
        exit_code: rerun.as_ref().and_then(|rerun| rerun.exit_code),
        output: rerun.map(|rerun| rerun.output).unwrap_or_default(),
        calls,
        usage: turn.usage,
    }
}

fn accepted_line() -> String {
    "accepted: the verdict is recorded. Reply with one short line and stop.".to_string()
}

#[derive(Debug)]
struct Submission {
    verdict: String,
    reason: String,
    test_files: Vec<String>,
    command: String,
}

fn parse_submission(arguments: &Value) -> std::result::Result<Submission, String> {
    let errors = crate::validate::schema_violations(VERIFY_SCHEMA, arguments)
        .map_err(|error| format!("verification schema is unavailable: {error:#}"))?;
    if !errors.is_empty() {
        return Err(format!(
            "the verdict does not match the schema: {}",
            errors.join("; ")
        ));
    }
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let reason = text("reason");
    if reason.is_empty() {
        return Err("the reason is empty".into());
    }
    Ok(Submission {
        verdict: text("verdict"),
        reason,
        test_files: arguments
            .get("test_files")
            .and_then(Value::as_array)
            .map(|files| {
                files
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        command: text("command"),
    })
}

/// What a `reproduced` or `not_reproduced` needs before errwise runs it: a
/// command that ran during the turn, a command to run, and test files that
/// exist in the scratch directory.
fn check_decisive(
    submission: &Submission,
    directory: &Path,
    commands_run: usize,
) -> std::result::Result<(), String> {
    if commands_run == 0 {
        return Err(format!(
            "no command has run yet. Run your test with `{SHELL_TOOL}` and read its output first."
        ));
    }
    if submission.command.is_empty() {
        return Err("the command is empty. Name the command that runs the test.".into());
    }
    if submission.test_files.is_empty() {
        return Err("no test file is named. List the files you wrote for the test.".into());
    }
    let missing: Vec<&str> = submission
        .test_files
        .iter()
        .filter(|file| {
            resolve_in(directory, file)
                .map(|path| !path.is_file())
                .unwrap_or(true)
        })
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "these test files are not files in the scratch directory {}: {}.",
            directory.display(),
            missing.join(", ")
        ));
    }
    Ok(())
}

/// Why the exit status of errwise's run contradicts the verdict, if it does.
fn contradiction(verdict: &str, rerun: &Rerun) -> Option<String> {
    match (verdict, rerun.exit_code) {
        (_, None) => Some(
            "the command did not finish with an exit status; it was probably killed after the \
             timeout. Bound the test so it gives up and exits on its own."
                .into(),
        ),
        ("reproduced", Some(0)) => Some(
            "the verdict is reproduced, but the command exited 0. A test exits non-zero while \
             the defect is present."
                .into(),
        ),
        ("not_reproduced", Some(code)) if code != 0 => Some(format!(
            "the verdict is not_reproduced, but the command exited {code}. A test exits 0 when \
             the code behaves correctly."
        )),
        _ => None,
    }
}

/// A shell whose commands start in one directory, on Thegan's `bash`: its
/// timeout, its process-group kill and its output cap.
struct Shell {
    directory: PathBuf,
    registry: ToolRegistry,
}

impl Shell {
    fn new(directory: &Path) -> Self {
        Self {
            directory: directory.to_path_buf(),
            registry: ToolRegistry::new(std::env::temp_dir())
                .with_filter(vec!["bash".into()], Vec::new()),
        }
    }

    /// Run `command` from the directory and return what the model sees.
    fn run(&self, command: &str) -> String {
        let script = format!(
            "cd {} || exit 97\n{command}",
            shell_quote(&self.directory.display().to_string())
        );
        let cancel = AtomicBool::new(false);
        self.registry
            .call("bash", &json!({ "command": script }).to_string(), &cancel)
    }

    /// Run `command` and recover its exit status from a marker printed after
    /// it. The command runs in a subshell, so an `exit` in it cannot skip the
    /// marker; a command that is killed leaves no marker, and no status.
    fn run_checked(&self, command: &str) -> Rerun {
        let text = self.run(&format!(
            "( {command}\n) 2>&1\nprintf '\\n{EXIT_MARKER}%s\\n' \"$?\""
        ));
        let (output, exit_code) = match text.rfind(EXIT_MARKER) {
            Some(at) => {
                let code = text[at + EXIT_MARKER.len()..]
                    .lines()
                    .next()
                    .and_then(|line| line.trim().parse::<i32>().ok());
                (text[..at].trim_end().to_string(), code)
            }
            None => (text.trim_end().to_string(), None),
        };
        Rerun {
            exit_code,
            output: tail(&output, OUTPUT_TAIL_BYTES),
        }
    }
}

/// `write_file`: a file under the scratch directory, and nowhere else. The
/// shell can still write anywhere; this only keeps the tool that is meant for
/// the test from being the one that touches the project.
fn write_file(directory: &Path, args: &Value) -> String {
    let Some(path) = args.get("path").and_then(Value::as_str) else {
        return "error: missing 'path'".into();
    };
    let Some(content) = args.get("content").and_then(Value::as_str) else {
        return "error: missing 'content'".into();
    };
    let Some(target) = resolve_in(directory, path) else {
        return format!(
            "error: {path} is outside the scratch directory {}. Write the test there; copy the \
             project into it if the test must live inside the project.",
            directory.display()
        );
    };
    if let Some(parent) = target.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            return format!("error: cannot create {}: {error}", parent.display());
        }
    }
    match std::fs::write(&target, content) {
        Ok(()) => format!("wrote {} bytes to {}", content.len(), target.display()),
        Err(error) => format!("error: cannot write {}: {error}", target.display()),
    }
}

/// `path` inside `directory`, lexically: relative paths are joined, absolute
/// ones must already be under it, and a `..` is refused rather than resolved.
fn resolve_in(directory: &Path, path: &str) -> Option<PathBuf> {
    let path = Path::new(path);
    let relative = if path.is_absolute() {
        path.strip_prefix(directory).ok()?
    } else {
        path
    };
    if relative.as_os_str().is_empty() {
        return None;
    }
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    Some(directory.join(relative))
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The last `max` bytes of `text`, cut at a character boundary.
fn tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

fn verification_prompt(finding: &ScoredFinding, repo_root: &Path, directory: &Path) -> String {
    let mut prompt = String::from("Write and run a test that tries to reproduce this finding.\n\n");
    prompt.push_str(&format!(
        "  path: {}:{}-{}\n",
        finding.path, finding.line_start, finding.line_end
    ));
    if let Some(pattern) = finding.pattern_id {
        prompt.push_str(&format!("  pattern: {} ({})\n", pattern, pattern.title()));
    }
    prompt.push_str(&format!("  message: {}\n", finding.message));
    if !finding.evidence.is_empty() {
        prompt.push_str("  evidence:\n");
        for item in &finding.evidence {
            prompt.push_str(&format!("    {}:{} {}\n", item.path, item.line, item.quote));
        }
    }
    if let Some(refutation) = &finding.refutation {
        prompt.push_str(&format!(
            "  counter-check: {} — {}\n",
            refutation.verdict, refutation.reason
        ));
    }
    prompt.push_str(&format!(
        "\nThe project is at {}. Your scratch directory is {}; write the test there, and do not \
         change the project.\n",
        repo_root.display(),
        directory.display()
    ));
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submission(verdict: &str, files: &[&str], command: &str) -> Submission {
        Submission {
            verdict: verdict.into(),
            reason: "because".into(),
            test_files: files.iter().map(|file| file.to_string()).collect(),
            command: command.into(),
        }
    }

    #[test]
    fn a_path_must_stay_in_the_scratch_directory() {
        let dir = Path::new("/tmp/errwise-verify/01");
        assert_eq!(resolve_in(dir, "test.js"), Some(dir.join("test.js")));
        assert_eq!(
            resolve_in(dir, "./sub/test.js"),
            Some(dir.join("./sub/test.js"))
        );
        assert_eq!(
            resolve_in(dir, "/tmp/errwise-verify/01/a.js"),
            Some(dir.join("a.js"))
        );
        assert_eq!(resolve_in(dir, "../02/test.js"), None);
        assert_eq!(resolve_in(dir, "sub/../../x"), None);
        assert_eq!(resolve_in(dir, "/etc/passwd"), None);
        assert_eq!(resolve_in(dir, ""), None);
    }

    #[test]
    fn write_file_writes_inside_and_refuses_outside() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let ok = write_file(&root, &json!({"path": "a/b.txt", "content": "hi"}));
        assert!(ok.starts_with("wrote 2 bytes"), "{ok}");
        assert_eq!(std::fs::read_to_string(root.join("a/b.txt")).unwrap(), "hi");
        let refused = write_file(&root, &json!({"path": "../escape.txt", "content": "x"}));
        assert!(refused.starts_with("error:"), "{refused}");
        assert!(!root.parent().unwrap().join("escape.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_shell_starts_in_the_scratch_directory_and_reports_the_exit_status() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let shell = Shell::new(&root);
        assert_eq!(shell.run("pwd").trim(), root.display().to_string());

        let failed = shell.run_checked("echo broken; exit 3");
        assert_eq!(failed.exit_code, Some(3));
        assert_eq!(failed.output.trim(), "broken");

        // stderr is kept: it is where a failed assertion says why, and the
        // shell tool would otherwise append it after the exit marker.
        let asserted = shell.run_checked("echo out; echo 'AssertionError: why' >&2; exit 1");
        assert_eq!(asserted.exit_code, Some(1));
        assert!(
            asserted.output.contains("AssertionError: why"),
            "{}",
            asserted.output
        );

        let passed = shell.run_checked("true");
        assert_eq!(passed.exit_code, Some(0));
    }

    #[test]
    fn an_exit_status_that_contradicts_the_verdict_is_refused() {
        let run = |code| Rerun {
            exit_code: code,
            output: String::new(),
        };
        assert!(contradiction("reproduced", &run(Some(1))).is_none());
        assert!(contradiction("reproduced", &run(Some(0))).is_some());
        assert!(contradiction("not_reproduced", &run(Some(0))).is_none());
        assert!(contradiction("not_reproduced", &run(Some(2))).is_some());
        assert!(contradiction("reproduced", &run(None)).is_some());
    }

    #[test]
    fn a_decisive_verdict_needs_a_run_a_command_and_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("t.js"), "x").unwrap();
        let good = submission("reproduced", &["t.js"], "node t.js");
        assert!(check_decisive(&good, &root, 1).is_ok());
        assert!(check_decisive(&good, &root, 0)
            .unwrap_err()
            .contains("no command has run"));
        let missing = submission("reproduced", &["nope.js"], "node nope.js");
        assert!(check_decisive(&missing, &root, 1)
            .unwrap_err()
            .contains("nope.js"));
        let no_command = submission("reproduced", &["t.js"], "");
        assert!(check_decisive(&no_command, &root, 1).is_err());
        let outside = submission("reproduced", &["../t.js"], "node t.js");
        assert!(check_decisive(&outside, &root, 1).is_err());
    }

    #[test]
    fn the_submission_follows_the_schema() {
        let ok = parse_submission(&json!({
            "verdict": "inconclusive",
            "reason": "needs a database",
            "test_files": [],
            "command": ""
        }))
        .unwrap();
        assert_eq!(ok.verdict, "inconclusive");
        assert!(parse_submission(
            &json!({"verdict": "maybe", "reason": "x", "test_files": [], "command": ""})
        )
        .is_err());
        assert!(parse_submission(
            &json!({"verdict": "reproduced", "reason": "  ", "test_files": [], "command": ""})
        )
        .is_err());
    }

    #[test]
    fn the_output_tail_keeps_the_end() {
        assert_eq!(tail("abc", 10), "abc");
        assert_eq!(tail("abcdef", 3), "…def");
        // A multi-byte character at the cut is not split.
        assert_eq!(tail("aéb", 2), "…b");
    }
}
