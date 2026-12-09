use std::fmt;
use std::str::FromStr;

use anyhow::{bail, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::rules::Disposition;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Priority {
    P0,
    P1,
    P2,
    P3,
}

impl Priority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::P0 => "P0",
            Self::P1 => "P1",
            Self::P2 => "P2",
            Self::P3 => "P3",
        }
    }

    pub fn sarif_level(self) -> &'static str {
        match self {
            Self::P0 | Self::P1 => "error",
            Self::P2 => "warning",
            Self::P3 => "note",
        }
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Priority {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_uppercase().as_str() {
            "P0" => Ok(Self::P0),
            "P1" => Ok(Self::P1),
            "P2" => Ok(Self::P2),
            "P3" => Ok(Self::P3),
            _ => bail!("unknown priority {value:?}; expected P0, P1, P2 or P3"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PatternId {
    EH01,
    EH02,
    EH03,
    EH04,
    EH05,
    EH06,
    EH07,
    EH08,
    EH09,
    EH10,
    EH11,
    EH12,
    RE13,
    RE14,
    RE15,
    RE16,
}

impl PatternId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EH01 => "EH01",
            Self::EH02 => "EH02",
            Self::EH03 => "EH03",
            Self::EH04 => "EH04",
            Self::EH05 => "EH05",
            Self::EH06 => "EH06",
            Self::EH07 => "EH07",
            Self::EH08 => "EH08",
            Self::EH09 => "EH09",
            Self::EH10 => "EH10",
            Self::EH11 => "EH11",
            Self::EH12 => "EH12",
            Self::RE13 => "RE13",
            Self::RE14 => "RE14",
            Self::RE15 => "RE15",
            Self::RE16 => "RE16",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::EH01 => "Ignored error result",
            Self::EH02 => "Swallowed error",
            Self::EH03 => "Silent wrong default",
            Self::EH04 => "Destructive wrapping",
            Self::EH05 => "Generic catch or overbroad type",
            Self::EH06 => "Missing expected handler",
            Self::EH07 => "Panic on recoverable path",
            Self::EH08 => "Partial write",
            Self::EH09 => "Retry misuse",
            Self::EH10 => "Log-and-continue",
            Self::EH11 => "Missing cleanup",
            Self::EH12 => "Error erasure or lost context",
            Self::RE13 => "Non-idempotent retry",
            Self::RE14 => "Missing timeout or I/O bound",
            Self::RE15 => "Unbounded retry or resource growth",
            Self::RE16 => "Uncoordinated concurrent access",
        }
    }
}

