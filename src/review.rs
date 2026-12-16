use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::baseline::{Baseline, BaselineDiff};
use crate::imports::ImportGraph;
use crate::model::{Finding, ReviewInput, ScoredReport};
use crate::providers::{
    ProviderEndpoint, ProviderError, ProviderErrorKind, ReviewProvider, SamplingOptions,
};
use crate::scope::{PromptPhase, ReviewPrompt, ReviewScope};
use crate::source::{GitSource, Source, WorktreeSource};
use crate::units::{plan as pack_units, FileEntry, Unit, UnitMode, UnitPlan, UnitReach};
use crate::usage::UsageTotals;
use crate::validate::{schema_errors_for, semantic_errors_with_source, DiffScope};
use crate::workspace::Workspace;

pub mod damage;
pub mod multi;
pub mod refute;
pub mod verify;

pub use damage::{DamageOptions, DamageSummary};
pub use refute::{RefutationSummary, RefuteMode, RefuteOptions};
pub use verify::{VerificationSummary, VerifyOptions};

/// One review, run on Thegan's agent loop. Kept in its own module so the
/// deterministic harness in this file stays readable: only `submit_inventory` lives
/// there, everything around it (validation, scoring, artifacts) is
/// shared.
pub(crate) mod agent;

/// One call with one tool, on Thegan's loop.
///
/// No inspection tools and no root: the prompt carries everything the model
/// needs, and the tool's arguments are the answer. The curation job and
/// anything else that asks a model to fill in a schema goes through here, so
/// there is one place that talks to a provider.
#[allow(clippy::too_many_arguments)]
pub async fn one_shot(
    provider: &dyn crate::providers::ReviewProvider,
    system_prompt: &str,
    user_prompt: &str,
    tool_name: &'static str,
    description: &str,
    parameters: serde_json::Value,
    max_steps: usize,
) -> Result<(serde_json::Value, Vec<serde_json::Value>)> {
    one_shot_checked(
        provider,
        system_prompt,
        user_prompt,
        tool_name,
        description,
        parameters,
        |_arguments: &Value| Vec::new(),
        max_steps,
    )
    .await
}

/// One call with one tool, whose submission the harness checks.
///
/// The difference from [`one_shot`] is the `check`: a submit it refuses is
/// returned to the model as the tool's own result, so the model repairs it in
/// the next round of the same call rather than the harness rejecting a
/// payload the model never saw feedback on. A submission the check accepts is
/// taken as the answer.
#[allow(clippy::too_many_arguments)]
pub async fn one_shot_checked(
    provider: &dyn crate::providers::ReviewProvider,
    system_prompt: &str,
    user_prompt: &str,
    tool_name: &'static str,
    description: &str,
    parameters: serde_json::Value,
    check: impl Fn(&Value) -> Vec<String> + Send + Sync + 'static,
    max_steps: usize,
) -> Result<(serde_json::Value, Vec<serde_json::Value>)> {
    let mut usage = Vec::new();
    let payload = one_shot_billed(
        provider,
        system_prompt,
        user_prompt,
        tool_name,
        description,
        parameters,
        check,
        max_steps,
        &mut usage,
    )
    .await?;
    Ok((payload, usage))
}

/// [`one_shot_checked`] with the usage handed out even when the call fails: a
/// call that answered badly was still billed.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn one_shot_billed(
    provider: &dyn crate::providers::ReviewProvider,
    system_prompt: &str,
    user_prompt: &str,
    tool_name: &'static str,
    description: &str,
    parameters: serde_json::Value,
    check: impl Fn(&Value) -> Vec<String> + Send + Sync + 'static,
    max_steps: usize,
    usage: &mut Vec<serde_json::Value>,
) -> Result<serde_json::Value> {
    let spec = json!({
        "type": "function",
        "function": {
            "name": tool_name,
            "description": description,
            "parameters": parameters,
        }
    });
    let submit: agent::Submit = std::sync::Arc::new(move |arguments: &Value| {
        let errors = check(arguments);
        if errors.is_empty() {
            return Ok(format!(
                "accepted: {tool_name} is recorded. Reply with one short line and stop."
            ));
        }
        Err(format!(
            "rejected. Fix exactly these problems and call {tool_name} again:\n{}",
            errors.join("\n")
        ))
    });
    let turn = agent::run_turn(agent::TurnRequest {
        provider,
        system_prompt,
        user_prompt,
        root: None,
        files: None,
        tool_name,
        spec,
        submit,
        max_steps,
        require_inspection: false,
        trace: None,
        extra_tools: Vec::new(),
    })
    .await
    .map_err(|error| anyhow::anyhow!(error))?;
    usage.extend(turn.usage);
    let payload = turn.accepted.ok_or_else(|| {
        anyhow::anyhow!(
            "{}",
            turn.error
                .unwrap_or_else(|| format!("the model never called {tool_name}"))
        )
    })?;
    Ok(payload)
}

/// Model rounds per review when the caller does not ask for another cap.
pub const DEFAULT_MAX_STEPS: usize = 1000;

pub use multi::{
    CategoryCounts, DedupMode, DedupOptions, MultiReviewOptions, MultiReviewOutcome, MultiReviewer,
    MultiRunReport, RunSummary,
};

/// What a run writes into its output directory.
///
/// `Gate` is a check: its findings artefacts, SARIF included, are what a PR
/// check consumes. `Diagnosis` is a run that is *not* a check — an exploration —
/// and it leaves the SARIF out, so the output cannot be wired into a scanner by
/// accident. The remaining artefacts stay as the record of what the run did.
/// See `docs/Legacy/rule-lifecycle.md`.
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

/// The configuration the shared kernel needs: where the tree is, what to
/// select, how to run a turn, and where to write. No decision — no rules, no
/// gate, no baseline, no artefact mode. The exploration passes one of these to
/// the driver; the review keeps the same settings and adds the gate beside them.
#[derive(Debug, Clone)]
pub struct KernelOptions {
    pub repo: PathBuf,
    pub mode: ReviewMode,
    /// Which prompt/schema/policy profile this run uses. `None` means the
    /// stable default (`error-handling`); `Some` is an explicit user choice.
    pub scope: Option<ReviewScope>,
    pub extend_prompt: Option<PathBuf>,
    pub output_dir: PathBuf,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub max_file_bytes: usize,
    pub context_lines: usize,
    /// Confine the read-only tools to the files under review. Off by default;
    /// on, a `read` outside the listed files is refused.
    pub strict: bool,
    pub sampling: SamplingOptions,
    pub max_steps: usize,
    /// The adversarial counter-check the run applies to its findings.
    pub refute: RefuteOptions,
    /// How a repo-wide run forms its units. `off` keeps the single turn over
    /// everything; see `docs/Legacy/repo-units.md`.
    pub units: UnitPlan,
}

