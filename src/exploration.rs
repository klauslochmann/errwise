//! The exploration artefact.
//!
//! An exploration run looks at code and writes down what was seen: the
//! observations the model reported, how many runs reported each of them, and
//! what the counter-check said. It carries **no verdict** — no priority, no
//! blocking flag, no exit code worth gating on.
//!
//! That is the point. Anything that carries a verdict will eventually be used as
//! a gate, and an exploration run is not a gate: it is the raw material a
//! curation pass turns into the rules `review` applies. The full design is in
//! `docs/rule-lifecycle.md`; this module is the first step of it — the artefact,
//! without a change to what the pipeline finds.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::{ScoredFinding, ScoredReport};
use crate::providers::{ReviewProvider, SamplingOptions};
use crate::review::multi::DedupOptions;
use crate::review::multi::MultiRunReport;
use crate::review::ReviewOutcome;
use crate::review::{
    default_excludes, ArtefactMode, MultiReviewOptions, MultiReviewer, RefuteOptions, ReviewMode,
    ReviewOptions,
};
use crate::scope::ReviewScope;

/// Version of the `exploration.json` schema.
pub const SCHEMA_VERSION: u32 = 1;

/// What an exploration run is given. Its own options, not the review's: an
/// exploration has no rules, no gate and no baseline, and the type says so
/// instead of carrying fields it would always leave empty.
#[derive(Debug, Clone)]
pub struct ExploreOptions {
    pub repo: PathBuf,
    pub mode: ReviewMode,
    pub scope: Option<ReviewScope>,
    pub extend_prompt: Option<PathBuf>,
    pub policy_path: Option<PathBuf>,
    /// Where `exploration.json` goes. The pipeline's own record goes under
    /// `<output_dir>/diagnosis`.
    pub output_dir: PathBuf,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub max_file_bytes: usize,
    pub context_lines: usize,
    pub max_steps: usize,
    pub strict: bool,
    pub sampling: SamplingOptions,
    pub runs: usize,
    pub dedup: DedupOptions,
    pub refute: RefuteOptions,
}

/// What an exploration run produced: where the artefact is, and the counts a
/// caller prints. No verdict, no exit code.
#[derive(Debug, Clone)]
pub struct ExploreOutcome {
    pub path: PathBuf,
    pub runs_requested: usize,
    pub runs_completed: usize,
    pub runs_failed: usize,
    pub observations: usize,
    pub findings_total_across_runs: usize,
    pub merged_away: usize,
}

/// Run an exploration: the N runs, the union of what they saw, and the artefact.
///
/// The pipeline is the exploration's own. It shares the kernel with the review —
/// the selection, the turn, the union — but it applies no policy and no gate:
/// the findings are recorded as they were reported, with no priority.
pub async fn run(
    provider: &dyn ReviewProvider,
    dedup_provider: Option<&dyn ReviewProvider>,
    refute_provider: Option<&dyn ReviewProvider>,
    options: &ExploreOptions,
) -> Result<ExploreOutcome> {
    let exclude = if options.exclude.is_empty() {
        default_excludes()
    } else {
        options.exclude.clone()
    };
    // The review's options are the pipeline's own record here: no rules, no
    // gate, no baseline, and no scoring. The diagnosis artefacts land under
    // `<output_dir>/diagnosis` so `exploration.json` stands alone next to them.
    let review = ReviewOptions {
        repo: options.repo.clone(),
        mode: options.mode.clone(),
        scope: options.scope,
        extend_prompt: options.extend_prompt.clone(),
        policy_path: options.policy_path.clone(),
        output_dir: options.output_dir.join("diagnosis"),
        artefacts: ArtefactMode::Diagnosis,
        score: false,
        rules: None,
        baseline_path: None,
        include: options.include.clone(),
        exclude,
        max_file_bytes: options.max_file_bytes,
        context_lines: options.context_lines,
        fail_on: Vec::new(),
        baseline_aware: false,
        strict: options.strict,
        sampling: options.sampling.clone(),
        max_steps: options.max_steps,
        refute: options.refute.clone(),
    };
    let multi_options = MultiReviewOptions {
        review,
        runs: options.runs.max(1),
        dedup: options.dedup.clone(),
    };
    let mut reviewer = MultiReviewer::new(provider);
    if let Some(dedup_provider) = dedup_provider {
        reviewer = reviewer.with_dedup_provider(dedup_provider);
    }
    if let Some(refute_provider) = refute_provider {
        reviewer = reviewer.with_refute_provider(refute_provider);
    }
    let outcome = reviewer.run(&multi_options).await?;

    let document = ExplorationDocument::from_outcome(&outcome.report, &outcome.runs, &outcome.run);
    let path = document.write(&options.output_dir)?;

    Ok(ExploreOutcome {
        path,
        runs_requested: outcome.run.runs_requested,
        runs_completed: outcome.run.runs_completed,
        runs_failed: outcome.run.runs_failed,
        observations: outcome.report.findings.len(),
        findings_total_across_runs: outcome.run.findings_total_across_runs,
        merged_away: outcome.run.dedup.merged_away,
    })
}

