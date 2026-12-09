use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::baseline::{Baseline, BaselineDiff};
use crate::git::GitRepo;
use crate::model::{Finding, Priority, ReviewInput, ScoredReport};
use crate::policy::Policy;
use crate::providers::{
    ProviderEndpoint, ProviderError, ProviderErrorKind, ReviewProvider, SamplingOptions,
};
use crate::scope::{ReviewProfile, ReviewPrompt, ReviewScope};
use crate::source::{GitSource, Source, WorktreeSource};
use crate::validate::{schema_errors_for, semantic_errors_with_source, DiffScope};

pub mod multi;
pub mod refute;

pub use refute::{RefutationSummary, RefuteMode, RefuteOptions};

/// The review unit, run on Thegan's agent loop. Kept in its own module so the
/// deterministic harness in this file stays readable: only `submit_unit` lives
/// there, everything around it (units, validation, scoring, artifacts) is
/// shared.
pub(crate) mod agent;

/// The read-only inspection tools errwise still owns, for the passes that have
/// not moved to Thegan's loop yet.
pub(crate) mod tools;

/// Model rounds per unit when the caller does not ask for another cap.
pub const DEFAULT_MAX_STEPS: usize = 50;

pub use multi::{
    DedupMode, DedupOptions, MultiReviewOptions, MultiReviewOutcome, MultiReviewer, MultiRunReport,
    RunSummary,
};

/// What a run writes into its output directory.
///
/// `Gate` is a check: its findings artefacts, SARIF included, are what a PR
/// check consumes. `Diagnosis` is a run that is *not* a check — an exploration —
/// and it leaves the SARIF out, so the output cannot be wired into a scanner by
/// accident. The remaining artefacts stay as the record of what the run did.
/// See `docs/rule-lifecycle.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArtefactMode {
    #[default]
    Gate,
    Diagnosis,
}

impl ArtefactMode {
    /// Whether the run writes the SARIF a CI scanner reads.
    pub fn writes_sarif(self) -> bool {
        matches!(self, Self::Gate)
    }
}

#[derive(Debug, Clone)]
pub struct ReviewOptions {
    pub repo: PathBuf,
    pub mode: ReviewMode,
    /// Which prompt/schema/policy profile this run uses. `None` means the
    /// stable default (`error-handling`); `Some` is an explicit user choice.
    pub scope: Option<ReviewScope>,
    /// Optional prompt extension appended after the built-in prompt of the
    /// scope. Used for language-specific or project-specific review rules.
    pub extend_prompt: Option<PathBuf>,
    pub policy_path: Option<PathBuf>,
    pub output_dir: PathBuf,
    /// What this run writes. `Gate` unless the caller says otherwise.
    pub artefacts: ArtefactMode,
    /// The rule file this run applies, when the caller gave one. `None` means
    /// the run reviews with the built-in prompt and the built-in policy only.
    pub rules: Option<crate::rules::LoadedRules>,
    pub baseline_path: Option<PathBuf>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub max_file_bytes: usize,
    pub max_unit_chars: usize,
    pub context_lines: usize,
    pub max_units: usize,
    pub fail_on: Vec<Priority>,
    pub baseline_aware: bool,
    /// How many times an invalid submission is sent back to the model with the
    /// validation errors and the real source lines before the unit fails.
    pub max_repairs: usize,
    /// Sampling and routing controls; recorded so a run can be repeated exactly.
    pub sampling: SamplingOptions,
    /// Hard cap on model rounds per unit. A round is one request, whether it
    /// reads or submits, and it is the primary cost control.
    pub max_steps: usize,
    /// The adversarial counter-check for blocking findings.
    pub refute: RefuteOptions,
}

#[derive(Debug, Clone)]
pub enum ReviewMode {
    Diff { base: String, head: String },
    Repo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunReport {
    pub tool: String,
    pub version: String,
    pub status: String,
    pub mode: String,
    pub provider: String,
    pub model: String,
    pub policy: String,
    pub policy_version: String,
    pub findings: usize,
    pub blocking: bool,
    pub exit_code: i32,
    pub duration_ms: u128,
    pub base: Option<String>,
    pub head: Option<String>,
    pub units: usize,
    pub reviewed_files: usize,
    pub skipped_files: usize,
    pub repair_attempts: usize,
    pub protocol_retries: usize,
    pub warnings: Vec<String>,
    pub usage: Vec<Value>,
    /// The counter-check of blocking findings, when it ran. Omitted when the
    /// pass is off, so `--refute off` keeps the run record byte-identical to one
    /// from before the counter-check existed.
    #[serde(default, skip_serializing_if = "RefutationSummary::is_off")]
    pub refutation: RefutationSummary,
    /// SHA-256 over the canonical raw findings, the effective policy and
    /// scoring-relevant metadata. Identical inputs produce identical values.
    pub input_fingerprint: String,
    /// Everything below is recorded for reproducibility: it does not influence
    /// scoring, but a stability experiment needs to prove that two runs saw the
    /// same input and the same request parameters.
    #[serde(flatten)]
    pub environment: RunEnvironment,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEnvironment {
    /// Model as requested on the command line, before any provider routing.
    pub requested_model: String,
    /// `None` means the request carried no temperature at all and the provider
    /// default applied — which is what the recorded run actually sampled at.
    pub temperature: Option<f64>,
    /// OpenRouter upstream the run was pinned to, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_slug: Option<String>,
    /// `--no-reasoning` as it reached the request. `None` means the request
    /// carried no such field and the provider default applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_enabled: Option<bool>,
    /// OpenAI's `reasoning_effort` as it reached the request. Recorded because
    /// it decides whether a tool call is possible at all on the newer models:
    /// two runs that differ here are not the same run, and the stability
    /// comparison has to see that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub max_unit_chars: usize,
    pub max_file_bytes: usize,
    pub context_lines: usize,
    pub max_units: usize,
    /// `git rev-parse HEAD` of the reviewed repository, and whether its tracked
    /// content changed during the run. `None` outside a git work tree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_tree: Option<String>,
    /// Repair rounds offered per unit. Recorded so a run can be repeated.
    pub max_repairs: usize,
    /// Always `true`. Kept as a field so a recorded run still says so, and so a
    /// reader of an old record can tell the two generations apart.
    pub agentic: bool,
    /// Model rounds allowed per unit. Recorded so a rerun cannot silently pick a
    /// different cap.
    pub max_steps: usize,
    /// Bytes actually read outside the reviewed unit, summed over the units that
    /// completed. A run that never looked at a caller reports 0.
    #[serde(default)]
    pub context_read_bytes: usize,
    /// Rounds of the run that read outside the reviewed unit: a caller read or a
    /// repository-scoped search. The count says whether the caller protocol was
    /// used at all; the bytes say how heavily.
    #[serde(default)]
    pub context_rounds: usize,
    /// Selected review scope (`error-handling`, `reliability`, `all`).
    #[serde(default = "default_scope_name")]
    pub scope: String,
    /// Stable identifier of the prompt generation, independent of its bytes.
    #[serde(default)]
    pub prompt_id: String,
    /// Digest of the review system prompt. A run has to record which prompt it
    /// sent, because the prompt is part of the experiment. With
    /// `--extend-prompt` this is the digest of the built-in prompt *and* the
    /// extension, in the order they were sent.
    pub agentic_prompt_sha256: String,
    /// Where the user's prompt extension came from, and its own digest, so a
    /// run that added review rules says which ones and can be repeated from the
    /// same file. `None` for a run that sent the built-in prompt verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_extension: Option<PromptExtensionRecord>,
    /// The rule file the run applied, when it was given one. A build failure has
    /// to point at the rules that were in force, and at which version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<RulesRecord>,
    pub policy_sha256: String,
    pub schema_sha256: String,
    /// Endpoint the run actually talked to, whether it was overridden by an
    /// environment variable, and the *names* of the extra headers that were
    /// sent. Header values are never recorded: they may be credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_endpoint: Option<ProviderEndpoint>,
    pub started_at: String,
    pub finished_at: String,
}

/// The user's prompt extension as recorded in `run.json`.
///
/// The path is recorded for reproducibility and the digest so two runs can be
/// compared without keeping the file. The text itself is not copied into the
/// artifact: it may be long, and the file it came from is the source of truth.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PromptExtensionRecord {
    pub path: String,
    pub sha256: String,
}

/// The rule file a run applied, as recorded in `run.json`.
///
/// A build failure has to point at the rules that were in force. The count of
/// rules that can block is part of it: a file that asks for blocking but names
/// no idiom to anchor on is a rule file that cannot block anything yet, and the
/// run record should say so rather than leave it to be discovered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesRecord {
    pub path: String,
    pub sha256: String,
    pub version: u32,
    pub rules: usize,
    pub blocking: usize,
}

