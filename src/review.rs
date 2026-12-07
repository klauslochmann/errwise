use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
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
    ProviderError, ProviderErrorKind, ReviewProvider, SamplingOptions, TOOL_NAME,
};
use crate::source::{GitSource, Source, WorktreeSource};
use crate::validate::{schema_errors, semantic_errors_with_source, DiffScope};

pub mod multi;

/// The optional agentic exploration round. Kept in its own module so the
/// deterministic harness in this file stays readable: only `submit_unit` is
/// replaced, everything around it (units, validation, scoring, artifacts) is
/// shared.
pub(crate) mod agentic;

/// Model rounds per unit in agentic mode when the caller does not ask for
/// another cap.
pub const DEFAULT_MAX_STEPS: usize = 50;

pub use multi::{
    DedupMode, DedupOptions, MultiReviewOptions, MultiReviewOutcome, MultiReviewer, MultiRunReport,
    RunSummary,
};

#[derive(Debug, Clone)]
pub struct ReviewOptions {
    pub repo: PathBuf,
    pub mode: ReviewMode,
    pub policy_path: Option<PathBuf>,
    pub output_dir: PathBuf,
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
    /// Run the agentic exploration round instead of the single-shot submission.
    /// Off by default: the single-shot path is the measured baseline, and a mode
    /// that changes what the model may do must not change a run that did not ask
    /// for it.
    pub agentic: bool,
    /// Hard cap on model rounds per unit in agentic mode. A round is one
    /// request, whether it reads or submits.
    pub max_steps: usize,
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
    pub reasoning_enabled: Option<bool>,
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
    /// Whether the agentic exploration round was used for this run.
    pub agentic: bool,
    /// Model rounds allowed per unit in agentic mode. Recorded even when the
    /// mode is off, so a rerun cannot silently pick a different cap.
    pub max_steps: usize,
    /// Conversation size in estimated tokens that triggers a compaction.
    pub compact_at_tokens: usize,
    /// Digest of the agentic system prompt. The agentic loop sends a different
    /// prompt than the single-shot path, so a run has to record which one it
    /// used: `system_prompt_sha256` alone would describe a prompt this run
    /// never sent.
    pub agentic_prompt_sha256: String,
    pub policy_sha256: String,
    pub schema_sha256: String,
    pub system_prompt_sha256: String,
    pub started_at: String,
    pub finished_at: String,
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
    /// Exploration rounds that preceded this submission, in order. Empty on the
    /// single-shot path, so the field is skipped there and `status.json` stays
    /// byte-comparable with an older run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    agentic_steps: Vec<AgenticStep>,
}

/// One exploration round, recorded for diagnosis. The point of the mode is that
/// the model could look further than the unit text, so what it looked at is part
/// of the run record, not debug output.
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
    /// The unit as the model sees it in a normal review: the instructions
    /// followed by the numbered source sections.
    prompt: String,
    /// The unit as the agentic loop sees it: a file inventory naming the lines
    /// under review, and no source text at all. The model has to call
    /// `read_file` for every line it wants to see, the way a coding agent works
    /// rather than a reviewer that is handed the code.
    inventory: String,
}

#[derive(Debug, Clone)]
struct SelectedFile {
    path: String,
    bytes: Vec<u8>,
}

pub struct Reviewer<'a> {
    provider: &'a dyn ReviewProvider,
}