/// Name of the artefact an exploration run writes.
pub const ARTIFACT: &str = "exploration.json";

const KIND: &str = "errwise-exploration";

/// One `exploration.json`: what the runs saw, and how uncertain they were.
///
/// Deliberately absent from every observation below: `priority`, `blocking`,
/// `advisory`, a quorum flag — anything whose value could be read as "this
/// should stop a build". The agreement is recorded as `support`, which says how
/// many runs reported something without saying whether that is enough.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExplorationDocument {
    /// Always `errwise-exploration`. A `String` rather than a `&'static str`,
    /// because curation reads these files back and a borrowed literal cannot be
    /// deserialized.
    pub kind: String,
    pub schema_version: u32,
    pub started_at: String,
    pub finished_at: String,
    pub scope: String,
    pub prompt_id: String,
    pub prompt_sha256: String,
    pub model: String,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoRef>,
    pub runs: Vec<RunRef>,
    pub observations: Vec<Observation>,
}

/// Which commit and tree the runs read, when the repository is a git work tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoRef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
}

/// One completed run, without its verdicts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRef {
    pub index: usize,
    pub status: String,
    pub duration_ms: u128,
    pub observations: usize,
}

/// One observation: what the model reported, and the labels curation reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    pub id: String,
    pub fingerprint: String,
    pub reported: Reported,
    pub derived: DerivedFacts,
    pub support: Support,
    /// The model's own classification, as today's submission still asks for it.
    ///
    /// It is not a rule id: the submission still uses the free `EH`/`RE`
    /// taxonomy, which was demonstrably unstable across runs. Recorded so
    /// curation can see what the model thought, not so that anything depends on
    /// it. It disappears when the submission shrinks to the rule id.
    pub observed_pattern: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refutation: Option<RefutationView>,
}

/// What the model reported: a location it can be held to, a quote that is
/// checked against the line, and prose nothing machine-reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reported {
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub quote: String,
    pub note: String,
}

/// Facts the tool established, each with the analyser that established it.
///
/// All three are `unknown` with no source until the analysers exist. They are
/// the only facts left that a rule can be softened by: `exposure`,
/// `data_class` and `blast_radius` only ever drove `P0`/`P1`, and the two-level
/// gate does not need them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DerivedFacts {
    pub observability: FactView,
    pub test_covers_path: FactView,
    pub recoverability: FactView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactView {
    pub value: String,
    /// The analyser that established the value, or `None` for `unknown`.
    pub source: Option<String>,
}

/// How many runs reported this observation.
///
/// `seen` and `of` are the agreement record and are authoritative. `runs` names
/// the runs, derived by matching each run's own findings against this one; it is
/// empty when the dedup clustered findings of different shapes together and the
/// membership can no longer be read off. Nothing here says whether the count is
/// enough — that is a gate decision and does not belong in this artefact.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Support {
    pub runs: Vec<usize>,
    pub seen: usize,
    pub of: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefutationView {
    pub attempted: bool,
    pub verdict: String,
    pub reason: String,
}

impl ExplorationDocument {
    /// Build the artefact from a completed multi-run exploration.
    pub fn from_outcome(
        report: &ScoredReport,
        runs: &[ReviewOutcome],
        run: &MultiRunReport,
    ) -> Self {
        let environment = &run.environment;
        let runs_seen: Vec<RunRef> = run
            .run_reports
            .iter()
            .map(|summary| RunRef {
                index: summary.index,
                status: summary.status.clone(),

                duration_ms: summary.duration_ms,
                observations: summary.findings,
            })
            .collect();

        let observations = report
            .findings
            .iter()
            .enumerate()
            .map(|(index, finding)| Observation::from_finding(index + 1, finding, runs, run))
            .collect();

        Self {
            kind: KIND.to_string(),
            schema_version: SCHEMA_VERSION,
            started_at: environment.started_at.clone(),
            finished_at: environment.finished_at.clone(),
            scope: environment.scope.clone(),
            prompt_id: environment.prompt_id.clone(),
            prompt_sha256: environment.agentic_prompt_sha256.clone(),
            model: environment.requested_model.clone(),
            mode: run.mode.clone(),
            repo: Some(RepoRef {
                head: environment.repo_head.clone(),
                tree: environment.repo_tree.clone(),
            }),
            runs: runs_seen,
            observations,
        }
    }

    /// Write the artefact into `dir`, returning the path it wrote.
    pub fn write(&self, dir: &Path) -> Result<PathBuf> {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let path = dir.join(ARTIFACT);
        let mut bytes = serde_json::to_vec_pretty(self).context("serialize exploration.json")?;
        bytes.push(b'\n');
        std::fs::write(&path, bytes).with_context(|| format!("write {}", path.display()))?;
        Ok(path)
    }
}

