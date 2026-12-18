use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use errwise::baseline::{Baseline, BaselineChangeKind};
use errwise::model::{ProviderKind, ReviewInput};
use errwise::review::multi::{AgreementRule, DedupMode};
use errwise::review::{
    default_excludes, DedupOptions, MultiReviewOptions, MultiReviewer, ReviewMode, ReviewOptions,
    Reviewer,
};
use errwise::scope::ReviewScope;
use errwise::usage::UsageTotals;
use errwise::validate::semantic_errors;
use errwise::{EXIT_ERROR, EXIT_OK};

#[derive(Debug, Parser)]
#[command(
    name = "errwise",
    version,
    about = "Error-handling and reliability review: an LLM observes, your rule file decides what blocks",
    long_about = "Errwise finds error-handling and reliability defects with an LLM, tries to refute every finding, and gates on a rule file a human accepted.\nThe model names the rule a finding belongs to; the rule's disposition decides whether it blocks, and --default-disposition (blocking unless set) decides for findings no rule decides. There is no severity and no confidence gate.\nExit codes: 0 no blocking finding, 1 at least one, 2 a technical failure. Invalid submissions never pass silently."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Review a pull-request diff or an entire repository.
    Review {
        #[command(subcommand)]
        mode: Box<ReviewCommand>,
    },
    /// Deprecated: use `review repo|diff` without `--rules`, whose
    /// `findings.json` is curation material. Removed in 0.11.
    #[command(hide = true)]
    Exploration {
        #[command(subcommand)]
        mode: Box<ExplorationCommand>,
    },
    /// Turn the findings of review runs into a rule file. Writes a candidate;
    /// a human accepts it.
    Curate(CurateArgs),
    /// Validate a findings JSON file against the schema and source evidence.
    Validate(ValidateArgs),
    /// Create a baseline from findings JSON.
    Baseline {
        #[command(subcommand)]
        command: BaselineCommand,
    },
    /// Measure review quality against the synthetic known-answer corpus.
    Gym {
        #[command(subcommand)]
        command: GymCommand,
    },
    /// Make one probe call to the configured model and report what happened.
    ///
    /// Answers the question a failing review answers badly: is the API key
    /// usable, is the endpoint reachable, does the model accept a forced tool
    /// call? Prints a detailed report and exits 2 on any failure.
    Health(HealthArgs),
    /// Classify the damage of the findings in an existing findings.json, without
    /// reviewing again: one model call per finding the counter-check did not
    /// refute. Writes findings.json with the categories and damage.json with the
    /// summary to --output. For measuring the classification, or for a
    /// report written before every review classified; `review` does the same
    /// inside every run.
    Damage(DamageCommandArgs),
}

#[derive(Debug, Args)]
struct DamageCommandArgs {
    /// The findings to classify: a findings.json a review wrote.
    #[arg(long, value_name = "FILE")]
    findings: PathBuf,
    /// The repository the findings point into.
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    /// The rule files of the review, when they add damage categories or
    /// damage notes: the pass uses them as in the review. Repeatable;
    /// `builtin:c` names a standard rule file.
    #[arg(long, value_name = "FILE")]
    rules: Vec<PathBuf>,
    /// Output directory for findings.json, damage.json and the call log.
    #[arg(long, default_value = ".errwise-damage")]
    output: PathBuf,
    /// Provider.
    #[arg(long, value_enum, default_value_t = ProviderKind::Openai)]
    provider: ProviderKind,
    /// Provider model ID; may also be set with ERRWISE_MODEL. `--damage-model`
    /// takes precedence.
    #[arg(long, env = "ERRWISE_MODEL")]
    model: String,
    /// Sampling temperature. Omitted means the provider default.
    #[arg(long)]
    temperature: Option<f64>,
    /// OpenRouter provider slug to pin the calls to.
    #[arg(long, env = "ERRWISE_PROVIDER")]
    provider_slug: Option<String>,
    /// Disable reasoning tokens for models that emit them.
    #[arg(long = "no-reasoning", default_value_t = false)]
    no_reasoning: bool,
    #[command(flatten)]
    damage: DamageArgs,
}

#[derive(Debug, Args)]
struct HealthArgs {
    /// Provider.
    #[arg(long, value_enum, default_value_t = ProviderKind::Openai)]
    provider: ProviderKind,
    /// Provider model ID; may also be set with ERRWISE_MODEL.
    #[arg(long, env = "ERRWISE_MODEL")]
    model: String,
    /// Sampling temperature. Omitted means the provider default.
    #[arg(long)]
    temperature: Option<f64>,
    /// OpenRouter provider slug to pin the probe to (for example `cohere`).
    #[arg(long, env = "ERRWISE_PROVIDER")]
    provider_slug: Option<String>,
    /// Disable reasoning tokens for models that emit them.
    #[arg(long = "no-reasoning", default_value_t = false)]
    no_reasoning: bool,
    /// Deadline for the probe request, in seconds.
    #[arg(long, env = "ERRWISE_HEALTH_TIMEOUT", default_value_t = errwise::health::DEFAULT_TIMEOUT_SECS)]
    timeout: u64,
    /// Print the report as JSON instead of text.
    #[arg(long, default_value_t = false)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum GymCommand {
    /// Write the embedded fixture repository and answer key to a directory.
    Prepare {
        /// Directory of the git repository to create.
        #[arg(long, default_value = ".errwise-gym/repo")]
        repo_dir: PathBuf,
        /// Review profile; writes the matching policy into the gym.
        #[arg(long, value_enum, default_value_t = ReviewScope::ErrorHandling)]
        scope: ReviewScope,
        /// Known-answer cases; defaults to the bundled corpus.
        #[arg(long)]
        cases: Option<PathBuf>,
    },
    /// Review the gym and score it against the known answers.
    Run(GymRunArgs),
    /// Score an existing findings JSON without calling a model.
    Score(GymScoreArgs),
}

#[derive(Debug, Args)]
struct GymRunArgs {
    /// Directory of the prepared gym repository.
    #[arg(long, default_value = ".errwise-gym/repo")]
    repo_dir: PathBuf,
    /// Output directory for review and benchmark artifacts.
    #[arg(long, default_value = ".errwise-gym/review")]
    output: PathBuf,
    /// Known-answer cases; defaults to the bundled corpus.
    #[arg(long)]
    cases: Option<PathBuf>,
    /// Review profile to run and score.
    #[arg(long, value_enum, default_value_t = ReviewScope::ErrorHandling)]
    scope: ReviewScope,
    /// Extra review rules appended after the built-in prompt of the scope.
    /// Use it to measure a language-specific rule against the corpus.
    #[arg(long, value_name = "FILE")]
    extend_prompt: Option<PathBuf>,
    /// Provider.
    #[arg(long, value_enum, default_value_t = ProviderKind::Openai)]
    provider: ProviderKind,
    /// Provider model ID; may also be set with ERRWISE_MODEL.
    #[arg(long, env = "ERRWISE_MODEL")]
    model: String,
    /// Sampling temperature. Omitted means the provider default.
    #[arg(long)]
    temperature: Option<f64>,
    /// OpenRouter provider slug to pin the request to.
    #[arg(long, env = "ERRWISE_PROVIDER")]
    provider_slug: Option<String>,
    /// Disable reasoning tokens (`--no-reasoning`).
    #[arg(long = "no-reasoning", default_value_t = false)]
    no_reasoning: bool,
    /// Model rounds per review.
    #[arg(long, env = "ERRWISE_MAX_STEPS", default_value_t = errwise::review::DEFAULT_MAX_STEPS)]
    max_steps: usize,
    /// Independent reviews to union. Default 1; more cost more money.
    #[arg(long, default_value_t = 1)]
    runs: usize,
    /// Largest source file to review.
    #[arg(long, default_value_t = 200_000)]
    max_file_bytes: usize,
}

#[derive(Debug, Args)]
struct GymScoreArgs {
    /// findings.raw.json or findings.scored.json.
    #[arg(long)]
    input: PathBuf,
    /// Known-answer cases; defaults to the bundled corpus.
    #[arg(long)]
    cases: Option<PathBuf>,
    /// Review profile used to score cases and validate raw findings.
    /// Defaults to `all` because an existing report may contain both
    /// vocabularies; choose a narrower scope to grade only its cases.
    #[arg(long, value_enum, default_value_t = ReviewScope::All)]
    scope: ReviewScope,
    /// Where gym.json and gym.md are written.
    #[arg(long, default_value = ".errwise-gym")]
    output: PathBuf,
}