impl KernelOptions {
    /// These settings as the driver's `ReviewOptions`, with no decision
    /// attached: no rules, no gate, no baseline, and the diagnosis artefact.
    pub fn without_gate(&self) -> ReviewOptions {
        ReviewOptions {
            repo: self.repo.clone(),
            mode: self.mode.clone(),
            scope: self.scope,
            extend_prompt: self.extend_prompt.clone(),
            output_dir: self.output_dir.clone(),
            include: self.include.clone(),
            exclude: self.exclude.clone(),
            max_file_bytes: self.max_file_bytes,
            context_lines: self.context_lines,
            strict: self.strict,
            sampling: self.sampling.clone(),
            max_steps: self.max_steps,
            refute: self.refute.clone(),
            verify: VerifyOptions::default(),
            damage: DamageOptions::default(),
            units: self.units.clone(),
            phase: PromptPhase::Exploration,
            artefacts: ArtefactMode::Diagnosis,
            rules: None,
            baseline_path: None,
            baseline_aware: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReviewOptions {
    pub repo: PathBuf,
    pub mode: ReviewMode,
    /// Which prompt/schema/policy profile this run uses. `None` means the
    /// stable default (`error-handling`); `Some` is an explicit user choice.
    pub scope: Option<ReviewScope>,
    /// Which phase's prompt this run sends. `Review` unless the caller is an
    /// exploration, which sends the scope's exploration prompt instead.
    pub phase: PromptPhase,
    /// Optional prompt extension appended after the built-in prompt of the
    /// scope. Used for language-specific or project-specific review rules.
    pub extend_prompt: Option<PathBuf>,
    pub output_dir: PathBuf,
    /// What this run writes. `Gate` unless the caller says otherwise.
    pub artefacts: ArtefactMode,
    /// The rule file this run applies, when the caller gave one. `None` means
    /// the run reviews with the built-in prompt alone.
    pub rules: Option<crate::rules::LoadedRules>,
    pub baseline_path: Option<PathBuf>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub max_file_bytes: usize,
    pub context_lines: usize,
    /// Confine the review's read-only tools to the files under review. Off by
    /// default: the model may `read`/`grep`/`list` anything under the repo root,
    /// which is how it finds the callers of a function. On, the file list is the
    /// scope: a `read` of anything else is refused, `grep` searches only the
    /// listed files, and `list` shows only them.
    pub strict: bool,
    pub baseline_aware: bool,
    /// Sampling and routing controls; recorded so a run can be repeated exactly.
    pub sampling: SamplingOptions,
    /// Hard cap on model rounds per review. A round is one request, whether it
    /// reads or submits, and it is the primary cost control.
    pub max_steps: usize,
    /// The adversarial counter-check for blocking findings.
    pub refute: RefuteOptions,
    /// `--verify-with-tests`: a model writes and runs a test per finding.
    /// Off unless the command line asked for it.
    pub verify: VerifyOptions,
    /// The damage pass: classify the damage each believed finding does. On for
    /// every review; its category decides whether a finding blocks.
    pub damage: DamageOptions,
    /// How a repo-wide run forms its units. `off` keeps the single turn over
    /// every file; `pack` splits by budget; `plan` lets a model group first.
    /// Only repo mode has more than one unit; a diff run is small by nature.
    /// See `docs/Legacy/repo-units.md`.
    pub units: UnitPlan,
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
    pub findings: usize,
    pub blocking: bool,
    /// How the findings fall into the three categories. `blocking` above is the
    /// same question as `categories.blocking > 0`, stated once for a reader who
    /// only wants the gate.
    pub categories: CategoryCounts,
    pub exit_code: i32,
    pub duration_ms: u128,
    pub base: Option<String>,
    pub head: Option<String>,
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
    /// The test-writing pass of `--verify-with-tests`, when it ran.
    #[serde(default, skip_serializing_if = "VerificationSummary::is_off")]
    pub verification: VerificationSummary,
    /// The damage classification, when it ran.
    #[serde(default, skip_serializing_if = "DamageSummary::is_off")]
    pub damage: DamageSummary,
    /// Every model call of the run summed: planner, review, counter-check,
    /// damage classification and verification.
    #[serde(default)]
    pub usage_total: UsageTotals,
    /// SHA-256 over the canonical raw findings and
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
    pub max_file_bytes: usize,
    pub context_lines: usize,
    /// `git rev-parse HEAD` of the reviewed repository, and whether its tracked
    /// content changed during the run. `None` outside a git work tree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_tree: Option<String>,
    /// Always `true`. Kept as a field so a recorded run still says so, and so a
    /// reader of an old record can tell the two generations apart.
    pub agentic: bool,
    /// Model rounds allowed per review. Recorded so a rerun cannot silently pick a
    /// different cap.
    pub max_steps: usize,
    /// Bytes actually read outside the reviewed files, summed over the completed
    /// review. A run that never looked at a caller reports 0.
    #[serde(default)]
    pub context_read_bytes: usize,
    /// Rounds of the run that read outside the reviewed files: a caller read or a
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
/// rules that name a damage category is part of it: their findings block
/// whatever the damage pass says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesRecord {
    /// The rule file, or the files joined by `, ` when the run applied
    /// several.
    pub path: String,
    /// The file's digest; for several files, the digest of their digests in
    /// order.
    pub sha256: String,
    pub version: u32,
    pub rules: usize,
    pub blocking: usize,
    /// Every file, when the run applied more than one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<RuleFileRecord>,
}

/// One of several rule files a run applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleFileRecord {
    pub path: String,
    pub sha256: String,
    pub version: u32,
    pub rules: usize,
}

impl RulesRecord {
    pub fn of(rules: &crate::rules::LoadedRules) -> Self {
        let files: Vec<RuleFileRecord> = rules
            .sources
            .iter()
            .map(|source| RuleFileRecord {
                path: source.path.display().to_string(),
                sha256: source.sha256.clone(),
                version: source.file.version,
                rules: source.file.rules.len(),
            })
            .collect();
        let sha256 = match files.as_slice() {
            [single] => single.sha256.clone(),
            _ => format!(
                "sha256:{}",
                sha256_hex(
                    files
                        .iter()
                        .map(|file| file.sha256.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                        .as_bytes()
                )
            ),
        };
        Self {
            path: rules.display(),
            sha256,
            version: files.first().map_or(0, |file| file.version),
            rules: rules.rules().count(),
            blocking: rules.blocking_rules(),
            files: if files.len() > 1 { files } else { Vec::new() },
        }
    }
}

fn default_scope_name() -> String {
    ReviewScope::default().as_str().into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoverageReport {
    /// Whether every file the filters selected was reviewed. A file the
    /// filters or the size and type guards skipped is configuration and does
    /// not count against it; a file the unit planner dropped, or a review that
    /// failed, does.
    pub complete: bool,
    pub reviewed_files: Vec<String>,
    pub skipped: Vec<SkippedFile>,
    pub review: Vec<ReviewInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedFile {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewInfo {
    pub files: Vec<String>,
    pub chars: usize,
    pub findings: usize,
    pub repaired: bool,
    pub attempts: usize,
    pub protocol_retries: usize,
    /// Rounds that read outside the reviewed files: a caller read or
    /// a repository-scoped search. Always present, because a comparison between
    /// two prompt generations has to know how much of a run used the caller
    /// protocol at all.
    #[serde(default)]
    pub context_rounds: usize,
    /// Bytes read outside itself as caller context.
    #[serde(default)]
    pub context_bytes: usize,
    /// Files of the run the review actually opened as caller context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressReport {
    pub status: String,
    pub mode: String,
    pub provider: String,
    pub configured_model: String,
    pub findings: usize,
    pub repair_attempts: usize,
    pub protocol_retries: usize,
    pub duration_ms: u128,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct ModelAttempt {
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
    /// `read`, `grep` or `submit_findings`.
    tool: String,
    arguments: Value,
    /// What the tool returned, or why it was rejected. Truncated for the record.
    result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<crate::providers::ResponseMetadata>,
    /// Set when the model called a tool that is not part of the exploration
    /// round, or when its arguments were rejected. The round still counts
    /// against the budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    rejected: Option<String>,
    /// Set when this round read outside the reviewed files: a caller read or a
    /// repository-scoped search. Context work is charged to its own budget and
    /// does not count as progress inside the review, so a run record has to show
    /// which rounds were which.
    #[serde(skip_serializing_if = "is_false")]
    context: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Where a finding came from: which review round submitted it and through which
/// attempt (initial call, protocol retry or semantic repair).
#[derive(Debug, Clone, Serialize)]
struct FindingOrigin {
    fingerprint: String,
    attempt: usize,
    purpose: String,
}

#[derive(Debug)]
struct ReviewSuccess {
    payload: Value,
    repaired: bool,
    protocol_retries: usize,
    /// How many times the model was nudged to submit because it ended its turn
    /// without calling the submission tool.
    nudges: usize,
    attempts: Vec<ModelAttempt>,
    usage: Vec<Value>,
    models: Vec<String>,
    /// Rounds that read outside the reviewed files, and the bytes they read.
    /// Carried out of the round loop because only the loop knows them, and the
    /// run record has to be able to say whether the caller protocol was used.
    context_rounds: usize,
    context_bytes: usize,
}

#[derive(Debug)]
struct ReviewFailure {
    message: String,
    attempts: Vec<ModelAttempt>,
    usage: Vec<Value>,
    models: Vec<String>,
    provider_error: Option<ProviderError>,
    validation_errors: Vec<String>,
}

/// Why one unit's turn failed, carried as the error so the run can still use
/// it: the structured provider error and attempts for the run's `error.json`,
/// and the usage the failed turn already paid for, for `run.json`.
#[derive(Debug)]
struct UnitFailure {
    message: String,
    provider_error: Option<ProviderError>,
    attempts: Vec<ModelAttempt>,
    usage: Vec<Value>,
    models: Vec<String>,
}

impl std::fmt::Display for UnitFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "review: {}", self.message)
    }
}

impl std::error::Error for UnitFailure {}

/// The usage a failed review had already paid for.
pub(crate) fn billed_usage(error: &anyhow::Error) -> &[Value] {
    error
        .downcast_ref::<UnitFailure>()
        .map(|failure| failure.usage.as_slice())
        .unwrap_or_default()
}

#[derive(Debug, Serialize)]
struct ErrorReport {
    status: String,
    stage: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider_error: Option<ProviderError>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    validation_errors: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attempts: Vec<ModelAttempt>,
    findings: usize,
    duration_ms: u128,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage_total: Option<UsageTotals>,
}

pub struct ReviewOutcome {
    pub report: ScoredReport,
    pub raw: ReviewInput,
    pub run: RunReport,
    pub baseline_diff: Option<BaselineDiff>,
    pub coverage: Option<CoverageReport>,
}

/// What the model sees before it reads anything: the files under review and the
/// line ranges in scope, named, with no source text. One run has one inventory —
/// the model reads what it needs, the way a coding agent works rather than a
/// reviewer that is handed the code.
struct Inventory {
    paths: Vec<String>,
    inventory: String,
}

#[derive(Debug, Clone)]
struct SelectedFile {
    path: String,
    bytes: Vec<u8>,
}

/// The files of one run, and everything derived from the selection: the mode,
/// the diff scope, the reach set, the source to read from, and the revision the
/// counter-check keys its cache on. Shared by the review and the exploration,
/// which differ only in what they do with the findings a run produces.
struct UnitSelection {
    selected: Vec<SelectedFile>,
    skipped: Vec<SkippedFile>,
    readable_paths: Vec<String>,
    mode: &'static str,
    base: Option<String>,
    head: Option<String>,
    diff_scope: Option<DiffScope>,
    repo_head: Option<String>,
    repo_tree: Option<String>,
    revision: String,
    inventory: Inventory,
}

fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

fn select_unit(workspace: &Workspace, options: &ReviewOptions) -> Result<UnitSelection> {
    let include = build_globs(&options.include)?;
    let exclude = build_globs(&options.exclude)?;

    let (mode, base, head, diff_scope, files, source) = match &options.mode {
        ReviewMode::Diff { base, head } => {
            let repo = workspace.git().ok_or_else(|| {
                anyhow::anyhow!(
                    "diff mode needs a git repository; {} is a plain directory",
                    workspace.root().display()
                )
            })?;
            let resolved_head = repo.resolve(head)?;
            // The diff, the inventory and the line ranges come from `head`, but
            // the model's read tools, the evidence check and the counter-check
            // read the work tree. If the two differ, the model would be shown
            // line numbers of one revision and read the text of another, so a
            // mismatch stops the run instead of producing misplaced evidence.
            let checked_out = repo.head()?;
            if checked_out != resolved_head {
                anyhow::bail!(
                    "diff mode reviews --head {head} ({}), but the work tree has {} checked out; \
                     check out {head} first (on a pull request, pass `HEAD` as the head, or check \
                     out the pull request's head commit)",
                    short_sha(&resolved_head),
                    short_sha(&checked_out),
                );
            }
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
                Box::new(GitSource::new(repo, resolved_head)) as Box<dyn Source>,
            )
        }
        ReviewMode::Repo => (
            "repo",
            None,
            None,
            None,
            workspace.files()?,
            Box::new(WorktreeSource::new(workspace.root())) as Box<dyn Source>,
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
        // The size cap is checked before the read, where the source can tell
        // the size, so an oversized file is never loaded only to be skipped.
        if let Some(size) = source.size(&path)? {
            if size > options.max_file_bytes as u64 {
                skipped.push(SkippedFile {
                    path,
                    reason: format!("larger than {} bytes", options.max_file_bytes),
                });
                continue;
            }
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
    let mut readable_paths: Vec<String> = selected.iter().map(|file| file.path.clone()).collect();
    if diff_scope.is_some() {
        // A diff scope exists only for git mode, so the tree is a repository.
        let repo = workspace
            .git()
            .ok_or_else(|| anyhow::anyhow!("a diff scope needs a git repository"))?;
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
    // Context files the model reads from the work tree although they differ
    // from the revision. Their contents are part of what the run could read,
    // so they are part of the revision's identity too.
    let mut dirty_context: Vec<SelectedFile> = Vec::new();
    if diff_scope.is_some() {
        // `head` is the checked-out commit (checked above), so only local edits
        // can still make the work tree differ from what the diff describes. In
        // a reviewed file that would misplace every line number: refuse. In a
        // file that is only context, the model may read text that is not part
        // of the revision: say so.
        let repo = workspace
            .git()
            .ok_or_else(|| anyhow::anyhow!("a diff scope needs a git repository"))?;
        let dirty: HashSet<String> = repo.dirty_files()?.into_iter().collect();
        let mut edited: Vec<&str> = selected
            .iter()
            .map(|file| file.path.as_str())
            .filter(|path| dirty.contains(*path))
            .collect();
        if !edited.is_empty() {
            edited.sort_unstable();
            anyhow::bail!(
                "diff mode reviews the committed revision, but {} reviewed file(s) have local \
                 changes: {}; commit or stash them first",
                edited.len(),
                edited.join(", ")
            );
        }
        let mut dirty_paths: Vec<&String> = readable_paths
            .iter()
            .filter(|path| dirty.contains(path.as_str()))
            .collect();
        dirty_paths.sort();
        for path in &dirty_paths {
            // A deleted context file reads as absent; that is its content.
            let bytes = WorktreeSource::new(workspace.root())
                .read(path)?
                .unwrap_or_default();
            dirty_context.push(SelectedFile {
                path: (*path).clone(),
                bytes,
            });
        }
        let context_edits = dirty_paths.len();
        if context_edits > 0 {
            eprintln!(
                "errwise: warning: {context_edits} context file(s) have local changes; the model \
                 reads them as they are in the work tree"
            );
        }
    }
    let inventory = build_inventory(&selected, diff_scope.as_ref(), options.context_lines)?;
    let repo_head = workspace.head()?;
    let fingerprinted: Vec<SelectedFile> = selected
        .iter()
        .cloned()
        .chain(dirty_context.iter().cloned())
        .collect();
    let repo_tree = Some(format!(
        "sha256:{}",
        sha256_hex(&workspace_fingerprint(&fingerprinted))
    ));
    let revision = revision_hash(
        mode,
        base.as_deref(),
        head.as_deref(),
        repo_head.as_deref(),
        repo_tree.as_deref(),
    );

    Ok(UnitSelection {
        selected,
        skipped,
        readable_paths,
        mode,
        base,
        head,
        diff_scope,
        repo_head,
        repo_tree,
        revision,
        inventory,
    })
}

/// What one run's turn produced: the raw findings and the cost of the turn,
/// with no policy applied. The review scores and gates it; the exploration
/// records it as it stands.
struct UnitTurn {
    raw: ReviewInput,
    infos: Vec<ReviewInfo>,
    origins: Vec<FindingOrigin>,
    usage: Vec<Value>,
    observed_models: Vec<String>,
    warnings: Vec<String>,
    repair_attempts: usize,
    protocol_retries: usize,
}

impl UnitTurn {
    fn empty() -> Self {
        Self {
            raw: ReviewInput {
                findings: Vec::new(),
            },
            infos: Vec::new(),
            origins: Vec::new(),
            usage: Vec::new(),
            observed_models: Vec::new(),
            warnings: Vec::new(),
            repair_attempts: 0,
            protocol_retries: 0,
        }
    }

    /// Fold one unit's turn into the run's. Units partition the files, so the
    /// findings cannot collide; the counters add up and the models deduplicate.
    fn absorb(&mut self, other: Self) {
        self.raw.findings.extend(other.raw.findings);
        self.infos.extend(other.infos);
        self.origins.extend(other.origins);
        self.usage.extend(other.usage);
        for model in other.observed_models {
            if !model.is_empty() && !self.observed_models.contains(&model) {
                self.observed_models.push(model);
            }
        }
        self.warnings.extend(other.warnings);
        self.repair_attempts += other.repair_attempts;
        self.protocol_retries += other.protocol_retries;
    }
}

pub struct Reviewer<'a> {
    provider: &'a dyn ReviewProvider,
    refute_provider: Option<&'a dyn ReviewProvider>,
    verify_provider: Option<&'a dyn ReviewProvider>,
    damage_provider: Option<&'a dyn ReviewProvider>,
}

impl<'a> Reviewer<'a> {
    pub fn new(provider: &'a dyn ReviewProvider) -> Self {
        Self {
            provider,
            refute_provider: None,
            verify_provider: None,
            damage_provider: None,
        }
    }

    /// Use a different model for the damage pass than for the review.
    pub fn with_damage_provider(mut self, provider: &'a dyn ReviewProvider) -> Self {
        self.damage_provider = Some(provider);
        self
    }

    /// Use a different model for the counter-check than for the review.
    pub fn with_refute_provider(mut self, provider: &'a dyn ReviewProvider) -> Self {
        self.refute_provider = Some(provider);
        self
    }

    /// Use a different model for `--verify-with-tests` than for the review.
    pub fn with_verify_provider(mut self, provider: &'a dyn ReviewProvider) -> Self {
        self.verify_provider = Some(provider);
        self
    }

    pub async fn run(&self, options: &ReviewOptions) -> Result<ReviewOutcome> {
        self.run_with(options).await
    }

    /// A run that records the findings as they were reported. The exploration's
    /// entry point on the shared driver; a review differs only by the rules it
    /// attaches to each finding.
    pub async fn run_unscored(&self, kernel: &KernelOptions) -> Result<ReviewOutcome> {
        self.run_with(&kernel.without_gate()).await
    }

    pub(crate) async fn run_with(&self, options: &ReviewOptions) -> Result<ReviewOutcome> {
        let started = Instant::now();
        let started_wall = std::time::SystemTime::now();
        std::fs::create_dir_all(&options.output_dir)
            .with_context(|| format!("create output directory {}", options.output_dir.display()))?;
        for name in [
            "error.json",
            "progress.json",
            "findings.raw.json",
            "findings.raw.partial.json",
            "findings.json",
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
        // The per-unit and per-attempt directories are this tool's own too. A
        // run that reuses the output directory must not leave an earlier
        // plan's units, or an earlier attempt's error, beside its own.
        for name in ["units", "run"] {
            let path = options.output_dir.join(name);
            if path.is_dir() {
                std::fs::remove_dir_all(&path)
                    .with_context(|| format!("remove stale {}", path.display()))?;
            }
        }

        let result = self.run_inner(options, started, started_wall).await;
        if let Err(error) = &result {
            let error_path = options.output_dir.join("error.json");
            let progress_path = options.output_dir.join("progress.json");
            let earlier_progress = std::fs::read_to_string(&progress_path)
                .ok()
                .and_then(|text| serde_json::from_str::<ProgressReport>(&text).ok());
            // The stale files were removed at the start, so an `error.json`
            // here is this run's. A unit's own error report is the detailed
            // one and stays; a `partial` report was written before the run went
            // on to fail outright, and the error that ended the run replaces it.
            let keep_existing = std::fs::read_to_string(&error_path)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .is_some_and(|existing| existing["status"] != "partial");
            if !keep_existing {
                let unit = error.downcast_ref::<UnitFailure>();
                let report = ErrorReport {
                    status: "error".into(),
                    stage: "review".into(),
                    message: format!("{error:#}"),
                    provider_error: unit.and_then(|failure| failure.provider_error.clone()),
                    validation_errors: Vec::new(),
                    attempts: unit
                        .map(|failure| failure.attempts.clone())
                        .unwrap_or_default(),
                    // What the run had found when it failed, as progress last
                    // recorded it, rather than a zero that reads as "nothing".
                    findings: earlier_progress
                        .as_ref()
                        .map_or(0, |progress| progress.findings),
                    duration_ms: started.elapsed().as_millis(),
                    usage_total: unit.map(|failure| UsageTotals::of(&failure.usage)),
                };
                if let Err(write_error) = write_json(&error_path, &report) {
                    eprintln!(
                        "errwise: warning: cannot write {}: {write_error:#}",
                        error_path.display()
                    );
                }
            }
            let mut progress = earlier_progress.unwrap_or_else(|| ProgressReport {
                status: "error".into(),
                mode: match options.mode {
                    ReviewMode::Diff { .. } => "diff".into(),
                    ReviewMode::Repo => "repo".into(),
                },
                provider: self.provider.name().into(),
                configured_model: self.provider.model().into(),
                findings: 0,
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

    /// One run's turn: the agent reads the unit and submits findings, and the
    /// result is the raw finding set plus what the turn cost. This is the
    /// shared kernel — no policy, no gate, no review artefact. What the
    /// findings mean, and what is written beside them, is the caller's.
    #[allow(clippy::too_many_arguments)]
    async fn run_unit_turn(
        &self,
        options: &ReviewOptions,
        mode_name: &str,
        inventory: &Inventory,
        workspace_root: &Path,
        diff_scope: Option<&DiffScope>,
        skipped: &[SkippedFile],
        files: Option<&[String]>,
        prompt: &ReviewPrompt,
        started: Instant,
    ) -> Result<UnitTurn> {
        let run_dir = options.output_dir.join("run");
        std::fs::create_dir_all(&run_dir)
            .with_context(|| format!("create run artifact directory {}", run_dir.display()))?;
        let mut raw = ReviewInput {
            findings: Vec::new(),
        };
        let mut infos = Vec::new();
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
            raw.findings.len(),
            repair_attempts,
            protocol_retries,
            started,
            "running",
            None,
        )?;
        {
            // The model is seeded with the inventory, not the source. Report
            // what actually goes out, so the log does not suggest a payload the
            // model never received.
            eprintln!(
            "errwise: review started ({} file(s), inventory {} chars; source is read via tools)",
            inventory.paths.len(),
            inventory.inventory.len()
        );
            let result = self
                .submit_inventory(
                    inventory,
                    workspace_root,
                    diff_scope,
                    files,
                    options,
                    prompt,
                )
                .await;
            let (mut attempts, turn_usage, turn_models) = match &result {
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
            for model in turn_models {
                if !model.is_empty() && !observed_models.contains(&model) {
                    observed_models.push(model);
                }
            }
            usage.extend(turn_usage);
            let artifact_dir = run_dir.clone();
            match result {
                Ok(success) => {
                    if success.repaired {
                        repair_attempts += 1;
                    }
                    if success.nudges > 0 {
                        warnings.push(format!(
                            "nudged the model {} time(s) to submit: it ended its turn without \
                             calling the submission tool",
                            success.nudges
                        ));
                    }
                    protocol_retries += success.protocol_retries;
                    write_artifacts(&artifact_dir, inventory, "ok", &mut attempts, None, &[])?;
                    let mut input: ReviewInput = serde_json::from_value(success.payload)
                        .context("deserialize validated findings")?;
                    let before = input.findings.len();
                    dedupe_findings(&mut input.findings);
                    if input.findings.len() != before {
                        warnings.push(format!(
                            "removed {} duplicate finding(s)",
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
                            attempt: accepted_attempt,
                            purpose: accepted_purpose.clone(),
                        });
                    }
                    let finding_count = input.findings.len();
                    raw.findings.append(&mut input.findings);
                    infos.push(ReviewInfo {
                        files: inventory.paths.clone(),
                        chars: inventory.inventory.len(),
                        findings: finding_count,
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
                        reviewed_files: infos.iter().flat_map(|info| info.files.clone()).collect(),
                        skipped: skipped.to_vec(),
                        review: infos.clone(),
                    };
                    write_json(
                        &options.output_dir.join("coverage.partial.json"),
                        &partial_coverage,
                    )?;
                    eprintln!(
                        "errwise: review complete: {} finding(s), {} protocol retries{}",
                        finding_count,
                        success.protocol_retries,
                        summary_line(&round_summary(&attempts)),
                    );
                    write_progress(
                        options,
                        mode_name,
                        self.provider.name(),
                        self.provider.model(),
                        raw.findings.len(),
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
                    let summary_tail = summary_line(&round_summary(&attempts));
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
                    write_artifacts(
                        &artifact_dir,
                        inventory,
                        "error",
                        &mut attempts,
                        failure.provider_error.as_ref(),
                        &failure.validation_errors,
                    )?;
                    write_json(&options.output_dir.join("findings.raw.partial.json"), &raw)?;
                    let unit_failure = UnitFailure {
                        message: failure.message.clone(),
                        provider_error: failure.provider_error.clone(),
                        attempts: attempts.clone(),
                        usage: usage.clone(),
                        models: observed_models.clone(),
                    };
                    let error_report = ErrorReport {
                        status: "error".into(),
                        stage: "review".into(),
                        message: failure.message.clone(),
                        provider_error: failure.provider_error,
                        validation_errors: failure.validation_errors,
                        attempts,
                        findings: raw.findings.len(),
                        duration_ms: started.elapsed().as_millis(),
                        usage_total: Some(UsageTotals::of(&usage)),
                    };
                    write_json(&options.output_dir.join("error.json"), &error_report)?;
                    write_progress(
                        options,
                        mode_name,
                        self.provider.name(),
                        self.provider.model(),
                        raw.findings.len(),
                        repair_attempts,
                        protocol_retries,
                        started,
                        "error",
                        Some(failure.message.clone()),
                    )?;
                    eprintln!(
                        "errwise: review failed after {} attempt(s): {}{}{}",
                        failure.attempts.len(),
                        failure.message,
                        provider_detail,
                        summary_tail
                    );
                    return Err(anyhow::Error::new(unit_failure));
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

        Ok(UnitTurn {
            raw,
            infos,
            origins,
            usage,
            observed_models,
            warnings,
            repair_attempts,
            protocol_retries,
        })
    }

    /// The unit plan of a repo-wide run: the files of each unit, and the paths a
    /// planner dropped (empty without one).
    ///
    /// [`UnitMode::Plan`] asks a model and falls back to [`UnitMode::Pack`] when
    /// the call or its plan cannot be used, so the deterministic floor is always
    /// in the path.
    async fn plan_units(
        &self,
        entries: &[FileEntry],
        imports: &ImportGraph,
        options: &ReviewOptions,
        usage: &mut Vec<Value>,
    ) -> (Vec<Unit>, Vec<String>) {
        let packed = || -> Vec<Unit> {
            let units = pack_units(entries, &options.units.pack);
            report_units(&units, options);
            units
        };
        match options.units.mode {
            UnitMode::Off => (
                vec![Unit {
                    paths: entries.iter().map(|file| file.path.clone()).collect(),
                    bytes: entries.iter().map(|file| file.bytes).sum(),
                    oversized: false,
                }],
                Vec::new(),
            ),
            UnitMode::Pack => (packed(), Vec::new()),
            UnitMode::Plan => {
                // A selection that already fits one unit gains nothing from a
                // planning call — the model could only make it worse — and a
                // small repository should not pay for one. The file and byte
                // caps mean this only happens for a genuinely small selection.
                let naive = pack_units(entries, &options.units.pack);
                if naive.len() <= 1 {
                    report_units(&naive, options);
                    return (naive, Vec::new());
                }
                match crate::planner::plan_with_model(
                    self.provider,
                    entries,
                    imports,
                    &options.units.pack,
                    usage,
                )
                .await
                {
                    Ok(planned) => {
                        report_units(&planned.units, options);
                        eprintln!(
                            "errwise: planner grouped {} file(s) into {} unit(s) and dropped {}",
                            entries.len(),
                            planned.units.len(),
                            planned.dropped.len()
                        );
                        (
                            planned.units,
                            planned.dropped.into_iter().map(|drop| drop.path).collect(),
                        )
                    }
                    Err(error) => {
                        eprintln!(
                            "errwise: warning: the unit planner failed ({error:#}); packing alone"
                        );
                        (packed(), Vec::new())
                    }
                }
            }
        }
    }

    async fn run_inner(
        &self,
        options: &ReviewOptions,
        started: Instant,
        started_wall: std::time::SystemTime,
    ) -> Result<ReviewOutcome> {
        let profile = options.scope.unwrap_or_default().profile();
        // The prompt is resolved once, here: the built-in one of the phase plus
        // the user's extension, if any. Everything that sends or hashes a prompt
        // uses this value, so what a run records is what it sent.
        let prompt =
            ReviewPrompt::load_for(profile, options.phase, options.extend_prompt.as_deref())?;
        // The rules are appended after the built-in prompt and after the user's
        // extension: they add to the contract, they never replace it.
        let prompt = match &options.rules {
            Some(rules) => rules.apply_to(prompt),
            None => prompt,
        };
        let workspace = Workspace::discover(&options.repo)?;
        let unit = select_unit(&workspace, options)?;
        let UnitSelection {
            mut selected,
            mut skipped,
            readable_paths,
            mode,
            base,
            head,
            diff_scope,
            repo_head,
            repo_tree,
            revision,
            inventory,
        } = unit;

        let mode_name = mode;
        // Units: a repo-wide run can be one turn per unit instead of one turn over
        // everything, which is what stops a large tree from compacting mid-turn
        // and re-reading itself. A diff run stays one turn — the diff is already
        // the partition — and so does `--units off`. (The CLI default is
        // `plan`.)
        let single = options.units.mode == UnitMode::Off || mode != "repo";
        // A filter that matches nothing is a configuration outcome, not a
        // failure: say so, skip the turn, and exit 0. No model call is made for
        // an empty selection.
        let nothing_selected = selected.is_empty();
        // Files the unit planner left out. Coverage is incomplete if any are.
        let mut planner_dropped = 0usize;
        let mut planner_usage: Vec<Value> = Vec::new();
        if nothing_selected {
            eprintln!(
                "errwise: warning: no files matched the include and exclude filters; nothing to review"
            );
        }
        // One plan entry is one turn: a unit, or one block of a file too large
        // for a single unit. The scope is the entry's reportable lines.
        let plans: Vec<(Option<PathBuf>, Inventory, Option<DiffScope>)> = if nothing_selected {
            Vec::new()
        } else if single {
            vec![(None, inventory, diff_scope.clone())]
        } else {
            let entries: Vec<FileEntry> = selected
                .iter()
                .map(|file| FileEntry {
                    path: file.path.clone(),
                    bytes: file.bytes.len(),
                })
                .collect();
            // Only the model planner reads the import edges.
            let imports = if options.units.mode == UnitMode::Plan {
                let graph = ImportGraph::build(
                    selected
                        .iter()
                        .map(|file| (file.path.as_str(), file.bytes.as_slice())),
                );
                eprintln!(
                    "errwise: imports: {} edge(s) between {} file(s)",
                    graph.edge_count(),
                    selected.len()
                );
                graph
            } else {
                ImportGraph::default()
            };
            let (units, dropped) = self
                .plan_units(&entries, &imports, options, &mut planner_usage)
                .await;
            // A file the planner dropped is not reviewed, and the coverage has
            // to say so rather than count it as read.
            planner_dropped = dropped.len();
            if !dropped.is_empty() {
                let mut kept = Vec::new();
                for file in selected.drain(..) {
                    if dropped.contains(&file.path) {
                        skipped.push(SkippedFile {
                            path: file.path,
                            reason: "dropped by the unit planner".into(),
                        });
                    } else {
                        kept.push(file);
                    }
                }
                selected = kept;
            }
            let mut plans = Vec::new();
            let mut index = 0usize;
            for unit in &units {
                let members: Vec<SelectedFile> = selected
                    .iter()
                    .filter(|file| unit.paths.contains(&file.path))
                    .cloned()
                    .collect();

                // A file too large for one unit is cut at its block boundaries
                // so no turn ends in the middle of a function. The pieces share
                // the file, each with its own lines as the reportable scope.
                let mut pieces: Vec<Option<DiffScope>> = Vec::new();
                if unit.oversized && members.len() == 1 {
                    let file = &members[0];
                    let text = String::from_utf8_lossy(&file.bytes);
                    let ranges = crate::blocks::split(&text, options.units.pack.max_unit_bytes);
                    if ranges.len() > 1 {
                        for (start, end) in ranges {
                            pieces.push(Some(DiffScope::from_ranges(vec![(
                                file.path.clone(),
                                start,
                                end,
                            )])));
                        }
                    }
                }
                if pieces.is_empty() {
                    pieces.push(diff_scope.clone());
                }

                for scope in pieces {
                    // A block piece carries no context lines: the block is the
                    // whole of what that turn reviews, and a neighbour line
                    // belongs to the piece next to it.
                    let context = if scope.as_ref().is_some_and(|s| !s.is_empty()) && unit.oversized
                    {
                        0
                    } else {
                        options.context_lines
                    };
                    let inventory = build_inventory(&members, scope.as_ref(), context)?;
                    let dir = options
                        .output_dir
                        .join("units")
                        .join(format!("unit-{index:03}"));
                    index += 1;
                    std::fs::create_dir_all(&dir)
                        .with_context(|| format!("create unit directory {}", dir.display()))?;
                    plans.push((Some(dir), inventory, scope));
                }
            }
            plans
        };
        let multiple = plans.len() > 1;
        // With units on, the unit *is* the file list under review, so the read
        // tools are confined to it by default: a unit that could read the whole
        // repository would be as wide as the single turn the units replaced.
        // `--unit-reach repo` gives the reach back, at the cost of the width.
        let confined = options.strict
            || (options.units.mode != UnitMode::Off && options.units.reach == UnitReach::Unit);
        if !single {
            eprintln!(
                "errwise: units: reads {}",
                if confined {
                    "are confined to each unit's files"
                } else {
                    "reach the whole repository"
                }
            );
        }
        // Up to `parallel` units are in flight at once. They do not depend on
        // each other, and a repository of many small units would otherwise spend
        // the whole run on round-trips it could overlap.
        let parallel = options.units.parallel.max(1);
        let mut outcomes: Vec<(usize, Result<UnitTurn>)> =
            futures_util::stream::iter(plans.iter().enumerate())
                .map(|(index, (dir, inventory, scope))| {
                    // Bind what the future needs as borrows or copies before the
                    // `async move`, so the closure does not move the run's own
                    // state into a single unit.
                    let root = workspace.root().to_path_buf();
                    let all_reachable = readable_paths.clone();
                    let skipped = skipped.as_slice();
                    let prompt = &prompt;
                    async move {
                        let mut unit_options = options.clone();
                        if let Some(dir) = dir {
                            unit_options.output_dir = dir.clone();
                        }
                        let reach: Vec<String> = if confined {
                            inventory.paths.clone()
                        } else {
                            all_reachable
                        };
                        let turn = self
                            .run_unit_turn(
                                &unit_options,
                                mode_name,
                                inventory,
                                &root,
                                scope.as_ref(),
                                skipped,
                                confined.then_some(reach.as_slice()),
                                prompt,
                                started,
                            )
                            .await;
                        (index, turn)
                    }
                })
                .buffer_unordered(parallel)
                .collect()
                .await;
        // Reassemble in plan order, so the merged report does not depend on
        // which unit happened to finish first.
        outcomes.sort_by_key(|(index, _)| *index);

        let mut merged = UnitTurn::empty();
        // A unit that failed must not throw away the units that completed: a
        // late failure in a long run would otherwise lose every finding the run
        // already paid for. The completed units are reported and the run exits
        // 2. Only when no unit completed is there nothing to keep, and the
        // failure is returned as before.
        let mut failed_units: Vec<(usize, anyhow::Error)> = Vec::new();
        let mut completed_units = 0usize;
        for (index, turn) in outcomes {
            let turn = match turn {
                Ok(turn) => turn,
                Err(error) => {
                    // A failed unit's calls were made and billed: its usage and
                    // models belong in the run's accounting all the same.
                    if let Some(failure) = error.downcast_ref::<UnitFailure>() {
                        merged.usage.extend(failure.usage.iter().cloned());
                        for model in &failure.models {
                            if !model.is_empty() && !merged.observed_models.contains(model) {
                                merged.observed_models.push(model.clone());
                            }
                        }
                    }
                    failed_units.push((index, error));
                    continue;
                }
            };
            completed_units += 1;
            if multiple {
                merged.warnings.push(format!(
                    "unit {}/{} read {} file(s)",
                    index + 1,
                    plans.len(),
                    plans[index].1.paths.len()
                ));
            }
            merged.absorb(turn);
        }
        if completed_units == 0 && !failed_units.is_empty() {
            // Nothing is written for this run, so the error is what carries the
            // usage of all of its calls to the caller.
            let mut billed = planner_usage.clone();
            billed.append(&mut merged.usage);
            eprintln!("errwise: usage {}", UsageTotals::of(&billed).line());
            if let Some(failure) = failed_units[0].1.downcast_mut::<UnitFailure>() {
                failure.usage = billed;
            }
            // The first failure stays the error (its type is still there to
            // downcast); the others are named in its context so none is lost.
            let others = failed_units
                .iter()
                .skip(1)
                .map(|(index, error)| format!("unit {}/{}: {error:#}", index + 1, plans.len()))
                .collect::<Vec<_>>();
            let (index, error) = failed_units.swap_remove(0);
            if others.is_empty() {
                return Err(error);
            }
            return Err(error.context(format!(
                "all {} units failed; unit {}/{} shown below, the others: {}",
                plans.len(),
                index + 1,
                plans.len(),
                others.join("; ")
            )));
        }
        // Files no completed unit covered were not reviewed, and the coverage
        // has to say so. A file split into pieces is still counted as reviewed
        // when any piece completed; `complete` is false either way.
        let failed_message = failed_units
            .iter()
            .map(|(index, error)| format!("unit {}/{}: {error:#}", index + 1, plans.len()))
            .collect::<Vec<_>>()
            .join("; ");
        if !failed_units.is_empty() {
            let failed: std::collections::BTreeSet<usize> =
                failed_units.iter().map(|(index, _)| *index).collect();
            let covered: std::collections::BTreeSet<&String> = plans
                .iter()
                .enumerate()
                .filter(|(index, _)| !failed.contains(index))
                .flat_map(|(_, plan)| plan.1.paths.iter())
                .collect();
            let unreviewed: std::collections::BTreeSet<String> = plans
                .iter()
                .enumerate()
                .filter(|(index, _)| failed.contains(index))
                .flat_map(|(_, plan)| plan.1.paths.iter())
                .filter(|path| !covered.contains(path))
                .cloned()
                .collect();
            let mut kept = Vec::new();
            for file in selected.drain(..) {
                if unreviewed.contains(&file.path) {
                    skipped.push(SkippedFile {
                        path: file.path,
                        reason: "the review of its unit failed".into(),
                    });
                } else {
                    kept.push(file);
                }
            }
            selected = kept;
            eprintln!(
                "errwise: error: {} of {} unit(s) failed; reporting the findings of the {} completed unit(s) and exiting 2",
                failed_units.len(),
                plans.len(),
                completed_units
            );
        }
        let units_failed = failed_units.len();
        let UnitTurn {
            raw,
            infos,
            origins,
            usage,
            observed_models,
            mut warnings,
            repair_attempts,
            protocol_retries,
        } = merged;
        if nothing_selected {
            warnings
                .push("no files matched the include and exclude filters; nothing to review".into());
        }
        if units_failed > 0 {
            warnings.push(format!(
                "{units_failed} of {} unit(s) failed; the findings are those of the completed unit(s): {failed_message}",
                plans.len()
            ));
        }

        let mut report = ScoredReport::unscored(&raw.findings);
        // A run that applies rules routes every finding here, where both the
        // rules and the source are in reach: a rule that names a damage
        // category makes its findings block.
        if let Some(rules) = &options.rules {
            for finding in &mut report.findings {
                finding.gate = Some(rules.gate_for(finding.rule_id.as_deref(), &finding.path));
            }
        }
        let reviewed_files = selected.len();
        let skipped_files = skipped.len();
        let reviewed_paths: Vec<String> = selected.iter().map(|file| file.path.clone()).collect();
        // Tagged, so a finding set produced by this generation of the tool can
        // never be mistaken for one an older single-shot run produced.
        let input_fingerprint =
            fingerprint_input_tagged_for(&raw, "errwise-agentic-input-v3", prompt.schema())?;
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
        let refutation = refute::refute_findings(
            &mut report,
            &options.refute,
            &profile,
            workspace.root(),
            &readable_paths,
            &revision,
            options.baseline_aware,
            self.refute_provider.unwrap_or(self.provider),
            &options.output_dir,
        )
        .await?;
        // After the counter-check, so a refuted finding is not classified.
        let damage = damage::classify_findings(
            &mut report,
            &options.damage,
            workspace.root(),
            &readable_paths,
            &revision,
            self.damage_provider.unwrap_or(self.provider),
            &options.output_dir,
        )
        .await?;
        // After the counter-check, so a refuted finding is not tested; before
        // the artefacts are written, so they carry the verdicts.
        let verification = verify::verify_findings(
            &mut report,
            &options.verify,
            workspace.root(),
            self.verify_provider.unwrap_or(self.provider),
            &options.output_dir,
        )
        .await?;
        let blocking = report.blocks(options.baseline_aware);
        // A counter-check that never returned a verdict is a technical failure,
        // not a considered `unsure`, and it must be visible: exit 2 rather than
        // let it hide behind a clean run or a block it removed.
        if refutation.errors > 0 {
            eprintln!(
                "errwise: error: {} counter-check(s) returned no verdict; exiting 2",
                refutation.errors
            );
        }
        // What went wrong, for `run.json`, `progress.json` and `error.json`
        // alike: a consumer that reads the artefacts instead of the exit code
        // must see the same failure the exit code reports.
        let mut problems: Vec<String> = Vec::new();
        if units_failed > 0 {
            problems.push(format!(
                "{units_failed} of {} unit(s) failed: {failed_message}",
                plans.len()
            ));
        }
        if refutation.errors > 0 {
            problems.push(format!(
                "{} counter-check(s) returned no verdict",
                refutation.errors
            ));
        }
        if damage.errors > 0 {
            eprintln!(
                "errwise: error: {} damage classification(s) returned no category; exiting 2",
                damage.errors
            );
            problems.push(format!(
                "{} damage classification(s) returned no category",
                damage.errors
            ));
        }
        let partial = !problems.is_empty();
        let exit_code = if partial {
            crate::EXIT_ERROR
        } else if blocking {
            1
        } else {
            0
        };
        let coverage = (mode == "repo").then_some(CoverageReport {
            complete: planner_dropped == 0 && units_failed == 0,
            reviewed_files: reviewed_paths,
            skipped,
            review: infos.clone(),
        });
        let context_read_bytes: usize = infos.iter().map(|info| info.context_bytes).sum();
        let context_rounds: usize = infos.iter().map(|info| info.context_rounds).sum();
        let environment = RunEnvironment {
            requested_model: self.provider.model().into(),
            temperature: options.sampling.temperature,
            provider_slug: options.sampling.provider_slug.clone(),
            reasoning_enabled: options.sampling.reasoning_enabled,
            reasoning_effort: options.sampling.reasoning_effort.clone(),
            max_file_bytes: options.max_file_bytes,
            context_lines: options.context_lines,
            repo_head,
            repo_tree,
            agentic: true,
            max_steps: options.max_steps,
            context_read_bytes,
            context_rounds,
            scope: profile.scope.as_str().into(),
            prompt_id: prompt.id.clone(),
            schema_sha256: format!("sha256:{}", sha256_hex(prompt.schema().as_bytes())),
            agentic_prompt_sha256: format!("sha256:{}", sha256_hex(prompt.text.as_bytes())),
            prompt_extension: prompt
                .extension_path
                .as_ref()
                .map(|path| PromptExtensionRecord {
                    path: path.display().to_string(),
                    sha256: prompt.extension_sha256.clone().unwrap_or_default(),
                }),
            rules: options.rules.as_ref().map(RulesRecord::of),
            provider_endpoint: None,
            started_at: rfc3339_utc(started_wall),
            finished_at: rfc3339_utc(std::time::SystemTime::now()),
        };
        let mut run = RunReport {
            tool: "errwise".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            // `partial`: some units failed, or a counter-check returned no
            // verdict. The findings are written all the same; the exit code
            // is 2.
            status: if partial { "partial" } else { "ok" }.into(),
            mode: mode.into(),
            provider: self.provider.name().into(),
            model: if observed_models.is_empty() {
                self.provider.model().into()
            } else {
                observed_models.join(",")
            },
            findings: report.findings.len(),
            blocking,
            categories: CategoryCounts::of(&report.findings, options.baseline_aware),
            exit_code,
            duration_ms: started.elapsed().as_millis(),
            base,
            head,
            reviewed_files,
            skipped_files,
            repair_attempts,
            protocol_retries,
            warnings,
            usage_total: UsageTotals::of(
                planner_usage
                    .iter()
                    .chain(&usage)
                    .chain(&refutation.usage)
                    .chain(&damage.usage)
                    .chain(&verification.usage),
            ),
            usage,
            refutation,
            verification,
            damage,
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
            raw.findings.len(),
            repair_attempts,
            protocol_retries,
            started,
            if partial { "partial" } else { "ok" },
            partial.then(|| problems.join("; ")),
        )?;
        if partial {
            // Written beside the results, so a reader looking for an error
            // finds one; the findings of the completed units are in the
            // ordinary result files. The first failed unit's provider error
            // and attempts come along, so the cause is not only in units/.
            let first_failure = failed_units
                .iter()
                .find_map(|(_, error)| error.downcast_ref::<UnitFailure>());
            let error_report = ErrorReport {
                status: "partial".into(),
                stage: if units_failed > 0 { "review" } else { "refute" }.into(),
                message: problems.join("; "),
                provider_error: first_failure.and_then(|failure| failure.provider_error.clone()),
                validation_errors: Vec::new(),
                attempts: first_failure
                    .map(|failure| failure.attempts.clone())
                    .unwrap_or_default(),
                findings: raw.findings.len(),
                duration_ms: started.elapsed().as_millis(),
                usage_total: Some(run.usage_total.clone()),
            };
            write_json(&options.output_dir.join("error.json"), &error_report)?;
        }
        write_run_report(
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
    async fn submit_inventory(
        &self,
        inventory: &Inventory,
        repo_root: &Path,
        diff_scope: Option<&DiffScope>,
        files: Option<&[String]>,
        options: &ReviewOptions,
        prompt: &ReviewPrompt,
    ) -> std::result::Result<ReviewSuccess, Box<ReviewFailure>> {
        let trace = options.output_dir.join("run").join("rounds.jsonl");
        agent::submit_inventory(
            self.provider,
            inventory,
            repo_root,
            diff_scope,
            files,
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
    findings: usize,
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
            findings,
            repair_attempts,
            protocol_retries,
            duration_ms: started.elapsed().as_millis(),
            error,
        },
    )
}

fn write_artifacts(
    dir: &Path,
    inventory: &Inventory,
    status: &str,
    attempts: &mut [ModelAttempt],
    provider_error: Option<&ProviderError>,
    validation_errors: &[String],
) -> Result<()> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("create run artifact directory {}", dir.display()))?;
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
        "files": inventory.paths,
        "chars": inventory.inventory.len(),
        "summary": round_summary(attempts),
        "attempts": attempts,
        "provider_error": provider_error,
        "validation_errors": validation_errors,
    });
    write_json(&dir.join("status.json"), &status_value)
}

/// A short tail for the review's stderr line: rounds, tokens and cost. A review that
/// never got past its first round prints a row of zeroes, which is exactly what
/// happened.
fn summary_line(summary: &Value) -> String {
    let tokens = summary.get("tokens").and_then(Value::as_u64).unwrap_or(0);
    let cost = summary.get("cost").and_then(Value::as_f64);
    let mut line = format!(", {tokens} tokens");
    if let Some(reasoning) = summary.get("reasoning_tokens").and_then(Value::as_u64) {
        line.push_str(&format!(" ({reasoning} reasoning)"));
    }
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

/// Which files of the run the review opened as caller context, folded over the
/// review's attempts by step number, the same way `round_summary` folds them. The
/// round count and the byte count come from the review's own state, which knows
/// them exactly; this is only the path list.
fn context_paths(attempts: &[ModelAttempt]) -> Vec<String> {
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

/// A compact, computed view of what the review did, written next to the raw steps so
/// a run can be judged without post-processing the JSON.
///
/// Counts are taken from the recorded steps (including the `text`, `truncated`,
/// `transport` and `compact` pseudo-steps), tokens and cost from the usage each
/// step carries.
///
/// Every attempt holds the steps recorded around it — a submission carries the
/// whole prefix, an abort attempt only the tail — so the same round may appear
/// in more than one attempt. The steps are folded by step number first;
/// otherwise a review with five attempts would report its early rounds five
/// times. The same fold is what makes `tokens` truthful: the usage lives on the
/// rounds, not on the attempt, so summing the attempts would report a paid-for
/// run as zero tokens.
fn round_summary(attempts: &[ModelAttempt]) -> Value {
    let mut by_step: BTreeMap<usize, &AgenticStep> = BTreeMap::new();
    for attempt in attempts {
        for step in &attempt.agentic_steps {
            by_step.insert(step.step, step);
        }
    }

    let mut rounds = 0usize;
    let mut reads = 0usize;
    let mut searches = 0usize;
    let mut submissions = 0usize;
    let mut rejected = 0usize;
    let mut models: Vec<String> = Vec::new();
    for step in by_step.values() {
        rounds += 1;
        // Three tools can appear: Thegan's `read` and `grep`, and the
        // submission. The rest of the old vocabulary — prose rounds, truncation
        // nudges, compactions, transport retries, stalls — described a loop
        // errwise no longer owns, so it is gone with it.
        match step.tool.as_str() {
            "read" => reads += 1,
            "grep" => searches += 1,
            "submit_findings" | "submit_refutation" | "submit_verdicts" => submissions += 1,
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
    }
    // Tokens and cost come from the attempt, not the round. Thegan reports one
    // usage per turn — the sum over every call the turn made — so there is no
    // per-round figure to read; a summary that looked for one reported zero
    // tokens for a run that had paid for every call it made.
    let mut tokens = 0u64;
    let mut cost = 0f64;
    let mut has_cost = false;
    let mut reasoning: Option<u64> = None;
    for attempt in attempts {
        if let Some(usage) = &attempt.usage {
            if let Some(total) = usage.get("total_tokens").and_then(Value::as_u64) {
                tokens += total;
            }
            if let Some(reported) = usage.get("cost").and_then(Value::as_f64) {
                cost += reported;
                has_cost = true;
            }
            if let Some(reported) = usage.get("reasoning_tokens").and_then(Value::as_u64) {
                reasoning = Some(reasoning.unwrap_or(0) + reported);
            }
        }
    }
    let mut summary = json!({
        "rounds": rounds,
        "reads": reads,
        "searches": searches,
        "submissions": submissions,
        "rejected_rounds": rejected,
        "tokens": tokens,
    });
    if has_cost {
        summary["cost"] = json!(cost);
    }
    if let Some(reasoning) = reasoning {
        summary["reasoning_tokens"] = json!(reasoning);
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
    tag: &str,
    schema_text: &str,
) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(tag.as_bytes());
    hasher.update(b"\0");
    hasher.update(serde_json::to_vec(raw)?);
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

/// Build the run's inventory from every selected file: the paths under review
/// and the line ranges in scope, as one list. There is no grouping and no size
/// cap — the model reads what it needs from each file.
/// Say what the plan came out as, and name the files that exceed the budget:
/// each is cut at its own block boundaries, so it stands alone as a *file* but
/// is reviewed in pieces.
fn report_units(units: &[Unit], options: &ReviewOptions) {
    let files: usize = units.iter().map(|unit| unit.paths.len()).sum();
    let cap = match options.units.pack.max_files_per_unit {
        0 => String::new(),
        cap => format!(", at most {cap} file(s) per unit"),
    };
    eprintln!(
        "errwise: units: {} unit(s) over {} file(s), budget {} bytes{cap}",
        units.len(),
        files,
        options.units.pack.max_unit_bytes,
    );
    let oversized: Vec<&str> = units
        .iter()
        .filter(|unit| unit.oversized)
        .map(|unit| unit.paths[0].as_str())
        .collect();
    if !oversized.is_empty() {
        let shown = oversized
            .iter()
            .take(5)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        eprintln!(
            "errwise: warning: {} file(s) exceed the unit budget and are cut at their block \
             boundaries: {}",
            oversized.len(),
            shown
        );
    }
}

fn build_inventory(
    files: &[SelectedFile],
    diff_scope: Option<&DiffScope>,
    context_lines: usize,
) -> Result<Inventory> {
    let mut paths: Vec<String> = Vec::new();
    let mut lines: Vec<InventoryLine> = Vec::new();
    for file in files {
        let path = &file.path;
        let text = std::str::from_utf8(&file.bytes)
            .with_context(|| format!("decode selected file {path} as UTF-8"))?;
        let ranges = file_ranges(path, text, diff_scope, context_lines);
        let total_lines = text.lines().count();
        for (start, end) in ranges {
            if !paths.contains(path) {
                paths.push(path.clone());
            }
            lines.push((path.clone(), start, end, total_lines));
        }
    }
    Ok(make_inventory_of(&paths, &lines))
}

/// The first user message of a review: the files of the review and the lines under
/// review, without a single line of source. A review that was handed the source
/// would not have to read anything.
fn make_inventory(lines: &[InventoryLine]) -> String {
    let mut out = String::from("Files under review:\n\n");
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
        "\nNo source is included in this message. Read the lines you need with read; a finding may only cite a file you read.",
    );
    out
}

/// One inventory entry: a file, and the line range of it that the review may
/// report on.
type InventoryLine = (String, usize, usize, usize);

fn make_inventory_of(paths: &[String], lines: &[InventoryLine]) -> Inventory {
    Inventory {
        paths: paths.to_vec(),
        inventory: make_inventory(lines),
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

#[allow(clippy::too_many_arguments)]
fn write_run_report(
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
    write_json(&dir.join("findings.json"), report)?;
    write_findings_jsonl(&dir.join("findings.jsonl"), report, origins)?;
    std::fs::write(
        dir.join("review.md"),
        crate::report::with_usage(
            crate::report::render_markdown(report, baseline_diff, options.baseline_aware),
            &run.usage_total,
        ),
    )?;
    if options.artefacts.writes_sarif() {
        write_json(
            &dir.join("results.sarif"),
            &crate::report::sarif_with_usage(
                crate::report::render_sarif(report, options.baseline_aware),
                &run.usage_total,
            ),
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

/// One line per finding, flattened for stability analysis: the anchor (path,
/// pattern, line range), the rule that routed it, and where the finding was
/// produced.
///
/// The report JSON already contains most of this, but it is nested, lacks the
/// round/attempt origin, and is rewritten wholesale on every run. A line-oriented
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
            "attempt": origin.map(|origin| origin.attempt),
            "attempt_purpose": origin.map(|origin| origin.purpose.clone()),
        });
        out.push_str(&serde_json::to_string(&finding_record(finding, extra))?);
        out.push('\n');
    }
    crate::atomic::write(path, out)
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
    // Likewise the damage fields: only when the damage pass classified it.
    if let Some(damage) = &finding.damage {
        if let Some(object) = record.as_object_mut() {
            object.insert("damage_category".into(), json!(damage.category));
            object.insert("damage_trigger".into(), json!(damage.trigger));
            if let Some(class) = &damage.trigger_class {
                object.insert("damage_trigger_class".into(), json!(class));
                object.insert("damage_trigger_blocks".into(), json!(damage.trigger_blocks));
            }
            object.insert("damage_consequence".into(), json!(damage.consequence));
            object.insert("damage_reason".into(), json!(damage.reason));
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

pub fn baseline_from_file(path: &Path) -> Result<Baseline> {
    let input = crate::validate::read_input(path)?;
    Ok(Baseline::from_input(&input))
}

pub fn empty_report() -> ScoredReport {
    ScoredReport::unscored(&[])
}

pub fn json_findings(findings: Vec<Finding>) -> Value {
    json!({ "findings": findings })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_finding_record_carries_the_damage_category_when_it_was_classified() {
        let input: ReviewInput = serde_json::from_value(json!({"findings": [{
            "path": "a.c", "line_start": 3, "line_end": 4,
            "evidence": [{"path": "a.c", "line": 4, "quote": "fclose(f);"}],
            "message": "fclose result ignored", "suggestion": null, "confidence": 0.8
        }]}))
        .unwrap();
        let mut report = ScoredReport::unscored(&input.findings);

        // Without a damage category the record stays as it was.
        let plain = finding_record(&report.findings[0], json!({}));
        assert!(plain.get("damage_category").is_none());

        report.findings[0].damage = Some(crate::model::Damage {
            category: "data_loss".into(),
            trigger: "disk full".into(),
            trigger_class: Some("environment_fault".into()),
            trigger_blocks: false,
            consequence: "truncated file".into(),
            reason: "the flush error is lost".into(),
            evidence: Vec::new(),
            model: "m".into(),
            prompt_sha256: String::new(),
            schema_sha256: String::new(),
            usage: None,
        });
        let record = finding_record(&report.findings[0], json!({"agreement_quorum": true}));
        assert_eq!(record["damage_category"], "data_loss");
        assert_eq!(record["damage_trigger"], "disk full");
        assert_eq!(record["damage_trigger_class"], "environment_fault");
        assert_eq!(record["damage_trigger_blocks"], false);
        assert_eq!(record["damage_consequence"], "truncated file");
        assert_eq!(record["damage_reason"], "the flush error is lost");
        assert_eq!(record["agreement_quorum"], true);
    }

    #[test]
    fn the_gateless_kernel_runs_in_the_exploration_phase() {
        let kernel = KernelOptions {
            repo: PathBuf::from("/tmp"),
            mode: ReviewMode::Repo,
            scope: None,
            extend_prompt: None,
            output_dir: PathBuf::from("/tmp"),
            include: Vec::new(),
            exclude: Vec::new(),
            max_file_bytes: 200_000,
            context_lines: 30,
            strict: false,
            sampling: SamplingOptions::default(),
            max_steps: DEFAULT_MAX_STEPS,
            refute: RefuteOptions::default(),
            units: UnitPlan::off(),
        };
        assert_eq!(kernel.without_gate().phase, PromptPhase::Exploration);
        assert_eq!(kernel.without_gate().artefacts, ArtefactMode::Diagnosis);
    }

    fn test_options(repo: &Path, output: &Path) -> ReviewOptions {
        ReviewOptions {
            repo: repo.to_path_buf(),
            mode: ReviewMode::Repo,
            scope: None,
            phase: crate::scope::PromptPhase::Review,
            extend_prompt: None,
            output_dir: output.to_path_buf(),
            artefacts: ArtefactMode::default(),
            rules: None,
            baseline_path: None,
            include: vec!["**".into()],
            exclude: default_excludes(),
            max_file_bytes: 200_000,
            context_lines: 30,
            strict: false,
            baseline_aware: false,
            sampling: SamplingOptions::default(),
            max_steps: DEFAULT_MAX_STEPS,
            refute: RefuteOptions::default(),
            verify: VerifyOptions::default(),
            damage: DamageOptions::default(),
            units: UnitPlan::off(),
        }
    }

    /// The same options with an explicit round budget.
    fn options(repo: &Path, output: &Path, max_steps: usize) -> ReviewOptions {
        ReviewOptions {
            max_steps,
            ..test_options(repo, output)
        }
    }

    fn paths_of(units: &[Unit]) -> Vec<Vec<String>> {
        units.iter().map(|unit| unit.paths.clone()).collect()
    }

    fn entry(path: &str, bytes: usize) -> FileEntry {
        FileEntry {
            path: path.to_string(),
            bytes,
        }
    }

    #[tokio::test]
    async fn units_off_keeps_one_unit_over_everything() {
        let provider = ScriptedProvider::new(vec![]);
        let reviewer = Reviewer::new(&provider);
        let options = test_options(Path::new("/tmp"), Path::new("/tmp"));
        let files = vec![entry("a.rs", 60), entry("b.rs", 60)];
        let (plan, dropped) = reviewer
            .plan_units(&files, &ImportGraph::default(), &options, &mut Vec::new())
            .await;
        assert_eq!(
            paths_of(&plan),
            vec![vec!["a.rs".to_string(), "b.rs".to_string()]]
        );
        assert!(dropped.is_empty());
    }

    #[tokio::test]
    async fn plan_skips_the_model_when_the_selection_is_one_unit() {
        // A provider with no scripted response fails loudly if it is asked
        // anything, so reaching zero rounds is the proof: the selection already
        // fits one unit and a planning call would only add cost.
        let provider = ScriptedProvider::new(vec![]);
        let reviewer = Reviewer::new(&provider);
        let mut options = test_options(Path::new("/tmp"), Path::new("/tmp"));
        options.units = UnitPlan::default();
        assert_eq!(options.units.mode, UnitMode::Plan);
        let files = vec![entry("a.rs", 10), entry("b.rs", 10)];
        let (plan, dropped) = reviewer
            .plan_units(&files, &ImportGraph::default(), &options, &mut Vec::new())
            .await;
        assert_eq!(
            paths_of(&plan),
            vec![vec!["a.rs".to_string(), "b.rs".to_string()]]
        );
        assert!(dropped.is_empty());
        assert_eq!(provider.round_count(), 0, "the planner was called");
    }

    #[tokio::test]
    async fn pack_units_partitions_the_repo_selection() {
        let provider = ScriptedProvider::new(vec![]);
        let reviewer = Reviewer::new(&provider);
        let mut options = test_options(Path::new("/tmp"), Path::new("/tmp"));
        options.units = UnitPlan {
            mode: UnitMode::Pack,
            pack: crate::units::UnitOptions {
                max_unit_bytes: 100,
                max_files_per_unit: 0,
            },
            ..UnitPlan::off()
        };
        let files = vec![entry("a.rs", 60), entry("b.rs", 60), entry("c.rs", 10)];
        let (plan, dropped) = reviewer
            .plan_units(&files, &ImportGraph::default(), &options, &mut Vec::new())
            .await;
        assert!(dropped.is_empty());
        let plan = paths_of(&plan);
        assert_eq!(plan.len(), 2, "60 and 60+10 do not share a 100-byte unit");
        assert_eq!(plan[0], vec!["a.rs"]);
        assert_eq!(plan[1], vec!["b.rs", "c.rs"]);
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
        // never read is refused even though the file belongs to the review.
        std::fs::write(
            repo.path().join("ledger.py"),
            "def write():\n    pass\nthird line of the ledger\n",
        )
        .unwrap();
        run_git(&["add", "payment.py", "ledger.py"]);
        run_git(&["commit", "-q", "-m", "fixture"]);
        repo
    }

    /// `test_repo` plus a second commit that changes `ledger.py`, so a diff
    /// from the first commit has something in it.
    fn diff_repo() -> tempfile::TempDir {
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
        git(&["tag", "base"]);
        std::fs::write(
            repo.path().join("ledger.py"),
            "def write():\n    raise\nthird line of the ledger\n",
        )
        .unwrap();
        git(&["commit", "-q", "-am", "change"]);
        git(&["tag", "change"]);
        repo
    }

    fn diff_options(repo: &Path, output: &Path, head: &str) -> ReviewOptions {
        ReviewOptions {
            mode: ReviewMode::Diff {
                base: "base".into(),
                head: head.into(),
            },
            ..test_options(repo, output)
        }
    }

    #[test]
    fn diff_mode_reviews_the_checked_out_head() {
        let repo = diff_repo();
        let output = tempfile::tempdir().unwrap();
        let workspace = Workspace::discover(repo.path()).unwrap();
        let unit = select_unit(
            &workspace,
            &diff_options(repo.path(), output.path(), "HEAD"),
        )
        .unwrap();
        let paths: Vec<&str> = unit.selected.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["ledger.py"]);
    }

    #[test]
    fn diff_mode_refuses_a_head_that_is_not_checked_out() {
        let repo = diff_repo();
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["checkout", "-q", "base"])
            .status()
            .unwrap();
        assert!(status.success());
        let output = tempfile::tempdir().unwrap();
        let workspace = Workspace::discover(repo.path()).unwrap();
        let Err(error) = select_unit(
            &workspace,
            &diff_options(repo.path(), output.path(), "change"),
        ) else {
            panic!("a head that is not checked out must be refused");
        };
        assert!(
            format!("{error:#}").contains("checked out"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn diff_mode_refuses_local_edits_in_a_reviewed_file() {
        let repo = diff_repo();
        std::fs::write(repo.path().join("ledger.py"), "# edited\n").unwrap();
        let output = tempfile::tempdir().unwrap();
        let workspace = Workspace::discover(repo.path()).unwrap();
        let Err(error) = select_unit(
            &workspace,
            &diff_options(repo.path(), output.path(), "HEAD"),
        ) else {
            panic!("a locally edited reviewed file must be refused");
        };
        let message = format!("{error:#}");
        assert!(
            message.contains("local") && message.contains("ledger.py"),
            "unexpected error: {message}"
        );
    }

    #[test]
    fn diff_mode_allows_local_edits_in_a_context_file() {
        let repo = diff_repo();
        std::fs::write(repo.path().join("payment.py"), "# edited\n").unwrap();
        let output = tempfile::tempdir().unwrap();
        let workspace = Workspace::discover(repo.path()).unwrap();
        select_unit(
            &workspace,
            &diff_options(repo.path(), output.path(), "HEAD"),
        )
        .unwrap();
    }

    fn valid_payload() -> Value {
        json!({
            "findings": [{
                "rule_id": null,
                "path": "payment.py",
                "line_start": 17,
                "line_end": 19,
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
        /// The review runs on Thegan's loop, which owns its own provider; this
        /// hands it the scripted one.
        fn thegan_provider(&self) -> Option<thegan::agent::Provider> {
            Some(
                thegan::agent::Provider::with_transport(std::sync::Arc::new(self.clone()))
                    // The script answers a fixed number of rounds; a retry it
                    // did not expect would run it dry.
                    .with_retries(0, 0),
            )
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
                    prompt_tokens: usage
                        .get("prompt_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    completion_tokens: usage
                        .get("completion_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    total_tokens: usage
                        .get("total_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    cost: usage.get("cost").and_then(Value::as_f64),
                    reasoning_tokens: usage
                        .pointer("/completion_tokens_details/reasoning_tokens")
                        .and_then(Value::as_u64),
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
    async fn failed_review_writes_error_and_partial_artifacts() {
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
        assert!(format!("{error:#}").contains("review:"));

        let error_report: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("error.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(error_report["status"], "error");
        assert_eq!(error_report["stage"], "review");
        // The transport is Thegan's now, so a review that never submits is a model
        // failure, not a provider error: the message says what happened, and
        // there is no provider error to record.
        assert!(error_report["provider_error"].is_null());
        assert!(
            error_report["message"]
                .as_str()
                .is_some_and(|message| message.contains("the agent loop failed")),
            "{}",
            error_report["message"]
        );
        assert_eq!(error_report["attempts"].as_array().unwrap().len(), 1);

        let progress: ProgressReport = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("progress.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(progress.status, "error");
        // Retrying the transport is Thegan's, so a run no longer counts protocol
        // retries of its own.
        assert_eq!(progress.protocol_retries, 0);
        assert!(progress.error.is_some());
        assert!(output.path().join("findings.raw.partial.json").is_file());
        assert!(!output.path().join("findings.scored.json").exists());
    }

    #[tokio::test]
    async fn a_failed_unit_keeps_the_findings_of_the_completed_units() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let mut options = test_options(repo.path(), output.path());
        // One file per unit, one unit at a time: `ledger.py` first, then
        // `payment.py`. The first unit fails, the second reports a finding.
        options.units = UnitPlan {
            mode: UnitMode::Pack,
            pack: crate::units::UnitOptions {
                max_unit_bytes: 1_000_000,
                max_files_per_unit: 1,
            },
            parallel: 1,
            ..UnitPlan::off()
        };
        let provider = ScriptedProvider::new(vec![
            Err(missing_tool_error("the ledger unit fails")),
            Ok(tool_round(crate::providers::TOOL_NAME, valid_payload())),
        ]);
        let outcome = Reviewer::new(&provider).run(&options).await.unwrap();
        assert_eq!(outcome.run.exit_code, crate::EXIT_ERROR);
        assert_eq!(outcome.run.status, "partial");
        assert_eq!(outcome.report.findings.len(), 1);
        assert_eq!(outcome.report.findings[0].path, "payment.py");
        let coverage = outcome.coverage.as_ref().unwrap();
        assert!(!coverage.complete);
        assert_eq!(coverage.reviewed_files, vec!["payment.py".to_string()]);
        assert!(coverage
            .skipped
            .iter()
            .any(|file| file.path == "ledger.py" && file.reason.contains("failed")));

        // The ordinary result files are written, and an error report beside them.
        let findings: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("findings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(findings["findings"].as_array().unwrap().len(), 1);
        assert!(output.path().join("review.md").is_file());
        let run: Value =
            serde_json::from_str(&std::fs::read_to_string(output.path().join("run.json")).unwrap())
                .unwrap();
        assert_eq!(run["exit_code"], crate::EXIT_ERROR);
        let error_report: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("error.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(error_report["status"], "partial");
        assert_eq!(error_report["findings"], 1);
        let progress: ProgressReport = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("progress.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(progress.status, "partial");
    }

    #[tokio::test]
    async fn an_escape_only_difference_is_no_longer_a_failed_review() {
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
                    "rule_id": null,
                    "path": "payment.py",
                    "line_start": 2,
                    "line_end": 2,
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
    async fn successful_run_writes_progress_and_artifacts() {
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
        assert_eq!(progress.findings, 1);
        assert!(progress.error.is_none());
        assert!(output.path().join("findings.json").is_file());
        // The provider's raw response is Thegan's to record now: a run points
        // `THEGAN_DEBUG_DIR` at a directory when it wants the transcript.
        assert!(output.path().join("run/attempt-1-payload.json").is_file());
        // The run environment is recorded so two runs can be proven identical.
        assert_eq!(
            outcome.run.environment.requested_model,
            "deepseek/deepseek-v4.1-flash"
        );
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
        assert!(
            record.get("pattern_id").is_none(),
            "the finding record no longer carries a pattern"
        );
        assert_eq!(record["line_start"], 17);
        assert!(
            record.get("priority").is_none(),
            "a finding no longer carries a priority"
        );
        // The origin ties the finding back to the round and the accepted attempt.
        assert_eq!(record["attempt"], 1);
        assert_eq!(record["attempt_purpose"], "review");
        assert!(record["message_sha256"].as_str().unwrap().len() == 64);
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
            phase: crate::scope::PromptPhase::Review,
            extend_prompt: None,
            output_dir: output.path().to_path_buf(),
            artefacts: ArtefactMode::default(),
            rules: None,
            baseline_path: None,
            include: vec!["**".into()],
            exclude: default_excludes(),
            max_file_bytes: 200_000,
            context_lines: 30,
            strict: false,
            baseline_aware: false,
            sampling: SamplingOptions::default(),
            max_steps: DEFAULT_MAX_STEPS,
            refute: RefuteOptions::default(),
            verify: VerifyOptions::default(),
            damage: DamageOptions::default(),
            units: UnitPlan::off(),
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
            system.contains("a swallowed error"),
            "built-in prompt missing"
        );
        assert!(system.contains(rule), "extension not sent");
        assert!(
            system.find("a swallowed error").unwrap() < system.find(rule).unwrap(),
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
            raw_response: json!({"choices": [{"message": {"tool_calls": [{"id": "call_test", "type": "function", "function": {"name": name, "arguments": arguments.to_string()}
            }]}}]}),
        }
    }

    /// One round that reads a range of a reviewed file.
    fn read_round(path: &str, start: usize, end: usize) -> crate::providers::Completion {
        // Thegan's `read`, not errwise's old `read_file`: a scripted call to a
        // tool the loop does not offer is answered "unknown tool" and the round
        // is wasted.
        tool_round("read", json!({"path": path, "offset": start, "limit": end}))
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
                metadata: None,
                rejected: rejected.then(|| "no".to_string()),
                context: false,
            }
        };
        // The usage lives on the attempt: Thegan reports one figure per turn,
        // the sum over every call it made, so the summary reads it there.
        let attempts = vec![ModelAttempt {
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
                step("read", false),
                step("grep", false),
                step("read", true),
                step("submit_findings", false),
            ],
        }];
        let summary = round_summary(&attempts);
        assert_eq!(summary["rounds"], 4);
        assert_eq!(summary["reads"], 2);
        assert_eq!(summary["searches"], 1);
        assert_eq!(summary["submissions"], 1);
        assert_eq!(summary["rejected_rounds"], 1);
        assert_eq!(summary["tokens"], 100);
        assert_eq!(summary["cost"], 0.5);
        assert_eq!(summary["models"], json!(["m"]));
    }

    #[test]
    fn round_summary_of_a_review_with_no_rounds_is_all_zeroes() {
        let summary = round_summary(&[]);
        assert_eq!(summary["rounds"], 0);
        assert_eq!(summary["tokens"], 0);
        // No cost key when the provider reported none, rather than a fake 0.0.
        assert!(summary.get("cost").is_none());
        assert!(summary.get("reasoning_tokens").is_none());
    }

    #[test]
    fn reasoning_tokens_are_summed_and_shown_only_when_reported() {
        let attempt = |usage: Value| ModelAttempt {
            attempt: 1,
            purpose: "agentic".into(),
            outcome: "valid".into(),
            model: Some("m".into()),
            usage: Some(usage),
            metadata: None,
            response_file: None,
            payload_file: None,
            provider_error: None,
            validation_errors: Vec::new(),
            raw_response: None,
            payload: None,
            agentic_steps: Vec::new(),
        };
        let summary = round_summary(&[
            attempt(json!({"total_tokens": 100, "reasoning_tokens": 40})),
            attempt(json!({"total_tokens": 50, "reasoning_tokens": 2})),
        ]);
        assert_eq!(summary["reasoning_tokens"], 42);
        assert_eq!(summary_line(&summary), ", 150 tokens (42 reasoning)");

        // A provider that does not report reasoning gets no figure, not a zero.
        let summary = round_summary(&[attempt(json!({"total_tokens": 100}))]);
        assert!(summary.get("reasoning_tokens").is_none());
        assert_eq!(summary_line(&summary), ", 100 tokens");
    }

    #[tokio::test]
    async fn a_review_reads_then_submits_and_records_every_round() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(
                "read",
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

        // Both rounds are on the record, with their tool and arguments.
        let status: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("run/status.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(status["status"], "ok");
        // The computed summary separates the round kinds without post-processing.
        assert_eq!(status["summary"]["rounds"], 2);
        assert_eq!(status["summary"]["reads"], 1);
        assert_eq!(status["summary"]["searches"], 0);
        assert_eq!(status["summary"]["submissions"], 1);
        let steps = status["attempts"][0]["agentic_steps"].as_array().unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0]["tool"], "read");
        assert!(
            steps[0]["arguments"]["label"]
                .as_str()
                .is_some_and(|label| label.contains("payment.py")),
            "the read's arguments are on the record: {}",
            steps[0]["arguments"]
        );
        assert_eq!(steps[1]["tool"], "submit_findings");
        assert!(steps[1]["result"]
            .as_str()
            .is_some_and(|result| result.starts_with("accepted")));
        // The submission attempt keeps its own usage and transport facts.
        assert_eq!(status["attempts"][0]["outcome"], "ok");
        assert_eq!(status["attempts"][0]["purpose"], "review");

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
    async fn an_invalid_submission_uses_the_repair_path_in_a_conversation() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let mut bad = valid_payload();
        bad["findings"][0]["evidence"][0]["quote"] = json!("not the source");
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(
                "read",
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
    async fn the_first_message_is_an_inventory_without_source() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round(
                "read",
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
    fn a_file_larger_than_the_cap_is_reviewed_instead_of_refused() {
        // The regression that a single-shot prompt could not survive: a section
        // bigger than `--max-unit-chars` used to abort the whole run, because
        // that text went into the request. Nothing is sent now, so the cap only
        // decides where one review ends.
        let text = (1..=400)
            .map(|line| format!("line {line} of a long file"))
            .collect::<Vec<_>>()
            .join("\n");
        let selected = vec![SelectedFile {
            path: "huge.py".into(),
            bytes: text.as_bytes().to_vec(),
        }];
        let inventory = build_inventory(&selected, None, 0).unwrap();
        assert!(inventory
            .inventory
            .contains("huge.py — whole file, 400 line(s)"));
        // The inventory stays small even though the file does not.
        assert!(inventory.inventory.len() < 200);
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
        let inventory = build_inventory(&selected, Some(&scope), 0).unwrap();
        let inventory_text = &inventory.inventory;
        assert!(inventory_text.contains("payment.py — 28 line(s); lines under review: 19-19"));
        assert!(inventory_text.contains("No source is included in this message"));
        assert!(!inventory_text.contains("pass"));
        // The inventory carries the file, but not one line of its text.
        assert_eq!(inventory.paths, vec!["payment.py".to_string()]);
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
                "read",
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
            &std::fs::read_to_string(output.path().join("run/status.json")).unwrap(),
        )
        .unwrap();
        let steps = status["attempts"][0]["agentic_steps"].as_array().unwrap();
        assert_eq!(steps[0]["tool"], "submit_findings");
        assert!(
            steps[0]["result"]
                .as_str()
                .is_some_and(|result| result.contains("nothing has been read yet")),
            "the refusal must say what is missing: {}",
            steps[0]["result"]
        );
        // The refusal is the tool's own result now, so the trace carries it on
        // the step that was refused rather than in a field of its own.
        assert_eq!(steps[1]["tool"], "read");
        assert!(steps[2]["result"]
            .as_str()
            .is_some_and(|result| result.starts_with("accepted")));
    }

    #[tokio::test]
    async fn an_unknown_tool_is_reported_and_the_model_can_still_submit() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![
            Ok(tool_round("run_shell", json!({"cmd": "ls"}))),
            Ok(tool_round(
                "read",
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
        // The loop's own refusal, and the model recovers from it: a tool outside
        // the filter is answered, not fatal.
        // The registry refuses it — it is outside the filter — and the model
        // recovers from that.
        assert!(
            results[0].contains("run_shell")
                && (results[0].contains("unknown tool") || results[0].contains("switched off")),
            "{results:?}"
        );
    }
}
