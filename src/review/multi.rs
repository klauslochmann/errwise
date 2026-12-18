//! Multi-run review with union and deduplication.
//!
//! A single LLM review is not reproducible: which defects are found varies
//! between identical runs, even though the priorities assigned to a given
//! finding are stable. Running the review several times and taking the union of
//! the findings removes most of that detection variance, at the cost of
//! duplicates: the same defect reappears in several runs with a drifted line
//! range and a reworded message.
//!
//! Deduplication therefore decides identity only — "are these two findings the
//! same defect?" — and never severity. The priorities still come from
//! `Policy::score`, which is deterministic, so the product claim ("Findings can
//! vary. Priorities don't.") survives the union step unchanged.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::model::{
    Agreement, BaselineStatus, Category, Evidence, Finding, ReviewInput, ScoredFinding,
    ScoredReport,
};
use crate::providers::{dedup_contract, ReviewProvider, ToolContract};
use crate::validate::dedup_schema_errors;
use crate::workspace::Workspace;

use super::refute::{refute_findings, RefutationSummary};
use super::{
    billed_usage, build_globs, finding_record, revision_hash, write_json, ProgressReport,
    ReviewOptions, ReviewOutcome, Reviewer, RunEnvironment,
};
use crate::usage::UsageTotals;

/// Runs per review when the caller does not ask for a specific count.
pub const DEFAULT_RUNS: usize = 3;
/// Line window used to propose candidate pairs for adjudication.
pub const DEFAULT_DEDUP_WINDOW: usize = 15;
/// Candidate pairs per adjudication call.
pub const DEFAULT_DEDUP_BATCH: usize = 40;

/// How the union of several runs is deduplicated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum DedupMode {
    /// Adjudicate candidate pairs with an LLM. Falls back to `exact` when the
    /// adjudication call cannot be completed.
    Llm,
    /// Merge only findings with an identical fingerprint. No model call.
    Exact,
    /// Do not merge at all; keep every run's findings side by side.
    Off,
}

#[derive(Debug, Clone)]
pub struct DedupOptions {
    pub mode: DedupMode,
    /// Line window (inclusive) within which two findings in the same file are
    /// proposed as a candidate pair.
    pub window: usize,
    /// Candidate pairs per adjudication call.
    pub batch: usize,
    /// Verdict cache. Reusing the same path lets a repeated review inherit
    /// earlier decisions instead of re-rolling them.
    pub cache_path: Option<PathBuf>,
}

impl Default for DedupOptions {
    fn default() -> Self {
        Self {
            mode: DedupMode::Llm,
            window: DEFAULT_DEDUP_WINDOW,
            batch: DEFAULT_DEDUP_BATCH,
            cache_path: None,
        }
    }
}

/// How many runs have to report a finding before it may block.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum AgreementRule {
    /// A strict majority of the completed runs. A finding one run saw is a
    /// hint.
    Majority,
    /// Any run: the union of the runs, the default. Finds what single runs
    /// miss, at the price of more findings that the counter-check has to stop.
    /// docs/documentation.md ("Agreement and the quorum") has the measurement
    /// behind the default.
    #[default]
    Any,
}

impl AgreementRule {
    /// Smallest `runs_seen` that may block among `runs_total` completed runs.
    pub fn required(self, runs_total: usize) -> usize {
        match self {
            Self::Majority => runs_total / 2 + 1,
            Self::Any => 1,
        }
    }

