use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use errwise::baseline::{Baseline, BaselineChangeKind};
use errwise::model::{ProviderKind, ReviewInput};
use errwise::policy::Policy;
use errwise::providers::SamplingOptions;
use errwise::review::{default_excludes, parse_fail_on, ReviewMode, ReviewOptions, Reviewer};
use errwise::validate::{read_input, schema_errors, semantic_errors};
use errwise::{EXIT_BLOCKED, EXIT_ERROR, EXIT_OK};

#[derive(Debug, Parser)]
#[command(
    name = "errwise",
    version,
    about = "Evidence-backed error-handling review with deterministic priorities",
    long_about = "Errwise extracts error-handling findings with an LLM and assigns P0-P3 in deterministic code.\nThe model never chooses severity. Invalid submissions never pass silently."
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
}

#[derive(Debug, Subcommand)]
enum ReviewCommand {
    /// Review changed lines between the merge base and head.
    Diff(ReviewArgs),
    /// Review all tracked files.
    Repo(ReviewArgs),
}

#[derive(Debug, Args, Clone)]
struct ReviewArgs {
    /// Git base ref. The diff starts at merge-base(base, head).
    #[arg(long, default_value = "origin/main", env = "ERRWISE_BASE")]
    base: String,
    /// Git head ref.
    #[arg(long, default_value = "HEAD", env = "ERRWISE_HEAD")]
    head: String,
    /// Repository path.
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    /// Policy YAML; defaults to the built-in error-handling policy.
    #[arg(long)]
    policy: Option<PathBuf>,
    /// Output directory for JSON, Markdown and SARIF artifacts.
    #[arg(long, default_value = ".errwise")]
    output: PathBuf,
    /// Existing baseline JSON.
    #[arg(long)]
    baseline: Option<PathBuf>,
    /// Only block on new/changed findings when a baseline is active.
    #[arg(long)]
    baseline_aware: bool,
    /// Priorities that fail the build.
    #[arg(long, default_value = "P0,P1")]
    fail_on: String,
    /// Provider.
    #[arg(long, value_enum, default_value_t = ProviderKind::Openai)]
    provider: ProviderKind,
    /// Provider model ID; may also be set with ERRWISE_MODEL.
    #[arg(long, env = "ERRWISE_MODEL")]
    model: String,
    /// Maximum completion tokens per review unit.
    #[arg(long, default_value_t = 16_000)]
    max_output_tokens: u32,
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
    /// Approximate largest review unit in characters.
    #[arg(long, default_value_t = 60_000)]
    max_unit_chars: usize,
    /// Context lines around changed lines in diff mode.
    #[arg(long, default_value_t = 30)]
    context_lines: usize,
    /// Hard cap on LLM calls/units.
    #[arg(long, default_value_t = 100)]
    max_units: usize,
}

#[derive(Debug, Args)]
struct ScoreArgs {
    /// findings.raw.json or any JSON matching the finding schema.
    #[arg(long)]
    input: PathBuf,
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
        /// Policy file; built-in policy when omitted.
        path: Option<PathBuf>,
    },
    /// Print the built-in policy.
    ShowBuiltin,
}

#[derive(Debug, Subcommand)]
enum BaselineCommand {
    /// Create a baseline from schema-valid findings JSON.
    Create {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
}

fn default_include() -> Vec<String> {
    vec!["**".into()]
}

fn print_findings(report: &errwise::model::ScoredReport) {
    for finding in &report.findings {
        println!(
            "{} {} {}:{}-{} {} [{}] {}",
            finding.priority,
            finding.pattern_id,
            finding.path,
            finding.line_start,
            finding.line_end,
            finding.baseline_status.as_str(),
            finding.matched_rule.as_deref().unwrap_or("default"),
            finding.message
        );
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
                        base: args.base.clone(),
                        head: args.head.clone(),
                    },
                    args,
                ),
                ReviewCommand::Repo(args) => (ReviewMode::Repo, args),
            };
            let sampling = SamplingOptions {
                temperature: args.temperature,
                provider_slug: args.provider_slug.clone(),
                reasoning_enabled: args.no_reasoning.then_some(false),
            };
            let provider = errwise::providers::make_provider(
                args.provider,
                args.model.clone(),
                args.max_output_tokens,
                sampling.clone(),
            )?;
            let exclude = if args.exclude.is_empty() {
                default_excludes()
            } else {
                args.exclude.clone()
            };
            let options = ReviewOptions {
                repo: args.repo,
                mode: review_mode,
                policy_path: args.policy,
                output_dir: args.output.clone(),
                baseline_path: args.baseline,
                include: args.include,
                exclude,
                max_file_bytes: args.max_file_bytes,
                max_unit_chars: args.max_unit_chars,
                context_lines: args.context_lines,
                max_units: args.max_units,
                fail_on: parse_fail_on(&args.fail_on)?,
                baseline_aware: args.baseline_aware,
                max_output_tokens: args.max_output_tokens,
                sampling,
            };

            let outcome = Reviewer::new(&provider).run(&options).await?;
            println!(
                "errwise: {} finding(s), exit {} — artifacts in {}",
                outcome.report.findings.len(),
                outcome.run.exit_code,
                args.output.display()
            );
            print_findings(&outcome.report);
            Ok(outcome.run.exit_code)
        }
        Command::Score(args) => {
            let input = read_input(&args.input)?;
            let policy = Policy::load(args.policy.as_deref())?;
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
            let errors = schema_errors(&value)?;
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
            PolicyCommand::Check { path } => {
                let policy = Policy::load(path.as_deref())?;
                println!(
                    "errwise: policy {} v{} valid ({} rules)",
                    policy.policy,
                    policy.version,
                    policy.rules.len()
                );
                Ok(EXIT_OK)
            }
            PolicyCommand::ShowBuiltin => {
                print!("{}", errwise::policy::BUILTIN_POLICY);
                Ok(EXIT_OK)
            }
        },
        Command::Baseline { command } => match command {
            BaselineCommand::Create { input, output } => {
                let input = read_input(&input)?;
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