#[derive(Debug, Subcommand)]
enum ReviewCommand {
    /// Review changed lines between the merge base and head.
    Diff(ReviewArgs),
    /// Review all tracked files.
    Repo(ReviewArgs),
}

#[derive(Debug, Subcommand)]
enum ExplorationCommand {
    /// Explore changed lines between the merge base and head.
    Diff(ExplorationArgs),
    /// Explore all tracked files.
    Repo(ExplorationArgs),
}

/// Flags shared by `review` and `exploration`.
///
/// Both commands run the same pipeline and differ only in what they do with the
/// result. Keeping the shared flags here is what stops the two command lines
/// from drifting apart.
#[derive(Debug, Args, Clone)]
struct ReviewCommon {
    /// Git base ref. The diff starts at merge-base(base, head).
    #[arg(long, default_value = "origin/main", env = "ERRWISE_BASE")]
    base: String,
    /// Git head ref.
    #[arg(long, default_value = "HEAD", env = "ERRWISE_HEAD")]
    head: String,
    /// Repository path.
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    /// Review profile: error-handling (default), reliability, or all.
    /// Selects prompt, submission schema and pattern vocabulary together.
    #[arg(long, value_enum, default_value_t = ReviewScope::ErrorHandling)]
    scope: ReviewScope,
    /// Extra review rules appended after the built-in prompt of the scope.
    ///
    /// The file's text is appended verbatim after the built-in prompt, which
    /// stays in force: the pattern vocabulary, the evidence rules and the tool
    /// contract cannot be replaced, only added to. Intended for
    /// language-specific or project-specific review rules, for example naming
    /// the idioms of a language the model keeps missing.
    #[arg(long, value_name = "FILE")]
    extend_prompt: Option<PathBuf>,
    /// Provider.
    #[arg(long, value_enum, default_value_t = ProviderKind::Openai)]
    provider: ProviderKind,
    /// Provider model ID; may also be set with ERRWISE_MODEL.
    #[arg(long, env = "ERRWISE_MODEL")]
    model: String,
    /// Sampling temperature. Omitted means the provider default.
    #[arg(long)]
    temperature: Option<f64>,
    /// OpenRouter provider slug to pin the request to (for example `cohere`).
    /// Requests are not allowed to fall back to another upstream.
    #[arg(long, env = "ERRWISE_PROVIDER")]
    provider_slug: Option<String>,
    /// Disable reasoning tokens (`--no-reasoning`) for models that emit them.
    #[arg(long = "no-reasoning", default_value_t = false)]
    no_reasoning: bool,
    /// Include glob, repeatable.
    #[arg(long = "include", default_values_t = default_include())]
    include: Vec<String>,
    /// Exclude glob, repeatable. Replaces the default exclude list when set.
    #[arg(long = "exclude")]
    exclude: Vec<String>,
    /// Largest source file to review.
    #[arg(long, default_value_t = 200_000)]
    max_file_bytes: usize,
    /// Context lines around changed lines in diff mode.
    #[arg(long, default_value_t = 30)]
    context_lines: usize,
    /// How a repo-wide run forms its units: `plan` (the default: a model groups
    /// the files, the packer packs the groups), `pack` (split by budget, no model
    /// call) or `off` (one turn over every file). Only repo mode has more than
    /// one unit; a diff run is small by nature, and a selection that fits one
    /// unit skips the planning call.
    #[arg(long, value_enum, default_value_t = errwise::units::UnitMode::Plan)]
    units: errwise::units::UnitMode,
    /// Largest unit, in bytes, when units are on. Roughly four bytes a token.
    #[arg(long, default_value_t = 65536)]
    unit_bytes: usize,
    /// Most files in one unit when units are on; 0 (the default) means no cap.
    #[arg(long, default_value_t = 0)]
    unit_files: usize,
    /// How far a unit's read-only tools reach: `unit` (the unit's files only,
    /// the default) or `repo` (the whole repository, so a unit can cite its
    /// callers — at the cost of the width the units exist to remove).
    #[arg(long, value_enum, default_value_t = errwise::units::UnitReach::Unit)]
    unit_reach: errwise::units::UnitReach,
    /// How many units may be in flight at once. `1` runs them one after the
    /// other, which keeps the log and any scripted provider in step.
    #[arg(long, default_value_t = errwise::units::DEFAULT_PARALLEL)]
    unit_parallel: usize,
    /// Number of independent reviews to run and merge. 1 disables the union.
    #[arg(long, env = "ERRWISE_RUNS", default_value_t = errwise::review::multi::DEFAULT_RUNS)]
    runs: usize,
    /// How the union of the runs is deduplicated.
    #[arg(long, value_enum, default_value_t = DedupMode::Llm)]
    dedup: DedupMode,
    /// Model for the dedup adjudication; defaults to the review model.
    #[arg(long, env = "ERRWISE_DEDUP_MODEL")]
    dedup_model: Option<String>,
    /// Line window within which two findings are proposed as one defect.
    #[arg(long, default_value_t = errwise::review::multi::DEFAULT_DEDUP_WINDOW)]
    dedup_window: usize,
    /// Candidate pairs per adjudication call.
    #[arg(long, default_value_t = errwise::review::multi::DEFAULT_DEDUP_BATCH)]
    dedup_batch: usize,
    /// Verdict cache reused across invocations. Defaults to <output>/dedup-cache.jsonl.
    #[arg(long)]
    dedup_cache: Option<PathBuf>,
    /// Adversarial counter-check: a second pass tries to refute each finding
    /// from the code and removes the block if it succeeds. Defaults to `all`
    /// findings; `blocking` checks only the ones that would gate; `off` skips
    /// the pass.
    #[arg(long, value_enum, default_value_t = errwise::review::RefuteMode::All)]
    refute: errwise::review::RefuteMode,
    /// Model for the counter-check; defaults to the review model.
    #[arg(long, env = "ERRWISE_REFUTE_MODEL")]
    refute_model: Option<String>,
    /// Largest number of findings checked per run.
    #[arg(long, default_value_t = errwise::review::refute::DEFAULT_REFUTE_MAX)]
    refute_max: usize,
    /// Model rounds one counter-check may use.
    #[arg(long, default_value_t = errwise::review::refute::DEFAULT_REFUTE_STEPS)]
    refute_steps: usize,
    /// Counter-checks in flight at once. `1` runs them one after the other,
    /// which keeps the log and any scripted provider in step.
    #[arg(long, default_value_t = errwise::review::refute::DEFAULT_REFUTE_PARALLEL)]
    refute_parallel: usize,
    /// Verdict cache reused across invocations. Defaults to <output>/refute-cache.jsonl.
    #[arg(long)]
    refute_cache: Option<PathBuf>,
    /// Model rounds per review. One round is one request, whether it reads or
    /// submits; this is the primary cost control.
    #[arg(long, env = "ERRWISE_MAX_STEPS", default_value_t = errwise::review::DEFAULT_MAX_STEPS)]
    max_steps: usize,
    /// Confine the review's read-only tools to the files under review. Without
    /// it the model may `read`, `grep` and `list` anything under the repo root —
    /// which is how it finds the callers of a function. With it the file list is
    /// the whole scope: a `read` of anything else is refused, `grep` searches
    /// only the listed files, and `list` shows only them.
    #[arg(long, default_value_t = false)]
    strict: bool,
}