impl Observation {
    fn from_finding(
        number: usize,
        finding: &ScoredFinding,
        runs: &[ReviewOutcome],
        run: &MultiRunReport,
    ) -> Self {
        let agreement = finding.agreement;
        Self {
            id: format!("obs-{number:04}"),
            fingerprint: finding.fingerprint.clone(),
            reported: Reported {
                path: finding.path.clone(),
                line_start: finding.line_start,
                line_end: finding.line_end,
                quote: quote_for(finding),
                note: finding.message.clone(),
            },
            derived: DerivedFacts {
                observability: unknown_fact(),
                test_covers_path: unknown_fact(),
                recoverability: unknown_fact(),
            },
            support: Support {
                runs: supporting_runs(finding, runs),
                seen: agreement.map(|a| a.runs_seen).unwrap_or(0),
                of: agreement
                    .map(|a| a.runs_total)
                    .unwrap_or(run.runs_completed),
            },
            observed_pattern: finding.pattern_id.as_str().to_string(),
            refutation: finding
                .refutation
                .as_ref()
                .map(|refutation| RefutationView {
                    attempted: true,
                    verdict: refutation.verdict.clone(),
                    reason: refutation.reason.clone(),
                }),
        }
    }
}

fn unknown_fact() -> FactView {
    FactView {
        value: "unknown".into(),
        source: None,
    }
}

/// The quote a reader can check against the reported line.
///
/// Prefer an evidence entry on the reported range; fall back to the first one,
/// which is what the submission offered as its strongest support.
fn quote_for(finding: &ScoredFinding) -> String {
    finding
        .evidence
        .iter()
        .find(|evidence| {
            evidence.path == finding.path
                && overlaps(
                    evidence.line,
                    evidence.line,
                    finding.line_start,
                    finding.line_end,
                )
        })
        .or_else(|| finding.evidence.first())
        .map(|evidence| evidence.quote.clone())
        .unwrap_or_default()
}

/// The runs that reported this observation themselves.
fn supporting_runs(finding: &ScoredFinding, runs: &[ReviewOutcome]) -> Vec<usize> {
    runs.iter()
        .enumerate()
        .filter(|(_, outcome)| {
            outcome.raw.findings.iter().any(|own| {
                own.fingerprint() == finding.fingerprint
                    || (own.path == finding.path
                        && own.pattern_id == finding.pattern_id
                        && overlaps(
                            own.line_start,
                            own.line_end,
                            finding.line_start,
                            finding.line_end,
                        ))
            })
        })
        .map(|(index, _)| index + 1)
        .collect()
}

fn overlaps(a_start: usize, a_end: usize, b_start: usize, b_end: usize) -> bool {
    a_start <= b_end && b_start <= a_end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_is_inclusive() {
        assert!(overlaps(5, 5, 1, 5));
        assert!(overlaps(1, 5, 5, 5));
        assert!(overlaps(1, 10, 4, 5));
        assert!(!overlaps(1, 4, 5, 9));
    }

    /// The invariant of the whole artefact: no field a gate could be built on.
    #[test]
    fn the_artefact_carries_no_verdict() {
        let document = ExplorationDocument {
            kind: KIND.to_string(),
            schema_version: SCHEMA_VERSION,
            started_at: "2026-12-08T18:45:33Z".into(),
            finished_at: "2026-12-08T18:48:52Z".into(),
            scope: "error-handling".into(),
            prompt_id: "error-handling-v2".into(),
            prompt_sha256: "sha256:aaa".into(),
            model: "deepseek/deepseek-v4.1-flash".into(),
            mode: "repo".into(),
            repo: Some(RepoRef {
                head: Some("18494dd".into()),
                tree: Some("sha256:bbb".into()),
            }),
            runs: vec![RunRef {
                index: 1,
                status: "ok".into(),
                duration_ms: 198_709,
                observations: 3,
            }],
            observations: vec![Observation {
                id: "obs-0001".into(),
                fingerprint: "src/config.rs:EH02:561".into(),
                reported: Reported {
                    path: "src/config.rs".into(),
                    line_start: 561,
                    line_end: 563,
                    quote: "std::fs::read_to_string(model_choice_file())".into(),
                    note: "The I/O error is discarded with .ok().".into(),
                },
                derived: DerivedFacts {
                    observability: unknown_fact(),
                    test_covers_path: unknown_fact(),
                    recoverability: unknown_fact(),
                },
                support: Support {
                    runs: vec![1],
                    seen: 3,
                    of: 3,
                },
                observed_pattern: "EH02".into(),
                refutation: Some(RefutationView {
                    attempted: true,
                    verdict: "stands".into(),
                    reason: "the read error is dropped".into(),
                }),
            }],
        };

        let json = serde_json::to_value(&document).unwrap();
        let text = json.to_string();
        for forbidden in [
            "priority",
            "blocking",
            "advisory",
            "exit_code",
            "quorum",
            "disposition",
            "severity",
            "confidence",
        ] {
            assert!(
                !text.contains(forbidden),
                "exploration.json must not carry `{forbidden}`"
            );
        }
        assert_eq!(json["kind"], KIND);
        assert_eq!(json["schema_version"], SCHEMA_VERSION);
        assert_eq!(json["observations"][0]["support"]["seen"], 3);
    }
}