impl<'a> Reviewer<'a> {
    pub fn new(provider: &'a dyn ReviewProvider) -> Self {
        Self { provider }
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
                let _ = write_json(&error_path, &report);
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
            let _ = write_json(&progress_path, &progress);
        }
        result
    }

    async fn run_inner(
        &self,
        options: &ReviewOptions,
        started: Instant,
        started_wall: std::time::SystemTime,
    ) -> Result<ReviewOutcome> {
        let policy = Policy::load(options.policy_path.as_deref())?;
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

        let units = build_units(
            &selected,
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
            if options.agentic {
                // The agentic loop seeds the model with the inventory, not the
                // source: `unit.prompt` is never sent. Report the bytes that
                // actually go out, so the log does not suggest a payload the
                // model never received.
                eprintln!(
                    "errwise: unit {}/{} started ({} file(s), inventory {} chars; source is read via tools)",
                    unit.id,
                    units.len(),
                    unit.files.len(),
                    unit.inventory.len()
                );
            } else {
                eprintln!(
                    "errwise: unit {}/{} started ({} file(s), {} chars)",
                    unit.id,
                    units.len(),
                    unit.files.len(),
                    unit.prompt.len()
                );
            }
            let result = self
                .submit_unit(unit, source.as_ref(), diff_scope.as_ref(), options)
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
                        chars: unit.prompt.len(),
                        findings: unit_findings,
                        repaired: success.repaired,
                        attempts: success.attempts.len(),
                        protocol_retries: success.protocol_retries,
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
                        unit_summary_line(&agentic_summary(&attempts)),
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
                    let summary_tail = unit_summary_line(&agentic_summary(&attempts));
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
        let reviewed_files = selected.len();
        let skipped_files = skipped.len();
        let reviewed_paths: Vec<String> = selected.iter().map(|file| file.path.clone()).collect();
        let input_fingerprint = fingerprint_input(&raw, &policy)?;
        let input_fingerprint = if options.agentic {
            fingerprint_input_tagged(&raw, &policy, "errwise-agentic-input-v3")?
        } else {
            input_fingerprint
        };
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
        let blocking = report.blocks(&options.fail_on, options.baseline_aware);
        let exit_code = if blocking { 1 } else { 0 };
        let coverage = (mode == "repo").then_some(CoverageReport {
            complete: true,
            reviewed_files: reviewed_paths,
            skipped,
            units: unit_infos.clone(),
        });
        let repo_head = repo.head().ok();
        let repo_tree = Some(format!(
            "sha256:{}",
            sha256_hex(&workspace_fingerprint(&selected))
        ));
        let environment = RunEnvironment {
            requested_model: self.provider.model().into(),
            temperature: options.sampling.temperature,
            provider_slug: options.sampling.provider_slug.clone(),
            reasoning_enabled: options.sampling.reasoning_enabled,
            max_unit_chars: options.max_unit_chars,
            max_file_bytes: options.max_file_bytes,
            context_lines: options.context_lines,
            max_units: options.max_units,
            repo_head,
            repo_tree,
            max_repairs: options.max_repairs,
            agentic: options.agentic,
            max_steps: options.max_steps,
            compact_at_tokens: agentic::COMPACT_AT_TOKENS,
            policy_sha256: policy_source_sha256(options.policy_path.as_deref())?,
            schema_sha256: format!(
                "sha256:{}",
                sha256_hex(crate::validate::FINDING_SCHEMA.as_bytes())
            ),
            system_prompt_sha256: format!(
                "sha256:{}",
                sha256_hex(crate::providers::SYSTEM_PROMPT.as_bytes())
            ),
            agentic_prompt_sha256: format!(
                "sha256:{}",
                sha256_hex(crate::providers::EXPLORE_SYSTEM_PROMPT.as_bytes())
            ),
            started_at: rfc3339_utc(started_wall),
            finished_at: rfc3339_utc(std::time::SystemTime::now()),
        };
        let run = RunReport {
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
            input_fingerprint,
            environment,
        };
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

    async fn submit_unit(
        &self,
        unit: &Unit,
        source: &dyn Source,
        diff_scope: Option<&DiffScope>,
        options: &ReviewOptions,
    ) -> std::result::Result<UnitSuccess, Box<UnitFailure>> {
        if options.agentic {
            let trace = options
                .output_dir
                .join("units")
                .join(format!("unit-{:03}", unit.id))
                .join("rounds.jsonl");
            return agentic::submit_unit(
                self.provider,
                unit,
                source,
                diff_scope,
                options.max_repairs,
                options.max_steps,
                Some(trace),
            )
            .await;
        }
        let max_repairs = options.max_repairs;
        let mut attempts = Vec::new();
        let mut usage = Vec::new();
        let mut models = Vec::new();
        let mut prompt = unit.prompt.clone();
        let mut purpose = "initial";
        let mut protocol_retries = 0;
        let mut repairs = 0;

        loop {
            let attempt_number = attempts.len() + 1;
            match self.provider.submit(&prompt).await {
                Err(error) => {
                    let retryable = matches!(
                        error.kind,
                        ProviderErrorKind::MissingToolCall
                            | ProviderErrorKind::InvalidToolArguments
                            | ProviderErrorKind::InvalidResponse
                    );
                    let raw_response = error.response.clone();
                    let error_usage = error.usage.clone();
                    let error_metadata = error.metadata.clone();
                    attempts.push(UnitAttempt {
                        attempt: attempt_number,
                        purpose: purpose.into(),
                        outcome: "provider_error".into(),
                        model: None,
                        usage: error_usage.clone().map(|value| *value),
                        metadata: error_metadata.map(|metadata| *metadata),
                        response_file: None,
                        payload_file: None,
                        provider_error: Some(error.clone()),
                        validation_errors: Vec::new(),
                        raw_response,
                        payload: None,
                        agentic_steps: Vec::new(),
                    });
                    if let Some(value) = error_usage {
                        usage.push(*value);
                    }
                    if retryable && protocol_retries == 0 {
                        protocol_retries += 1;
                        prompt = format!(
                            "{}\n\nThe previous response could not be accepted: {}\nYou must call {TOOL_NAME} exactly once with arguments matching the required schema. Do not return prose or a JSON code block.\n",
                            unit.prompt, error.message
                        );
                        purpose = "tool_retry";
                        continue;
                    }
                    return Err(Box::new(UnitFailure {
                        message: error.message.clone(),
                        attempts,
                        usage,
                        models,
                        provider_error: Some(error),
                        validation_errors: Vec::new(),
                    }));
                }
                Ok(completion) => {
                    if !completion.model.is_empty() && !models.contains(&completion.model) {
                        models.push(completion.model.clone());
                    }
                    if let Some(value) = completion.usage.clone() {
                        usage.push(value);
                    }
                    let errors = validate_payload(&completion.payload, source, diff_scope);
                    let outcome = if errors.is_empty() {
                        "valid"
                    } else {
                        "invalid_submission"
                    };
                    attempts.push(UnitAttempt {
                        attempt: attempt_number,
                        purpose: purpose.into(),
                        outcome: outcome.into(),
                        model: Some(completion.model.clone()),
                        usage: completion.usage.clone(),
                        metadata: Some(completion.metadata.clone()),
                        response_file: None,
                        payload_file: None,
                        provider_error: None,
                        validation_errors: errors.clone(),
                        raw_response: Some(completion.raw_response.clone()),
                        payload: Some(completion.payload.clone()),
                        agentic_steps: Vec::new(),
                    });
                    if errors.is_empty() {
                        return Ok(UnitSuccess {
                            payload: completion.payload,
                            repaired: repairs > 0,
                            protocol_retries,
                            attempts,
                            usage,
                            models,
                        });
                    }
                    if repairs < max_repairs {
                        repairs += 1;
                        prompt = format!(
                            "{}\n\nThe previous submission was invalid. Fix only the reported problems and call {TOOL_NAME} again. Quotes must be character-identical to the source; copy the line exactly.\n\nValidation errors:\n{}\n\nReal source lines for the rejected evidence:\n{}\n\nPrevious submission:\n{}\n",
                            unit.prompt,
                            errors
                                .iter()
                                .map(|error| format!("- {error}"))
                                .collect::<Vec<_>>()
                                .join("\n"),
                            evidence_hints(&completion.payload, source),
                            serde_json::to_string_pretty(&completion.payload)
                                .unwrap_or_else(|_| completion.payload.to_string())
                        );
                        purpose = "repair";
                        continue;
                    }
                    return Err(Box::new(UnitFailure {
                        message: format!(
                            "submission still invalid after {} repair attempt(s):\n  {}",
                            repairs,
                            errors.join("\n  ")
                        ),
                        attempts,
                        usage,
                        models,
                        provider_error: None,
                        validation_errors: errors,
                    }));
                }
            }
        }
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
        "chars": unit.prompt.len(),
        "summary": agentic_summary(attempts),
        "attempts": attempts,
        "provider_error": provider_error,
        "validation_errors": validation_errors,
    });
    write_json(&dir.join("status.json"), &status_value)
}