fn default_scope_name() -> String {
    ReviewScope::default().as_str().into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoverageReport {
    pub complete: bool,
    pub reviewed_files: Vec<String>,
    pub skipped: Vec<SkippedFile>,
    pub units: Vec<ReviewUnitInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedFile {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewUnitInfo {
    pub id: usize,
    pub files: Vec<String>,
    pub chars: usize,
    pub findings: usize,
    pub repaired: bool,
    pub attempts: usize,
    pub protocol_retries: usize,
    /// Rounds of this unit that read outside the reviewed unit: a caller read or
    /// a repository-scoped search. Always present, because a comparison between
    /// two prompt generations has to know how much of a run used the caller
    /// protocol at all.
    #[serde(default)]
    pub context_rounds: usize,
    /// Bytes this unit read outside itself as caller context.
    #[serde(default)]
    pub context_bytes: usize,
    /// Files of the run this unit actually opened as caller context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressReport {
    pub status: String,
    pub mode: String,
    pub provider: String,
    pub configured_model: String,
    pub units_total: usize,
    pub units_completed: usize,
    pub findings: usize,
    pub current_unit: Option<usize>,
    pub repair_attempts: usize,
    pub protocol_retries: usize,
    pub duration_ms: u128,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct UnitAttempt {
    attempt: usize,
    purpose: String,
    outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<Value>,
    /// Transport facts for this call: serving upstream, finish reason, whether
    /// the answer was cut off by the output budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<crate::providers::ResponseMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider_error: Option<ProviderError>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    validation_errors: Vec<String>,
    #[serde(skip)]
    raw_response: Option<Value>,
    #[serde(skip)]
    payload: Option<Value>,
    /// Exploration rounds that preceded this submission, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    agentic_steps: Vec<AgenticStep>,
}

/// One exploration round, recorded for diagnosis. The model could look further
/// than the inventory, so what it looked at is part of the run record, not debug
/// output.
#[derive(Debug, Clone, Serialize)]
struct AgenticStep {
    step: usize,
    /// `read_file`, `list_files`, `submit_findings` or `unknown`.
    tool: String,
    arguments: Value,
    /// What the tool returned, or why it was rejected. Truncated for the record.
    result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<crate::providers::ResponseMetadata>,
    /// Set when the model called a tool that is not part of the exploration
    /// round, or when its arguments were rejected. The round still counts
    /// against the budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    rejected: Option<String>,
    /// Set when this round read outside the reviewed unit: a caller read or a
    /// repository-scoped search. Context work is charged to its own budget and
    /// does not count as progress inside the unit, so a run record has to show
    /// which rounds were which.
    #[serde(skip_serializing_if = "is_false")]
    context: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Where a finding came from: which review unit submitted it and through which
/// attempt (initial call, protocol retry or semantic repair).
#[derive(Debug, Clone, Serialize)]
struct FindingOrigin {
    fingerprint: String,
    unit: usize,
    attempt: usize,
    purpose: String,
}

#[derive(Debug)]
struct UnitSuccess {
    payload: Value,
    repaired: bool,
    protocol_retries: usize,
    attempts: Vec<UnitAttempt>,
    usage: Vec<Value>,
    models: Vec<String>,
    /// Rounds that read outside the reviewed unit, and the bytes they read.
    /// Carried out of the round loop because only the loop knows them, and the
    /// run record has to be able to say whether the caller protocol was used.
    context_rounds: usize,
    context_bytes: usize,
}

#[derive(Debug)]
struct UnitFailure {
    message: String,
    attempts: Vec<UnitAttempt>,
    usage: Vec<Value>,
    models: Vec<String>,
    provider_error: Option<ProviderError>,
    validation_errors: Vec<String>,
}

#[derive(Debug, Serialize)]
struct ErrorReport {
    status: String,
    stage: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    unit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider_error: Option<ProviderError>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    validation_errors: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attempts: Vec<UnitAttempt>,
    units_completed: usize,
    findings: usize,
    duration_ms: u128,
}

pub struct ReviewOutcome {
    pub report: ScoredReport,
    pub raw: ReviewInput,
    pub run: RunReport,
    pub baseline_diff: Option<BaselineDiff>,
    pub coverage: Option<CoverageReport>,
}

struct Unit {
    id: usize,
    files: Vec<String>,
    /// The files the unit may *read* without reporting on them: every readable
    /// path of the run, after the include/exclude, file and size guards. The
    /// unit is where a defect is reported, not the only place the model may
    /// look; caller analysis needs the surrounding code, and the whole readable
    /// set is the bounded version of that. `read_file` reaches these,
    /// `list_files` does not, and a finding may not cite them as its own
    /// location.
    /// Shared across the units of a run: the list is the same for every unit,
    /// and cloning it per unit would make the run's memory O(units × files).
    context: Arc<[String]>,
    /// The unit as the model sees it: a file inventory naming the lines under
    /// review, and no source text at all. The model has to call `read_file` for
    /// every line it wants to see, the way a coding agent works rather than a
    /// reviewer that is handed the code.
    inventory: String,
}

#[derive(Debug, Clone)]
struct SelectedFile {
    path: String,
    bytes: Vec<u8>,
}

pub struct Reviewer<'a> {
    provider: &'a dyn ReviewProvider,
    refute_provider: Option<&'a dyn ReviewProvider>,
}

impl<'a> Reviewer<'a> {
    pub fn new(provider: &'a dyn ReviewProvider) -> Self {
        Self {
            provider,
            refute_provider: None,
        }
    }

    /// Use a different model for the counter-check than for the review.
    pub fn with_refute_provider(mut self, provider: &'a dyn ReviewProvider) -> Self {
        self.refute_provider = Some(provider);
        self
    }

    pub async fn run(&self, options: &ReviewOptions) -> Result<ReviewOutcome> {
        let started = Instant::now();
        let started_wall = std::time::SystemTime::now();
        std::fs::create_dir_all(&options.output_dir)
            .with_context(|| format!("create output directory {}", options.output_dir.display()))?;
        for name in [
            "error.json",
            "progress.json",
            "findings.raw.json",
            "findings.raw.partial.json",
            "findings.scored.json",
            "findings.jsonl",
            "refutation.jsonl",
            "review.md",
            "results.sarif",
            "run.json",
            "coverage.json",
            "coverage.partial.json",
            "baseline-diff.json",
        ] {
            let path = options.output_dir.join(name);
            if path.is_file() {
                std::fs::remove_file(&path)
                    .with_context(|| format!("remove stale {}", path.display()))?;
            }
        }
        let units_dir = options.output_dir.join("units");
        if units_dir.is_dir() {
            std::fs::remove_dir_all(&units_dir)
                .with_context(|| format!("remove stale {}", units_dir.display()))?;
        }

        let result = self.run_inner(options, started, started_wall).await;
        if let Err(error) = &result {
            let error_path = options.output_dir.join("error.json");
            if !error_path.exists() {
                let report = ErrorReport {
                    status: "error".into(),
                    stage: "review".into(),
                    message: format!("{error:#}"),
                    unit: None,
                    provider_error: None,
                    validation_errors: Vec::new(),
                    attempts: Vec::new(),
                    units_completed: 0,
                    findings: 0,
                    duration_ms: started.elapsed().as_millis(),
                };
                if let Err(write_error) = write_json(&error_path, &report) {
                    eprintln!(
                        "errwise: warning: cannot write {}: {write_error:#}",
                        error_path.display()
                    );
                }
            }
            let progress_path = options.output_dir.join("progress.json");
            let mut progress = std::fs::read_to_string(&progress_path)
                .ok()
                .and_then(|text| serde_json::from_str::<ProgressReport>(&text).ok())
                .unwrap_or_else(|| ProgressReport {
                    status: "error".into(),
                    mode: match options.mode {
                        ReviewMode::Diff { .. } => "diff".into(),
                        ReviewMode::Repo => "repo".into(),
                    },
                    provider: self.provider.name().into(),
                    configured_model: self.provider.model().into(),
                    units_total: 0,
                    units_completed: 0,
                    findings: 0,
                    current_unit: None,
                    repair_attempts: 0,
                    protocol_retries: 0,
                    duration_ms: 0,
                    error: None,
                });
            progress.status = "error".into();
            progress.error = Some(format!("{error:#}"));
            progress.duration_ms = started.elapsed().as_millis();
            if let Err(write_error) = write_json(&progress_path, &progress) {
                eprintln!(
                    "errwise: warning: cannot write {}: {write_error:#}",
                    progress_path.display()
                );
            }
        }
        result
    }

    async fn run_inner(
        &self,
        options: &ReviewOptions,
        started: Instant,
        started_wall: std::time::SystemTime,
    ) -> Result<ReviewOutcome> {
        let profile = options.scope.unwrap_or_default().profile();
        // The prompt is resolved once, here: the built-in one plus the user's
        // extension, if any. Everything that sends or hashes a prompt uses this
        // value, so what a run records is what it sent.
        let prompt = ReviewPrompt::load(profile, options.extend_prompt.as_deref())?;
        // The rules are appended after the built-in prompt and after the user's
        // extension: they add to the contract, they never replace it.
        let prompt = match &options.rules {
            Some(rules) => rules.apply_to(prompt),
            None => prompt,
        };
        let policy = Policy::load_profile(options.policy_path.as_deref(), &profile)?;
        let repo = GitRepo::discover(&options.repo)?;
        let include = build_globs(&options.include)?;
        let exclude = build_globs(&options.exclude)?;

        let (mode, base, head, diff_scope, files, source) = match &options.mode {
            ReviewMode::Diff { base, head } => {
                let resolved_head = repo.resolve(head)?;
                let merge_base = repo.merge_base(base, &resolved_head)?;
                let diff = repo.diff_unified_zero(&merge_base, &resolved_head)?;
                let scope = DiffScope::from_unified_diff(&diff);
                let files = scope.paths();
                (
                    "diff",
                    Some(merge_base),
                    Some(resolved_head.clone()),
                    Some(scope),
                    files,
                    Box::new(GitSource::new(&repo, resolved_head)) as Box<dyn Source>,
                )
            }
            ReviewMode::Repo => (
                "repo",
                None,
                None,
                None,
                repo.tracked_files()?,
                Box::new(WorktreeSource::new(repo.root())) as Box<dyn Source>,
            ),
        };

        let mut skipped = Vec::new();
        let mut selected = Vec::new();
        for path in files {
            if !include.is_match(&path) {
                skipped.push(SkippedFile {
                    path,
                    reason: "not included".into(),
                });
                continue;
            }
            if exclude.is_match(&path) {
                skipped.push(SkippedFile {
                    path,
                    reason: "excluded".into(),
                });
                continue;
            }
            let bytes = match source.read(&path)? {
                Some(bytes) => bytes,
                None => {
                    skipped.push(SkippedFile {
                        path,
                        reason: "not a regular source file".into(),
                    });
                    continue;
                }
            };
            if bytes.len() > options.max_file_bytes {
                skipped.push(SkippedFile {
                    path,
                    reason: format!("larger than {} bytes", options.max_file_bytes),
                });
                continue;
            }
            if bytes.contains(&0) {
                skipped.push(SkippedFile {
                    path,
                    reason: "binary".into(),
                });
                continue;
            }
            if std::str::from_utf8(&bytes).is_err() {
                skipped.push(SkippedFile {
                    path,
                    reason: "not UTF-8".into(),
                });
                continue;
            }
            selected.push(SelectedFile { path, bytes });
        }

        // The readable scope of the run. In repo mode the selected set already
        // is the repository, minus what the filters and the guards dropped. In
        // diff mode it is only the changed files — and the caller of a changed
        // function is precisely the file that did not change, so the rest of the
        // filtered repository has to be reachable. Reportable scope stays the
        // diff; the wider set is context, and `read_file` marks it as such.
        let mut readable_paths: Vec<String> =
            selected.iter().map(|file| file.path.clone()).collect();
        if diff_scope.is_some() {
            // The reach set is the rest of the filtered repository, but it is
            // still subject to the same file and size guards as the selected
            // set. One `ls-tree` gives every blob at the reviewed revision and
            // its size: the guard does not turn the whole repository into an
            // inventory, and the reach set does not depend on what happens to be
            // checked out, so a caller that exists at the reviewed revision but
            // not in the current worktree is still reachable.
            let blob_sizes = match head.as_deref() {
                Some(revision) => repo.blob_sizes(revision)?,
                None => HashMap::new(),
            };
            let known: HashSet<&str> = readable_paths.iter().map(String::as_str).collect();
            let mut additions: Vec<String> = Vec::new();
            for (path, size) in &blob_sizes {
                if known.contains(path.as_str()) {
                    continue;
                }
                if !include.is_match(path) || exclude.is_match(path) {
                    continue;
                }
                if *size > options.max_file_bytes as u64 {
                    continue;
                }
                additions.push(path.clone());
            }
            // `ls-tree` walks the tree in order, but a HashMap does not: sort
            // so the reach set, and anything that records it, is reproducible.
            additions.sort();
            readable_paths.extend(additions);
        }
        let units = build_units(
            &selected,
            &readable_paths,
            diff_scope.as_ref(),
            options.context_lines,
            options.max_unit_chars,
        )?;
        if units.len() > options.max_units {
            anyhow::bail!(
                "review needs {} units, above --max-units {}; narrow the scope",
                units.len(),
                options.max_units
            );
        }

        let mode_name = mode;
        let units_dir = options.output_dir.join("units");
        std::fs::create_dir_all(&units_dir)
            .with_context(|| format!("create unit artifact directory {}", units_dir.display()))?;
        let mut raw = ReviewInput {
            findings: Vec::new(),
        };
        let mut unit_infos = Vec::new();
        let mut origins: Vec<FindingOrigin> = Vec::new();
        let mut usage = Vec::new();
        let mut observed_models = Vec::new();
        let mut warnings = Vec::new();
        let mut repair_attempts = 0;
        let mut protocol_retries = 0;
        write_progress(
            options,
            mode_name,
            self.provider.name(),
            self.provider.model(),
            units.len(),
            0,
            raw.findings.len(),
            None,
            repair_attempts,
            protocol_retries,
            started,
            "running",
            None,
        )?;
        for unit in &units {
            write_progress(
                options,
                mode_name,
                self.provider.name(),
                self.provider.model(),
                units.len(),
                unit_infos.len(),
                raw.findings.len(),
                Some(unit.id),
                repair_attempts,
                protocol_retries,
                started,
                "running",
                None,
            )?;
            // The model is seeded with the inventory, not the source. Report
            // the bytes that actually go out, so the log does not suggest a
            // payload the model never received.
            eprintln!(
                "errwise: unit {}/{} started ({} file(s), inventory {} chars; source is read via tools)",
                unit.id,
                units.len(),
                unit.files.len(),
                unit.inventory.len()
            );
            let result = self
                .submit_unit(unit, repo.root(), diff_scope.as_ref(), options, &prompt)
                .await;
            let (mut attempts, unit_usage, unit_models) = match &result {
                Ok(success) => (
                    success.attempts.clone(),
                    success.usage.clone(),
                    success.models.clone(),
                ),
                Err(failure) => (
                    failure.attempts.clone(),
                    failure.usage.clone(),
                    failure.models.clone(),
                ),
            };
            for model in unit_models {
                if !model.is_empty() && !observed_models.contains(&model) {
                    observed_models.push(model);
                }
            }
            usage.extend(unit_usage);
            let unit_dir = units_dir.join(format!("unit-{:03}", unit.id));
            match result {
                Ok(success) => {
                    if success.repaired {
                        repair_attempts += 1;
                    }
                    protocol_retries += success.protocol_retries;
                    write_unit_artifacts(&unit_dir, unit, "ok", &mut attempts, None, &[])?;
                    let mut input: ReviewInput = serde_json::from_value(success.payload)
                        .context("deserialize validated findings")?;
                    let before = input.findings.len();
                    dedupe_findings(&mut input.findings);
                    if input.findings.len() != before {
                        warnings.push(format!(
                            "unit {}: removed {} duplicate finding(s)",
                            unit.id,
                            before - input.findings.len()
                        ));
                    }
                    let accepted = attempts.last();
                    let accepted_attempt = accepted.map(|attempt| attempt.attempt).unwrap_or(0);
                    let accepted_purpose = accepted
                        .map(|attempt| attempt.purpose.clone())
                        .unwrap_or_else(|| "unknown".into());
                    for finding in &input.findings {
                        origins.push(FindingOrigin {
                            fingerprint: finding.fingerprint(),
                            unit: unit.id,
                            attempt: accepted_attempt,
                            purpose: accepted_purpose.clone(),
                        });
                    }
                    let unit_findings = input.findings.len();
                    raw.findings.append(&mut input.findings);
                    unit_infos.push(ReviewUnitInfo {
                        id: unit.id,
                        files: unit.files.clone(),
                        chars: unit.inventory.len(),
                        findings: unit_findings,
                        repaired: success.repaired,
                        attempts: success.attempts.len(),
                        protocol_retries: success.protocol_retries,
                        context_rounds: success.context_rounds,
                        context_bytes: success.context_bytes,
                        context_paths: context_paths(&success.attempts),
                    });
                    write_json(&options.output_dir.join("findings.raw.partial.json"), &raw)?;
                    let partial_coverage = CoverageReport {
                        complete: false,
                        reviewed_files: unit_infos
                            .iter()
                            .flat_map(|info| info.files.clone())
                            .collect(),
                        skipped: skipped.clone(),
                        units: unit_infos.clone(),
                    };
                    write_json(
                        &options.output_dir.join("coverage.partial.json"),
                        &partial_coverage,
                    )?;
                    eprintln!(
                        "errwise: unit {}/{} complete: {} finding(s), {} total, {} protocol retries{}",
                        unit.id,
                        units.len(),
                        unit_findings,
                        raw.findings.len(),
                        success.protocol_retries,
                        unit_summary_line(&round_summary(&attempts)),
                    );
                    write_progress(
                        options,
                        mode_name,
                        self.provider.name(),
                        self.provider.model(),
                        units.len(),
                        unit_infos.len(),
                        raw.findings.len(),
                        None,
                        repair_attempts,
                        protocol_retries,
                        started,
                        "running",
                        None,
                    )?;
                }
                Err(failure) => {
                    protocol_retries += failure
                        .attempts
                        .iter()
                        .filter(|attempt| attempt.purpose == "tool_retry")
                        .count();
                    // Both the failure detail and the run summary have to be
                    // taken before the fields below are moved into the error
                    // report.
                    let summary_tail = unit_summary_line(&round_summary(&attempts));
                    let provider_detail = match failure.provider_error.as_ref() {
                        Some(error) => format!(
                            " [provider {}{}]",
                            error_kind_name(error.kind),
                            error
                                .http_status
                                .map(|status| format!(" HTTP {status}"))
                                .unwrap_or_default()
                        ),
                        None => String::new(),
                    };
                    write_unit_artifacts(
                        &unit_dir,
                        unit,
                        "error",
                        &mut attempts,
                        failure.provider_error.as_ref(),
                        &failure.validation_errors,
                    )?;
                    write_json(&options.output_dir.join("findings.raw.partial.json"), &raw)?;
                    let error_report = ErrorReport {
                        status: "error".into(),
                        stage: "review_unit".into(),
                        message: failure.message.clone(),
                        unit: Some(unit.id),
                        provider_error: failure.provider_error,
                        validation_errors: failure.validation_errors,
                        attempts,
                        units_completed: unit_infos.len(),
                        findings: raw.findings.len(),
                        duration_ms: started.elapsed().as_millis(),
                    };
                    write_json(&options.output_dir.join("error.json"), &error_report)?;
                    write_progress(
                        options,
                        mode_name,
                        self.provider.name(),
                        self.provider.model(),
                        units.len(),
                        unit_infos.len(),
                        raw.findings.len(),
                        Some(unit.id),
                        repair_attempts,
                        protocol_retries,
                        started,
                        "error",
                        Some(failure.message.clone()),
                    )?;
                    eprintln!(
                        "errwise: unit {}/{} failed after {} attempt(s): {}{}{}",
                        unit.id,
                        units.len(),
                        failure.attempts.len(),
                        failure.message,
                        provider_detail,
                        summary_tail
                    );
                    return Err(anyhow::anyhow!(
                        "review unit {}: {}",
                        unit.id,
                        failure.message
                    ));
                }
            }
        }
        raw.findings.sort_by(|a, b| {
            (&a.path, a.line_start, a.line_end, a.pattern_id).cmp(&(
                &b.path,
                b.line_start,
                b.line_end,
                b.pattern_id,
            ))
        });

        let mut report = policy.score(&raw);
        // A run that applies rules gates by them: every finding gets the gate
        // decision here, where both the rules and the source are in reach.
        if let Some(rules) = &options.rules {
            for finding in &mut report.findings {
                finding.gate = Some(rules.gate_for(
                    finding.rule_id.as_deref(),
                    &finding.path,
                    finding.line_start,
                    finding.line_end,
                    source.as_ref(),
                ));
            }
        }
        let reviewed_files = selected.len();
        let skipped_files = skipped.len();
        let reviewed_paths: Vec<String> = selected.iter().map(|file| file.path.clone()).collect();
        // Tagged, so a finding set produced by this generation of the tool can
        // never be mistaken for one an older single-shot run produced.
        let input_fingerprint = fingerprint_input_tagged_for(
            &raw,
            &policy,
            "errwise-agentic-input-v3",
            prompt.schema(),
        )?;
        let baseline_diff = match &options.baseline_path {
            Some(path) if path.is_file() => {
                let baseline = Baseline::load(path)?;
                Some(baseline.apply(&mut report))
            }
            Some(path) => {
                warnings.push(format!(
                    "baseline {} does not exist; all findings are new",
                    path.display()
                ));
                let baseline = Baseline {
                    version: 1,
                    entries: Vec::new(),
                };
                Some(baseline.apply(&mut report))
            }
            None => None,
        };
        // The revision the counter-check's cache is keyed on. Computed before
        // the check so a `refuted` verdict never survives a code change.
        let repo_head = repo.head().ok();
        let repo_tree = Some(format!(
            "sha256:{}",
            sha256_hex(&workspace_fingerprint(&selected))
        ));
        let revision = revision_hash(
            mode,
            base.as_deref(),
            head.as_deref(),
            repo_head.as_deref(),
            repo_tree.as_deref(),
        );
        let refutation = refute::refute_blocking(
            &mut report,
            &options.refute,
            &profile,
            source.as_ref(),
            &readable_paths,
            &revision,
            &options.fail_on,
            options.baseline_aware,
            self.refute_provider.unwrap_or(self.provider),
            &options.output_dir,
        )
        .await?;
        let blocking = report.blocks(&options.fail_on, options.baseline_aware);
        let exit_code = if blocking { 1 } else { 0 };
        let coverage = (mode == "repo").then_some(CoverageReport {
            complete: true,
            reviewed_files: reviewed_paths,
            skipped,
            units: unit_infos.clone(),
        });
        let context_read_bytes: usize = unit_infos.iter().map(|info| info.context_bytes).sum();
        let context_rounds: usize = unit_infos.iter().map(|info| info.context_rounds).sum();
        let environment = RunEnvironment {
            requested_model: self.provider.model().into(),
            temperature: options.sampling.temperature,
            provider_slug: options.sampling.provider_slug.clone(),
            reasoning_enabled: options.sampling.reasoning_enabled,
            reasoning_effort: options.sampling.reasoning_effort.clone(),
            max_unit_chars: options.max_unit_chars,
            max_file_bytes: options.max_file_bytes,
            context_lines: options.context_lines,
            max_units: options.max_units,
            repo_head,
            repo_tree,
            max_repairs: options.max_repairs,
            agentic: true,
            max_steps: options.max_steps,
            context_read_bytes,
            context_rounds,
            scope: profile.scope.as_str().into(),
            prompt_id: prompt.id.clone(),
            policy_sha256: policy_source_sha256_for(options.policy_path.as_deref(), &profile)?,
            schema_sha256: format!("sha256:{}", sha256_hex(prompt.schema().as_bytes())),
            agentic_prompt_sha256: format!("sha256:{}", sha256_hex(prompt.text.as_bytes())),
            prompt_extension: prompt
                .extension_path
                .as_ref()
                .map(|path| PromptExtensionRecord {
                    path: path.display().to_string(),
                    sha256: prompt.extension_sha256.clone().unwrap_or_default(),
                }),
            rules: options.rules.as_ref().map(|rules| RulesRecord {
                path: rules.path.display().to_string(),
                sha256: rules.sha256.clone(),
                version: rules.file.version,
                rules: rules.file.rules.len(),
                blocking: rules
                    .file
                    .rules
                    .iter()
                    .filter(|rule| rule.can_block())
                    .count(),
            }),
            provider_endpoint: None,
            started_at: rfc3339_utc(started_wall),
            finished_at: rfc3339_utc(std::time::SystemTime::now()),
        };
        let mut run = RunReport {
            tool: "errwise".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            status: "ok".into(),
            mode: mode.into(),
            provider: self.provider.name().into(),
            model: if observed_models.is_empty() {
                self.provider.model().into()
            } else {
                observed_models.join(",")
            },
            policy: policy.policy.clone(),
            policy_version: policy.version.clone(),
            findings: report.findings.len(),
            blocking,
            exit_code,
            duration_ms: started.elapsed().as_millis(),
            base,
            head,
            units: units.len(),
            reviewed_files,
            skipped_files,
            repair_attempts,
            protocol_retries,
            warnings,
            usage,
            refutation,
            input_fingerprint,
            environment,
        };
        // Recorded after the run exists, from the provider that actually made
        // the calls: a test double or an in-process provider has no endpoint,
        // and then the field is omitted rather than invented.
        run.environment.provider_endpoint = self.provider.endpoint_record().cloned();
        write_progress(
            options,
            mode_name,
            self.provider.name(),
            self.provider.model(),
            units.len(),
            unit_infos.len(),
            raw.findings.len(),
            None,
            repair_attempts,
            protocol_retries,
            started,
            "ok",
            None,
        )?;
        write_artifacts(
            options,
            &raw,
            &report,
            &run,
            baseline_diff.as_ref(),
            coverage.as_ref(),
            &origins,
        )?;
        Ok(ReviewOutcome {
            report,
            raw,
            run,
            baseline_diff,
            coverage,
        })
    }

    /// One unit, one turn. The model starts from the inventory, reads what it
    /// wants to see with Thegan's inspection tools, and submits findings; the
    /// loop and its budget are Thegan's, the submission contract and the
    /// validation are ours. See `review/agent.rs`.
    async fn submit_unit(
        &self,
        unit: &Unit,
        repo_root: &Path,
        diff_scope: Option<&DiffScope>,
        options: &ReviewOptions,
        prompt: &ReviewPrompt,
    ) -> std::result::Result<UnitSuccess, Box<UnitFailure>> {
        let trace = options
            .output_dir
            .join("units")
            .join(format!("unit-{:03}", unit.id))
            .join("rounds.jsonl");
        agent::submit_unit(
            self.provider,
            unit,
            repo_root,
            diff_scope,
            options.max_steps,
            Some(&trace),
            prompt,
        )
        .await
    }
}

#[allow(clippy::too_many_arguments)]
fn write_progress(
    options: &ReviewOptions,
    mode: &str,
    provider: &str,
    configured_model: &str,
    units_total: usize,
    units_completed: usize,
    findings: usize,
    current_unit: Option<usize>,
    repair_attempts: usize,
    protocol_retries: usize,
    started: Instant,
    status: &str,
    error: Option<String>,
) -> Result<()> {
    write_json(
        &options.output_dir.join("progress.json"),
        &ProgressReport {
            status: status.into(),
            mode: mode.into(),
            provider: provider.into(),
            configured_model: configured_model.into(),
            units_total,
            units_completed,
            findings,
            current_unit,
            repair_attempts,
            protocol_retries,
            duration_ms: started.elapsed().as_millis(),
            error,
        },
    )
}

fn write_unit_artifacts(
    dir: &Path,
    unit: &Unit,
    status: &str,
    attempts: &mut [UnitAttempt],
    provider_error: Option<&ProviderError>,
    validation_errors: &[String],
) -> Result<()> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("create unit artifact directory {}", dir.display()))?;
    for attempt in attempts.iter_mut() {
        if let Some(response) = &attempt.raw_response {
            let name = format!("attempt-{}-response.json", attempt.attempt);
            write_json(&dir.join(&name), response)?;
            attempt.response_file = Some(name);
        }
        if let Some(payload) = &attempt.payload {
            let name = format!("attempt-{}-payload.json", attempt.attempt);
            write_json(&dir.join(&name), payload)?;
            attempt.payload_file = Some(name);
        }
        if let Some(error) = &attempt.provider_error {
            if let Some(text) = &error.response_text {
                let name = format!("attempt-{}-response.txt", attempt.attempt);
                std::fs::write(dir.join(&name), text)
                    .with_context(|| format!("write {name} in {}", dir.display()))?;
            }
        }
    }
    let status_value = json!({
        "status": status,
        "unit": unit.id,
        "files": unit.files,
        "chars": unit.inventory.len(),
        "summary": round_summary(attempts),
        "attempts": attempts,
        "provider_error": provider_error,
        "validation_errors": validation_errors,
    });
    write_json(&dir.join("status.json"), &status_value)
}

/// A short tail for the unit's stderr line: rounds, tokens and cost. A unit that
/// never got past its first round prints a row of zeroes, which is exactly what
/// happened.
fn unit_summary_line(summary: &Value) -> String {
    let tokens = summary.get("tokens").and_then(Value::as_u64).unwrap_or(0);
    let cost = summary.get("cost").and_then(Value::as_f64);
    let mut line = format!(", {tokens} tokens");
    if let Some(cost) = cost {
        line.push_str(&format!(", ${cost:.4}"));
    }
    if let Some(retries) = summary.get("transport_retries").and_then(Value::as_u64) {
        if retries > 0 {
            line.push_str(&format!(", {retries} transport retries"));
        }
    }
    line
}

/// The provider error kind as the short name used in the live log. Kept here so
/// the stderr line and the JSON artifact name the same failure the same way.
fn error_kind_name(kind: ProviderErrorKind) -> &'static str {
    match kind {
        ProviderErrorKind::Request => "request",
        ProviderErrorKind::Transport => "transport",
        ProviderErrorKind::Timeout => "timeout",
        ProviderErrorKind::HttpStatus => "http_status",
        ProviderErrorKind::InvalidJson => "invalid_json",
        ProviderErrorKind::InvalidResponse => "invalid_response",
        ProviderErrorKind::MissingToolCall => "missing_tool_call",
        ProviderErrorKind::InvalidToolArguments => "invalid_tool_arguments",
        ProviderErrorKind::Truncated => "truncated",
        ProviderErrorKind::ResponseTooLarge => "response_too_large",
    }
}

/// Which files of the run a unit opened as caller context, folded over the
/// unit's attempts by step number, the same way `round_summary` folds them. The
/// round count and the byte count come from the unit's own state, which knows
/// them exactly; this is only the path list.
fn context_paths(attempts: &[UnitAttempt]) -> Vec<String> {
    let mut by_step: BTreeMap<usize, &AgenticStep> = BTreeMap::new();
    for attempt in attempts {
        for step in &attempt.agentic_steps {
            by_step.insert(step.step, step);
        }
    }
    let mut paths: Vec<String> = Vec::new();
    for step in by_step.values() {
        if !step.context {
            continue;
        }
        if let Some(path) = step.arguments.get("path").and_then(Value::as_str) {
            if !paths.iter().any(|known| known == path) {
                paths.push(path.to_string());
            }
        }
    }
    paths
}

/// A compact, computed view of what a unit did, written next to the raw steps so
/// a run can be judged without post-processing the JSON.
///
/// Counts are taken from the recorded steps (including the `text`, `truncated`,
/// `transport` and `compact` pseudo-steps), tokens and cost from the usage each
/// step carries.
///
/// Every attempt holds the steps recorded around it — a submission carries the
/// whole prefix, an abort attempt only the tail — so the same round may appear
/// in more than one attempt. The steps are folded by step number first;
/// otherwise a unit with five attempts would report its early rounds five
/// times. The same fold is what makes `tokens` truthful: the usage lives on the
/// rounds, not on the attempt, so summing the attempts would report a paid-for
/// run as zero tokens.
fn round_summary(attempts: &[UnitAttempt]) -> Value {
    let mut by_step: BTreeMap<usize, &AgenticStep> = BTreeMap::new();
    for attempt in attempts {
        for step in &attempt.agentic_steps {
            by_step.insert(step.step, step);
        }
    }

    let mut rounds = 0usize;
    let mut reads = 0usize;
    let mut searches = 0usize;
    let mut lists = 0usize;
    let mut prose = 0usize;
    let mut truncations = 0usize;
    let mut compactions = 0usize;
    let mut transport_retries = 0usize;
    let mut stalls = 0usize;
    let mut rejected = 0usize;
    let mut context_rounds = 0usize;
    let mut models: Vec<String> = Vec::new();
    let mut tokens = 0u64;
    let mut cost = 0f64;
    let mut has_cost = false;
    for step in by_step.values() {
        rounds += 1;
        match step.tool.as_str() {
            "read_file" => reads += 1,
            "search" => searches += 1,
            "list_files" => lists += 1,
            "text" => prose += 1,
            "truncated" => truncations += 1,
            "compact" => compactions += 1,
            "transport" => transport_retries += 1,
            "stall" => stalls += 1,
            _ => {}
        }
        if step.context {
            context_rounds += 1;
        }
        if step.rejected.is_some() {
            rejected += 1;
        }
        if let Some(model) = &step.model {
            if !model.is_empty() && !models.contains(model) {
                models.push(model.clone());
            }
        }
        if let Some(usage) = &step.usage {
            if let Some(total) = usage.get("total_tokens").and_then(Value::as_u64) {
                tokens += total;
            }
            if let Some(reported) = usage.get("cost").and_then(Value::as_f64) {
                cost += reported;
                has_cost = true;
            }
        }
    }
    let mut summary = json!({
        "rounds": rounds,
        "reads": reads,
        "searches": searches,
        "lists": lists,
        "prose_rounds": prose,
        "truncated_rounds": truncations,
        "compactions": compactions,
        "transport_retries": transport_retries,
        "stalls": stalls,
        "context_rounds": context_rounds,
        "rejected_rounds": rejected,
        "tokens": tokens,
    });
    if has_cost {
        summary["cost"] = json!(cost);
    }
    if !models.is_empty() {
        summary["models"] = json!(models);
    }
    summary
}

/// The input fingerprint under an explicit domain tag, so a run that let the
/// model read extra source can never collide with a finding set produced by an
/// older generation of the tool.
pub(crate) fn fingerprint_input_tagged_for(
    raw: &ReviewInput,
    policy: &Policy,
    tag: &str,
    schema_text: &str,
) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(tag.as_bytes());
    hasher.update(b"\0");
    hasher.update(serde_json::to_vec(raw)?);
    hasher.update(b"\0policy\0");
    hasher.update(serde_json::to_vec(policy)?);
    hasher.update(b"\0schema\0");
    hasher.update(schema_text.as_bytes());
    Ok(format!("sha256:{:x}", hasher.finalize()))
}

