use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use errwise::baseline::{Baseline, BaselineChangeKind};
use errwise::model::{Priority, ProviderKind, ReviewInput};
// The curation call goes through the provider trait, not the concrete type.
use errwise::policy::Policy;
use errwise::review::multi::DedupMode;
use errwise::review::{
    default_excludes, parse_fail_on, DedupOptions, MultiReviewOptions, MultiReviewer, ReviewMode,
    ReviewOptions, Reviewer,
};
use errwise::scope::ReviewScope;
use errwise::validate::semantic_errors;
use errwise::{EXIT_BLOCKED, EXIT_ERROR, EXIT_OK};

#[derive(Debug, Parser)]
#[command(
    name = "errwise",
    version,
    about = "Evidence-backed error-handling and reliability review with deterministic priorities",
    long_about = "Errwise extracts error-handling and reliability findings with an LLM and assigns P0-P3 in deterministic code.\nThe model never chooses severity. Invalid submissions never pass silently."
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
    /// Look at code and write exploration.json: what was seen, and how uncertain
    /// it was. Never gates, and never exits non-zero for a finding.
    Exploration {
        #[command(subcommand)]
        mode: Box<ExplorationCommand>,
    },
    /// Turn exploration files into a rule file. Writes a candidate; a human
    /// accepts it.
    Curate(CurateArgs),
    /// Re-score an existing findings.raw.json without calling an LLM.
    Score(ScoreArgs),
    /// Validate a findings JSON file against the schema and source evidence.
    Validate(ValidateArgs),
    /// Validate a policy file, or the built-in policy when omitted.
    Policy {
        #[command(subcommand)]
        command: PolicyCommand,
    },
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
    /// Model rounds per unit.
    #[arg(long, env = "ERRWISE_MAX_STEPS", default_value_t = errwise::review::DEFAULT_MAX_STEPS)]
    max_steps: usize,
    /// Independent reviews to union. Default 1; more cost more money.
    #[arg(long, default_value_t = 1)]
    runs: usize,
    /// Largest review unit in characters of source.
    #[arg(long, default_value_t = 60_000)]
    max_unit_chars: usize,
    /// Largest source file to review.
    #[arg(long, default_value_t = 200_000)]
    max_file_bytes: usize,
    /// Hard cap on units.
    #[arg(long, default_value_t = 100)]
    max_units: usize,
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
    /// Policy used when the input is a raw findings file.
    #[arg(long)]
    policy: Option<PathBuf>,
    /// Where gym.json and gym.md are written.
    #[arg(long, default_value = ".errwise-gym")]
    output: PathBuf,
}

/// The gate a run uses when it was given no rule file.
///
/// `--fail-on` is gone: with two levels there is nothing to choose, and where a
/// finding blocks is decided by the rule file it was routed to. A run without
/// rules keeps the historical P0/P1 band, so an existing pipeline does not go
/// silent on the day the flag disappears, and every such run says so on stderr.
const LEGACY_PRIORITY_GATE: &str = "P0,P1";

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
    /// Selects prompt, submission schema and built-in policy together.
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
    /// Policy YAML; defaults to the built-in policy of the selected scope.
    #[arg(long)]
    policy: Option<PathBuf>,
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
    /// How many times an invalid submission is sent back with the validation
    /// errors before the unit fails. 0 fails on the first invalid submission.
    #[arg(long, default_value_t = 2)]
    max_repairs: usize,
    /// Exclude glob, repeatable. Replaces the default exclude list when set.
    #[arg(long = "exclude")]
    exclude: Vec<String>,
    /// Largest source file to review.
    #[arg(long, default_value_t = 200_000)]
    max_file_bytes: usize,
    /// Largest review unit in characters of source. Only groups files into
    /// units; no source text is sent, so an oversized file is reviewed rather
    /// than refused.
    #[arg(long, default_value_t = 60_000)]
    max_unit_chars: usize,
    /// Context lines around changed lines in diff mode.
    #[arg(long, default_value_t = 30)]
    context_lines: usize,
    /// Hard cap on LLM calls/units.
    #[arg(long, default_value_t = 100)]
    max_units: usize,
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
    /// Adversarial counter-check of blocking findings: a second pass tries to
    /// refute each P0/P1 from the code and removes the block if it succeeds.
    #[arg(long, value_enum, default_value_t = errwise::review::RefuteMode::Blocking)]
    refute: errwise::review::RefuteMode,
    /// Model for the counter-check; defaults to the review model.
    #[arg(long, env = "ERRWISE_REFUTE_MODEL")]
    refute_model: Option<String>,
    /// Largest number of blocking findings checked per run.
    #[arg(long, default_value_t = errwise::review::refute::DEFAULT_REFUTE_MAX)]
    refute_max: usize,
    /// Model rounds one counter-check may use.
    #[arg(long, default_value_t = errwise::review::refute::DEFAULT_REFUTE_STEPS)]
    refute_steps: usize,
    /// Verdict cache reused across invocations. Defaults to <output>/refute-cache.jsonl.
    #[arg(long)]
    refute_cache: Option<PathBuf>,
    /// Model rounds per unit. One round is one request, whether it reads or
    /// submits; this is the primary cost control.
    #[arg(long, env = "ERRWISE_MAX_STEPS", default_value_t = errwise::review::DEFAULT_MAX_STEPS)]
    max_steps: usize,
}