    /// The rule as `run.json` records it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Majority => "strict_majority",
            Self::Any => "any",
        }
    }

    /// The share of runs a finding has to exceed: a strict majority exceeds
    /// half of them, the union any share above none.
    pub fn threshold(self) -> f64 {
        match self {
            Self::Majority => 0.5,
            Self::Any => 0.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MultiReviewOptions {
    pub review: ReviewOptions,
    pub runs: usize,
    pub dedup: DedupOptions,
    /// How many runs have to agree before a finding may block.
    pub agreement: AgreementRule,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    pub index: usize,
    pub directory: String,
    pub status: String,
    pub findings: usize,
    pub blocking: bool,
    pub exit_code: i32,
    pub duration_ms: u128,
    pub protocol_retries: usize,
    pub repair_attempts: usize,
    pub model: String,
    /// The run's own calls; dedup and counter-check belong to the union.
    #[serde(default)]
    pub usage_total: UsageTotals,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DedupReport {
    /// `llm`, `exact`, `fallback` or `off`.
    pub status: String,
    pub requested: String,
    pub window: usize,
    pub batch: usize,
    pub candidates: usize,
    pub batches: usize,
    pub calls: usize,
    /// Raw `usage` object of every adjudication call, in call order. A call that
    /// was billed but rejected — an unparseable answer, a transport failure — is
    /// kept here too, so the cost of the dedup step is never silently dropped.
    /// Without this the review cost is visible and the dedup cost is not.
    pub usage: Vec<Value>,
    pub cache_hits: usize,
    pub same: usize,
    pub different: usize,
    pub unsure: usize,
    /// Findings removed by merging.
    pub merged_away: usize,
    pub clusters: usize,
    pub model: String,
    pub prompt_sha256: String,
    pub schema_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Verdicts or audit lines that could not be saved. The run still has its
    /// verdicts; the next run will pay for them again, and the audit is missing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub persist_errors: Vec<String>,
}

/// The agreement gate as it was applied to this union.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgreementSummary {
    /// `strict_majority` or `any` when enforced, `disabled` otherwise.
    pub rule: String,
    /// The share of runs a finding has to exceed: `0.5` for a strict
    /// majority, `0.0` for any run.
    pub threshold: f64,
    /// Runs the caller asked for.
    pub runs_requested: usize,
    pub runs_completed: usize,
    /// Runs that failed and therefore carry no findings. They are not in the
    /// denominator, so a failure lowers the quorum bar; `warning` records it.
    pub runs_failed: usize,
    /// Smallest `runs_seen` that blocks: `runs_completed / 2 + 1` for a
    /// strict majority, `1` for any run.
    pub required: usize,
    /// Findings that met the quorum and block.
    pub blocking: usize,
    /// Findings in `fail_on` that missed the quorum and are reported as hints.
    pub advisory: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Set when failed runs shrank the denominator: the quorum then rests on
    /// fewer runs than were asked for, and a single survivor blocks on its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// The three categories, counted. What a run reports at a glance.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryCounts {
    pub blocking: usize,
    pub non_blocking: usize,
    pub likely_false_positive: usize,
}

impl CategoryCounts {
    pub fn of(findings: &[ScoredFinding], baseline_aware: bool) -> Self {
        let mut counts = Self::default();
        for finding in findings {
            match finding.category(baseline_aware) {
                Category::Blocking => counts.blocking += 1,
                Category::NonBlocking => counts.non_blocking += 1,
                Category::LikelyFalsePositive => counts.likely_false_positive += 1,
            }
        }
        counts
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MultiRunReport {
    pub tool: String,
    pub version: String,
    pub status: String,
    pub mode: String,
    pub runs_requested: usize,
    pub runs_completed: usize,
    pub runs_failed: usize,
    pub runs_blocking: usize,
    pub findings_union: usize,
    pub findings_total_across_runs: usize,
    pub findings_per_run: Vec<usize>,
    pub blocking: bool,
    /// How the union's findings fall into the three categories. `blocking`
    /// above is the same question as `categories.blocking > 0`, stated once for
    /// a reader who only wants the gate.
    pub categories: CategoryCounts,
    pub exit_code: i32,
    pub duration_ms: u128,
    pub dedup: DedupReport,
    pub agreement: AgreementSummary,
    /// The counter-check of blocking findings, when it ran. Omitted when the
    /// pass is off, so `--refute off` keeps the run record byte-identical to one
    /// from before the counter-check existed.
    #[serde(default, skip_serializing_if = "RefutationSummary::is_off")]
    pub refutation: RefutationSummary,
    /// The test-writing pass of `--verify-with-tests`, when it ran on the union.
    #[serde(default, skip_serializing_if = "super::VerificationSummary::is_off")]
    pub verification: super::VerificationSummary,
    /// The damage classification of `--damage-category`, when it ran on the union.
    #[serde(default, skip_serializing_if = "super::DamageSummary::is_off")]
    pub damage: super::DamageSummary,
    /// Every model call of all runs, the dedup, the counter-check and the
    /// verification summed.
    #[serde(default)]
    pub usage_total: UsageTotals,
    /// SHA-256 over the union findings and the effective policy: the identity of
    /// the reviewed input, so two aggregates can be compared without diffing
    /// every finding by hand.
    pub input_fingerprint: String,
    /// Environment of the first completed run. Every run shares it, and the
    /// individual run reports are listed below.
    #[serde(flatten)]
    pub environment: RunEnvironment,
    pub run_reports: Vec<RunSummary>,
}

pub struct MultiReviewOutcome {
    pub report: ScoredReport,
    pub union: ReviewInput,
    pub runs: Vec<ReviewOutcome>,
    /// The run number (1-based, as in `run-{n}` and `run_reports`) of each
    /// entry of `runs`. A failed run has no outcome, so the position in `runs`
    /// is not the run number once a run has failed.
    pub run_numbers: Vec<usize>,
    pub run: MultiRunReport,
}

pub struct MultiReviewer<'a> {
    provider: &'a dyn ReviewProvider,
    dedup_provider: Option<&'a dyn ReviewProvider>,
    refute_provider: Option<&'a dyn ReviewProvider>,
    verify_provider: Option<&'a dyn ReviewProvider>,
    damage_provider: Option<&'a dyn ReviewProvider>,
}

impl<'a> MultiReviewer<'a> {
    pub fn new(provider: &'a dyn ReviewProvider) -> Self {
        Self {
            provider,
            dedup_provider: None,
            refute_provider: None,
            verify_provider: None,
            damage_provider: None,
        }
    }

    /// Use a different model for `--damage-category` than for the review.
    pub fn with_damage_provider(mut self, provider: &'a dyn ReviewProvider) -> Self {
        self.damage_provider = Some(provider);
        self
    }

    /// Use a different model for the dedup adjudication than for the review.
    pub fn with_dedup_provider(mut self, provider: &'a dyn ReviewProvider) -> Self {
        self.dedup_provider = Some(provider);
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

    pub async fn run(&self, options: &MultiReviewOptions) -> Result<MultiReviewOutcome> {
        self.run_with(options).await
    }

    /// The union without a rule file. The exploration's entry point on the
    /// shared driver; a review differs only by the rules it attaches.
    pub async fn run_unscored(
        &self,
        kernel: &crate::review::KernelOptions,
        dedup: &DedupOptions,
        runs: usize,
    ) -> Result<MultiReviewOutcome> {
        let options = MultiReviewOptions {
            review: kernel.without_gate(),
            runs,
            dedup: dedup.clone(),
            agreement: AgreementRule::default(),
        };
        self.run_with(&options).await
    }

    async fn run_with(&self, options: &MultiReviewOptions) -> Result<MultiReviewOutcome> {
        let started = Instant::now();
        let output = options.review.output_dir.clone();
        std::fs::create_dir_all(&output)
            .with_context(|| format!("create output directory {}", output.display()))?;
        clean_stale(&output)?;

        let runs = options.runs.max(1);
        let mut outcomes: Vec<ReviewOutcome> = Vec::new();
        let mut run_numbers: Vec<usize> = Vec::new();
        let mut summaries: Vec<RunSummary> = Vec::new();
        let mut failures: Vec<(usize, String)> = Vec::new();

        for index in 1..=runs {
            let run_dir = output.join(format!("run-{index}"));
            let mut run_options = options.review.clone();
            run_options.output_dir = run_dir.clone();
            // The counter-check runs once, on the union, after the agreement
            // gate. An inner run must not run it too: its verdicts are not the
            // ones the gate reads, and the union pass would redo the whole check
            // (the caches are keyed per output directory, so nothing is reused).
            run_options.refute.mode = super::refute::RefuteMode::Off;
            // The same for the tests: they run once, on the union.
            run_options.verify.enabled = false;
            // And the damage classification: once, on the union.
            run_options.damage.enabled = false;
            write_progress(
                options,
                &output,
                "running",
                summaries.iter().map(|summary| summary.findings).sum(),
                None,
                started,
            )?;
            eprintln!("errwise: run {index}/{runs} started");
            let run = Reviewer::new(self.provider).run_with(&run_options).await;
            match run {
                Ok(outcome) => {
                    summaries.push(RunSummary {
                        index,
                        directory: format!("run-{index}"),
                        status: outcome.run.status.clone(),
                        findings: outcome.report.findings.len(),
                        blocking: outcome.run.blocking,
                        exit_code: outcome.run.exit_code,
                        duration_ms: outcome.run.duration_ms,
                        protocol_retries: outcome.run.protocol_retries,
                        repair_attempts: outcome.run.repair_attempts,
                        model: outcome.run.model.clone(),
                        usage_total: outcome.run.usage_total.clone(),
                        error: None,
                    });
                    eprintln!(
                        "errwise: run {index}/{runs} complete: {} finding(s)",
                        outcome.report.findings.len()
                    );
                    outcomes.push(outcome);
                    run_numbers.push(index);
                }
                Err(error) => {
                    let message = format!("{error:#}");
                    eprintln!("errwise: run {index}/{runs} failed: {message}");
                    summaries.push(RunSummary {
                        index,
                        directory: format!("run-{index}"),
                        status: "error".into(),
                        findings: 0,
                        blocking: false,
                        exit_code: 2,
                        duration_ms: 0,
                        protocol_retries: 0,
                        repair_attempts: 0,
                        model: String::new(),
                        usage_total: UsageTotals::of(billed_usage(&error)),
                        error: Some(message.clone()),
                    });
                    failures.push((index, message));
                }
            }
        }

        if outcomes.is_empty() {
            let detail = failures
                .iter()
                .map(|(index, message)| format!("run {index}: {message}"))
                .collect::<Vec<_>>()
                .join("; ");
            write_json(
                &output.join("error.json"),
                &json!({
                    "status": "error",
                    "stage": "multi_run",
                    "message": format!("all {runs} run(s) failed: {detail}"),
                    "runs_failed": failures.len(),
                    "usage_total": sum_runs(&summaries),
                }),
            )?;
            write_progress(
                options,
                &output,
                "error",
                0,
                Some(format!("all {runs} run(s) failed")),
                started,
            )?;
            anyhow::bail!("all {runs} run(s) failed: {detail}");
        }

        let profile = options.review.scope.unwrap_or_default().profile();
        let runs_total = outcomes.len();
        let (union_input, dedup_report, run_runs, agreement_runs) = build_union(
            self.dedup_provider,
            self.provider,
            options,
            &outcomes,
            &run_numbers,
            runs_total,
            &output,
        )
        .await?;

        let mut report = ScoredReport::unscored(&union_input.findings);
        let baseline_diff = match &options.review.baseline_path {
            Some(path) if path.is_file() => {
                Some(crate::baseline::Baseline::load(path)?.apply(&mut report))
            }
            Some(path) => {
                // As in a single run: every finding is new, and the baseline
                // diff says so rather than being left out.
                eprintln!(
                    "errwise: warning: baseline {} does not exist; all findings are new",
                    path.display()
                );
                let empty = crate::baseline::Baseline {
                    version: 1,
                    entries: Vec::new(),
                };
                Some(empty.apply(&mut report))
            }
            None => None,
        };
        // `--dedup off` keeps every run's observations apart, so there is no
        // cluster that could confirm a finding across runs. The gate is
        // disabled there rather than turning every finding into a hint.
        let gate_enabled = options.dedup.mode != DedupMode::Off;
        // The counter-check runs on the union, once, and only on the findings
        // that would block. It runs after the agreement gate, so a finding
        // without a quorum is not a candidate. It needs a source and the
        // readable file set of the review, which the individual runs did not
        // keep.
        let workspace = Workspace::discover(&options.review.repo)?;
        let include = build_globs(&options.review.include)?;
        let exclude = build_globs(&options.review.exclude)?;
        let files: Vec<String> = workspace
            .files()?
            .into_iter()
            .filter(|path| include.is_match(path) && !exclude.is_match(path))
            .collect();
        // The rules route the union by the rule of the merged finding: the
        // one most of its runs named, and the one its message was written
        // under. A run that filed the same lines under another rule does not
        // decide the gate of a finding it did not describe.
        if let Some(rules) = &options.review.rules {
            for finding in &mut report.findings {
                finding.gate = Some(rules.gate_for(finding.rule_id.as_deref(), &finding.path));
            }
        }
        if gate_enabled {
            // After the baseline and the gate, so `advisory` sees the final
            // blocking decision: a finding the baseline or the rules already
            // exclude never blocks for a quorum reason.
            annotate_agreement(
                &mut report,
                &agreement_runs,
                runs_total,
                options.agreement,
                options.review.baseline_aware,
            );
        } else {
            eprintln!(
                "errwise: agreement gate disabled: --dedup off keeps every run's findings separate"
            );
        }
        let first = &outcomes[0].run;
        let revision = revision_hash(
            &first.mode,
            first.base.as_deref(),
            first.head.as_deref(),
            first.environment.repo_head.as_deref(),
            first.environment.repo_tree.as_deref(),
        );
        let refutation = refute_findings(
            &mut report,
            &options.review.refute,
            &profile,
            workspace.root(),
            &files,
            &revision,
            options.review.baseline_aware,
            self.refute_provider.unwrap_or(self.provider),
            &output,
        )
        .await?;
        let damage = super::damage::classify_findings(
            &mut report,
            &options.review.damage,
            workspace.root(),
            &files,
            &revision,
            self.damage_provider.unwrap_or(self.provider),
            &output,
        )
        .await?;
        let verification = super::verify::verify_findings(
            &mut report,
            &options.review.verify,
            workspace.root(),
            self.verify_provider.unwrap_or(self.provider),
            &output,
        )
        .await?;
        let blocking = report.blocks(options.review.baseline_aware);
        let runs_failed = failures.len();
        // A run some of whose units failed still counts as completed — its
        // findings are kept — but it is a technical failure all the same.
        let runs_partial = outcomes
            .iter()
            .filter(|outcome| outcome.run.exit_code == crate::EXIT_ERROR)
            .count();
        // A run that failed, or a counter-check that returned no verdict, is a
        // technical failure: exit 2 so neither can hide behind a clean pass. The
        // findings are still written; only the exit code says "look here".
        if runs_failed > 0 {
            eprintln!("errwise: error: {runs_failed} of {runs} run(s) failed; exiting 2");
        }
        if runs_partial > 0 {
            eprintln!(
                "errwise: error: {runs_partial} of {runs} run(s) completed only partly; exiting 2"
            );
        }
        if refutation.errors > 0 {
            eprintln!(
                "errwise: error: {} counter-check(s) returned no verdict; exiting 2",
                refutation.errors
            );
        }
        if damage.errors > 0 {
            eprintln!(
                "errwise: error: {} damage classification(s) returned no category; exiting 2",
                damage.errors
            );
        }
        let exit_code =
            if runs_failed > 0 || runs_partial > 0 || refutation.errors > 0 || damage.errors > 0 {
                crate::EXIT_ERROR
            } else if blocking {
                1
            } else {
                0
            };
        let agreement = AgreementSummary {
            rule: if gate_enabled {
                options.agreement.name().into()
            } else {
                "disabled".into()
            },
            threshold: options.agreement.threshold(),
            runs_requested: runs,
            runs_completed: runs_total,
            runs_failed,
            required: options.agreement.required(runs_total),
            blocking: report
                .findings
                .iter()
                .filter(|finding| finding.blocks(options.review.baseline_aware))
                .count(),
            advisory: report
                .findings
                .iter()
                .filter(|finding| finding.agreement.is_some_and(|a| a.advisory))
                .count(),
            reason: (!gate_enabled).then(|| {
                "--dedup off keeps every run's findings separate, so no finding can be confirmed by agreement"
                    .into()
            }),
            warning: (runs_failed > 0).then(|| {
                format!(
                    "{runs_failed} of {runs} run(s) failed; the quorum rests on the {runs_total} completed run(s), so a failure lowers the bar"
                )
            }),
        };

        let mut usage_total = sum_runs(&summaries);
        usage_total.add(&UsageTotals::of(
            dedup_report
                .usage
                .iter()
                .chain(&refutation.usage)
                .chain(&damage.usage)
                .chain(&verification.usage),
        ));
        let environment = outcomes[0].run.environment.clone();
        // The union fingerprint carries the same domain tag as the runs it was
        // merged from, so a union and a single run over the same findings are
        // never mistaken for one and the same input.
        let input_fingerprint = super::fingerprint_input_tagged_for(
            &union_input,
            "errwise-agentic-input-v3",
            profile.schema,
        )?;
        let run = MultiRunReport {
            tool: "errwise".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            status: "ok".into(),
            mode: outcomes[0].run.mode.clone(),
            runs_requested: runs,
            runs_completed: runs_total,
            runs_failed: failures.len(),
            runs_blocking: summaries.iter().filter(|summary| summary.blocking).count(),
            findings_union: report.findings.len(),
            findings_total_across_runs: summaries.iter().map(|summary| summary.findings).sum(),
            findings_per_run: summaries.iter().map(|summary| summary.findings).collect(),
            blocking,
            categories: CategoryCounts::of(&report.findings, options.review.baseline_aware),
            exit_code,
            duration_ms: started.elapsed().as_millis(),
            dedup: dedup_report,
            agreement,
            refutation,
            verification,
            damage,
            usage_total,
            input_fingerprint,
            environment,
            run_reports: summaries,
        };

        write_union_artifacts(
            &output,
            &union_input,
            &report,
            &run,
            baseline_diff.as_ref(),
            &run_runs,
            options.review.artefacts,
            options.review.baseline_aware,
        )?;
        write_json(
            &output.join("runs.json"),
            &json!({ "runs": run.run_reports }),
        )?;
        write_progress(options, &output, "ok", report.findings.len(), None, started)?;

        Ok(MultiReviewOutcome {
            report,
            union: union_input,
            runs: outcomes,
            run_numbers,
            run,
        })
    }
}

fn sum_runs(summaries: &[RunSummary]) -> UsageTotals {
    let mut totals = UsageTotals::default();
    for summary in summaries {
        totals.add(&summary.usage_total);
    }
    totals
}

/// Merge the findings of every completed run into one union, deduplicated
/// according to `options.dedup`. Returns the union, the dedup report, the
/// run index set of every merged finding (cluster membership), and the run
/// index set the agreement gate sees (which also links pairs the
/// adjudicator called `unsure`).
pub(crate) async fn build_union(
    dedup_provider: Option<&dyn ReviewProvider>,
    provider: &dyn ReviewProvider,
    options: &MultiReviewOptions,
    outcomes: &[ReviewOutcome],
    run_numbers: &[usize],
    runs_total: usize,
    output: &Path,
) -> Result<(
    ReviewInput,
    DedupReport,
    BTreeMap<String, BTreeSet<usize>>,
    BTreeMap<String, BTreeSet<usize>>,
)> {
    let mut entries: Vec<UnionEntry> = Vec::new();
    for (offset, outcome) in outcomes.iter().enumerate() {
        // The run's own number, not its position among the runs that
        // completed: with run 1 failed, the first outcome is run 2.
        let run = run_numbers.get(offset).copied().unwrap_or(offset + 1);
        for finding in &outcome.raw.findings {
            entries.push(UnionEntry {
                finding: finding.clone(),
                runs: BTreeSet::from([run]),
            });
        }
    }
    sort_entries(&mut entries);

    let exact = exact_clusters(&entries);
    let (clusters, agreement_clusters, report) = match options.dedup.mode {
        DedupMode::Off => (
            entries.iter().map(|_| None).collect::<Vec<_>>(),
            entries.iter().map(|_| None).collect::<Vec<_>>(),
            DedupReport::disabled(DedupMode::Off),
        ),
        DedupMode::Exact => (
            exact.clone(),
            exact,
            DedupReport::disabled(DedupMode::Exact),
        ),
        DedupMode::Llm => {
            adjudicate(dedup_provider, provider, options, &entries, &exact, output).await
        }
    };

    let runs_seen = merged_runs(&entries, &clusters);
    // The agreement gate also counts a pair the adjudicator called `unsure`
    // as "both runs saw this defect", without merging the findings: an
    // unsure merge would hide one, a missed agreement would hide a block.
    // `--dedup off` has no adjudication, so the gate is disabled there and
    // this map stays empty.
    let agreement_seen = if options.dedup.mode == DedupMode::Off {
        BTreeMap::new()
    } else {
        agreement_runs(&entries, &clusters, &agreement_clusters)
    };
    let mut merged = merge_clusters(&entries, &clusters);
    merged.sort_by(|a, b| {
        (&a.path, a.line_start, a.line_end, a.pattern_id).cmp(&(
            &b.path,
            b.line_start,
            b.line_end,
            b.pattern_id,
        ))
    });

    let mut report = report;
    report.merged_away = entries.len().saturating_sub(merged.len());
    report.clusters = merged.len();
    let _ = runs_total;
    write_json(&output.join("dedup-report.json"), &report)?;
    Ok((
        ReviewInput { findings: merged },
        report,
        runs_seen,
        agreement_seen,
    ))
}

/// Adjudicate candidate pairs with the model, with an exact-key fallback.
async fn adjudicate(
    dedup_provider: Option<&dyn ReviewProvider>,
    provider: &dyn ReviewProvider,
    options: &MultiReviewOptions,
    entries: &[UnionEntry],
    exact: &[Option<usize>],
    output: &Path,
) -> (Vec<Option<usize>>, Vec<Option<usize>>, DedupReport) {
    let candidates = candidate_pairs(entries, options.dedup.window);
    let provider = dedup_provider.unwrap_or(provider);
    let mut report = DedupReport::disabled(DedupMode::Llm);
    // The settings this run used, not the defaults.
    report.window = options.dedup.window;
    report.batch = options.dedup.batch.max(1);
    report.model = provider.model().to_string();
    report.candidates = candidates.len();
    if candidates.is_empty() {
        return (exact.to_vec(), exact.to_vec(), report);
    }
    let contract = match dedup_contract() {
        Ok(contract) => contract,
        Err(error) => {
            report.status = "fallback".into();
            report.reason = Some(format!("dedup contract is unavailable: {error:#}"));
            return (exact.to_vec(), exact.to_vec(), report);
        }
    };

    let cache_path = options
        .dedup
        .cache_path
        .clone()
        .unwrap_or_else(|| output.join("dedup-cache.jsonl"));
    let mut cache = load_cache(&cache_path);

    let mut audit: Vec<Value> = Vec::new();
    let mut edges: Vec<(usize, usize)> = Vec::new();
    // `same` or `unsure`: the gate's view of which runs saw the same defect.
    let mut agreement_edges: Vec<(usize, usize)> = Vec::new();
    let batch_size = options.dedup.batch.max(1);
    for (batch_index, chunk) in candidates.chunks(batch_size).enumerate() {
        let mut pending: Vec<(usize, usize)> = Vec::new();
        for (i, j) in chunk {
            let key = pair_cache_key(&entries[*i].finding, &entries[*j].finding);
            match cache.get(&key) {
                Some(hit) => {
                    report.cache_hits += 1;
                    match hit.verdict.as_str() {
                        "same" => {
                            edges.push((*i, *j));
                            agreement_edges.push((*i, *j));
                        }
                        "unsure" => agreement_edges.push((*i, *j)),
                        _ => {}
                    }
                    audit.push(audit_line(
                        entries,
                        *i,
                        *j,
                        &hit.verdict,
                        hit.reason.clone(),
                        &report.model,
                        &report.prompt_sha256,
                        &report.schema_sha256,
                        batch_index,
                        "cache",
                    ));
                }
                None => pending.push((*i, *j)),
            }
        }
        if pending.is_empty() {
            continue;
        }
        report.batches += 1;
        let mut calls = 0usize;
        let mut batch_usage: Vec<Value> = Vec::new();
        match call_adjudication(
            provider,
            &contract,
            entries,
            &pending,
            &mut calls,
            &mut batch_usage,
        )
        .await
        {
            Ok(verdicts) => {
                report.calls += calls;
                report.usage.extend(batch_usage);
                for ((i, j), (verdict, reason)) in pending.iter().zip(verdicts) {
                    let key = pair_cache_key(&entries[*i].finding, &entries[*j].finding);
                    cache.insert(
                        key,
                        CacheEntry {
                            verdict: verdict.clone(),
                            reason: reason.clone(),
                        },
                    );
                    match verdict.as_str() {
                        "same" => {
                            edges.push((*i, *j));
                            agreement_edges.push((*i, *j));
                        }
                        "unsure" => agreement_edges.push((*i, *j)),
                        _ => {}
                    }
                    audit.push(audit_line(
                        entries,
                        *i,
                        *j,
                        &verdict,
                        reason,
                        &report.model,
                        &report.prompt_sha256,
                        &report.schema_sha256,
                        batch_index,
                        "llm",
                    ));
                }
            }
            Err(error) => {
                report.status = "fallback".into();
                // The rejected attempts were billed too: a repair that never
                // arrived still consumed tokens, so both the count and the
                // usage of this batch stay in the report.
                report.calls += calls;
                report.usage.extend(batch_usage);
                report.reason = Some(format!(
                    "adjudication failed, fell back to exact keys: {error:#}"
                ));
                eprintln!("errwise: dedup fell back to exact keys: {error:#}");
                // The batches answered before this one were paid for: their
                // verdicts are kept for the next review, and audited.
                record_persist(&mut report, save_cache(&cache_path, &cache));
                record_persist(&mut report, write_audit(output, &audit, entries, exact));
                return (exact.to_vec(), exact.to_vec(), report);
            }
        }
    }

    for line in &audit {
        match line["verdict"].as_str().unwrap_or_default() {
            "same" => report.same += 1,
            "different" => report.different += 1,
            _ => report.unsure += 1,
        }
    }
    record_persist(&mut report, save_cache(&cache_path, &cache));

    // Union-find over the `same` edges. `unsure` is deliberately not a
    // merge edge: a wrong merge hides a finding, a missed merge only adds
    // one. The gate, however, does count an `unsure` pair: two runs that
    // probably saw the same defect is exactly the agreement it measures.
    let clusters = components(entries.len(), &edges);
    let agreement_clusters = components(entries.len(), &agreement_edges);
    record_persist(&mut report, write_audit(output, &audit, entries, &clusters));
    (clusters, agreement_clusters, report)
}

/// A dedup verdict that cannot be saved does not change the merge, so the run
/// goes on — but the failure is warned about and kept in the report rather than
/// dropped.
fn record_persist(report: &mut DedupReport, result: Result<()>) {
    if let Err(error) = result {
        eprintln!("errwise: warning: dedup could not save its record: {error:#}");
        report.persist_errors.push(format!("{error:#}"));
    }
}

/// One adjudication: Thegan's loop, one round, and one more for a refused
/// submission. There is no inspection tool — the prompt carries the
/// findings — so the model's only move is the verdict tool.
async fn call_adjudication(
    provider: &dyn ReviewProvider,
    contract: &ToolContract,
    entries: &[UnionEntry],
    pairs: &[(usize, usize)],
    calls: &mut usize,
    usage: &mut Vec<Value>,
) -> Result<Vec<(String, String)>> {
    let prompt = adjudication_prompt(entries, pairs);
    let spec = json!({
        "type": "function",
        "function": {
            "name": contract.tool_name,
            "description": contract.description,
            "parameters": contract.parameters.clone(),
        }
    });
    let submit: super::agent::Submit = {
        let expected = pairs.to_vec();
        std::sync::Arc::new(move |args: &Value| match parse_verdicts(args, &expected) {
            Ok(_) => Ok(
                "accepted: the verdicts are recorded. Reply with one short line and stop."
                    .to_string(),
            ),
            Err(error) => Err(format!(
                "rejected: {error}. Return one verdict for every pair id, using the exact \
                 ids above."
            )),
        })
    };
    let turn = super::agent::run_turn(super::agent::TurnRequest {
        provider,
        system_prompt: contract.system_prompt,
        user_prompt: &prompt,
        root: None,
        files: None,
        tool_name: contract.tool_name,
        spec,
        submit,
        max_steps: 2,
        require_inspection: false,
        trace: None,
        extra_tools: Vec::new(),
    })
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))?;

    // Record the usage before inspecting the payload: a billed call whose
    // answer is rejected still costs money.
    *calls += turn
        .usage
        .first()
        .and_then(|usage| usage["calls"].as_u64())
        .unwrap_or(1) as usize;
    usage.extend(turn.usage.iter().cloned());

    match turn.accepted {
        Some(payload) => {
            parse_verdicts(&payload, pairs).map_err(|error| anyhow::anyhow!("{error}"))
        }
        None => Err(anyhow::anyhow!(
            "{}",
            turn.error
                .unwrap_or_else(|| "the model never submitted verdicts".to_string())
        )),
    }
}

struct UnionEntry {
    finding: Finding,
    runs: BTreeSet<usize>,
}

fn sort_entries(entries: &mut [UnionEntry]) {
    entries.sort_by(|a, b| {
        (
            &a.finding.path,
            a.finding.line_start,
            a.finding.line_end,
            a.finding.pattern_id,
        )
            .cmp(&(
                &b.finding.path,
                b.finding.line_start,
                b.finding.line_end,
                b.finding.pattern_id,
            ))
    });
}

/// Findings sharing a path and (overlapping or near) line ranges.
fn candidate_pairs(entries: &[UnionEntry], window: usize) -> Vec<(usize, usize)> {
    let mut by_path: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, entry) in entries.iter().enumerate() {
        by_path
            .entry(entry.finding.path.as_str())
            .or_default()
            .push(index);
    }
    let mut pairs = Vec::new();
    for indexes in by_path.values() {
        for (position, i) in indexes.iter().enumerate() {
            for j in indexes.iter().skip(position + 1) {
                let a = &entries[*i].finding;
                let b = &entries[*j].finding;
                // A shared legacy pattern still pairs findings across the
                // file; findings without one (every new finding) are paired by
                // the window alone.
                let same_pattern = a.pattern_id.is_some() && a.pattern_id == b.pattern_id;
                if same_pattern || ranges_within(a, b, window) {
                    pairs.push((*i, *j));
                }
            }
        }
    }
    pairs
}

/// `true` when the two ranges overlap or are at most `window` lines apart.
fn ranges_within(a: &Finding, b: &Finding, window: usize) -> bool {
    let gap = if a.line_end < b.line_start {
        b.line_start - a.line_end
    } else {
        a.line_start.saturating_sub(b.line_end)
    };
    gap <= window
}

/// Merge only findings with an identical fingerprint.
fn exact_clusters(entries: &[UnionEntry]) -> Vec<Option<usize>> {
    let mut first: BTreeMap<String, usize> = BTreeMap::new();
    let mut clusters = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let fingerprint = entry.finding.fingerprint();
        let root = *first.entry(fingerprint).or_insert(index);
        clusters.push((root != index).then_some(root));
    }
    clusters
}