/// A short tail for the unit's stderr line: rounds, tokens and cost, but only
/// when the unit actually ran an agentic loop. A single-shot unit has no steps
/// and would print a meaningless row of zeroes.
fn unit_summary_line(summary: &Value) -> String {
    if summary.get("rounds").and_then(Value::as_u64).unwrap_or(0) == 0 {
        return String::new();
    }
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
    }
}

/// A compact, computed view of what an agentic unit did, written next to the raw
/// steps so a run can be judged without post-processing the JSON.
///
/// Counts are taken from the recorded steps (including the `text`, `truncated`,
/// `transport` and `compact` pseudo-steps), tokens and cost from the usage each
/// step carries. A single-shot unit has no agentic steps and reports zeroes,
/// which keeps the field present without claiming anything happened.
///
/// Every attempt holds the steps recorded around it — a submission carries the
/// whole prefix, an abort attempt only the tail — so the same round may appear
/// in more than one attempt. The steps are folded by step number first;
/// otherwise a unit with five attempts would report its early rounds five
/// times. The same fold is what makes `tokens` truthful: the usage lives on the
/// rounds, not on the attempt, so summing the attempts would report a paid-for
/// run as zero tokens.
fn agentic_summary(attempts: &[UnitAttempt]) -> Value {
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

pub(crate) fn fingerprint_input(raw: &ReviewInput, policy: &Policy) -> Result<String> {
    fingerprint_input_tagged(raw, policy, "errwise-input-v1")
}

/// The input fingerprint under an explicit domain tag. Agentic mode tags its
/// runs separately so a run that let the model read extra source can never
/// collide with a single-shot run that reviewed the same findings.
pub(crate) fn fingerprint_input_tagged(
    raw: &ReviewInput,
    policy: &Policy,
    tag: &str,
) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(tag.as_bytes());
    hasher.update(b"\0");
    hasher.update(serde_json::to_vec(raw)?);
    hasher.update(b"\0policy\0");
    hasher.update(serde_json::to_vec(policy)?);
    hasher.update(b"\0schema\0");
    hasher.update(crate::validate::FINDING_SCHEMA.as_bytes());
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

/// SHA-256 of the policy source text, so a run recorded a hash that changes if
/// the on-disk policy changes even when the parsed struct happens to match.
pub fn policy_source_sha256(path: Option<&Path>) -> Result<String> {
    let text = match path {
        Some(path) => {
            std::fs::read(path).with_context(|| format!("read policy {}", path.display()))?
        }
        None => crate::policy::BUILTIN_POLICY.as_bytes().to_vec(),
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

fn validate_payload(
    payload: &Value,
    source: &dyn Source,
    diff_scope: Option<&DiffScope>,
) -> Vec<String> {
    let mut errors = match schema_errors(payload) {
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

fn build_globs(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(Glob::new(pattern).with_context(|| format!("invalid glob {pattern:?}"))?);
    }
    builder.build().context("build glob set")
}

fn build_units(
    files: &[SelectedFile],
    diff_scope: Option<&DiffScope>,
    context_lines: usize,
    max_unit_chars: usize,
) -> Result<Vec<Unit>> {
    let mut units = Vec::new();
    let mut current_files = Vec::new();
    let mut current_body = String::new();
    let mut current_lines = Vec::new();
    let mut current_chars = 0;
    for file in files {
        let path = &file.path;
        let text = std::str::from_utf8(&file.bytes)
            .with_context(|| format!("decode selected file {path} as UTF-8"))?;
        let ranges = file_ranges(path, text, diff_scope, context_lines);
        let total_lines = text.lines().count();
        for (start, end) in ranges {
            let section = render_section(path, text, start, end);
            let section_chars = section.len();
            if section_chars > max_unit_chars {
                anyhow::bail!(
                    "review section for {path} has {section_chars} chars, above --max-unit-chars {max_unit_chars}"
                );
            }
            if !current_body.is_empty() && current_chars + section_chars > max_unit_chars {
                units.push(make_unit(
                    units.len() + 1,
                    &current_files,
                    &current_body,
                    &current_lines,
                ));
                current_files.clear();
                current_body.clear();
                current_lines.clear();
                current_chars = 0;
            }
            if !current_files.contains(path) {
                current_files.push(path.clone());
            }
            current_body.push_str(&section);
            current_lines.push((path.clone(), start, end, total_lines));
            current_chars += section_chars;
        }
    }
    if !current_body.is_empty() {
        let id = units.len() + 1;
        units.push(make_unit(id, &current_files, &current_body, &current_lines));
    }
    Ok(units)
}

/// The first user message of an agentic review: the files of the unit and the
/// lines under review, without a single line of source. An agentic review that
/// was handed the source would be the single-shot mode with extra steps.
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

fn make_unit(id: usize, files: &[String], body: &str, lines: &[UnitInventoryLine]) -> Unit {
    let mut prompt = String::new();
    prompt.push_str(
        "Review the supplied source for error-handling defects. Evidence quotes must be the exact source line without the line-number prefix. Report only defects supported by this code; do not invent context.\n\n",
    );
    prompt.push_str(body);
    Unit {
        id,
        files: files.to_vec(),
        prompt,
        inventory: make_inventory(id, lines),
    }
}

/// Render one numbered source section. The `{line:6}\t` shape is the one the
/// model has been reading since the first version of the tool; a repair prompt
/// quotes back from it.
fn render_section(path: &str, text: &str, start: usize, end: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut section = format!("--- {path} lines {start}-{end} ---\n");
    for line in start..=end {
        section.push_str(&format!("{line:6}\t{}\n", lines[line - 1]));
    }
    section.push('\n');
    section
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

/// The numbered sections of a file, as the single-shot prompt shows them. Only
/// the tests build them straight from a file now; the real path goes through
/// `file_ranges` + `render_section` so the ranges are also known to the
/// inventory.
#[cfg(test)]
fn file_sections(
    path: &str,
    text: &str,
    diff_scope: Option<&DiffScope>,
    context_lines: usize,
) -> Vec<String> {
    file_ranges(path, text, diff_scope, context_lines)
        .into_iter()
        .map(|(start, end)| render_section(path, text, start, end))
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
    write_json(
        &dir.join("results.sarif"),
        &crate::report::render_sarif(report),
    )?;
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

    #[test]
    fn sections_keep_source_text_after_tab() {
        let text = "fn main() {\n    let _ = std::fs::remove_file(\"x\");\n}\n";
        let sections = file_sections("src/main.rs", text, None, 0);
        assert!(sections[0].contains("\t    let _ = std::fs::remove_file(\"x\");"));
    }

    struct FakeProvider;

    #[async_trait::async_trait]
    impl ReviewProvider for FakeProvider {
        async fn submit(
            &self,
            _user_prompt: &str,
        ) -> std::result::Result<crate::providers::Completion, ProviderError> {
            let payload = json!({
                "findings": [{
                    "pattern_id": "EH02",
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
            });
            Ok(crate::providers::Completion {
                payload: payload.clone(),
                usage: Some(json!({"total_tokens": 12})),
                model: "gpt-5.1-2025-11-13".into(),
                metadata: Default::default(),
                raw_response: json!({"choices": [{"message": {}}], "payload": payload}),
            })
        }

        fn name(&self) -> &'static str {
            "openai"
        }

        fn model(&self) -> &str {
            "gpt-5.1"
        }
    }

    fn test_options(repo: &Path, output: &Path) -> ReviewOptions {
        ReviewOptions {
            repo: repo.to_path_buf(),
            mode: ReviewMode::Repo,
            policy_path: None,
            output_dir: output.to_path_buf(),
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
            agentic: false,
            max_steps: DEFAULT_MAX_STEPS,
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

    fn completion(payload: Value) -> crate::providers::Completion {
        crate::providers::Completion {
            payload: payload.clone(),
            usage: Some(json!({"total_tokens": 12})),
            model: "deepseek/deepseek-v4.1-flash".into(),
            metadata: Default::default(),
            raw_response: json!({
                "id": "gen-test",
                "model": "deepseek/deepseek-v4.1-flash",
                "choices": [{"message": {"tool_calls": [{
                    "function": {"name": "submit_findings", "arguments": payload.to_string()}
                }]}}]
            }),
        }
    }

    struct ScriptedProvider {
        responses: std::sync::Mutex<
            std::collections::VecDeque<
                std::result::Result<crate::providers::Completion, ProviderError>,
            >,
        >,
        prompts: std::sync::Mutex<Vec<String>>,
    }

    impl ScriptedProvider {
        fn new(
            responses: Vec<std::result::Result<crate::providers::Completion, ProviderError>>,
        ) -> Self {
            Self {
                responses: std::sync::Mutex::new(responses.into()),
                prompts: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait::async_trait]
    impl ReviewProvider for ScriptedProvider {
        async fn submit(
            &self,
            user_prompt: &str,
        ) -> std::result::Result<crate::providers::Completion, ProviderError> {
            self.prompts.lock().unwrap().push(user_prompt.into());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted provider has no response left")
        }

        fn name(&self) -> &'static str {
            "openrouter"
        }

        fn model(&self) -> &str {
            "deepseek/deepseek-v4.1-flash"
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
        let provider = ScriptedProvider::new(vec![
            Err(missing_tool_error("I cannot review this.")),
            Ok(completion(valid_payload())),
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
        assert_eq!(prompts.len(), 2);
        assert!(prompts[1].contains("did not call submit_findings"));
        assert!(prompts[1].contains("Do not return prose"));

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
        assert_eq!(status["attempts"][0]["purpose"], "initial");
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
        let provider =
            ScriptedProvider::new(vec![Ok(completion(bad)), Ok(completion(valid_payload()))]);
        let outcome = Reviewer::new(&provider)
            .run(&test_options(repo.path(), output.path()))
            .await
            .unwrap();
        assert_eq!(outcome.run.protocol_retries, 0);
        assert_eq!(outcome.run.repair_attempts, 1);
        assert_eq!(outcome.coverage.as_ref().unwrap().units[0].attempts, 2);
        assert!(outcome.coverage.as_ref().unwrap().units[0].repaired);
        let prompts = provider.prompts.lock().unwrap();
        assert!(prompts[1].contains("The previous submission was invalid"));
        assert!(prompts[1].contains("quote does not match"));
        // The repair prompt carries the real line, not only the model's quote.
        assert!(prompts[1].contains("Real source lines for the rejected evidence"));
        assert!(prompts[1].contains("payment.py:19 is exactly \"        pass\""));
    }

    #[tokio::test]
    async fn a_second_repair_round_is_offered_by_default() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let mut bad = valid_payload();
        bad["findings"][0]["evidence"][0]["quote"] = json!("not the source");
        let provider = ScriptedProvider::new(vec![
            Ok(completion(bad.clone())),
            Ok(completion(bad)),
            Ok(completion(valid_payload())),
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
        assert_eq!(prompts.len(), 3);
        assert!(prompts[2].contains("The previous submission was invalid"));
    }

    #[tokio::test]
    async fn zero_max_repairs_fails_the_first_invalid_submission() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let mut bad = valid_payload();
        bad["findings"][0]["evidence"][0]["quote"] = json!("not the source");
        let provider = ScriptedProvider::new(vec![Ok(completion(bad))]);
        let mut options = test_options(repo.path(), output.path());
        options.max_repairs = 0;
        let result = Reviewer::new(&provider).run(&options).await;
        let error = match result {
            Ok(_) => panic!("expected review to fail"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("after 0 repair attempt(s)"));
        assert_eq!(provider.prompts.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn exhausting_the_repair_budget_names_how_many_were_spent() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let mut bad = valid_payload();
        bad["findings"][0]["evidence"][0]["quote"] = json!("not the source");
        let provider = ScriptedProvider::new(vec![
            Ok(completion(bad.clone())),
            Ok(completion(bad.clone())),
            Ok(completion(bad)),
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
        assert_eq!(provider.prompts.lock().unwrap().len(), 3);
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
        let provider = ScriptedProvider::new(vec![Ok(completion(json!({
            "findings": [{
                "pattern_id": "EH12",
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
        })))]);
        let options = test_options(repo.path(), output.path());
        let outcome = Reviewer::new(&provider).run(&options).await.unwrap();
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
        assert_eq!(provider.prompts.lock().unwrap().len(), 1);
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
        let provider = ScriptedProvider::new(vec![Ok(completion(valid_payload()))]);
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
        let provider = ScriptedProvider::new(vec![Ok(completion(valid_payload()))]);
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
        assert_eq!(record["attempt_purpose"], "initial");
        assert!(record["message_sha256"].as_str().unwrap().len() == 64);
    }

    #[tokio::test]
    async fn findings_jsonl_marks_findings_that_needed_a_protocol_retry() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Err(missing_tool_error("{\"findings\":[]}")),
            Ok(completion(valid_payload())),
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
            policy_path: None,
            output_dir: output.path().to_path_buf(),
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
            agentic: false,
            max_steps: DEFAULT_MAX_STEPS,
        };
        let outcome = Reviewer::new(&FakeProvider).run(&options).await.unwrap();
        assert_eq!(outcome.run.model, "gpt-5.1-2025-11-13");
        assert_eq!(outcome.run.protocol_retries, 0);
        let on_disk: RunReport =
            serde_json::from_str(&std::fs::read_to_string(output.path().join("run.json")).unwrap())
                .unwrap();
        assert_eq!(on_disk.model, "gpt-5.1-2025-11-13");
        assert_eq!(on_disk.findings, 1);
    }
    // --- agentic exploration -------------------------------------------------

    /// A provider whose exploration rounds are scripted: each entry is one
    /// `explore` response. Records the messages it was handed, so a test can
    /// check that a tool result was actually fed back into the conversation.
    struct ExploreProvider {
        rounds: std::sync::Mutex<
            std::collections::VecDeque<
                std::result::Result<crate::providers::Completion, ProviderError>,
            >,
        >,
        messages: std::sync::Mutex<Vec<Vec<Value>>>,
        explores: std::sync::atomic::AtomicUsize,
        submits: std::sync::atomic::AtomicUsize,
    }

    impl ExploreProvider {
        fn new(
            rounds: Vec<std::result::Result<crate::providers::Completion, ProviderError>>,
        ) -> Self {
            Self {
                rounds: std::sync::Mutex::new(rounds.into()),
                messages: std::sync::Mutex::new(Vec::new()),
                explores: std::sync::atomic::AtomicUsize::new(0),
                submits: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn explore_count(&self) -> usize {
            self.explores.load(std::sync::atomic::Ordering::SeqCst)
        }

        /// How often the single-shot path was used. The agentic path must never
        /// reach it: a review that silently degrades to one call would look
        /// green while doing something else.
        fn submit_count(&self) -> usize {
            self.submits.load(std::sync::atomic::Ordering::SeqCst)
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
    impl ReviewProvider for ExploreProvider {
        async fn submit(
            &self,
            _user_prompt: &str,
        ) -> std::result::Result<crate::providers::Completion, ProviderError> {
            self.submits
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(completion(valid_payload()))
        }

        async fn explore(
            &self,
            messages: &[Value],
        ) -> std::result::Result<crate::providers::Completion, ProviderError> {
            self.explores
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.messages.lock().unwrap().push(messages.to_vec());
            self.rounds
                .lock()
                .unwrap()
                .pop_front()
                .expect("explore provider has no round left")
        }

        fn name(&self) -> &'static str {
            "openrouter"
        }

        fn model(&self) -> &str {
            "deepseek/deepseek-v4.1-flash"
        }
    }

    /// One exploration round that calls `name` with `arguments`.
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

    /// One exploration round that answers with prose and no tool call.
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

    fn agentic_options(repo: &Path, output: &Path, max_steps: usize) -> ReviewOptions {
        ReviewOptions {
            agentic: true,
            max_steps,
            ..test_options(repo, output)
        }
    }

    #[test]
    fn agentic_summary_counts_each_round_kind() {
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
        let summary = agentic_summary(&attempts);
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
    fn agentic_summary_of_a_single_shot_unit_is_all_zeroes() {
        let summary = agentic_summary(&[]);
        assert_eq!(summary["rounds"], 0);
        assert_eq!(summary["tokens"], 0);
        // No cost key when the provider reported none, rather than a fake 0.0.
        assert!(summary.get("cost").is_none());
    }

    #[tokio::test]
    async fn agentic_run_reads_then_submits_and_records_every_round() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ExploreProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&agentic_options(repo.path(), output.path(), 50))
            .await
            .unwrap();

        assert_eq!(outcome.run.findings, 1);
        assert_eq!(provider.explore_count(), 2);
        assert_eq!(provider.submit_count(), 0);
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
        // The agentic loop sends a different system prompt than the single-shot
        // path; the run has to record which one it used.
        assert!(run.environment.agentic_prompt_sha256.starts_with("sha256:"));
        assert_ne!(
            run.environment.agentic_prompt_sha256,
            run.environment.system_prompt_sha256
        );
    }

    #[tokio::test]
    async fn the_round_trace_records_every_round_with_its_cost() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ExploreProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let _ = Reviewer::new(&provider)
            .run(&agentic_options(repo.path(), output.path(), 50))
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
        let provider = ExploreProvider::new(vec![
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
            .run(&agentic_options(repo.path(), output.path(), 50))
            .await
            .unwrap();

        assert_eq!(outcome.run.findings, 1);
        // Four calls: two failures, one read, one submission. The unit survived
        // a failure that used to abort it.
        assert_eq!(provider.explore_count(), 4);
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
    async fn a_persistent_transport_failure_still_ends_the_unit() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // The retry budget is bounded: a provider that never answers must not
        // burn the whole round budget, or a run against a down provider would
        // look like a model that cannot review.
        let rounds = (0..(agentic::MAX_TRANSPORT_RETRIES + 1))
            .map(|_| Err(ProviderError::transport("read provider response: timeout")))
            .collect();
        let provider = ExploreProvider::new(rounds);
        let error = match Reviewer::new(&provider)
            .run(&agentic_options(repo.path(), output.path(), 50))
            .await
        {
            Ok(_) => panic!("a provider that never answers must fail the unit"),
            Err(error) => error,
        };
        let message = format!("{error:#}");
        assert!(message.contains("timeout"), "{message}");
        assert_eq!(provider.explore_count(), agentic::MAX_TRANSPORT_RETRIES + 1);
        // The failed rounds are still on the record, so the reason is visible.
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            status["summary"]["transport_retries"],
            agentic::MAX_TRANSPORT_RETRIES
        );
    }

    #[tokio::test]
    async fn a_single_shot_run_never_touches_the_exploration_round() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ExploreProvider::new(Vec::new());
        let mut options = test_options(repo.path(), output.path());
        options.agentic = false;
        let outcome = Reviewer::new(&provider).run(&options).await.unwrap();
        assert_eq!(outcome.run.findings, 1);
        // Without `agentic`, the run must use exactly the single-shot path.
        assert_eq!(provider.explore_count(), 0);
        assert_eq!(provider.submit_count(), 1);
        assert!(!outcome.run.environment.agentic);
    }

    #[tokio::test]
    async fn the_round_budget_is_a_hard_stop() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // Three rounds that all read, budget 3: the model never submits.
        let provider = ExploreProvider::new(vec![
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
            .run(&agentic_options(repo.path(), output.path(), 3))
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
        let provider = ExploreProvider::new(vec![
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
            .run(&agentic_options(repo.path(), output.path(), 50))
            .await
            .unwrap();
        assert_eq!(outcome.run.findings, 1);
        let results = provider.tool_results();
        assert!(results[0].contains("not part of this unit"));
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("units/unit-001/status.json")).unwrap(),
        )
        .unwrap();
        // The refused read is recorded as refused, so a recovery does not hide
        // the mistake.
        let steps = status["attempts"][0]["agentic_steps"].as_array().unwrap();
        assert_eq!(
            steps[0]["rejected"],
            "elsewhere.py is not part of this unit; readable files: ledger.py, payment.py"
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
        let provider = ExploreProvider::new(vec![read(), read(), read()]);
        let result = Reviewer::new(&provider)
            .run(&agentic_options(repo.path(), output.path(), 50))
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
    async fn an_invalid_agentic_submission_uses_the_same_repair_path() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let mut bad = valid_payload();
        bad["findings"][0]["evidence"][0]["quote"] = json!("not the source");
        let provider = ExploreProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, bad)),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&agentic_options(repo.path(), output.path(), 50))
            .await
            .unwrap();
        assert_eq!(outcome.run.repair_attempts, 1);
        assert_eq!(outcome.run.protocol_retries, 0);
        assert_eq!(outcome.run.findings, 1);
        assert_eq!(provider.submit_count(), 0);
        // The repair prompt must carry the real source line, exactly as in the
        // single-shot path.
        let last = provider.messages.lock().unwrap().last().cloned().unwrap();
        let repair_prompt = last.last().unwrap()["content"].as_str().unwrap();
        assert!(repair_prompt.contains("payment.py:19 is exactly"));
        assert!(repair_prompt.contains("quote does not match"));
    }

    #[tokio::test]
    async fn prose_without_a_tool_call_is_nudged_and_the_model_recovers() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ExploreProvider::new(vec![
            Ok(prose_round("I will not use tools.")),
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&agentic_options(repo.path(), output.path(), 50))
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
        let provider = ExploreProvider::new(vec![
            Ok(prose_round("still talking")),
            Ok(prose_round("still talking")),
            Ok(prose_round("still talking")),
        ]);
        let error = Reviewer::new(&provider)
            .run(&agentic_options(repo.path(), output.path(), 50))
            .await
            .map(|_| ())
            .expect_err("every round was prose");
        assert!(format!("{error:#}").contains("did not call submit_findings"));
    }

    #[tokio::test]
    async fn the_first_message_is_an_inventory_without_source() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ExploreProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 1, "line_end": 28}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        Reviewer::new(&provider)
            .run(&agentic_options(repo.path(), output.path(), 50))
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
        let units = build_units(&selected, Some(&scope), 0, 100_000).unwrap();
        let inventory = &units[0].inventory;
        assert!(inventory.contains("payment.py — 28 line(s); lines under review: 19-19"));
        assert!(inventory.contains("No source is included in this message"));
        assert!(!inventory.contains("pass"));
        // The single-shot prompt for the same unit still carries the source.
        assert!(units[0].prompt.contains("--- payment.py lines 19-19 ---"));
        assert!(units[0].prompt.contains("19\t        pass"));
    }

    #[tokio::test]
    async fn a_submission_without_a_read_is_refused() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ExploreProvider::new(vec![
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
            .run(&agentic_options(repo.path(), output.path(), 50))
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
        let provider = ExploreProvider::new(vec![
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
            .run(&agentic_options(repo.path(), output.path(), 50))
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
        let provider = ExploreProvider::new(vec![
            Ok(tool_round("run_shell", json!({"cmd": "ls"}))),
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&agentic_options(repo.path(), output.path(), 50))
            .await
            .unwrap();
        assert_eq!(outcome.run.findings, 1);
        let results = provider.tool_results();
        assert!(results[0].contains("unknown tool run_shell"));
        assert!(results[0].contains("allowed: read_file, list_files, search, submit_findings"));
    }

    #[tokio::test]
    async fn an_agentic_run_is_fingerprinted_separately() {
        let repo = test_repo();
        let single_output = tempfile::tempdir().unwrap();
        let agentic_output = tempfile::tempdir().unwrap();
        // The same findings, reached two different ways.
        let single = ScriptedProvider::new(vec![Ok(completion(valid_payload()))]);
        let single_outcome = Reviewer::new(&single)
            .run(&test_options(repo.path(), single_output.path()))
            .await
            .unwrap();
        let agentic = ExploreProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 14, "line_end": 20}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let agentic_outcome = Reviewer::new(&agentic)
            .run(&agentic_options(repo.path(), agentic_output.path(), 50))
            .await
            .unwrap();
        assert_eq!(single_outcome.run.findings, agentic_outcome.run.findings);
        assert_ne!(
            single_outcome.run.input_fingerprint,
            agentic_outcome.run.input_fingerprint
        );
        assert!(single_outcome.run.input_fingerprint.starts_with("sha256:"));
        assert!(agentic_outcome.run.input_fingerprint.starts_with("sha256:"));
    }

    #[tokio::test]
    async fn agentic_reads_are_capped_and_reported_back() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // A range far beyond the file is clamped, not an error: the model still
        // gets the real lines instead of a dead end.
        let provider = ExploreProvider::new(vec![
            Ok(tool_round(
                "read_file",
                json!({"path": "payment.py", "line_start": 23, "line_end": 9999}),
            )),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider)
            .run(&agentic_options(repo.path(), output.path(), 50))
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
        let provider = ExploreProvider::new(vec![Err(ProviderError::timeout(
            "read provider response: operation timed out",
        ))]);
        let error = Reviewer::new(&provider)
            .run(&agentic_options(repo.path(), output.path(), 50))
            .await
            .map(|_| ())
            .expect_err("a timeout must fail the unit");
        assert_eq!(provider.explore_count(), 1);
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
        let provider = ExploreProvider::new(rounds);
        let error = Reviewer::new(&provider)
            .run(&agentic_options(repo.path(), output.path(), 50))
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
        assert!(
            provider.explore_count() < 12,
            "{}",
            provider.explore_count()
        );
        // One stall step for the nudge, one for the abort.
        assert_eq!(status["summary"]["stalls"], 2);
        let steps = status["attempts"].as_array().unwrap().last().unwrap()["agentic_steps"]
            .as_array()
            .unwrap();
        assert!(steps.iter().any(|step| step["tool"] == "stall"));
    }
}