#[derive(Debug, Args, Clone)]
struct ReviewArgs {
    #[command(flatten)]
    common: ReviewCommon,
    /// Output directory for JSON, Markdown and SARIF artifacts.
    #[arg(long, default_value = ".errwise")]
    output: PathBuf,
    /// Review rules this run applies: a rule file, or a standard one such as
    /// `builtin:c`. Repeatable; the files apply together. Their rules are
    /// appended to the prompt, a rule's damage category makes its findings
    /// block, and their damage notes go to the damage pass.
    #[arg(long, value_name = "FILE")]
    rules: Vec<PathBuf>,
    /// Removed in errwise 0.9: a finding blocks when its damage is real.
    /// Accepted only to fail with a message that says so.
    #[arg(long, hide = true, env = "ERRWISE_DEFAULT_DISPOSITION")]
    default_disposition: Option<String>,
    /// How many runs have to report a finding before it may block: `any`
    /// (the union: one run is enough, the default) or `majority` (a strict
    /// majority of the completed runs; a finding fewer runs saw is a hint).
    #[arg(long, value_enum, default_value_t = AgreementRule::Any)]
    agreement: AgreementRule,
    /// Existing baseline JSON.
    #[arg(long)]
    baseline: Option<PathBuf>,
    /// Only block on new/changed findings when a baseline is active.
    #[arg(long)]
    baseline_aware: bool,
    /// Let a model write and run a test for every finding the counter-check
    /// did not refute, and record whether it reproduced the defect. The model
    /// gets a shell: it runs commands as your user, with your files and your
    /// network. Requires `--unsafe`; run it inside a container.
    #[arg(long)]
    verify_with_tests: bool,
    /// Like `--verify-with-tests`, but the model adds each test to the
    /// project's own test suite, in a copy of the project, and errwise writes
    /// the result as a patch (`verify/NN/test.patch`, and the reproducing ones
    /// together in `verify/tests.patch`). The tests fail while the defect is
    /// present. Implies `--verify-with-tests`; requires `--unsafe`.
    #[arg(long)]
    integrate_tests: bool,
    /// Allow what `--verify-with-tests` does: shell commands chosen by the
    /// model, without isolation.
    #[arg(long = "unsafe")]
    allow_unsafe: bool,
    /// Model for `--verify-with-tests`; defaults to the review model.
    #[arg(long, env = "ERRWISE_VERIFY_MODEL")]
    verify_model: Option<String>,
    /// Largest number of findings tested per run.
    #[arg(long, default_value_t = errwise::review::verify::DEFAULT_VERIFY_MAX)]
    verify_max: usize,
    /// Model rounds one verification may use.
    #[arg(long, default_value_t = errwise::review::verify::DEFAULT_VERIFY_STEPS)]
    verify_steps: usize,
    /// Verifications in flight at once.
    #[arg(long, default_value_t = errwise::review::verify::DEFAULT_VERIFY_PARALLEL)]
    verify_parallel: usize,
    #[command(flatten)]
    damage: DamageArgs,
}

/// Flags of the damage pass, shared by `review` and the `damage` command.
///
/// Every review classifies the damage each finding the counter-check did not
/// refute does in normal use: data_loss, data_corruption, hang, crash,
/// silent_failure, none or unsure. One model call per finding; a finding blocks
/// when its category names real damage.
#[derive(Debug, Args, Clone)]
struct DamageArgs {
    /// Before errwise 0.9 the damage pass was opt-in. It always runs now; the
    /// flag is accepted and does nothing.
    #[arg(long, hide = true)]
    damage_category: bool,
    /// Model for the damage classification; defaults to the review model.
    #[arg(long, env = "ERRWISE_DAMAGE_MODEL")]
    damage_model: Option<String>,
    /// Removed in errwise 0.9: every finding is classified. Accepted only to
    /// fail with a message that says so.
    #[arg(long, hide = true)]
    damage_max: Option<String>,
    /// Model rounds one classification may use.
    #[arg(long, default_value_t = errwise::review::damage::DEFAULT_DAMAGE_STEPS)]
    damage_steps: usize,
    /// Classifications in flight at once.
    #[arg(long, default_value_t = errwise::review::damage::DEFAULT_DAMAGE_PARALLEL)]
    damage_parallel: usize,
    /// Category cache reused across invocations. Defaults to <output>/damage-cache.jsonl.
    #[arg(long)]
    damage_cache: Option<PathBuf>,
}

impl DamageArgs {
    fn options(&self, enabled: bool) -> errwise::review::DamageOptions {
        errwise::review::DamageOptions {
            enabled,
            steps: self.damage_steps,
            parallel: self.damage_parallel,
            cache_path: self.damage_cache.clone(),
            categories: Vec::new(),
            notes: Vec::new(),
            blocking_triggers: Vec::new(),
        }
    }

    /// Fail on a removed flag, and say once that an obsolete one does nothing.
    fn check_removed(&self) -> Result<()> {
        if self.damage_max.is_some() {
            anyhow::bail!(
                "--damage-max was removed in errwise 0.9: every finding the counter-check did \
                 not refute is classified, because the damage category decides whether it \
                 blocks. Remove the flag"
            );
        }
        if self.damage_category {
            eprintln!(
                "errwise: note: --damage-category is no longer needed; every review classifies damage"
            );
        }
        Ok(())
    }
}

/// Flags of `exploration`.
///
/// The gate flags are absent on purpose: exploration never gates, so there is no
/// `--fail-on` and no baseline. Everything else is shared with `review` through
/// `ReviewCommon`, so the two command lines cannot drift apart.
#[derive(Debug, Args, Clone)]
struct ExplorationArgs {
    #[command(flatten)]
    common: ReviewCommon,
    /// Output directory for `exploration.json` and the pipeline's own artefacts.
    #[arg(long, default_value = ".errwise-exploration")]
    output: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum DialogMode {
    Auto,
    Always,
    Never,
}

#[derive(Debug, Args)]
struct CurateArgs {
    /// The rule file to revise. Omitted starts an empty one.
    #[arg(long, value_name = "FILE", conflicts_with = "resume")]
    rules: Option<PathBuf>,
    /// Findings files (or older exploration files) to learn from: one or more after each
    /// `--from`, repeatable. A quoted pattern is expanded by errwise:
    /// `--from '~/runs/*/findings.json'` (`*` within a directory, `**` across
    /// directories, `{a,b}` alternatives).
    #[arg(
        long = "from",
        value_name = "FILE",
        num_args = 1..,
        required_unless_present = "resume",
        conflicts_with = "resume"
    )]
    sources: Vec<PathBuf>,
    /// Scope the curated rule file is written for.
    #[arg(long, value_enum, default_value_t = ReviewScope::ErrorHandling)]
    scope: ReviewScope,
    /// Where the candidate rule file is written. Defaults to `<rules>.next.yaml`,
    /// or `<scope>.rules.next.yaml` when there is no rule file yet.
    #[arg(long, value_name = "FILE", conflicts_with = "resume")]
    out: Option<PathBuf>,
    /// Continue a curation session: apply the answers given in it, and write
    /// the candidate once no question is left open. The material, rule file,
    /// scope and candidate path are the session's.
    #[arg(long, value_name = "SESSION")]
    resume: Option<PathBuf>,
    /// Where a curation with open questions writes its session. Defaults to
    /// the candidate path with `.session.yaml`; on `--resume`, the session
    /// resumed.
    #[arg(long, value_name = "FILE")]
    session: Option<PathBuf>,
    /// Ask nothing: write the candidate in one go, as a run without a person
    /// to answer (CI) needs.
    #[arg(long)]
    no_questions: bool,
    /// The project's guidance: what was decided in earlier curations. Read
    /// by every curation, and a finished session's decisions are added to it.
    #[arg(long, value_name = "FILE", default_value = "errwise-guidance.yaml")]
    guidance: PathBuf,
    /// Neither read nor add to the guidance file.
    #[arg(long)]
    no_guidance: bool,
    /// Whether open questions are asked in the terminal, one at a time.
    /// `auto` asks when both stdin and stdout are a terminal; otherwise the
    /// questions go to the session file only.
    #[arg(long, value_enum, default_value_t = DialogMode::Auto)]
    dialog: DialogMode,
    /// Accept the candidate in place: replace the rule file with it. Without
    /// this the candidate is written but the rule file is left alone.
    #[arg(long)]
    write: bool,
    /// Provider for the curation call. Curation is the one step that wants a
    /// frontier model: it authors, rather than samples or applies.
    #[arg(long, value_enum, default_value_t = ProviderKind::Openai)]
    provider: ProviderKind,
    /// Provider model ID; may also be set with ERRWISE_MODEL.
    #[arg(long, env = "ERRWISE_MODEL")]
    model: String,
    #[arg(long)]
    temperature: Option<f64>,
    #[arg(long, env = "ERRWISE_PROVIDER")]
    provider_slug: Option<String>,
    #[arg(long = "no-reasoning", default_value_t = false)]
    no_reasoning: bool,
    /// Largest material one curation call may send, in bytes. Material over
    /// it is split into batches, curated in parallel and merged.
    #[arg(long, default_value_t = errwise::curate::MAX_MATERIAL_BYTES)]
    max_material_bytes: usize,
    /// How many batches are curated at once.
    #[arg(long, default_value_t = 4)]
    jobs: usize,
    /// Model for the per-batch calls; defaults to `--model`. The merge always
    /// uses `--model`.
    #[arg(long, value_name = "MODEL")]
    map_model: Option<String>,
    /// Where batch results are cached, so a rerun pays only for what changed.
    #[arg(long, value_name = "DIR", default_value = ".errwise/curate-cache")]
    cache_dir: PathBuf,
}