impl fmt::Display for PatternId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailurePoint {
    UntrustedInput,
    Parse,
    Network,
    Io,
    Persistence,
    Auth,
    Concurrency,
    NoneObservable,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureEffect {
    Crash,
    Hang,
    SilentWrongValue,
    SilentWrongPersisted,
    DataLoss,
    PartialWrite,
    Leak,
    AuthBypass,
    DegradedOnly,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataClass {
    Secret,
    Pii,
    Money,
    BusinessCritical,
    None,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlastRadius {
    SingleCall,
    Request,
    Process,
    Service,
    System,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Exposure {
    ExternalUntrusted,
    InternalAuthenticated,
    OperatorOnly,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestCoverage {
    #[serde(rename = "true")]
    True,
    #[serde(rename = "false")]
    False,
    #[serde(rename = "unknown")]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Observability {
    Logged,
    Propagated,
    Neither,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Recoverability {
    RecoverableByRetry,
    RecoverableByFallback,
    Fatal,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Facts {
    pub failure_point: FailurePoint,
    pub failure_effect: FailureEffect,
    pub data_class: DataClass,
    pub blast_radius: BlastRadius,
    pub exposure: Exposure,
    pub test_covers_path: TestCoverage,
    pub observability: Observability,
    pub recoverability: Recoverability,
}

impl Facts {
    pub fn value(&self, name: FactName) -> String {
        match name {
            FactName::FailurePoint => enum_value(&self.failure_point),
            FactName::FailureEffect => enum_value(&self.failure_effect),
            FactName::DataClass => enum_value(&self.data_class),
            FactName::BlastRadius => enum_value(&self.blast_radius),
            FactName::Exposure => enum_value(&self.exposure),
            FactName::TestCoversPath => match self.test_covers_path {
                TestCoverage::True => "true".into(),
                TestCoverage::False => "false".into(),
                TestCoverage::Unknown => "unknown".into(),
            },
            FactName::Observability => enum_value(&self.observability),
            FactName::Recoverability => enum_value(&self.recoverability),
        }
    }
}

fn enum_value<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "unknown".into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactName {
    FailurePoint,
    FailureEffect,
    DataClass,
    BlastRadius,
    Exposure,
    TestCoversPath,
    Observability,
    Recoverability,
}

impl fmt::Display for FactName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = serde_json::to_value(self).ok();
        f.write_str(value.as_ref().and_then(|v| v.as_str()).unwrap_or("unknown"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub path: String,
    pub line: usize,
    pub quote: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    /// The legacy pattern this finding used to be classified as.
    ///
    /// `pattern_id` is no longer part of the submission, so a run has one only
    /// when the finding was re-read from an older artefact. Nothing decides on
    /// it: it is kept so old files still parse, and it never reaches a new run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern_id: Option<PatternId>,
    /// The rule this finding belongs to, when the run applies a rule file.
    ///
    /// The model picks the id from the file. It is not a priority and not a
    /// severity: it names which rule the finding is an instance of, and that
    /// rule's own disposition is what decides whether the finding blocks.
    ///
    /// Always serialized, as `null` when there is none: the submission schema is
    /// sent to the model as a strict tool contract, which requires every
    /// property to be present, so a payload that omitted it would be rejected by
    /// the provider before this code ever saw it.
    #[serde(default)]
    pub rule_id: Option<String>,
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub facts: Facts,
    pub evidence: Vec<Evidence>,
    pub message: String,
    pub suggestion: Option<String>,
    pub confidence: f64,
}

impl Finding {
    pub fn fingerprint(&self) -> String {
        match self.pattern_id {
            Some(pattern) => format!(
                "{}:{}:{}-{}",
                self.path, pattern, self.line_start, self.line_end
            ),
            None => format!("{}:{}-{}", self.path, self.line_start, self.line_end),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewInput {
    pub findings: Vec<Finding>,
}

/// How many of the independent runs reported a finding, and whether that is
/// enough to let it block.
///
/// Set only in multi-run reviews. `None` means a single run or a re-scoring
/// pass, where the agreement question does not arise and a finding blocks on
/// its priority alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agreement {
    /// Completed runs that reported this finding, directly or through an
    /// adjudicated pair the dedup could not merge.
    pub runs_seen: usize,
    /// Completed runs, the denominator of the quorum.
    pub runs_total: usize,
    /// `runs_total / 2 + 1`: the smallest `runs_seen` that blocks.
    pub required: usize,
    /// `runs_seen * 2 > runs_total`, a strict majority.
    pub quorum: bool,
    /// The priority is in `fail_on` but the quorum is not met. The finding is
    /// reported, keeps its priority, and does not block.
    pub advisory: bool,
}

/// The adversarial counter-check of one blocking finding.
///
/// The priority gate and the agreement gate can block a finding; this is a
/// third, evidence-bound gate that can only ever *remove* a block. A `refuted`
/// verdict is a claim about the code, so it carries the evidence it rests on and
/// is validated against the source before it is accepted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Refutation {
    /// `refuted`, `stands` or `unsure`.
    pub verdict: String,
    pub reason: String,
    /// The source lines the refutation rests on. Empty for `stands`/`unsure`.
    pub evidence: Vec<Evidence>,
    pub model: String,
    pub prompt_sha256: String,
    pub schema_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<serde_json::Value>,
}

impl Refutation {
    pub fn refuted(&self) -> bool {
        self.verdict == "refuted"
    }
}

/// The gate decision of one finding, when the run applied a rule file.
///
/// Two things decide it, and both are written down: the rule's own disposition,
/// authored in the file, and whether the rule's literal idiom occurs on the
/// lines the finding points at. A finding the rules did not route decides
/// nothing — it is reported and it does not block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Gate {
    /// The rule the finding was routed to. `None` when it named none, or named
    /// one the file does not contain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    pub disposition: Disposition,
    pub anchor: Anchor,
}

impl Gate {
    /// Whether this finding stops the gate. The literal anchor is not optional:
    /// a blocking rule whose idiom is not on those lines does not block, because
    /// nothing but the model's own labelling would support it.
    pub fn blocks(&self) -> bool {
        self.disposition == Disposition::Blocking && self.anchor.matched
    }
}

/// Where a rule's idiom occurs on the lines a finding points at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Anchor {
    /// The hint that matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// The line it was found on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub matched: bool,
    /// Why it did not match. Recorded because "does not block" is a decision a
    /// reader has to be able to check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredFinding {
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern_id: Option<PatternId>,
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    /// The policy's verdict, when the run scored its findings. `None` means the
    /// run did not score — an exploration records *what was seen*, not how it
    /// ranks, so no priority (and no rule that produced one) appears on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    #[serde(default = "default_new")]
    pub baseline_status: BaselineStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule: Option<String>,
    /// The rule the finding claimed, when the run applied a rule file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    /// The gate decision, when the run applied a rule file. `None` means the run
    /// had no rules, and the historical priority gate applies unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<Gate>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unverified: bool,
    pub facts: Facts,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub facts_used: Vec<String>,
    pub message: String,
    pub suggestion: Option<String>,
    pub evidence: Vec<Evidence>,
    pub confidence: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agreement: Option<Agreement>,
    /// Set only when the refutation pass ran on this finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refutation: Option<Refutation>,
}

impl ScoredFinding {
    /// A finding as it was reported, with the policy's verdict left off: no
    /// priority, no matched rule, no reason. This is what an unscored run — an
    /// exploration — carries, and what its artefacts record. The facts ride
    /// along because the model supplied them, not the policy.
    pub fn unscored(finding: &Finding) -> Self {
        Self {
            fingerprint: finding.fingerprint(),
            pattern_id: finding.pattern_id,
            path: finding.path.clone(),
            line_start: finding.line_start,
            line_end: finding.line_end,
            priority: None,
            baseline_status: BaselineStatus::New,
            matched_rule: None,
            rule_id: finding.rule_id.clone(),
            gate: None,
            reason: String::new(),
            unverified: false,
            facts: finding.facts.clone(),
            facts_used: Vec::new(),
            message: finding.message.clone(),
            suggestion: finding.suggestion.clone(),
            evidence: finding.evidence.clone(),
            confidence: finding.confidence,
            agreement: None,
            refutation: None,
        }
    }

    /// Whether this single finding blocks under the given gate. A finding with
    /// no agreement record (single run, `score`, `gym`) blocks on priority and
    /// baseline alone, as before the agreement gate existed; a refuted finding
    /// keeps its priority but no longer blocks.
    pub fn blocks(&self, fail_on: &[Priority], baseline_aware: bool) -> bool {
        if baseline_aware
            && !matches!(
                self.baseline_status,
                BaselineStatus::New | BaselineStatus::Changed
            )
        {
            return false;
        }
        if self
            .refutation
            .as_ref()
            .is_some_and(|refutation| refutation.refuted())
        {
            return false;
        }
        if !self.agreement.as_ref().is_none_or(|a| a.quorum) {
            return false;
        }
        match &self.gate {
            // The run applies a rule file, so the rules decide: the disposition
            // authored in the file and the literal anchor. A finding the rules
            // did not route does not block.
            Some(gate) => gate.blocks(),
            // No rule file: the historical priority gate, unchanged. An
            // unscored finding has no priority and so never blocks.
            None => self.priority.is_some_and(|p| fail_on.contains(&p)),
        }
    }
}

fn default_new() -> BaselineStatus {
    BaselineStatus::New
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineStatus {
    New,
    Known,
    Changed,
    Accepted,
    FalsePositive,
}

impl BaselineStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Known => "known",
            Self::Changed => "changed",
            Self::Accepted => "accepted",
            Self::FalsePositive => "false_positive",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredReport {
    pub policy: String,
    pub policy_version: String,
    pub findings: Vec<ScoredFinding>,
}

impl ScoredReport {
    /// A report whose findings were never scored: each one is carried as it was
    /// reported, with no priority and nothing the policy would have added. This
    /// is what an exploration produces — a record of what was seen, not a
    /// ranking. Findings are ordered by position, the way a reader expects.
    pub fn unscored(policy: &str, policy_version: &str, findings: &[Finding]) -> Self {
        let mut findings: Vec<ScoredFinding> =
            findings.iter().map(ScoredFinding::unscored).collect();
        findings.sort_by(|a, b| {
            (&a.path, a.line_start, a.line_end).cmp(&(&b.path, b.line_start, b.line_end))
        });
        Self {
            policy: policy.to_string(),
            policy_version: policy_version.to_string(),
            findings,
        }
    }

    pub fn counts(&self) -> [usize; 4] {
        let mut counts = [0; 4];
        for finding in &self.findings {
            match finding.priority {
                Some(Priority::P0) => counts[0] += 1,
                Some(Priority::P1) => counts[1] += 1,
                Some(Priority::P2) => counts[2] += 1,
                Some(Priority::P3) => counts[3] += 1,
                None => {}
            }
        }
        counts
    }

    pub fn blocks(&self, fail_on: &[Priority], baseline_aware: bool) -> bool {
        self.findings
            .iter()
            .any(|finding| finding.blocks(fail_on, baseline_aware))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProviderKind {
    Openai,
    Openrouter,
}

impl ProviderKind {
    pub fn default_endpoint(self) -> &'static str {
        match self {
            Self::Openai => "https://api.openai.com/v1/chat/completions",
            Self::Openrouter => "https://openrouter.ai/api/v1/chat/completions",
        }
    }

    pub fn api_key_env(self) -> &'static str {
        match self {
            Self::Openai => "OPENAI_API_KEY",
            Self::Openrouter => "OPENROUTER_API_KEY",
        }
    }

    /// Endpoint override for this provider only. Takes precedence over the
    /// generic override in `providers::ENDPOINT_ENV`.
    pub fn endpoint_env(self) -> &'static str {
        match self {
            Self::Openai => "ERRWISE_ENDPOINT_OPENAI",
            Self::Openrouter => "ERRWISE_ENDPOINT_OPENROUTER",
        }
    }

    /// Extra request headers for this provider only. Takes precedence over the
    /// generic variable in `providers::HEADERS_ENV` for the same header name.
    pub fn headers_env(self) -> &'static str {
        match self {
            Self::Openai => "ERRWISE_HEADERS_OPENAI",
            Self::Openrouter => "ERRWISE_HEADERS_OPENROUTER",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Openrouter => "openrouter",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding() -> Finding {
        serde_json::from_value(serde_json::json!({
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
        }))
        .unwrap()
    }

    /// The exploration's finding: carried as reported, with nothing the policy
    /// would have added — and so nothing that could later be read as a verdict.
    #[test]
    fn an_unscored_finding_carries_no_priority_or_verdict() {
        let report = ScoredReport::unscored("error-handling", "0.2.0", &[finding()]);
        let scored = &report.findings[0];
        assert!(scored.priority.is_none());
        assert!(scored.matched_rule.is_none());
        assert!(scored.reason.is_empty());
        assert!(scored.facts_used.is_empty());
        // No priority, so nothing to match `fail_on`: it can never gate.
        assert!(!scored.blocks(&[Priority::P0, Priority::P1], false));
        // And the record is free of the words a gate would be read from.
        let json = serde_json::to_string(scored).unwrap();
        for banned in ["priority", "matched_rule", "reason"] {
            assert!(!json.contains(banned), "{banned} leaked into {json}");
        }
        // What was reported rides along untouched.
        assert_eq!(scored.message, "commit failure is swallowed");
        assert_eq!(scored.evidence.len(), 1);
    }
}