/// Content hash over exactly the files that were reviewed, in review order.
/// Two runs that hash the same saw byte-identical input, regardless of how the
/// repository reached that state.
fn workspace_fingerprint(files: &[SelectedFile]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(b"errwise-workspace-v1\0");
    for file in files {
        hasher.update(file.path.as_bytes());
        hasher.update(b"\0");
        hasher.update((file.bytes.len() as u64).to_le_bytes());
        hasher.update(b"\0");
        hasher.update(&file.bytes);
        hasher.update(b"\0");
    }
    hasher.finalize().to_vec()
}

/// A stable identity of the code a run could read. The refutation cache keys on
/// it, so a verdict is never reused across revisions. Every part that can
/// change the readable code goes in: the diff refs, the resolved repository
/// head and the workspace fingerprint.
pub(crate) fn revision_hash(
    mode: &str,
    base: Option<&str>,
    head: Option<&str>,
    repo_head: Option<&str>,
    repo_tree: Option<&str>,
) -> String {
    let mut parts = vec![format!("mode={mode}")];
    if let Some(base) = base {
        parts.push(format!("base={base}"));
    }
    if let Some(head) = head {
        parts.push(format!("head={head}"));
    }
    if let Some(repo_head) = repo_head {
        parts.push(format!("repo_head={repo_head}"));
    }
    if let Some(repo_tree) = repo_tree {
        parts.push(format!("repo_tree={repo_tree}"));
    }
    parts.join(":")
}