#[derive(Debug, Args)]
struct ValidateArgs {
    #[arg(long)]
    input: PathBuf,
    /// Review profile whose schema the submission must satisfy.
    #[arg(long, value_enum, default_value_t = ReviewScope::ErrorHandling)]
    scope: ReviewScope,
    /// Git repository used to verify paths, lines and quotes.
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    /// Unified diff; findings outside new-file hunk ranges are rejected.
    #[arg(long)]
    diff: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum BaselineCommand {
    /// Create a baseline from schema-valid findings JSON.
    Create {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        output: PathBuf,
        /// Review profile whose schema the input must satisfy.
        #[arg(long, value_enum, default_value_t = ReviewScope::ErrorHandling)]
        scope: ReviewScope,
    },
}

fn default_include() -> Vec<String> {
    vec!["**".into()]
}

fn print_findings(report: &errwise::model::ScoredReport) {
    for finding in &report.findings {
        let advisory = finding
            .agreement
            .is_some_and(|agreement| agreement.advisory);
        let refuted = finding
            .refutation
            .as_ref()
            .is_some_and(|refutation| refutation.refuted());
        let mut marker = String::new();
        if advisory {
            marker.push_str(" ADVISORY");
        }
        if refuted {
            marker.push_str(" REFUTED");
        }
        if finding
            .verification
            .as_ref()
            .is_some_and(|verification| verification.reproduced())
        {
            marker.push_str(" REPRODUCED");
        }
        if finding
            .verification
            .as_ref()
            .is_some_and(|verification| verification.not_reproduced())
        {
            marker.push_str(" NOT-REPRODUCED");
        }
        if let Some(damage) = &finding.damage {
            marker.push_str(&format!(" DAMAGE={}", damage.category));
            if let Some(class) = &damage.trigger_class {
                marker.push_str(&format!(" TRIGGER={class}"));
            }
        }
        println!(
            "{}:{}-{} {}{} {}",
            finding.path,
            finding.line_start,
            finding.line_end,
            finding.baseline_status.as_str(),
            marker,
            finding.message
        );
    }
}

/// One line about the counter-check, when it ran and had anything to do.
fn print_refutation(summary: &errwise::review::RefutationSummary) {
    if !summary.is_off() && summary.candidates > 0 {
        println!(
            "errwise: refute {} candidate(s), {} refuted, {} stands, {} unsure, {} call(s)",
            summary.candidates, summary.refuted, summary.stands, summary.unsure, summary.calls
        );
    }
    if summary.skipped > 0 {
        println!(
            "errwise: refute skipped {} finding(s) past --refute-max",
            summary.skipped
        );
    }
}

/// One line about `--verify-with-tests`, when it ran.
fn print_damage(summary: &errwise::review::DamageSummary) {
    if summary.is_off() {
        return;
    }
    let counts: Vec<String> = summary
        .categories
        .iter()
        .map(|(category, count)| format!("{count} {category}"))
        .collect();
    println!(
        "errwise: damage {} candidate(s), {}, {} call(s)",
        summary.candidates,
        if counts.is_empty() {
            "none classified".to_string()
        } else {
            counts.join(", ")
        },
        summary.calls
    );
    if !summary.trigger_classes.is_empty() {
        let classes: Vec<String> = summary
            .trigger_classes
            .iter()
            .map(|(class, count)| format!("{count} {class}"))
            .collect();
        println!(
            "errwise: damage triggers {}; {} damaging finding(s) not blocking for their trigger",
            classes.join(", "),
            summary.held_by_trigger
        );
    }
    if summary.skipped > 0 {
        println!(
            "errwise: damage skipped {} finding(s) past --damage-max",
            summary.skipped
        );
    }
}

fn print_verification(summary: &errwise::review::VerificationSummary) {
    if summary.is_off() {
        return;
    }
    println!(
        "errwise: verify {} candidate(s), {} reproduced, {} not reproduced, {} inconclusive, \
         {} error(s), {} call(s) — tests in verify/",
        summary.candidates,
        summary.reproduced,
        summary.not_reproduced,
        summary.inconclusive,
        summary.errors,
        summary.calls
    );
    if summary.skipped > 0 {
        println!(
            "errwise: verify skipped {} finding(s) past --verify-max",
            summary.skipped
        );
    }
}

/// The last line of a command that called a model: everything it consumed.
fn print_usage(totals: &UsageTotals) {
    println!("errwise: usage {}", totals.line());
    if totals.cost_usd.is_none() && totals.calls > 0 {
        println!(
            "errwise: set THEGAN_PRICE_IN and THEGAN_PRICE_OUT (USD per million tokens) to see the cost"
        );
    }
}

/// One line about what a single step cost.
fn usage_summary(usage: &[serde_json::Value]) -> String {
    UsageTotals::of(usage).line()
}

/// The pipeline options both commands build.
///
/// `exploration` and `review` run the same pipeline and differ in what they do
/// with the result, so the gate settings are parameters: exploration passes its
/// own (it never gates), review takes them from the command line.
fn pipeline_options(
    common: &ReviewCommon,
    output: PathBuf,
    mode: ReviewMode,
    baseline_path: Option<PathBuf>,
    baseline_aware: bool,
    sampling: errwise::providers::SamplingOptions,
) -> ReviewOptions {
    let exclude = if common.exclude.is_empty() {
        default_excludes()
    } else {
        common.exclude.clone()
    };
    ReviewOptions {
        repo: common.repo.clone(),
        mode,
        scope: Some(common.scope),
        phase: errwise::scope::PromptPhase::Review,
        extend_prompt: common.extend_prompt.clone(),
        output_dir: output,
        artefacts: errwise::review::ArtefactMode::Gate,
        rules: None,
        baseline_path,
        include: common.include.clone(),
        exclude,
        max_file_bytes: common.max_file_bytes,
        context_lines: common.context_lines,
        strict: common.strict,
        baseline_aware,
        sampling,
        max_steps: common.max_steps,
        refute: errwise::review::RefuteOptions {
            mode: common.refute,
            max: common.refute_max,
            steps: common.refute_steps,
            parallel: common.refute_parallel,
            cache_path: common.refute_cache.clone(),
        },
        verify: errwise::review::VerifyOptions::default(),
        damage: errwise::review::DamageOptions::default(),
        units: unit_plan(common),
    }
}

/// The unit settings a command line asked for.
fn unit_plan(common: &ReviewCommon) -> errwise::units::UnitPlan {
    errwise::units::UnitPlan {
        mode: common.units,
        reach: common.unit_reach,
        pack: errwise::units::UnitOptions {
            max_unit_bytes: common.unit_bytes,
            max_files_per_unit: common.unit_files,
        },
        parallel: common.unit_parallel,
    }
}

/// `errwise curate`: a fresh curation, or the resumption of a session.
async fn curate(args: CurateArgs) -> Result<i32> {
    use errwise::curate::session::{self, Session};

    let mut resumed = match &args.resume {
        Some(path) => Some(Session::read(path)?),
        None => None,
    };
    let (sources, rules_path, scope, candidate) = match &resumed {
        Some(session) => (
            session.inputs.sources.clone(),
            session.inputs.rules.clone(),
            <ReviewScope as clap::ValueEnum>::from_str(&session.inputs.scope, false)
                .map_err(|error| anyhow::anyhow!("session scope: {error}"))?,
            session.inputs.out.clone(),
        ),
        None => {
            let candidate = args.out.clone().unwrap_or_else(|| match &args.rules {
                Some(path) => path.with_extension("next.yaml"),
                None => PathBuf::from(format!("{}.rules.next.yaml", args.scope.as_str())),
            });
            let expanded = errwise::curate::expand_sources(&args.sources)?;
            for directory in &expanded.unreadable {
                eprintln!(
                    "errwise: --from could not look into {}; files there were not matched",
                    directory.display()
                );
            }
            let patterns = args.sources.iter().any(|value| {
                value
                    .to_str()
                    .is_some_and(|text| text.contains(['*', '?', '[', '{']))
            });
            if patterns || expanded.paths.len() != args.sources.len() {
                println!(
                    "errwise: --from names {} material file(s)",
                    expanded.paths.len()
                );
            }
            (expanded.paths, args.rules.clone(), args.scope, candidate)
        }
    };
    let session_path = args
        .session
        .clone()
        .or_else(|| args.resume.clone())
        .unwrap_or_else(|| candidate.with_extension("session.yaml"));
    // Checked before anything is paid for: `--write` replaces a rule file, and
    // without one there is none to replace.
    if args.write && rules_path.is_none() {
        anyhow::bail!("--write needs --rules: there is no rule file to replace");
    }
    if let Some(path) = &rules_path {
        if path
            .to_string_lossy()
            .starts_with(errwise::rules::BUILTIN_PREFIX)
        {
            anyhow::bail!(
                "`{}` is a standard rule file errwise carries; curate your own rule file, and \
                 apply both with `--rules {} --rules <yours>`",
                path.display(),
                path.display()
            );
        }
    }

    let existing = errwise::curate::load_or_start(rules_path.as_deref(), scope)?;
    let mut guidance = if args.no_guidance {
        errwise::curate::guidance::Guidance::default()
    } else {
        errwise::curate::guidance::Guidance::load(&args.guidance)?
    };
    let loaded = errwise::curate::load_observations(&sources)?;
    let loaded_count = loaded.len();
    let merged = errwise::curate::merge_duplicates(loaded);
    // The cheap check the curation job runs first: no material, no call.
    if merged.is_empty() {
        println!(
            "errwise: nothing to curate — the {} material file(s) carry no observation",
            sources.len()
        );
        return Ok(EXIT_OK);
    }
    let inputs = session::Inputs {
        sources: sources.clone(),
        rules: rules_path.clone(),
        scope: scope.as_str().to_string(),
        out: candidate.clone(),
        material_sha256: errwise::hash::sha256_hex(serde_json::to_string(&merged)?.as_bytes()),
        rules_sha256: errwise::hash::sha256_hex(
            serde_yaml::to_string(&existing)
                .context("render the current rule file")?
                .as_bytes(),
        ),
    };
    if let Some(session) = &resumed {
        if session.inputs.material_sha256 != inputs.material_sha256 {
            anyhow::bail!(
                "the material of {} changed since the session started; start a new curation",
                session_path.display()
            );
        }
        if session.inputs.rules_sha256 != inputs.rules_sha256 {
            anyhow::bail!(
                "the rule file of {} changed since the session started; start a new curation",
                session_path.display()
            );
        }
    }
    if resumed.is_none() && merged.len() < loaded_count {
        println!(
            "errwise: {loaded_count} observation(s), {} after merging the same report from \
             different material files",
            merged.len()
        );
    }
    let plan = errwise::curate::parallel::plan(&merged, args.max_material_bytes);
    if plan.batches.is_empty() {
        anyhow::bail!(
            "every one of the {} observation(s) alone exceeds --max-material-bytes {}",
            merged.len(),
            args.max_material_bytes
        );
    }
    if plan.omitted > 0 && resumed.is_none() {
        eprintln!(
            "errwise: {} observation(s) left out: each alone exceeds --max-material-bytes",
            plan.omitted
        );
    }
    let observations: std::collections::BTreeMap<_, _> = plan
        .observations()
        .map(|observation| (observation.key.clone(), observation.clone()))
        .collect();

    let mut usage = Vec::new();
    let dialog = match args.dialog {
        DialogMode::Always => true,
        DialogMode::Never => false,
        DialogMode::Auto => {
            use std::io::IsTerminal;
            std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
        }
    } && !args.no_questions;
    let curation = loop {
        // A resume calls the model again only when an answer asks for a rewrite.
        let new_decisions = match resumed.as_mut() {
            Some(session) => session.record_answers(),
            None => Vec::new(),
        };
        let decisions: Vec<session::Decision> = resumed
            .as_ref()
            .map(|session| session.decisions.clone())
            .unwrap_or_default();
        let revise = new_decisions
            .iter()
            .any(|decision| decision.effect == session::Effect::Revise);
        let ask = !args.no_questions;

        let (proposals, unmentioned, open_questions) = match resumed.as_ref() {
            Some(session) if !revise => {
                if !new_decisions.is_empty() {
                    println!(
                        "errwise: {} answer(s) applied, no model call needed",
                        new_decisions.len()
                    );
                }
                let open = if ask {
                    session.questions.clone()
                } else {
                    Vec::new()
                };
                (session.proposals.clone(), session.unmentioned, open)
            }
            _ => {
                let sampling = errwise::providers::sampling_from_env(
                    args.provider,
                    args.temperature,
                    args.provider_slug.clone(),
                    args.no_reasoning,
                )?;
                let provider = errwise::providers::make_provider(
                    args.provider,
                    args.model.clone(),
                    sampling.clone(),
                )?;
                let map_provider = match &args.map_model {
                    Some(model) => Some(errwise::providers::make_provider(
                        args.provider,
                        model.clone(),
                        sampling,
                    )?),
                    None => None,
                };
                if plan.batches.len() > 1 {
                    println!(
                        "errwise: {} observation(s) in {} batches, {} at a time; batches on {}, \
                         merge on {}",
                        plan.observations().count(),
                        plan.batches.len(),
                        args.jobs.max(1),
                        args.map_model.as_deref().unwrap_or(&args.model),
                        args.model
                    );
                }
                if revise {
                    println!(
                        "errwise: {} answer(s) ask for a rewrite; curating again with every decision",
                        new_decisions
                            .iter()
                            .filter(|decision| decision.effect == session::Effect::Revise)
                            .count()
                    );
                }
                let final_note = format!(
                    "{}{}{}",
                    if ask {
                        session::ASK_GUIDE
                    } else {
                        session::NO_ASK_GUIDE
                    },
                    guidance.prompt(),
                    session::decisions_prompt(&decisions)
                );
                let proposal =
                    errwise::curate::pipeline::propose(errwise::curate::pipeline::Request {
                        existing: &existing,
                        plan: &plan,
                        sources: &sources,
                        provider: &provider,
                        map_provider: map_provider.as_ref().unwrap_or(&provider),
                        options: &errwise::curate::parallel::Options {
                            jobs: args.jobs,
                            cache_dir: Some(args.cache_dir.clone()),
                        },
                        final_note: &final_note,
                    })
                    .await?;
                if let Some(batched) = &proposal.batched {
                    println!(
                        "errwise: {} candidate rule(s) from {} batches, {} call(s) from the cache",
                        batched.candidates,
                        plan.batches.len(),
                        batched.cache_hits
                    );
                }
                usage.extend(proposal.usage);
                let rules = proposal.submission.rules;
                let open = if ask {
                    // Questions left open from before a rewrite are not carried
                    // over: they were about rules that were rewritten, and the
                    // model asks again what still needs an answer.
                    let first = resumed.as_ref().map_or(1, Session::next_question_number);
                    let (mut questions, warnings) = session::questions_for(
                        proposal.submission.questions,
                        &rules,
                        &observations,
                        &[guidance.decisions(), decisions.clone()].concat(),
                        first,
                    );
                    if let Some(session) = &resumed {
                        session::carry_ids(&mut questions, &session.questions);
                    }
                    for warning in warnings {
                        eprintln!("errwise: {warning}");
                    }
                    questions
                } else {
                    Vec::new()
                };
                (rules, proposal.unmentioned, open)
            }
        };

        // Checked whatever comes next: a session should never hold proposals
        // that could not become a rule file.
        let (decided, options) =
            // The guidance first, so a decision of this session wins.
            session::apply_decisions(
                proposals.clone(),
                &[guidance.decisions(), decisions.clone()].concat(),
                unmentioned,
            );
        let curation = errwise::curate::Curation::apply_with(
            errwise::curate::Submission {
                rules: decided,
                questions: Vec::new(),
            },
            &existing,
            &observations,
            &options,
        )?;

        if open_questions.is_empty() {
            break curation;
        }
        {
            let mut session = Session {
                kind: session::KIND.into(),
                version: session::VERSION,
                inputs: inputs.clone(),
                unmentioned,
                proposals,
                decisions,
                questions: open_questions,
            };
            session.write(&session_path)?;
            println!(
                "errwise: {} rule(s) proposed, {} question(s) open — {}",
                curation.file.rules.len(),
                session.questions.len(),
                session_path.display()
            );
            if dialog {
                let stdin = std::io::stdin();
                let outcome = errwise::curate::dialog::run(
                    &mut session,
                    &observations,
                    &mut stdin.lock(),
                    &mut std::io::stdout(),
                    &mut |session: &Session| session.write(&session_path),
                )?;
                if outcome.answered > 0 && !outcome.quit {
                    // Apply the answers as a resume would, and go on with
                    // whatever the next round asks.
                    resumed = Some(session);
                    continue;
                }
                if !usage.is_empty() {
                    println!("errwise: curation {}", usage_summary(&usage));
                }
                println!(
                    "errwise: {} question(s) still open; continue with `errwise curate --resume {}`",
                    session.questions.iter().filter(|q| q.answer.is_none()).count(),
                    session_path.display()
                );
                return Ok(EXIT_OK);
            }
            for question in &session.questions {
                println!("errwise:   {} {}", question.id, question.question);
                for option in &question.options {
                    println!("errwise:       {}) {}", option.key, option.label);
                }
            }
            if !usage.is_empty() {
                println!("errwise: curation {}", usage_summary(&usage));
            }
            println!(
                "errwise: answer them in the session file, then run `errwise curate --resume {}`",
                session_path.display()
            );
            return Ok(EXIT_OK);
        }
    };

    let text = curation.render(&sources)?;
    std::fs::write(&candidate, &text).with_context(|| format!("write {}", candidate.display()))?;
    if let Some(mut done) = resumed.take() {
        if !args.no_guidance {
            let added = guidance.add(
                &done.decisions,
                &done.proposals,
                &errwise::curate::guidance::today(),
            );
            if added > 0 {
                guidance.save(&args.guidance)?;
                println!(
                    "errwise: {added} decision(s) added to the guidance — {}",
                    args.guidance.display()
                );
            }
        }
        // The session is done; it stays as the record of what was decided.
        done.questions.clear();
        done.write(&session_path)?;
    }

    println!(
        "errwise: curated {} rule(s) from {} observation(s) — {}",
        curation.file.rules.len(),
        curation.report.observations_used,
        candidate.display()
    );
    println!(
        "errwise: added {} · updated {} · kept {} · retired {} · corrected {} · dropped {}",
        curation.report.added.len(),
        curation.report.updated.len(),
        curation.report.kept.len(),
        curation.report.retired.len(),
        curation.report.corrected.len(),
        curation.report.dropped.len()
    );
    for correction in curation
        .report
        .corrected
        .iter()
        .chain(&curation.report.dropped)
    {
        println!(
            "errwise:   {} {} — {}",
            correction.kind, correction.rule_id, correction.detail
        );
    }
    if !usage.is_empty() {
        println!("errwise: curation {}", usage_summary(&usage));
    }
    if args.write {
        let Some(path) = &rules_path else {
            // Refused before the model call; kept so this function stands alone.
            anyhow::bail!("--write needs --rules: there is no rule file to replace");
        };
        // Replaced atomically: a copy that stops part-way would leave the
        // accepted rule file truncated, and the gate without rules.
        errwise::atomic::write(path, &text)
            .with_context(|| format!("replace {}", path.display()))?;
        println!("errwise: accepted — {} replaced", path.display());
    } else {
        println!("errwise: candidate written; review it and re-run with --write to accept it");
    }
    Ok(EXIT_OK)
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(code) => ExitCode::from(code as u8),
        Err(error) => {
            eprintln!("errwise: {error:#}");
            ExitCode::from(EXIT_ERROR as u8)
        }
    }
}

