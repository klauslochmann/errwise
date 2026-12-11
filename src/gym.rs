//! Errwise gym: a synthetic review target with known error-handling and reliability labels.
//!
//! This is deliberately a benchmark, not a lint test. The fixture files under
//! `tests/fixtures/gym/src/` contain both seeded defects and benign error
//! handling and reliability, and `cases.json` says which is which. The bench reproduces the
//! only question the historical campaigns could not answer: how many findings
//! are real, and how many real defects are missed?

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::ScoredReport;
use crate::review::{
    default_excludes, DedupOptions, MultiReviewOptions, MultiReviewer, ReviewMode, ReviewOptions,
    Reviewer,
};
use crate::scope::ReviewScope;

pub const DEFAULT_CASES: &str = include_str!("../tests/fixtures/gym/cases.json");
const FIXTURE_FILES: &[(&str, &str)] = &[
    (
        "src/api.rs",
        include_str!("../tests/fixtures/gym/src/api.rs"),
    ),
    (
        "src/config_loader.rs",
        include_str!("../tests/fixtures/gym/src/config_loader.rs"),
    ),
    (
        "src/errors.rs",
        include_str!("../tests/fixtures/gym/src/errors.rs"),
    ),
    (
        "src/http_gateway.rs",
        include_str!("../tests/fixtures/gym/src/http_gateway.rs"),
    ),
    (
        "src/parse_utils.rs",
        include_str!("../tests/fixtures/gym/src/parse_utils.rs"),
    ),
    (
        "src/pipeline.rs",
        include_str!("../tests/fixtures/gym/src/pipeline.rs"),
    ),
    (
        "src/reliability.rs",
        include_str!("../tests/fixtures/gym/src/reliability.rs"),
    ),
    (
        "src/store.rs",
        include_str!("../tests/fixtures/gym/src/store.rs"),
    ),
    (
        "src/worker.rs",
        include_str!("../tests/fixtures/gym/src/worker.rs"),
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseKind {
    Defect,
    Benign,
}

impl CaseKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Defect => "defect",
            Self::Benign => "benign",
        }
    }
}

/// One known-answer case: a line range in a fixture and the truth about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Case {
    pub id: String,
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub kind: CaseKind,
    #[serde(default)]
    pub pattern_id: Option<String>,
    #[serde(default)]
    pub note: String,
    /// Scopes for which this case is not a valid target or false-positive
    /// check. The corpus stays one file; each scope only grades its own
    /// vocabulary, so an EH run is not penalised for missing RE cases and a
    /// reliability run is not penalised for missing EH cases.
    #[serde(default)]
    pub not_applicable: Vec<ReviewScope>,
}