/// SHA-256 of the policy source text, so a run recorded a hash that changes if
/// the on-disk policy changes even when the parsed struct happens to match.
pub fn policy_source_sha256(path: Option<&Path>) -> Result<String> {
    policy_source_sha256_for(path, &ReviewScope::default().profile())
}

pub fn policy_source_sha256_for(path: Option<&Path>, profile: &ReviewProfile) -> Result<String> {
    let text = match path {
        Some(path) => {
            std::fs::read(path).with_context(|| format!("read policy {}", path.display()))?
        }
        None => profile.policy.as_bytes().to_vec(),
    };
    Ok(format!("sha256:{}", sha256_hex(&text)))
}

/// RFC 3339 / ISO-8601 UTC timestamp without pulling in a date library.
pub fn rfc3339_utc(time: std::time::SystemTime) -> String {
    let seconds = match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_secs() as i64,
        Err(error) => -(error.duration().as_secs() as i64),
    };
    let days = seconds.div_euclid(86_400);
    let secs_of_day = seconds.rem_euclid(86_400);
    let (hour, minute, second) = (
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    );
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn validate_payload_for(
    payload: &Value,
    source: &dyn Source,
    diff_scope: Option<&DiffScope>,
    schema_text: &str,
) -> Vec<String> {
    let mut errors = match schema_errors_for(schema_text, payload) {
        Ok(errors) => errors,
        Err(error) => return vec![error.to_string()],
    };
    if !errors.is_empty() {
        return errors;
    }
    let input: ReviewInput = match serde_json::from_value(payload.clone()) {
        Ok(input) => input,
        Err(error) => return vec![format!("deserialize findings: {error}")],
    };
    errors.extend(semantic_errors_with_source(&input, source, diff_scope));
    errors.extend(crate::validate::duplicate_errors(&input));
    errors
}

/// The real source text behind every evidence item in a rejected submission.
///
/// A repair prompt that only repeats the model's own quote gives it nothing new
/// to compare against: we observed a reasoning model reproduce its rejected
/// payload character-identically after a second, much shorter answer, and the
/// recorded answers were not identical — the model reasoned again and arrived
/// at the same wrong quote without re-reading the line. Printing the actual
/// line gives it the ground truth it must copy.
fn evidence_hints(payload: &Value, source: &dyn Source) -> String {
    let mut hints: Vec<String> = Vec::new();
    let Some(findings) = payload.get("findings").and_then(Value::as_array) else {
        return "(no evidence to check)".into();
    };
    for finding in findings {
        let Some(evidence) = finding.get("evidence").and_then(Value::as_array) else {
            continue;
        };
        for item in evidence {
            let path = item.get("path").and_then(Value::as_str).unwrap_or("");
            let line = item.get("line").and_then(Value::as_u64).unwrap_or(0);
            if path.is_empty() || line == 0 {
                continue;
            }
            let Some(text) = source_line(source, path, line as usize) else {
                continue;
            };
            let hint = format!("{path}:{line} is exactly {text:?}");
            if !hints.contains(&hint) {
                hints.push(hint);
            }
        }
    }
    if hints.is_empty() {
        return "(no evidence to check)".into();
    }
    hints.join("\n")
}

fn source_line(source: &dyn Source, path: &str, line: usize) -> Option<String> {
    let bytes = source.read(path).ok().flatten()?;
    let text = String::from_utf8(bytes).ok()?;
    text.lines().nth(line - 1).map(ToOwned::to_owned)
}

pub(crate) fn build_globs(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(Glob::new(pattern).with_context(|| format!("invalid glob {pattern:?}"))?);
    }
    builder.build().context("build glob set")
}

fn build_units(
    files: &[SelectedFile],
    context: &[String],
    diff_scope: Option<&DiffScope>,
    context_lines: usize,
    max_unit_chars: usize,
) -> Result<Vec<Unit>> {
    // Built once and shared by every unit: the readable scope is the same list
    // for all of them, and a per-unit clone would be O(units × files).
    let context: Arc<[String]> = Arc::from(context.to_vec());
    let mut units = Vec::new();
    let mut current_files: Vec<String> = Vec::new();
    let mut current_lines: Vec<UnitInventoryLine> = Vec::new();
    let mut current_chars = 0;
    for file in files {
        let path = &file.path;
        let text = std::str::from_utf8(&file.bytes)
            .with_context(|| format!("decode selected file {path} as UTF-8"))?;
        let ranges = file_ranges(path, text, diff_scope, context_lines);
        let total_lines = text.lines().count();
        for (start, end) in ranges {
            // The size is measured on the source, even though no source is ever
            // put in a request: it is the yardstick that keeps a unit's worth of
            // review comparable to a unit's worth of reading, and it is the one
            // the measured campaigns were run with. A section that is larger
            // than the cap on its own is no longer an error — nothing is sent,
            // so nothing can overflow — it simply gets a unit to itself.
            let section_chars = render_section(path, text, start, end).len();
            if !current_lines.is_empty() && current_chars + section_chars > max_unit_chars {
                units.push(make_unit(
                    units.len() + 1,
                    &current_files,
                    Arc::clone(&context),
                    &current_lines,
                ));
                current_files.clear();
                current_lines.clear();
                current_chars = 0;
            }
            if !current_files.contains(path) {
                current_files.push(path.clone());
            }
            current_lines.push((path.clone(), start, end, total_lines));
            current_chars += section_chars;
        }
    }
    if !current_lines.is_empty() {
        let id = units.len() + 1;
        units.push(make_unit(
            id,
            &current_files,
            Arc::clone(&context),
            &current_lines,
        ));
    }
    Ok(units)
}

/// Render one numbered source section. Nothing sends this any more: the model
/// reads what it wants with `read_file`. It survives because it is the yardstick
/// for how large a unit is — and because it is the exact text an older
/// single-shot run was given, which makes a historical run comparable.
fn render_section(path: &str, text: &str, start: usize, end: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut section = format!("--- {path} lines {start}-{end} ---\n");
    for line in start..=end {
        section.push_str(&format!("{line:6}\t{}\n", lines[line - 1]));
    }
    section.push('\n');
    section
}

/// The first user message of a review: the files of the unit and the lines under
/// review, without a single line of source. A review that was handed the source
/// would not have to read anything.
fn make_inventory(id: usize, lines: &[UnitInventoryLine]) -> String {
    let mut out = format!("review unit {id}\n\n");
    for (path, start, end, total) in lines {
        if *start == 1 && *end == *total {
            out.push_str(&format!("{path} — whole file, {total} line(s)\n"));
        } else {
            out.push_str(&format!(
                "{path} — {total} line(s); lines under review: {start}-{end}\n"
            ));
        }
    }
    out.push_str(
        "\nNo source is included in this message. Read the lines you need with read_file; a finding may only cite a file you read.",
    );
    out
}

/// One inventory entry: a file, and the line range of it that the review may
/// report on.
type UnitInventoryLine = (String, usize, usize, usize);

fn make_unit(
    id: usize,
    files: &[String],
    context: Arc<[String]>,
    lines: &[UnitInventoryLine],
) -> Unit {
    Unit {
        id,
        files: files.to_vec(),
        context,
        inventory: make_inventory(id, lines),
    }
}

/// The line ranges of one file that this review covers, with the configured
/// context around a diff hunk. In repo mode that is the whole file.
fn file_ranges(
    path: &str,
    text: &str,
    diff_scope: Option<&DiffScope>,
    context_lines: usize,
) -> Vec<(usize, usize)> {
    let lines: Vec<&str> = text.lines().collect();
    let ranges = match diff_scope {
        None => vec![(1, lines.len())],
        Some(scope) => {
            let mut ranges: Vec<(usize, usize)> = Vec::new();
            for line in 1..=lines.len() {
                if scope.contains(path, line, line) {
                    let start = line.saturating_sub(context_lines).max(1);
                    let end = (line + context_lines).min(lines.len());
                    if let Some(last) = ranges.last_mut() {
                        if start <= last.1 + 1 {
                            last.1 = last.1.max(end);
                            continue;
                        }
                    }
                    ranges.push((start, end));
                }
            }
            ranges
        }
    };
    ranges
        .into_iter()
        .filter(|(start, end)| start <= end)
        .collect()
}

fn dedupe_findings(findings: &mut Vec<Finding>) {
    findings.sort_by(|a, b| {
        (&a.path, a.line_start, a.line_end, a.pattern_id, &a.message).cmp(&(
            &b.path,
            b.line_start,
            b.line_end,
            b.pattern_id,
            &b.message,
        ))
    });
    findings.dedup_by(|a, b| {
        a.fingerprint() == b.fingerprint() && a.message == b.message && a.evidence == b.evidence
    });
}

fn write_artifacts(
    options: &ReviewOptions,
    raw: &ReviewInput,
    report: &ScoredReport,
    run: &RunReport,
    baseline_diff: Option<&BaselineDiff>,
    coverage: Option<&CoverageReport>,
    origins: &[FindingOrigin],
) -> Result<()> {
    let dir = &options.output_dir;
    write_json(&dir.join("findings.raw.json"), raw)?;
    write_json(&dir.join("findings.scored.json"), report)?;
    write_findings_jsonl(&dir.join("findings.jsonl"), report, origins)?;
    std::fs::write(
        dir.join("review.md"),
        crate::report::render_markdown(report, baseline_diff),
    )?;
    if options.artefacts.writes_sarif() {
        write_json(
            &dir.join("results.sarif"),
            &crate::report::render_sarif(report),
        )?;
    }
    write_json(&dir.join("run.json"), run)?;
    if let Some(diff) = baseline_diff {
        write_json(&dir.join("baseline-diff.json"), diff)?;
    }
    if let Some(coverage) = coverage {
        write_json(&dir.join("coverage.json"), coverage)?;
    }
    Ok(())
}

/// One line per scored finding, flattened for stability analysis: the anchor
/// (path, pattern, line range), the assigned priority and rule, the facts that
/// were actually consulted, and where the finding was produced.
///
/// The scored JSON already contains most of this, but it is nested, lacks the
/// unit/attempt origin, and is rewritten wholesale on every run. A line-oriented
/// file is what an analysis script wants to diff across runs.
fn write_findings_jsonl(
    path: &Path,
    report: &ScoredReport,
    origins: &[FindingOrigin],
) -> Result<()> {
    let mut out = String::new();
    for finding in &report.findings {
        let origin = origins
            .iter()
            .find(|origin| origin.fingerprint == finding.fingerprint);
        let extra = json!({
            "unit": origin.map(|origin| origin.unit),
            "attempt": origin.map(|origin| origin.attempt),
            "attempt_purpose": origin.map(|origin| origin.purpose.clone()),
        });
        out.push_str(&serde_json::to_string(&finding_record(finding, extra))?);
        out.push('\n');
    }
    std::fs::write(path, out).with_context(|| format!("write {}", path.display()))
}

/// The flat, analysis-friendly line for a single scored finding. `extra` carries
/// the multi-run union fields (`runs_seen`, `runs_total`, `run_indexes`) so the
/// single-run and union artifacts share one record shape.
pub fn finding_record(finding: &crate::model::ScoredFinding, extra: Value) -> Value {
    let mut record = json!({
        "fingerprint": finding.fingerprint,
        "path": finding.path,
        "line_start": finding.line_start,
        "line_end": finding.line_end,
        "pattern_id": finding.pattern_id,
        "priority": finding.priority,
        "matched_rule": finding.matched_rule,
        "reason": finding.reason,
        "unverified": finding.unverified,
        "facts": finding.facts,
        "facts_used": finding.facts_used,
        "confidence": finding.confidence,
        "message": finding.message,
        "message_sha256": crate::hash::sha256_hex(finding.message.as_bytes()),
        "suggestion": finding.suggestion,
        "evidence": finding.evidence,
    });
    // The counter-check fields are only present when the pass ran, so a report
    // from `--refute off` is byte-identical to one from before the pass existed.
    if let Some(refutation) = &finding.refutation {
        if let Some(object) = record.as_object_mut() {
            object.insert("refuted".into(), json!(refutation.refuted()));
            object.insert("refutation_verdict".into(), json!(refutation.verdict));
            object.insert("refutation_reason".into(), json!(refutation.reason));
        }
    }
    if let (Some(object), Some(extra)) = (record.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            object.insert(key.clone(), value.clone());
        }
    }
    record
}

fn sha256_hex(bytes: &[u8]) -> String {
    crate::hash::sha256_hex(bytes)
}

pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value)? + "\n";
    std::fs::write(path, text).with_context(|| format!("write {}", path.display()))
}