async fn run(cli: Cli) -> Result<i32> {
    match cli.command {
        Command::Review { mode } => {
            let (review_mode, args) = match *mode {
                ReviewCommand::Diff(args) => (
                    ReviewMode::Diff {
                        base: args.common.base.clone(),
                        head: args.common.head.clone(),
                    },
                    args,
                ),
                ReviewCommand::Repo(args) => (ReviewMode::Repo, args),
            };
            let ReviewArgs {
                common,
                output,
                rules: rules_path,
                default_disposition,
                agreement,
                baseline,
                baseline_aware,
                verify_with_tests,
                integrate_tests,
                allow_unsafe,
                verify_model,
                verify_max,
                verify_steps,
                verify_parallel,
                damage,
            } = args;
            let verify_with_tests = verify_with_tests || integrate_tests;
            // The one flag that hands the model a shell needs a second one
            // that says the user means it. Checked first, so a run that would
            // be refused never calls a model.
            if verify_with_tests && !allow_unsafe {
                anyhow::bail!(
                    "{} lets the model run shell commands as your user, without \
                     isolation; add --unsafe to allow it, and run it inside a container \
                     (see docs/documentation.md)",
                    if integrate_tests {
                        "--integrate-tests"
                    } else {
                        "--verify-with-tests"
                    }
                );
            }
            if allow_unsafe && !verify_with_tests {
                eprintln!(
                    "errwise: warning: --unsafe has no effect without --verify-with-tests or \
                     --integrate-tests"
                );
            }
            if verify_with_tests {
                eprintln!(
                    "errwise: warning: --verify-with-tests --unsafe: the model will run shell \
                     commands as your user; errwise does not isolate them"
                );
            }
            // Load the rules before anything else, for the same reason the
            // prompt extension is loaded up front: a bad rule file has to fail
            // once, not after a multi-run has created output directories.
            if default_disposition.is_some() {
                anyhow::bail!(
                    "--default-disposition (or ERRWISE_DEFAULT_DISPOSITION) was removed in \
                     errwise 0.9: a finding now blocks when its rule or the damage pass names \
                     real damage (data_corruption, data_loss, crash, hang, silent_failure). \
                     Remove the flag; see docs/documentation.md"
                );
            }
            damage.check_removed()?;
            let rules = if rules_path.is_empty() {
                None
            } else {
                Some(errwise::rules::LoadedRules::load_all(
                    &rules_path,
                    Some(common.scope),
                )?)
            };
            // `args` keeps naming the shared flags: the rest of this arm reads
            // them, and only the gate settings differ from `exploration`.
            let args = common;

            // Validate the prompt extension before anything else: a bad file
            // must fail once, up front, and not after a multi-run has already
            // announced itself and created output directories.
            errwise::scope::ReviewPrompt::load(
                args.scope.profile(),
                args.extend_prompt.as_deref(),
            )?;
            let sampling = errwise::providers::sampling_from_env(
                args.provider,
                args.temperature,
                args.provider_slug.clone(),
                args.no_reasoning,
            )?;
            let provider = errwise::providers::make_provider(
                args.provider,
                args.model.clone(),
                sampling.clone(),
            )?;
            let mut options = pipeline_options(
                &args,
                output.clone(),
                review_mode,
                baseline,
                baseline_aware,
                sampling,
            );
            // Kept for the run's closing line; the run gets its own copy.
            options.rules = rules.clone();
            options.verify = errwise::review::VerifyOptions {
                enabled: verify_with_tests,
                integrate: integrate_tests,
                max: verify_max,
                steps: verify_steps,
                parallel: verify_parallel,
            };
            options.damage = damage.options(true);
            if let Some(rules) = &options.rules {
                options.damage.categories = rules.damage_categories();
                options.damage.notes = rules.damage_notes();
                options.damage.blocking_triggers = rules.blocking_triggers();
            }
            let damage_provider = match &damage.damage_model {
                Some(model) => Some(errwise::providers::make_provider(
                    args.provider,
                    model.clone(),
                    options.sampling.clone(),
                )?),
                _ => None,
            };
            let verify_provider = match &verify_model {
                Some(model) if verify_with_tests => Some(errwise::providers::make_provider(
                    args.provider,
                    model.clone(),
                    options.sampling.clone(),
                )?),
                _ => None,
            };

            // The counter-check may use a different (usually cheaper) model.
            let refute_provider = match &args.refute_model {
                Some(model) if args.refute != errwise::review::RefuteMode::Off => {
                    Some(errwise::providers::make_provider(
                        args.provider,
                        model.clone(),
                        options.sampling.clone(),
                    )?)
                }
                _ => None,
            };

            if let Some(rules) = &options.rules {
                println!("errwise: rules {} — {}", rules.display(), rules.summary());
            }
            if args.runs <= 1 {
                let mut reviewer = Reviewer::new(&provider);
                if let Some(refute_provider) = &refute_provider {
                    reviewer = reviewer.with_refute_provider(refute_provider);
                }
                if let Some(verify_provider) = &verify_provider {
                    reviewer = reviewer.with_verify_provider(verify_provider);
                }
                if let Some(damage_provider) = &damage_provider {
                    reviewer = reviewer.with_damage_provider(damage_provider);
                }
                let outcome = reviewer.run(&options).await?;
                print_refutation(&outcome.run.refutation);
                print_damage(&outcome.run.damage);
                print_verification(&outcome.run.verification);
                println!(
                    "errwise: {} finding(s), exit {} — artifacts in {}",
                    outcome.report.findings.len(),
                    outcome.run.exit_code,
                    output.display()
                );
                print_findings(&outcome.report);
                print_usage(&outcome.run.usage_total);
                return Ok(outcome.run.exit_code);
            }

            let dedup_options = DedupOptions {
                mode: args.dedup,
                window: args.dedup_window,
                batch: args.dedup_batch,
                cache_path: args.dedup_cache,
            };
            let multi_options = MultiReviewOptions {
                review: options,
                runs: args.runs,
                dedup: dedup_options,
                agreement,
            };
            // The dedup adjudication is a separate model call with its own tool
            // contract. It may use a different (cheaper) model than the review.
            let dedup_provider = match (&args.dedup_model, args.dedup) {
                (Some(model), DedupMode::Llm) => Some(errwise::providers::make_provider(
                    args.provider,
                    model.clone(),
                    multi_options.review.sampling.clone(),
                )?),
                _ => None,
            };
            let mut reviewer = MultiReviewer::new(&provider);
            if let Some(dedup_provider) = &dedup_provider {
                reviewer = reviewer.with_dedup_provider(dedup_provider);
            }
            if let Some(refute_provider) = &refute_provider {
                reviewer = reviewer.with_refute_provider(refute_provider);
            }
            if let Some(verify_provider) = &verify_provider {
                reviewer = reviewer.with_verify_provider(verify_provider);
            }
            if let Some(damage_provider) = &damage_provider {
                reviewer = reviewer.with_damage_provider(damage_provider);
            }
            let outcome = reviewer.run(&multi_options).await?;
            println!(
                "errwise: {} run(s), {} finding(s) in the union ({} before dedup, {} merged), exit {} — artifacts in {}",
                outcome.run.runs_completed,
                outcome.report.findings.len(),
                outcome.run.findings_total_across_runs,
                outcome.run.dedup.merged_away,
                outcome.run.exit_code,
                output.display()
            );
            println!(
                "errwise: dedup {} — {}",
                outcome.run.dedup.status,
                usage_summary(&outcome.run.dedup.usage)
            );
            if outcome.run.runs_failed > 0 {
                eprintln!(
                    "errwise: warning: {} of {} run(s) failed; the agreement quorum counts only the {} completed run(s)",
                    outcome.run.runs_failed,
                    outcome.run.runs_requested,
                    outcome.run.runs_completed
                );
            }
            if outcome.run.agreement.advisory > 0 {
                println!(
                    "errwise: {} advisory finding(s) missed the run quorum; reported, not blocking",
                    outcome.run.agreement.advisory
                );
            }
            if let Some(rules) = &rules {
                let gated = outcome
                    .report
                    .findings
                    .iter()
                    .filter(|finding| finding.gate.is_some())
                    .count();
                let blocking = outcome
                    .report
                    .findings
                    .iter()
                    .filter(|finding| finding.gate.as_ref().is_some_and(|gate| gate.blocks()))
                    .count();
                println!(
                    "errwise: rules {} — {gated} finding(s) gated, {blocking} blocking",
                    rules.display()
                );
            }
            print_refutation(&outcome.run.refutation);
            print_damage(&outcome.run.damage);
            print_verification(&outcome.run.verification);
            print_findings(&outcome.report);
            print_usage(&outcome.run.usage_total);
            Ok(outcome.run.exit_code)
        }
        Command::Exploration { mode } => {
            eprintln!(
                "errwise: `exploration` is deprecated and will be removed in 0.11. Run \
                 `errwise review repo|diff` without `--rules` instead: its findings.json is \
                 curation material (`errwise curate --from <dir>/findings.json`) and adds the \
                 damage each finding does."
            );
            let (review_mode, args) = match *mode {
                ExplorationCommand::Diff(args) => (
                    ReviewMode::Diff {
                        base: args.common.base.clone(),
                        head: args.common.head.clone(),
                    },
                    args,
                ),
                ExplorationCommand::Repo(args) => (ReviewMode::Repo, args),
            };

            // Same up-front validation as `review`: a bad prompt extension has
            // to fail once, before the run creates output directories.
            errwise::scope::ReviewPrompt::load(
                args.common.scope.profile(),
                args.common.extend_prompt.as_deref(),
            )?;
            let sampling = errwise::providers::sampling_from_env(
                args.common.provider,
                args.common.temperature,
                args.common.provider_slug.clone(),
                args.common.no_reasoning,
            )?;
            let provider = errwise::providers::make_provider(
                args.common.provider,
                args.common.model.clone(),
                sampling.clone(),
            )?;
            let refute_provider = match &args.common.refute_model {
                Some(model) if args.common.refute != errwise::review::RefuteMode::Off => {
                    Some(errwise::providers::make_provider(
                        args.common.provider,
                        model.clone(),
                        sampling.clone(),
                    )?)
                }
                _ => None,
            };
            let dedup_provider = match (&args.common.dedup_model, args.common.dedup) {
                (Some(model), DedupMode::Llm) => Some(errwise::providers::make_provider(
                    args.common.provider,
                    model.clone(),
                    sampling.clone(),
                )?),
                _ => None,
            };

            // The exploration has its own pipeline: N runs, the union of what
            // they saw, and `exploration.json`. No rules, no gate, no priority —
            // an exploration is raw material for curation, never a build
            // decision, so nothing here builds a gate.
            let options = errwise::exploration::ExploreOptions {
                kernel: errwise::review::KernelOptions {
                    repo: args.common.repo.clone(),
                    mode: review_mode,
                    scope: Some(args.common.scope),
                    extend_prompt: args.common.extend_prompt.clone(),
                    output_dir: args.output.clone(),
                    include: args.common.include.clone(),
                    exclude: args.common.exclude.clone(),
                    max_file_bytes: args.common.max_file_bytes,
                    context_lines: args.common.context_lines,
                    strict: args.common.strict,
                    sampling,
                    max_steps: args.common.max_steps,
                    refute: errwise::review::RefuteOptions {
                        mode: args.common.refute,
                        max: args.common.refute_max,
                        steps: args.common.refute_steps,
                        parallel: args.common.refute_parallel,
                        cache_path: args.common.refute_cache.clone(),
                    },
                    units: unit_plan(&args.common),
                },
                runs: args.common.runs,
                dedup: DedupOptions {
                    mode: args.common.dedup,
                    window: args.common.dedup_window,
                    batch: args.common.dedup_batch,
                    cache_path: args.common.dedup_cache.clone(),
                },
            };
            let outcome = errwise::exploration::run(
                &provider,
                dedup_provider
                    .as_ref()
                    .map(|p| p as &dyn errwise::providers::ReviewProvider),
                refute_provider
                    .as_ref()
                    .map(|p| p as &dyn errwise::providers::ReviewProvider),
                &options,
            )
            .await?;

            println!(
                "errwise: explored {} run(s), {} observation(s) ({} before dedup, {} merged) — {}",
                outcome.runs_completed,
                outcome.observations,
                outcome.findings_total_across_runs,
                outcome.merged_away,
                outcome.path.display()
            );
            if outcome.runs_failed > 0 {
                eprintln!(
                    "errwise: warning: {} of {} run(s) failed; the support count rests on the {} completed run(s)",
                    outcome.runs_failed,
                    outcome.runs_requested,
                    outcome.runs_completed
                );
            }
            if outcome.runs_partial > 0 {
                eprintln!(
                    "errwise: warning: {} of {} run(s) completed only partly (some units failed); their observations are those of the completed units",
                    outcome.runs_partial,
                    outcome.runs_requested
                );
            }
            print_usage(&outcome.usage_total);
            // Exploration never gates: a finding is not a result here, it is raw
            // material for curation. The exit code says whether the exploration
            // completed, and nothing else: a failed run or unit is exit 2, with
            // `exploration.json` still written from what did complete.
            if outcome.runs_failed > 0 || outcome.runs_partial > 0 {
                Ok(EXIT_ERROR)
            } else {
                Ok(EXIT_OK)
            }
        }

        Command::Curate(args) => curate(args).await,

        Command::Validate(args) => {
            let text = std::fs::read_to_string(&args.input)
                .with_context(|| format!("read {}", args.input.display()))?;
            let value: serde_json::Value = serde_json::from_str(&text)
                .with_context(|| format!("parse {} as JSON", args.input.display()))?;
            let errors = errwise::validate::schema_errors_for(args.scope.profile().schema, &value)?;
            if !errors.is_empty() {
                for error in &errors {
                    eprintln!("schema: {error}");
                }
                return Ok(EXIT_ERROR);
            }
            let input: ReviewInput =
                serde_json::from_value(value).context("deserialize findings")?;
            let diff = match &args.diff {
                Some(path) => Some(std::fs::read_to_string(path)?),
                None => None,
            };
            let scope = diff
                .as_deref()
                .map(errwise::validate::DiffScope::from_unified_diff);
            let errors = semantic_errors(&input, &args.repo, scope.as_ref());
            if !errors.is_empty() {
                for error in &errors {
                    eprintln!("semantic: {error}");
                }
                return Ok(EXIT_ERROR);
            }
            println!(
                "errwise: {} finding(s) valid; schema, paths, lines and quotes verified",
                input.findings.len()
            );
            Ok(EXIT_OK)
        }
        Command::Gym { command } => match command {
            GymCommand::Prepare {
                repo_dir,
                scope,
                cases,
            } => {
                errwise::gym::prepare_repo_for_scope(&repo_dir, scope)?;
                let cases = errwise::gym::Cases::load(cases.as_deref())?;
                let applicable: Vec<_> = cases
                    .cases
                    .iter()
                    .filter(|case| case.applies_to(scope))
                    .collect();
                let defects = applicable
                    .iter()
                    .filter(|case| case.kind == errwise::gym::CaseKind::Defect)
                    .count();
                let benign = applicable.len() - defects;
                println!(
                    "errwise: gym prepared in {} (scope {}, {defects} seeded defects, {benign} benign cases)",
                    repo_dir.display(),
                    scope.as_str()
                );
                Ok(EXIT_OK)
            }
            GymCommand::Run(args) => {
                // Same rule as `review`: an unusable extension fails once, up
                // front, before runs announce themselves or write artifacts.
                errwise::scope::ReviewPrompt::load(
                    args.scope.profile(),
                    args.extend_prompt.as_deref(),
                )?;
                let report = errwise::gym::run(errwise::gym::GymRunOptions {
                    repo_dir: args.repo_dir,
                    output_dir: args.output.clone(),
                    cases_path: args.cases,
                    scope: Some(args.scope),
                    extend_prompt: args.extend_prompt,
                    provider: args.provider,
                    model: args.model,
                    temperature: args.temperature,
                    provider_slug: args.provider_slug,
                    no_reasoning: args.no_reasoning,
                    max_steps: args.max_steps,
                    runs: args.runs,
                    max_file_bytes: args.max_file_bytes,
                })
                .await?;
                std::fs::create_dir_all(&args.output)?;
                write_json(&args.output.join("gym.json"), &report)?;
                std::fs::write(
                    args.output.join("gym.md"),
                    errwise::gym::render_summary(&report),
                )?;
                print!("{}", errwise::gym::render_summary(&report));
                println!("artifacts: {}", args.output.display());
                if let Some(usage_total) = &report.usage_total {
                    print_usage(usage_total);
                }
                Ok(EXIT_OK)
            }
            GymCommand::Score(args) => {
                let cases = errwise::gym::Cases::load(args.cases.as_deref())?;
                let profile = args.scope.profile();
                let input = errwise::validate::read_input_for(&args.input, profile.schema)?;
                let scored = errwise::model::ScoredReport::unscored(&input.findings);
                let report = errwise::gym::score_report_for_scope(&cases, &scored, args.scope);
                std::fs::create_dir_all(&args.output)?;
                write_json(&args.output.join("gym.json"), &report)?;
                std::fs::write(
                    args.output.join("gym.md"),
                    errwise::gym::render_summary(&report),
                )?;
                print!("{}", errwise::gym::render_summary(&report));
                Ok(EXIT_OK)
            }
        },
        Command::Damage(args) => {
            let text = std::fs::read_to_string(&args.findings)
                .with_context(|| format!("read {}", args.findings.display()))?;
            let mut report: errwise::model::ScoredReport = serde_json::from_str(&text)
                .with_context(|| format!("parse {}", args.findings.display()))?;
            let workspace = errwise::workspace::Workspace::discover(&args.repo)?;
            let files = workspace.files()?;
            let revision = workspace.head()?.unwrap_or_else(|| "worktree".into());
            let sampling = errwise::providers::sampling_from_env(
                args.provider,
                args.temperature,
                args.provider_slug.clone(),
                args.no_reasoning,
            )?;
            let model = args
                .damage
                .damage_model
                .clone()
                .unwrap_or_else(|| args.model.clone());
            let provider = errwise::providers::make_provider(args.provider, model, sampling)?;
            std::fs::create_dir_all(&args.output)
                .with_context(|| format!("create {}", args.output.display()))?;
            args.damage.check_removed()?;
            let mut options = args.damage.options(true);
            if !args.rules.is_empty() {
                let rules = errwise::rules::LoadedRules::load_all(&args.rules, None)?;
                options.categories = rules.damage_categories();
                options.notes = rules.damage_notes();
                options.blocking_triggers = rules.blocking_triggers();
            }
            let summary = errwise::review::damage::classify_findings(
                &mut report,
                &options,
                workspace.root(),
                &files,
                &revision,
                &provider,
                &args.output,
            )
            .await?;
            write_json(&args.output.join("findings.json"), &report)?;
            write_json(&args.output.join("damage.json"), &summary)?;
            print_damage(&summary);
            print_findings(&report);
            print_usage(&UsageTotals::of(summary.usage.iter()));
            if summary.errors > 0 {
                eprintln!(
                    "errwise: error: {} damage classification(s) returned no category; exiting 2",
                    summary.errors
                );
                return Ok(EXIT_ERROR);
            }
            Ok(EXIT_OK)
        }
        Command::Health(args) => {
            let sampling = errwise::providers::sampling_from_env(
                args.provider,
                args.temperature,
                args.provider_slug,
                args.no_reasoning,
            )?;
            let options = errwise::health::HealthOptions {
                kind: args.provider,
                model: args.model,
                sampling,
                timeout: std::time::Duration::from_secs(args.timeout),
            };
            let check = errwise::health::check(&options).await;
            if args.json {
                println!("{}", errwise::health::render_json(&check)?);
            } else {
                println!("{}", errwise::health::render_text(&check));
            }
            Ok(if check.ok { EXIT_OK } else { EXIT_ERROR })
        }
        Command::Baseline { command } => match command {
            BaselineCommand::Create {
                input,
                output,
                scope,
            } => {
                let input = errwise::validate::read_input_for(&input, scope.profile().schema)?;
                let baseline = Baseline::from_input(&input);
                if let Some(parent) = output.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                baseline.write(&output)?;
                println!(
                    "errwise: wrote {} baseline entr{} to {}",
                    baseline.entries.len(),
                    if baseline.entries.len() == 1 {
                        "y"
                    } else {
                        "ies"
                    },
                    output.display()
                );
                Ok(EXIT_OK)
            }
        },
    }
}

fn write_json<T: serde::Serialize>(path: &std::path::Path, value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value)? + "\n";
    std::fs::write(path, text).with_context(|| format!("write {}", path.display()))
}

#[allow(dead_code)]
fn baseline_change_label(kind: &BaselineChangeKind) -> &'static str {
    match kind {
        BaselineChangeKind::New => "new",
        BaselineChangeKind::Known => "known",
        BaselineChangeKind::Changed => "changed",
        BaselineChangeKind::Accepted => "accepted",
        BaselineChangeKind::FalsePositive => "false_positive",
        BaselineChangeKind::Fixed => "fixed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/main.rs:488.
    ///
    /// The doc says a provider that omits token counts "leaves the line at the
    /// call count rather than inventing a number", but the line says `0 tokens`.
    #[test]
    fn usage_without_token_counts_does_not_report_zero_tokens() {
        let usage = vec![
            serde_json::json!({"calls": 1}),
            serde_json::json!({"calls": 1}),
        ];
        let line = usage_summary(&usage);
        assert!(
            !line.contains("0 tokens"),
            "no entry reported tokens, yet the line says: {line}"
        );
    }
}