impl Case {
    pub fn applies_to(&self, scope: ReviewScope) -> bool {
        !self.not_applicable.contains(&scope)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cases {
    pub version: u32,
    #[serde(default)]
    pub description: String,
    pub cases: Vec<Case>,
}

impl Cases {
    pub fn parse(text: &str) -> Result<Self> {
        let cases: Self = serde_json::from_str(text).context("parse gym cases")?;
        cases.validate()?;
        Ok(cases)
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        match path {
            Some(path) => Self::parse(
                &std::fs::read_to_string(path)
                    .with_context(|| format!("read cases {}", path.display()))?,
            ),
            None => Self::parse(DEFAULT_CASES),
        }
    }

    fn validate(&self) -> Result<()> {
        if self.cases.is_empty() {
            bail!("the gym needs at least one case");
        }
        let mut seen = std::collections::BTreeSet::new();
        for case in &self.cases {
            if case.id.trim().is_empty() || !seen.insert(case.id.as_str()) {
                bail!("duplicate or empty case id {:?}", case.id);
            }
            if case.line_start == 0 || case.line_end < case.line_start {
                bail!("invalid line range in case {}", case.id);
            }
            if case.kind == CaseKind::Defect && case.pattern_id.is_none() {
                bail!("defect case {} has no expected pattern_id", case.id);
            }
            if case.kind == CaseKind::Benign && case.pattern_id.is_some() {
                bail!(
                    "benign case {} must not have an expected pattern_id",
                    case.id
                );
            }
        }
        Ok(())
    }

    pub fn counts(&self) -> (usize, usize) {
        let defects = self
            .cases
            .iter()
            .filter(|case| case.kind == CaseKind::Defect)
            .count();
        (defects, self.cases.len() - defects)
    }
}

/// Write the embedded fixture tree as an initialised, committed git repo.
///
/// A review requires a git repo and honours `.gitignore`/tracked files, so the
/// gym prepares its own instead of pointing at the Errwise work tree (which
/// would review the fixture *and* the whole project).
pub fn prepare_repo(dir: &Path) -> Result<()> {
    prepare_repo_for_scope(dir, ReviewScope::default())
}

pub fn prepare_repo_for_scope(dir: &Path, _scope: ReviewScope) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("create gym repo {}", dir.display()))?;
    let git = |args: &[&str]| -> Result<()> {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .with_context(|| format!("run git {args:?}"))?;
        if !status.success() {
            bail!("git {args:?} failed");
        }
        Ok(())
    };
    let fresh = !dir.join(".git").is_dir();
    if fresh {
        git(&["init", "-q"])?;
        git(&["config", "user.email", "gym@errwise.invalid"])?;
        git(&["config", "user.name", "Errwise Gym"])?;
        git(&["config", "commit.gpgsign", "false"])?;
    }
    for (relative, text) in FIXTURE_FILES {
        let path = dir.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, text).with_context(|| format!("write {}", path.display()))?;
    }
    std::fs::write(dir.join("cases.json"), DEFAULT_CASES)?;
    if fresh {
        git(&["add", "."])?;
        git(&[
            "commit",
            "-q",
            "-m",
            "gym fixture: seeded error handling and reliability",
        ])?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FindingHit {
    pub id: String,
    pub pattern_id: String,
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    pub case_id: String,
    pub finding_id: String,
    pub pattern_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaseOutcome {
    pub id: String,
    pub kind: CaseKind,
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub detected: bool,
    pub hits: Vec<Hit>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GymMetrics {
    /// Defect cases with at least one overlapping finding.
    pub true_positive_cases: usize,
    pub false_negative_cases: usize,
    pub false_positive_cases: usize,
    pub true_negative_cases: usize,
    /// Findings that overlapped at least one case of the right kind.
    pub valid_findings: usize,
    /// Findings that did not overlap any case of the selected scope.
    pub unscored_findings: usize,
    /// Findings that overlapped at least one seeded defect.
    pub defect_findings: usize,
    /// Findings that overlapped at least one benign case.
    pub benign_findings: usize,
    /// Share of the graded findings that overlap a seeded defect.
    ///
    /// A finding on a case of another scope is out of scope, not wrong. A
    /// finding that overlaps no known case at all is unknown and counts against
    /// precision, so a review cannot look better just because the answer key is
    /// incomplete.
    pub precision: f64,
    pub recall: f64,
    pub f1: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GymReport {
    /// Scope that was graded; `all` grades every case.
    #[serde(default = "default_gym_scope")]
    pub scope: String,
    pub cases_total: usize,
    pub defects_total: usize,
    pub benign_total: usize,
    pub findings_total: usize,
    pub metrics: GymMetrics,
    pub false_positives: Vec<CaseOutcome>,
    pub false_negatives: Vec<CaseOutcome>,
    pub unscored: Vec<FindingHit>,
    pub cases: Vec<CaseOutcome>,
}

fn overlaps(
    path_a: &str,
    start_a: usize,
    end_a: usize,
    path_b: &str,
    start_b: usize,
    end_b: usize,
) -> bool {
    path_a == path_b && start_a <= end_b && start_b <= end_a
}

fn default_gym_scope() -> String {
    ReviewScope::All.as_str().into()
}

fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

/// Grade a scored report against the known labels.
///
/// Matching is interval overlap, not an exact line number: a review should get
/// credit for a defect whose expression spans several lines, and a finding may
/// be reported at a different line of the same expression. The patterns are
/// scored separately, as a stricter diagnostic.
pub fn score_report(cases: &Cases, report: &ScoredReport) -> GymReport {
    score_report_for_scope(cases, report, ReviewScope::All)
}

/// Grade only the cases that apply to the selected scope. A finding on a case
/// marked `not_applicable` is reported as unscored, never as a true or false
/// positive: the scope was not asked to find it. It does not count against
/// precision either. A finding that overlaps no known case at all does.
pub fn score_report_for_scope(
    cases: &Cases,
    report: &ScoredReport,
    scope: ReviewScope,
) -> GymReport {
    let applicable = Cases {
        version: cases.version,
        description: cases.description.clone(),
        cases: cases
            .cases
            .iter()
            .filter(|case| case.applies_to(scope))
            .cloned()
            .collect(),
    };
    let mut graded = score_report_inner(&applicable, report, Some(cases), Some(scope));
    graded.scope = scope.as_str().into();
    graded
}

fn score_report_inner(
    cases: &Cases,
    report: &ScoredReport,
    all_cases: Option<&Cases>,
    scope: Option<ReviewScope>,
) -> GymReport {
    let mut outcomes = Vec::with_capacity(cases.cases.len());
    let mut false_positives = Vec::new();
    let mut false_negatives = Vec::new();
    let mut matched_finding = vec![false; report.findings.len()];

    for case in &cases.cases {
        let hits: Vec<Hit> = report
            .findings
            .iter()
            .enumerate()
            .filter(|(index, finding)| {
                let overlaps = overlaps(
                    &case.path,
                    case.line_start,
                    case.line_end,
                    &finding.path,
                    finding.line_start,
                    finding.line_end,
                );
                if overlaps {
                    matched_finding[*index] = true;
                }
                overlaps
            })
            .map(|(_, finding)| Hit {
                case_id: case.id.clone(),
                finding_id: finding.fingerprint.clone(),
                pattern_id: finding
                    .pattern_id
                    .map(|p| p.as_str())
                    .unwrap_or("")
                    .to_string(),
            })
            .collect();
        let detected = !hits.is_empty();
        let outcome = CaseOutcome {
            id: case.id.clone(),
            kind: case.kind,
            path: case.path.clone(),
            line_start: case.line_start,
            line_end: case.line_end,
            detected,
            hits,
        };
        match case.kind {
            CaseKind::Defect if !detected => false_negatives.push(outcome.clone()),
            CaseKind::Benign if detected => false_positives.push(outcome.clone()),
            _ => {}
        }
        outcomes.push(outcome);
    }

    let true_positive_cases = cases
        .cases
        .iter()
        .zip(&outcomes)
        .filter(|(case, outcome)| case.kind == CaseKind::Defect && outcome.detected)
        .count();
    let false_positive_cases = false_positives.len();
    let false_negative_cases = false_negatives.len();
    let true_negative_cases = outcomes
        .iter()
        .filter(|outcome| outcome.kind == CaseKind::Benign && !outcome.detected)
        .count();
    let valid_findings = matched_finding.iter().filter(|matched| **matched).count();
    let unscored_findings = report.findings.len() - valid_findings;
    // A finding on a case the selected scope was not asked about is neither
    // correct nor incorrect: it is out of scope. Only findings that overlap no
    // known case at all are unknown and count against precision.
    let out_of_scope_findings = match (all_cases, scope) {
        (Some(all), Some(scope)) => report
            .findings
            .iter()
            .enumerate()
            .filter(|(index, finding)| {
                !matched_finding[*index]
                    && all.cases.iter().any(|case| {
                        !case.applies_to(scope)
                            && overlaps(
                                &case.path,
                                case.line_start,
                                case.line_end,
                                &finding.path,
                                finding.line_start,
                                finding.line_end,
                            )
                    })
            })
            .count(),
        _ => 0,
    };
    let unknown_findings = unscored_findings - out_of_scope_findings;
    let mut defect_findings = 0;
    let mut benign_findings = 0;
    for finding in &report.findings {
        let mut hit_defect = false;
        let mut hit_benign = false;
        for case in &cases.cases {
            if overlaps(
                &case.path,
                case.line_start,
                case.line_end,
                &finding.path,
                finding.line_start,
                finding.line_end,
            ) {
                match case.kind {
                    CaseKind::Defect => hit_defect = true,
                    CaseKind::Benign => hit_benign = true,
                }
            }
        }
        if hit_defect {
            defect_findings += 1;
        }
        if hit_benign {
            benign_findings += 1;
        }
    }
    let precision = ratio(
        defect_findings,
        defect_findings + benign_findings + unknown_findings,
    );
    let recall = ratio(
        true_positive_cases,
        true_positive_cases + false_negative_cases,
    );
    let f1 = if precision + recall == 0.0 {
        0.0
    } else {
        2.0 * precision * recall / (precision + recall)
    };

    GymReport {
        scope: ReviewScope::All.as_str().into(),
        cases_total: cases.cases.len(),
        defects_total: true_positive_cases + false_negative_cases,
        benign_total: true_negative_cases + false_positive_cases,
        findings_total: report.findings.len(),
        metrics: GymMetrics {
            true_positive_cases,
            false_negative_cases,
            false_positive_cases,
            true_negative_cases,
            valid_findings,
            unscored_findings,
            defect_findings,
            benign_findings,
            precision,
            recall,
            f1,
        },
        false_positives,
        false_negatives,
        unscored: report
            .findings
            .iter()
            .enumerate()
            .filter(|(index, _)| !matched_finding[*index])
            .map(|(_, finding)| FindingHit {
                id: finding.fingerprint.clone(),
                pattern_id: finding
                    .pattern_id
                    .map(|p| p.as_str())
                    .unwrap_or("")
                    .to_string(),
                path: finding.path.clone(),
                line_start: finding.line_start,
                line_end: finding.line_end,
            })
            .collect(),
        cases: outcomes,
    }
}

#[derive(Debug, Clone)]
pub struct GymRunOptions {
    pub repo_dir: PathBuf,
    pub output_dir: PathBuf,
    pub cases_path: Option<PathBuf>,
    /// Scope to review and score. `None` uses the stable default.
    pub scope: Option<crate::scope::ReviewScope>,
    /// Extra review rules appended after the built-in prompt. Set so a run can
    /// measure whether a language-specific rule actually helps against the
    /// known-answer corpus, rather than only being used in production.
    pub extend_prompt: Option<PathBuf>,
    pub provider: crate::model::ProviderKind,
    pub model: String,
    pub temperature: Option<f64>,
    pub provider_slug: Option<String>,
    pub no_reasoning: bool,
    pub max_steps: usize,
    pub runs: usize,
    pub max_file_bytes: usize,
}

pub async fn run(options: GymRunOptions) -> Result<GymReport> {
    let scope = options.scope.unwrap_or_default();
    prepare_repo_for_scope(&options.repo_dir, scope)?;
    let cases = Cases::load(options.cases_path.as_deref())?;
    let sampling = crate::providers::sampling_from_env(
        options.provider,
        options.temperature,
        options.provider_slug,
        options.no_reasoning,
    )?;
    let provider =
        crate::providers::make_provider(options.provider, options.model, sampling.clone())?;
    let review_options = ReviewOptions {
        repo: options.repo_dir,
        mode: ReviewMode::Repo,
        scope: options.scope,
        phase: crate::scope::PromptPhase::Review,
        extend_prompt: options.extend_prompt,
        output_dir: options.output_dir,
        // The gym measures quality against an answer key; it reads the run's
        // own artefacts, so it keeps the gate set.
        artefacts: crate::review::ArtefactMode::Gate,
        rules: None,
        baseline_path: None,
        // Review the seeded source only. The cases file is the answer key and
        // must never be part of the review input.
        include: vec!["src/**".into()],
        exclude: default_excludes(),
        max_file_bytes: options.max_file_bytes,
        context_lines: 30,
        strict: false,
        baseline_aware: false,
        sampling,
        max_steps: options.max_steps,
        refute: crate::review::RefuteOptions::default(),
        // The benchmark pins the unit mode: its numbers are only comparable
        // against runs that selected the same way.
        units: crate::units::UnitPlan::off(),
    };
    let scored = if options.runs <= 1 {
        Reviewer::new(&provider).run(&review_options).await?.report
    } else {
        let reviewer = MultiReviewer::new(&provider);
        reviewer
            .run(&MultiReviewOptions {
                review: review_options,
                runs: options.runs,
                dedup: DedupOptions {
                    mode: crate::review::DedupMode::Exact,
                    ..DedupOptions::default()
                },
            })
            .await?
            .report
    };
    Ok(score_report_for_scope(&cases, &scored, scope))
}

/// Human-readable summary of one gym run.
pub fn render_summary(report: &GymReport) -> String {
    let metrics = &report.metrics;
    let mut out = String::new();
    out.push_str(&format!(
        "Errwise gym · scope {} · {} seeded defects, {} benign cases\n",
        report.scope, report.defects_total, report.benign_total
    ));
    out.push_str(&format!(
        "findings: {} ({} on seeded defects, {} on benign, {} outside known cases)\n",
        report.findings_total,
        metrics.defect_findings,
        metrics.benign_findings,
        metrics.unscored_findings
    ));
    out.push_str(&format!(
        "defect cases: {} found, {} missed · benign cases: {} wrongly flagged, {} clean\n",
        metrics.true_positive_cases,
        metrics.false_negative_cases,
        metrics.false_positive_cases,
        metrics.true_negative_cases
    ));
    out.push_str(&format!(
        "precision {:.3} · recall {:.3} · F1 {:.3}\n",
        metrics.precision, metrics.recall, metrics.f1
    ));
    if !report.false_positives.is_empty() {
        out.push_str("\nFalse positives (a benign case the review flagged):\n");
        for case in &report.false_positives {
            out.push_str(&format!(
                "  {} {}:{}-{}\n",
                case.id, case.path, case.line_start, case.line_end
            ));
            for hit in &case.hits {
                out.push_str(&format!(
                    "    {}: {} at {}:{}-{}\n",
                    hit.pattern_id, hit.finding_id, case.path, case.line_start, case.line_end
                ));
            }
        }
    }
    if !report.false_negatives.is_empty() {
        out.push_str("\nFalse negatives (a seeded defect the review missed):\n");
        for case in &report.false_negatives {
            out.push_str(&format!(
                "  {} {}:{}-{}\n",
                case.id, case.path, case.line_start, case.line_end
            ));
        }
    }
    if !report.unscored.is_empty() {
        out.push_str("\nFindings outside known cases (not scored for or against):\n");
        for finding in &report.unscored {
            out.push_str(&format!(
                "  {} {}:{}-{} {}\n",
                finding.pattern_id, finding.path, finding.line_start, finding.line_end, finding.id
            ));
        }
    }
    out
}

/// Stable machine-readable view of the per-case verdicts.
pub fn outcomes_by_id(report: &GymReport) -> BTreeMap<String, bool> {
    report
        .cases
        .iter()
        .map(|case| (case.id.clone(), case.detected))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Evidence, ScoredFinding, ScoredReport};

    fn scored(findings: Vec<ScoredFinding>) -> ScoredReport {
        ScoredReport { findings }
    }

    fn finding(path: &str, start: usize, end: usize, pattern: crate::PatternId) -> ScoredFinding {
        ScoredFinding {
            fingerprint: format!("{path}:{pattern}:{start}-{end}"),
            pattern_id: Some(pattern),
            path: path.into(),
            line_start: start,
            line_end: end,
            baseline_status: crate::model::BaselineStatus::New,
            rule_id: None,
            gate: None,
            message: "test".into(),
            suggestion: None,
            evidence: Vec::<Evidence>::new(),
            confidence: 0.5,
            agreement: None,
            refutation: None,
        }
    }

    #[test]
    fn bundled_cases_are_valid_and_balanced() {
        let cases = Cases::parse(DEFAULT_CASES).unwrap();
        let (defects, benign) = cases.counts();
        assert_eq!(defects, 83);
        assert_eq!(benign, 58);
        assert_eq!(defects + benign, 141);
    }

    #[test]
    fn every_case_points_at_its_fixture_and_matches_kind() {
        let cases = Cases::parse(DEFAULT_CASES).unwrap();
        for case in &cases.cases {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/gym")
                .join(&case.path);
            let text = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            assert!(
                case.line_end <= lines.len(),
                "{}: {}-{} outside {} lines",
                case.id,
                case.line_start,
                case.line_end,
                lines.len()
            );
            let selected = lines[case.line_start - 1..case.line_end].join("\n");
            // A benign twin is allowed to look harmless; that is the point of
            // the negative cases. A defect must sit on a construct that can
            // actually fail, otherwise the label would be wrong.
            let suspicious = case.kind == CaseKind::Benign
                || [
                    "unwrap",
                    "unwrap_or",
                    "let _",
                    ".send(",
                    ".upload(",
                    "?",
                    ".ok()",
                    "Err(_)",
                    "filter_map(Result::ok)",
                    "if let Err",
                    "map_err(|_|",
                    "else {",
                    "panic!(",
                    "is_ok()",
                    "from_utf8_lossy",
                    "saturating_add",
                    "log::",
                    "Err(error)",
                    "Err(_) =>",
                    "for _attempt",
                    "loop {",
                    "reqwest::get",
                    ".lock()",
                    "Vec::new()",
                    "counter.value",
                    ".is_ok()",
                    "idempotency_key",
                    ".timeout(",
                    "unsafe",
                    "fetch_add",
                ]
                .iter()
                .any(|needle| selected.contains(needle));
            assert!(
                suspicious,
                "{} has no reviewable failure or reliability shape",
                case.id
            );
            if let Some(expected) = &case.pattern_id {
                assert!(
                    expected.starts_with("EH") || expected.starts_with("RE"),
                    "{}: {expected}",
                    case.id
                );
            }
        }
    }

    #[test]
    fn scoring_counts_seeded_hits_benign_hits_and_misses() {
        let cases = Cases::parse(
            r#"{
              "version": 1,
              "cases": [
                {"id":"d1","path":"src/a.rs","line_start":2,"line_end":2,"kind":"defect","pattern_id":"EH02"},
                {"id":"d2","path":"src/a.rs","line_start":4,"line_end":5,"kind":"defect","pattern_id":"EH03"},
                {"id":"b1","path":"src/a.rs","line_start":7,"line_end":7,"kind":"benign"}
              ]
            }"#,
        )
        .unwrap();
        let report = scored(vec![
            finding("src/a.rs", 2, 2, crate::PatternId::EH02),
            // Falls on the seeded defect but classifies it differently.
            finding("src/a.rs", 5, 5, crate::PatternId::EH07),
            // A false positive on a deliberately benign construct.
            finding("src/a.rs", 7, 7, crate::PatternId::EH01),
            // Outside the known cases: reported, not scored.
            finding("src/other.rs", 1, 1, crate::PatternId::EH12),
        ]);
        let scored = score_report(&cases, &report);
        assert_eq!(scored.metrics.true_positive_cases, 2);
        assert_eq!(scored.metrics.false_negative_cases, 0);
        assert_eq!(scored.metrics.false_positive_cases, 1);
        assert_eq!(scored.metrics.true_negative_cases, 0);
        assert_eq!(scored.metrics.defect_findings, 2);
        assert_eq!(scored.metrics.benign_findings, 1);
        assert_eq!(scored.metrics.unscored_findings, 1);
        // The finding outside every known case now counts against precision.
        assert!((scored.metrics.precision - 2.0 / 4.0).abs() < 1e-9);
        assert_eq!(scored.metrics.recall, 1.0);
        assert_eq!(scored.false_positives[0].id, "b1");
    }

    #[test]
    fn another_scopes_cases_are_out_of_scope_not_unknown() {
        let cases = Cases::parse(
            r#"{
              "version": 1,
              "cases": [
                {"id":"eh","path":"src/a.rs","line_start":2,"line_end":2,"kind":"defect","pattern_id":"EH02","not_applicable":["reliability"]},
                {"id":"re","path":"src/a.rs","line_start":9,"line_end":9,"kind":"defect","pattern_id":"RE13","not_applicable":["error-handling"]}
              ]
            }"#,
        )
        .unwrap();
        let report = scored(vec![
            finding("src/a.rs", 2, 2, crate::PatternId::EH02),
            // A real reliability defect, but this run asked for error-handling.
            finding("src/a.rs", 9, 9, crate::PatternId::RE13),
            // A finding in code no case labels at all.
            finding("src/other.rs", 1, 1, crate::PatternId::EH12),
        ]);
        let scored = score_report_for_scope(&cases, &report, ReviewScope::ErrorHandling);
        assert_eq!(scored.cases_total, 1);
        assert_eq!(scored.metrics.unscored_findings, 2);
        assert_eq!(scored.metrics.defect_findings, 1);
        // Only the unknown finding counts against precision, not the RE case.
        assert!((scored.metrics.precision - 1.0 / 2.0).abs() < 1e-9);
        assert_eq!(scored.metrics.recall, 1.0);
    }

    #[test]
    fn preparing_the_repo_writes_a_clean_git_tree() {
        let dir = tempfile::tempdir().unwrap();
        prepare_repo(dir.path()).unwrap();
        assert!(dir.path().join(".git").is_dir());
        assert!(dir.path().join("src/api.rs").is_file());
        assert!(dir.path().join("cases.json").is_file());
        let status = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&status.stdout), "");
        // Re-running is idempotent: it refreshes files without a new commit.
        let head = |path: &Path| {
            String::from_utf8(
                Command::new("git")
                    .arg("-C")
                    .arg(path)
                    .args(["rev-parse", "HEAD"])
                    .output()
                    .unwrap()
                    .stdout,
            )
            .unwrap()
        };
        let first = head(dir.path());
        prepare_repo(dir.path()).unwrap();
        assert_eq!(head(dir.path()), first);
    }

    #[test]
    fn scoring_with_no_findings_is_all_misses() {
        let cases = Cases::parse(DEFAULT_CASES).unwrap();
        let report = score_report(&cases, &scored(Vec::new()));
        let (defects, benign) = cases.counts();
        assert_eq!(report.metrics.true_positive_cases, 0);
        assert_eq!(report.metrics.false_negative_cases, defects);
        assert_eq!(report.metrics.false_positive_cases, 0);
        assert_eq!(report.metrics.true_negative_cases, benign);
        assert_eq!(report.metrics.precision, 0.0);
        assert_eq!(report.metrics.recall, 0.0);
        assert!(report.unscored.is_empty());
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/gym.rs:188.
    ///
    /// One `fresh` flag gates both the setup after `git init` and the commit. A
    /// first attempt that failed after `git init` leaves `.git` behind, and the
    /// next attempt skips the commit and still returns `Ok`, with nothing tracked.
    #[test]
    #[ignore = "errwise finding: prepare_repo is not retry-safe after a failed setup"]
    fn a_retry_after_a_failed_setup_still_commits_the_fixture() {
        let dir = tempfile::tempdir().unwrap();
        // The state a failed first attempt leaves: `git init` ran, nothing after.
        let status = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(status.success());

        prepare_repo(dir.path()).expect("the retry reports success");

        let tracked = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["ls-files"])
            .output()
            .unwrap();
        let tracked = String::from_utf8_lossy(&tracked.stdout);
        assert!(
            !tracked.trim().is_empty(),
            "prepare_repo returned Ok but no fixture file is tracked"
        );
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/gym.rs:545.
    ///
    /// `run` prepares the repository before it loads `--cases`, and preparing
    /// writes the bundled cases to `<repo>/cases.json`. Custom cases kept at that
    /// path are overwritten, and the defaults are scored without a word.
    #[test]
    #[ignore = "errwise finding: gym run overwrites <repo>/cases.json before loading --cases"]
    fn custom_cases_at_the_repo_path_survive_preparation() {
        let dir = tempfile::tempdir().unwrap();
        prepare_repo(dir.path()).unwrap();
        let path = dir.path().join("cases.json");

        let mut custom: serde_json::Value = serde_json::from_str(DEFAULT_CASES).unwrap();
        let cases = custom["cases"].as_array_mut().unwrap();
        cases.truncate(1);
        let custom_text = serde_json::to_string_pretty(&custom).unwrap();
        let expected = Cases::parse(&custom_text).expect("the custom file is valid");
        std::fs::write(&path, &custom_text).unwrap();

        // The two steps `run` takes, in its order.
        prepare_repo(dir.path()).unwrap();
        let loaded = Cases::load(Some(&path)).unwrap();
        assert_eq!(
            loaded.cases.len(),
            expected.cases.len(),
            "the custom cases were replaced by the bundled ones"
        );
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/gym.rs:851.
    ///
    /// `preparing_the_repo_writes_a_clean_git_tree` checks only stdout of
    /// `git status --porcelain` and `git rev-parse HEAD`, never their exit
    /// status. Outside a repository both fail with empty stdout, which is
    /// exactly what the test's assertions accept as "clean and unchanged".
    #[test]
    fn the_clean_tree_check_cannot_tell_a_failed_git_from_a_clean_tree() {
        let dir = tempfile::tempdir().unwrap();
        // `.git` is a broken pointer, so git fails here even if the temp
        // directory sits inside some other work tree.
        std::fs::write(dir.path().join(".git"), "gitdir: /nonexistent\n").unwrap();
        let status = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        let head = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(!status.status.success() && !head.status.success());
        // What the existing test asserts, satisfied by two failed commands:
        // an empty porcelain status, and an empty HEAD that equals itself on
        // the second call.
        assert_eq!(String::from_utf8_lossy(&status.stdout), "");
        assert!(head.stdout.is_empty());
    }
}