#[derive(Debug, Args, Clone)]
struct ReviewArgs {
    #[command(flatten)]
    common: ReviewCommon,
    /// Output directory for JSON, Markdown and SARIF artifacts.
    #[arg(long, default_value = ".errwise")]
    output: PathBuf,
    /// Review rules this run applies. A rule file is the project's own rules,
    /// written down once; its rules are appended to the prompt, and its
    /// dispositions are what the gate will read once a finding carries a rule.
    #[arg(long, value_name = "FILE")]
    rules: Option<PathBuf>,
    /// Existing baseline JSON.
    #[arg(long)]
    baseline: Option<PathBuf>,
    /// Only block on new/changed findings when a baseline is active.
    #[arg(long)]
    baseline_aware: bool,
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

#[derive(Debug, Args)]
struct CurateArgs {
    /// The rule file to revise. Omitted starts an empty one.
    #[arg(long, value_name = "FILE")]
    rules: Option<PathBuf>,
    /// Exploration files to learn from. Repeatable.
    #[arg(long = "from", value_name = "FILE", required = true)]
    sources: Vec<PathBuf>,
    /// Scope the curated rule file is written for.
    #[arg(long, value_enum, default_value_t = ReviewScope::ErrorHandling)]
    scope: ReviewScope,
    /// Where the candidate rule file is written. Defaults to `<rules>.next.yaml`,
    /// or `<scope>.rules.next.yaml` when there is no rule file yet.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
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
    /// Largest material one curation call may send, in bytes.
    #[arg(long, default_value_t = errwise::curate::MAX_MATERIAL_BYTES)]
    max_material_bytes: usize,
}

#[derive(Debug, Args)]
struct ScoreArgs {
    /// findings.raw.json or any JSON matching the selected scope's schema.
    #[arg(long)]
    input: PathBuf,
    /// Review profile used for schema validation and the built-in policy.
    #[arg(long, value_enum, default_value_t = ReviewScope::ErrorHandling)]
    scope: ReviewScope,
    #[arg(long)]
    policy: Option<PathBuf>,
    #[arg(long)]
    baseline: Option<PathBuf>,
    #[arg(long, default_value = ".errwise")]
    output: PathBuf,
    #[arg(long, default_value = "P0,P1")]
    fail_on: String,
    #[arg(long)]
    baseline_aware: bool,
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
enum PolicyCommand {
    /// Parse and validate a policy.
    Check {
        /// Policy file; built-in policy of the selected scope when omitted.
        path: Option<PathBuf>,
        /// Review profile whose built-in policy is used when no path is given.
        #[arg(long, value_enum, default_value_t = ReviewScope::ErrorHandling)]
        scope: ReviewScope,
    },
    /// Print the built-in policy of the selected scope.
    ShowBuiltin {
        #[arg(long, value_enum, default_value_t = ReviewScope::ErrorHandling)]
        scope: ReviewScope,
    },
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
        println!(
            "{} {} {}:{}-{} {} [{}]{} {}",
            finding.priority,
            finding.pattern_id,
            finding.path,
            finding.line_start,
            finding.line_end,
            finding.baseline_status.as_str(),
            finding.matched_rule.as_deref().unwrap_or("default"),
            marker,
            finding.message
        );
    }
}

/// One line about the counter-check, when it ran and had anything to do.
fn print_refutation(summary: &errwise::review::RefutationSummary) {
    if summary.mode == "blocking" && summary.candidates > 0 {
        println!(
            "errwise: refute {} candidate(s), {} refuted, {} stands, {} unsure, {} call(s)",
            summary.candidates, summary.refuted, summary.stands, summary.unsure, summary.calls
        );
    }
}

/// One line about what the dedup step cost. Tokens and cost are summed when the
/// provider reports them; a provider that omits them leaves the line at the
/// call count rather than inventing a number.
fn usage_summary(usage: &[serde_json::Value]) -> String {
    let calls = usage.len();
    let mut tokens = 0u64;
    let mut cost = 0f64;
    let mut has_cost = false;
    for entry in usage {
        if let Some(total) = entry
            .get("total_tokens")
            .and_then(serde_json::Value::as_u64)
        {
            tokens += total;
        }
        if let Some(reported) = entry.get("cost").and_then(serde_json::Value::as_f64) {
            cost += reported;
            has_cost = true;
        }
    }
    let mut text = format!("{calls} call(s), {tokens} tokens");
    if has_cost {
        text.push_str(&format!(", ${cost:.5}"));
    }
    text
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
    fail_on: Vec<Priority>,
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
        extend_prompt: common.extend_prompt.clone(),
        policy_path: common.policy.clone(),
        output_dir: output,
        artefacts: errwise::review::ArtefactMode::Gate,
        rules: None,
        baseline_path,
        include: common.include.clone(),
        exclude,
        max_file_bytes: common.max_file_bytes,
        max_unit_chars: common.max_unit_chars,
        context_lines: common.context_lines,
        max_units: common.max_units,
        fail_on,
        baseline_aware,
        max_repairs: common.max_repairs,
        sampling,
        max_steps: common.max_steps,
        refute: errwise::review::RefuteOptions {
            mode: common.refute,
            max: common.refute_max,
            steps: common.refute_steps,
            cache_path: common.refute_cache.clone(),
        },
    }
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
                baseline,
                baseline_aware,
            } = args;
            // Load the rules before anything else, for the same reason the
            // prompt extension is loaded up front: a bad rule file has to fail
            // once, not after a multi-run has created output directories.
            let rules = match &rules_path {
                Some(path) => Some(errwise::rules::LoadedRules::load(path, common.scope)?),
                None => None,
            };
            // `args` keeps naming the shared flags: the rest of this arm reads
            // them, and only the gate settings differ from `exploration`.
            let args = common;
            let fail_on = parse_fail_on(LEGACY_PRIORITY_GATE)?;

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
                fail_on,
                baseline,
                baseline_aware,
                sampling,
            );
            // Kept for the run's closing line; the run gets its own copy.
            options.rules = rules.clone();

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
                println!(
                    "errwise: rules {} — {}",
                    rules.path.display(),
                    rules.summary()
                );
                if !rules.file.unanchored_blocking().is_empty() {
                    eprintln!(
                        "errwise: warning: {} rule(s) ask to block but name no idiom; a finding can only block on a literal anchor, so they advise until anchored (see docs/rule-lifecycle.md)",
                        rules.file.unanchored_blocking().len()
                    );
                }
            } else {
                eprintln!(
                    "errwise: warning: no --rules given; reviewing with the built-in prompt and policy only. This will become an error (see docs/rule-lifecycle.md)"
                );
            }
            if args.runs <= 1 {
                let mut reviewer = Reviewer::new(&provider);
                if let Some(refute_provider) = &refute_provider {
                    reviewer = reviewer.with_refute_provider(refute_provider);
                }
                let outcome = reviewer.run(&options).await?;
                print_refutation(&outcome.run.refutation);
                println!(
                    "errwise: {} finding(s), exit {} — artifacts in {}",
                    outcome.report.findings.len(),
                    outcome.run.exit_code,
                    output.display()
                );
                print_findings(&outcome.report);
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
                    rules.path.display()
                );
            }
            print_refutation(&outcome.run.refutation);
            print_findings(&outcome.report);
            Ok(outcome.run.exit_code)
        }
        Command::Exploration { mode } => {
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

            // `fail_on` does not gate anything here: it selects which findings
            // the counter-check looks at, and a counter-check verdict is a label
            // curation reads, not a build decision. It stays P0/P1 while the
            // pipeline still speaks in priorities, and disappears with the
            // two-level gate.
            // The pipeline's own artefacts go to a subdirectory of the output:
            // an exploration's primary artefact is `exploration.json`, and the
            // rest is the record of the runs for diagnosis. `Diagnosis` also
            // suppresses the SARIF, the one file a CI scanner would consume.
            let mut options = pipeline_options(
                &args.common,
                args.output.join("diagnosis"),
                review_mode,
                parse_fail_on(LEGACY_PRIORITY_GATE)?,
                None,
                false,
                sampling,
            );
            options.artefacts = errwise::review::ArtefactMode::Diagnosis;

            let refute_provider = match &args.common.refute_model {
                Some(model) if args.common.refute != errwise::review::RefuteMode::Off => {
                    Some(errwise::providers::make_provider(
                        args.common.provider,
                        model.clone(),
                        options.sampling.clone(),
                    )?)
                }
                _ => None,
            };

            let dedup_options = DedupOptions {
                mode: args.common.dedup,
                window: args.common.dedup_window,
                batch: args.common.dedup_batch,
                cache_path: args.common.dedup_cache.clone(),
            };
            let multi_options = MultiReviewOptions {
                review: options,
                runs: args.common.runs,
                dedup: dedup_options,
            };
            let dedup_provider = match (&args.common.dedup_model, args.common.dedup) {
                (Some(model), DedupMode::Llm) => Some(errwise::providers::make_provider(
                    args.common.provider,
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

            let outcome = reviewer.run(&multi_options).await?;

            let document = errwise::exploration::ExplorationDocument::from_outcome(
                &outcome.report,
                &outcome.runs,
                &outcome.run,
            );
            let path = document.write(&args.output)?;

            println!(
                "errwise: explored {} run(s), {} observation(s) ({} before dedup, {} merged) — {}",
                outcome.run.runs_completed,
                outcome.report.findings.len(),
                outcome.run.findings_total_across_runs,
                outcome.run.dedup.merged_away,
                path.display()
            );
            if outcome.run.runs_failed > 0 {
                eprintln!(
                    "errwise: warning: {} of {} run(s) failed; the support count rests on the {} completed run(s)",
                    outcome.run.runs_failed,
                    outcome.run.runs_requested,
                    outcome.run.runs_completed
                );
            }
            // Exploration never gates: a finding is not a result here, it is raw
            // material for curation. The exit code says whether the exploration
            // completed, and nothing else.
            Ok(EXIT_OK)
        }
        Command::Curate(args) => {
            let existing = errwise::curate::load_or_start(args.rules.as_deref(), args.scope)?;
            let material = errwise::curate::load_material(&args.sources, args.max_material_bytes)?;
            // The cheap check the curation job runs first: no material, no call.
            if material.observations.is_empty() {
                println!(
                    "errwise: nothing to curate — the {} exploration file(s) carry no observation",
                    args.sources.len()
                );
                return Ok(EXIT_OK);
            }

            let sampling = errwise::providers::sampling_from_env(
                args.provider,
                args.temperature,
                args.provider_slug.clone(),
                args.no_reasoning,
            )?;
            let provider =
                errwise::providers::make_provider(args.provider, args.model.clone(), sampling)?;
            let contract = errwise::providers::curation_contract()?;
            let prompt = errwise::curate::prompt(&existing, &material, &args.sources)?;
            let (payload, usage) = errwise::review::one_shot(
                &provider,
                contract.system_prompt,
                &prompt,
                contract.tool_name,
                contract.description,
                contract.parameters,
                // One round, and one more for a refused submission.
                2,
            )
            .await?;
            let submission: errwise::curate::Submission = serde_json::from_value(payload.clone())
                .with_context(|| {
                format!(
                    "curation submission is not a rule set: {}",
                    serde_json::to_string(&payload)
                        .unwrap_or_default()
                        .chars()
                        .take(400)
                        .collect::<String>()
                )
            })?;

            let observations: std::collections::BTreeMap<_, _> = material
                .observations
                .iter()
                .map(|observation| (observation.key.clone(), observation.clone()))
                .collect();
            let curation = errwise::curate::Curation::apply(submission, &existing, &observations)?;
            let text = curation.render(&args.sources)?;

            let candidate = args.out.clone().unwrap_or_else(|| match &args.rules {
                Some(path) => path.with_extension("next.yaml"),
                None => PathBuf::from(format!("{}.rules.next.yaml", args.scope.as_str())),
            });
            std::fs::write(&candidate, &text)
                .with_context(|| format!("write {}", candidate.display()))?;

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
                let Some(path) = &args.rules else {
                    anyhow::bail!("--write needs --rules: there is no rule file to replace");
                };
                std::fs::copy(&candidate, path)
                    .with_context(|| format!("replace {}", path.display()))?;
                println!("errwise: accepted — {} replaced", path.display());
            } else {
                println!(
                    "errwise: candidate written; review it and re-run with --write to accept it"
                );
            }
            Ok(EXIT_OK)
        }
        Command::Score(args) => {
            let profile = args.scope.profile();
            let input = errwise::validate::read_input_for(&args.input, profile.schema)?;
            let policy = Policy::load_profile(args.policy.as_deref(), &profile)?;
            let mut report = policy.score(&input);
            if let Some(path) = &args.baseline {
                let baseline = Baseline::load(path)?;
                let diff = baseline.apply(&mut report);
                std::fs::create_dir_all(&args.output)?;
                write_json(&args.output.join("baseline-diff.json"), &diff)?;
            }
            let fail_on = parse_fail_on(&args.fail_on)?;
            let blocking = report.blocks(&fail_on, args.baseline_aware);
            std::fs::create_dir_all(&args.output)?;
            write_json(&args.output.join("findings.scored.json"), &report)?;
            std::fs::write(
                args.output.join("review.md"),
                errwise::report::render_markdown(&report, None),
            )?;
            write_json(
                &args.output.join("results.sarif"),
                &errwise::report::render_sarif(&report),
            )?;
            println!(
                "errwise: scored {} finding(s), exit {} — artifacts in {}",
                report.findings.len(),
                i32::from(blocking),
                args.output.display()
            );
            Ok(if blocking { EXIT_BLOCKED } else { EXIT_OK })
        }
        Command::Validate(args) => {
            let value = errwise::policy::load_json_value(&args.input)?;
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
        Command::Policy { command } => match command {
            PolicyCommand::Check { path, scope } => {
                let policy = Policy::load_profile(path.as_deref(), &scope.profile())?;
                println!(
                    "errwise: policy {} v{} valid ({} rules)",
                    policy.policy,
                    policy.version,
                    policy.rules.len()
                );
                Ok(EXIT_OK)
            }
            PolicyCommand::ShowBuiltin { scope } => {
                print!("{}", scope.profile().policy);
                Ok(EXIT_OK)
            }
        },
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
                    max_unit_chars: args.max_unit_chars,
                    max_file_bytes: args.max_file_bytes,
                    max_units: args.max_units,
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
                Ok(EXIT_OK)
            }
            GymCommand::Score(args) => {
                let cases = errwise::gym::Cases::load(args.cases.as_deref())?;
                let value = errwise::policy::load_json_value(&args.input)?;
                // A scored report has the policy next to the findings; a raw
                // findings file has only the `findings` array. Looking at the
                // first finding does not work for an empty report.
                let is_scored = value
                    .get("policy")
                    .and_then(|policy| policy.as_str())
                    .is_some()
                    && value
                        .get("policy_version")
                        .and_then(|version| version.as_str())
                        .is_some();
                let profile = args.scope.profile();
                let scored = if is_scored {
                    serde_json::from_value(value).context("deserialize scored findings")?
                } else {
                    let input = errwise::validate::read_input_for(&args.input, profile.schema)?;
                    Policy::load_profile(args.policy.as_deref(), &profile)?.score(&input)
                };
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