/// Union-find over the accepted `same` edges.
fn components(len: usize, edges: &[(usize, usize)]) -> Vec<Option<usize>> {
    let mut parent: Vec<usize> = (0..len).collect();
    fn find(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    for (i, j) in edges {
        let (ri, rj) = (find(&mut parent, *i), find(&mut parent, *j));
        if ri != rj {
            parent[ri.max(rj)] = ri.min(rj);
        }
    }
    (0..len)
        .map(|index| {
            let root = find(&mut parent, index);
            (root != index).then_some(root)
        })
        .collect()
}

/// Turn the cluster assignment into merged findings.
fn merge_clusters(entries: &[UnionEntry], clusters: &[Option<usize>]) -> Vec<Finding> {
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (index, cluster) in clusters.iter().enumerate() {
        groups
            .entry(cluster.unwrap_or(index))
            .or_default()
            .push(index);
    }
    let mut merged = Vec::new();
    for members in groups.values() {
        if members.len() == 1 {
            merged.push(entries[members[0]].finding.clone());
        } else {
            merged.push(merge_group(entries, members));
        }
    }
    merged
}

fn merge_group(entries: &[UnionEntry], members: &[usize]) -> Finding {
    // Deterministic order: by anchor, so the representative never depends on the
    // order in which the runs happened to finish.
    let mut ordered = members.to_vec();
    ordered.sort_by(|a, b| {
        let (a, b) = (&entries[*a].finding, &entries[*b].finding);
        (a.line_start, a.line_end, a.pattern_id).cmp(&(b.line_start, b.line_end, b.pattern_id))
    });

    // Line range: the most frequently reported exact range, tie to the smallest.
    let mut range_counts: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for index in &ordered {
        let finding = &entries[*index].finding;
        *range_counts
            .entry((finding.line_start, finding.line_end))
            .or_default() += 1;
    }
    let (line_start, line_end) = range_counts
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
        .map(|(range, _)| *range)
        .unwrap_or_else(|| {
            let finding = &entries[ordered[0]].finding;
            (finding.line_start, finding.line_end)
        });

    // Legacy pattern: the most frequent among the runs that still carry one,
    // tied to the lowest id. A run no longer submits a pattern, so a union
    // usually has none.
    let mut pattern_counts: BTreeMap<crate::model::PatternId, usize> = BTreeMap::new();
    for index in &ordered {
        if let Some(pattern) = entries[*index].finding.pattern_id {
            *pattern_counts.entry(pattern).or_default() += 1;
        }
    }
    let pattern_id = pattern_counts
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
        .map(|(pattern, _)| *pattern);

    let rule_id = merge_rule_id(&ordered, entries, &entries[ordered[0]].finding);
    // The text of the merged finding comes only from members that named its
    // rule, or none: the message, the evidence and the rule that gates must
    // describe the same report. A member that filed the site under another
    // rule may have seen another defect on the same lines.
    let agreeing: Vec<usize> = ordered
        .iter()
        .copied()
        .filter(|index| {
            let claimed = entries[*index].finding.rule_id.as_deref();
            claimed.is_none() || claimed == rule_id.as_deref()
        })
        .collect();
    let speaking = if agreeing.is_empty() {
        ordered.clone()
    } else {
        agreeing
    };
    // The first member that named the rule speaks for the finding; without a
    // rule, the first member.
    let representative = speaking
        .iter()
        .map(|index| &entries[*index].finding)
        .find(|finding| finding.rule_id.is_some() && finding.rule_id == rule_id)
        .unwrap_or(&entries[speaking[0]].finding);
    Finding {
        pattern_id,
        rule_id,
        path: representative.path.clone(),
        line_start,
        line_end,
        evidence: merge_evidence(&speaking, entries),
        message: representative.message.clone(),
        suggestion: representative.suggestion.clone().or_else(|| {
            speaking
                .iter()
                .find_map(|index| entries[*index].finding.suggestion.clone())
        }),
        confidence: ordered
            .iter()
            .map(|index| entries[*index].finding.confidence)
            .fold(f64::MIN, f64::max),
    }
}

/// Majority vote over the members' rule ids.
///
/// A merged finding is an instance of the rule most of its members named. A
/// member that named no rule does not vote, and a tie falls back to the
/// representative: the merged finding must not claim a rule its members did not.
fn merge_rule_id(
    ordered: &[usize],
    entries: &[UnionEntry],
    representative: &Finding,
) -> Option<String> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for index in ordered {
        if let Some(id) = entries[*index].finding.rule_id.as_deref() {
            *counts.entry(id).or_default() += 1;
        }
    }
    counts
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
        .map(|(id, _)| (*id).to_string())
        .or_else(|| representative.rule_id.clone())
}

/// Union of the evidence, deduplicated and ordered.
fn merge_evidence(ordered: &[usize], entries: &[UnionEntry]) -> Vec<Evidence> {
    let mut seen: BTreeSet<(String, usize, String)> = BTreeSet::new();
    let mut evidence = Vec::new();
    for index in ordered {
        for item in &entries[*index].finding.evidence {
            let key = (item.path.clone(), item.line, item.quote.clone());
            if seen.insert(key) {
                evidence.push(item.clone());
            }
        }
    }
    evidence.sort_by(|a, b| (&a.path, a.line, &a.quote).cmp(&(&b.path, b.line, &b.quote)));
    evidence
}

/// The key the run sets of a merged finding are stored under: its lines, its
/// rule and its message. Two findings the dedup kept apart can sit on the same
/// lines; keyed by the lines alone they would share their runs and count each
/// other's runs as agreement.
pub(crate) fn union_key(fingerprint: &str, rule_id: Option<&str>, message: &str) -> String {
    format!("{fingerprint}\u{0}{}\u{0}{message}", rule_id.unwrap_or(""))
}

fn merged_key(finding: &Finding) -> String {
    union_key(
        &finding.fingerprint(),
        finding.rule_id.as_deref(),
        &finding.message,
    )
}

fn scored_key(finding: &ScoredFinding) -> String {
    union_key(
        &finding.fingerprint,
        finding.rule_id.as_deref(),
        &finding.message,
    )
}

/// Runs that reported each merged finding, keyed by [`union_key`].
///
/// Keyed by the merged anchor, not by the cluster root: the union findings are
/// sorted before they are written, so a positional lookup would only line up by
/// accident.
fn merged_runs(
    entries: &[UnionEntry],
    clusters: &[Option<usize>],
) -> BTreeMap<String, BTreeSet<usize>> {
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (index, cluster) in clusters.iter().enumerate() {
        groups
            .entry(cluster.unwrap_or(index))
            .or_default()
            .push(index);
    }
    let mut result: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for members in groups.values() {
        let mut runs = BTreeSet::new();
        for index in members {
            runs.extend(entries[*index].runs.iter().copied());
        }
        let merged = if members.len() == 1 {
            entries[members[0]].finding.clone()
        } else {
            merge_group(entries, members)
        };
        // Two identical findings from different runs can land in different
        // clusters when dedup is off. They share the key, so the run sets are
        // unioned rather than overwritten.
        result.entry(merged_key(&merged)).or_default().extend(runs);
    }
    result
}

/// Runs the agreement gate counts for each merged finding.
///
/// Like [`merged_runs`], keyed by the merged fingerprint, but the runs are
/// gathered per agreement cluster: two findings the adjudicator called `unsure`
/// stay separate in the union while sharing the runs that saw either of them.
fn agreement_runs(
    entries: &[UnionEntry],
    clusters: &[Option<usize>],
    agreement_clusters: &[Option<usize>],
) -> BTreeMap<String, BTreeSet<usize>> {
    let mut by_agreement: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for (index, agreement) in agreement_clusters.iter().enumerate() {
        by_agreement
            .entry(agreement.unwrap_or(index))
            .or_default()
            .extend(entries[index].runs.iter().copied());
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (index, cluster) in clusters.iter().enumerate() {
        groups
            .entry(cluster.unwrap_or(index))
            .or_default()
            .push(index);
    }
    let mut result: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for members in groups.values() {
        let merged = if members.len() == 1 {
            entries[members[0]].finding.clone()
        } else {
            merge_group(entries, members)
        };
        // A `same` cluster is a refinement of an agreement cluster, so any
        // member names the same agreement root.
        let root = agreement_clusters[members[0]].unwrap_or(members[0]);
        let runs = by_agreement.get(&root).cloned().unwrap_or_default();
        result.entry(merged_key(&merged)).or_default().extend(runs);
    }
    result
}

/// Attach the run-agreement record to every scored finding. The union findings
/// and the scored findings share lines, rule and message, so the lookup is
/// exact.
fn annotate_agreement(
    report: &mut ScoredReport,
    runs_seen: &BTreeMap<String, BTreeSet<usize>>,
    runs_total: usize,
    rule: AgreementRule,
    baseline_aware: bool,
) {
    let required = rule.required(runs_total);
    for finding in &mut report.findings {
        let seen = runs_seen.get(&scored_key(finding)).map_or(0, BTreeSet::len);
        let quorum = seen >= required;
        // A finding the baseline already excludes cannot block; the baseline,
        // not the quorum, is why it is reported without blocking, so it is not
        // a quorum hint either.
        let baseline_blocks = !baseline_aware
            || matches!(
                finding.baseline_status,
                BaselineStatus::New | BaselineStatus::Changed
            );
        finding.agreement = Some(Agreement {
            runs_seen: seen,
            runs_total,
            required,
            quorum,
            // Missing the quorum keeps the finding from blocking whatever its
            // damage, and the reader has to be told.
            advisory: baseline_blocks && !quorum,
        });
    }
}

/// Runs that reported each merged finding, keyed by the cluster root. Used for
/// the audit trail, where the root is the stable identity.
fn run_indexes(
    entries: &[UnionEntry],
    clusters: &[Option<usize>],
) -> BTreeMap<usize, BTreeSet<usize>> {
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (index, cluster) in clusters.iter().enumerate() {
        groups
            .entry(cluster.unwrap_or(index))
            .or_default()
            .push(index);
    }
    let mut result = BTreeMap::new();
    for (root, members) in groups {
        let mut runs = BTreeSet::new();
        for index in members {
            runs.extend(entries[index].runs.iter().copied());
        }
        result.insert(root, runs);
    }
    result
}

fn adjudication_prompt(entries: &[UnionEntry], pairs: &[(usize, usize)]) -> String {
    let mut prompt = String::from(
        "Decide for each pair whether the two findings describe the same defect. \
         Report exactly one verdict per pair id.\n",
    );
    for (number, (i, j)) in pairs.iter().enumerate() {
        let a = &entries[*i].finding;
        let b = &entries[*j].finding;
        prompt.push_str(&format!(
            "\nPair {}\n  A: {} pattern {} lines {}-{}\n     message: {}\n{}\n  B: {} pattern {} lines {}-{}\n     message: {}\n{}\n",
            pair_id(number),
            a.path,
            a.pattern_id.map(|p| p.as_str()).unwrap_or("-"),
            a.line_start,
            a.line_end,
            a.message,
            evidence_lines(a),
            b.path,
            b.pattern_id.map(|p| p.as_str()).unwrap_or("-"),
            b.line_start,
            b.line_end,
            b.message,
            evidence_lines(b),
        ));
    }
    prompt
}

fn evidence_lines(finding: &Finding) -> String {
    finding
        .evidence
        .iter()
        .take(2)
        .map(|item| {
            format!(
                "     evidence: {}:{} {:?}\n",
                item.path, item.line, item.quote
            )
        })
        .collect()
}

fn pair_id(number: usize) -> String {
    format!("p{number:03}")
}

fn parse_verdicts(payload: &Value, pairs: &[(usize, usize)]) -> Result<Vec<(String, String)>> {
    let errors = dedup_schema_errors(payload)?;
    if !errors.is_empty() {
        anyhow::bail!("verdicts do not match the schema: {}", errors.join("; "));
    }
    let list = payload
        .get("verdicts")
        .and_then(Value::as_array)
        .context("verdicts is not an array")?;
    let mut by_id: BTreeMap<String, (String, String)> = BTreeMap::new();
    for entry in list {
        let id = entry
            .get("pair_id")
            .and_then(Value::as_str)
            .context("verdict has no pair_id")?;
        let verdict = entry
            .get("verdict")
            .and_then(Value::as_str)
            .context("verdict has no verdict")?;
        let reason = entry
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        // Exactly one verdict per pair: a second one, agreeing or not, is a
        // malformed answer that goes back for repair.
        if by_id
            .insert(id.to_string(), (verdict.to_string(), reason))
            .is_some()
        {
            anyhow::bail!("more than one verdict for pair {id}");
        }
    }
    let mut verdicts = Vec::with_capacity(pairs.len());
    for number in 0..pairs.len() {
        let id = pair_id(number);
        let (verdict, reason) = by_id
            .remove(&id)
            .with_context(|| format!("no verdict for pair {id}"))?;
        verdicts.push((verdict, reason));
    }
    if let Some(extra) = by_id.keys().next() {
        anyhow::bail!("verdict for unknown pair {extra}");
    }
    Ok(verdicts)
}

#[derive(Clone)]
struct CacheEntry {
    verdict: String,
    reason: String,
}

fn load_cache(path: &Path) -> BTreeMap<String, CacheEntry> {
    let mut cache = BTreeMap::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return cache;
    };
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let (Some(key), Some(verdict)) = (
            value.get("key").and_then(Value::as_str),
            value.get("verdict").and_then(Value::as_str),
        ) else {
            continue;
        };
        cache.insert(
            key.to_string(),
            CacheEntry {
                verdict: verdict.to_string(),
                reason: value
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            },
        );
    }
    cache
}

fn save_cache(path: &Path, cache: &BTreeMap<String, CacheEntry>) -> Result<()> {
    let mut out = String::new();
    for (key, entry) in cache {
        out.push_str(&serde_json::to_string(&json!({
            "key": key,
            "verdict": entry.verdict,
            "reason": entry.reason,
        }))?);
        out.push('\n');
    }
    crate::atomic::write(path, out)
}

/// Cache key for a pair: the content hash of both findings, order-independent.
fn pair_cache_key(a: &Finding, b: &Finding) -> String {
    let ha = finding_content_hash(a);
    let hb = finding_content_hash(b);
    let (first, second) = if ha <= hb { (ha, hb) } else { (hb, ha) };
    format!("{first}:{second}")
}

fn finding_content_hash(finding: &Finding) -> String {
    let mut canonical = serde_json::to_value(finding).unwrap_or(Value::Null);
    if let Some(object) = canonical.as_object_mut() {
        object.sort_keys();
    }
    crate::hash::sha256_hex(canonical.to_string().as_bytes())
}

#[allow(clippy::too_many_arguments)]
fn audit_line(
    entries: &[UnionEntry],
    i: usize,
    j: usize,
    verdict: &str,
    reason: String,
    model: &str,
    prompt_sha256: &str,
    schema_sha256: &str,
    batch: usize,
    source: &str,
) -> Value {
    let a = &entries[i].finding;
    let b = &entries[j].finding;
    json!({
        "record": "pair",
        "a": finding_content_hash(a),
        "b": finding_content_hash(b),
        "path": a.path,
        "a_lines": [a.line_start, a.line_end],
        "b_lines": [b.line_start, b.line_end],
        "a_pattern": a.pattern_id,
        "b_pattern": b.pattern_id,
        "verdict": verdict,
        "reason": reason,
        "model": model,
        "prompt_sha256": prompt_sha256,
        "schema_sha256": schema_sha256,
        "batch": batch,
        "source": source,
    })
}