pub fn default_excludes() -> Vec<String> {
    [
        ".git/**",
        "target/**",
        "node_modules/**",
        "vendor/**",
        "dist/**",
        "build/**",
        ".venv/**",
        "*.lock",
        "package-lock.json",
        "*.min.js",
        "*.svg",
        "*.png",
        "*.jpg",
        "*.jpeg",
        "*.gif",
        "*.pdf",
        "*.zip",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

pub fn parse_fail_on(value: &str) -> Result<Vec<Priority>> {
    value
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::parse)
        .collect()
}

pub fn baseline_from_file(path: &Path) -> Result<Baseline> {
    let input = crate::validate::read_input(path)?;
    Ok(Baseline::from_input(&input))
}

pub fn empty_report(policy: &Policy) -> ScoredReport {
    policy.score(&ReviewInput {
        findings: Vec::new(),
    })
}

pub fn json_findings(findings: Vec<Finding>) -> Value {
    json!({ "findings": findings })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fail_on_parser_accepts_priorities() {
        assert_eq!(
            parse_fail_on("P0, P1").unwrap(),
            vec![Priority::P0, Priority::P1]
        );
    }

    fn test_options(repo: &Path, output: &Path) -> ReviewOptions {
        ReviewOptions {
            repo: repo.to_path_buf(),
            mode: ReviewMode::Repo,
            scope: None,
            extend_prompt: None,
            policy_path: None,
            output_dir: output.to_path_buf(),
            artefacts: ArtefactMode::default(),
            rules: None,
            baseline_path: None,
            include: vec!["**".into()],
            exclude: default_excludes(),
            max_file_bytes: 200_000,
            max_unit_chars: 60_000,
            context_lines: 30,
            max_units: 10,
            fail_on: vec![Priority::P0, Priority::P1],
            baseline_aware: false,
            max_repairs: 2,
            sampling: SamplingOptions::default(),
            max_steps: DEFAULT_MAX_STEPS,
            refute: RefuteOptions::default(),
        }
    }

    /// The same options with an explicit round budget.
    fn options(repo: &Path, output: &Path, max_steps: usize) -> ReviewOptions {
        ReviewOptions {
            max_steps,
            ..test_options(repo, output)
        }
    }

    fn test_repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        let run_git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "errwise@example.invalid"]);
        run_git(&["config", "user.name", "Errwise Test"]);
        std::fs::write(
            repo.path().join("payment.py"),
            include_str!("../tests/fixtures/source/payment.py"),
        )
        .unwrap();
        // A second file, so a test can check that a finding for a file the model
        // never read is refused even though the file belongs to the unit.
        std::fs::write(
            repo.path().join("ledger.py"),
            "def write():\n    pass\nthird line of the ledger\n",
        )
        .unwrap();
        run_git(&["add", "payment.py", "ledger.py"]);
        run_git(&["commit", "-q", "-m", "fixture"]);
        repo
    }

    /// The same finding as `valid_payload`, moved to another file and line with
    /// a verbatim quote. Used to build a submission that cites a file of the
    /// test repo other than payment.py.
    fn payload_for(path: &str, line: usize, quote: &str) -> Value {
        let mut payload = valid_payload();
        let finding = &mut payload["findings"][0];
        finding["path"] = json!(path);
        finding["line_start"] = json!(line);
        finding["line_end"] = json!(line);
        finding["evidence"] = json!([{"path": path, "line": line, "quote": quote}]);
        payload
    }

    fn valid_payload() -> Value {
        json!({
            "findings": [{
                "pattern_id": "EH02",
                "rule_id": null,
                "path": "payment.py",
                "line_start": 17,
                "line_end": 19,
                "facts": {
                    "failure_point": "persistence",
                    "failure_effect": "silent_wrong_persisted",
                    "data_class": "money",
                    "blast_radius": "request",
                    "exposure": "unknown",
                    "test_covers_path": "unknown",
                    "observability": "neither",
                    "recoverability": "unknown"
                },
                "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
                "message": "commit failure is swallowed",
                "suggestion": null,
                "confidence": 0.9
            }]
        })
    }

    /// A scripted conversation. Each entry is one round's answer, and the
    /// provider records the whole message list it was handed, so a test can
    /// check both what the model was asked and what it was shown.
    /// A model with a script. The state sits behind `Arc<Mutex<_>>` so the
    /// provider can be cloned into the transport the agent loop drives: the
    /// loop asks the same object for its rounds that the test asserts on
    /// afterwards.
    #[derive(Clone)]
    struct ScriptedProvider {
        responses: std::sync::Arc<
            std::sync::Mutex<
                std::collections::VecDeque<
                    std::result::Result<crate::providers::Completion, ProviderError>,
                >,
            >,
        >,
        /// One entry per round: every message of the conversation at that point,
        /// flattened. A test looks for a sentence the model was told.
        prompts: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        messages: std::sync::Arc<std::sync::Mutex<Vec<Vec<Value>>>>,
        /// Whether a submission as the very first round is answered with a read
        /// first. A model that submits without having read anything is refused,
        /// so most tests want the read for free and only the tests about that
        /// refusal turn it off.
        auto_read: bool,
    }

    impl ScriptedProvider {
        fn new(
            responses: Vec<std::result::Result<crate::providers::Completion, ProviderError>>,
        ) -> Self {
            Self {
                responses: std::sync::Arc::new(std::sync::Mutex::new(responses.into())),
                prompts: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                messages: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                auto_read: true,
            }
        }

        /// The same, but the model never reads anything on its own.
        fn without_auto_read(
            responses: Vec<std::result::Result<crate::providers::Completion, ProviderError>>,
        ) -> Self {
            Self {
                auto_read: false,
                ..Self::new(responses)
            }
        }

        /// How many rounds the model was asked for.
        fn round_count(&self) -> usize {
            self.prompts.lock().unwrap().len()
        }

        /// The tool results the model was shown, in order.
        fn tool_results(&self) -> Vec<String> {
            self.messages
                .lock()
                .unwrap()
                .iter()
                .flatten()
                .filter(|message| message["role"] == "tool")
                .map(|message| message["content"].as_str().unwrap_or_default().to_string())
                .collect()
        }
    }

    #[async_trait::async_trait]
    impl ReviewProvider for ScriptedProvider {
        async fn review_round(
            &self,
            messages: &[Value],
        ) -> std::result::Result<crate::providers::Completion, ProviderError> {
            self.scripted_round(messages)
        }

        /// The review runs on Thegan's loop, which owns its own provider; this
        /// hands it the scripted one.
        fn thegan_provider(&self) -> Option<thegan::agent::Provider> {
            Some(thegan::agent::Provider::with_transport(std::sync::Arc::new(
                self.clone(),
            )))
        }

        fn name(&self) -> &'static str {
            "openrouter"
        }

        fn model(&self) -> &str {
            "deepseek/deepseek-v4.1-flash"
        }
    }

    impl ScriptedProvider {
        /// One scripted round: record what the model was shown, then answer
        /// with the next response — or with a read, if the script's next move
        /// is a submission that has read nothing yet.
        fn scripted_round(
            &self,
            messages: &[Value],
        ) -> std::result::Result<crate::providers::Completion, ProviderError> {
            self.messages.lock().unwrap().push(messages.to_vec());
            self.prompts.lock().unwrap().push(
                messages
                    .iter()
                    .map(|message| {
                        message["content"]
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| message.to_string())
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            let next = {
                let responses = self.responses.lock().unwrap();
                responses.front().map(|response| {
                    response
                        .as_ref()
                        .map(|completion| {
                            completion.raw_response["choices"][0]["message"]["tool_calls"][0]
                                ["function"]["name"]
                                .as_str()
                                .unwrap_or_default()
                                == crate::providers::TOOL_NAME
                        })
                        .unwrap_or(false)
                })
            };
            // A model that submits as its first move has read nothing; the loop
            // refuses that. Most tests are not about the refusal, so this
            // provider reads one file first and lets the script continue.
            let read_something = messages
                .iter()
                .any(|message| message.get("role").and_then(Value::as_str) == Some("tool"));
            if self.auto_read && next == Some(true) && !read_something {
                return Ok(read_round("payment.py", 1, 28));
            }
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted provider has no response left")
        }
    }

    /// The scripted provider as Thegan's transport: the loop asks it for a
    /// round, and it answers with the scripted one. This is what lets the
    /// review tests run on Thegan's loop without a network.
    impl thegan::agent::Transport for ScriptedProvider {
        fn label(&self) -> &'static str {
            "scripted"
        }

        fn model(&self) -> &str {
            "deepseek/deepseek-v4.1-flash"
        }

        fn complete<'a>(
            &'a self,
            messages: &'a [thegan::agent::Message],
            _tools: &'a [Value],
        ) -> thegan::agent::TurnFuture<'a> {
            Box::pin(async move { self.round(messages) })
        }

        fn stream<'a>(
            &'a self,
            messages: &'a [thegan::agent::Message],
            _tools: &'a [Value],
            on_text: &'a mut (dyn FnMut(&str) + Send),
        ) -> thegan::agent::TurnFuture<'a> {
            Box::pin(async move {
                let (message, usage) = self.round(messages)?;
                let text = message.text_content();
                if !text.is_empty() {
                    on_text(&text);
                }
                Ok((message, usage))
            })
        }
    }

    impl ScriptedProvider {
        /// One round, in Thegan's shapes.
        fn round(
            &self,
            incoming: &[thegan::agent::Message],
        ) -> std::result::Result<(thegan::agent::Message, thegan::agent::Usage), String> {
            let as_values: Vec<Value> = incoming
                .iter()
                .map(|message| serde_json::to_value(message).unwrap_or(Value::Null))
                .collect();
            let completion = self
                .scripted_round(&as_values)
                .map_err(|error| error.to_string())?;
            let raw = &completion.raw_response;
            let mut message = raw
                .pointer("/choices/0/message")
                .cloned()
                .unwrap_or_else(|| json!({ "content": "" }));
            if message.get("role").is_none() {
                message["role"] = json!("assistant");
            }
            let message: thegan::agent::Message =
                serde_json::from_value(message).map_err(|error| error.to_string())?;
            let usage = completion.usage.clone().unwrap_or_else(|| json!({}));
            Ok((
                message,
                thegan::agent::Usage {
                    prompt_tokens: usage.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0),
                    completion_tokens: usage
                        .get("completion_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    total_tokens: usage.get("total_tokens").and_then(Value::as_u64).unwrap_or(0),
                    cost: usage.get("cost").and_then(Value::as_f64),
                },
            ))
        }
    }


    fn missing_tool_error(content: &str) -> ProviderError {
        ProviderError::missing_tool_call(&json!({
            "id": "gen-free-text",
            "model": "deepseek/deepseek-v4.1-flash",
            "choices": [{"message": {"content": content}}]
        }))
    }

    #[tokio::test]
    async fn retries_a_missing_tool_call_and_preserves_diagnostics() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // The first answer is a tool call that does not exist, so the round is
        // answered with a correction; the second one reads, the third submits.
        let provider = ScriptedProvider::new(vec![
            Err(missing_tool_error("I cannot review this.")),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&test_options(repo.path(), output.path()))
            .await
            .unwrap();
        assert_eq!(outcome.run.protocol_retries, 1);
        assert_eq!(outcome.run.repair_attempts, 0);
        assert_eq!(outcome.coverage.as_ref().unwrap().units[0].attempts, 2);
        assert_eq!(
            outcome.coverage.as_ref().unwrap().units[0].protocol_retries,
            1
        );

        let prompts = provider.prompts.lock().unwrap();
        assert_eq!(prompts.len(), 3);
        assert!(prompts[1].contains("could not be accepted"));
        assert!(prompts[1].contains("Call a tool"));

        let unit_dir = output.path().join("units/unit-001");
        let first_response: Value = serde_json::from_str(
            &std::fs::read_to_string(unit_dir.join("attempt-1-response.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            first_response["choices"][0]["message"]["content"],
            "I cannot review this."
        );
        assert!(unit_dir.join("attempt-2-response.json").is_file());
        assert!(unit_dir.join("attempt-2-payload.json").is_file());
        let status: Value =
            serde_json::from_str(&std::fs::read_to_string(unit_dir.join("status.json")).unwrap())
                .unwrap();
        assert_eq!(status["status"], "ok");
        assert_eq!(status["attempts"][0]["outcome"], "provider_error");
        assert_eq!(
            status["attempts"][0]["provider_error"]["kind"],
            "missing_tool_call"
        );
        assert_eq!(status["attempts"][0]["purpose"], "agentic");
        assert_eq!(status["attempts"][1]["purpose"], "tool_retry");
        assert!(!output.path().join("error.json").exists());
    }

    #[tokio::test]
    async fn failed_unit_writes_error_and_partial_artifacts() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Err(missing_tool_error("first refusal")),
            Err(missing_tool_error("second refusal")),
        ]);
        let result = Reviewer::new(&provider)
            .run(&test_options(repo.path(), output.path()))
            .await;
        let error = match result {
            Ok(_) => panic!("expected review to fail"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("review unit 1"));

        let error_report: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("error.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(error_report["status"], "error");
        assert_eq!(error_report["stage"], "review_unit");
        assert_eq!(error_report["unit"], 1);
        assert_eq!(error_report["units_completed"], 0);
        assert_eq!(error_report["provider_error"]["kind"], "missing_tool_call");
        assert_eq!(
            error_report["provider_error"]["response"]["choices"][0]["message"]["content"],
            "second refusal"
        );
        assert_eq!(error_report["attempts"].as_array().unwrap().len(), 2);

        let progress: ProgressReport = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("progress.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(progress.status, "error");
        assert_eq!(progress.current_unit, Some(1));
        assert_eq!(progress.protocol_retries, 1);
        assert!(progress.error.unwrap().contains("did not call"));
        assert!(output.path().join("findings.raw.partial.json").is_file());
        assert!(!output.path().join("findings.scored.json").exists());
        assert!(output
            .path()
            .join("units/unit-001/attempt-2-response.json")
            .is_file());
    }

    #[tokio::test]
    async fn invalid_submission_uses_the_repair_path_not_the_tool_retry() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let mut bad = valid_payload();
        bad["findings"][0]["evidence"][0]["quote"] = json!("not the source");
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(crate::providers::TOOL_NAME, bad)),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&test_options(repo.path(), output.path()))
            .await
            .unwrap();
        assert_eq!(outcome.run.protocol_retries, 0);
        assert_eq!(outcome.run.repair_attempts, 1);
        assert_eq!(outcome.coverage.as_ref().unwrap().units[0].attempts, 2);
        assert!(outcome.coverage.as_ref().unwrap().units[0].repaired);
        let prompts = provider.prompts.lock().unwrap();
        // Round 0 is the inventory, round 1 the automatic read, round 2 the
        // repair prompt.
        assert!(prompts[2].contains("The previous submission was invalid"));
        assert!(prompts[2].contains("quote does not match"));
        // The repair prompt carries the real line, not only the model's quote.
        assert!(prompts[2].contains("Real source lines for the rejected evidence"));
        assert!(prompts[2].contains("payment.py:19 is exactly \"        pass\""));
    }

    #[tokio::test]
    async fn a_second_repair_round_is_offered_by_default() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let mut bad = valid_payload();
        bad["findings"][0]["evidence"][0]["quote"] = json!("not the source");
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(crate::providers::TOOL_NAME, bad.clone())),
            Ok(tool_round(crate::providers::TOOL_NAME, bad)),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&test_options(repo.path(), output.path()))
            .await
            .unwrap();
        assert_eq!(outcome.run.repair_attempts, 1);
        let coverage = outcome.coverage.unwrap();
        assert_eq!(coverage.units[0].attempts, 3);
        assert!(coverage.units[0].repaired);
        let prompts = provider.prompts.lock().unwrap();
        assert_eq!(prompts.len(), 4);
        assert!(prompts[3].contains("The previous submission was invalid"));
    }

    #[tokio::test]
    async fn zero_max_repairs_fails_the_first_invalid_submission() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let mut bad = valid_payload();
        bad["findings"][0]["evidence"][0]["quote"] = json!("not the source");
        let provider =
            ScriptedProvider::new(vec![Ok(tool_round(crate::providers::TOOL_NAME, bad))]);
        let mut options = test_options(repo.path(), output.path());
        options.max_repairs = 0;
        let result = Reviewer::new(&provider).run(&options).await;
        let error = match result {
            Ok(_) => panic!("expected review to fail"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("after 0 repair attempt(s)"));
        // Inventory, the automatic read, then the one rejected submission.
        assert_eq!(provider.round_count(), 2);
    }

    #[tokio::test]
    async fn exhausting_the_repair_budget_names_how_many_were_spent() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let mut bad = valid_payload();
        bad["findings"][0]["evidence"][0]["quote"] = json!("not the source");
        // Three *different* invalid submissions: the identical-call guard would
        // otherwise stop the unit before the repair budget is spent.
        let mut second = bad.clone();
        second["findings"][0]["message"] = json!("second attempt");
        let mut third = bad.clone();
        third["findings"][0]["message"] = json!("third attempt");
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(crate::providers::TOOL_NAME, bad)),
            Ok(tool_round(crate::providers::TOOL_NAME, second)),
            Ok(tool_round(crate::providers::TOOL_NAME, third)),
        ]);
        let result = Reviewer::new(&provider)
            .run(&test_options(repo.path(), output.path()))
            .await;
        let error = match result {
            Ok(_) => panic!("expected review to fail"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("after 2 repair attempt(s)"));

        let error_report: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("error.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(error_report["attempts"].as_array().unwrap().len(), 3);
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(status["status"], "error");
        assert_eq!(status["validation_errors"].as_array().unwrap().len(), 1);
        // Inventory, the automatic read, then three rejected submissions.
        assert_eq!(provider.round_count(), 4);
    }

    #[tokio::test]
    async fn an_escape_only_difference_is_no_longer_a_failed_unit() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // The file holds `—` escaped as `\u{2014}`; the model wrote the dash.
        std::fs::write(
            repo.path().join("payment.py"),
            "def load():\n    return \"exit \\u{2014} crash\"\n",
        )
        .unwrap();
        let provider = ScriptedProvider::new(vec![Ok(tool_round(
            crate::providers::TOOL_NAME,
            json!({
                "findings": [{
                    "pattern_id": "EH12",
                    "rule_id": null,
                    "path": "payment.py",
                    "line_start": 2,
                    "line_end": 2,
                    "facts": {
                        "failure_point": "unknown",
                        "failure_effect": "unknown",
                        "data_class": "unknown",
                        "blast_radius": "unknown",
                        "exposure": "unknown",
                        "test_covers_path": "unknown",
                        "observability": "neither",
                        "recoverability": "unknown"
                    },
                    "evidence": [{"path": "payment.py", "line": 2, "quote": "    return \"exit — crash\""}],
                    "message": "context is erased",
                    "suggestion": null,
                    "confidence": 0.4
                }]
            }),
        ))]);
        let outcome = Reviewer::new(&provider)
            .run(&test_options(repo.path(), output.path()))
            .await
            .unwrap();
        assert_eq!(outcome.run.repair_attempts, 0);
        assert_eq!(outcome.report.findings.len(), 1);
    }

    #[tokio::test]
    async fn http_errors_are_not_retried_and_keep_the_response_body() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![Err(ProviderError::http(
            429,
            "rate limited by upstream".into(),
        ))]);
        let result = Reviewer::new(&provider)
            .run(&test_options(repo.path(), output.path()))
            .await;
        let error = match result {
            Ok(_) => panic!("expected review to fail"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("HTTP 429"));
        assert_eq!(provider.round_count(), 1);
        let error_report: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("error.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(error_report["provider_error"]["kind"], "http_status");
        assert_eq!(error_report["provider_error"]["http_status"], 429);
        assert_eq!(
            error_report["provider_error"]["response_text"],
            "rate limited by upstream"
        );
        assert_eq!(
            std::fs::read_to_string(output.path().join("units/unit-001/attempt-1-response.txt"))
                .unwrap(),
            "rate limited by upstream"
        );
    }

    #[tokio::test]
    async fn successful_run_writes_progress_and_unit_artifacts() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![Ok(tool_round(
            crate::providers::TOOL_NAME,
            valid_payload(),
        ))]);
        let outcome = Reviewer::new(&provider)
            .run(&test_options(repo.path(), output.path()))
            .await
            .unwrap();
        assert_eq!(outcome.run.findings, 1);
        assert_eq!(outcome.run.protocol_retries, 0);
        let progress: ProgressReport = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("progress.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(progress.status, "ok");
        assert_eq!(progress.units_total, 1);
        assert_eq!(progress.units_completed, 1);
        assert_eq!(progress.findings, 1);
        assert_eq!(progress.current_unit, None);
        assert!(progress.error.is_none());
        assert!(output.path().join("findings.scored.json").is_file());
        assert!(output
            .path()
            .join("units/unit-001/attempt-1-response.json")
            .is_file());
        // The run environment is recorded so two runs can be proven identical.
        assert_eq!(
            outcome.run.environment.requested_model,
            "deepseek/deepseek-v4.1-flash"
        );
        assert!(outcome.run.environment.policy_sha256.starts_with("sha256:"));
        assert!(outcome.run.environment.repo_tree.is_some());
        assert!(outcome.run.environment.repo_head.is_some());
        assert!(outcome.run.environment.started_at.ends_with('Z'));
        assert!(outcome.run.environment.finished_at.ends_with('Z'));
    }

    #[tokio::test]
    async fn findings_jsonl_records_anchor_priority_and_origin() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![Ok(tool_round(
            crate::providers::TOOL_NAME,
            valid_payload(),
        ))]);
        Reviewer::new(&provider)
            .run(&test_options(repo.path(), output.path()))
            .await
            .unwrap();
        let text = std::fs::read_to_string(output.path().join("findings.jsonl")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1);
        let record: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(record["path"], "payment.py");
        assert_eq!(record["pattern_id"], "EH02");
        assert_eq!(record["line_start"], 17);
        assert_eq!(record["priority"], "P1");
        // The origin ties the finding back to the unit and the accepted attempt.
        assert_eq!(record["unit"], 1);
        assert_eq!(record["attempt"], 1);
        assert_eq!(record["attempt_purpose"], "agentic");
        assert!(record["message_sha256"].as_str().unwrap().len() == 64);
    }

    #[tokio::test]
    async fn findings_jsonl_marks_findings_that_needed_a_protocol_retry() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Err(missing_tool_error("{\"findings\":[]}")),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        Reviewer::new(&provider)
            .run(&test_options(repo.path(), output.path()))
            .await
            .unwrap();
        let text = std::fs::read_to_string(output.path().join("findings.jsonl")).unwrap();
        let record: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(record["attempt"], 2);
        assert_eq!(record["attempt_purpose"], "tool_retry");
    }

    #[tokio::test]
    async fn run_records_the_model_returned_by_the_provider() {
        let repo = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir().unwrap();
        let run_git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "errwise@example.invalid"]);
        run_git(&["config", "user.name", "Errwise Test"]);
        std::fs::write(
            repo.path().join("payment.py"),
            include_str!("../tests/fixtures/source/payment.py"),
        )
        .unwrap();
        run_git(&["add", "payment.py"]);
        run_git(&["commit", "-q", "-m", "fixture"]);

        let options = ReviewOptions {
            repo: repo.path().to_path_buf(),
            mode: ReviewMode::Repo,
            scope: None,
            extend_prompt: None,
            policy_path: None,
            output_dir: output.path().to_path_buf(),
            artefacts: ArtefactMode::default(),
            rules: None,
            baseline_path: None,
            include: vec!["**".into()],
            exclude: default_excludes(),
            max_file_bytes: 200_000,
            max_unit_chars: 60_000,
            context_lines: 30,
            max_units: 10,
            fail_on: vec![Priority::P0, Priority::P1],
            baseline_aware: false,
            max_repairs: 2,
            sampling: SamplingOptions::default(),
            max_steps: DEFAULT_MAX_STEPS,
            refute: RefuteOptions::default(),
        };
        let provider = ScriptedProvider::new(vec![Ok(tool_round(
            crate::providers::TOOL_NAME,
            valid_payload(),
        ))]);
        let outcome = Reviewer::new(&provider).run(&options).await.unwrap();
        assert_eq!(outcome.run.model, "deepseek/deepseek-v4.1-flash");
        assert_eq!(outcome.run.protocol_retries, 0);
        let on_disk: RunReport =
            serde_json::from_str(&std::fs::read_to_string(output.path().join("run.json")).unwrap())
                .unwrap();
        assert_eq!(on_disk.model, "deepseek/deepseek-v4.1-flash");
        assert_eq!(on_disk.findings, 1);
    }
    #[tokio::test]
    async fn an_extended_prompt_reaches_the_model_and_the_run_record() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let extension_dir = tempfile::tempdir().unwrap();
        let extension_path = extension_dir.path().join("rules.md");
        let rule = "Extra rule: in Rust, a `?` on a poisoned Mutex must be reported as EH02.";
        std::fs::write(&extension_path, rule).unwrap();

        let provider = ScriptedProvider::new(vec![Ok(tool_round(
            crate::providers::TOOL_NAME,
            valid_payload(),
        ))]);
        let options = ReviewOptions {
            extend_prompt: Some(extension_path.clone()),
            ..test_options(repo.path(), output.path())
        };
        let outcome = Reviewer::new(&provider).run(&options).await.unwrap();

        // The extension was really sent, and after the built-in prompt: the
        // system message is the first message and carries both.
        let messages = provider.messages.lock().unwrap();
        let system = messages[0][0]["content"].as_str().unwrap().to_string();
        assert!(
            system.contains("EH01..EH12 only"),
            "built-in prompt missing"
        );
        assert!(system.contains(rule), "extension not sent");
        assert!(
            system.find("EH01..EH12 only").unwrap() < system.find(rule).unwrap(),
            "the built-in prompt must come first"
        );
        drop(messages);

        // The run record names the prompt generation, hashes what was sent, and
        // points at the file it came from.
        let record: Value =
            serde_json::from_str(&std::fs::read_to_string(output.path().join("run.json")).unwrap())
                .unwrap();
        assert_eq!(record["prompt_id"], "error-handling-v3+ext");
        assert_eq!(
            record["agentic_prompt_sha256"],
            outcome.run.environment.agentic_prompt_sha256
        );
        let extension = &record["prompt_extension"];
        assert_eq!(
            extension["path"].as_str().unwrap(),
            extension_path.display().to_string()
        );
        assert!(extension["sha256"].as_str().unwrap().starts_with("sha256:"));
    }

    #[tokio::test]
    async fn an_extended_run_is_not_confused_with_a_builtin_one() {
        // Two runs over the same repository: one built-in, one extended. They
        // must differ in prompt id and prompt digest, and agree on everything
        // else, so a comparison can tell which rules produced the findings.
        let repo = test_repo();
        let extension_dir = tempfile::tempdir().unwrap();
        let extension_path = extension_dir.path().join("rules.md");
        std::fs::write(
            &extension_path,
            "Extra rule: report unwrap on a lock as EH07.",
        )
        .unwrap();

        let plain_output = tempfile::tempdir().unwrap();
        let plain_provider = ScriptedProvider::new(vec![Ok(tool_round(
            crate::providers::TOOL_NAME,
            valid_payload(),
        ))]);
        let plain = Reviewer::new(&plain_provider)
            .run(&test_options(repo.path(), plain_output.path()))
            .await
            .unwrap();

        let extended_output = tempfile::tempdir().unwrap();
        let extended_provider = ScriptedProvider::new(vec![Ok(tool_round(
            crate::providers::TOOL_NAME,
            valid_payload(),
        ))]);
        let extended = Reviewer::new(&extended_provider)
            .run(&ReviewOptions {
                extend_prompt: Some(extension_path.clone()),
                ..test_options(repo.path(), extended_output.path())
            })
            .await
            .unwrap();

        assert_eq!(plain.run.environment.prompt_id, "error-handling-v3");
        assert_eq!(extended.run.environment.prompt_id, "error-handling-v3+ext");
        assert_ne!(
            plain.run.environment.agentic_prompt_sha256,
            extended.run.environment.agentic_prompt_sha256
        );
        assert!(plain.run.environment.prompt_extension.is_none());
        assert!(extended.run.environment.prompt_extension.is_some());
        // The scope, schema and policy are untouched by the extension.
        assert_eq!(plain.run.environment.scope, extended.run.environment.scope);
        assert_eq!(
            plain.run.environment.schema_sha256,
            extended.run.environment.schema_sha256
        );
        assert_eq!(
            plain.run.environment.policy_sha256,
            extended.run.environment.policy_sha256
        );
    }

    #[tokio::test]
    async fn a_broken_extension_fails_the_run_before_any_model_call() {
        // A missing extension file must not silently review without the rules
        // the user asked for.
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let missing = std::env::temp_dir().join("errwise-no-such-extension-file.md");
        let _ = std::fs::remove_file(&missing);
        let provider = ScriptedProvider::new(vec![Ok(tool_round(
            crate::providers::TOOL_NAME,
            valid_payload(),
        ))]);
        let result = Reviewer::new(&provider)
            .run(&ReviewOptions {
                extend_prompt: Some(missing),
                ..test_options(repo.path(), output.path())
            })
            .await;
        let error = match result {
            Ok(_) => panic!("expected the run to fail"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("read prompt extension"));
        assert_eq!(provider.round_count(), 0, "no model call may happen");
    }

    /// One round that calls `name` with `arguments`.
    fn tool_round(name: &str, arguments: Value) -> crate::providers::Completion {
        crate::providers::Completion {
            payload: Value::Null,
            usage: Some(json!({"total_tokens": 7})),
            model: "deepseek/deepseek-v4.1-flash".into(),
            metadata: Default::default(),
            raw_response: json!({"choices": [{"message": {"tool_calls": [{
                "function": {"name": name, "arguments": arguments.to_string()}
            }]}}]}),
        }
    }

    /// One round that reads a range of a file of the unit.
    fn read_round(path: &str, start: usize, end: usize) -> crate::providers::Completion {
        tool_round(
            crate::providers::READ_FILE_TOOL_NAME,
            json!({"path": path, "line_start": start, "line_end": end}),
        )
    }

    /// One round that answers with prose and no tool call.
    fn prose_round(text: &str) -> crate::providers::Completion {
        crate::providers::Completion {
            payload: Value::Null,
            usage: Some(json!({"total_tokens": 3})),
            model: "deepseek/deepseek-v4.1-flash".into(),
            metadata: Default::default(),
            raw_response: json!({
                "id": "gen-prose",
                "model": "deepseek/deepseek-v4.1-flash",
                "choices": [{"message": {"content": text}}]
            }),
        }
    }

    #[test]
    fn round_summary_counts_each_round_kind() {
        let mut next = 0usize;
        let mut step = |tool: &str, rejected: bool| {
            next += 1;
            AgenticStep {
                step: next,
                tool: tool.into(),
                arguments: json!({}),
                result: "r".into(),
                model: Some("m".into()),
                // The usage lives on the round, not on the attempt: a failed
                // attempt records no usage of its own, so the summary has to sum
                // the rounds or it reports zero tokens for a paid-for run.
                usage: (next == 1).then(|| json!({"total_tokens": 100, "cost": 0.5})),
                metadata: None,
                rejected: rejected.then(|| "no".to_string()),
                context: false,
            }
        };
        let attempts = vec![UnitAttempt {
            attempt: 1,
            purpose: "agentic".into(),
            outcome: "valid".into(),
            model: Some("m".into()),
            usage: Some(json!({"total_tokens": 100, "cost": 0.5})),
            metadata: None,
            response_file: None,
            payload_file: None,
            provider_error: None,
            validation_errors: Vec::new(),
            raw_response: None,
            payload: None,
            agentic_steps: vec![
                step("read_file", false),
                step("search", false),
                step("list_files", false),
                step("text", true),
                step("truncated", true),
                step("compact", false),
                step("transport", true),
                step("stall", true),
                step("submit_findings", false),
            ],
        }];
        let summary = round_summary(&attempts);
        assert_eq!(summary["rounds"], 9);
        assert_eq!(summary["reads"], 1);
        assert_eq!(summary["searches"], 1);
        assert_eq!(summary["lists"], 1);
        assert_eq!(summary["prose_rounds"], 1);
        assert_eq!(summary["truncated_rounds"], 1);
        assert_eq!(summary["compactions"], 1);
        assert_eq!(summary["transport_retries"], 1);
        assert_eq!(summary["stalls"], 1);
        assert_eq!(summary["rejected_rounds"], 4);
        assert_eq!(summary["tokens"], 100);
        assert_eq!(summary["cost"], 0.5);
        assert_eq!(summary["models"], json!(["m"]));
    }

    #[test]
    fn round_summary_of_a_unit_with_no_rounds_is_all_zeroes() {
        let summary = round_summary(&[]);
        assert_eq!(summary["rounds"], 0);
        assert_eq!(summary["tokens"], 0);
        // No cost key when the provider reported none, rather than a fake 0.0.
        assert!(summary.get("cost").is_none());
    }

    #[tokio::test]
    async fn a_review_reads_then_submits_and_records_every_round() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .unwrap();

        assert_eq!(outcome.run.findings, 1);
        assert_eq!(provider.round_count(), 2);
        // The read result must have reached the model, otherwise the round was
        // decorative.
        let results = provider.tool_results();
        assert_eq!(results.len(), 1);
        assert!(results[0].contains("db.commit()"));
        assert!(results[0].contains("--- payment.py lines 14-20 ---"));

        // Both rounds are on the record, with their tool and arguments.
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(status["status"], "ok");
        // The computed summary separates the round kinds without post-processing.
        assert_eq!(status["summary"]["rounds"], 2);
        assert_eq!(status["summary"]["reads"], 1);
        assert_eq!(status["summary"]["searches"], 0);
        assert_eq!(status["summary"]["truncated_rounds"], 0);
        assert_eq!(status["summary"]["compactions"], 0);
        let steps = status["attempts"][0]["agentic_steps"].as_array().unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0]["tool"], "read_file");
        assert_eq!(steps[0]["arguments"]["line_start"], 14);
        assert_eq!(steps[1]["tool"], "submit_findings");
        assert_eq!(steps[1]["result"], "accepted");
        // The submission attempt keeps its own usage and transport facts.
        assert_eq!(status["attempts"][0]["outcome"], "valid");
        assert_eq!(status["attempts"][0]["purpose"], "agentic");

        // The mode is part of the run record, and the round budget is visible.
        let run: RunReport =
            serde_json::from_str(&std::fs::read_to_string(output.path().join("run.json")).unwrap())
                .unwrap();
        assert!(run.environment.agentic);
        assert_eq!(run.environment.max_steps, 50);
        // The run records the digest of the prompt it actually sent, because the
        // prompt is part of the experiment.
        assert!(run.environment.agentic_prompt_sha256.starts_with("sha256:"));
    }

    #[tokio::test]
    async fn the_round_trace_records_every_round_with_its_cost() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let _ = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .unwrap();

        // The trace is written per unit, next to the artifacts, and is valid
        // JSONL: one object per round, in order.
        let trace =
            std::fs::read_to_string(output.path().join("units/unit-001/rounds.jsonl")).unwrap();
        let lines: Vec<Value> = trace
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);

        // The read round carries what the live log needs and what analysis
        // later needs: the call, its result size, the tokens and running cost.
        assert_eq!(lines[0]["round"], 1);
        assert_eq!(lines[0]["unit"], 1);
        assert_eq!(lines[0]["tool"], "read_file");
        assert_eq!(lines[0]["arguments"]["path"], "payment.py");
        assert!(lines[0]["result_bytes"].as_u64().unwrap() > 0);
        assert_eq!(lines[0]["model"], "deepseek/deepseek-v4.1-flash");
        assert_eq!(lines[0]["total_tokens"], 7);
        assert_eq!(lines[0]["tokens_cumulative"], 7);
        assert_eq!(lines[0]["reads"], 1);
        assert!(lines[0]["read_bytes"].as_u64().unwrap() > 0);
        assert_eq!(lines[0]["read_paths"], json!(["payment.py"]));
        // A unit-scoped run used none of the caller context: the trace and the
        // run record both have to say so, otherwise a later comparison cannot
        // tell the two behaviours apart.
        assert_eq!(lines[0]["context_bytes"], 0);
        assert_eq!(lines[0]["context_rounds"], 0);
        assert_eq!(lines[0]["context_read_paths"], json!([]));
        assert!(lines[0]["context_tokens"].as_u64().unwrap() > 0);

        // The submission round is in the same trace, so a run that ended in a
        // unit failure can be read round by round without the JSON artifacts.
        assert_eq!(lines[1]["tool"], "submit_findings");
        assert_eq!(lines[1]["tokens_cumulative"], 14);
        // A round reports its own duration; the field must be present and
        // numeric even when a round is instantaneous in a test.
        assert!(lines[1]["duration_ms"].is_u64());
    }

    #[tokio::test]
    async fn a_transport_failure_is_retried_instead_of_failing_the_unit() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // The transport dies twice — exactly what killed the rust campaign
        // after twenty-eight good rounds — and the third call succeeds. Without
        // the retry the whole unit, and its paid-for reading, would be lost.
        let provider = ScriptedProvider::new(vec![
            Err(ProviderError::transport(
                "read provider response: error decoding response body",
            )),
            Err(ProviderError::transport(
                "read provider response: connection reset",
            )),
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .unwrap();

        assert_eq!(outcome.run.findings, 1);
        // Four calls: two failures, one read, one submission. The unit survived
        // a failure that used to abort it.
        assert_eq!(provider.round_count(), 4);
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(status["summary"]["transport_retries"], 2);
        // The retries are on the record at the head of the round list, before
        // the read that followed them.
        let steps = status["attempts"].as_array().unwrap().last().unwrap()["agentic_steps"]
            .as_array()
            .unwrap();
        assert_eq!(steps[0]["tool"], "transport");
        assert_eq!(steps[1]["tool"], "transport");
        assert_eq!(steps[2]["tool"], "read_file");
    }

    #[tokio::test]
    async fn the_round_budget_is_a_hard_stop() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // Three rounds that all read, budget 3: the model never submits.
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 1, "line_end": 2}),
            )),
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 3, "line_end": 4}),
            )),
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 5, "line_end": 6}),
            )),
        ]);
        let result = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 3))
            .await;
        let error = match result {
            Ok(_) => panic!("expected the round budget to fail the unit"),
            Err(error) => error,
        };
        assert!(
            format!("{error:#}").contains("used all 3 round(s)"),
            "{error:#}"
        );
        let progress: ProgressReport = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("progress.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(progress.status, "error");
        assert_eq!(progress.current_unit, Some(1));
        // The budget stop leaves the three spent rounds on the record.
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        let attempts = status["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0]["outcome"], "agentic_abort");
        assert_eq!(attempts[0]["agentic_steps"].as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_read_outside_the_unit_is_refused_and_the_model_can_recover() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "elsewhere.py", "line_start": 1, "line_end": 5}),
            )),
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 1, "line_end": 28}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .unwrap();
        assert_eq!(outcome.run.findings, 1);
        let results = provider.tool_results();
        assert!(results[0].contains("neither part of this unit"));
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        // The refused read is recorded as refused, so a recovery does not hide
        // the mistake.
        let steps = status["attempts"][0]["agentic_steps"].as_array().unwrap();
        assert_eq!(
            steps[0]["rejected"],
            "elsewhere.py is neither part of this unit nor a file of this review; files of this unit: ledger.py, payment.py. Use search with scope \"repo\" to find the callers of a file of this unit"
        );
    }

    /// Options that split the fixture in two units: `ledger.py` is unit 1,
    /// `payment.py` unit 2. While unit 1 reviews its own file, the other file is
    /// reachable only as caller context — which is exactly the shape of the new
    /// contract.
    fn caller_context_options(repo: &Path, output: &Path) -> ReviewOptions {
        ReviewOptions {
            max_unit_chars: 300,
            ..test_options(repo, output)
        }
    }

    /// The new contract end to end: the first unit searches the repository for a
    /// caller, reads it as context, and reports nothing on it.
    #[tokio::test]
    async fn a_caller_read_supports_a_finding_but_never_holds_one() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            // Unit 1 reviews ledger.py and has to look outside for its caller.
            Ok(read_round("ledger.py", 1, 3)),
            Ok(tool_round(
                "search",
                json!({"pattern": "def charge_card", "scope": "repo"}),
            )),
            Ok(read_round("payment.py", 6, 11)),
            Ok(tool_round(
                crate::providers::TOOL_NAME,
                json!({"findings": []}),
            )),
            // Unit 2 reviews payment.py and submits the finding.
            Ok(read_round("payment.py", 1, 28)),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&caller_context_options(repo.path(), output.path()))
            .await
            .unwrap();
        assert_eq!(
            outcome.run.units, 2,
            "the fixture must split into two units"
        );
        assert_eq!(outcome.run.findings, 1);
        let joined = provider.tool_results().join("\n");
        // The repository scope found the file the unit does not contain: the
        // search result names every file of the run, not only the unit's own.
        assert!(joined.contains("payment.py:6:"), "{joined}");
        // Reading it is marked as caller context, not as reviewed source.
        assert!(joined.contains("(context) payment.py"), "{joined}");
        assert!(joined.contains("never report on these lines"), "{joined}");
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        // The unit's own read is progress; the search and the caller read are
        // context and are recorded apart from it.
        assert_eq!(status["summary"]["context_rounds"], 2);
        // Only a context round carries the flag; a round inside the unit does
        // not, which keeps the trace free of a field that is false almost always.
        assert!(status["attempts"][0]["agentic_steps"][0]
            .get("context")
            .is_none());
        assert_eq!(status["attempts"][0]["agentic_steps"][1]["context"], true);
        assert_eq!(status["attempts"][0]["agentic_steps"][2]["context"], true);
        assert_eq!(outcome.run.environment.context_rounds, 2);
        assert!(outcome.run.environment.context_read_bytes > 0);
        let coverage = outcome.coverage.as_ref().unwrap();
        assert_eq!(coverage.units[0].context_rounds, 2);
        assert_eq!(
            coverage.units[0].context_paths,
            vec!["payment.py".to_string()]
        );
    }

    /// A finding located on a context file is refused: reading a caller can
    /// support a finding, it can never become the place a finding sits.
    #[tokio::test]
    async fn a_finding_on_a_context_file_is_refused() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // Unit 1 reviews `ledger.py`; the payload points at `payment.py`, which
        // this unit read only as caller context. Each attempt differs, otherwise
        // the identical-call guard would stop the unit before the repair budget
        // is spent and the error would name the wrong problem.
        let mut attempt = valid_payload();
        attempt["findings"][0]["message"] = json!("caller read as the location");
        let mut second = attempt.clone();
        second["findings"][0]["message"] = json!("caller read as the location, again");
        let mut third = attempt.clone();
        third["findings"][0]["message"] = json!("caller read as the location, third time");
        let provider = ScriptedProvider::new(vec![
            Ok(read_round("ledger.py", 1, 3)),
            Ok(read_round("payment.py", 1, 28)),
            Ok(tool_round(crate::providers::TOOL_NAME, attempt)),
            Ok(tool_round(crate::providers::TOOL_NAME, second)),
            Ok(tool_round(crate::providers::TOOL_NAME, third)),
            Ok(tool_round(
                crate::providers::TOOL_NAME,
                json!({"findings": []}),
            )),
        ]);
        let error = match Reviewer::new(&provider)
            .run(&caller_context_options(repo.path(), output.path()))
            .await
        {
            Ok(_) => panic!("a finding on a context file must be refused"),
            Err(error) => error,
        };
        let text = format!("{error:#}");
        assert!(text.contains("only read as caller context"), "{text}");
        // The refusal is on the record of the first attempt, so a later reader
        // can see why the submission did not become a finding.
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        let rejected = status["attempts"][0]["agentic_steps"][2]["result"]
            .as_str()
            .unwrap();
        assert!(
            rejected.contains("only read as caller context"),
            "{rejected}"
        );
    }

    /// In diff mode the changed file is the unit, and the caller of the changed
    /// function is exactly the file that did not change — so the rest of the
    /// filtered repository has to be readable as context, even though the diff
    /// names only one file.
    #[tokio::test]
    async fn a_diff_run_can_read_the_files_the_diff_does_not_name() {
        let repo = test_repo();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["tag", "before"]);
        let payment = repo.path().join("payment.py");
        std::fs::write(
            &payment,
            include_str!("../tests/fixtures/source/payment.py").replace(
                "        db.commit()\n    except Exception:\n        pass",
                "        db.commit()\n        log.debug(\"committed\")\n    except Exception:\n        pass",
            ),
        )
        .unwrap();
        git(&["add", "payment.py"]);
        git(&["commit", "-q", "-m", "touch the commit call"]);

        let output = tempfile::tempdir().unwrap();
        // This test is about reach, not about a finding: an empty submission
        // ends the unit cleanly, so nothing else can fail it.
        let provider = ScriptedProvider::new(vec![
            Ok(read_round("payment.py", 14, 21)),
            // `ledger.py` is untouched by the diff, so it is not part of the
            // unit — but the model needs it to judge the caller.
            Ok(read_round("ledger.py", 1, 3)),
            Ok(tool_round(
                crate::providers::TOOL_NAME,
                json!({"findings": []}),
            )),
        ]);
        let options = ReviewOptions {
            mode: ReviewMode::Diff {
                base: "before".into(),
                head: "HEAD".into(),
            },
            ..test_options(repo.path(), output.path())
        };
        let outcome = Reviewer::new(&provider).run(&options).await.unwrap();
        assert_eq!(outcome.run.mode, "diff");
        assert_eq!(outcome.run.findings, 0);
        let joined = provider.tool_results().join("\n");
        assert!(joined.contains("(context) ledger.py"), "{joined}");
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(status["summary"]["context_rounds"], 1);
    }

    /// The reach set comes from the reviewed revision, not from what happens to
    /// be checked out. A caller that exists at `--head` but has since been
    /// deleted from the worktree is still reachable as context: the diff names
    /// it as neither changed nor present, but the code at the revision under
    /// review calls it.
    #[tokio::test]
    async fn a_diff_run_reaches_a_caller_the_worktree_no_longer_has() {
        let repo = test_repo();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["tag", "before"]);
        let payment = repo.path().join("payment.py");
        std::fs::write(
            &payment,
            include_str!("../tests/fixtures/source/payment.py").replace(
                "        db.commit()\n    except Exception:\n        pass",
                "        db.commit()\n        log.debug(\"committed\")\n    except Exception:\n        pass",
            ),
        )
        .unwrap();
        git(&["add", "payment.py"]);
        git(&["commit", "-q", "-m", "review revision"]);
        git(&["tag", "review"]);
        // The caller is gone from the checked-out tree, but it exists at the
        // revision under review.
        git(&["rm", "-q", "ledger.py"]);
        git(&["commit", "-q", "-m", "delete the caller"]);

        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Ok(read_round("payment.py", 14, 21)),
            Ok(read_round("ledger.py", 1, 3)),
            Ok(tool_round(
                crate::providers::TOOL_NAME,
                json!({"findings": []}),
            )),
        ]);
        let options = ReviewOptions {
            mode: ReviewMode::Diff {
                base: "before".into(),
                head: "review".into(),
            },
            ..test_options(repo.path(), output.path())
        };
        let outcome = Reviewer::new(&provider).run(&options).await.unwrap();
        assert_eq!(outcome.run.findings, 0);
        let joined = provider.tool_results().join("\n");
        assert!(joined.contains("(context) ledger.py"), "{joined}");
    }

    /// The reach set is not a licence to open anything: a file the size guard
    /// dropped from the selected set must not become reachable just because it
    /// is not part of the diff. Before the guard, the diff reach set was
    /// "everything tracked", so a huge untouched file was read whole.
    #[tokio::test]
    async fn a_diff_run_cannot_read_an_untouched_file_above_the_size_guard() {
        let repo = test_repo();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        // A caller the diff does not name, larger than the size guard.
        std::fs::write(repo.path().join("huge.py"), "x".repeat(200_001)).unwrap();
        git(&["add", "huge.py"]);
        git(&["commit", "-q", "-m", "add an untouched caller"]);
        git(&["tag", "before"]);
        let payment = repo.path().join("payment.py");
        std::fs::write(
            &payment,
            include_str!("../tests/fixtures/source/payment.py").replace(
                "        db.commit()\n    except Exception:\n        pass",
                "        db.commit()\n        log.debug(\"committed\")\n    except Exception:\n        pass",
            ),
        )
        .unwrap();
        git(&["add", "payment.py"]);
        git(&["commit", "-q", "-m", "touch the commit call"]);

        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Ok(read_round("payment.py", 14, 21)),
            // The guard should have kept this file out of the reach set.
            Ok(read_round("huge.py", 1, 4)),
            Ok(tool_round(
                crate::providers::TOOL_NAME,
                json!({"findings": []}),
            )),
        ]);
        let options = ReviewOptions {
            mode: ReviewMode::Diff {
                base: "before".into(),
                head: "HEAD".into(),
            },
            ..test_options(repo.path(), output.path())
        };
        let outcome = Reviewer::new(&provider).run(&options).await.unwrap();
        assert_eq!(outcome.run.findings, 0);
        let joined = provider.tool_results().join("\n");
        assert!(
            joined.contains("huge.py is neither part of this unit nor a file of this review"),
            "{joined}"
        );
    }

    #[tokio::test]
    async fn a_stuck_model_is_stopped_by_the_repeat_check() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let read = || {
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 1, "line_end": 5}),
            ))
        };
        let provider = ScriptedProvider::new(vec![read(), read(), read()]);
        let result = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await;
        let error = match result {
            Ok(_) => panic!("expected the repeat check to fail the unit"),
            Err(error) => error,
        };
        assert!(
            format!("{error:#}").contains("repeated the identical read_file call 3 times"),
            "{error:#}"
        );
        // A unit that dies between two submissions must still leave a record:
        // every read round on file, never an empty attempts list.
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(status["status"], "error");
        let attempts = status["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0]["outcome"], "agentic_abort");
        assert_eq!(attempts[0]["purpose"], "agentic");
        let steps = attempts[0]["agentic_steps"].as_array().unwrap();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0]["tool"], "read_file");
        assert_eq!(steps[2]["result"], "repeated identical call");
        assert_eq!(steps[2]["rejected"], "identical tool call repeated");
        // The error report carries the same record, so a failed run is as
        // diagnosable as a successful one.
        let report: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("error.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(report["attempts"][0]["outcome"], "agentic_abort");
        assert_eq!(
            report["attempts"][0]["agentic_steps"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }

    #[tokio::test]
    async fn an_invalid_submission_uses_the_repair_path_in_a_conversation() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let mut bad = valid_payload();
        bad["findings"][0]["evidence"][0]["quote"] = json!("not the source");
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, bad)),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .unwrap();
        assert_eq!(outcome.run.repair_attempts, 1);
        assert_eq!(outcome.run.protocol_retries, 0);
        assert_eq!(outcome.run.findings, 1);
        assert_eq!(0usize, 0);
        // The repair prompt must carry the real source line.
        let last = provider.messages.lock().unwrap().last().cloned().unwrap();
        let repair_prompt = last.last().unwrap()["content"].as_str().unwrap();
        assert!(repair_prompt.contains("payment.py:19 is exactly"));
        assert!(repair_prompt.contains("quote does not match"));
    }

    #[tokio::test]
    async fn prose_without_a_tool_call_is_nudged_and_the_model_recovers() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Ok(prose_round("I will not use tools.")),
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .unwrap();
        // A prose round is not parsed and not counted as a protocol retry: it is
        // answered once with "submit now", and the model recovers.
        assert_eq!(outcome.run.protocol_retries, 0);
        assert_eq!(outcome.run.findings, 1);
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        let steps = status["attempts"][0]["agentic_steps"].as_array().unwrap();
        assert_eq!(steps[0]["tool"], "text");
        assert_eq!(steps[0]["rejected"], "prose instead of a tool call");
        assert_eq!(steps[1]["tool"], "read_file");
        assert_eq!(steps[2]["tool"], "submit_findings");
    }

    #[tokio::test]
    async fn prose_that_never_submits_fails_after_the_nudge_budget() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // Every round is prose: after MAX_SOFT_NUDGES the unit fails rather than
        // looping until the round budget.
        let provider = ScriptedProvider::new(vec![
            Ok(prose_round("still talking")),
            Ok(prose_round("still talking")),
            Ok(prose_round("still talking")),
        ]);
        let error = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .map(|_| ())
            .expect_err("every round was prose");
        assert!(format!("{error:#}").contains("did not call submit_findings"));
    }

    #[tokio::test]
    async fn the_first_message_is_an_inventory_without_source() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 1, "line_end": 28}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .unwrap();

        let messages = provider.messages.lock().unwrap();
        let first = &messages[0];
        // System prompt, then the inventory as the only user message.
        assert_eq!(first[0]["role"], "system");
        assert!(first[0]["content"]
            .as_str()
            .unwrap()
            .contains("Read before you judge"));
        assert_eq!(first[1]["role"], "user");
        let inventory = first[1]["content"].as_str().unwrap();
        assert!(inventory.contains("payment.py"));
        assert!(inventory.contains("28 line(s)"));
        // The whole point: not one line of source in the first message.
        assert!(!inventory.contains("db.commit"));
        assert!(!inventory.contains("\t"));
        assert_eq!(first.len(), 2);
    }

    #[test]
    fn a_file_larger_than_the_unit_cap_is_reviewed_instead_of_refused() {
        // The regression that a single-shot prompt could not survive: a section
        // bigger than `--max-unit-chars` used to abort the whole run, because
        // that text went into the request. Nothing is sent now, so the cap only
        // decides where one unit ends.
        let text = (1..=400)
            .map(|line| format!("line {line} of a long file"))
            .collect::<Vec<_>>()
            .join("\n");
        let selected = vec![SelectedFile {
            path: "huge.py".into(),
            bytes: text.as_bytes().to_vec(),
        }];
        let units = build_units(&selected, &[], None, 0, 1_000).unwrap();
        assert_eq!(units.len(), 1);
        assert!(units[0]
            .inventory
            .contains("huge.py — whole file, 400 line(s)"));
        // The inventory stays small even though the file does not.
        assert!(units[0].inventory.len() < 200);
    }

    #[test]
    fn the_inventory_names_the_lines_under_review_without_the_source() {
        // Diff mode: a one-line hunk of payment.py, context 0, so exactly one
        // line falls under review and the inventory can say so. No repository
        // needed: the diff scope is built from the diff text alone.
        let diff = "diff --git a/payment.py b/payment.py\n--- a/payment.py\n+++ b/payment.py\n@@ -19,1 +19,1 @@\n";
        let scope = crate::validate::DiffScope::from_unified_diff(diff);
        let text = include_str!("../tests/fixtures/source/payment.py");
        let selected = vec![SelectedFile {
            path: "payment.py".into(),
            bytes: text.as_bytes().to_vec(),
        }];
        let units = build_units(&selected, &[], Some(&scope), 0, 100_000).unwrap();
        let inventory = &units[0].inventory;
        assert!(inventory.contains("payment.py — 28 line(s); lines under review: 19-19"));
        assert!(inventory.contains("No source is included in this message"));
        assert!(!inventory.contains("pass"));
        // The unit carries the file, but not one line of its text.
        assert_eq!(units[0].files, vec!["payment.py".to_string()]);
    }

    #[tokio::test]
    async fn a_submission_without_a_read_is_refused() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::without_auto_read(vec![
            // A model that answers from memory: it cites the right line without
            // ever having opened the file.
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .unwrap();
        assert_eq!(outcome.run.findings, 1);
        let results = provider.tool_results();
        assert!(results[0].contains("nothing has been read yet"));
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        let steps = status["attempts"][0]["agentic_steps"].as_array().unwrap();
        assert_eq!(steps[0]["tool"], "submit_findings");
        assert_eq!(steps[0]["result"], "error: nothing has been read yet. Call read_file for the lines you are about to judge, then call submit_findings.");
        assert!(steps[0]["rejected"].is_string());
        assert_eq!(steps[1]["tool"], "read_file");
        assert_eq!(steps[2]["result"], "accepted");
    }

    #[tokio::test]
    async fn a_finding_for_a_file_that_was_never_read_is_refused() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // The unit holds two files; the model reads only one of them and cites
        // the other one with a correct quote it could not have seen.
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(
                crate::providers::TOOL_NAME,
                payload_for("ledger.py", 3, "third line of the ledger"),
            )),
            Ok(tool_round(
                "read_file",
                json!({"path": "ledger.py", "line_start": 1, "line_end": 10}),
            )),
            Ok(tool_round(
                crate::providers::TOOL_NAME,
                payload_for("ledger.py", 3, "third line of the ledger"),
            )),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .unwrap();
        assert_eq!(outcome.run.findings, 1);
        assert_eq!(outcome.run.repair_attempts, 1);
        // The refusal goes back as an ordinary repair prompt, so the model can
        // read the file and submit again instead of losing the unit.
        let messages = provider.messages.lock().unwrap();
        let repair_prompt = messages[2].last().unwrap()["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            repair_prompt.contains("ledger.py has not been read in this unit"),
            "{repair_prompt}"
        );
        // And the rejection is on the record with its reason.
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        let attempts = status["attempts"].as_array().unwrap();
        assert_eq!(attempts[0]["outcome"], "invalid_submission");
        assert!(attempts[0]["validation_errors"][0]
            .as_str()
            .unwrap()
            .contains("has not been read"));
        assert_eq!(attempts[1]["outcome"], "valid");
    }

    #[tokio::test]
    async fn an_unknown_tool_is_reported_and_the_model_can_still_submit() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round("run_shell", json!({"cmd": "ls"}))),
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .unwrap();
        assert_eq!(outcome.run.findings, 1);
        let results = provider.tool_results();
        assert!(results[0].contains("unknown tool run_shell"));
        assert!(results[0].contains("allowed: read_file, list_files, search, submit_findings"));
    }

    #[tokio::test]
    async fn reads_are_capped_and_reported_back() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // A range far beyond the file is clamped, not an error: the model still
        // gets the real lines instead of a dead end.
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 23, "line_end": 9999}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .unwrap();
        assert_eq!(outcome.run.findings, 1);
        let results = provider.tool_results();
        assert!(results[0].contains("lines 23-28"));
        assert!(results[0].contains("return 1000"));
    }

    #[tokio::test]
    async fn a_timeout_is_reported_but_never_replayed() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // A deadline is not a broken connection: replaying the identical request
        // would spend the same minutes again. The unit fails after one call.
        let provider = ScriptedProvider::new(vec![Err(ProviderError::timeout(
            "read provider response: operation timed out",
        ))]);
        let error = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .map(|_| ())
            .expect_err("a timeout must fail the unit");
        assert_eq!(provider.round_count(), 1);
        let message = format!("{error:#}");
        assert!(message.contains("timed out"), "{message}");
        // The failure is named as such in the artifact, so a timeout is not
        // confused with a provider that is down.
        let report: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("error.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(report["provider_error"]["kind"], "timeout");
    }

    #[tokio::test]
    async fn a_model_that_only_searches_is_stopped_by_the_stall_guard() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // The failure mode this guard exists for: one read, then an endless
        // sequence of *different* searches, so the identical-call check never
        // fires. The reads and searches all return real (small) results.
        let mut rounds = vec![Ok(tool_round(
            "read_file",
            json!({"path": "payment.py", "line_start": 1, "line_end": 28}),
        ))];
        for pattern in [
            "unwrap",
            "let _",
            "unwrap_or",
            ".ok()",
            "Err(",
            "?",
            "except",
            "log.",
            "None",
            "return",
            "pass",
            "open(",
        ] {
            rounds.push(Ok(tool_round("search", json!({"pattern": pattern}))));
        }
        let provider = ScriptedProvider::new(rounds);
        let error = Reviewer::new(&provider)
            .run(&options(repo.path(), output.path(), 50))
            .await
            .map(|_| ())
            .expect_err("an endless search loop must be stopped");
        let message = format!("{error:#}");
        assert!(message.contains("made no progress"), "{message}");
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        // The guard fired long before the 50-round budget and recorded why.
        assert!(provider.round_count() < 12, "{}", provider.round_count());
        // One stall step for the nudge, one for the abort.
        assert_eq!(status["summary"]["stalls"], 2);
        let steps = status["attempts"].as_array().unwrap().last().unwrap()["agentic_steps"]
            .as_array()
            .unwrap();
        assert!(steps.iter().any(|step| step["tool"] == "stall"));
    }
}