fn write_audit(
    output: &Path,
    audit: &[Value],
    entries: &[UnionEntry],
    clusters: &[Option<usize>],
) -> Result<()> {
    let mut out = String::new();
    for line in audit {
        out.push_str(&serde_json::to_string(line)?);
        out.push('\n');
    }
    // The cluster assignment is the outcome of the audit: which findings were
    // merged into which representative.
    for (root, runs) in run_indexes(entries, clusters) {
        out.push_str(&serde_json::to_string(&json!({
            "record": "cluster",
            "cluster": root,
            "representative": entries[root].finding.fingerprint(),
            "runs": runs,
        }))?);
        out.push('\n');
    }
    std::fs::write(output.join("dedup.jsonl"), out)
        .with_context(|| format!("write {}/dedup.jsonl", output.display()))
}

#[allow(clippy::too_many_arguments)]
fn write_union_artifacts(
    output: &Path,
    union: &ReviewInput,
    report: &ScoredReport,
    run: &MultiRunReport,
    baseline_diff: Option<&crate::baseline::BaselineDiff>,
    runs_seen: &BTreeMap<String, BTreeSet<usize>>,
    artefacts: crate::review::ArtefactMode,
    baseline_aware: bool,
) -> Result<()> {
    write_json(&output.join("findings.raw.json"), union)?;
    write_json(&output.join("findings.union.json"), union)?;
    write_json(&output.join("findings.json"), report)?;
    write_json(&output.join("run.json"), run)?;
    let mut jsonl = String::new();
    for finding in &report.findings {
        let agreement = finding.agreement;
        let extra = json!({
            // Prefer the agreement count: it also links findings the adjudicator
            // called `unsure` without merging them.
            "runs_seen": agreement
                .map(|a| a.runs_seen)
                .or_else(|| runs_seen.get(&scored_key(finding)).map(BTreeSet::len))
                .unwrap_or(0),
            "runs_total": agreement
                .map(|a| a.runs_total)
                .unwrap_or(run.runs_completed),
            "runs_required": agreement.map(|a| a.required),
            "agreement_quorum": agreement.map(|a| a.quorum),
            "advisory": agreement.map(|a| a.advisory).unwrap_or(false),
        });
        jsonl.push_str(&serde_json::to_string(&finding_record(finding, extra))?);
        jsonl.push('\n');
    }
    std::fs::write(output.join("findings.jsonl"), jsonl)
        .with_context(|| format!("write {}/findings.jsonl", output.display()))?;
    std::fs::write(
        output.join("review.md"),
        crate::report::with_usage(
            crate::report::render_markdown(report, baseline_diff, baseline_aware),
            &run.usage_total,
        ),
    )?;
    if artefacts.writes_sarif() {
        write_json(
            &output.join("results.sarif"),
            &crate::report::sarif_with_usage(
                crate::report::render_sarif(report, baseline_aware),
                &run.usage_total,
            ),
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_progress(
    options: &MultiReviewOptions,
    output: &Path,
    status: &str,
    findings: usize,
    error: Option<String>,
    started: Instant,
) -> Result<()> {
    write_json(
        &output.join("progress.json"),
        &ProgressReport {
            status: status.into(),
            mode: "multi".into(),
            provider: "multi".into(),
            configured_model: options
                .review
                .sampling
                .provider_slug
                .clone()
                .unwrap_or_default(),
            findings,
            repair_attempts: 0,
            protocol_retries: 0,
            duration_ms: started.elapsed().as_millis(),
            error,
        },
    )
}

fn clean_stale(output: &Path) -> Result<()> {
    for name in [
        "error.json",
        "progress.json",
        "findings.raw.json",
        "findings.union.json",
        "findings.scored.json",
        "findings.reported.json",
        "findings.jsonl",
        "refutation.jsonl",
        "review.md",
        "results.sarif",
        "run.json",
        "runs.json",
        "dedup.jsonl",
        "dedup-report.json",
        "coverage.json",
        "baseline-diff.json",
    ] {
        let path = output.join(name);
        if path.is_file() {
            std::fs::remove_file(&path)
                .with_context(|| format!("remove stale {}", path.display()))?;
        }
    }
    let entries = match std::fs::read_dir(output) {
        Ok(entries) => entries,
        // Nothing has been written yet, so nothing is stale.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("list {}", output.display()));
        }
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("list {}", output.display()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy().to_string();
        if name.starts_with("run-") && entry.path().is_dir() {
            std::fs::remove_dir_all(entry.path())
                .with_context(|| format!("remove stale {}", entry.path().display()))?;
        }
    }
    Ok(())
}

impl DedupReport {
    /// The report for a run that did not adjudicate anything: dedup disabled, or
    /// exact-key merging only.
    fn disabled(mode: DedupMode) -> Self {
        let name = match mode {
            DedupMode::Off => "off",
            DedupMode::Exact => "exact",
            DedupMode::Llm => "llm",
        };
        Self {
            status: name.into(),
            requested: name.into(),
            window: DEFAULT_DEDUP_WINDOW,
            batch: DEFAULT_DEDUP_BATCH,
            candidates: 0,
            batches: 0,
            calls: 0,
            usage: Vec::new(),
            cache_hits: 0,
            same: 0,
            different: 0,
            unsure: 0,
            merged_away: 0,
            clusters: 0,
            model: String::new(),
            prompt_sha256: format!(
                "sha256:{}",
                crate::hash::sha256_hex(crate::providers::DEDUP_SYSTEM_PROMPT.as_bytes())
            ),
            schema_sha256: format!(
                "sha256:{}",
                crate::hash::sha256_hex(crate::validate::DEDUP_SCHEMA.as_bytes())
            ),
            reason: None,
            persist_errors: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PatternId;
    use crate::providers::{Completion, ProviderError};
    use crate::review::{ReviewMode, SamplingOptions};

    fn finding(pattern: PatternId, start: usize, end: usize, message: &str) -> Finding {
        Finding {
            pattern_id: Some(pattern),
            rule_id: None,
            path: "payment.py".into(),
            line_start: start,
            line_end: end,
            evidence: vec![Evidence {
                path: "payment.py".into(),
                line: end,
                quote: "pass".into(),
            }],
            message: message.into(),
            suggestion: None,
            confidence: 0.9,
        }
    }

    fn entry(finding: Finding, run: usize) -> UnionEntry {
        UnionEntry {
            finding,
            runs: BTreeSet::from([run]),
        }
    }

    #[test]
    fn candidate_pairs_need_the_same_path_and_a_near_range_or_pattern() {
        let mut entries = vec![
            entry(finding(PatternId::EH02, 17, 19, "a"), 1),
            // same file, 2 lines later, different pattern: still a candidate
            entry(finding(PatternId::EH01, 21, 22, "b"), 2),
            // same file, far away, different pattern: not a candidate
            entry(finding(PatternId::EH05, 400, 405, "c"), 3),
            // same pattern, far away: a candidate anyway
            entry(finding(PatternId::EH02, 900, 901, "d"), 4),
        ];
        let pairs = candidate_pairs(&entries, DEFAULT_DEDUP_WINDOW);
        assert!(pairs.contains(&(0, 1)));
        assert!(pairs.contains(&(0, 3)));
        assert!(!pairs.contains(&(1, 2)));
        assert!(!pairs.contains(&(2, 3)));

        // A far-away pair with a different pattern is only dropped because of the
        // window: widening it brings the pair back.
        entries[2].finding.pattern_id = Some(PatternId::EH06);
        let wide = candidate_pairs(&entries, 1000);
        assert!(wide.contains(&(1, 2)));
    }

    #[test]
    fn a_tied_fact_resolves_to_unknown_not_to_a_confident_value() {
        let entries = vec![
            entry(finding(PatternId::EH02, 17, 19, "a"), 1),
            entry(finding(PatternId::EH02, 17, 19, "b"), 2),
        ];
        let merged = merge_clusters(&entries, &[None, Some(0)]);
        assert_eq!(merged.len(), 1);
    }

    #[test]
    fn exact_dedup_merges_only_identical_fingerprints() {
        let entries = vec![
            entry(finding(PatternId::EH02, 17, 19, "a"), 1),
            entry(finding(PatternId::EH02, 17, 19, "a reworded"), 2),
            // same defect, drifted range: not merged under exact keys
            entry(finding(PatternId::EH02, 18, 19, "a"), 3),
        ];
        let clusters = exact_clusters(&entries);
        assert_eq!(clusters, vec![None, Some(0), None]);
        assert_eq!(merge_clusters(&entries, &clusters).len(), 2);
    }

    #[test]
    fn run_indexes_union_the_runs_that_reported_a_cluster() {
        let entries = vec![
            entry(finding(PatternId::EH02, 17, 19, "a"), 1),
            entry(finding(PatternId::EH02, 17, 19, "a"), 3),
            entry(finding(PatternId::EH05, 40, 41, "b"), 2),
        ];
        let clusters = vec![None, Some(0), None];
        let indexes = run_indexes(&entries, &clusters);
        assert_eq!(indexes[&0], BTreeSet::from([1, 3]));
        assert_eq!(indexes[&2], BTreeSet::from([2]));
    }

    #[test]
    fn verdicts_must_cover_every_pair_exactly_once() {
        let pairs = vec![(0, 1), (2, 3)];
        let good = json!({"verdicts": [
            {"pair_id": "p000", "verdict": "same", "reason": "same line"},
            {"pair_id": "p001", "verdict": "different", "reason": "two defects"}
        ]});
        let verdicts = parse_verdicts(&good, &pairs).unwrap();
        assert_eq!(verdicts[0].0, "same");
        assert_eq!(verdicts[1].0, "different");

        let missing = json!({"verdicts": [
            {"pair_id": "p000", "verdict": "same", "reason": "same line"}
        ]});
        assert!(parse_verdicts(&missing, &pairs)
            .unwrap_err()
            .to_string()
            .contains("no verdict for pair p001"));

        let unknown = json!({"verdicts": [
            {"pair_id": "p000", "verdict": "same", "reason": "x"},
            {"pair_id": "p001", "verdict": "same", "reason": "x"},
            {"pair_id": "p007", "verdict": "same", "reason": "x"}
        ]});
        assert!(parse_verdicts(&unknown, &pairs)
            .unwrap_err()
            .to_string()
            .contains("unknown pair p007"));

        let bad_verdict = json!({"verdicts": [
            {"pair_id": "p000", "verdict": "maybe", "reason": "x"},
            {"pair_id": "p001", "verdict": "same", "reason": "x"}
        ]});
        assert!(parse_verdicts(&bad_verdict, &pairs).is_err());
    }

    #[test]
    fn the_cache_key_is_order_independent() {
        let a = finding(PatternId::EH02, 17, 19, "a");
        let b = finding(PatternId::EH02, 17, 19, "b");
        assert_eq!(pair_cache_key(&a, &b), pair_cache_key(&b, &a));
        assert_ne!(pair_cache_key(&a, &b), pair_cache_key(&a, &a));
    }

    #[test]
    fn an_unsure_verdict_does_not_merge() {
        // `unsure` is not a `same` edge, so the pair stays two findings.
        let clusters = components(3, &[(0, 1)]);
        assert_eq!(clusters, vec![None, Some(0), None]);
    }

    #[test]
    fn identical_findings_across_runs_collapse_to_one() {
        let entries = vec![
            entry(finding(PatternId::EH02, 17, 19, "a"), 1),
            entry(finding(PatternId::EH02, 17, 19, "a"), 2),
            entry(finding(PatternId::EH02, 17, 19, "a"), 3),
        ];
        let clusters = components(entries.len(), &[(0, 1), (1, 2)]);
        let merged = merge_clusters(&entries, &clusters);
        assert_eq!(merged.len(), 1);
        assert_eq!(
            run_indexes(&entries, &clusters)[&0],
            BTreeSet::from([1, 2, 3])
        );
    }

    #[test]
    fn adjudication_prompt_names_every_pair_and_shows_no_severity() {
        let entries = vec![
            entry(finding(PatternId::EH02, 17, 19, "swallowed commit"), 1),
            entry(finding(PatternId::EH02, 20, 21, "ignored insert"), 2),
        ];
        let prompt = adjudication_prompt(&entries, &[(0, 1)]);
        assert!(prompt.contains("Pair p000"));
        assert!(prompt.contains("swallowed commit"));
        assert!(prompt.contains("ignored insert"));
        assert!(!prompt.contains("P0"));
        assert!(!prompt.contains("P1"));
        assert!(!prompt.contains("priority"));
    }

    // A provider that answers the review with scripted findings and the dedup
    // call with scripted verdicts, keyed by the pair ids it was asked about.
    //
    // One `review` entry is one submission, not one request: a submission that
    // cites a file the model has not read is refused, so the provider reads the
    // file first and answers the submission on the next round.
    /// A model with a script, behind `Arc<Mutex<_>>` so it can be cloned into
    /// the transport Thegan's loop drives.
    #[derive(Clone)]
    struct ScriptedProvider {
        review: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Value>>>,
        verdicts: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Value>>>,
        /// Verdicts for the counter-check, one per finding. Empty unless a test
        /// asked for them: the pass is off by default in the library.
        refutations: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Value>>>,
        /// Whether the counter-check's reading round has been answered. The pass
        /// reads before its verdict is accepted.
        refutation_read: std::sync::Arc<std::sync::Mutex<bool>>,
        /// Rounds for `--verify-with-tests`, each a tool call `(name,
        /// arguments)`. Empty unless a test asked for them.
        verifications:
            std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<(String, Value)>>>,
        /// What the verification turn was shown as tool results, in order.
        verification_results: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        prompts: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        dedup_prompts: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl ScriptedProvider {
        fn new(review: Vec<Value>, verdicts: Vec<Value>) -> Self {
            Self {
                review: std::sync::Arc::new(std::sync::Mutex::new(review.into())),
                verdicts: std::sync::Arc::new(std::sync::Mutex::new(verdicts.into())),
                refutations: std::sync::Arc::new(std::sync::Mutex::new(
                    std::collections::VecDeque::new(),
                )),
                refutation_read: std::sync::Arc::new(std::sync::Mutex::new(false)),
                verifications: std::sync::Arc::new(std::sync::Mutex::new(
                    std::collections::VecDeque::new(),
                )),
                verification_results: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                prompts: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                dedup_prompts: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }

        /// Script the verification turn: one tool call per round.
        fn with_verifications(mut self, rounds: Vec<(&str, Value)>) -> Self {
            self.verifications = std::sync::Arc::new(std::sync::Mutex::new(
                rounds
                    .into_iter()
                    .map(|(name, arguments)| (name.to_string(), arguments))
                    .collect(),
            ));
            self
        }

        /// Script the counter-check's verdicts, one per finding.
        fn with_refutations(mut self, refutations: Vec<Value>) -> Self {
            self.refutations = std::sync::Arc::new(std::sync::Mutex::new(refutations.into()));
            self
        }
    }

    /// Whether the offered tools say this call is the adjudication: the one
    /// that offers `submit_verdicts`.
    fn is_adjudication(tools: &[Value]) -> bool {
        tools
            .iter()
            .any(|tool| tool["function"]["name"].as_str() == Some("submit_verdicts"))
    }

    /// One round that reads a range of a reviewed file.
    fn read_round(path: &str, start: usize, end: usize) -> Completion {
        Completion {
            payload: Value::Null,
            usage: Some(json!({"total_tokens": 7})),
            model: "deepseek/deepseek-v4.1-flash".into(),
            metadata: Default::default(),
            raw_response: json!({"choices": [{"message": {"tool_calls": [{
                "id": "call_read",
                "type": "function",
                "function": {
                    "name": "read",
                    "arguments": json!({"path": path, "offset": start, "limit": end})
                        .to_string()
                }
            }]}}]}),
        }
    }

    /// The files a submission cites, so the provider can read them first.
    fn cited_paths(payload: &Value) -> Vec<String> {
        let mut paths: Vec<String> = Vec::new();
        if let Some(findings) = payload.get("findings").and_then(Value::as_array) {
            for finding in findings {
                if let Some(path) = finding.get("path").and_then(Value::as_str) {
                    if !paths.iter().any(|known| known == path) {
                        paths.push(path.to_string());
                    }
                }
            }
        }
        paths
    }

    fn completion(payload: Value) -> Completion {
        Completion {
            payload: payload.clone(),
            usage: Some(json!({"total_tokens": 12})),
            model: "deepseek/deepseek-v4.1-flash".into(),
            metadata: Default::default(),
            raw_response: json!({"choices": [{"message": {"tool_calls": [
                {"id": "call_submit", "type": "function",
                 "function": {"name": "submit_findings", "arguments": payload.to_string()}}
            ]}}]}),
        }
    }

    fn verdict_completion(payload: Value) -> Completion {
        Completion {
            payload: payload.clone(),
            usage: Some(json!({"total_tokens": 5})),
            model: "deepseek/deepseek-v4.1-flash".into(),
            metadata: Default::default(),
            raw_response: json!({"choices": [{"message": {"tool_calls": [
                {"id": "call_test", "type": "function", "function": {"name": "submit_verdicts", "arguments": payload.to_string()}}
            ]}}]}),
        }
    }

    /// One round that calls `name` with `arguments`.
    fn call_completion(name: &str, arguments: &Value) -> Completion {
        Completion {
            payload: arguments.clone(),
            usage: Some(json!({"total_tokens": 3})),
            model: "deepseek/deepseek-v4.1-flash".into(),
            metadata: Default::default(),
            raw_response: json!({"choices": [{"message": {"tool_calls": [
                {"id": format!("call_{name}"), "type": "function", "function": {"name": name, "arguments": arguments.to_string()}}
            ]}}]}),
        }
    }

    /// One counter-check verdict, in the shape the refutation tool expects.
    fn refutation_completion(payload: Value) -> Completion {
        Completion {
            payload: payload.clone(),
            usage: Some(json!({"total_tokens": 5})),
            model: "deepseek/deepseek-v4.1-flash".into(),
            metadata: Default::default(),
            raw_response: json!({"choices": [{"message": {"tool_calls": [
                {"id": "call_refute", "type": "function", "function": {"name": "submit_refutation", "arguments": payload.to_string()}}
            ]}}]}),
        }
    }

    /// The scripted provider as Thegan's transport.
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
            tools: &'a [Value],
        ) -> thegan::agent::TurnFuture<'a> {
            Box::pin(async move { self.round(messages, tools) })
        }

        fn stream<'a>(
            &'a self,
            messages: &'a [thegan::agent::Message],
            tools: &'a [Value],
            on_text: &'a mut (dyn FnMut(&str) + Send),
        ) -> thegan::agent::TurnFuture<'a> {
            Box::pin(async move {
                let (message, usage) = self.round(messages, tools)?;
                let text = message.text_content();
                if !text.is_empty() {
                    on_text(&text);
                }
                Ok((message, usage))
            })
        }
    }

    impl ScriptedProvider {
        /// One round, in Thegan's shapes. The offered tools say which call this
        /// is: the adjudication is the one that offers `submit_verdicts`.
        fn round(
            &self,
            incoming: &[thegan::agent::Message],
            tools: &[Value],
        ) -> std::result::Result<(thegan::agent::Message, thegan::agent::Usage), String> {
            let adjudication = tools
                .iter()
                .any(|tool| tool["function"]["name"].as_str() == Some("submit_verdicts"));
            let refutation = tools
                .iter()
                .any(|tool| tool["function"]["name"].as_str() == Some("submit_refutation"));
            let verification = tools
                .iter()
                .any(|tool| tool["function"]["name"].as_str() == Some("submit_verification"));
            let completion = if verification {
                if let Some(last) = incoming.last() {
                    let value = serde_json::to_value(last).unwrap_or(Value::Null);
                    if value["role"] == "tool" {
                        self.verification_results
                            .lock()
                            .unwrap()
                            .push(value["content"].as_str().unwrap_or_default().to_string());
                    }
                }
                let (name, arguments) = self
                    .verifications
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("scripted verification ran out of rounds");
                call_completion(&name, &arguments)
            } else if adjudication {
                self.dedup_prompts.lock().unwrap().push(String::new());
                let payload = self
                    .verdicts
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("scripted dedup provider ran out of responses");
                verdict_completion(payload)
            } else if refutation {
                // A counter-check reads before its verdict is accepted, so the
                // first round of the turn is a read.
                let mut read = self.refutation_read.lock().unwrap();
                if !*read {
                    *read = true;
                    read_round("payment.py", 1, 100_000)
                } else {
                    let payload = self
                        .refutations
                        .lock()
                        .unwrap()
                        .pop_front()
                        .expect("scripted refutation provider ran out of responses");
                    refutation_completion(payload)
                }
            } else {
                let as_values: Vec<Value> = incoming
                    .iter()
                    .map(|message| serde_json::to_value(message).unwrap_or(Value::Null))
                    .collect();
                self.scripted_round(&as_values)
                    .map_err(|error| error.to_string())?
            };
            let mut message = completion
                .raw_response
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

    #[async_trait::async_trait]
    impl ReviewProvider for ScriptedProvider {
        /// The review runs on Thegan's loop, which owns its provider; this
        /// hands it the scripted one.
        fn thegan_provider(&self) -> Option<thegan::agent::Provider> {
            Some(
                thegan::agent::Provider::with_transport(std::sync::Arc::new(self.clone()))
                    // The script answers a fixed number of rounds; a retry it
                    // did not expect would run it dry.
                    .with_retries(0, 0),
            )
        }

        async fn submit_contract(
            &self,
            _contract: &ToolContract,
            user_prompt: &str,
        ) -> std::result::Result<Completion, ProviderError> {
            self.dedup_prompts.lock().unwrap().push(user_prompt.into());
            let payload = self
                .verdicts
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted dedup provider ran out of responses");
            Ok(verdict_completion(payload))
        }

        fn name(&self) -> &'static str {
            "openrouter"
        }

        fn model(&self) -> &str {
            "deepseek/deepseek-v4.1-flash"
        }
    }

    impl ScriptedProvider {
        /// One scripted round: record what the model was shown, then read every
        /// cited file once before submitting, so the refusal for an unread file
        /// does not turn every scripted run into a repair.
        fn scripted_round(
            &self,
            messages: &[Value],
        ) -> std::result::Result<Completion, ProviderError> {
            self.prompts.lock().unwrap().push(
                messages
                    .iter()
                    .map(|message| message.to_string())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            let next = self
                .review
                .lock()
                .unwrap()
                .front()
                .cloned()
                .expect("scripted review provider ran out of responses");
            let read: Vec<String> = messages
                .iter()
                .filter(|message| message["role"] == "assistant")
                .filter_map(|message| message["tool_calls"].as_array().cloned())
                .flatten()
                .filter(|call| call["function"]["name"].as_str() == Some("read"))
                .filter_map(|call| {
                    let arguments: Value =
                        serde_json::from_str(call["function"]["arguments"].as_str()?).ok()?;
                    arguments["path"].as_str().map(str::to_string)
                })
                .collect();
            // Read every cited file once before submitting, so the refusal for
            // an unread file does not turn every scripted run into a repair.
            let missing = cited_paths(&next)
                .into_iter()
                .find(|path| !read.iter().any(|name| name == path));
            if let Some(path) = missing {
                return Ok(read_round(&path, 1, 100_000));
            }
            let payload = self.review.lock().unwrap().pop_front().unwrap();
            Ok(completion(payload))
        }
    }

    fn payload(start: usize, end: usize, message: &str) -> Value {
        payload_full(start, end, message, "pass")
    }

    /// A one-finding payload for `payment.py` with an evidence quote. The quote
    /// has to occur at `end` in the fixture, otherwise the submission is
    /// rejected and the provider is asked a second time.
    fn payload_full(start: usize, end: usize, message: &str, quote: &str) -> Value {
        payload_in("payment.py", start, end, message, quote)
    }

    fn payload_in(path: &str, start: usize, end: usize, message: &str, quote: &str) -> Value {
        json!({"findings": [{
            "rule_id": "R1",
            "path": path,
            "line_start": start,
            "line_end": end,
                        "evidence": [{"path": path, "line": end, "quote": quote}],
            "message": message,
            "suggestion": null,
            "confidence": 0.9
        }]})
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
            include_str!("../../tests/fixtures/source/payment.py"),
        )
        .unwrap();
        std::fs::write(
            repo.path().join("ledger.py"),
            "def post(db, entry):\n    try:\n        db.commit()\n    except Exception:\n        pass\n    return True\n",
        )
        .unwrap();
        run_git(&["add", "payment.py", "ledger.py"]);
        run_git(&["commit", "-q", "-m", "fixture"]);
        repo
    }

    /// The kernel an exploration runs on: the same options without the gate.
    fn kernel_options(repo: &Path, output: &Path) -> crate::review::KernelOptions {
        crate::review::KernelOptions {
            repo: repo.to_path_buf(),
            mode: ReviewMode::Repo,
            scope: None,
            extend_prompt: None,
            output_dir: output.to_path_buf(),
            include: vec!["**".into()],
            exclude: crate::review::default_excludes(),
            max_file_bytes: 200_000,
            context_lines: 30,
            strict: false,
            sampling: SamplingOptions::default(),
            max_steps: crate::review::DEFAULT_MAX_STEPS,
            refute: crate::review::RefuteOptions::default(),
            units: crate::units::UnitPlan::off(),
        }
    }

    fn multi_options(
        repo: &Path,
        output: &Path,
        runs: usize,
        dedup: DedupMode,
    ) -> MultiReviewOptions {
        MultiReviewOptions {
            review: ReviewOptions {
                repo: repo.to_path_buf(),
                mode: ReviewMode::Repo,
                scope: None,
                phase: crate::scope::PromptPhase::Review,
                extend_prompt: None,
                output_dir: output.to_path_buf(),
                artefacts: crate::review::ArtefactMode::default(),
                rules: Some(blocking_rules()),
                baseline_path: None,
                include: vec!["**".into()],
                exclude: crate::review::default_excludes(),
                max_file_bytes: 200_000,
                context_lines: 30,
                strict: false,
                baseline_aware: false,
                sampling: SamplingOptions::default(),
                max_steps: crate::review::DEFAULT_MAX_STEPS,
                refute: crate::review::RefuteOptions::default(),
                verify: crate::review::VerifyOptions::default(),
                damage: crate::review::DamageOptions::default(),
                units: crate::units::UnitPlan::off(),
            },
            runs,
            dedup: DedupOptions {
                mode: dedup,
                ..DedupOptions::default()
            },
            // The quorum tests below exercise the majority rule; the default
            // (`any`) has its own test.
            agreement: AgreementRule::Majority,
        }
    }

    #[tokio::test]
    async fn every_run_of_a_multi_run_review_is_a_conversation() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![
                payload(17, 19, "commit failure is swallowed"),
                payload(17, 19, "commit failure is swallowed"),
            ],
            vec![],
        );
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                2,
                DedupMode::Off,
            ))
            .await
            .unwrap();
        // Dedup is off, so both runs' findings survive side by side.
        assert_eq!(outcome.report.findings.len(), 2);
        assert_eq!(outcome.run.runs_completed, 2);
        // Two runs, each one read round plus one submission round.
        assert_eq!(provider.prompts.lock().unwrap().len(), 4);
        assert!(outcome.run.environment.agentic);
        assert_eq!(
            outcome.run.environment.max_steps,
            crate::review::DEFAULT_MAX_STEPS
        );
    }

    /// The counter-check is the union's, once. An inner run must not run it: its
    /// verdicts are not the ones the gate reads, and the union pass would redo
    /// the whole check.
    #[tokio::test]
    async fn an_inner_run_does_not_run_the_counter_check() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![
                payload(17, 19, "commit failure is swallowed"),
                payload(17, 19, "commit failure is swallowed"),
            ],
            vec![],
        )
        .with_refutations(vec![
            json!({"verdict": "stands", "reason": "the caller checks it"}),
        ]);
        let mut options = multi_options(repo.path(), output.path(), 2, DedupMode::Exact);
        options.review.refute.mode = crate::review::RefuteMode::All;
        let outcome = MultiReviewer::new(&provider).run(&options).await.unwrap();

        // Neither inner run carries a counter-check, in memory or on disk.
        for (index, run) in outcome.runs.iter().enumerate() {
            assert!(
                run.run.refutation.is_off(),
                "run {} must not run the counter-check",
                index + 1
            );
            let record: Value = serde_json::from_str(
                &std::fs::read_to_string(output.path().join(format!("run-{}/run.json", index + 1)))
                    .unwrap(),
            )
            .unwrap();
            assert!(
                record.get("refutation").is_none(),
                "run-{} must not record a counter-check",
                index + 1
            );
        }
        // The union runs it, once, on the merged finding.
        assert_eq!(outcome.run.refutation.mode, "all");
        assert_eq!(outcome.run.refutation.candidates, 1);
        assert_eq!(outcome.run.refutation.errors, 0);
    }

    /// `--verify-with-tests` runs once, on the union: the model writes a test
    /// into its scratch directory, runs it, and a `reproduced` is accepted only
    /// after errwise's own run of the command fails too.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_union_is_verified_by_a_test_errwise_runs_again() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![
                payload(17, 19, "commit failure is swallowed"),
                payload(17, 19, "commit failure is swallowed"),
            ],
            vec![],
        )
        .with_verifications(vec![
            (
                "write_file",
                json!({"path": "repro.sh", "content": "echo defect shown; exit 1\n"}),
            ),
            ("shell", json!({"command": "sh repro.sh"})),
            (
                "submit_verification",
                json!({
                    "verdict": "reproduced",
                    "reason": "the script shows the defect",
                    "test_files": ["repro.sh"],
                    "command": "sh repro.sh"
                }),
            ),
        ]);
        let mut options = multi_options(repo.path(), output.path(), 2, DedupMode::Exact);
        options.review.verify.enabled = true;
        let outcome = MultiReviewer::new(&provider).run(&options).await.unwrap();

        for run in &outcome.runs {
            assert!(
                run.run.verification.is_off(),
                "an inner run must not verify"
            );
        }
        assert_eq!(outcome.run.verification.candidates, 1);
        assert_eq!(outcome.run.verification.reproduced, 1);
        let verification = outcome.report.findings[0]
            .verification
            .as_ref()
            .expect("the union finding carries the verdict");
        assert_eq!(verification.verdict, "reproduced");
        assert_eq!(verification.exit_code, Some(1));
        assert!(
            verification.output.contains("defect shown"),
            "{verification:?}"
        );
        let directory = std::path::Path::new(&verification.directory);
        assert!(directory.join("repro.sh").is_file());
        assert!(directory.starts_with(output.path().canonicalize().unwrap().join("verify")));
        // The shell ran in the scratch directory, not in the project.
        assert!(!repo.path().join("repro.sh").exists());
        let results = provider.verification_results.lock().unwrap().clone();
        assert!(results[1].contains("defect shown"), "{results:?}");
        // The artefacts say so too.
        let markdown = std::fs::read_to_string(output.path().join("review.md")).unwrap();
        assert!(
            markdown.contains("Verification: `reproduced`"),
            "{markdown}"
        );
        let record: Value =
            serde_json::from_str(&std::fs::read_to_string(output.path().join("run.json")).unwrap())
                .unwrap();
        assert_eq!(record["verification"]["reproduced"], 1);
        assert!(output.path().join("verification.jsonl").is_file());
    }

    /// A `reproduced` whose command exits 0 when errwise runs it is refused,
    /// and the model is shown why.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_reproduction_that_passes_is_refused() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider =
            ScriptedProvider::new(vec![payload(17, 19, "commit failure is swallowed")], vec![])
                .with_verifications(vec![
                    ("write_file", json!({"path": "t.sh", "content": "exit 0\n"})),
                    ("shell", json!({"command": "sh t.sh"})),
                    (
                        "submit_verification",
                        json!({
                            "verdict": "reproduced",
                            "reason": "it fails",
                            "test_files": ["t.sh"],
                            "command": "sh t.sh"
                        }),
                    ),
                    (
                        "submit_verification",
                        json!({
                            "verdict": "inconclusive",
                            "reason": "the failure cannot be provoked here",
                            "test_files": [],
                            "command": ""
                        }),
                    ),
                ]);
        let mut options = multi_options(repo.path(), output.path(), 1, DedupMode::Exact);
        options.review.verify.enabled = true;
        let outcome = MultiReviewer::new(&provider).run(&options).await.unwrap();

        let results = provider.verification_results.lock().unwrap().clone();
        assert!(
            results[2].contains("exited 0"),
            "the refusal names the contradiction: {results:?}"
        );
        let verification = outcome.report.findings[0].verification.as_ref().unwrap();
        assert_eq!(verification.verdict, "inconclusive");
        assert_eq!(outcome.run.verification.inconclusive, 1);
    }

    /// A finding whose test drove the path and passed is a likely false
    /// positive: it no longer blocks, and the run exits 0.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_finding_the_test_does_not_reproduce_stops_blocking() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider =
            ScriptedProvider::new(vec![payload(17, 19, "commit failure is swallowed")], vec![])
                .with_verifications(vec![
                    ("write_file", json!({"path": "t.sh", "content": "exit 0\n"})),
                    ("shell", json!({"command": "sh t.sh"})),
                    (
                        "submit_verification",
                        json!({
                            "verdict": "not_reproduced",
                            "reason": "the failure is reported to the caller",
                            "test_files": ["t.sh"],
                            "command": "sh t.sh"
                        }),
                    ),
                ]);
        let mut options = multi_options(repo.path(), output.path(), 1, DedupMode::Exact);
        options.review.verify.enabled = true;
        let outcome = MultiReviewer::new(&provider).run(&options).await.unwrap();

        assert_eq!(outcome.run.verification.not_reproduced, 1);
        assert_eq!(
            outcome.report.findings[0].category(false),
            crate::model::Category::LikelyFalsePositive
        );
        assert!(!outcome.run.blocking);
        assert_eq!(outcome.run.exit_code, 0);
    }

    /// `--integrate-tests`: the test goes into a copy of the project, and the
    /// result is a patch against the project that adds only the test.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_integrated_test_becomes_a_patch() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![payload(17, 19, "commit failure is swallowed")],
            vec![],
        )
        .with_verifications(vec![
            (
                "write_file",
                json!({"path": "tests/test_payment.sh", "content": "echo swallowed; exit 1\n"}),
            ),
            ("shell", json!({"command": "sh tests/test_payment.sh"})),
            (
                "submit_verification",
                json!({
                    "verdict": "reproduced",
                    "reason": "the commit failure is swallowed",
                    "test_files": ["tests/test_payment.sh"],
                    "command": "sh tests/test_payment.sh"
                }),
            ),
        ]);
        let mut options = multi_options(repo.path(), output.path(), 1, DedupMode::Exact);
        options.review.verify.enabled = true;
        options.review.verify.integrate = true;
        let outcome = MultiReviewer::new(&provider).run(&options).await.unwrap();

        assert_eq!(outcome.run.verification.mode, "integrate");
        let verification = outcome.report.findings[0].verification.as_ref().unwrap();
        assert_eq!(verification.verdict, "reproduced", "{verification:?}");
        assert_eq!(verification.exit_code, Some(1));
        // The test went into the copy, not into the project.
        assert!(!repo.path().join("tests").exists());
        let copy = std::path::Path::new(&verification.directory);
        assert!(copy.ends_with("project"), "{}", copy.display());
        assert!(copy.join("tests/test_payment.sh").is_file());
        assert!(
            copy.join("payment.py").is_file(),
            "the copy holds the project"
        );
        // The patch adds exactly the test, and applies to the project.
        let patch = std::fs::read_to_string(&verification.patch).unwrap();
        assert!(patch.contains("+++ b/tests/test_payment.sh"), "{patch}");
        assert!(!patch.contains("payment.py\n"), "{patch}");
        let combined = output.path().join("verify/tests.patch");
        assert_eq!(std::fs::read_to_string(&combined).unwrap(), patch);
        let applied = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["apply", "--check"])
            .arg(&combined)
            .status()
            .unwrap();
        assert!(applied.success(), "the patch applies to the project");
    }

    /// An integrated test may change only the files it names: a change to the
    /// code under test is refused, and the model is told which file it was.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_integrated_test_that_changes_the_source_is_refused() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider =
            ScriptedProvider::new(vec![payload(17, 19, "commit failure is swallowed")], vec![])
                .with_verifications(vec![
                    ("write_file", json!({"path": "t.sh", "content": "exit 1\n"})),
                    (
                        "write_file",
                        json!({"path": "payment.py", "content": "fixed\n"}),
                    ),
                    ("shell", json!({"command": "sh t.sh"})),
                    (
                        "submit_verification",
                        json!({
                            "verdict": "reproduced",
                            "reason": "fails",
                            "test_files": ["t.sh"],
                            "command": "sh t.sh"
                        }),
                    ),
                    ("shell", json!({"command": "git checkout -- payment.py"})),
                    (
                        "submit_verification",
                        json!({
                            "verdict": "reproduced",
                            "reason": "fails",
                            "test_files": ["t.sh"],
                            "command": "sh t.sh"
                        }),
                    ),
                ]);
        let mut options = multi_options(repo.path(), output.path(), 1, DedupMode::Exact);
        options.review.verify.enabled = true;
        options.review.verify.integrate = true;
        let outcome = MultiReviewer::new(&provider).run(&options).await.unwrap();

        let results = provider.verification_results.lock().unwrap().clone();
        assert!(
            results[3].contains("not your test: payment.py"),
            "the refusal names the source file: {results:?}"
        );
        let verification = outcome.report.findings[0].verification.as_ref().unwrap();
        assert_eq!(verification.verdict, "reproduced");
        let patch = std::fs::read_to_string(&verification.patch).unwrap();
        assert!(
            patch.contains("b/t.sh") && !patch.contains("payment.py"),
            "{patch}"
        );
    }

    /// The exploration pipeline goes through the same path, so its inner runs
    /// must not run the counter-check either.
    #[tokio::test]
    async fn an_exploration_run_does_not_run_the_counter_check() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![
                payload(17, 19, "commit failure is swallowed"),
                payload(17, 19, "commit failure is swallowed"),
            ],
            vec![],
        )
        .with_refutations(vec![
            json!({"verdict": "stands", "reason": "the caller checks it"}),
        ]);
        let mut kernel = kernel_options(repo.path(), output.path());
        kernel.refute.mode = crate::review::RefuteMode::All;
        let outcome = MultiReviewer::new(&provider)
            .run_unscored(
                &kernel,
                &DedupOptions {
                    mode: DedupMode::Exact,
                    ..DedupOptions::default()
                },
                2,
            )
            .await
            .unwrap();
        for (index, run) in outcome.runs.iter().enumerate() {
            assert!(
                run.run.refutation.is_off(),
                "exploration run {} must not run the counter-check",
                index + 1
            );
        }
        assert_eq!(outcome.run.refutation.mode, "all");
        assert_eq!(outcome.run.refutation.candidates, 1);
    }

    #[tokio::test]
    async fn three_runs_produce_one_union_with_drifted_ranges_merged() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // The same defect three times with a drifted range and reworded message,
        // plus one defect only the second run found.
        let provider = ScriptedProvider::new(
            vec![
                payload(17, 19, "commit failure is swallowed"),
                payload(18, 19, "swallowed commit"),
                payload(17, 19, "commit result ignored"),
            ],
            vec![json!({"verdicts": [
                {"pair_id": "p000", "verdict": "same", "reason": "same commit call"},
                {"pair_id": "p001", "verdict": "same", "reason": "same commit call"},
                {"pair_id": "p002", "verdict": "same", "reason": "same commit call"}
            ]})],
        );
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                3,
                DedupMode::Llm,
            ))
            .await
            .unwrap();

        assert_eq!(outcome.run.runs_completed, 3);
        assert_eq!(outcome.run.runs_failed, 0);
        assert_eq!(outcome.run.findings_total_across_runs, 3);
        assert_eq!(outcome.report.findings.len(), 1);
        assert_eq!(outcome.run.dedup.status, "llm");
        assert_eq!(outcome.run.dedup.same, 3);
        assert_eq!(outcome.run.dedup.merged_away, 2);
        // Each run reported the defect, so the union finding is 3/3 and blocks.
        let agreement = outcome.report.findings[0].agreement.unwrap();
        assert_eq!((agreement.runs_seen, agreement.runs_total), (3, 3));
        assert!(agreement.quorum && !agreement.advisory);
        assert!(outcome.run.blocking);
        assert_eq!(outcome.run.agreement.blocking, 1);
        assert_eq!(outcome.run.agreement.advisory, 0);
        // Each run reported the defect, so the union finding is 3/3.
        let record: Value = serde_json::from_str(
            std::fs::read_to_string(output.path().join("findings.jsonl"))
                .unwrap()
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(record["runs_seen"], 3);
        assert_eq!(record["runs_total"], 3);

        assert!(output.path().join("run-1/run.json").is_file());
        assert!(output.path().join("run-3/findings.jsonl").is_file());
        assert!(output.path().join("runs.json").is_file());
        assert!(output.path().join("findings.union.json").is_file());
        let audit = std::fs::read_to_string(output.path().join("dedup.jsonl")).unwrap();
        assert!(audit.contains("\"record\":\"pair\""));
        assert!(audit.contains("\"record\":\"cluster\""));
        let run_report: Value =
            serde_json::from_str(&std::fs::read_to_string(output.path().join("run.json")).unwrap())
                .unwrap();
        assert_eq!(run_report["runs_requested"], 3);
        assert_eq!(run_report["findings_union"], 1);
        assert_eq!(run_report["dedup"]["status"], "llm");
    }

    #[tokio::test]
    async fn different_verdicts_keep_both_findings() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![
                payload(17, 19, "swallowed commit"),
                payload(18, 19, "unrelated second defect"),
                payload(17, 19, "swallowed commit"),
            ],
            vec![json!({"verdicts": [
                {"pair_id": "p000", "verdict": "same", "reason": "same call"},
                {"pair_id": "p001", "verdict": "different", "reason": "two defects"},
                {"pair_id": "p002", "verdict": "different", "reason": "two defects"}
            ]})],
        );
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                3,
                DedupMode::Llm,
            ))
            .await
            .unwrap();
        assert_eq!(outcome.report.findings.len(), 2);
        assert_eq!(outcome.run.dedup.same, 1);
        assert_eq!(outcome.run.dedup.different, 2);
        assert_eq!(outcome.run.dedup.merged_away, 1);
    }

    #[tokio::test]
    async fn an_unsure_verdict_leaves_the_findings_separate() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![
                payload(17, 19, "swallowed commit"),
                payload(18, 19, "maybe the same"),
                payload(17, 19, "swallowed commit"),
            ],
            vec![json!({"verdicts": [
                {"pair_id": "p000", "verdict": "same", "reason": "same call"},
                {"pair_id": "p001", "verdict": "unsure", "reason": "not enough evidence"},
                {"pair_id": "p002", "verdict": "unsure", "reason": "not enough evidence"}
            ]})],
        );
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                3,
                DedupMode::Llm,
            ))
            .await
            .unwrap();
        assert_eq!(outcome.run.dedup.unsure, 2);
        assert_eq!(outcome.report.findings.len(), 2);
        // The unsure pair does not merge, but it does count as agreement: run 1
        // and run 3 reported the defect directly, and run 2's unsure verdict
        // links its run to them. Both findings are seen by all three runs.
        for finding in &outcome.report.findings {
            let agreement = finding.agreement.unwrap();
            assert_eq!((agreement.runs_seen, agreement.runs_total), (3, 3));
            assert!(agreement.quorum);
        }
    }

    /// A scripted provider whose `fail_on`-th call fails, as an HTTP error
    /// would. Each turn is one read and one submission, so call 3 is the second
    /// turn's first.
    #[derive(Clone)]
    struct FlakyProvider {
        inner: ScriptedProvider,
        calls: std::sync::Arc<std::sync::Mutex<usize>>,
        /// The call (counted from 1) that fails with an HTTP error.
        fail_on: usize,
    }
    #[async_trait::async_trait]
    impl ReviewProvider for FlakyProvider {
        async fn submit_contract(
            &self,
            contract: &ToolContract,
            user_prompt: &str,
        ) -> std::result::Result<Completion, ProviderError> {
            self.inner.submit_contract(contract, user_prompt).await
        }
        fn name(&self) -> &'static str {
            "openrouter"
        }
        fn model(&self) -> &str {
            "deepseek/deepseek-v4.1-flash"
        }

        /// The review runs on Thegan's loop, so the failure is injected
        /// there: the wrapper is the transport, and it counts the calls.
        fn thegan_provider(&self) -> Option<thegan::agent::Provider> {
            Some(
                thegan::agent::Provider::with_transport(std::sync::Arc::new(self.clone()))
                    .with_retries(0, 0),
            )
        }
    }

    impl thegan::agent::Transport for FlakyProvider {
        fn label(&self) -> &'static str {
            "scripted"
        }

        fn model(&self) -> &str {
            "deepseek/deepseek-v4.1-flash"
        }

        fn complete<'a>(
            &'a self,
            messages: &'a [thegan::agent::Message],
            tools: &'a [Value],
        ) -> thegan::agent::TurnFuture<'a> {
            Box::pin(async move { self.round(messages, tools) })
        }

        fn stream<'a>(
            &'a self,
            messages: &'a [thegan::agent::Message],
            tools: &'a [Value],
            on_text: &'a mut (dyn FnMut(&str) + Send),
        ) -> thegan::agent::TurnFuture<'a> {
            Box::pin(async move {
                let (message, usage) = self.round(messages, tools)?;
                let text = message.text_content();
                if !text.is_empty() {
                    on_text(&text);
                }
                Ok((message, usage))
            })
        }
    }

    impl FlakyProvider {
        fn round(
            &self,
            incoming: &[thegan::agent::Message],
            tools: &[Value],
        ) -> std::result::Result<(thegan::agent::Message, thegan::agent::Usage), String> {
            let call = {
                let mut calls = self.calls.lock().unwrap();
                *calls += 1;
                *calls
            };
            // The harness pins the retry policy to zero, so one failed call
            // is enough to fail the turn it belongs to.
            if call == self.fail_on {
                // The shape a provider reports an HTTP failure in.
                return Err("openrouter 500: upstream exploded".into());
            }
            self.inner.round(incoming, tools)
        }
    }
    #[tokio::test]
    async fn an_exploration_run_with_a_failed_unit_is_partial_and_keeps_its_findings() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let mut kernel = kernel_options(repo.path(), output.path());
        // One file per unit, one at a time: `ledger.py`, then `payment.py`.
        kernel.units = crate::units::UnitPlan {
            mode: crate::units::UnitMode::Pack,
            pack: crate::units::UnitOptions {
                max_unit_bytes: 1_000_000,
                max_files_per_unit: 1,
            },
            parallel: 1,
            ..crate::units::UnitPlan::off()
        };
        let provider = FlakyProvider {
            inner: ScriptedProvider::new(
                vec![payload(17, 19, "commit failure is swallowed")],
                vec![],
            ),
            calls: std::sync::Arc::new(std::sync::Mutex::new(0)),
            // The first unit's first call: `ledger.py` fails.
            fail_on: 1,
        };
        let outcome = MultiReviewer::new(&provider)
            .run_unscored(&kernel, &DedupOptions::default(), 1)
            .await
            .unwrap();
        // The run completed partly: it is not a failed run, it is a partial
        // one, and the multi-run exits 2 for it.
        assert_eq!(outcome.run.runs_completed, 1);
        assert_eq!(outcome.run.runs_failed, 0);
        assert_eq!(outcome.run.run_reports[0].status, "partial");
        assert_eq!(outcome.run.exit_code, crate::EXIT_ERROR);
        // The completed unit's finding survives into the union.
        assert_eq!(outcome.report.findings.len(), 1);
        assert_eq!(outcome.report.findings[0].path, "payment.py");
    }

    #[tokio::test]
    async fn a_failing_run_is_recorded_and_the_rest_still_merge() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = FlakyProvider {
            inner: ScriptedProvider::new(
                vec![payload(17, 19, "a"), payload(17, 19, "c")],
                vec![json!({"verdicts": [
                    {"pair_id": "p000", "verdict": "same", "reason": "same"}
                ]})],
            ),
            calls: std::sync::Arc::new(std::sync::Mutex::new(0)),
            // The second run's first call: run 2 fails, run 3 survives.
            fail_on: 3,
        };
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                3,
                DedupMode::Llm,
            ))
            .await
            .unwrap();
        assert_eq!(outcome.run.runs_completed, 2);
        assert_eq!(outcome.run.runs_failed, 1);
        // A failed run is a technical failure: the review exits 2 whatever the
        // surviving runs found, so it can never read as a clean pass.
        assert_eq!(outcome.run.exit_code, crate::EXIT_ERROR);
        assert_eq!(outcome.run.run_reports.len(), 3);
        assert_eq!(outcome.run.run_reports[1].status, "error");
        assert!(outcome.run.run_reports[1]
            .error
            .as_deref()
            .unwrap()
            .contains("upstream exploded"));
        // The union still merged the two survivors.
        assert_eq!(outcome.report.findings.len(), 1);
        // The failed run is not in the denominator, and the summary says so:
        // the surviving finding was reported by both completed runs and blocks.
        assert_eq!(outcome.run.agreement.runs_requested, 3);
        assert_eq!(outcome.run.agreement.runs_completed, 2);
        assert_eq!(outcome.run.agreement.runs_failed, 1);
        assert!(outcome.run.agreement.warning.is_some());
        let agreement = outcome.report.findings[0].agreement.unwrap();
        assert_eq!((agreement.runs_seen, agreement.runs_total), (2, 2));
        assert!(agreement.quorum);
        // `run.json` carries the warning for the consumer that never sees the
        // stderr line.
        let run_json: Value =
            serde_json::from_str(&std::fs::read_to_string(output.path().join("run.json")).unwrap())
                .unwrap();
        assert_eq!(run_json["agreement"]["runs_requested"], 3);
        assert_eq!(run_json["agreement"]["runs_failed"], 1);
        assert!(run_json["agreement"]["warning"].is_string());
    }

    #[tokio::test]
    async fn a_dedup_failure_falls_back_to_exact_keys_and_says_so() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        #[derive(Clone)]
        struct NoDedupProvider {
            inner: ScriptedProvider,
        }
        #[async_trait::async_trait]
        impl ReviewProvider for NoDedupProvider {
            async fn submit_contract(
                &self,
                _contract: &ToolContract,
                _user_prompt: &str,
            ) -> std::result::Result<Completion, ProviderError> {
                Err(ProviderError::request("no dedup endpoint"))
            }
            fn name(&self) -> &'static str {
                "openrouter"
            }
            fn model(&self) -> &str {
                "deepseek/deepseek-v4.1-flash"
            }

            /// The adjudication runs on Thegan's loop now, so the refusal has to
            /// happen in the transport: this wrapper is the transport.
            fn thegan_provider(&self) -> Option<thegan::agent::Provider> {
                Some(
                    thegan::agent::Provider::with_transport(std::sync::Arc::new(self.clone()))
                        .with_retries(0, 0),
                )
            }
        }

        impl thegan::agent::Transport for NoDedupProvider {
            fn label(&self) -> &'static str {
                "scripted"
            }
            fn model(&self) -> &str {
                "deepseek/deepseek-v4.1-flash"
            }
            fn complete<'a>(
                &'a self,
                messages: &'a [thegan::agent::Message],
                tools: &'a [Value],
            ) -> thegan::agent::TurnFuture<'a> {
                Box::pin(async move {
                    if is_adjudication(tools) {
                        return Err("openrouter 400: no dedup endpoint".to_string());
                    }
                    self.inner.round(messages, tools)
                })
            }
            fn stream<'a>(
                &'a self,
                messages: &'a [thegan::agent::Message],
                tools: &'a [Value],
                on_text: &'a mut (dyn FnMut(&str) + Send),
            ) -> thegan::agent::TurnFuture<'a> {
                Box::pin(async move {
                    let (message, usage) = self.complete_round(messages, tools)?;
                    let text = message.text_content();
                    if !text.is_empty() {
                        on_text(&text);
                    }
                    Ok((message, usage))
                })
            }
        }

        impl NoDedupProvider {
            fn complete_round(
                &self,
                messages: &[thegan::agent::Message],
                tools: &[Value],
            ) -> std::result::Result<(thegan::agent::Message, thegan::agent::Usage), String>
            {
                if is_adjudication(tools) {
                    return Err("openrouter 400: no dedup endpoint".to_string());
                }
                self.inner.round(messages, tools)
            }
        }
        let provider = NoDedupProvider {
            inner: ScriptedProvider::new(
                vec![
                    payload(17, 19, "a"),
                    payload(18, 19, "b"),
                    payload(17, 19, "c"),
                ],
                vec![],
            ),
        };
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                3,
                DedupMode::Llm,
            ))
            .await
            .unwrap();
        assert_eq!(outcome.run.dedup.status, "fallback");
        assert!(outcome
            .run
            .dedup
            .reason
            .as_deref()
            .unwrap()
            .contains("exact"));
        // Exact keys merged runs 1 and 3 (17-19) but not the drifted 18-19.
        assert_eq!(outcome.report.findings.len(), 2);
        let run_report: Value =
            serde_json::from_str(&std::fs::read_to_string(output.path().join("run.json")).unwrap())
                .unwrap();
        assert_eq!(run_report["dedup"]["status"], "fallback");
    }

    #[tokio::test]
    async fn dedup_off_keeps_every_run_finding() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![
                payload(17, 19, "a"),
                payload(18, 19, "b"),
                payload(17, 19, "c"),
            ],
            vec![],
        );
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                3,
                DedupMode::Off,
            ))
            .await
            .unwrap();
        assert_eq!(outcome.report.findings.len(), 3);
        assert_eq!(outcome.run.dedup.status, "off");
        assert_eq!(outcome.run.dedup.calls, 0);
        // `--dedup off` has no adjudication, so the gate is disabled rather
        // than turning every run's finding into a hint.
        assert!(outcome
            .report
            .findings
            .iter()
            .all(|f| f.agreement.is_none()));
        assert_eq!(outcome.run.agreement.rule, "disabled");
        assert!(outcome.run.agreement.reason.is_some());
        assert_eq!(outcome.run.agreement.advisory, 0);
        assert!(outcome.run.blocking);
    }

    #[tokio::test]
    async fn the_adjudication_usage_is_recorded_per_call() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![payload(17, 19, "a"), payload(18, 19, "b")],
            vec![json!({"verdicts": [
                {"pair_id": "p000", "verdict": "same", "reason": "same"}
            ]})],
        );
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                2,
                DedupMode::Llm,
            ))
            .await
            .unwrap();
        assert_eq!(outcome.run.dedup.calls, 1);
        assert_eq!(outcome.run.dedup.usage.len(), 1);
        assert_eq!(outcome.run.dedup.usage[0]["total_tokens"], 5);
        // The usage must survive into the artifact that reports the dedup step.
        let report: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("dedup-report.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(report["usage"].as_array().unwrap().len(), 1);
        // The run's total is every run plus the adjudication, and it is in the
        // result files.
        let runs: u64 = outcome
            .run
            .run_reports
            .iter()
            .map(|summary| summary.usage_total.total_tokens)
            .sum();
        let total = &outcome.run.usage_total;
        assert!(runs > 0);
        assert_eq!(total.total_tokens, runs + 5);
        let run: Value =
            serde_json::from_str(&std::fs::read_to_string(output.path().join("run.json")).unwrap())
                .unwrap();
        assert_eq!(run["usage_total"]["total_tokens"], total.total_tokens);
        let markdown = std::fs::read_to_string(output.path().join("review.md")).unwrap();
        assert!(markdown.contains(&total.line()), "{markdown}");
    }

    #[tokio::test]
    async fn a_rejected_repair_attempt_still_counts_its_cost() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // First answer does not cover the pair, so the client asks again; the
        // rejected answer was billed and must not vanish from the report.
        let provider = ScriptedProvider::new(
            vec![payload(17, 19, "a"), payload(18, 19, "b")],
            vec![
                json!({"verdicts": []}),
                json!({"verdicts": [
                    {"pair_id": "p000", "verdict": "different", "reason": "two defects"}
                ]}),
            ],
        );
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                2,
                DedupMode::Llm,
            ))
            .await
            .unwrap();
        // One turn, two model calls: the first submission was refused and the
        // model fixed it in the second. Thegan bills the turn, so the usage is
        // one entry that counts both calls.
        assert_eq!(outcome.run.dedup.calls, 2);
        assert_eq!(outcome.run.dedup.usage.len(), 1);
    }

    #[tokio::test]
    async fn a_failed_adjudication_keeps_the_usage_it_already_paid_for() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        #[derive(Clone)]
        struct OneAnswerThenFailure {
            inner: ScriptedProvider,
            calls: std::sync::Arc<std::sync::Mutex<usize>>,
        }
        #[async_trait::async_trait]
        impl ReviewProvider for OneAnswerThenFailure {
            async fn submit_contract(
                &self,
                contract: &ToolContract,
                user_prompt: &str,
            ) -> std::result::Result<Completion, ProviderError> {
                let call = {
                    let mut calls = self.calls.lock().unwrap();
                    *calls += 1;
                    *calls
                };
                if call == 1 {
                    return self.inner.submit_contract(contract, user_prompt).await;
                }
                Err(ProviderError::request("upstream gone"))
            }
            fn name(&self) -> &'static str {
                "openrouter"
            }
            fn model(&self) -> &str {
                "deepseek/deepseek-v4.1-flash"
            }

            fn thegan_provider(&self) -> Option<thegan::agent::Provider> {
                Some(
                    thegan::agent::Provider::with_transport(std::sync::Arc::new(self.clone()))
                        .with_retries(0, 0),
                )
            }
        }

        impl thegan::agent::Transport for OneAnswerThenFailure {
            fn label(&self) -> &'static str {
                "scripted"
            }
            fn model(&self) -> &str {
                "deepseek/deepseek-v4.1-flash"
            }
            fn complete<'a>(
                &'a self,
                messages: &'a [thegan::agent::Message],
                tools: &'a [Value],
            ) -> thegan::agent::TurnFuture<'a> {
                Box::pin(async move { self.round(messages, tools) })
            }
            fn stream<'a>(
                &'a self,
                messages: &'a [thegan::agent::Message],
                tools: &'a [Value],
                on_text: &'a mut (dyn FnMut(&str) + Send),
            ) -> thegan::agent::TurnFuture<'a> {
                Box::pin(async move {
                    let (message, usage) = self.round(messages, tools)?;
                    let text = message.text_content();
                    if !text.is_empty() {
                        on_text(&text);
                    }
                    Ok((message, usage))
                })
            }
        }

        impl OneAnswerThenFailure {
            fn round(
                &self,
                messages: &[thegan::agent::Message],
                tools: &[Value],
            ) -> std::result::Result<(thegan::agent::Message, thegan::agent::Usage), String>
            {
                if is_adjudication(tools) {
                    let call = {
                        let mut calls = self.calls.lock().unwrap();
                        *calls += 1;
                        *calls
                    };
                    if call > 1 {
                        return Err("openrouter 400: upstream gone".to_string());
                    }
                }
                self.inner.round(messages, tools)
            }
        }
        let provider = OneAnswerThenFailure {
            inner: ScriptedProvider::new(
                vec![payload(17, 19, "a"), payload(18, 19, "b")],
                vec![json!({"verdicts": []})],
            ),
            calls: std::sync::Arc::new(std::sync::Mutex::new(0)),
        };
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                2,
                DedupMode::Llm,
            ))
            .await
            .unwrap();
        assert_eq!(outcome.run.dedup.status, "fallback");
        // The first answer was billed and rejected; the call after it failed,
        // and a call that never returned is not billed. The usage of the one
        // that did is kept.
        assert_eq!(outcome.run.dedup.calls, 1);
        assert_eq!(outcome.run.dedup.usage.len(), 1);
    }

    #[tokio::test]
    async fn the_verdict_cache_is_reused_on_a_second_review() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![payload(17, 19, "a"), payload(18, 19, "b")],
            vec![json!({"verdicts": [
                {"pair_id": "p000", "verdict": "same", "reason": "same call"}
            ]})],
        );
        let options = multi_options(repo.path(), output.path(), 2, DedupMode::Llm);
        let first = MultiReviewer::new(&provider).run(&options).await.unwrap();
        assert_eq!(first.run.dedup.calls, 1);
        assert_eq!(first.run.dedup.cache_hits, 0);
        assert!(output.path().join("dedup-cache.jsonl").is_file());

        // Second review of the same content: the verdict comes from the cache.
        let provider =
            ScriptedProvider::new(vec![payload(17, 19, "a"), payload(18, 19, "b")], vec![]);
        let second = MultiReviewer::new(&provider).run(&options).await.unwrap();
        assert_eq!(second.run.dedup.calls, 0);
        assert_eq!(second.run.dedup.cache_hits, 1);
        assert_eq!(second.report.findings.len(), 1);
    }

    #[tokio::test]
    async fn the_run_count_belongs_to_the_merged_finding_not_to_its_position() {
        // Four runs, two defects far apart in the same file: A is reported by
        // runs 1+2, B by runs 3+4. Each union finding must carry its own run
        // count. A positional lookup would give B the count of A.
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![
                payload(17, 19, "A commit swallowed"),
                payload(17, 19, "A commit swallowed"),
                payload_in("ledger.py", 4, 5, "B swallowed commit", "pass"),
                payload_in("ledger.py", 4, 5, "B swallowed commit", "pass"),
            ],
            vec![json!({"verdicts": [
                {"pair_id": "p000", "verdict": "same", "reason": "same commit call"},
                {"pair_id": "p001", "verdict": "same", "reason": "same failure"}
            ]})],
        );
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                4,
                DedupMode::Llm,
            ))
            .await
            .unwrap();
        assert_eq!(outcome.report.findings.len(), 2);
        let text = std::fs::read_to_string(output.path().join("findings.jsonl")).unwrap();
        let records: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["runs_seen"], 2, "{records:?}");
        assert_eq!(records[1]["runs_seen"], 2, "{records:?}");
        assert_eq!(records[0]["runs_total"], 4);
        // 2 of 4 is not a strict majority: both are hints, neither blocks.
        assert!(!outcome.run.blocking);
        assert_eq!(outcome.run.agreement.required, 3);
        assert_eq!(outcome.run.agreement.advisory, 2);
        assert_eq!(outcome.run.agreement.blocking, 0);
    }

    #[tokio::test]
    async fn a_fingerprint_identical_finding_is_merged_by_union_key() {
        // Two runs report the exact same anchor: the union must contain it once
        // even without any model call, and the run count must be 2.
        let entries = vec![
            entry(finding(PatternId::EH02, 17, 19, "a"), 1),
            entry(finding(PatternId::EH02, 17, 19, "a"), 2),
        ];
        let clusters = exact_clusters(&entries);
        assert_eq!(clusters, vec![None, Some(0)]);
        assert_eq!(run_indexes(&entries, &clusters)[&0].len(), 2);
    }

    #[test]
    fn merged_runs_unions_identical_fingerprints_across_off_clusters() {
        // With `--dedup off` every entry is its own cluster, so two runs that
        // report the same anchor share a fingerprint but not a cluster. The run
        // sets must be unioned, not overwritten, or agreement would hang on the
        // order the runs happened to finish.
        let entries = vec![
            entry(finding(PatternId::EH02, 17, 19, "a"), 1),
            entry(finding(PatternId::EH02, 17, 19, "a"), 2),
        ];
        let clusters = vec![None, None];
        let runs = merged_runs(&entries, &clusters);
        assert_eq!(runs.len(), 1);
        let seen: Vec<usize> = runs.values().next().unwrap().iter().copied().collect();
        assert_eq!(seen, vec![1, 2]);
    }

    fn finding_of(payload: Value) -> Value {
        payload["findings"][0].clone()
    }

    fn blocking_rules() -> crate::rules::LoadedRules {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/rules/error-handling.yaml");
        crate::rules::LoadedRules::load(&path, crate::scope::ReviewScope::ErrorHandling).unwrap()
    }

    fn by_anchor<'a>(
        report: &'a ScoredReport,
        path: &str,
        line_start: usize,
    ) -> &'a crate::model::ScoredFinding {
        report
            .findings
            .iter()
            .find(|finding| finding.path == path && finding.line_start == line_start)
            .unwrap_or_else(|| panic!("no finding for {path}:{line_start}"))
    }

    fn blocking_gate() -> crate::model::Gate {
        crate::model::Gate {
            rule_id: Some("er-r01".into()),
            damage: Some("silent_failure".into()),
        }
    }

    #[test]
    fn the_agreement_gate_is_a_strict_majority() {
        let input: ReviewInput = serde_json::from_value(payload(17, 19, "swallowed")).unwrap();
        let mut report = ScoredReport::unscored(&input.findings);
        // A rule decides what blocks; without an agreement record the finding
        // blocks on the rule alone, as before the agreement gate existed.
        report.findings[0].gate = Some(blocking_gate());
        assert!(report.findings[0].agreement.is_none());
        assert!(report.blocks(false));

        // 2 of 4 is not a majority: the finding is a hint, not a block.
        let fingerprint = scored_key(&report.findings[0]);
        let runs = BTreeMap::from([(fingerprint.clone(), BTreeSet::from([1, 2]))]);
        annotate_agreement(&mut report, &runs, 4, AgreementRule::Majority, false);
        let agreement = report.findings[0].agreement.unwrap();
        assert_eq!(
            (
                agreement.runs_seen,
                agreement.runs_total,
                agreement.required
            ),
            (2, 4, 3)
        );
        assert!(!agreement.quorum);
        assert!(agreement.advisory);
        assert!(!report.blocks(false));

        // 3 of 4 is: the finding blocks.
        let runs = BTreeMap::from([(fingerprint, BTreeSet::from([1, 2, 3]))]);
        annotate_agreement(&mut report, &runs, 4, AgreementRule::Majority, false);
        let agreement = report.findings[0].agreement.unwrap();
        assert!(agreement.quorum);
        assert!(!agreement.advisory);
        assert!(report.blocks(false));
    }

    /// `--agreement any` takes the union: one run of four is enough.
    #[test]
    fn with_agreement_any_one_run_is_enough() {
        let input: ReviewInput = serde_json::from_value(payload(17, 19, "swallowed")).unwrap();
        let mut report = ScoredReport::unscored(&input.findings);
        report.findings[0].gate = Some(blocking_gate());
        let fingerprint = scored_key(&report.findings[0]);
        let runs = BTreeMap::from([(fingerprint, BTreeSet::from([3]))]);
        annotate_agreement(&mut report, &runs, 4, AgreementRule::Any, false);
        let agreement = report.findings[0].agreement.unwrap();
        assert_eq!((agreement.runs_seen, agreement.required), (1, 1));
        assert!(agreement.quorum);
        assert!(!agreement.advisory);
        assert!(report.blocks(false));
        assert_eq!(AgreementRule::Any.name(), "any");
        assert_eq!(AgreementRule::Majority.required(5), 3);
    }

    #[test]
    fn a_baseline_excluded_finding_is_not_a_quorum_hint() {
        let input: ReviewInput = serde_json::from_value(payload(17, 19, "swallowed")).unwrap();
        let mut report = ScoredReport::unscored(&input.findings);
        report.findings[0].gate = Some(blocking_gate());
        let fingerprint = scored_key(&report.findings[0]);
        report.findings[0].baseline_status = BaselineStatus::Known;
        // 2 of 4: no quorum, but the baseline already excludes the finding, so
        // the baseline, not the quorum, is why it does not block. It must not
        // be reported as a quorum hint.
        let runs = BTreeMap::from([(fingerprint, BTreeSet::from([1, 2]))]);
        annotate_agreement(&mut report, &runs, 4, AgreementRule::Majority, true);
        let agreement = report.findings[0].agreement.unwrap();
        assert!(!agreement.quorum);
        assert!(!agreement.advisory);
        assert!(!report.blocks(true));
    }

    /// A merged finding speaks with the members that named its rule: the
    /// message, the suggestion and the evidence of a member that filed the
    /// same lines under another rule are left out.
    #[test]
    fn a_merged_finding_takes_its_text_from_the_members_of_its_rule() {
        let mut other = finding(PatternId::EH02, 17, 19, "the payload is logged");
        other.rule_id = Some("R1".into());
        other.suggestion = Some("redact the payload".into());
        other.evidence[0].quote = "log(payload)".into();
        let mut first = finding(PatternId::EH02, 17, 19, "logged as a warning");
        first.rule_id = Some("R2".into());
        let mut second = finding(PatternId::EH02, 17, 19, "warning, not error");
        second.rule_id = Some("R2".into());
        let entries = vec![entry(other, 1), entry(first, 2), entry(second, 3)];
        let merged = merge_group(&entries, &[0, 1, 2]);
        assert_eq!(merged.rule_id.as_deref(), Some("R2"));
        assert_eq!(merged.message, "logged as a warning");
        assert_ne!(merged.suggestion.as_deref(), Some("redact the payload"));
        assert!(merged
            .evidence
            .iter()
            .all(|evidence| evidence.quote != "log(payload)"));
    }

    /// Two findings on the same lines that the dedup kept apart do not count
    /// each other's runs as agreement.
    #[test]
    fn findings_kept_apart_on_the_same_lines_keep_their_own_runs() {
        let mut leak = finding(PatternId::EH02, 17, 19, "the payload is logged");
        leak.rule_id = Some("R1".into());
        let mut label = finding(PatternId::EH02, 17, 19, "logged as a warning");
        label.rule_id = Some("R2".into());
        let entries = vec![
            entry(leak.clone(), 1),
            entry(label.clone(), 2),
            entry(label.clone(), 3),
        ];
        let runs = merged_runs(&entries, &[None, None, Some(1)]);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[&merged_key(&leak)], BTreeSet::from([1]));
        assert_eq!(runs[&merged_key(&label)], BTreeSet::from([2, 3]));
    }

    #[tokio::test]
    async fn the_rule_most_runs_named_decides_the_gate() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // R2 without a category: a finding only R2 claims is left to the
        // damage pass, which this run does not use.
        let fixture = std::fs::read_to_string(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/rules/error-handling.yaml"),
        )
        .unwrap();
        let (head, tail) = fixture.split_once("- id: R2").unwrap();
        let tail = tail.replacen("    damage: silent_failure\n", "", 1);
        let rules_path = output.path().join("rules.yaml");
        std::fs::write(&rules_path, format!("{head}- id: R2{tail}")).unwrap();
        let rules =
            crate::rules::LoadedRules::load(&rules_path, crate::scope::ReviewScope::ErrorHandling)
                .unwrap();

        let blocking = payload(17, 19, "commit failure is swallowed");
        let mut advisory = blocking.clone();
        advisory["findings"][0]["rule_id"] = json!("R2");
        // One run of three naming the rule with a category no longer decides
        // a finding the other two filed under another rule; two of three do.
        for (runs, blocks) in [
            (
                vec![advisory.clone(), advisory.clone(), blocking.clone()],
                false,
            ),
            (
                vec![blocking.clone(), advisory.clone(), blocking.clone()],
                true,
            ),
        ] {
            let provider = ScriptedProvider::new(runs, vec![]);
            let mut options = multi_options(repo.path(), output.path(), 3, DedupMode::Exact);
            options.review.rules = Some(rules.clone());
            let outcome = MultiReviewer::new(&provider).run(&options).await.unwrap();
            assert_eq!(outcome.report.findings.len(), 1);
            let finding = &outcome.report.findings[0];
            let gate = finding.gate.as_ref().unwrap();
            assert_eq!(gate.blocks(), blocks);
            // The gate's rule is the one the finding shows.
            assert_eq!(gate.rule_id, finding.rule_id);
            assert_eq!(outcome.run.blocking, blocks);
        }
    }

    #[tokio::test]
    async fn without_rules_and_without_damage_nothing_blocks() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let finding = payload(17, 19, "commit failure is swallowed");
        let provider = ScriptedProvider::new(vec![finding.clone(), finding.clone()], vec![]);
        let mut options = multi_options(repo.path(), output.path(), 2, DedupMode::Exact);
        options.review.rules = None;
        let outcome = MultiReviewer::new(&provider).run(&options).await.unwrap();
        assert_eq!(outcome.report.findings.len(), 1);
        assert!(outcome.report.findings[0].gate.is_none());
        assert!(!outcome.report.blocks(false));
        assert!(!outcome.run.blocking);
    }

    #[test]
    fn a_finding_without_rules_that_misses_the_quorum_is_a_hint() {
        let input: ReviewInput = serde_json::from_value(payload(17, 19, "swallowed")).unwrap();
        let mut report = ScoredReport::unscored(&input.findings);
        assert!(report.findings[0].gate.is_none());
        let runs = BTreeMap::from([(scored_key(&report.findings[0]), BTreeSet::from([1]))]);
        annotate_agreement(&mut report, &runs, 3, AgreementRule::Majority, false);
        let agreement = report.findings[0].agreement.unwrap();
        assert!(!agreement.quorum);
        assert!(agreement.advisory);
        assert!(!report.blocks(false));
    }

    #[tokio::test]
    async fn a_missing_baseline_in_a_multi_run_marks_every_finding_new() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![payload(17, 19, "swallowed"), payload(17, 19, "swallowed")],
            vec![],
        );
        let mut options = multi_options(repo.path(), output.path(), 2, DedupMode::Exact);
        options.review.baseline_path = Some(output.path().join("no-such-baseline.json"));
        let outcome = MultiReviewer::new(&provider).run(&options).await.unwrap();
        assert_eq!(outcome.report.findings.len(), 1);
        let markdown = std::fs::read_to_string(output.path().join("review.md")).unwrap();
        assert!(markdown.contains("Baseline: new: 1"), "{markdown}");
    }

    #[tokio::test]
    async fn a_finding_two_of_three_runs_reported_blocks_and_one_is_advisory() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let x = finding_of(payload(17, 19, "commit failure is swallowed"));
        let y = finding_of(payload_in("ledger.py", 3, 5, "swallowed commit", "pass"));
        // A third defect, far enough from X in a different pattern that only
        // the adjudication keeps them apart.
        let mut z_finding = payload_in("payment.py", 23, 28, "silent default", "return 1000");
        z_finding["findings"][0]["rule_id"] = serde_json::json!("R2");
        let z = finding_of(z_finding);
        let provider = ScriptedProvider::new(
            vec![
                json!({"findings": [x.clone(), y.clone()]}),
                json!({"findings": [x.clone()]}),
                json!({"findings": [z.clone()]}),
            ],
            vec![json!({"verdicts": [
                {"pair_id": "p000", "verdict": "same", "reason": "same commit call"},
                {"pair_id": "p001", "verdict": "different", "reason": "different defects"},
                {"pair_id": "p002", "verdict": "different", "reason": "different defects"}
            ]})],
        );
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                3,
                DedupMode::Llm,
            ))
            .await
            .unwrap();
        assert_eq!(outcome.report.findings.len(), 3);

        let x = by_anchor(&outcome.report, "payment.py", 17)
            .agreement
            .unwrap();
        assert_eq!((x.runs_seen, x.required), (2, 2));
        assert!(x.quorum && !x.advisory);

        let y = by_anchor(&outcome.report, "ledger.py", 3)
            .agreement
            .unwrap();
        assert_eq!((y.runs_seen, y.required), (1, 2));
        assert!(!y.quorum && y.advisory);

        let z = by_anchor(&outcome.report, "payment.py", 23)
            .agreement
            .unwrap();
        assert_eq!((z.runs_seen, z.required), (1, 2));
        assert!(!z.quorum && z.advisory);

        assert!(outcome.run.blocking);
        assert_eq!(outcome.run.agreement.blocking, 1);
        assert_eq!(outcome.run.agreement.advisory, 2);
        assert_eq!(outcome.run.agreement.rule, "strict_majority");
        assert_eq!(outcome.run.agreement.required, 2);

        // The hints are visible in every report, and the blocking finding stays
        // an error.
        let markdown = std::fs::read_to_string(output.path().join("review.md")).unwrap();
        assert!(markdown.contains("did not reach the run quorum"));
        assert!(markdown.contains("no quorum · **not blocking**"));
        let sarif: Value = serde_json::from_str(
            &std::fs::read_to_string(output.path().join("results.sarif")).unwrap(),
        )
        .unwrap();
        let results = sarif["runs"][0]["results"].as_array().unwrap();
        let find = |uri: &str, line: i64| {
            results
                .iter()
                .find(|result| {
                    result["locations"][0]["physicalLocation"]["artifactLocation"]["uri"] == uri
                        && result["locations"][0]["physicalLocation"]["region"]["startLine"] == line
                })
                .unwrap_or_else(|| panic!("no SARIF result for {uri}:{line}"))
        };
        let x = find("payment.py", 17);
        assert_eq!(x["level"], "error");
        assert_eq!(x["properties"]["advisory"], false);
        assert_eq!(x["properties"]["agreement"]["runsSeen"], 2);
        let z = find("payment.py", 23);
        assert_eq!(z["level"], "warning");
        assert_eq!(z["properties"]["advisory"], true);
        assert_eq!(find("ledger.py", 3)["level"], "warning");
    }

    #[tokio::test]
    async fn a_lone_finding_is_a_hint_and_the_exit_code_stays_zero() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        // One run finds a defect in payment.py, the other a different defect in
        // ledger.py. Neither is confirmed by the other run.
        let provider = ScriptedProvider::new(
            vec![
                payload(17, 19, "commit failure is swallowed"),
                payload_in("ledger.py", 3, 5, "swallowed commit", "pass"),
            ],
            vec![],
        );
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                2,
                DedupMode::Llm,
            ))
            .await
            .unwrap();
        assert_eq!(outcome.report.findings.len(), 2);
        for finding in &outcome.report.findings {
            let agreement = finding.agreement.unwrap();
            assert_eq!((agreement.runs_seen, agreement.required), (1, 2));
            assert!(agreement.advisory);
        }
        assert!(!outcome.run.blocking);
        assert_eq!(outcome.run.exit_code, 0);
        assert_eq!(outcome.run.agreement.advisory, 2);

        let records: Vec<Value> = std::fs::read_to_string(output.path().join("findings.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        for record in &records {
            assert_eq!(record["runs_seen"], 1);
            assert_eq!(record["runs_required"], 2);
            assert_eq!(record["agreement_quorum"], false);
            assert_eq!(record["advisory"], true);
        }
    }

    /// With the default `--agreement any` the same two lone findings block:
    /// each run's finding is in the union, and one run is enough.
    #[tokio::test]
    async fn with_the_default_agreement_a_lone_finding_blocks() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(
            vec![
                payload(17, 19, "commit failure is swallowed"),
                payload_in("ledger.py", 3, 5, "swallowed commit", "pass"),
            ],
            vec![],
        );
        let mut options = multi_options(repo.path(), output.path(), 2, DedupMode::Llm);
        options.agreement = AgreementRule::default();
        let outcome = MultiReviewer::new(&provider).run(&options).await.unwrap();
        assert_eq!(outcome.report.findings.len(), 2);
        for finding in &outcome.report.findings {
            let agreement = finding.agreement.unwrap();
            assert_eq!((agreement.runs_seen, agreement.required), (1, 1));
            assert!(agreement.quorum && !agreement.advisory);
        }
        assert!(outcome.run.blocking);
        assert_eq!(outcome.run.exit_code, 1);
        assert_eq!(outcome.run.agreement.rule, "any");
        assert_eq!(outcome.run.agreement.advisory, 0);
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/review/multi.rs:937.
    ///
    /// New findings carry no `pattern_id`, and `None == None`, so every pair in
    /// a file is a candidate however far apart: the window does nothing.
    #[test]
    fn far_apart_findings_without_a_pattern_are_not_candidates() {
        let mut near = finding(PatternId::EH02, 17, 19, "a");
        let mut far = finding(PatternId::EH02, 900, 901, "b");
        near.pattern_id = None;
        far.pattern_id = None;
        let entries = vec![entry(near, 1), entry(far, 2)];
        let pairs = candidate_pairs(&entries, DEFAULT_DEDUP_WINDOW);
        assert!(
            pairs.is_empty(),
            "lines 17 and 900 are far outside the window, yet paired: {pairs:?}"
        );
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/review/multi.rs:1344.
    ///
    /// Two conflicting verdicts for one pair are accepted, the last one winning,
    /// although the contract is exactly one verdict per pair.
    #[test]
    fn a_pair_judged_twice_is_refused() {
        let pairs = vec![(0, 1)];
        let duplicated = json!({"verdicts": [
            {"pair_id": "p000", "verdict": "different", "reason": "x"},
            {"pair_id": "p000", "verdict": "same", "reason": "y"}
        ]});
        let result = parse_verdicts(&duplicated, &pairs);
        assert!(result.is_err(), "accepted as {result:?}");
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/review/multi.rs:617.
    ///
    /// `build_union` numbers runs by position among the successful outcomes. With
    /// run 1 failed, the merged finding of runs 2 and 3 is recorded in
    /// `dedup.jsonl` as found by runs 1 and 2.
    #[tokio::test]
    async fn the_union_names_the_runs_that_reported_a_finding() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = FlakyProvider {
            inner: ScriptedProvider::new(
                vec![payload(17, 19, "a"), payload(17, 19, "c")],
                vec![json!({"verdicts": [
                    {"pair_id": "p000", "verdict": "same", "reason": "same"}
                ]})],
            ),
            calls: std::sync::Arc::new(std::sync::Mutex::new(0)),
            // Run 1's first call fails; runs 2 and 3 survive.
            fail_on: 1,
        };
        let outcome = MultiReviewer::new(&provider)
            .run(&multi_options(
                repo.path(),
                output.path(),
                3,
                DedupMode::Llm,
            ))
            .await
            .unwrap();
        assert_eq!(outcome.run.run_reports[0].status, "error");
        let audit = std::fs::read_to_string(output.path().join("dedup.jsonl")).unwrap();
        let clusters: Vec<Value> = audit
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|line| line["record"] == "cluster")
            .collect();
        assert_eq!(clusters.len(), 1, "{audit}");
        assert_eq!(
            clusters[0]["runs"],
            json!([2, 3]),
            "the failed run 1 is credited with a finding"
        );
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/review/multi.rs:806.
    ///
    /// When a later adjudication batch fails, the function returns before
    /// `save_cache`: the verdicts of the batches that succeeded, already paid
    /// for, are thrown away and are bought again on the next review.
    #[tokio::test]
    async fn verdicts_of_completed_batches_survive_a_later_failed_batch() {
        let repo = test_repo();
        let output = tempfile::tempdir().unwrap();
        let provider = FlakyProvider {
            inner: ScriptedProvider::new(
                vec![
                    payload(17, 19, "a"),
                    payload(18, 19, "b"),
                    payload(19, 19, "c"),
                ],
                vec![json!({"verdicts": [
                    {"pair_id": "p000", "verdict": "same", "reason": "same"}
                ]})],
            ),
            calls: std::sync::Arc::new(std::sync::Mutex::new(0)),
            // Three runs of two calls each, then the first adjudication batch
            // (call 7) succeeds and the second (call 8) fails.
            fail_on: 8,
        };
        let mut options = multi_options(repo.path(), output.path(), 3, DedupMode::Llm);
        options.dedup.batch = 1;
        let outcome = MultiReviewer::new(&provider).run(&options).await.unwrap();
        assert_eq!(outcome.run.dedup.status, "fallback");
        // One batch answered and billed, the next one failed.
        assert_eq!(outcome.run.dedup.usage.len(), 1);
        assert_eq!(outcome.run.dedup.batches, 2);
        let cache =
            std::fs::read_to_string(output.path().join("dedup-cache.jsonl")).unwrap_or_default();
        assert!(
            !cache.trim().is_empty(),
            "the verdict of the answered batch was not cached"
        );
    }
}
